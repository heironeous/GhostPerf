//! Every chart series of the session detail view, kept between frames and
//! extended as samples arrive (Phase 7).
//!
//! The view used to rebuild every series from every sample on every frame.
//! For a finished session that only happens on input, so it never showed;
//! a live session repaints at least every second for as long as it's open,
//! and an hour-long recording is 3600 samples × a dozen series each time.
//! Now each sample is converted once, when it arrives, and the plots borrow
//! the points (`PlotPoints::Borrowed`) instead of being handed fresh copies.

use egui_plot::PlotPoint;
use storage::MetricSample;

use crate::temps::TempSeries;

pub struct ChartData {
    started_at: i64,
    pub cpu: Vec<PlotPoint>,
    /// One series per logical processor, in the agent's order (`CPU 0`,
    /// `CPU 1`, … as Task Manager numbers them). A processor missing from a
    /// sample just has no point there.
    pub cores: Vec<Vec<PlotPoint>>,
    /// Percent of total; samples without memory figures are skipped, and
    /// `mem_mb` (used, total) is pushed with each point, so a point's index
    /// is also its hover text's.
    pub mem: Vec<PlotPoint>,
    pub mem_mb: Vec<(f32, f32)>,
    pub disk_read: Vec<PlotPoint>,
    pub disk_write: Vec<PlotPoint>,
    pub disk_queue: Vec<PlotPoint>,
    pub net_rx: Vec<PlotPoint>,
    pub net_tx: Vec<PlotPoint>,
    pub gpu: Vec<PlotPoint>,
    pub ctx_switches: Vec<PlotPoint>,
    pub page_faults: Vec<PlotPoint>,
    /// CPU performance and its clock, index-aligned like `mem`/`mem_mb`.
    pub perf: Vec<PlotPoint>,
    pub perf_freq_mhz: Vec<f32>,
    pub limit: Vec<PlotPoint>,
    pub temps: TempSeries,
}

impl ChartData {
    pub fn new(started_at: i64, samples: &[MetricSample]) -> Self {
        let mut data = Self {
            started_at,
            cpu: Vec::new(),
            cores: Vec::new(),
            mem: Vec::new(),
            mem_mb: Vec::new(),
            disk_read: Vec::new(),
            disk_write: Vec::new(),
            disk_queue: Vec::new(),
            net_rx: Vec::new(),
            net_tx: Vec::new(),
            gpu: Vec::new(),
            ctx_switches: Vec::new(),
            page_faults: Vec::new(),
            perf: Vec::new(),
            perf_freq_mhz: Vec::new(),
            limit: Vec::new(),
            temps: TempSeries::default(),
        };
        data.append(samples);
        data
    }

    /// The x of a sample: seconds since the session started.
    pub fn x_of(&self, ts: i64) -> f64 {
        (ts - self.started_at) as f64 / 1000.0
    }

    /// Adds `samples`, which must all be newer than any already added.
    pub fn append(&mut self, samples: &[MetricSample]) {
        for m in samples {
            let x = self.x_of(m.ts);
            let p = |y: f64| PlotPoint::new(x, y);
            self.cpu.push(p(m.cpu_pct as f64));
            for (i, &pct) in m.cpu_per_core_pct.iter().enumerate() {
                if i == self.cores.len() {
                    self.cores.push(Vec::new());
                }
                self.cores[i].push(p(pct as f64));
            }
            // Percent of total: the same definition as the agent's
            // `mem_spike` threshold, so its markers sit where this curve
            // crosses it.
            if let Some(pct) = m.mem_used_pct() {
                self.mem.push(p(pct as f64));
                self.mem_mb.push((m.mem_used_mb, m.mem_total_mb()));
            }
            self.disk_read.push(p(m.disk_read_bps));
            self.disk_write.push(p(m.disk_write_bps));
            if let Some(q) = m.disk_queue_len {
                self.disk_queue.push(p(q as f64));
            }
            self.net_rx.push(p(m.net_rx_bps));
            self.net_tx.push(p(m.net_tx_bps));
            if let Some(g) = m.gpu_pct {
                self.gpu.push(p(g as f64));
            }
            self.ctx_switches.push(p(m.context_switches_per_sec));
            self.page_faults.push(p(m.page_faults_per_sec));
            if let Some(perf) = m.cpu_perf {
                self.perf.push(p(perf.perf_pct as f64));
                self.perf_freq_mhz.push(perf.freq_mhz);
                self.limit.push(p(perf.limit_pct as f64));
            }
            self.temps.push(x, &m.temps);
        }
    }
}

/// The part of `points` to draw to show `from_x` onwards (all of it for
/// `None`); see [`first_visible`].
pub fn visible(points: &[PlotPoint], from_x: Option<f64>) -> &[PlotPoint] {
    &points[first_visible(points, from_x)..]
}

/// Where to start drawing `points` (sorted by x) to show `from_x` onwards:
/// the first point at or after it, minus one, so the line enters from the
/// left edge rather than starting partway in.
pub fn first_visible(points: &[PlotPoint], from_x: Option<f64>) -> usize {
    match from_x {
        Some(lo) => points.partition_point(|p| p.x < lo).saturating_sub(1),
        None => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use storage::CpuPerf;

    fn sample(ts: i64) -> MetricSample {
        MetricSample {
            ts,
            cpu_pct: ts as f32,
            cpu_per_core_pct: Vec::new(),
            mem_used_mb: 0.0,
            mem_available_mb: 0.0,
            disk_read_bps: 0.0,
            disk_write_bps: 0.0,
            net_rx_bps: 0.0,
            net_tx_bps: 0.0,
            context_switches_per_sec: 0.0,
            page_faults_per_sec: 0.0,
            gpu_pct: None,
            disk_queue_len: None,
            temps: Vec::new(),
            cpu_perf: None,
            top_processes: Vec::new(),
        }
    }

    #[test]
    fn appending_in_pieces_equals_loading_at_once() {
        let mut samples: Vec<MetricSample> = (1..=6).map(|i| sample(i * 1000)).collect();
        // Optional figures on some samples only, as on a real machine.
        samples[1].mem_used_mb = 100.0;
        samples[1].mem_available_mb = 300.0;
        samples[2].gpu_pct = Some(42.5);
        samples[2].context_switches_per_sec = 12_000.0;
        samples[2].page_faults_per_sec = 340.0;
        samples[3].cpu_perf = Some(CpuPerf {
            freq_mhz: 3600.0,
            perf_pct: 100.0,
            limit_pct: 100.0,
            limit_flags: 0,
        });
        let whole = ChartData::new(0, &samples);
        let mut pieces = ChartData::new(0, &samples[..2]);
        pieces.append(&samples[2..5]);
        pieces.append(&samples[5..]);
        assert_eq!(pieces.cpu, whole.cpu);
        assert_eq!(pieces.mem, whole.mem);
        assert_eq!(pieces.gpu, whole.gpu);
        assert_eq!(pieces.ctx_switches, whole.ctx_switches);
        assert_eq!(pieces.page_faults, whole.page_faults);
        assert_eq!(pieces.perf_freq_mhz, whole.perf_freq_mhz);
        assert_eq!(whole.gpu, [PlotPoint::new(3.0, 42.5)]);
        assert_eq!(whole.ctx_switches[2].y, 12_000.0);
        assert_eq!(whole.page_faults[2].y, 340.0);
        assert_eq!(whole.cpu.len(), 6);
        assert_eq!(whole.cpu[0], PlotPoint::new(1.0, 1000.0));
        // Index-aligned hover data for the filtered series.
        assert_eq!(
            (whole.mem.len(), whole.mem_mb.as_slice()),
            (1, [(100.0, 400.0)].as_slice())
        );
        assert_eq!(whole.mem[0].y, 25.0);
        assert_eq!((whole.perf.len(), whole.perf_freq_mhz.len()), (1, 1));
        assert!(whole.cores.is_empty(), "no per-core figures recorded");
    }

    #[test]
    fn one_series_per_core() {
        let mut samples: Vec<MetricSample> = (1..=3).map(|i| sample(i * 1000)).collect();
        samples[0].cpu_per_core_pct = vec![10.0, 20.0];
        samples[1].cpu_per_core_pct = vec![11.0, 21.0];
        samples[2].cpu_per_core_pct = vec![12.0, 22.0];
        let mut data = ChartData::new(0, &samples[..1]);
        data.append(&samples[1..]);
        let ys: Vec<Vec<f64>> = data
            .cores
            .iter()
            .map(|core| core.iter().map(|p| p.y).collect())
            .collect();
        assert_eq!(ys, vec![vec![10.0, 11.0, 12.0], vec![20.0, 21.0, 22.0]]);
        assert_eq!(data.cores[1][2], PlotPoint::new(3.0, 22.0));
    }

    #[test]
    fn the_visible_part_starts_one_point_before_the_window() {
        let points: Vec<PlotPoint> = (0..10).map(|i| PlotPoint::new(i as f64, 0.0)).collect();
        assert_eq!(first_visible(&points, None), 0);
        assert_eq!(first_visible(&points, Some(4.0)), 3);
        assert_eq!(first_visible(&points, Some(4.5)), 4);
        assert_eq!(first_visible(&points, Some(-1.0)), 0);
        assert_eq!(first_visible(&points, Some(100.0)), 9);
    }
}
