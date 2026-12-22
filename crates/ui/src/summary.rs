//! The figures across the top of the session view: a few numbers that say
//! how the session went before reading any chart. Computed from the chart
//! series, so a live session's figures move with its charts.

use storage::Event;

use crate::chart_data::ChartData;

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Summary {
    pub avg_cpu: Option<f64>,
    pub peak_cpu: Option<f64>,
    /// Percent of total.
    pub peak_mem: Option<f64>,
    /// Read plus write, bytes per second.
    pub peak_disk: Option<f64>,
    /// Received plus sent, bytes per second.
    pub peak_net: Option<f64>,
    /// Peak GPU utilization, 0–100%, when GPU counters were recorded.
    pub peak_gpu: Option<f64>,
    /// Average FPS when passive ETW FPS tracking recorded frames.
    pub avg_fps: Option<f64>,
    /// Minimum 1% low FPS across the session (worst hitch).
    pub min_fps_1pct_low: Option<f64>,
    /// Hottest real sensor, °C. Sensors that read one fixed value for the
    /// whole session are left out (see `TempSeries::constant_sensors`): a
    /// board's placeholder 28 °C isn't a peak worth showing.
    pub peak_temp: Option<f64>,
}

impl Summary {
    pub fn of(data: &ChartData) -> Self {
        let max = |it: &mut dyn Iterator<Item = f64>| it.reduce(f64::max);
        let min = |it: &mut dyn Iterator<Item = f64>| it.reduce(f64::min);
        let cpu = &data.cpu;
        let avg_cpu =
            (!cpu.is_empty()).then(|| cpu.iter().map(|p| p.y).sum::<f64>() / cpu.len() as f64);
        let avg_fps = (!data.fps.is_empty())
            .then(|| data.fps.iter().map(|p| p.y).sum::<f64>() / data.fps.len() as f64);
        let constant: Vec<String> = data
            .temps
            .constant_sensors()
            .into_iter()
            .map(|(sensor, _)| sensor)
            .collect();
        Self {
            avg_cpu,
            peak_cpu: max(&mut cpu.iter().map(|p| p.y)),
            peak_mem: max(&mut data.mem.iter().map(|p| p.y)),
            // Pushed together, one point per sample each, so index i of one
            // is the same sample as index i of the other.
            peak_disk: max(&mut data
                .disk_read
                .iter()
                .zip(&data.disk_write)
                .map(|(r, w)| r.y + w.y)),
            peak_net: max(&mut data.net_rx.iter().zip(&data.net_tx).map(|(r, t)| r.y + t.y)),
            peak_gpu: max(&mut data.gpu.iter().map(|p| p.y)),
            avg_fps,
            min_fps_1pct_low: min(&mut data.fps_1pct_low.iter().map(|p| p.y)),
            peak_temp: max(&mut data
                .temps
                .lines
                .iter()
                .filter(|(sensor, ..)| !constant.contains(sensor))
                .flat_map(|(_, _, points)| points.iter().map(|p| p.y))),
        }
    }
}

/// How many of each kind of event, in the order kinds first occur.
pub fn event_counts<'a>(events: impl IntoIterator<Item = &'a Event>) -> Vec<(String, usize)> {
    let mut counts: Vec<(String, usize)> = Vec::new();
    for e in events {
        match counts.iter_mut().find(|(kind, _)| *kind == e.kind) {
            Some((_, n)) => *n += 1,
            None => counts.push((e.kind.clone(), 1)),
        }
    }
    counts
}

/// An event kind as people would say it: `cpu_spike` → `CPU spike`.
pub fn event_label(kind: &str) -> String {
    match kind {
        "stall" => "Stall".into(),
        "system_sleep" => "System sleep".into(),
        "bookmark" => "Bookmark".into(),
        "frametime_spike" => "Frametime spike".into(),
        "cpu_spike" => "CPU spike".into(),
        "mem_spike" => "Memory spike".into(),
        "temp_spike" => "Temperature spike".into(),
        "cpu_throttle" => "CPU throttling".into(),
        "eventlog_critical" => "Event Log: critical".into(),
        "eventlog_error" => "Event Log: error".into(),
        "eventlog_warning" => "Event Log: warning".into(),
        other => other.replace('_', " "),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use storage::{MetricSample, SensorKind, TempReading};

    fn sample(ts: i64, cpu: f32, read: f64, write: f64, temp: Option<f32>) -> MetricSample {
        MetricSample {
            ts,
            cpu_pct: cpu,
            cpu_per_core_pct: Vec::new(),
            mem_used_mb: 250.0,
            mem_available_mb: 750.0,
            disk_read_bps: read,
            disk_write_bps: write,
            net_rx_bps: 0.0,
            net_tx_bps: 0.0,
            context_switches_per_sec: 0.0,
            page_faults_per_sec: 0.0,
            gpu_pct: None,
            disk_queue_len: None,
            temps: temp
                .map(|c| {
                    vec![TempReading {
                        sensor: "GPU".into(),
                        kind: SensorKind::Gpu,
                        celsius: c,
                    }]
                })
                .unwrap_or_default(),
            cpu_perf: None,
            fps: None,
            frametime_p99_ms: None,
            top_processes: Vec::new(),
        }
    }

    #[test]
    fn averages_and_peaks() {
        let mut s1 = sample(1000, 10.0, 100.0, 50.0, Some(60.0));
        s1.gpu_pct = Some(15.0);
        let mut s2 = sample(2000, 30.0, 0.0, 400.0, Some(71.5));
        s2.gpu_pct = Some(78.0);
        let data = ChartData::new(0, &[s1, s2]);
        let s = Summary::of(&data);
        assert_eq!(s.avg_cpu, Some(20.0));
        assert_eq!(s.peak_cpu, Some(30.0));
        assert_eq!(s.peak_mem, Some(25.0));
        assert_eq!(s.peak_disk, Some(400.0), "read and write of one sample");
        assert_eq!(s.peak_net, Some(0.0));
        assert_eq!(s.peak_gpu, Some(78.0));
        assert_eq!(s.peak_temp, Some(71.5));
    }

    #[test]
    fn nothing_recorded_is_none() {
        assert_eq!(Summary::of(&ChartData::new(0, &[])), Summary::default());
    }

    #[test]
    fn counts_events_by_kind_in_first_seen_order() {
        let event = |kind: &str| Event {
            id: 0,
            session_id: 1,
            ts: 0,
            kind: kind.into(),
            value: 0.0,
            detail: None,
        };
        let events = [event("stall"), event("cpu_spike"), event("stall")];
        assert_eq!(
            event_counts(&events),
            vec![("stall".to_string(), 2), ("cpu_spike".to_string(), 1)]
        );
        assert_eq!(event_label("cpu_spike"), "CPU spike");
        assert_eq!(event_label("some_new_kind"), "some new kind");
    }
}
