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
    /// True once any sample records a non-zero reading, so `ChartKind::unavailable`
    /// is O(1) instead of scanning multi-hour legacy sessions on every frame.
    pub has_ctx_switches: bool,
    pub has_page_faults: bool,
    /// CPU performance and its clock, index-aligned like `mem`/`mem_mb`.
    pub perf: Vec<PlotPoint>,
    pub perf_freq_mhz: Vec<f32>,
    pub limit: Vec<PlotPoint>,
    /// Live FPS and 1% low FPS (`1000 / frametime_p99_ms`) from passive ETW.
    pub fps: Vec<PlotPoint>,
    pub fps_1pct_low: Vec<PlotPoint>,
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
            has_ctx_switches: false,
            has_page_faults: false,
            perf: Vec::new(),
            perf_freq_mhz: Vec::new(),
            limit: Vec::new(),
            fps: Vec::new(),
            fps_1pct_low: Vec::new(),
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
            self.has_ctx_switches |= m.context_switches_per_sec != 0.0;
            self.page_faults.push(p(m.page_faults_per_sec));
            self.has_page_faults |= m.page_faults_per_sec != 0.0;
            if let Some(perf) = m.cpu_perf {
                self.perf.push(p(perf.perf_pct as f64));
                self.perf_freq_mhz.push(perf.freq_mhz);
                self.limit.push(p(perf.limit_pct as f64));
            }
            if let Some(fps) = m.fps {
                self.fps.push(p(fps as f64));
            }
            if let Some(p99_ms) = m.frametime_p99_ms.filter(|&v| v > 0.0) {
                self.fps_1pct_low.push(p(1000.0 / p99_ms as f64));
            }
            self.temps.push(x, &m.temps);
        }
    }
}

/// Either a zero-copy slice of the original points (when the visible window
/// already fits within the pixel budget) or a min/max-bucketed downsampled
/// copy paired with each emitted point's original index (so aligned hover
/// metadata like `mem_mb` / `perf_freq_mhz` still resolves accurately).
#[derive(Debug, Clone, PartialEq)]
pub enum SeriesSlice<'a> {
    Borrowed {
        points: &'a [PlotPoint],
        start: usize,
    },
    Downsampled {
        points: Vec<PlotPoint>,
        orig_indices: Vec<usize>,
    },
}

impl<'a> SeriesSlice<'a> {
    pub fn points(&self) -> &[PlotPoint] {
        match self {
            SeriesSlice::Borrowed { points, .. } => points,
            SeriesSlice::Downsampled { points, .. } => points,
        }
    }

    /// Converts to `egui_plot::PlotPoints` without copying: borrows when
    /// un-downsampled, moves the already-allocated `Vec` when downsampled.
    pub fn into_plot_points(self) -> egui_plot::PlotPoints<'a> {
        match self {
            SeriesSlice::Borrowed { points, .. } => egui_plot::PlotPoints::Borrowed(points),
            SeriesSlice::Downsampled { points, .. } => egui_plot::PlotPoints::Owned(points),
        }
    }

    /// Maps an index in [`Self::points`] back to its index in the full series.
    pub fn orig_index(&self, plotted_index: usize) -> Option<usize> {
        match self {
            SeriesSlice::Borrowed { points, start } => {
                (plotted_index < points.len()).then_some(start + plotted_index)
            }
            SeriesSlice::Downsampled { orig_indices, .. } => {
                orig_indices.get(plotted_index).copied()
            }
        }
    }
}

/// Bucket budget for min/max downsampling given the plot's inner width in UI
/// points: one bucket per ~2 pt (emitting up to 2 vertices per bucket, i.e.
/// ~1 vertex per UI point) clamped to `[150, 1000]`.
pub fn buckets_for_width(plot_width_pt: f32) -> usize {
    if !plot_width_pt.is_finite() || plot_width_pt <= 0.0 {
        return 400;
    }
    (plot_width_pt / 2.0).ceil().clamp(150.0, 1000.0) as usize
}

/// Inclusive index window `(start, end)` (with `end` exclusive) covering
/// `x_range` with one point of margin on each side so lines enter and exit
/// cleanly at the plot edges.
pub fn visible_bounds(points: &[PlotPoint], x_range: Option<(f64, f64)>) -> (usize, usize) {
    if points.is_empty() {
        return (0, 0);
    }
    let Some((a, b)) = x_range else {
        return (0, points.len());
    };
    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
    let start = points.partition_point(|p| p.x < lo).saturating_sub(1);
    let end = (points.partition_point(|p| p.x <= hi) + 1).min(points.len());
    (start, end.max(start))
}

/// Slices `points` (sorted by `x`) to `x_range` and applies min/max-bucket
/// downsampling when the visible slice exceeds `max_buckets * 2 + 2` points.
///
/// Each bucket emits its exact minimum and maximum `y` points in chronological
/// order (plus the exact first and last visible points), guaranteeing that
/// short spikes and troughs are never averaged away even when a multi-hour
/// recording is zoomed all the way out.
pub fn downsample_visible(
    points: &[PlotPoint],
    x_range: Option<(f64, f64)>,
    max_buckets: usize,
) -> SeriesSlice<'_> {
    let (start, end) = visible_bounds(points, x_range);
    let slice = &points[start..end];
    let buckets = max_buckets.max(1);
    if slice.len() <= buckets.saturating_mul(2).saturating_add(2) {
        return SeriesSlice::Borrowed {
            points: slice,
            start,
        };
    }

    let n = slice.len();
    let interior = n - 2;
    let capacity = buckets.saturating_mul(2).saturating_add(2);
    let mut out_points = Vec::with_capacity(capacity);
    let mut out_indices = Vec::with_capacity(capacity);

    out_points.push(slice[0]);
    out_indices.push(start);

    for b in 0..buckets {
        let b_start = 1 + (b * interior) / buckets;
        let b_end = 1 + ((b + 1) * interior) / buckets;
        if b_start >= b_end {
            continue;
        }
        let mut min_i = b_start;
        let mut max_i = b_start;
        let mut min_y = slice[b_start].y;
        let mut max_y = slice[b_start].y;
        for (offset, p) in slice[b_start + 1..b_end].iter().enumerate() {
            let idx = b_start + 1 + offset;
            if p.y.total_cmp(&min_y).is_lt() {
                min_y = p.y;
                min_i = idx;
            }
            if p.y.total_cmp(&max_y).is_gt() {
                max_y = p.y;
                max_i = idx;
            }
        }
        if min_i < max_i {
            out_points.push(slice[min_i]);
            out_indices.push(start + min_i);
            out_points.push(slice[max_i]);
            out_indices.push(start + max_i);
        } else if max_i < min_i {
            out_points.push(slice[max_i]);
            out_indices.push(start + max_i);
            out_points.push(slice[min_i]);
            out_indices.push(start + min_i);
        } else {
            out_points.push(slice[min_i]);
            out_indices.push(start + min_i);
        }
    }

    out_points.push(slice[n - 1]);
    out_indices.push(start + n - 1);

    SeriesSlice::Downsampled {
        points: out_points,
        orig_indices: out_indices,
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
            fps: None,
            frametime_p99_ms: None,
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
    fn visible_bounds_include_one_margin_point_on_each_side() {
        let points: Vec<PlotPoint> = (0..10).map(|i| PlotPoint::new(i as f64, 0.0)).collect();
        assert_eq!(visible_bounds(&points, None), (0, 10));
        assert_eq!(visible_bounds(&points, Some((4.0, 6.0))), (3, 8));
        assert_eq!(visible_bounds(&points, Some((4.5, 5.5))), (4, 7));
        assert_eq!(visible_bounds(&points, Some((-5.0, -1.0))), (0, 1));
        assert_eq!(visible_bounds(&points, Some((100.0, 200.0))), (9, 10));
        assert_eq!(visible_bounds(&[], Some((0.0, 10.0))), (0, 0));
    }

    #[test]
    fn downsample_visible_borrows_without_allocating_when_within_budget() {
        let points: Vec<PlotPoint> = (0..20)
            .map(|i| PlotPoint::new(i as f64, i as f64))
            .collect();
        let series = downsample_visible(&points, Some((5.0, 10.0)), 100);
        assert!(matches!(series, SeriesSlice::Borrowed { start: 4, .. }));
        assert_eq!(series.points().len(), 8); // x = 4..=11
        assert_eq!(series.orig_index(0), Some(4));
        assert_eq!(series.orig_index(7), Some(11));
        assert_eq!(series.orig_index(8), None);
    }

    #[test]
    fn downsample_visible_preserves_spikes_troughs_endpoints_and_orig_indices() {
        // Simulate a 4-hour 1 Hz session (14,400 samples) with a single-sample
        // 100% spike and a single-sample 0% trough buried in the middle.
        let mut points: Vec<PlotPoint> = (0..14_400)
            .map(|i| PlotPoint::new(i as f64, 25.0 + (i % 7) as f64))
            .collect();
        points[5_432].y = 100.0;
        points[9_876].y = 0.0;

        let buckets = 200;
        let series = downsample_visible(&points, None, buckets);
        assert!(matches!(series, SeriesSlice::Downsampled { .. }));
        let out = series.points();
        assert!(out.len() <= buckets * 2 + 2);
        assert_eq!(out.first().copied(), Some(points[0]));
        assert_eq!(out.last().copied(), Some(points[14_399]));

        // Monotonic x and exact original index mapping for every emitted point.
        for (i, p) in out.iter().enumerate() {
            let orig = series.orig_index(i).expect("every point has an orig index");
            assert_eq!(points[orig], *p);
            if i > 0 {
                assert!(p.x > out[i - 1].x, "x must stay strictly increasing");
            }
        }
        assert!(
            out.contains(&points[5_432]),
            "single-sample spike must survive downsampling"
        );
        assert!(
            out.contains(&points[9_876]),
            "single-sample trough must survive downsampling"
        );

        // Zooming into a 60 s window around the spike drops back to raw points.
        let zoomed = downsample_visible(&points, Some((5_400.0, 5_460.0)), buckets);
        assert!(matches!(zoomed, SeriesSlice::Borrowed { .. }));
        assert!(zoomed.points().contains(&points[5_432]));
    }
}
