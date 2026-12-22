//! Safe user-mode Windows CPU die temperature pass-through reader:
//! 1. HWiNFO64 shared memory (`Global\HWiNFO_SENS_SM2`, read-only `OpenFileMappingW`).
//! 2. LibreHardwareMonitor / OpenHardwareMonitor WMI (`root\LibreHardwareMonitor`
//!    and `root\OpenHardwareMonitor`).
//!
//! Neither source requires admin rights or loads a kernel driver from GhostPerf.
//! When neither tool is running, both probes are fast and quiet (WMI re-probes
//! at most every 30 s so idle/sampling overhead stays negligible).

use std::time::{Duration, Instant};

use storage::{SensorKind, TempReading};
use windows::core::{BSTR, PCWSTR};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoSetProxyBlanket, CLSCTX_INPROC_SERVER,
    COINIT_MULTITHREADED, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE,
};
use windows::Win32::System::Memory::{
    MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_READ,
};
use windows::Win32::System::Variant::{VARIANT, VT_BSTR, VT_I4, VT_R4, VT_R8};
use windows::Win32::System::Wmi::{
    IWbemLocator, IWbemServices, WbemLocator, WBEM_FLAG_FORWARD_ONLY, WBEM_FLAG_RETURN_IMMEDIATELY,
    WBEM_INFINITE,
};

const RPC_C_AUTHN_WINNT: u32 = 10;
const RPC_C_AUTHZ_NONE: u32 = 0;

use super::cpu_temp::{dedupe_cpu_readings, is_cpu_temp_sensor, parse_hwinfo_shm};
use super::thermal;

const WMI_REPROBE_INTERVAL: Duration = Duration::from_secs(30);
/// After this many consecutive empty WMI queries (e.g. LibreHardwareMonitor
/// was closed while its WMI namespace remains registered), drop the WMI
/// connection and fall back to the 30 s re-probe backoff.
const WMI_EMPTY_RELEASE_THRESHOLD: u32 = 3;
const HWINFO_SHM_NAMES: &[&str] = &[r"Global\HWiNFO_SENS_SM2", r"Local\HWiNFO_SENS_SM2"];
const LHM_NAMESPACES: &[&str] = &[r"root\LibreHardwareMonitor", r"root\OpenHardwareMonitor"];

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub struct CpuTempReader {
    wmi_service: Option<IWbemServices>,
    last_wmi_probe: Option<Instant>,
    empty_wmi_reads: u32,
    com_ready: bool,
    logged_source: Option<&'static str>,
}

impl CpuTempReader {
    pub fn new() -> Self {
        let com_ready = unsafe {
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            // S_OK (0), S_FALSE (1), or RPC_E_CHANGED_MODE (0x80010106) all
            // mean COM is initialized on this thread and usable.
            hr.is_ok() || hr.0 == 0x8001_0106u32 as i32
        };
        Self {
            wmi_service: None,
            last_wmi_probe: None,
            empty_wmi_reads: 0,
            com_ready,
            logged_source: None,
        }
    }

    pub fn read(&mut self) -> Vec<TempReading> {
        if let Some(readings) = read_hwinfo_shm() {
            if !readings.is_empty() {
                if self.logged_source != Some("HWiNFO64") {
                    log::info!(
                        "CPU die temperature source: HWiNFO64 shared memory ({})",
                        readings[0].sensor
                    );
                    self.logged_source = Some("HWiNFO64");
                }
                return readings;
            }
        }

        if let Some(readings) = self.read_lhm_wmi() {
            if !readings.is_empty() {
                if self.logged_source != Some("LibreHardwareMonitor") {
                    log::info!(
                        "CPU die temperature source: LibreHardwareMonitor WMI ({})",
                        readings[0].sensor
                    );
                    self.logged_source = Some("LibreHardwareMonitor");
                }
                return readings;
            }
        }

        Vec::new()
    }

    fn read_lhm_wmi(&mut self) -> Option<Vec<TempReading>> {
        if !self.com_ready {
            return None;
        }
        if self.wmi_service.is_none() {
            if self
                .last_wmi_probe
                .is_some_and(|t| t.elapsed() < WMI_REPROBE_INTERVAL)
            {
                return None;
            }
            self.last_wmi_probe = Some(Instant::now());
            self.empty_wmi_reads = 0;
            let (svc, initial) = connect_lhm_wmi()?;
            self.wmi_service = Some(svc);
            return Some(initial);
        }
        let service = self.wmi_service.as_ref()?;
        match query_lhm_temps(service) {
            Some(readings) if !readings.is_empty() => {
                self.empty_wmi_reads = 0;
                Some(readings)
            }
            Some(_) => {
                self.empty_wmi_reads += 1;
                if self.empty_wmi_reads >= WMI_EMPTY_RELEASE_THRESHOLD {
                    // Tool likely exited while leaving its WMI namespace behind;
                    // drop the handle so we back off to WMI_REPROBE_INTERVAL.
                    self.wmi_service = None;
                    self.last_wmi_probe = Some(Instant::now());
                }
                None
            }
            None => {
                // LHM exited or WMI connection broke; re-probe on next interval.
                self.wmi_service = None;
                self.last_wmi_probe = Some(Instant::now());
                None
            }
        }
    }
}

fn read_hwinfo_shm() -> Option<Vec<TempReading>> {
    unsafe {
        let mut handle = None;
        for name in HWINFO_SHM_NAMES {
            let w = wide(name);
            if let Ok(h) = OpenFileMappingW(FILE_MAP_READ.0, false, PCWSTR(w.as_ptr())) {
                if !h.is_invalid() {
                    handle = Some(h);
                    break;
                }
            }
        }
        let handle = handle?;
        // Map header first (44 bytes) to learn the exact total mapped size.
        let hdr_view = MapViewOfFile(handle, FILE_MAP_READ, 0, 0, 44);
        if hdr_view.Value.is_null() {
            let _ = CloseHandle(handle);
            return None;
        }
        let hdr = std::slice::from_raw_parts(hdr_view.Value as *const u8, 44);
        let sensor_end = u32::from_le_bytes(hdr[20..24].try_into().ok()?) as usize
            + (u32::from_le_bytes(hdr[24..28].try_into().ok()?) as usize)
                .saturating_mul(u32::from_le_bytes(hdr[28..32].try_into().ok()?) as usize);
        let reading_end = u32::from_le_bytes(hdr[32..36].try_into().ok()?) as usize
            + (u32::from_le_bytes(hdr[36..40].try_into().ok()?) as usize)
                .saturating_mul(u32::from_le_bytes(hdr[40..44].try_into().ok()?) as usize);
        let total = sensor_end.max(reading_end).min(16 * 1024 * 1024);
        let _ = UnmapViewOfFile(hdr_view);

        if total < 44 {
            let _ = CloseHandle(handle);
            return None;
        }
        let full_view = MapViewOfFile(handle, FILE_MAP_READ, 0, 0, total);
        if full_view.Value.is_null() {
            let _ = CloseHandle(handle);
            return None;
        }
        let slice = std::slice::from_raw_parts(full_view.Value as *const u8, total);
        let readings = parse_hwinfo_shm(slice);
        let _ = UnmapViewOfFile(full_view);
        let _ = CloseHandle(handle);
        Some(readings)
    }
}

/// Connects to the first LHM/OHM WMI namespace that actively exposes CPU
/// temperature sensors. Checking for live readings prevents a stale, empty
/// `root\LibreHardwareMonitor` namespace from masking a running
/// `root\OpenHardwareMonitor` instance.
fn connect_lhm_wmi() -> Option<(IWbemServices, Vec<TempReading>)> {
    unsafe {
        let locator: IWbemLocator =
            CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER).ok()?;
        for ns in LHM_NAMESPACES {
            let Ok(svc) = locator.ConnectServer(
                &BSTR::from(*ns),
                &BSTR::new(),
                &BSTR::new(),
                &BSTR::new(),
                0,
                &BSTR::new(),
                None,
            ) else {
                continue;
            };
            let _ = CoSetProxyBlanket(
                &svc,
                RPC_C_AUTHN_WINNT,
                RPC_C_AUTHZ_NONE,
                None,
                RPC_C_AUTHN_LEVEL_CALL,
                RPC_C_IMP_LEVEL_IMPERSONATE,
                None,
                EOAC_NONE,
            );
            if let Some(readings) = query_lhm_temps(&svc) {
                if !readings.is_empty() {
                    return Some((svc, readings));
                }
            }
        }
        None
    }
}

fn query_lhm_temps(service: &IWbemServices) -> Option<Vec<TempReading>> {
    unsafe {
        let enumerator = service
            .ExecQuery(
                &BSTR::from("WQL"),
                &BSTR::from(
                    "SELECT Name, Value, Identifier FROM Sensor WHERE SensorType = 'Temperature'",
                ),
                WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                None,
            )
            .ok()?;

        let mut out = Vec::new();
        loop {
            let mut objects = [None];
            let mut returned = 0u32;
            let hr = enumerator.Next(WBEM_INFINITE, &mut objects, &mut returned);
            if returned == 0 || hr.is_err() {
                break;
            }
            let Some(obj) = objects[0].take() else {
                break;
            };
            let name = get_string_prop(&obj, "Name").unwrap_or_default();
            let ident = get_string_prop(&obj, "Identifier").unwrap_or_default();
            if !is_cpu_temp_sensor(&ident, &name) {
                continue;
            }
            if let Some(val) = get_f32_prop(&obj, "Value") {
                if let Some(celsius) = thermal::plausible(val) {
                    out.push(TempReading {
                        sensor: format!("CPU ({name})"),
                        kind: SensorKind::Cpu,
                        celsius,
                    });
                }
            }
        }
        Some(dedupe_cpu_readings(out))
    }
}

unsafe fn get_string_prop(
    obj: &windows::Win32::System::Wmi::IWbemClassObject,
    prop: &str,
) -> Option<String> {
    let w = wide(prop);
    let mut val = VARIANT::default();
    obj.Get(PCWSTR(w.as_ptr()), 0, &mut val, None, None).ok()?;
    let inner = &val.Anonymous.Anonymous;
    if inner.vt == VT_BSTR {
        let s = inner.Anonymous.bstrVal.to_string();
        (!s.is_empty()).then_some(s)
    } else {
        None
    }
}

unsafe fn get_f32_prop(
    obj: &windows::Win32::System::Wmi::IWbemClassObject,
    prop: &str,
) -> Option<f32> {
    let w = wide(prop);
    let mut val = VARIANT::default();
    obj.Get(PCWSTR(w.as_ptr()), 0, &mut val, None, None).ok()?;
    let inner = &val.Anonymous.Anonymous;
    match inner.vt {
        VT_R4 => Some(inner.Anonymous.fltVal),
        VT_R8 => Some(inner.Anonymous.dblVal as f32),
        VT_I4 => Some(inner.Anonymous.lVal as f32),
        _ => None,
    }
}
