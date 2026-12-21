//! Pure parsers and classifiers for safe user-mode CPU die temperature
//! pass-through sources (HWiNFO64 shared memory `Global\HWiNFO_SENS_SM2` and
//! LibreHardwareMonitor WMI `root\LibreHardwareMonitor`). Never uses WinRing0
//! or any kernel driver.
#![allow(dead_code)]

use storage::{SensorKind, TempReading};

use super::thermal;

const HWINFO_SIGNATURE: u32 = 0x5369_5748; // "HWiS" little-endian
const HWINFO_HEADER_LEN: usize = 44;
const HWINFO_SENSOR_TYPE_TEMP: u32 = 1;

/// Reads a NUL-terminated ASCII/UTF-8 string from a fixed-size C byte buffer.
fn c_str_lossy(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).trim().to_string()
}

fn read_u32_le(buf: &[u8], offset: usize) -> Option<u32> {
    let slice: [u8; 4] = buf.get(offset..offset + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(slice))
}

fn read_f64_le(buf: &[u8], offset: usize) -> Option<f64> {
    let slice: [u8; 8] = buf.get(offset..offset + 8)?.try_into().ok()?;
    Some(f64::from_le_bytes(slice))
}

/// Identifies whether a temperature reading from HWiNFO or LibreHardwareMonitor
/// represents a CPU die / package temperature (rather than GPU, VRM, PCH, NVMe,
/// or motherboard sensors).
pub fn is_cpu_temp_sensor(sensor_group: &str, label: &str) -> bool {
    let group = sensor_group.to_ascii_lowercase();
    let lbl = label.to_ascii_lowercase();

    // Exclude non-CPU parts even if a label contains "package" or "core".
    for reject in [
        "gpu", "vrm", "mos", "pch", "chipset", "dimm", "nvme", "ssd", "hdd", "drive",
    ] {
        if group.contains(reject) || lbl.contains(reject) {
            return false;
        }
    }

    let is_cpu_group = group.contains("cpu")
        || group.contains("intel")
        || group.contains("amd")
        || group.contains("ryzen")
        || group.contains("core")
        || group.contains("/intelcpu/")
        || group.contains("/amdcpu/");

    let is_die_label = lbl.contains("cpu package")
        || lbl.contains("cpu (tctl")
        || lbl.contains("tctl/tdie")
        || lbl.contains("tdie")
        || lbl.contains("cpu die")
        || lbl.contains("core max")
        || lbl.contains("core average")
        || lbl == "package"
        || lbl == "cpu";

    is_die_label || (is_cpu_group && (lbl.contains("package") || lbl.contains("ccd")))
}

/// Parses HWiNFO64's `HWiNFO_SENSORS_SHARED_MEM2` memory block into CPU die
/// [`TempReading`]s. Returns an empty `Vec` if the buffer is truncated,
/// malformed, or contains no plausible CPU temperature readings.
pub fn parse_hwinfo_shm(buf: &[u8]) -> Vec<TempReading> {
    if buf.len() < HWINFO_HEADER_LEN {
        return Vec::new();
    }
    let Some(sig) = read_u32_le(buf, 0) else {
        return Vec::new();
    };
    if sig != HWINFO_SIGNATURE {
        return Vec::new();
    }

    let Some(sensor_offset) = read_u32_le(buf, 20).map(|v| v as usize) else {
        return Vec::new();
    };
    let Some(sensor_size) = read_u32_le(buf, 24).map(|v| v as usize) else {
        return Vec::new();
    };
    let Some(sensor_count) = read_u32_le(buf, 28).map(|v| v as usize) else {
        return Vec::new();
    };
    let Some(reading_offset) = read_u32_le(buf, 32).map(|v| v as usize) else {
        return Vec::new();
    };
    let Some(reading_size) = read_u32_le(buf, 36).map(|v| v as usize) else {
        return Vec::new();
    };
    let Some(reading_count) = read_u32_le(buf, 40).map(|v| v as usize) else {
        return Vec::new();
    };

    // Sanity bounds against corrupt headers.
    if sensor_size < 264 || reading_size < 292 || sensor_count > 1024 || reading_count > 16_384 {
        return Vec::new();
    }

    let mut sensor_names: Vec<String> = Vec::with_capacity(sensor_count);
    for i in 0..sensor_count {
        let Some(base) = sensor_offset.checked_add(i.saturating_mul(sensor_size)) else {
            break;
        };
        let Some(elem) = buf.get(base..base + 264) else {
            break;
        };
        let user = c_str_lossy(&elem[136..264]);
        let orig = c_str_lossy(&elem[8..136]);
        sensor_names.push(if user.is_empty() { orig } else { user });
    }

    let mut out = Vec::new();
    for j in 0..reading_count {
        let Some(base) = reading_offset.checked_add(j.saturating_mul(reading_size)) else {
            break;
        };
        let Some(elem) = buf.get(base..base + 292) else {
            break;
        };
        let Some(kind) = read_u32_le(elem, 0) else {
            continue;
        };
        if kind != HWINFO_SENSOR_TYPE_TEMP {
            continue;
        }
        let Some(sensor_idx) = read_u32_le(elem, 4).map(|v| v as usize) else {
            continue;
        };
        let sensor_group = sensor_names
            .get(sensor_idx)
            .map(String::as_str)
            .unwrap_or("");
        let label_user = c_str_lossy(&elem[140..268]);
        let label_orig = c_str_lossy(&elem[12..140]);
        let label = if label_user.is_empty() {
            label_orig
        } else {
            label_user
        };
        if !is_cpu_temp_sensor(sensor_group, &label) {
            continue;
        }
        let Some(val) = read_f64_le(elem, 284) else {
            continue;
        };
        if !val.is_finite() {
            continue;
        }
        if let Some(celsius) = thermal::plausible(val as f32) {
            out.push(TempReading {
                sensor: format!("CPU ({label})"),
                kind: SensorKind::Cpu,
                celsius,
            });
        }
    }
    dedupe_cpu_readings(out)
}

/// Keeps at most one representative reading per distinct sensor label and
/// prefers the primary package/Tctl sensor if multiple match.
pub fn dedupe_cpu_readings(readings: Vec<TempReading>) -> Vec<TempReading> {
    if readings.len() <= 1 {
        return readings;
    }
    // Prefer a primary package / Tctl / Tdie sensor over secondary CCD/core
    // sensors so the chart stays clean instead of adding 16 redundant lines.
    if let Some(primary) = readings.iter().find(|r| {
        let s = r.sensor.to_ascii_lowercase();
        s.contains("package") || s.contains("tctl") || s.contains("tdie")
    }) {
        return vec![primary.clone()];
    }
    vec![readings[0].clone()]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put_str(dst: &mut [u8], s: &str) {
        let bytes = s.as_bytes();
        let n = bytes.len().min(dst.len().saturating_sub(1));
        dst[..n].copy_from_slice(&bytes[..n]);
    }

    fn build_hwinfo_blob(sensors: &[&str], readings: &[(u32, u32, &str, f64)]) -> Vec<u8> {
        let sensor_size = 264usize;
        let reading_size = 316usize;
        let sensor_offset = HWINFO_HEADER_LEN;
        let reading_offset = sensor_offset + sensors.len() * sensor_size;
        let total = reading_offset + readings.len() * reading_size;
        let mut buf = vec![0u8; total];

        buf[0..4].copy_from_slice(&HWINFO_SIGNATURE.to_le_bytes());
        buf[4..8].copy_from_slice(&1u32.to_le_bytes());
        buf[20..24].copy_from_slice(&(sensor_offset as u32).to_le_bytes());
        buf[24..28].copy_from_slice(&(sensor_size as u32).to_le_bytes());
        buf[28..32].copy_from_slice(&(sensors.len() as u32).to_le_bytes());
        buf[32..36].copy_from_slice(&(reading_offset as u32).to_le_bytes());
        buf[36..40].copy_from_slice(&(reading_size as u32).to_le_bytes());
        buf[40..44].copy_from_slice(&(readings.len() as u32).to_le_bytes());

        for (i, name) in sensors.iter().enumerate() {
            let base = sensor_offset + i * sensor_size;
            put_str(&mut buf[base + 8..base + 136], name);
            put_str(&mut buf[base + 136..base + 264], name);
        }
        for (j, &(kind, sidx, label, val)) in readings.iter().enumerate() {
            let base = reading_offset + j * reading_size;
            buf[base..base + 4].copy_from_slice(&kind.to_le_bytes());
            buf[base + 4..base + 8].copy_from_slice(&sidx.to_le_bytes());
            put_str(&mut buf[base + 12..base + 140], label);
            put_str(&mut buf[base + 140..base + 268], label);
            buf[base + 284..base + 292].copy_from_slice(&val.to_le_bytes());
        }
        buf
    }

    #[test]
    fn parses_hwinfo_cpu_package_and_ignores_gpu_and_non_temps() {
        let blob = build_hwinfo_blob(
            &[
                "CPU [#0]: Intel Core i7-12700KF: DTS",
                "GPU [#0]: NVIDIA RTX 3060 Ti",
            ],
            &[
                (HWINFO_SENSOR_TYPE_TEMP, 0, "Core Average", 54.0),
                (HWINFO_SENSOR_TYPE_TEMP, 0, "CPU Package", 63.5),
                (HWINFO_SENSOR_TYPE_TEMP, 1, "GPU Temperature", 71.0),
                (2, 0, "CPU Package Voltage", 1.25), // not a temperature
            ],
        );
        let temps = parse_hwinfo_shm(&blob);
        assert_eq!(temps.len(), 1);
        assert_eq!(temps[0].kind, SensorKind::Cpu);
        assert_eq!(temps[0].sensor, "CPU (CPU Package)");
        assert_eq!(temps[0].celsius, 63.5);
    }

    #[test]
    fn rejects_truncated_or_bad_signature_hwinfo_blobs() {
        assert!(parse_hwinfo_shm(&[]).is_empty());
        assert!(parse_hwinfo_shm(&[0u8; 64]).is_empty());
    }

    #[test]
    fn classifies_lhm_and_hwinfo_sensor_names() {
        assert!(is_cpu_temp_sensor(
            "/intelcpu/0/temperature/12",
            "CPU Package"
        ));
        assert!(is_cpu_temp_sensor(
            "/amdcpu/0/temperature/2",
            "Core (Tctl/Tdie)"
        ));
        assert!(!is_cpu_temp_sensor(
            "/gpu-nvidia/0/temperature/0",
            "GPU Core"
        ));
        assert!(!is_cpu_temp_sensor(
            "/lpc/nct6798d/temperature/1",
            "VRM MOS"
        ));
    }
}
