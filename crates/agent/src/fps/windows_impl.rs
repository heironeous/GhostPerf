//! Passive real-time ETW Present consumer for Windows (`Microsoft-Windows-DXGI`
//! Present events, PresentMon-style — zero DLL injection or hooking).
//!
//! Starting a real-time ETW session requires either Administrator or membership
//! in Windows' built-in `Performance Log Users` group. If `StartTraceW` returns
//! `ERROR_ACCESS_DENIED`, this module logs a single informational note and stays
//! cleanly dormant with zero CPU overhead.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use windows::core::{GUID, PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_SUCCESS};
use windows::Win32::System::Diagnostics::Etw::{
    CloseTrace, ControlTraceW, EnableTraceEx2, OpenTraceW, ProcessTrace, StartTraceW,
    CONTROLTRACE_HANDLE, EVENT_CONTROL_CODE_ENABLE_PROVIDER, EVENT_RECORD, EVENT_TRACE_LOGFILEW,
    EVENT_TRACE_PROPERTIES, EVENT_TRACE_REAL_TIME_MODE, PROCESSTRACE_HANDLE,
    PROCESS_TRACE_MODE_EVENT_RECORD, PROCESS_TRACE_MODE_REAL_TIME, TRACE_LEVEL_INFORMATION,
    WNODE_FLAG_TRACED_GUID,
};
use windows::Win32::System::Performance::QueryPerformanceFrequency;
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

use super::stats::{qpc_to_ms, summarize_presents, FrameSummary};

const SESSION_NAME: &str = "GhostPerf-ETW-FPS";

/// `Microsoft-Windows-DXGI` provider GUID `{CA11C036-0102-4A2D-A6AD-F03CFED5D3C9}`.
const DXGI_PROVIDER: GUID = GUID::from_u128(0xca11c036_0102_4a2d_a6ad_f03cfed5d3c9);
/// `Microsoft-Windows-DXGI` Present Start event ID (`IDXGISwapChain::Present`).
const DXGI_PRESENT_START_ID: u16 = 42;
/// `Microsoft-Windows-DXGI` PresentMultiplaneOverlay Start event ID.
const DXGI_PRESENT_MPO_START_ID: u16 = 55;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

struct SharedState {
    presents: Mutex<HashMap<u32, Vec<f64>>>,
    origin: Instant,
    /// `QueryPerformanceFrequency` ticks/sec, used to convert ETW's QPC
    /// `EventHeader.TimeStamp` into real presentation milliseconds instead of
    /// callback batch-delivery time.
    qpc_freq: i64,
    running: AtomicBool,
}

fn query_qpc_freq() -> i64 {
    let mut freq: i64 = 0;
    unsafe {
        if QueryPerformanceFrequency(&mut freq).is_ok() && freq > 0 {
            return freq;
        }
    }
    0
}

pub struct FpsTracker {
    enabled: bool,
    attempted: bool,
    shared: Arc<SharedState>,
    session_handle: u64,
    trace_handle: u64,
}

impl FpsTracker {
    pub fn new(enabled: bool) -> Self {
        let mut tracker = Self {
            enabled,
            attempted: false,
            shared: Arc::new(SharedState {
                presents: Mutex::new(HashMap::new()),
                origin: Instant::now(),
                qpc_freq: query_qpc_freq(),
                running: AtomicBool::new(false),
            }),
            session_handle: 0,
            trace_handle: u64::MAX,
        };
        if enabled {
            tracker.try_start();
        }
        tracker
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        if enabled == self.enabled {
            return;
        }
        self.enabled = enabled;
        if enabled && !self.shared.running.load(Ordering::Relaxed) {
            self.attempted = false;
            self.try_start();
        } else if !enabled && self.shared.running.load(Ordering::Relaxed) {
            self.stop();
        }
    }

    pub fn take_summary(&mut self, elapsed_secs: f64) -> Option<FrameSummary> {
        if !self.enabled || !self.shared.running.load(Ordering::Relaxed) {
            return None;
        }
        let batch = {
            let mut guard = self
                .shared
                .presents
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *guard)
        };
        let fg_pid = foreground_pid();
        summarize_presents(&batch, fg_pid, elapsed_secs)
    }

    fn try_start(&mut self) {
        if self.attempted {
            return;
        }
        self.attempted = true;

        unsafe {
            // Stop any stale session left over from a prior crash before starting.
            stop_named_session();

            let (mut buf, name_offset) = alloc_trace_properties();
            let props = &mut *(buf.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES);
            props.Wnode.BufferSize = buf.len() as u32;
            props.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
            props.Wnode.ClientContext = 1; // QPC clock
            props.LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
            props.LoggerNameOffset = name_offset as u32;
            props.BufferSize = 64; // 64 KiB buffers
            props.MinimumBuffers = 2;
            props.MaximumBuffers = 8;
            // Flush real-time buffers every 1 second so FPS updates smoothly
            // instead of waiting ~10+ s for a 64 KiB buffer to fill.
            props.FlushTimer = 1;

            let name_w = wide(SESSION_NAME);
            let mut session = CONTROLTRACE_HANDLE::default();
            let err = StartTraceW(&mut session, PCWSTR(name_w.as_ptr()), props);
            if err == ERROR_ALREADY_EXISTS {
                stop_named_session();
                let err2 = StartTraceW(&mut session, PCWSTR(name_w.as_ptr()), props);
                if err2 != ERROR_SUCCESS {
                    log::info!(
                        "passive ETW FPS disabled (StartTraceW retry error {})",
                        err2.0
                    );
                    return;
                }
            } else if err == ERROR_ACCESS_DENIED {
                log::info!(
                    "passive ETW FPS unavailable without Performance Log Users membership or \
                     admin rights (StartTraceW ACCESS_DENIED); continuing without FPS"
                );
                return;
            } else if err != ERROR_SUCCESS {
                log::info!("passive ETW FPS unavailable (StartTraceW error {})", err.0);
                return;
            }

            let enable_err = EnableTraceEx2(
                session,
                &DXGI_PROVIDER,
                EVENT_CONTROL_CODE_ENABLE_PROVIDER.0,
                TRACE_LEVEL_INFORMATION as u8,
                0,
                0,
                0,
                None,
            );
            if enable_err != ERROR_SUCCESS {
                log::warn!(
                    "passive ETW FPS: EnableTraceEx2(DXGI) failed ({}); stopping session",
                    enable_err.0
                );
                stop_named_session();
                return;
            }

            let shared_ptr = Arc::into_raw(self.shared.clone()) as *mut std::ffi::c_void;
            let mut logger_name_buf = wide(SESSION_NAME);
            let mut logfile = EVENT_TRACE_LOGFILEW {
                LoggerName: PWSTR(logger_name_buf.as_mut_ptr()),
                Context: shared_ptr,
                ..Default::default()
            };
            logfile.Anonymous1.ProcessTraceMode =
                PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
            logfile.Anonymous2.EventRecordCallback = Some(on_event_record);

            let trace = OpenTraceW(&mut logfile);
            if trace.Value == u64::MAX {
                let _ = Arc::from_raw(shared_ptr as *const SharedState);
                log::warn!("passive ETW FPS: OpenTraceW failed; stopping session");
                stop_named_session();
                return;
            }

            self.session_handle = session.Value;
            self.trace_handle = trace.Value;
            self.shared.running.store(true, Ordering::Relaxed);
            log::info!("passive ETW FPS tracking active (Microsoft-Windows-DXGI)");

            let shared_for_thread = self.shared.clone();
            let trace_val = trace.Value;
            let shared_addr = shared_ptr as usize;
            if let Err(e) = std::thread::Builder::new()
                .name("etw-fps".into())
                .spawn(move || {
                    let handles = [PROCESSTRACE_HANDLE { Value: trace_val }];
                    let _ = ProcessTrace(&handles, None, None);
                    shared_for_thread.running.store(false, Ordering::Relaxed);
                    // Balance the `Arc::into_raw` stored in `logfile.Context`.
                    let _ = Arc::from_raw(shared_addr as *const SharedState);
                })
            {
                log::warn!("passive ETW FPS: failed to spawn consumer thread: {e}");
                self.shared.running.store(false, Ordering::Relaxed);
                let _ = CloseTrace(trace);
                stop_named_session();
                self.session_handle = 0;
                self.trace_handle = u64::MAX;
                let _ = Arc::from_raw(shared_ptr as *const SharedState);
            }
        }
    }

    fn stop(&mut self) {
        self.shared.running.store(false, Ordering::Relaxed);
        unsafe {
            if self.trace_handle != u64::MAX {
                let _ = CloseTrace(PROCESSTRACE_HANDLE {
                    Value: self.trace_handle,
                });
                self.trace_handle = u64::MAX;
            }
            if self.session_handle != 0 {
                stop_named_session();
                self.session_handle = 0;
            }
        }
    }
}

impl Drop for FpsTracker {
    fn drop(&mut self) {
        self.stop();
    }
}

unsafe extern "system" fn on_event_record(record: *mut EVENT_RECORD) {
    if record.is_null() {
        return;
    }
    let rec = &*record;
    if rec.EventHeader.ProviderId != DXGI_PROVIDER {
        return;
    }
    let id = rec.EventHeader.EventDescriptor.Id;
    if id != DXGI_PRESENT_START_ID && id != DXGI_PRESENT_MPO_START_ID {
        return;
    }
    if rec.UserContext.is_null() {
        return;
    }
    let shared = &*(rec.UserContext as *const SharedState);
    if !shared.running.load(Ordering::Relaxed) {
        return;
    }
    let pid = rec.EventHeader.ProcessId;
    if pid <= 4 {
        return;
    }
    // Use the kernel QPC timestamp captured when Present actually occurred
    // (ClientContext = 1). ETW delivers real-time buffers in batches, so using
    // callback wall time would collapse whole batches into sub-ms bursts and
    // corrupt frametime p99.
    let ts_ms = qpc_to_ms(rec.EventHeader.TimeStamp, shared.qpc_freq)
        .unwrap_or_else(|| shared.origin.elapsed().as_secs_f64() * 1000.0);
    if let Ok(mut map) = shared.presents.lock() {
        let entry = map.entry(pid).or_default();
        // Bound per-PID buffer if nobody drains it for a while.
        if entry.len() < 4096 {
            entry.push(ts_ms);
        }
    }
}

fn foreground_pid() -> Option<u32> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return None;
        }
        let mut pid: u32 = 0;
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
        (pid > 4).then_some(pid)
    }
}

fn alloc_trace_properties() -> (Vec<u8>, usize) {
    let hdr_size = std::mem::size_of::<EVENT_TRACE_PROPERTIES>();
    let name_bytes = (SESSION_NAME.len() + 1) * 2;
    let total = hdr_size + name_bytes + 64;
    (vec![0u8; total], hdr_size)
}

unsafe fn stop_named_session() {
    let (mut buf, name_offset) = alloc_trace_properties();
    let props = &mut *(buf.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES);
    props.Wnode.BufferSize = buf.len() as u32;
    props.LoggerNameOffset = name_offset as u32;
    let name_w = wide(SESSION_NAME);
    let _ = ControlTraceW(
        CONTROLTRACE_HANDLE::default(),
        PCWSTR(name_w.as_ptr()),
        props,
        windows::Win32::System::Diagnostics::Etw::EVENT_TRACE_CONTROL_STOP,
    );
}
