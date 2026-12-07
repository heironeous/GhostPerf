//! Pure parsing and aggregation for Windows `\GPU Engine(*)\Utilization
//! Percentage` PDH counter instances. Kept always-compiled (like `thermal.rs`)
//! so its unit tests run on non-Windows dev builds too.
//!
//! Each PDH instance represents one process's slice of one hardware engine on
//! one adapter, formatted as:
//! `pid_<PID>_luid_<High>_<Low>_phys_<Phys>_eng_<Eng>_engtype_<Type>`.
//! Summing every instance blindly double-counts parallel engines (e.g. 3D +
//! Copy + Video Decode) and mixes multiple adapters (iGPU + dGPU). Matching
//! Task Manager: sum across PIDs sharing the same hardware engine, then take
//! the busiest engine (clamped to 0–100%).

#![cfg_attr(not(windows), allow(dead_code))] // called only by windows_impl; kept compiled for unit tests

use std::collections::HashMap;

/// Strips a leading `pid_<digits>_` prefix from a GPU Engine PDH instance
/// name, leaving the adapter + physical engine identity
/// (`luid_..._phys_..._eng_..._engtype_...`), normalized to ASCII lowercase.
/// Falls back to the full lowercased instance name if the prefix is absent.
pub fn engine_key(instance: &str) -> String {
    let lower = instance.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("pid_") {
        if let Some((digits, suffix)) = rest.split_once('_') {
            if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
                return suffix.to_string();
            }
        }
    }
    lower
}

/// Computes overall GPU utilization (0–100%) from `\GPU Engine(*)\Utilization
/// Percentage` `(instance_name, value)` pairs: sums across PIDs per hardware
/// engine, then returns the maximum across all engines and adapters.
pub fn aggregate_utilization(items: &[(String, f64)]) -> Option<f32> {
    if items.is_empty() {
        return None;
    }
    let mut by_engine: HashMap<String, f64> = HashMap::new();
    for (instance, value) in items {
        if !value.is_finite() || *value < 0.0 {
            continue;
        }
        *by_engine.entry(engine_key(instance)).or_insert(0.0) += *value;
    }
    let peak = by_engine.into_values().reduce(f64::max)?;
    Some(peak.clamp(0.0, 100.0) as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(name: &str, value: f64) -> (String, f64) {
        (name.to_string(), value)
    }

    #[test]
    fn sums_pids_sharing_an_engine_and_takes_max_across_engines() {
        // Two processes share 3D (30 + 25 = 55%); Copy (20%) and Video Decode
        // (15%) run in parallel on the same adapter. Overall GPU% should be
        // 55%, not 90%.
        let items = [
            item(
                "pid_10072_luid_0x00000000_0x0000c46a_phys_0_eng_0_engtype_3D",
                30.0,
            ),
            item(
                "pid_4412_luid_0x00000000_0x0000c46a_phys_0_eng_0_engtype_3d",
                25.0,
            ),
            item(
                "pid_10072_luid_0x00000000_0x0000c46a_phys_0_eng_3_engtype_copy",
                20.0,
            ),
            item(
                "pid_880_luid_0x00000000_0x0000c46a_phys_0_eng_2_engtype_videodecode",
                15.0,
            ),
        ];
        assert_eq!(aggregate_utilization(&items), Some(55.0));
    }

    #[test]
    fn multiple_adapters_do_not_sum_together() {
        // iGPU at 18% and dGPU at 62% should report 62%, not 80%.
        let items = [
            item(
                "pid_100_luid_0x00000000_0x0000aaaa_phys_0_eng_0_engtype_3d",
                18.0,
            ),
            item(
                "pid_200_luid_0x00000000_0x0000bbbb_phys_0_eng_0_engtype_3d",
                62.0,
            ),
        ];
        assert_eq!(aggregate_utilization(&items), Some(62.0));
    }

    #[test]
    fn clamps_per_engine_sum_at_100_and_handles_empty_or_zero() {
        assert_eq!(aggregate_utilization(&[]), None);
        let idle = [item(
            "pid_1_luid_0x00000000_0x0000c46a_phys_0_eng_0_engtype_3d",
            0.0,
        )];
        assert_eq!(aggregate_utilization(&idle), Some(0.0));

        let oversubscribed = [
            item(
                "pid_1_luid_0x00000000_0x0000c46a_phys_0_eng_0_engtype_3d",
                65.0,
            ),
            item(
                "pid_2_luid_0x00000000_0x0000c46a_phys_0_eng_0_engtype_3d",
                50.0,
            ),
        ];
        assert_eq!(aggregate_utilization(&oversubscribed), Some(100.0));
    }

    #[test]
    fn ignores_non_finite_and_negative_readings() {
        let items = [
            item(
                "pid_1_luid_0x00000000_0x0000c46a_phys_0_eng_0_engtype_3d",
                f64::NAN,
            ),
            item(
                "pid_2_luid_0x00000000_0x0000c46a_phys_0_eng_0_engtype_3d",
                -5.0,
            ),
            item(
                "pid_3_luid_0x00000000_0x0000c46a_phys_0_eng_0_engtype_3d",
                12.5,
            ),
        ];
        assert_eq!(aggregate_utilization(&items), Some(12.5));
    }
}
