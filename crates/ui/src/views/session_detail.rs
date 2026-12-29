use std::time::{Duration, Instant};

use egui::{Color32, RichText};
use egui_plot::{HoverPosition, Line, Plot, PlotPoint, Span, VLine};
use storage::{Event, MetricSample, NewEvent, PendingData, Session};

use crate::agent_link::AgentLink;
use crate::app::Action;
use crate::chart_data::{buckets_for_width, downsample_visible, ChartData, SeriesSlice};
use crate::data::Db;
use crate::export;
use crate::format::{
    format_celsius, format_datetime, format_duration, format_fps, format_mb, format_mhz,
    format_pct, format_per_sec, format_queue, format_rate, format_wall_time,
};
use crate::live;
use crate::process_agg::{aggregate_processes, sort_processes, ProcessAgg, ProcessSort};
use crate::summary::{event_counts, event_label, Summary};
use crate::theme;
use crate::views::confirm_delete::{self, Choice};
use crate::views::trailing::Trailing;

/// How often a live view reads the database when no `tail` has come in
/// (the agent isn't answering, or answers without new data). Cheap: two
/// indexed queries for rows it doesn't have yet.
const LIVE_DB_POLL: Duration = Duration::from_secs(1);

/// At most how often a live session's per-process table is re-aggregated
/// as samples arrive. It walks every process of every sample in the
/// selection (or the whole session), which for a long recording is far
/// more work than drawing the charts.
const PROCESS_TABLE_REFRESH: Duration = Duration::from_secs(1);

/// The process table lists this many until "Show all" is clicked. A busy
/// machine has a hundred or more, which made the page mostly table.
const PROCESS_ROWS_SHOWN: usize = 10;

/// The events table lists this many until "Show all" is clicked.
const EVENTS_ROWS_SHOWN: usize = 15;

/// Half-width (seconds) of the process-table selection and chart zoom applied
/// when clicking an event row in the Events table.
const EVENT_SELECT_HALF_SECS: f64 = 10.0;
const EVENT_ZOOM_HALF_SECS: f64 = 30.0;

/// Minimum width (seconds) of a brush selection on the timeline before we
/// treat it as a real range and zoom the charts to it, so a tiny click or
/// 1-pixel twitch doesn't collapse the charts to a zero-width sliver.
const MIN_TIMELINE_SELECTION_SECS: f64 = 0.05;

/// The per-process table's rows, and what they were computed from.
struct ProcessTable {
    sample_count: usize,
    selection: Option<(f64, f64)>,
    sort: ProcessSort,
    sort_desc: bool,
    computed_at: Instant,
    rows: Vec<ProcessAgg>,
}

/// What a view of a session that's still recording keeps between polls
/// (Phase 7). Gone once the session has ended and its last data (including
/// the Event Log entries correlated at stop) has been read.
struct LiveFeed {
    /// Highest event id read from the database: events aren't written in
    /// `ts` order, so new ones are found by id (see `Store::events_for_session_after`).
    last_event_id: i64,
    /// The agent's buffered events from its latest `tail`, kept so they can
    /// be re-checked against the database on every poll and dropped once
    /// written.
    buffered_events: Vec<NewEvent>,
    /// `buffered_events` that aren't in `DetailView::events` yet: drawn on
    /// the charts with the rest.
    pending_events: Vec<Event>,
    last_poll: Instant,
}

/// One y-axis width (ui points) for every chart *and* the timeline strip.
/// `egui_plot` otherwise sizes each plot's y-axis to its own tick labels
/// ("100" vs "20000000"), so each plot area started at a different x and
/// the same timestamp was drawn up to ~50 px apart from one chart to the
/// next (measured on the first Windows run), which defeats reading down
/// the stack. The axis still grows if a label is wider than this, so the
/// `format_*` label functions are kept short enough to fit (see the
/// `format` tests).
const Y_AXIS_WIDTH: f32 = 72.0;
const PLOT_HEIGHT: f32 = 120.0;
const TIMELINE_HEIGHT: f32 = 48.0;

const DISK_QUEUE_HINT: &str = "Average number of disk requests waiting or in service, \
    all physical disks. Sustained values above about 2 per disk mean I/O is backing up, \
    even when the byte rates look low.";
const CPU_PERF_HINT: &str = "Performance: the CPU's speed relative to its base clock \
    (over 100% is turbo; the clock is on hover). Limit: the most the CPU is currently \
    allowed, 100% when nothing holds it back. A limit dropping under load is the CPU \
    throttling for heat or power (marked as CPU throttling). Windows doesn't say which.";
const TEMP_HINT: &str = "Every readable temperature sensor: GPUs (as Task Manager reads \
    them), ACPI thermal zones (motherboard/chassis), and CPU die temperature when HWiNFO64 \
    shared memory or LibreHardwareMonitor WMI is running.";
const CPU_HINT: &str = "Whole-machine CPU use. Tick \"Per core\" to add a line for each \
    logical processor; hover one to see which (CPU 0, CPU 1, … as Task Manager numbers \
    them).";

const PERF_SERIES: &str = "Performance";
const MEM_SERIES: &str = "Memory";

/// The name of every line of the CPU chart's per-processor series. One
/// name for all of them; the hover text tells them apart instead
/// (`cpu_hover_label`).
const PER_CORE_SERIES: &str = "Per core";

/// Muted and thin, so the total stays the line that stands out.
const PER_CORE_COLOR: Color32 = Color32::from_rgb(0x4a, 0x5a, 0x74);

/// The charts the view can show, in page order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChartKind {
    Cpu,
    Memory,
    Disk,
    Network,
    Gpu,
    Fps,
    CpuSpeed,
    DiskQueue,
    Temperature,
    ContextSwitches,
    PageFaults,
}

const CHARTS: [ChartKind; 11] = [
    ChartKind::Cpu,
    ChartKind::Memory,
    ChartKind::Disk,
    ChartKind::Network,
    ChartKind::Gpu,
    ChartKind::Fps,
    ChartKind::CpuSpeed,
    ChartKind::DiskQueue,
    ChartKind::Temperature,
    ChartKind::ContextSwitches,
    ChartKind::PageFaults,
];

/// Which charts are on, indexed like `CHARTS`. The four that say what the
/// machine was doing; the others are for digging into a specific question
/// (GPU, FPS, throttling, I/O backing up, heat, scheduler/memory churn) and
/// are a click away.
type ShownCharts = [bool; 11];
const DEFAULT_SHOWN: ShownCharts = [
    true, true, true, true, false, false, false, false, false, false, false,
];

impl ChartKind {
    fn index(self) -> usize {
        CHARTS.iter().position(|&k| k == self).unwrap_or(0)
    }

    fn title(self) -> &'static str {
        match self {
            ChartKind::Cpu => "CPU",
            ChartKind::Memory => "Memory",
            ChartKind::Disk => "Disk",
            ChartKind::Network => "Network",
            ChartKind::Gpu => "GPU",
            ChartKind::Fps => "FPS",
            ChartKind::CpuSpeed => "CPU speed",
            ChartKind::DiskQueue => "Disk queue",
            ChartKind::Temperature => "Temperature",
            ChartKind::ContextSwitches => "Context switches",
            ChartKind::PageFaults => "Page faults",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            ChartKind::Cpu => CPU_HINT,
            ChartKind::Memory => "Memory in use, as a percentage of total (megabytes on hover)",
            ChartKind::Disk => "Bytes read and written per second, all processes",
            ChartKind::Network => "Bytes received and sent per second, all adapters",
            ChartKind::Gpu => "Peak GPU engine utilization across adapters (as in Task Manager)",
            ChartKind::Fps => {
                "Foreground FPS and 1% low FPS captured passively via Windows DXGI ETW (no DLL \
                 injection)"
            }
            ChartKind::CpuSpeed => CPU_PERF_HINT,
            ChartKind::DiskQueue => DISK_QUEUE_HINT,
            ChartKind::Temperature => TEMP_HINT,
            ChartKind::ContextSwitches => {
                "System-wide thread context switches per second; sudden jumps often accompany \
                 lock contention or interrupt/DPC storms"
            }
            ChartKind::PageFaults => {
                "System-wide memory page faults per second (soft + hard); sustained spikes \
                 indicate heavy allocation churn or paging pressure"
            }
        }
    }

    /// Why the chart can't be shown for this session, or `None` if it can.
    /// Sessions recorded before a figure existed, or on a machine without
    /// the counter or sensor, have none, and an empty chart would only look
    /// like a recording fault.
    fn unavailable(self, data: &ChartData) -> Option<&'static str> {
        match self {
            ChartKind::Gpu if data.gpu.is_empty() => Some(
                "Not recorded: the Windows GPU Engine counter couldn't be read, or this session \
                 predates it.",
            ),
            ChartKind::Fps if data.fps.is_empty() => Some(
                "Not recorded: passive ETW FPS tracking was disabled, lacked Performance Log Users \
                 permission, or no 3D app was presenting.",
            ),
            ChartKind::CpuSpeed if data.perf.is_empty() => Some(
                "Not recorded: Windows' processor performance counters couldn't be read, or \
                 this session predates them.",
            ),
            ChartKind::DiskQueue if data.disk_queue.is_empty() => Some(
                "Not recorded: the disk queue counter couldn't be read, or this session \
                 predates it.",
            ),
            ChartKind::Temperature if data.temps.lines.is_empty() => Some(
                "Not recorded: no temperature sensor was readable, or this session predates \
                 temperatures.",
            ),
            ChartKind::ContextSwitches if !data.has_ctx_switches => {
                Some("Not recorded: no context-switch readings in this session.")
            }
            ChartKind::PageFaults if !data.has_page_faults => {
                Some("Not recorded: no page-fault readings in this session.")
            }
            _ => None,
        }
    }
}

/// Which charts are on, kept in egui's memory rather than the view, so the
/// choice carries over to the next session opened.
fn shown_charts_id() -> egui::Id {
    egui::Id::unique("ghostperf-shown-charts")
}

/// Stable `Plot` ID for a chart in a session, so `chart_controls` can inspect
/// whether any chart has been panned/zoomed and `Reset zoom` can clear hidden
/// charts' memory too.
fn chart_plot_id(session_id: i64, kind: ChartKind) -> egui::Id {
    egui::Id::unique(("ghostperf-chart", session_id, kind.title()))
}

fn timeline_plot_id(session_id: i64) -> egui::Id {
    egui::Id::unique(("ghostperf-timeline", session_id))
}

/// Discards the current pass so egui immediately re-runs layout/paint within
/// the same frame (e.g. when a lower chart or the timeline changes the shared
/// x range after upper charts already drew). Falls back to `request_repaint`
/// if `max_passes` is already exhausted.
fn request_sync_pass(ctx: &egui::Context, reason: &'static str) {
    ctx.request_discard(reason);
    if !ctx.will_discard() {
        ctx.request_repaint();
    }
}

/// Full-session x span `(first_x, last_x)` with a minimum 1 s width so
/// single-sample sessions still have a valid non-empty plot range.
fn session_x_range(data: &ChartData) -> Option<(f64, f64)> {
    let first = data.cpu.first()?.x;
    let last = data.cpu.last()?.x;
    Some((first, last.max(first + 1.0)))
}

/// Orders `(start, end)`, clamps to `session_x` when known, and ignores
/// sub-threshold ranges so an accidental click doesn't zoom to zero width.
fn timeline_selection_range(
    start: f64,
    end: f64,
    session_x: Option<(f64, f64)>,
) -> Option<(f64, f64)> {
    let (mut lo, mut hi) = if start <= end {
        (start, end)
    } else {
        (end, start)
    };
    if let Some((min_x, max_x)) = session_x {
        lo = lo.clamp(min_x, max_x);
        hi = hi.clamp(min_x, max_x);
    }
    (hi - lo >= MIN_TIMELINE_SELECTION_SECS).then_some((lo, hi))
}

/// Formats a chart hover timestamp showing both wall-clock time (`HH:MM:SS`)
/// and elapsed seconds since session start (`+16.0 s`).
fn format_hover_time(started_at: i64, x_secs: f64) -> String {
    let ts_ms = started_at + (x_secs * 1000.0).round() as i64;
    format!("{} (+{x_secs:.1} s)", format_wall_time(ts_ms))
}

/// The CPU chart's hover. Every per-processor line has the same name, so
/// which processor it is comes from finding the point under the cursor in
/// `cores`: `CPU 3: 45%`, or `CPU 3, CPU 7: 45%` when lines meet there.
fn cpu_hover_label(
    pos: &HoverPosition<'_>,
    started_at: i64,
    cores: &[Vec<PlotPoint>],
    event_kinds: &[String],
) -> Option<String> {
    if let HoverPosition::NearDataPoint {
        plot_name,
        position,
        ..
    } = pos
    {
        if *plot_name == PER_CORE_SERIES {
            let names: Vec<String> = cores
                .iter()
                .enumerate()
                .filter(|(_, points)| {
                    let i = points.partition_point(|p| p.x < position.x);
                    points
                        .get(i)
                        .is_some_and(|p| p.x == position.x && p.y == position.y)
                })
                .map(|(i, _)| format!("CPU {i}"))
                .collect();
            if !names.is_empty() {
                return Some(format!(
                    "{}: {}\n{}",
                    names.join(", "),
                    format_pct(position.y),
                    format_hover_time(started_at, position.x)
                ));
            }
        }
    }
    hover_label(pos, started_at, format_pct, event_kinds)
}

/// Y grid step sizes for `egui_plot::uniform_grid_spacer`: the smallest of
/// 1, 2, 10, 20, 100, 200, … that's at least `base_step_size` (the plot-unit
/// size of `egui_plot`'s minimum grid spacing), plus the next two.
///
/// Replaces `egui_plot`'s default powers-of-10 grid, whose levels are 10×
/// apart. Tick labels are only drawn where marks are > 20 pt apart, so at
/// some zoom levels the 10s were too dense to label and the 100s were all
/// out of view, and the axis showed no labels at all (box-zooming the CPU
/// chart to ~15–88% did exactly that on the first Windows run). Here
/// consecutive levels are at most 5× apart, so one of them always lands in
/// a labelable spacing. Each step is a multiple of the previous one, so the
/// grid lines still nest evenly.
fn nice_grid_steps(input: egui_plot::GridInput) -> [f64; 3] {
    let base = input.base_step_size.abs().max(f64::MIN_POSITIVE);
    let next = |s: f64| {
        let mantissa = s / 10f64.powi(s.log10().floor() as i32);
        if mantissa < 1.5 {
            s * 2.0
        } else {
            s * 5.0
        }
    };
    let mut step = 10f64.powi(base.log10().floor() as i32);
    while step < base {
        step = next(step);
    }
    let s1 = next(step);
    [step, s1, next(s1)]
}

/// Hover text: series name and value in its unit, then the time. Event
/// markers (`VLine`s, named after their kind) get what happened and when:
/// the "value" of a vertical line is only wherever the cursor happens to be.
fn hover_label(
    pos: &HoverPosition<'_>,
    started_at: i64,
    fmt: fn(f64) -> String,
    event_kinds: &[String],
) -> Option<String> {
    Some(match pos {
        HoverPosition::NearDataPoint {
            plot_name,
            position,
            ..
        } if event_kinds.iter().any(|k| k == plot_name) => {
            format!(
                "{}\n{}",
                event_label(plot_name),
                format_hover_time(started_at, position.x)
            )
        }
        HoverPosition::NearDataPoint {
            plot_name,
            position,
            ..
        } => format!(
            "{plot_name}: {}\n{}",
            fmt(position.y),
            format_hover_time(started_at, position.x)
        ),
        HoverPosition::Elsewhere { position } => {
            format!(
                "{}\n{}",
                fmt(position.y),
                format_hover_time(started_at, position.x)
            )
        }
    })
}

/// The memory chart plots percent of total, so the absolute figures live in
/// its hover text: `Memory: 35% (22848 MB of 65329 MB)`. `mem_series` maps
/// the plotted point `index` back to its index in `all_mem_mb` even when the
/// series is sliced or downsampled.
fn mem_hover_label(
    pos: &HoverPosition<'_>,
    started_at: i64,
    mem_series: &SeriesSlice<'_>,
    all_mem_mb: &[(f32, f32)],
    event_kinds: &[String],
) -> Option<String> {
    if let HoverPosition::NearDataPoint {
        plot_name,
        position,
        index,
    } = pos
    {
        if *plot_name == MEM_SERIES {
            if let Some(&(used, total)) = mem_series
                .orig_index(*index)
                .and_then(|orig| all_mem_mb.get(orig))
            {
                return Some(format!(
                    "{MEM_SERIES}: {} ({} of {})\n{}",
                    format_pct(position.y),
                    format_mb(used as f64),
                    format_mb(total as f64),
                    format_hover_time(started_at, position.x)
                ));
            }
        }
    }
    hover_label(pos, started_at, format_pct, event_kinds)
}

/// The CPU performance chart's hover adds the clock behind the percentage:
/// `Performance: 107% (3.85 GHz)`. `perf_series` maps the plotted `index` back
/// to `all_freq_mhz`, as in [`mem_hover_label`].
fn perf_hover_label(
    pos: &HoverPosition<'_>,
    started_at: i64,
    perf_series: &SeriesSlice<'_>,
    all_freq_mhz: &[f32],
    event_kinds: &[String],
) -> Option<String> {
    if let HoverPosition::NearDataPoint {
        plot_name,
        position,
        index,
    } = pos
    {
        if *plot_name == PERF_SERIES {
            if let Some(&mhz) = perf_series
                .orig_index(*index)
                .and_then(|orig| all_freq_mhz.get(orig))
            {
                return Some(format!(
                    "{PERF_SERIES}: {} ({})\n{}",
                    format_pct(position.y),
                    format_mhz(mhz as f64),
                    format_hover_time(started_at, position.x)
                ));
            }
        }
    }
    hover_label(pos, started_at, format_pct, event_kinds)
}

/// Formats an event's numeric `value` in its natural unit for the Events table.
fn format_event_value(kind: &str, value: f64) -> String {
    match kind {
        "stall" | "frametime_spike" => {
            if value >= 1000.0 {
                format!("{:.2} s", value / 1000.0)
            } else {
                format!("{value:.0} ms")
            }
        }
        "system_sleep" => format_duration(0, Some(value.round().max(0.0) as i64)),
        "bookmark" => "—".to_string(),
        "cpu_spike" | "mem_spike" | "cpu_throttle" => format!("{value:.1}%"),
        "temp_spike" => format!("{value:.1} °C"),
        k if k.starts_with("eventlog_") => "—".to_string(),
        _ => format!("{value:.1}"),
    }
}

/// Computes `(chart_zoom_x, process_selection_x)` in seconds-since-start when
/// focusing an event at `event_x` within a session ending at `session_end_x`.
fn event_focus_window(event_x: f64, session_end_x: f64) -> ((f64, f64), (f64, f64)) {
    let end = session_end_x.max(event_x).max(1.0);
    let clamp = |half: f64| {
        let lo = (event_x - half).max(0.0);
        let hi = (event_x + half).min(end).max(lo + 1.0);
        (lo, hi)
    };
    (clamp(EVENT_ZOOM_HALF_SECS), clamp(EVENT_SELECT_HALF_SECS))
}

/// Filters `events` to `kind_filter` (or all if `None`), sorted chronologically.
fn filter_events<'a>(
    events: impl IntoIterator<Item = &'a Event>,
    kind_filter: Option<&str>,
) -> Vec<&'a Event> {
    let mut out: Vec<&'a Event> = events
        .into_iter()
        .filter(|e| kind_filter.is_none_or(|k| e.kind == k))
        .collect();
    out.sort_by_key(|e| (e.ts, e.id));
    out
}

/// Formats a signed memory delta in MB (`+124 MB`, `-12 MB`, `0 MB`).
fn format_signed_mb(delta_mb: f32) -> String {
    let rounded = delta_mb.round() as i64;
    if rounded > 0 {
        format!("+{rounded} MB")
    } else {
        format!("{rounded} MB")
    }
}

/// Formats an optional signed integer delta (`+420`, `-3`, `0`, or `—`).
fn format_signed_count(delta: Option<i64>) -> String {
    match delta {
        Some(v) if v > 0 => format!("+{v}"),
        Some(v) => v.to_string(),
        None => "—".to_string(),
    }
}

/// Color per event `kind`, shared between the chart markers and the
/// summary's key so a stall always looks like a stall across the view.
fn event_color(kind: &str) -> Color32 {
    match kind {
        "stall" => theme::WARN,
        "system_sleep" => Color32::from_rgb(0x7c, 0x93, 0xb8),
        "bookmark" => theme::GOOD,
        "frametime_spike" => Color32::from_rgb(0xff, 0x5c, 0x8a),
        "cpu_spike" => theme::BAD,
        "mem_spike" => Color32::from_rgb(0xc0, 0x7b, 0xf2),
        "temp_spike" => Color32::from_rgb(0xff, 0x7a, 0x45),
        "cpu_throttle" => Color32::from_rgb(0x4f, 0xc8, 0xd6),
        k if k.starts_with("eventlog_") => theme::MUTED,
        _ => Color32::LIGHT_BLUE,
    }
}

/// Green, amber or red for a reading against two thresholds.
fn level_color(value: f64, warn: f64, bad: f64) -> Color32 {
    if value >= bad {
        theme::BAD
    } else if value >= warn {
        theme::WARN
    } else {
        theme::TEXT
    }
}

/// A chart's main line: the accent color, with the area under it lightly
/// filled when it's the chart's only line.
fn main_line<'a>(
    name: &str,
    points: impl Into<egui_plot::PlotPoints<'a>>,
    filled: bool,
) -> Line<'a> {
    let line = Line::new(name, points).color(theme::ACCENT).width(1.6);
    if filled {
        line.fill(0.0).fill_alpha(0.12)
    } else {
        line
    }
}

fn second_line<'a>(name: &str, points: impl Into<egui_plot::PlotPoints<'a>>) -> Line<'a> {
    Line::new(name, points).color(theme::SECOND).width(1.4)
}

/// A chart's title row: its name (with `hint` on hover), a key for each
/// line, and `right` at the far end.
fn chart_header(
    ui: &mut egui::Ui,
    kind: ChartKind,
    keys: &[(&str, Color32)],
    right: impl FnOnce(&mut egui::Ui),
) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(kind.title()).strong())
            .on_hover_text(kind.hint());
        for (name, color) in keys {
            ui.add_space(4.0);
            ui.label(RichText::new("●").small().color(*color));
            ui.label(theme::caption(*name));
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), right);
    });
}

/// One figure in the summary row: a caption over a large value.
struct Stat {
    caption: &'static str,
    value: String,
    color: Color32,
    hint: String,
}

const STAT_MIN_WIDTH: f32 = 140.0;
const STAT_HEIGHT: f32 = 62.0;
const STAT_GAP: f32 = 10.0;

/// The summary figures as tiles of equal width across the page, wrapping
/// to more rows when the window is narrow. Painted at a size worked out
/// up front: egui can't wrap a framed group (it only learns the group's
/// width after placing it), and unwrapped they pushed the whole page wider
/// than a small window.
fn stat_tiles(ui: &mut egui::Ui, stats: &[Stat]) {
    let width = ui.available_width();
    let per_row = (((width + STAT_GAP) / (STAT_MIN_WIDTH + STAT_GAP)).floor() as usize)
        .clamp(1, stats.len().max(1));
    let tile_w = (width - STAT_GAP * (per_row - 1) as f32) / per_row as f32;
    for row in stats.chunks(per_row) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = STAT_GAP;
            for stat in row {
                let (rect, response) =
                    ui.allocate_exact_size(egui::vec2(tile_w, STAT_HEIGHT), egui::Sense::hover());
                let painter = ui.painter();
                painter.rect(
                    rect,
                    egui::CornerRadius::same(10),
                    theme::CARD,
                    egui::Stroke::new(1.0, theme::CARD_STROKE),
                    egui::StrokeKind::Inside,
                );
                let left = rect.left() + 14.0;
                painter.text(
                    egui::pos2(left, rect.top() + 10.0),
                    egui::Align2::LEFT_TOP,
                    stat.caption,
                    egui::FontId::proportional(11.5),
                    theme::MUTED,
                );
                painter.text(
                    egui::pos2(left, rect.bottom() - 10.0),
                    egui::Align2::LEFT_BOTTOM,
                    &stat.value,
                    egui::FontId::proportional(22.0),
                    stat.color,
                );
                if !stat.hint.is_empty() {
                    response.on_hover_text(&stat.hint);
                }
            }
        });
        ui.add_space(STAT_GAP - ui.spacing().item_spacing.y);
    }
}

/// Y grid for the 0–100% charts: lines at every quarter, labels at 0, 50
/// and 100. The general grid (`nice_grid_steps`) gave lines and labels
/// every 20%, six labels on a short chart. Zoomed in to less than about
/// half the range, the general grid takes over so the axis keeps labels.
fn percent_grid(input: egui_plot::GridInput) -> Vec<egui_plot::GridMark> {
    let (lo, hi) = input.bounds;
    if hi - lo < 40.0 {
        return egui_plot::uniform_grid_spacer(nice_grid_steps)(input);
    }
    (-4..=8)
        .map(|i| f64::from(i) * 25.0)
        .filter(|v| (lo..=hi).contains(v))
        .map(|value| egui_plot::GridMark {
            value,
            step_size: if value % 50.0 == 0.0 { 50.0 } else { 25.0 },
        })
        .collect()
}

/// Labels for `percent_grid`: the halves only, unless zoomed in (then
/// every line has one, as on the other charts).
fn percent_axis_label(mark: egui_plot::GridMark, range: &std::ops::RangeInclusive<f64>) -> String {
    let zoomed = range.end() - range.start() < 40.0;
    if zoomed || mark.value % 50.0 == 0.0 {
        format_pct(mark.value)
    } else {
        String::new()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum TimelineAction {
    None,
    Selected(f64, f64),
    Cleared,
}

/// The timeline strip under the charts: CPU over the whole session, where
/// dragging selects a time range (`selection`, in seconds since the start)
/// that zooms all charts and filters the process table. A free function over
/// the fields it changes, so `DetailView::charts` can call it while it still
/// borrows the chart data.
fn timeline(
    ui: &mut egui::Ui,
    session_id: i64,
    started_at: i64,
    points: &[PlotPoint],
    session_x: Option<(f64, f64)>,
    selection: &mut Option<(f64, f64)>,
    drag_start: &mut Option<f64>,
) -> TimelineAction {
    let mut action = TimelineAction::None;
    let plot = Plot::new(("timeline", session_id)).id(timeline_plot_id(session_id));
    let plot = match session_x {
        Some((lo, hi)) => plot.include_x(lo).include_x(hi),
        None => plot,
    };
    let response = plot
        .height(TIMELINE_HEIGHT)
        .show_background(false)
        .show_axes([true, true])
        .show_grid([false, false])
        .y_axis_min_width(Y_AXIS_WIDTH)
        .y_axis_formatter(|_mark, _range| String::new())
        .x_axis_formatter(move |mark, _range| {
            format_wall_time(started_at + (mark.value * 1000.0).round() as i64)
        })
        .include_y(0.0)
        .label_formatter(move |pos| {
            let x = match pos {
                HoverPosition::NearDataPoint { position, .. }
                | HoverPosition::Elsewhere { position } => position.x,
            };
            Some(format_hover_time(started_at, x))
        })
        .allow_drag(false)
        .allow_zoom(false)
        .allow_scroll(false)
        .allow_boxed_zoom(false)
        .allow_double_click_reset(false)
        .show(ui, |plot_ui| {
            plot_ui.line(
                Line::new("CPU", points)
                    .color(theme::MUTED)
                    .width(1.0)
                    .fill(0.0)
                    .fill_alpha(0.15),
            );
            if let Some((a, b)) = *selection {
                plot_ui.span(
                    Span::new("Selected", a..=b)
                        .fill(theme::ACCENT.gamma_multiply(0.25))
                        .border_color(theme::ACCENT),
                );
            }

            let plot_response = plot_ui.response();
            // Use `press_origin`/`latest_pos` with `plot_from_screen` directly
            // instead of `plot_ui.pointer_coordinate()`, which subtracts
            // `drag_delta()` assuming the plot itself is panning (here
            // `allow_drag` is false, so subtracting `drag_delta` made fast or
            // single-frame drags collapse back to the drag start).
            let pointer_x = |pos: egui::Pos2| plot_ui.plot_from_screen(pos).x;
            if plot_response.drag_started() {
                *drag_start = plot_ui
                    .ctx()
                    .input(|i| i.pointer.press_origin().or_else(|| i.pointer.latest_pos()))
                    .map(pointer_x);
            }
            if plot_response.dragged() || plot_response.drag_stopped() {
                let cur_x = plot_ui
                    .ctx()
                    .input(|i| i.pointer.latest_pos())
                    .map(pointer_x);
                if let (Some(start), Some(cur)) = (*drag_start, cur_x) {
                    if let Some(range) = timeline_selection_range(start, cur, session_x) {
                        if *selection != Some(range) {
                            *selection = Some(range);
                            action = TimelineAction::Selected(range.0, range.1);
                        }
                    }
                }
            }
            if plot_response.drag_stopped() {
                *drag_start = None;
            }
            if plot_response.double_clicked() && selection.take().is_some() {
                action = TimelineAction::Cleared;
            }
        });
    response.response.on_hover_text(
        "Drag to zoom all charts and filter the process list; double-click to clear and reset",
    );
    action
}

/// Shows `path` selected in Explorer (its folder elsewhere).
fn reveal(path: &std::path::Path) {
    #[cfg(windows)]
    let result = {
        use std::os::windows::process::CommandExt;
        // Raw: Explorer parses its own command line, and the standard
        // quoting of an argument with a space ("/select,C:\a b\c") isn't a
        // form it understands.
        std::process::Command::new("explorer")
            .raw_arg(format!("/select,\"{}\"", path.display()))
            .spawn()
    };
    #[cfg(not(windows))]
    let result = std::process::Command::new("xdg-open")
        .arg(path.parent().unwrap_or(path))
        .spawn();
    if let Err(e) = result {
        log::warn!("couldn't show {}: {e}", path.display());
    }
}

pub struct DetailView {
    session: Session,
    metrics: Vec<MetricSample>,
    events: Vec<Event>,
    /// The charts' points, extended along with `metrics`.
    chart_data: ChartData,
    /// Headline summary figures, cached and recomputed only when new samples arrive.
    summary: Summary,
    /// Cached, see `process_table`.
    process_table: Option<ProcessTable>,
    /// Every process, or the first `PROCESS_ROWS_SHOWN`.
    show_all_processes: bool,
    process_sort: ProcessSort,
    process_sort_desc: bool,
    /// Active kind filter for the Events table (`None` = show all kinds).
    event_filter: Option<String>,
    /// Every matching event, or the first `EVENTS_ROWS_SHOWN`.
    show_all_events: bool,
    /// Brush-selected window, in seconds-since-session-start (the same unit
    /// used for the plots' x axis) — `None` means "whole session".
    selection: Option<(f64, f64)>,
    /// Most recent visible x-range of the stacked charts (clamped to the
    /// session bounds), so the "Use visible chart range" button in the
    /// Processes table can filter to the zoomed view in one click.
    last_chart_x: Option<(f64, f64)>,
    drag_start: Option<f64>,
    /// The label being typed, while renaming.
    renaming: Option<String>,
    /// Result of the last export (`Ok(path)` / `Err(message)`), shown under
    /// the header with a button to show the file.
    export_status: Option<Result<std::path::PathBuf, String>>,
    /// Rename/delete/live-update failures, shown under the header.
    status: Option<String>,
    delete_confirm: bool,
    /// `Some` while the session is recording: the view then keeps reading
    /// new data as it arrives instead of showing a snapshot.
    live: Option<LiveFeed>,
    /// Follow mode, while live: the charts show the last
    /// `live::FOLLOW_WINDOW_SECS` and scroll with new data. Panning or
    /// zooming a chart turns it off; "Jump to live" turns it back on.
    follow: bool,
    /// The x range the user panned or zoomed a chart to in the frame that
    /// turned following off, applied to every chart on the next frame. Charts
    /// drawn after the one the user moved had already been set to the follow
    /// range in that frame, and through their shared link group would
    /// otherwise put it back, undoing a box-zoom entirely.
    restore_x: Option<(f64, f64)>,
    /// Reset every chart to fit the whole session on the next frame: when a
    /// session that was being followed ends, so it then looks like any other
    /// finished session rather than stuck on its last five minutes.
    reset_bounds: bool,
    /// Whether the CPU chart draws every logical processor. Off when a
    /// session opens: a line per processor buries the total on a many-core
    /// machine.
    show_cores: bool,
}

impl DetailView {
    pub fn load(db: &Db, id: i64) -> anyhow::Result<Self> {
        let session = db
            .session(id)?
            .ok_or_else(|| anyhow::anyhow!("session {id} not found"))?;
        let metrics = db.metrics(id)?;
        let events = db.events(id)?;
        let live = session.ended_at.is_none().then(|| LiveFeed {
            last_event_id: events.iter().map(|e| e.id).max().unwrap_or(0),
            buffered_events: Vec::new(),
            pending_events: Vec::new(),
            last_poll: Instant::now(),
        });
        let chart_data = ChartData::new(session.started_at, &metrics);
        let summary = Summary::of(&chart_data);
        Ok(Self {
            session,
            metrics,
            events,
            chart_data,
            summary,
            process_table: None,
            show_all_processes: false,
            process_sort: ProcessSort::PeakCpu,
            process_sort_desc: true,
            event_filter: None,
            show_all_events: false,
            selection: None,
            last_chart_x: None,
            drag_start: None,
            renaming: None,
            export_status: None,
            status: None,
            delete_confirm: false,
            live,
            follow: true,
            restore_x: None,
            reset_bounds: false,
            show_cores: false,
        })
    }

    /// The x range the charts are pinned to while following, `None` when not
    /// following (not live, paused by the user, or no samples yet).
    fn follow_range(&self) -> Option<(f64, f64)> {
        if self.live.is_none() || !self.follow {
            return None;
        }
        let latest = self.metrics.last()?;
        let latest_x = (latest.ts - self.session.started_at) as f64 / 1000.0;
        Some(live::follow_range(latest_x, live::FOLLOW_WINDOW_SECS))
    }

    pub fn session_id(&self) -> i64 {
        self.session.id
    }

    /// Recorded events and, while live, the agent's not-yet-written ones.
    fn all_events(&self) -> impl Iterator<Item = &Event> {
        self.events
            .iter()
            .chain(self.live.iter().flat_map(|l| &l.pending_events))
    }

    /// While the session records: picks up the agent's latest `tail` (fetched
    /// in the background by `AgentLink`) and whatever has reached the
    /// database since the last poll, and appends both. Polls at least every
    /// `LIVE_DB_POLL`, sooner when a `tail` comes in. See `live.rs` for why
    /// the `tail` is fetched before the database is read.
    fn update_live(&mut self, ctx: &egui::Context, db: &Db, link: &AgentLink) {
        let id = self.session.id;
        // If a completed Flight Recorder session was reopened by a follow-up
        // merge while already open here, smoothly re-enter live mode so the
        // newly merged gap and post-trigger aftermath stream in.
        if self.live.is_none() && link.is_flight_capturing(id) {
            self.session.ended_at = None;
            self.live = Some(LiveFeed {
                last_event_id: self.events.iter().map(|e| e.id).max().unwrap_or(0),
                buffered_events: Vec::new(),
                pending_events: Vec::new(),
                last_poll: Instant::now() - LIVE_DB_POLL,
            });
        }
        let Some(feed) = &self.live else {
            link.watch(None);
            return;
        };
        let last_ts = self.metrics.last().map(|m| m.ts);
        link.watch(Some((id, last_ts.unwrap_or(i64::MIN))));
        let tail = link.take_tail(id).map(|(_, tail)| tail);
        let since_poll = feed.last_poll.elapsed();
        if tail.is_some() || since_poll >= LIVE_DB_POLL {
            if let Err(e) = self.poll_live(db, tail) {
                log::warn!("live update of session {id} failed: {e:#}");
                self.status = Some(format!("Live update failed: {e:#}"));
            }
        }
        if self.live.is_some() {
            // Also what keeps the elapsed time in the header ticking.
            ctx.request_repaint_after(LIVE_DB_POLL);
        } else {
            link.watch(None);
        }
    }

    fn poll_live(&mut self, db: &Db, tail: Option<PendingData>) -> anyhow::Result<()> {
        let id = self.session.id;
        // Read before the data: the agent writes all of a session's data,
        // Event Log entries included, before it sets `ended_at`, so once
        // this shows an end, the reads below get the rest of the session.
        let session = db.session(id)?;
        let last_ts = self.metrics.last().map(|m| m.ts);
        let Some(feed) = self.live.as_mut() else {
            return Ok(());
        };
        feed.last_poll = Instant::now();
        let from_db = db.metrics_after(id, last_ts.unwrap_or(i64::MIN))?;
        let new_events = db.events_after(id, feed.last_event_id)?;

        let (tail_samples, tail_events) = match tail {
            Some(t) => (t.samples, Some(t.events)),
            None => (Vec::new(), None),
        };
        let new_samples = live::merge_new_samples(last_ts, from_db, tail_samples);
        if !new_samples.is_empty() {
            self.chart_data.append(&new_samples);
            self.metrics.extend(new_samples);
            self.summary = Summary::of(&self.chart_data);
        }
        if let Some(max_id) = new_events.iter().map(|e| e.id).max() {
            feed.last_event_id = max_id;
            self.events.extend(new_events);
            self.events.sort_by_key(|e| e.ts);
        }
        if let Some(tail_events) = tail_events {
            feed.buffered_events = tail_events;
        }
        feed.pending_events = live::pending_events(id, &feed.buffered_events, &self.events);

        match session {
            Some(s) if s.ended_at.is_some() => {
                log::info!("session {id} ended; live view stopped");
                self.session.ended_at = s.ended_at;
                self.live = None;
                // Still following: the user hasn't chosen a range, so show
                // the whole session. Paused: keep the range they chose.
                self.reset_bounds = self.follow;
            }
            Some(_) => {}
            None => {
                self.status = Some("This session no longer exists.".into());
                self.live = None;
            }
        }
        Ok(())
    }

    /// Selection (seconds-since-start) converted back to an absolute
    /// millisecond `ts` range for filtering samples.
    fn selection_ts_range(&self) -> Option<(i64, i64)> {
        self.selection.map(|(a, b)| {
            (
                self.session.started_at + (a * 1000.0) as i64,
                self.session.started_at + (b * 1000.0) as i64,
            )
        })
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, db: &Db, link: &AgentLink) -> Option<Action> {
        let mut action = None;
        self.update_live(ui.ctx(), db, link);

        if self.header(ui, db, link) {
            action = Some(Action::BackToSessions);
        }
        if self.delete_confirm {
            match confirm_delete::show(ui.ctx(), &self.session) {
                Some(Choice::Delete) => {
                    self.delete_confirm = false;
                    if let Err(e) = db.delete(self.session.id) {
                        self.status = Some(format!("Delete failed: {e:#}"));
                    } else {
                        action = Some(Action::BackToSessions);
                    }
                }
                Some(Choice::Cancel) => self.delete_confirm = false,
                None => {}
            }
        }
        self.messages(ui);

        if self.metrics.is_empty() {
            ui.add_space(12.0);
            ui.weak(if self.live.is_some() {
                "Waiting for the first sample…"
            } else {
                "No samples recorded for this session."
            });
            return action;
        }

        ui.add_space(10.0);
        self.summary(ui);
        ui.add_space(10.0);
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            self.chart_controls(ui);
            ui.add_space(6.0);
            self.charts(ui);
        });
        if self.all_events().next().is_some() {
            ui.add_space(10.0);
            theme::card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                self.events_table(ui);
            });
        }
        ui.add_space(10.0);
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            self.process_table(ui);
        });
        action
    }

    /// Title, when and how long, and the Actions menu. `true` when the back
    /// button was clicked.
    fn header(&mut self, ui: &mut egui::Ui, db: &Db, link: &AgentLink) -> bool {
        let mut back = false;
        let trailing = Trailing::new(ui, "session-actions");
        let mut below = None;
        ui.horizontal(|ui| {
            if ui
                .add(egui::Button::new(RichText::new("←").size(18.0)).frame(false))
                .on_hover_text("Back to sessions")
                .clicked()
            {
                back = true;
            }
            ui.add_space(4.0);
            let title_left = ui.cursor().left();
            ui.vertical(|ui| {
                self.title(ui, db);
                // Wrapped, so a narrow window breaks the line rather than
                // running it off the edge.
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let live = self.live.is_some();
                    let duration = format_duration(
                        self.session.started_at,
                        if live {
                            Some(live::now_millis())
                        } else {
                            self.session.ended_at
                        },
                    );
                    let meta = ui.label(theme::caption(format!(
                        "Session #{}  ·  {}  ·  {duration}",
                        self.session.id,
                        format_datetime(self.session.started_at)
                    )));
                    if let Some(host) = self
                        .session
                        .host_info
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        meta.on_hover_text(host);
                    }
                    if live {
                        // Not wrapped: the line wraps around it instead, so
                        // the dot stays with its word.
                        if link.is_recording(self.session.id) {
                            ui.add(
                                egui::Label::new(
                                    RichText::new("● Recording").small().color(theme::RECORDING),
                                )
                                .extend(),
                            );
                        } else if link.is_flight_capturing(self.session.id) {
                            ui.add(
                                egui::Label::new(
                                    RichText::new("● Saving Flight Recorder…")
                                        .small()
                                        .color(theme::WARN),
                                )
                                .extend(),
                            )
                            .on_hover_text(
                                "Capturing post-trigger context for this Flight Recorder session",
                            );
                        } else {
                            // A session left open by an agent that crashed
                            // looks the same in the database until the agent
                            // restarts and closes it; don't present it as
                            // live data.
                            ui.add(
                                egui::Label::new(
                                    RichText::new("● Recording?").small().color(theme::WARN),
                                )
                                .extend(),
                            )
                            .on_hover_text(
                                "The agent isn't answering, so this shows only what it \
                                     has written to the database so far (every 10 s by \
                                     default). If the agent stopped unexpectedly, it closes \
                                     this session the next time it starts.",
                            );
                        }
                    }
                });
            });
            if trailing.fits(ui) {
                trailing.show_right(ui, |ui| self.actions_menu(ui));
            } else {
                below = Some(title_left);
            }
        });
        // Under the title, lined up with it.
        if let Some(left) = below {
            ui.horizontal(|ui| {
                ui.add_space(left - ui.cursor().left());
                trailing.show(ui, |ui| self.actions_menu(ui));
            });
        }
        back
    }

    /// The session's label as the page title, or the box to type a new one
    /// while renaming.
    fn title(&mut self, ui: &mut egui::Ui, db: &Db) {
        let Some(text) = &mut self.renaming else {
            let title = match self.session.label.as_deref().map(str::trim) {
                Some(label) if !label.is_empty() => label.to_string(),
                _ => format!("Session #{}", self.session.id),
            };
            ui.label(RichText::new(title).heading().strong());
            return;
        };
        let mut save = false;
        let mut cancel = false;
        ui.horizontal(|ui| {
            let edit = ui.add(
                egui::TextEdit::singleline(text)
                    .hint_text("Label")
                    .desired_width(320.0)
                    .font(egui::TextStyle::Heading),
            );
            if !edit.has_focus() && !edit.lost_focus() {
                edit.request_focus();
            }
            if edit.lost_focus() {
                if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    save = true;
                } else if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    cancel = true;
                }
            }
            save |= ui.button("Save").clicked();
            cancel |= ui.button("Cancel").clicked();
        });
        if save {
            let label = (!text.trim().is_empty()).then(|| text.trim().to_string());
            match db.rename(self.session.id, label.as_deref()) {
                Ok(()) => self.session.label = label,
                Err(e) => self.status = Some(format!("Rename failed: {e:#}")),
            }
            self.renaming = None;
        } else if cancel {
            self.renaming = None;
        }
    }

    /// Rename, export and delete, out of the way until needed: as a row of
    /// buttons and a path field they took two lines of every session page.
    fn actions_menu(&mut self, ui: &mut egui::Ui) {
        ui.menu_button("Actions", |ui| {
            if ui.button("Rename").clicked() {
                self.renaming = Some(self.session.label.clone().unwrap_or_default());
                ui.close();
            }
            ui.separator();
            if ui
                .button("Export as CSV")
                .on_hover_text("One row per sample, for spreadsheets")
                .clicked()
            {
                self.export_status = Some(self.do_export(false));
                ui.close();
            }
            if ui
                .button("Export as JSON")
                .on_hover_text("Everything: samples, processes and events")
                .clicked()
            {
                self.export_status = Some(self.do_export(true));
                ui.close();
            }
            ui.separator();
            if ui
                .button(RichText::new("Delete session…").color(theme::BAD))
                .clicked()
            {
                self.delete_confirm = true;
                ui.close();
            }
        });
    }

    /// The last export's result and any failure, under the header.
    fn messages(&mut self, ui: &mut egui::Ui) {
        if let Some(status) = &self.status {
            ui.colored_label(theme::WARN, status);
        }
        let mut dismiss = false;
        match &self.export_status {
            Some(Ok(path)) => {
                ui.horizontal(|ui| {
                    let name = path.file_name().map_or_else(
                        || path.display().to_string(),
                        |n| n.to_string_lossy().into(),
                    );
                    ui.label(RichText::new(format!("✔ Exported {name}")).color(theme::GOOD))
                        .on_hover_text(path.display().to_string());
                    if ui.small_button("Show in folder").clicked() {
                        reveal(path);
                    }
                    dismiss = ui.small_button("✖").on_hover_text("Dismiss").clicked();
                });
            }
            Some(Err(e)) => {
                ui.horizontal(|ui| {
                    ui.colored_label(theme::BAD, format!("Export failed: {e}"));
                    dismiss = ui.small_button("✖").on_hover_text("Dismiss").clicked();
                });
            }
            None => {}
        }
        if dismiss {
            self.export_status = None;
        }
    }

    /// The row of headline figures.
    fn summary(&self, ui: &mut egui::Ui) {
        let s = &self.summary;
        let dash = || "—".to_string();
        let pct = |v: Option<f64>| v.map_or_else(dash, format_pct);
        let pct_color = |v: Option<f64>| v.map_or(theme::TEXT, |v| level_color(v, 70.0, 90.0));
        let counts = event_counts(self.all_events());
        let total: usize = counts.iter().map(|(_, n)| n).sum();
        let stat = |caption, value, color, hint: &str| Stat {
            caption,
            value,
            color,
            hint: hint.to_string(),
        };
        let mut stats = vec![
            stat("Average CPU", pct(s.avg_cpu), pct_color(s.avg_cpu), ""),
            stat("Peak CPU", pct(s.peak_cpu), pct_color(s.peak_cpu), ""),
            stat(
                "Peak memory",
                pct(s.peak_mem),
                pct_color(s.peak_mem),
                "Of total memory",
            ),
            stat(
                "Peak disk",
                s.peak_disk.map_or_else(dash, format_rate),
                theme::TEXT,
                "Read and write together",
            ),
            stat(
                "Peak network",
                s.peak_net.map_or_else(dash, format_rate),
                theme::TEXT,
                "Received and sent together",
            ),
        ];
        if let Some(g) = s.peak_gpu {
            stats.push(stat(
                "Peak GPU",
                format_pct(g),
                level_color(g, 70.0, 90.0),
                "Busiest GPU engine across adapters",
            ));
        }
        if let Some(fps) = s.avg_fps {
            let hint = s.min_fps_1pct_low.map_or_else(
                || "Average foreground FPS (passive DXGI ETW)".to_string(),
                |low| format!("Worst 1% low: {} (passive DXGI ETW)", format_fps(low)),
            );
            stats.push(Stat {
                caption: "Average FPS",
                value: format_fps(fps),
                color: theme::TEXT,
                hint,
            });
        }
        if let Some(t) = s.peak_temp {
            stats.push(stat(
                "Peak temperature",
                format_celsius(t),
                level_color(t, 75.0, 85.0),
                "Hottest sensor that read more than one value",
            ));
        }
        let events_hint = if total == 0 {
            "No stalls, spikes, throttling or Event Log entries".to_string()
        } else {
            let lines: Vec<String> = counts
                .iter()
                .map(|(kind, n)| format!("{n} × {}", event_label(kind)))
                .collect();
            format!(
                "{}\nMarked on the charts as vertical lines",
                lines.join("\n")
            )
        };
        stats.push(Stat {
            caption: "Events",
            value: total.to_string(),
            color: if total > 0 { theme::WARN } else { theme::TEXT },
            hint: events_hint,
        });
        stat_tiles(ui, &stats);
    }

    /// Whether any visible chart has been panned or zoomed away from its
    /// default bounds, or a timeline selection is active (for enabling the
    /// "Reset zoom" button).
    fn charts_are_modified(&self, ctx: &egui::Context, shown: &ShownCharts) -> bool {
        if self.selection.is_some() {
            return true;
        }
        let following = self.live.is_some() && self.follow;
        for kind in CHARTS {
            if !shown[kind.index()] || kind.unavailable(&self.chart_data).is_some() {
                continue;
            }
            if let Some(mem) =
                egui_plot::PlotMemory::load(ctx, chart_plot_id(self.session.id, kind))
            {
                if !mem.auto_bounds.y || (!following && !mem.auto_bounds.x) {
                    return true;
                }
            }
        }
        false
    }

    /// Resets all charts back to their original bounds and clears any timeline
    /// selection so the charts, timeline strip, and process list stay in sync.
    fn reset_all_charts(&mut self, ctx: &egui::Context, reason: &'static str) {
        self.reset_bounds = true;
        self.restore_x = None;
        self.selection = None;
        self.drag_start = None;
        request_sync_pass(ctx, reason);
    }

    /// The chart toggles, reset-zoom button, and while live, following or
    /// "Jump to live".
    fn chart_controls(&mut self, ui: &mut egui::Ui) {
        let id = shown_charts_id();
        let mut shown: ShownCharts = ui.data(|d| d.get_temp(id)).unwrap_or(DEFAULT_SHOWN);
        let charts_modified = self.charts_are_modified(ui.ctx(), &shown);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            for kind in CHARTS {
                let on = &mut shown[kind.index()];
                match kind.unavailable(&self.chart_data) {
                    Some(why) => {
                        ui.add_enabled(false, egui::Button::new(kind.title()).selected(false))
                            .on_disabled_hover_text(why);
                    }
                    None => {
                        if ui
                            .add(egui::Button::new(kind.title()).selected(*on))
                            .on_hover_text(kind.hint())
                            .clicked()
                        {
                            *on = !*on;
                        }
                    }
                }
            }
        });
        // Event key + view controls on their own row so nested horizontal
        // groups can never push the chart card wider than the window.
        let counts = event_counts(self.all_events());
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            for (kind, _) in &counts {
                let mut job = egui::text::LayoutJob::default();
                job.append(
                    "┃ ",
                    0.0,
                    egui::TextFormat {
                        font_id: egui::FontId::proportional(12.0),
                        color: event_color(kind),
                        ..Default::default()
                    },
                );
                job.append(
                    &event_label(kind),
                    0.0,
                    egui::TextFormat {
                        font_id: egui::FontId::proportional(11.5),
                        color: theme::MUTED,
                        ..Default::default()
                    },
                );
                ui.add(egui::Label::new(job).extend());
            }
            let trailing = Trailing::new(ui, "chart-view-controls");
            if !trailing.fits(ui) {
                ui.end_row();
            }
            trailing.show_right(ui, |ui| {
                if self.live.is_some() {
                    if ui
                        .button("Bookmark")
                        .on_hover_text("Stamp a bookmark event at the current instant")
                        .clicked()
                    {
                        match agent_config::read_port_file(&agent_config::port_file_path()) {
                            Some(port) => {
                                match agent_config::send_command(port, "mark Manual bookmark") {
                                    Ok(r) if r.starts_with("OK") => {
                                        self.status = Some("Bookmark added.".into());
                                    }
                                    Ok(r) => {
                                        self.status = Some(format!("Bookmark refused: {r}"));
                                    }
                                    Err(e) => {
                                        self.status = Some(format!("Bookmark failed: {e:#}"));
                                    }
                                }
                            }
                            None => {
                                self.status = Some("Bookmark failed: agent is not running.".into());
                            }
                        }
                    }
                    if self.follow {
                        ui.label(theme::caption(format!(
                            "Following the last {:.0} minutes",
                            live::FOLLOW_WINDOW_SECS / 60.0
                        )))
                        .on_hover_text("Drag or zoom a chart to look back");
                    } else if ui
                        .button("▶ Jump to live")
                        .on_hover_text("Follow the newest data again")
                        .clicked()
                    {
                        self.follow = true;
                        self.reset_bounds = true;
                        self.restore_x = None;
                        request_sync_pass(ui.ctx(), "jump to live");
                    }
                }
                let reset_btn = ui.add_enabled(charts_modified, egui::Button::new("Reset zoom"));
                let reset_btn = if charts_modified {
                    reset_btn.on_hover_text(
                        "Reset all charts and clear any timeline selection (or double-click any chart)",
                    )
                } else {
                    reset_btn.on_disabled_hover_text("Charts are already at their original range")
                };
                if reset_btn.clicked() {
                    self.reset_all_charts(ui.ctx(), "reset chart zoom");
                }
            });
        });
        ui.data_mut(|d| d.insert_temp(id, shown));
    }

    fn charts(&mut self, ui: &mut egui::Ui) {
        // Follow mode (Phase 7): every chart is pinned to the trailing window.
        // Dense multi-hour series are clipped to the visible x-range and
        // min/max-bucket downsampled to the plot width so panning/zooming
        // stays smooth while preserving spikes.
        let follow_x = self.follow_range();
        let set_x = follow_x.or(self.restore_x.take());
        let reset = std::mem::take(&mut self.reset_bounds);

        let shown: ShownCharts = ui
            .data(|d| d.get_temp(shown_charts_id()))
            .unwrap_or(DEFAULT_SHOWN);
        let session_id = self.session.id;
        let was_modified = self.charts_are_modified(ui.ctx(), &shown);
        if reset {
            // Clear hidden charts' memory too so re-enabling a previously
            // zoomed chart starts at the reset bounds.
            ui.ctx().data_mut(|data| {
                for kind in CHARTS {
                    data.remove::<egui_plot::PlotMemory>(chart_plot_id(session_id, kind));
                }
            });
        }
        let link_group = egui::Id::unique(("ghostperf-link", session_id));
        // Field by field rather than `all_events()`, which would borrow all
        // of `self` and rule out updating `selection` below.
        let events: Vec<&Event> = self
            .events
            .iter()
            .chain(self.live.iter().flat_map(|l| &l.pending_events))
            .collect();
        let data = &self.chart_data;
        let session_x = session_x_range(data);
        let x_of = |ts: i64| data.x_of(ts);
        let kinds: Vec<ChartKind> = CHARTS
            .into_iter()
            .filter(|k| shown[k.index()] && k.unavailable(data).is_none())
            .collect();
        if kinds.is_empty() {
            ui.weak("Pick a chart above.");
        }

        let plot_width = (ui.available_width() - Y_AXIS_WIDTH).max(100.0);
        let buckets = buckets_for_width(plot_width);
        let visible_x = if reset {
            None
        } else if let Some(range) = set_x {
            Some(range)
        } else {
            kinds.first().and_then(|&first_kind| {
                let mem =
                    egui_plot::PlotMemory::load(ui.ctx(), chart_plot_id(session_id, first_kind))?;
                if mem.auto_bounds.x {
                    None
                } else {
                    let b = mem.bounds();
                    Some((b.min()[0], b.max()[0]))
                }
            })
        };
        let constant_sensors = data.temps.constant_sensors();

        // Track x-bounds across all stacked charts in this pass. `egui_plot`'s
        // `link_axis` only propagates changes forward to charts drawn *after*
        // the one the user interacted with; when a lower chart (or the bottom
        // x-axis) moves, upper charts keep their previous x range until the
        // next pass. Detecting any divergence here lets us discard this pass
        // and re-run immediately so every chart paints in exact lockstep.
        let active_set_x: std::cell::Cell<Option<(f64, f64)>> = std::cell::Cell::new(set_x);
        let moved_from_follow: std::cell::Cell<Option<(f64, f64)>> = Default::default();
        let first_x: std::cell::Cell<Option<(f64, f64)>> = Default::default();
        let desynced: std::cell::Cell<bool> = Default::default();
        let double_clicked: std::cell::Cell<bool> = Default::default();
        let watch = |response: egui_plot::PlotResponse<()>| {
            if response.response.double_clicked() {
                double_clicked.set(true);
            }
            let bounds = response.transform.bounds();
            let got = (bounds.min()[0], bounds.max()[0]);
            if let Some(target) = active_set_x.get() {
                if live::bounds_moved(target, got) {
                    // Stop forcing `target` onto subsequent charts so
                    // `link_axis` carries the user's new range to them
                    // instead of clobbering it back.
                    active_set_x.set(None);
                    if follow_x.is_some() {
                        moved_from_follow.set(Some(got));
                    }
                    if first_x.get().is_some() {
                        desynced.set(true);
                    }
                }
            }
            match first_x.get() {
                None => first_x.set(Some(got)),
                Some(first) if live::bounds_moved(first, got) => desynced.set(true),
                _ => {}
            }
        };

        // Called last in every chart: its event markers, and while following
        // (or applying an explicit zoom) its x range.
        let add_events = |plot_ui: &mut egui_plot::PlotUi| {
            if let Some((lo, hi)) = active_set_x.get() {
                plot_ui.set_plot_bounds_x(lo..=hi);
            }
            for e in &events {
                plot_ui.vline(
                    VLine::new(e.kind.clone(), x_of(e.ts))
                        .color(event_color(&e.kind).gamma_multiply(0.85))
                        .width(1.0),
                );
            }
        };
        let event_kinds: Vec<String> = events.iter().map(|e| e.kind.clone()).collect();

        // Everything the stacked charts share. No legends: each chart's
        // header names its lines, and egui_plot's legend box sat over the
        // newest data. Time labels only under the last chart, since they
        // move together. Scroll-wheel is left to the page's outer
        // ScrollArea, not the individual plots: this whole view can be
        // taller than the window, and a plot capturing the wheel while the
        // user scrolls past it pans the plot into a nonsensical range
        // instead of scrolling the page. Left-drag-to-pan and
        // right-drag-to-box-zoom (both on by default) still cover "zoom/pan
        // on charts" without the wheel.
        let last = kinds.last().copied();
        let started_at = self.session.started_at;
        let chart = |kind: ChartKind, fmt: fn(f64) -> String| {
            let event_kinds = event_kinds.clone();
            let plot = Plot::new((kind.title(), session_id)).id(chart_plot_id(session_id, kind));
            let plot = if reset { plot.reset() } else { plot };
            // Share the full session x span during auto-bounds so optional
            // series that start later or end earlier (GPU, CPU speed, temps)
            // still align with the other charts.
            let plot = match (session_x, follow_x) {
                (Some((lo, hi)), None) => plot.include_x(lo).include_x(hi),
                _ => plot,
            };
            plot.height(PLOT_HEIGHT)
                .allow_scroll(false)
                .show_background(false)
                .show_axes([Some(kind) == last, true])
                .show_grid([false, true])
                .grid_color(theme::GRID)
                .grid_spacing(egui::Rangef::new(14.0, 120.0))
                .link_axis(link_group, [true, false])
                .link_cursor(link_group, [true, false])
                .y_axis_min_width(Y_AXIS_WIDTH)
                .y_axis_formatter(move |mark, _range| fmt(mark.value))
                .x_axis_formatter(move |mark, _range| {
                    format_wall_time(started_at + (mark.value * 1000.0).round() as i64)
                })
                .y_grid_spacer(egui_plot::uniform_grid_spacer(nice_grid_steps))
                .include_y(0.0)
                .label_formatter(move |pos| hover_label(pos, started_at, fmt, &event_kinds))
        };

        let mut show_cores = self.show_cores;
        for (i, &kind) in kinds.iter().enumerate() {
            if i > 0 {
                ui.add_space(8.0);
            }
            match kind {
                ChartKind::Cpu => {
                    chart_header(ui, kind, &[], |ui| {
                        if !data.cores.is_empty() {
                            ui.checkbox(&mut show_cores, theme::caption("Per core"))
                                .on_hover_text("A line for each logical processor");
                        }
                    });
                    let cpu_kinds = event_kinds.clone();
                    watch(
                        chart(kind, format_pct)
                            .include_y(100.0)
                            .y_grid_spacer(percent_grid)
                            .y_axis_formatter(percent_axis_label)
                            .label_formatter(move |pos| {
                                cpu_hover_label(pos, started_at, &data.cores, &cpu_kinds)
                            })
                            .show(ui, |plot_ui| {
                                // Before the total, so it's drawn on top.
                                if show_cores {
                                    for core in &data.cores {
                                        plot_ui.line(
                                            Line::new(
                                                PER_CORE_SERIES,
                                                downsample_visible(core, visible_x, buckets)
                                                    .into_plot_points(),
                                            )
                                            .color(PER_CORE_COLOR)
                                            .width(1.0),
                                        );
                                    }
                                }
                                plot_ui.line(main_line(
                                    "CPU",
                                    downsample_visible(&data.cpu, visible_x, buckets)
                                        .into_plot_points(),
                                    !show_cores,
                                ));
                                add_events(plot_ui);
                            }),
                    );
                }
                ChartKind::Memory => {
                    chart_header(ui, kind, &[], |_| {});
                    let mem_kinds = event_kinds.clone();
                    let mem_series = downsample_visible(&data.mem, visible_x, buckets);
                    watch(
                        chart(kind, format_pct)
                            .include_y(100.0)
                            .y_grid_spacer(percent_grid)
                            .y_axis_formatter(percent_axis_label)
                            .label_formatter(|pos| {
                                mem_hover_label(
                                    pos,
                                    started_at,
                                    &mem_series,
                                    &data.mem_mb,
                                    &mem_kinds,
                                )
                            })
                            .show(ui, |plot_ui| {
                                plot_ui.line(main_line(MEM_SERIES, mem_series.points(), true));
                                add_events(plot_ui);
                            }),
                    );
                }
                ChartKind::Disk => {
                    chart_header(
                        ui,
                        kind,
                        &[("Read", theme::ACCENT), ("Write", theme::SECOND)],
                        |_| {},
                    );
                    watch(chart(kind, format_rate).show(ui, |plot_ui| {
                        plot_ui.line(main_line(
                            "Read",
                            downsample_visible(&data.disk_read, visible_x, buckets)
                                .into_plot_points(),
                            false,
                        ));
                        plot_ui.line(second_line(
                            "Write",
                            downsample_visible(&data.disk_write, visible_x, buckets)
                                .into_plot_points(),
                        ));
                        add_events(plot_ui);
                    }));
                }
                ChartKind::Network => {
                    chart_header(
                        ui,
                        kind,
                        &[("Received", theme::ACCENT), ("Sent", theme::SECOND)],
                        |_| {},
                    );
                    watch(chart(kind, format_rate).show(ui, |plot_ui| {
                        plot_ui.line(main_line(
                            "Received",
                            downsample_visible(&data.net_rx, visible_x, buckets).into_plot_points(),
                            false,
                        ));
                        plot_ui.line(second_line(
                            "Sent",
                            downsample_visible(&data.net_tx, visible_x, buckets).into_plot_points(),
                        ));
                        add_events(plot_ui);
                    }));
                }
                ChartKind::Gpu => {
                    chart_header(ui, kind, &[], |_| {});
                    watch(
                        chart(kind, format_pct)
                            .include_y(100.0)
                            .y_grid_spacer(percent_grid)
                            .y_axis_formatter(percent_axis_label)
                            .show(ui, |plot_ui| {
                                plot_ui.line(main_line(
                                    "GPU",
                                    downsample_visible(&data.gpu, visible_x, buckets)
                                        .into_plot_points(),
                                    true,
                                ));
                                add_events(plot_ui);
                            }),
                    );
                }
                ChartKind::Fps => {
                    chart_header(
                        ui,
                        kind,
                        &[("FPS", theme::ACCENT), ("1% low", theme::SECOND)],
                        |_| {},
                    );
                    watch(chart(kind, format_fps).show(ui, |plot_ui| {
                        plot_ui.line(main_line(
                            "FPS",
                            downsample_visible(&data.fps, visible_x, buckets).into_plot_points(),
                            false,
                        ));
                        plot_ui.line(second_line(
                            "1% low",
                            downsample_visible(&data.fps_1pct_low, visible_x, buckets)
                                .into_plot_points(),
                        ));
                        add_events(plot_ui);
                    }));
                }
                ChartKind::CpuSpeed => {
                    chart_header(
                        ui,
                        kind,
                        &[(PERF_SERIES, theme::ACCENT), ("Limit", theme::SECOND)],
                        |_| {},
                    );
                    let perf_kinds = event_kinds.clone();
                    let perf_series = downsample_visible(&data.perf, visible_x, buckets);
                    watch(
                        chart(kind, format_pct)
                            .include_y(100.0)
                            .y_grid_spacer(percent_grid)
                            .y_axis_formatter(percent_axis_label)
                            .label_formatter(|pos| {
                                perf_hover_label(
                                    pos,
                                    started_at,
                                    &perf_series,
                                    &data.perf_freq_mhz,
                                    &perf_kinds,
                                )
                            })
                            .show(ui, |plot_ui| {
                                plot_ui.line(main_line(PERF_SERIES, perf_series.points(), false));
                                plot_ui.line(second_line(
                                    "Limit",
                                    downsample_visible(&data.limit, visible_x, buckets)
                                        .into_plot_points(),
                                ));
                                add_events(plot_ui);
                            }),
                    );
                }
                ChartKind::DiskQueue => {
                    chart_header(ui, kind, &[], |_| {});
                    watch(chart(kind, format_queue).show(ui, |plot_ui| {
                        plot_ui.line(main_line(
                            "Disk queue",
                            downsample_visible(&data.disk_queue, visible_x, buckets)
                                .into_plot_points(),
                            true,
                        ));
                        add_events(plot_ui);
                    }));
                }
                ChartKind::Temperature => {
                    let keys: Vec<(&str, Color32)> = data
                        .temps
                        .lines
                        .iter()
                        .enumerate()
                        .map(|(i, (sensor, ..))| {
                            (sensor.as_str(), theme::SERIES[i % theme::SERIES.len()])
                        })
                        .collect();
                    chart_header(ui, kind, &keys, |_| {});
                    watch(
                        chart(kind, format_celsius)
                            .auto_bounds(true)
                            .show(ui, |plot_ui| {
                                for (i, (sensor, _, points)) in data.temps.lines.iter().enumerate()
                                {
                                    plot_ui.line(
                                        Line::new(
                                            sensor.clone(),
                                            downsample_visible(points, visible_x, buckets)
                                                .into_plot_points(),
                                        )
                                        .color(theme::SERIES[i % theme::SERIES.len()])
                                        .width(1.5),
                                    );
                                }
                                add_events(plot_ui);
                            }),
                    );
                    for (sensor, value) in &constant_sensors {
                        ui.label(theme::caption(format!(
                            "{sensor} read {value:.2} °C for the whole session: probably a \
                             fixed value from the firmware, not a real sensor."
                        )));
                    }
                }
                ChartKind::ContextSwitches => {
                    chart_header(ui, kind, &[], |_| {});
                    watch(chart(kind, format_per_sec).show(ui, |plot_ui| {
                        plot_ui.line(main_line(
                            "Context switches",
                            downsample_visible(&data.ctx_switches, visible_x, buckets)
                                .into_plot_points(),
                            true,
                        ));
                        add_events(plot_ui);
                    }));
                }
                ChartKind::PageFaults => {
                    chart_header(ui, kind, &[], |_| {});
                    watch(chart(kind, format_per_sec).show(ui, |plot_ui| {
                        plot_ui.line(main_line(
                            "Page faults",
                            downsample_visible(&data.page_faults, visible_x, buckets)
                                .into_plot_points(),
                            true,
                        ));
                        add_events(plot_ui);
                    }));
                }
            }
        }
        self.show_cores = show_cores;
        self.last_chart_x = first_x
            .get()
            .and_then(|(a, b)| timeline_selection_range(a, b, session_x));
        if let Some(range) = moved_from_follow.get() {
            log::info!("chart moved to {range:?}; no longer following");
            self.follow = false;
            // Re-run with `from_x = None` so history before the trailing follow
            // window is drawn immediately and upper charts match `range`.
            request_sync_pass(ui.ctx(), "pause live follow after chart move");
        } else if double_clicked.get() {
            // Reset every chart's X and Y (not only the clicked chart's Y) and
            // clear any timeline selection to match.
            self.reset_all_charts(ui.ctx(), "reset all charts on double-click");
        } else if desynced.get() {
            request_sync_pass(ui.ctx(), "sync linked chart x-bounds");
        } else if self.charts_are_modified(ui.ctx(), &shown) != was_modified {
            request_sync_pass(ui.ctx(), "update reset zoom button");
        }

        // Timeline strip: drag is reserved entirely for brush selection (see
        // `drag_start`/`selection`), so pan/zoom/box-zoom are all disabled
        // here — the charts above already provide those via their native
        // egui_plot interactions.
        //
        // Deliberately *not* in `link_group`: it's the whole-session map you
        // brush-select on, so it must keep showing the whole session while
        // the charts above are zoomed in (when it was linked, zooming the
        // charts zoomed it too, and you could then only select inside the
        // zoomed range). Its y-axis is shown but blank, at the same width as
        // the charts', purely so its x positions line up with theirs. It
        // isn't pinned by follow mode either, so a live session's strip keeps
        // growing with it.
        ui.add_space(10.0);
        let mut clear_clicked = false;
        // Wrapped: on one line, the hint set the card's width, and a narrow
        // window cut off the card's right side.
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Timeline").strong());
            match self.selection {
                Some((a, b)) => {
                    ui.label(theme::caption(format!("Selected {a:.1} s – {b:.1} s")));
                    if ui
                        .small_button("Clear")
                        .on_hover_text("Clear selection and reset chart zoom")
                        .clicked()
                    {
                        self.selection = None;
                        clear_clicked = true;
                    }
                }
                None => {
                    ui.label(theme::caption(
                        "Drag across it to zoom the charts and filter the process list",
                    ));
                }
            }
        });
        let timeline_cpu = downsample_visible(&self.chart_data.cpu, None, buckets);
        let timeline_action = timeline(
            ui,
            session_id,
            started_at,
            timeline_cpu.points(),
            session_x,
            &mut self.selection,
            &mut self.drag_start,
        );
        match timeline_action {
            TimelineAction::Selected(a, b) => {
                self.follow = false;
                self.restore_x = Some((a, b));
                request_sync_pass(ui.ctx(), "zoom charts to timeline selection");
            }
            TimelineAction::Cleared => {
                self.reset_all_charts(ui.ctx(), "reset charts after clearing timeline selection");
            }
            TimelineAction::None if clear_clicked => {
                self.reset_all_charts(ui.ctx(), "reset charts after clearing timeline selection");
            }
            TimelineAction::None => {}
        }
    }

    /// Filterable table of recorded (and live-buffered) events showing time,
    /// kind, formatted value, and detail. Clicking a row zooms the charts
    /// around the event and sets a ±10 s process-table window.
    fn events_table(&mut self, ui: &mut egui::Ui) {
        let counts = event_counts(self.all_events());
        let total_all: usize = counts.iter().map(|(_, n)| n).sum();
        if total_all == 0 {
            return;
        }
        // Drop a stale filter if that kind disappeared (e.g. pending event dropped).
        if let Some(active) = &self.event_filter {
            if !counts.iter().any(|(k, _)| k == active) {
                self.event_filter = None;
            }
        }

        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.label(RichText::new("Events").strong()).on_hover_text(
                "Stalls, spikes, throttling, sleep gaps, and Windows Event Log entries. \
                 Click a row to zoom the charts around it and filter processes to ±10 s.",
            );
            ui.label(theme::caption("Click an event to inspect ±10 s"));
            ui.add_space(6.0);
            if ui
                .add(
                    egui::Button::new(format!("All ({total_all})"))
                        .selected(self.event_filter.is_none()),
                )
                .clicked()
            {
                self.event_filter = None;
            }
            for (kind, count) in &counts {
                let selected = self.event_filter.as_deref() == Some(kind.as_str());
                let label = format!("{} ({count})", event_label(kind));
                if ui
                    .add(
                        egui::Button::new(RichText::new(label).color(if selected {
                            theme::TEXT
                        } else {
                            event_color(kind)
                        }))
                        .selected(selected),
                    )
                    .clicked()
                {
                    self.event_filter = if selected { None } else { Some(kind.clone()) };
                }
            }
        });

        let filtered: Vec<Event> = filter_events(self.all_events(), self.event_filter.as_deref())
            .into_iter()
            .cloned()
            .collect();
        let shown_total = filtered.len();
        let rows = if self.show_all_events {
            &filtered[..]
        } else {
            &filtered[..shown_total.min(EVENTS_ROWS_SHOWN)]
        };

        let mut clicked_ts: Option<i64> = None;
        let started_at = self.session.started_at;
        ui.add_space(4.0);
        egui_extras::TableBuilder::new(ui)
            .id_salt(("events_table", self.session.id))
            .striped(true)
            .vscroll(false)
            .sense(egui::Sense::click())
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            .column(egui_extras::Column::exact(132.0)) // time (wall clock + elapsed)
            .column(egui_extras::Column::exact(145.0)) // kind
            .column(egui_extras::Column::exact(80.0)) // value
            .column(egui_extras::Column::remainder().at_least(160.0).clip(true)) // detail
            .header(22.0, |mut header| {
                for label in ["Time", "Kind", "Value", "Detail"] {
                    header.col(|ui| {
                        ui.label(theme::caption(label));
                    });
                }
            })
            .body(|mut body| {
                for ev in rows {
                    let x = (ev.ts - started_at) as f64 / 1000.0;
                    body.row(24.0, |mut tr| {
                        tr.col(|ui| {
                            ui.label(format!("{} (+{x:.1}s)", format_wall_time(ev.ts)))
                                .on_hover_text(format_datetime(ev.ts));
                        });
                        tr.col(|ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                ui.label(RichText::new("┃").color(event_color(&ev.kind)));
                                ui.add(egui::Label::new(event_label(&ev.kind)).truncate());
                            });
                        });
                        tr.col(|ui| {
                            ui.label(format_event_value(&ev.kind, ev.value));
                        });
                        tr.col(|ui| match ev.detail.as_deref().map(str::trim) {
                            Some(detail) if !detail.is_empty() => {
                                ui.add(egui::Label::new(detail).truncate())
                                    .on_hover_text(detail);
                            }
                            _ => {
                                ui.label(theme::caption("—"));
                            }
                        });
                        let resp = tr
                            .response()
                            .on_hover_cursor(egui::CursorIcon::PointingHand);
                        if resp.clicked() {
                            clicked_ts = Some(ev.ts);
                        }
                    });
                }
            });

        if shown_total > EVENTS_ROWS_SHOWN {
            ui.add_space(4.0);
            let label = if self.show_all_events {
                "Show fewer".to_string()
            } else {
                format!("Show all {shown_total}")
            };
            if ui.small_button(label).clicked() {
                self.show_all_events = !self.show_all_events;
            }
        }

        if let Some(ts) = clicked_ts {
            let event_x = self.chart_data.x_of(ts);
            let end_x = self.chart_data.cpu.last().map_or(event_x, |p| p.x);
            let (zoom, select) = event_focus_window(event_x, end_x);
            self.follow = false;
            self.restore_x = Some(zoom);
            self.selection = Some(select);
            request_sync_pass(ui.ctx(), "zoom charts to clicked event");
        }
    }

    /// The per-process rows, re-aggregated only when something they depend
    /// on changed: straight away for a new selection (the user is looking
    /// for the result), at most every `PROCESS_TABLE_REFRESH` for new
    /// samples (a live session gets one or more a second). Changing the sort
    /// re-sorts the cached rows in place without re-aggregating.
    fn process_rows(&mut self) -> &[ProcessAgg] {
        let needs_aggregate = match &self.process_table {
            None => true,
            Some(t) => {
                t.selection != self.selection
                    || (t.sample_count != self.metrics.len()
                        && t.computed_at.elapsed() >= PROCESS_TABLE_REFRESH)
            }
        };
        if needs_aggregate {
            let mut rows = aggregate_processes(&self.metrics, self.selection_ts_range());
            sort_processes(&mut rows, self.process_sort, self.process_sort_desc);
            self.process_table = Some(ProcessTable {
                sample_count: self.metrics.len(),
                selection: self.selection,
                sort: self.process_sort,
                sort_desc: self.process_sort_desc,
                computed_at: Instant::now(),
                rows,
            });
        } else if let Some(table) = self.process_table.as_mut() {
            if table.sort != self.process_sort || table.sort_desc != self.process_sort_desc {
                sort_processes(&mut table.rows, self.process_sort, self.process_sort_desc);
                table.sort = self.process_sort;
                table.sort_desc = self.process_sort_desc;
            }
        }
        self.process_table.as_ref().map_or(&[], |t| &t.rows)
    }

    fn process_table(&mut self, ui: &mut egui::Ui) {
        let session_id = self.session.id;
        let started_at = self.session.started_at;
        let selection = self.selection;
        let last_chart_x = self.last_chart_x;
        let mut next_selection = selection;
        let mut show_all = self.show_all_processes;
        let mut sort_key = self.process_sort;
        let mut sort_desc = self.process_sort_desc;
        let procs = self.process_rows();
        let total = procs.len();
        let procs = if show_all {
            procs
        } else {
            &procs[..total.min(PROCESS_ROWS_SHOWN)]
        };

        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Processes").strong()).on_hover_text(
                "The busiest processes by CPU, memory, and disk I/O. Click any column header \
                 to sort. Δ columns show start→end growth across the window to highlight leaks.",
            );
            ui.label(theme::caption(match selection {
                Some((a, b)) => format!(
                    "{} – {} (+{a:.1} s – +{b:.1} s)",
                    format_wall_time(started_at + (a * 1000.0).round() as i64),
                    format_wall_time(started_at + (b * 1000.0).round() as i64),
                ),
                None => "whole session".to_string(),
            }));
            if let Some(visible_range) = last_chart_x {
                let already_selected =
                    selection.is_some_and(|sel| !live::bounds_moved(sel, visible_range));
                if ui
                    .add_enabled(
                        !already_selected,
                        egui::Button::new("Use visible chart range").small(),
                    )
                    .on_hover_text(
                        "Filter the process list to the charts' currently visible time range",
                    )
                    .clicked()
                {
                    next_selection = Some(visible_range);
                }
            }
            if selection.is_some()
                && ui
                    .small_button("Whole session")
                    .on_hover_text("Show processes across the entire session")
                    .clicked()
            {
                next_selection = None;
            }
        });
        if next_selection != selection {
            self.selection = next_selection;
            return;
        }
        if total == 0 {
            ui.weak("No process figures in this range.");
            return;
        }
        ui.add_space(4.0);
        let num = egui::Layout::right_to_left(egui::Align::Center);
        let columns: [(&str, ProcessSort, bool); 11] = [
            ("Name", ProcessSort::Name, false),
            ("Avg CPU", ProcessSort::AvgCpu, true),
            ("Peak CPU", ProcessSort::PeakCpu, true),
            ("Peak mem", ProcessSort::PeakMem, true),
            ("Δ Mem", ProcessSort::MemDelta, true),
            ("Peak disk", ProcessSort::PeakDisk, true),
            ("Handles", ProcessSort::Handles, true),
            ("Δ Hdl", ProcessSort::HandleDelta, true),
            ("Threads", ProcessSort::Threads, true),
            ("Δ Thr", ProcessSort::ThreadDelta, true),
            ("PID", ProcessSort::Pid, true),
        ];

        // Horizontal scroll keeps every column reachable on narrow windows
        // instead of clipping the rightmost figures off the card edge.
        egui::ScrollArea::horizontal()
            .id_salt(("process_table_hscroll", session_id))
            .show(ui, |ui| {
                egui_extras::TableBuilder::new(ui)
                    .id_salt(("process_table", session_id))
                    .striped(true)
                    .vscroll(false)
                    .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                    .column(egui_extras::Column::exact(180.0).clip(true))
                    .column(egui_extras::Column::exact(76.0))
                    .column(egui_extras::Column::exact(80.0))
                    .column(egui_extras::Column::exact(88.0))
                    .column(egui_extras::Column::exact(80.0))
                    .column(egui_extras::Column::exact(86.0))
                    .column(egui_extras::Column::exact(74.0))
                    .column(egui_extras::Column::exact(68.0))
                    .column(egui_extras::Column::exact(74.0))
                    .column(egui_extras::Column::exact(64.0))
                    .column(egui_extras::Column::exact(68.0))
                    .header(22.0, |mut header| {
                        for (label, key, right_align) in columns {
                            let active = sort_key == key;
                            let title = if active {
                                format!("{label} {}", if sort_desc { "▼" } else { "▲" })
                            } else {
                                label.to_string()
                            };
                            let text = if active {
                                RichText::new(title).small().color(theme::TEXT).strong()
                            } else {
                                theme::caption(title)
                            };
                            header.col(|ui| {
                                let draw = |ui: &mut egui::Ui| {
                                    if ui
                                        .add(egui::Button::new(text).frame(false))
                                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                                        .clicked()
                                    {
                                        if sort_key == key {
                                            sort_desc = !sort_desc;
                                        } else {
                                            sort_key = key;
                                            sort_desc = key.default_descending();
                                        }
                                    }
                                };
                                if right_align {
                                    ui.with_layout(num, draw);
                                } else {
                                    draw(ui);
                                }
                            });
                        }
                    })
                    .body(|mut body| {
                        for p in procs {
                            body.row(24.0, |mut tr| {
                                let cell = |tr: &mut egui_extras::TableRow, text: String| {
                                    tr.col(|ui| {
                                        ui.with_layout(num, |ui| ui.label(text));
                                    });
                                };
                                let colored_cell =
                                    |tr: &mut egui_extras::TableRow,
                                     text: String,
                                     color: Color32| {
                                        tr.col(|ui| {
                                            ui.with_layout(num, |ui| {
                                                ui.label(RichText::new(text).color(color));
                                            });
                                        });
                                    };
                                tr.col(|ui| {
                                    ui.add(egui::Label::new(&p.name).truncate())
                                        .on_hover_text(&p.name);
                                });
                                cell(&mut tr, format!("{:.1}%", p.avg_cpu_pct));
                                cell(&mut tr, format!("{:.1}%", p.peak_cpu_pct));
                                cell(&mut tr, format!("{:.0} MB", p.peak_mem_mb));
                                let mem_delta_color =
                                    level_color(p.mem_delta_mb as f64, 100.0, 500.0);
                                colored_cell(
                                    &mut tr,
                                    format_signed_mb(p.mem_delta_mb),
                                    if p.mem_delta_mb.round() == 0.0 {
                                        theme::MUTED
                                    } else {
                                        mem_delta_color
                                    },
                                );
                                cell(
                                    &mut tr,
                                    if p.peak_disk_bps > 0.0 {
                                        format_rate(p.peak_disk_bps)
                                    } else {
                                        "—".into()
                                    },
                                );
                                cell(
                                    &mut tr,
                                    p.peak_handle_count
                                        .map_or_else(|| "—".into(), |v| v.to_string()),
                                );
                                let hdl_color = match p.handle_delta {
                                    Some(d) if d > 0 => level_color(d as f64, 200.0, 1000.0),
                                    Some(d) if d < 0 => theme::TEXT,
                                    _ => theme::MUTED,
                                };
                                colored_cell(
                                    &mut tr,
                                    format_signed_count(p.handle_delta),
                                    hdl_color,
                                );
                                cell(
                                    &mut tr,
                                    p.peak_thread_count
                                        .map_or_else(|| "—".into(), |v| v.to_string()),
                                );
                                let thr_color = match p.thread_delta {
                                    Some(d) if d > 0 => level_color(d as f64, 10.0, 50.0),
                                    Some(d) if d < 0 => theme::TEXT,
                                    _ => theme::MUTED,
                                };
                                colored_cell(
                                    &mut tr,
                                    format_signed_count(p.thread_delta),
                                    thr_color,
                                );
                                tr.col(|ui| {
                                    ui.with_layout(num, |ui| {
                                        ui.label(theme::caption(p.pid.to_string()));
                                    });
                                });
                            });
                        }
                    });
            });
        if total > PROCESS_ROWS_SHOWN {
            ui.add_space(4.0);
            let label = if show_all {
                "Show fewer".to_string()
            } else {
                format!("Show all {total}")
            };
            if ui.small_button(label).clicked() {
                show_all = !show_all;
            }
        }
        self.show_all_processes = show_all;
        self.process_sort = sort_key;
        self.process_sort_desc = sort_desc;
    }

    fn do_export(&self, json: bool) -> Result<std::path::PathBuf, String> {
        let path = export::default_path(&agent_config::data_dir(), self.session.id, json);
        let result = (|| -> anyhow::Result<()> {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let file = std::fs::File::create(&path)?;
            if json {
                // What's on screen, so while live also the events the agent
                // hasn't written yet.
                let events: Vec<Event> = self.all_events().cloned().collect();
                export::export_json(&self.session, &self.metrics, &events, file)?;
            } else {
                export::export_csv(&self.metrics, file)?;
            }
            Ok(())
        })();
        match result {
            Ok(()) => {
                log::info!("exported session {} to {}", self.session.id, path.display());
                Ok(path)
            }
            Err(e) => {
                log::error!(
                    "export of session {} to {} failed: {e:#}",
                    self.session.id,
                    path.display()
                );
                Err(format!("{e:#}"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn steps(base_step_size: f64) -> [f64; 3] {
        nice_grid_steps(egui_plot::GridInput {
            bounds: (0.0, 100.0),
            base_step_size,
        })
    }

    fn approx(a: [f64; 3], b: [f64; 3]) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() <= y * 1e-9)
    }

    #[test]
    fn steps_walk_1_2_10_20_from_the_base() {
        // The first-Windows-run case: CPU zoomed to ~15–88% in a 140 pt
        // chart gives a base of ~4.3 → 10/20/100, so 20s get labels.
        assert!(approx(steps(4.3), [10.0, 20.0, 100.0]));
        assert!(approx(steps(10.0), [10.0, 20.0, 100.0]));
        assert!(approx(steps(11.0), [20.0, 100.0, 200.0]));
        assert!(approx(steps(1.3e6), [2e6, 1e7, 2e7]));
        assert!(approx(steps(0.03), [0.1, 0.2, 1.0]));
    }

    #[test]
    fn consecutive_steps_nest_and_are_at_most_5x_apart() {
        for base in [0.003, 0.7, 1.0, 4.3, 18.9, 250.0, 7.7e5, 1.3e6] {
            let [a, b, c] = steps(base);
            assert!(a >= base, "{base}: first step {a} below base");
            for (lo, hi) in [(a, b), (b, c)] {
                let ratio = hi / lo;
                assert!(ratio > 1.0 && ratio <= 5.0 + 1e-9, "{base}: ratio {ratio}");
                assert!(
                    (ratio - ratio.round()).abs() < 1e-9,
                    "{base}: {hi} not a multiple of {lo}"
                );
            }
        }
    }

    #[test]
    fn memory_hover_shows_percent_and_absolute_megabytes() {
        let started_at = 1_794_916_800_000;
        let mem_points = [PlotPoint::new(16.0, 30.6), PlotPoint::new(17.4, 34.97)];
        let mem_mb = [(20_000.0, 65_329.0), (22_848.0, 65_329.0)];
        let borrowed = SeriesSlice::Borrowed {
            points: &mem_points,
            start: 0,
        };
        let pos = HoverPosition::NearDataPoint {
            plot_name: MEM_SERIES,
            position: egui_plot::PlotPoint::new(17.4, 34.97),
            index: 1,
        };
        let expected_time = format_hover_time(started_at, 17.4);
        assert_eq!(
            mem_hover_label(&pos, started_at, &borrowed, &mem_mb, &[]).as_deref(),
            Some(format!("Memory: 35% (22848 MB of 65329 MB)\n{expected_time}").as_str())
        );
        // Downsampled hover index maps back through `orig_indices`.
        let downsampled = SeriesSlice::Downsampled {
            points: vec![mem_points[1]],
            orig_indices: vec![1],
        };
        let pos_ds = HoverPosition::NearDataPoint {
            plot_name: MEM_SERIES,
            position: egui_plot::PlotPoint::new(17.4, 34.97),
            index: 0,
        };
        assert_eq!(
            mem_hover_label(&pos_ds, started_at, &downsampled, &mem_mb, &[]).as_deref(),
            Some(format!("Memory: 35% (22848 MB of 65329 MB)\n{expected_time}").as_str())
        );
        // Event markers on the memory chart hover as what happened + time.
        let kinds = vec!["mem_spike".to_string()];
        let pos = HoverPosition::NearDataPoint {
            plot_name: "mem_spike",
            position: egui_plot::PlotPoint::new(3.0, 50.0),
            index: 0,
        };
        assert_eq!(
            mem_hover_label(&pos, started_at, &borrowed, &mem_mb, &kinds).as_deref(),
            Some(format!("Memory spike\n{}", format_hover_time(started_at, 3.0)).as_str())
        );
    }

    #[test]
    fn per_core_hover_names_the_processor() {
        let started_at = 1_794_916_800_000;
        let core = |ys: &[f64]| -> Vec<PlotPoint> {
            ys.iter()
                .enumerate()
                .map(|(i, &y)| PlotPoint::new(i as f64, y))
                .collect()
        };
        let cores = vec![core(&[5.0, 40.0]), core(&[6.0, 75.5]), core(&[7.0, 40.0])];
        let at = |x: f64, y: f64| HoverPosition::NearDataPoint {
            plot_name: PER_CORE_SERIES,
            position: PlotPoint::new(x, y),
            index: 0,
        };
        let t1 = format_hover_time(started_at, 1.0);
        assert_eq!(
            cpu_hover_label(&at(1.0, 75.5), started_at, &cores, &[]).as_deref(),
            Some(format!("CPU 1: 76%\n{t1}").as_str())
        );
        assert_eq!(
            cpu_hover_label(&at(1.0, 40.0), started_at, &cores, &[]).as_deref(),
            Some(format!("CPU 0, CPU 2: 40%\n{t1}").as_str()),
            "lines meeting at the point"
        );
        // The total is labelled as before.
        let total = HoverPosition::NearDataPoint {
            plot_name: "CPU",
            position: PlotPoint::new(1.0, 52.0),
            index: 1,
        };
        assert_eq!(
            cpu_hover_label(&total, started_at, &cores, &[]).as_deref(),
            Some(format!("CPU: 52%\n{t1}").as_str())
        );
    }

    #[test]
    fn cpu_performance_hover_shows_the_clock() {
        let started_at = 1_794_916_800_000;
        let perf_points = [PlotPoint::new(11.0, 100.0), PlotPoint::new(12.0, 106.9)];
        let freqs = [3600.0, 3850.1];
        let borrowed = SeriesSlice::Borrowed {
            points: &perf_points,
            start: 0,
        };
        let pos = HoverPosition::NearDataPoint {
            plot_name: PERF_SERIES,
            position: egui_plot::PlotPoint::new(12.0, 106.9),
            index: 1,
        };
        let t12 = format_hover_time(started_at, 12.0);
        assert_eq!(
            perf_hover_label(&pos, started_at, &borrowed, &freqs, &[]).as_deref(),
            Some(format!("Performance: 107% (3.85 GHz)\n{t12}").as_str())
        );
        // The limit line is a plain percentage.
        let pos = HoverPosition::NearDataPoint {
            plot_name: "Limit",
            position: egui_plot::PlotPoint::new(12.0, 100.0),
            index: 1,
        };
        assert_eq!(
            perf_hover_label(&pos, started_at, &borrowed, &freqs, &[]).as_deref(),
            Some(format!("Limit: 100%\n{t12}").as_str())
        );
    }

    #[test]
    fn event_markers_hover_with_what_and_when_only() {
        let started_at = 1_794_916_800_000;
        let kinds = vec!["cpu_spike".to_string()];
        let pos = HoverPosition::NearDataPoint {
            plot_name: "cpu_spike",
            position: egui_plot::PlotPoint::new(17.4, 55.0),
            index: 0,
        };
        assert_eq!(
            hover_label(&pos, started_at, format_pct, &kinds).as_deref(),
            Some(format!("CPU spike\n{}", format_hover_time(started_at, 17.4)).as_str())
        );
        let pos = HoverPosition::NearDataPoint {
            plot_name: "Read",
            position: egui_plot::PlotPoint::new(16.0, 21_700_000.0),
            index: 3,
        };
        assert_eq!(
            hover_label(&pos, started_at, format_rate, &kinds).as_deref(),
            Some(format!("Read: 22 MB/s\n{}", format_hover_time(started_at, 16.0)).as_str())
        );
    }

    #[test]
    fn four_charts_on_by_default_and_unrecorded_ones_say_why() {
        let shown: Vec<&str> = CHARTS
            .iter()
            .filter(|k| DEFAULT_SHOWN[k.index()])
            .map(|k| k.title())
            .collect();
        assert_eq!(shown, ["CPU", "Memory", "Disk", "Network"]);
        let empty = ChartData::new(0, &[]);
        assert!(ChartKind::Gpu.unavailable(&empty).is_some());
        assert!(ChartKind::Temperature.unavailable(&empty).is_some());
        assert!(ChartKind::ContextSwitches.unavailable(&empty).is_some());
        assert!(ChartKind::PageFaults.unavailable(&empty).is_some());
        assert!(ChartKind::Cpu.unavailable(&empty).is_none());
    }

    #[test]
    fn event_values_format_with_kind_specific_units() {
        assert_eq!(format_event_value("stall", 75.4), "75 ms");
        assert_eq!(format_event_value("stall", 2350.0), "2.35 s");
        assert_eq!(format_event_value("system_sleep", 125_000.0), "2m 05s");
        assert_eq!(format_event_value("cpu_spike", 94.2), "94.2%");
        assert_eq!(format_event_value("mem_spike", 91.0), "91.0%");
        assert_eq!(format_event_value("cpu_throttle", 70.0), "70.0%");
        assert_eq!(format_event_value("temp_spike", 86.5), "86.5 °C");
        assert_eq!(format_event_value("eventlog_error", 2.0), "—");
    }

    #[test]
    fn event_focus_window_clamps_to_session_bounds() {
        // Middle of a 200 s session: ±30 s chart zoom, ±10 s process selection.
        assert_eq!(
            event_focus_window(100.0, 200.0),
            ((70.0, 130.0), (90.0, 110.0))
        );
        // Near start: lower bound clamps to 0.
        assert_eq!(event_focus_window(4.0, 200.0), ((0.0, 34.0), (0.0, 14.0)));
        // Short 8 s session: both windows clamp cleanly inside [0, 8].
        assert_eq!(event_focus_window(4.0, 8.0), ((0.0, 8.0), (0.0, 8.0)));
    }

    #[test]
    fn filter_events_sorts_chronologically_and_respects_kind_filter() {
        let ev = |id: i64, ts: i64, kind: &str| Event {
            id,
            session_id: 1,
            ts,
            kind: kind.into(),
            value: 0.0,
            detail: None,
        };
        let list = [
            ev(2, 300, "stall"),
            ev(1, 100, "cpu_spike"),
            ev(3, 200, "stall"),
        ];
        let all: Vec<i64> = filter_events(&list, None).iter().map(|e| e.ts).collect();
        assert_eq!(all, [100, 200, 300]);
        let stalls: Vec<i64> = filter_events(&list, Some("stall"))
            .iter()
            .map(|e| e.ts)
            .collect();
        assert_eq!(stalls, [200, 300]);
    }

    #[test]
    fn signed_delta_formatters_show_sign_and_missing_dash() {
        assert_eq!(format_signed_mb(124.4), "+124 MB");
        assert_eq!(format_signed_mb(-12.2), "-12 MB");
        assert_eq!(format_signed_mb(0.1), "0 MB");
        assert_eq!(format_signed_count(Some(420)), "+420");
        assert_eq!(format_signed_count(Some(-3)), "-3");
        assert_eq!(format_signed_count(Some(0)), "0");
        assert_eq!(format_signed_count(None), "—");
    }

    #[test]
    fn timeline_selection_orders_clamps_and_rejects_tiny_drags() {
        assert_eq!(
            timeline_selection_range(30.0, 10.0, Some((0.0, 100.0))),
            Some((10.0, 30.0))
        );
        assert_eq!(
            timeline_selection_range(-15.0, 120.0, Some((0.0, 100.0))),
            Some((0.0, 100.0))
        );
        assert_eq!(
            timeline_selection_range(20.0, 20.01, Some((0.0, 100.0))),
            None,
            "tiny twitch should not collapse charts"
        );
        assert_eq!(
            timeline_selection_range(-10.0, -2.0, Some((0.0, 100.0))),
            None,
            "entirely outside session clamps to zero width"
        );
    }

    #[test]
    fn session_x_range_returns_span_with_minimum_width() {
        let empty = ChartData::new(0, &[]);
        assert_eq!(session_x_range(&empty), None);

        let one = ChartData::new(1000, &[test_sample(1000, 10.0)]);
        assert_eq!(session_x_range(&one), Some((0.0, 1.0)));

        let multi = ChartData::new(1000, &[test_sample(1000, 10.0), test_sample(101_000, 20.0)]);
        assert_eq!(session_x_range(&multi), Some((0.0, 100.0)));
    }

    fn test_sample(ts: i64, cpu_pct: f32) -> MetricSample {
        MetricSample {
            ts,
            cpu_pct,
            cpu_per_core_pct: Vec::new(),
            mem_used_mb: 8_000.0,
            mem_available_mb: 8_000.0,
            disk_read_bps: 1_000_000.0,
            disk_write_bps: 500_000.0,
            net_rx_bps: 200_000.0,
            net_tx_bps: 100_000.0,
            context_switches_per_sec: 1000.0,
            page_faults_per_sec: 100.0,
            gpu_pct: None,
            disk_queue_len: None,
            temps: Vec::new(),
            cpu_perf: None,
            fps: None,
            frametime_p99_ms: None,
            top_processes: Vec::new(),
        }
    }

    fn test_detail_view(session_id: i64, secs: usize, live: bool) -> DetailView {
        let started_at = 1_000_000;
        let metrics: Vec<MetricSample> = (0..=secs)
            .map(|s| test_sample(started_at + (s as i64) * 1000, (s % 100) as f32))
            .collect();
        let ended_at = (!live).then_some(started_at + (secs as i64) * 1000);
        let session = Session {
            id: session_id,
            started_at,
            ended_at,
            label: Some("Test".into()),
            host_info: None,
        };
        let chart_data = ChartData::new(started_at, &metrics);
        let summary = Summary::of(&chart_data);
        DetailView {
            session,
            metrics,
            events: Vec::new(),
            chart_data,
            summary,
            process_table: None,
            show_all_processes: false,
            process_sort: ProcessSort::PeakCpu,
            process_sort_desc: true,
            event_filter: None,
            show_all_events: false,
            selection: None,
            last_chart_x: None,
            drag_start: None,
            renaming: None,
            export_status: None,
            status: None,
            delete_confirm: false,
            live: live.then(|| LiveFeed {
                last_event_id: 0,
                buffered_events: Vec::new(),
                pending_events: Vec::new(),
                last_poll: Instant::now(),
            }),
            follow: true,
            restore_x: None,
            reset_bounds: false,
            show_cores: false,
        }
    }

    fn run_charts_frame(
        ctx: &egui::Context,
        view: &mut DetailView,
        events: Vec<egui::Event>,
        time: f64,
    ) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1000.0, 1200.0),
            )),
            events,
            time: Some(time),
            ..Default::default()
        };
        let output = ctx.run_ui(input, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                view.chart_controls(ui);
                view.charts(ui);
            });
        });
        output.drop_without_applying_deltas();
    }

    fn chart_x_bounds(ctx: &egui::Context, session_id: i64, kind: ChartKind) -> (f64, f64) {
        let mem = egui_plot::PlotMemory::load(ctx, chart_plot_id(session_id, kind))
            .expect("plot memory should exist after rendering");
        let b = mem.bounds();
        (b.min()[0], b.max()[0])
    }

    fn chart_mem(ctx: &egui::Context, session_id: i64, kind: ChartKind) -> egui_plot::PlotMemory {
        egui_plot::PlotMemory::load(ctx, chart_plot_id(session_id, kind))
            .expect("plot memory should exist after rendering")
    }

    #[test]
    fn dragging_bottom_chart_syncs_all_charts_in_same_frame() {
        let ctx = egui::Context::default();
        let mut view = test_detail_view(101, 100, false);
        run_charts_frame(&ctx, &mut view, Vec::new(), 0.0);

        let initial = chart_x_bounds(&ctx, 101, ChartKind::Cpu);
        for kind in [ChartKind::Memory, ChartKind::Disk, ChartKind::Network] {
            assert!(!live::bounds_moved(
                initial,
                chart_x_bounds(&ctx, 101, kind)
            ));
        }

        // Drag the bottom (Network) chart horizontally: charts above it must
        // move in sync on that very same frame without waiting for another input.
        let net_rect = *chart_mem(&ctx, 101, ChartKind::Network).transform().frame();
        let p0 = net_rect.center();
        let p1 = egui::pos2(p0.x - 120.0, p0.y);
        run_charts_frame(
            &ctx,
            &mut view,
            vec![
                egui::Event::PointerMoved(p0),
                egui::Event::PointerButton {
                    pos: p0,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            0.1,
        );
        run_charts_frame(&ctx, &mut view, vec![egui::Event::PointerMoved(p1)], 0.2);
        run_charts_frame(
            &ctx,
            &mut view,
            vec![egui::Event::PointerButton {
                pos: p1,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
            0.3,
        );

        let net_x = chart_x_bounds(&ctx, 101, ChartKind::Network);
        assert!(
            live::bounds_moved(initial, net_x),
            "dragging Network should move its x range"
        );
        for kind in [ChartKind::Cpu, ChartKind::Memory, ChartKind::Disk] {
            let x = chart_x_bounds(&ctx, 101, kind);
            assert!(
                !live::bounds_moved(net_x, x),
                "{kind:?} x bounds {x:?} did not stay synced with Network {net_x:?}"
            );
        }
        assert!(view.charts_are_modified(&ctx, &DEFAULT_SHOWN));
    }

    #[test]
    fn dragging_chart_while_live_following_pauses_follow_and_syncs_all_charts() {
        let ctx = egui::Context::default();
        let mut view = test_detail_view(102, 400, true);
        run_charts_frame(&ctx, &mut view, Vec::new(), 0.0);

        assert!(view.follow);
        let follow_x = (100.0, 400.0);
        for kind in [
            ChartKind::Cpu,
            ChartKind::Memory,
            ChartKind::Disk,
            ChartKind::Network,
        ] {
            assert!(!live::bounds_moved(
                follow_x,
                chart_x_bounds(&ctx, 102, kind)
            ));
        }

        let disk_rect = *chart_mem(&ctx, 102, ChartKind::Disk).transform().frame();
        let p0 = disk_rect.center();
        let p1 = egui::pos2(p0.x + 150.0, p0.y);
        run_charts_frame(
            &ctx,
            &mut view,
            vec![
                egui::Event::PointerMoved(p0),
                egui::Event::PointerButton {
                    pos: p0,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            0.1,
        );
        run_charts_frame(&ctx, &mut view, vec![egui::Event::PointerMoved(p1)], 0.2);

        assert!(!view.follow, "panning a chart should pause live follow");
        let disk_x = chart_x_bounds(&ctx, 102, ChartKind::Disk);
        assert!(live::bounds_moved(follow_x, disk_x));
        for kind in [ChartKind::Cpu, ChartKind::Memory, ChartKind::Network] {
            let x = chart_x_bounds(&ctx, 102, kind);
            assert!(
                !live::bounds_moved(disk_x, x),
                "{kind:?} x bounds {x:?} did not sync with Disk {disk_x:?}"
            );
        }
    }

    #[test]
    fn selecting_timeline_range_zooms_all_charts_and_double_click_resets() {
        let ctx = egui::Context::default();
        let mut view = test_detail_view(103, 100, false);
        run_charts_frame(&ctx, &mut view, Vec::new(), 0.0);

        let initial = chart_x_bounds(&ctx, 103, ChartKind::Cpu);
        let tl_mem = egui_plot::PlotMemory::load(&ctx, timeline_plot_id(103))
            .expect("timeline plot memory should exist");
        let tl_transform = tl_mem.transform();
        let y = tl_transform.frame().center().y;
        let p0 = egui::pos2(tl_transform.position_from_point_x(25.0), y);
        let p1 = egui::pos2(tl_transform.position_from_point_x(60.0), y);

        run_charts_frame(
            &ctx,
            &mut view,
            vec![
                egui::Event::PointerMoved(p0),
                egui::Event::PointerButton {
                    pos: p0,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            0.1,
        );
        run_charts_frame(&ctx, &mut view, vec![egui::Event::PointerMoved(p1)], 0.2);
        run_charts_frame(
            &ctx,
            &mut view,
            vec![egui::Event::PointerButton {
                pos: p1,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
            0.3,
        );

        let sel = view.selection.expect("timeline drag should set selection");
        assert!(
            (sel.0 - 25.0).abs() < 2.0 && (sel.1 - 60.0).abs() < 2.0,
            "{sel:?}"
        );
        for kind in [
            ChartKind::Cpu,
            ChartKind::Memory,
            ChartKind::Disk,
            ChartKind::Network,
        ] {
            let x = chart_x_bounds(&ctx, 103, kind);
            assert!(
                !live::bounds_moved(sel, x),
                "{kind:?} did not zoom to timeline selection {sel:?}: got {x:?}"
            );
        }

        // Double-clicking the timeline clears the selection and resets all charts.
        let mid = tl_transform.frame().center();
        for t in [0.5, 0.55] {
            run_charts_frame(
                &ctx,
                &mut view,
                vec![
                    egui::Event::PointerMoved(mid),
                    egui::Event::PointerButton {
                        pos: mid,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                t,
            );
            run_charts_frame(
                &ctx,
                &mut view,
                vec![egui::Event::PointerButton {
                    pos: mid,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                t + 0.02,
            );
        }
        assert_eq!(view.selection, None);
        for kind in [
            ChartKind::Cpu,
            ChartKind::Memory,
            ChartKind::Disk,
            ChartKind::Network,
        ] {
            let mem = chart_mem(&ctx, 103, kind);
            assert_eq!(mem.auto_bounds, egui::Vec2b::TRUE, "{kind:?} should reset");
            let x = (mem.bounds().min()[0], mem.bounds().max()[0]);
            assert!(!live::bounds_moved(initial, x));
        }
    }

    #[test]
    fn reset_restores_all_charts_x_and_y_including_on_double_click() {
        let ctx = egui::Context::default();
        let mut view = test_detail_view(104, 100, false);
        run_charts_frame(&ctx, &mut view, Vec::new(), 0.0);
        let initial = chart_x_bounds(&ctx, 104, ChartKind::Cpu);

        // Drag CPU diagonally so CPU's Y is also shifted away from auto-bounds.
        let cpu_rect = *chart_mem(&ctx, 104, ChartKind::Cpu).transform().frame();
        let p0 = cpu_rect.center();
        let p1 = egui::pos2(p0.x - 100.0, p0.y - 30.0);
        run_charts_frame(
            &ctx,
            &mut view,
            vec![
                egui::Event::PointerMoved(p0),
                egui::Event::PointerButton {
                    pos: p0,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            0.1,
        );
        run_charts_frame(&ctx, &mut view, vec![egui::Event::PointerMoved(p1)], 0.2);
        run_charts_frame(
            &ctx,
            &mut view,
            vec![egui::Event::PointerButton {
                pos: p1,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
            0.3,
        );
        assert!(!chart_mem(&ctx, 104, ChartKind::Cpu).auto_bounds.y);
        view.selection = Some((20.0, 50.0));
        assert!(view.charts_are_modified(&ctx, &DEFAULT_SHOWN));

        // Double-click Network (not CPU!): every chart's X *and* Y must reset
        // and any active timeline selection must be cleared.
        let net_mid = chart_mem(&ctx, 104, ChartKind::Network)
            .transform()
            .frame()
            .center();
        for t in [0.5, 0.55] {
            run_charts_frame(
                &ctx,
                &mut view,
                vec![
                    egui::Event::PointerMoved(net_mid),
                    egui::Event::PointerButton {
                        pos: net_mid,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                t,
            );
            run_charts_frame(
                &ctx,
                &mut view,
                vec![egui::Event::PointerButton {
                    pos: net_mid,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                t + 0.02,
            );
        }
        assert_eq!(view.selection, None);
        assert!(!view.charts_are_modified(&ctx, &DEFAULT_SHOWN));
        for kind in [
            ChartKind::Cpu,
            ChartKind::Memory,
            ChartKind::Disk,
            ChartKind::Network,
        ] {
            let mem = chart_mem(&ctx, 104, kind);
            assert_eq!(
                mem.auto_bounds,
                egui::Vec2b::TRUE,
                "{kind:?} should have auto_bounds restored on both X and Y"
            );
            let x = (mem.bounds().min()[0], mem.bounds().max()[0]);
            assert!(!live::bounds_moved(initial, x));
        }
    }

    #[test]
    fn box_zoom_on_middle_chart_syncs_upper_and_lower_charts_and_reset_flag_restores() {
        let ctx = egui::Context::default();
        let mut view = test_detail_view(105, 100, false);
        run_charts_frame(&ctx, &mut view, Vec::new(), 0.0);
        let initial = chart_x_bounds(&ctx, 105, ChartKind::Cpu);

        // Right-drag box zoom on Disk (chart #3 of 4). Send a tiny move near
        // `p0` so `drag_started()` records `last_click_pos_for_zoom` at `p0`.
        let disk_transform = chart_mem(&ctx, 105, ChartKind::Disk).transform();
        let frame = *disk_transform.frame();
        let p0 = egui::pos2(
            disk_transform.position_from_point_x(20.0),
            frame.top() + 10.0,
        );
        let p_start = egui::pos2(p0.x + 8.0, p0.y + 8.0);
        let p1 = egui::pos2(
            disk_transform.position_from_point_x(45.0),
            frame.bottom() - 10.0,
        );
        run_charts_frame(
            &ctx,
            &mut view,
            vec![
                egui::Event::PointerMoved(p0),
                egui::Event::PointerButton {
                    pos: p0,
                    button: egui::PointerButton::Secondary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            0.1,
        );
        run_charts_frame(
            &ctx,
            &mut view,
            vec![egui::Event::PointerMoved(p_start)],
            0.15,
        );
        run_charts_frame(&ctx, &mut view, vec![egui::Event::PointerMoved(p1)], 0.2);
        run_charts_frame(
            &ctx,
            &mut view,
            vec![egui::Event::PointerButton {
                pos: p1,
                button: egui::PointerButton::Secondary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
            0.3,
        );

        let disk_x = chart_x_bounds(&ctx, 105, ChartKind::Disk);
        assert!(
            (disk_x.0 - 20.0).abs() < 2.0 && (disk_x.1 - 45.0).abs() < 2.0,
            "box zoom should zoom Disk to ~[20, 45], got {disk_x:?}"
        );
        for kind in [ChartKind::Cpu, ChartKind::Memory, ChartKind::Network] {
            let x = chart_x_bounds(&ctx, 105, kind);
            assert!(
                !live::bounds_moved(disk_x, x),
                "{kind:?} x bounds {x:?} did not sync with Disk box zoom {disk_x:?}"
            );
        }

        // Trigger the exact reset path used by the "Reset zoom" button and
        // confirm it clears the timeline selection as well.
        view.selection = Some((20.0, 45.0));
        view.reset_all_charts(&ctx, "reset chart zoom");
        run_charts_frame(&ctx, &mut view, Vec::new(), 0.4);
        assert_eq!(view.selection, None);
        assert!(!view.charts_are_modified(&ctx, &DEFAULT_SHOWN));
        for kind in [
            ChartKind::Cpu,
            ChartKind::Memory,
            ChartKind::Disk,
            ChartKind::Network,
        ] {
            let mem = chart_mem(&ctx, 105, kind);
            assert_eq!(mem.auto_bounds, egui::Vec2b::TRUE);
            let x = (mem.bounds().min()[0], mem.bounds().max()[0]);
            assert!(!live::bounds_moved(initial, x));
        }
    }

    #[test]
    fn dense_multi_hour_session_renders_zooms_and_resets_cleanly() {
        let ctx = egui::Context::default();
        // 4-hour 1 Hz session (14,401 samples), well past the downsampling threshold.
        let mut view = test_detail_view(106, 14_400, false);
        view.show_cores = true;
        run_charts_frame(&ctx, &mut view, Vec::new(), 0.0);

        let initial = chart_x_bounds(&ctx, 106, ChartKind::Cpu);
        assert!(
            initial.0 <= 1.0 && initial.1 >= 14_399.0,
            "full-session bounds should still span all 4 hours when downsampled: {initial:?}"
        );

        // Zoom to a 60 s window and verify all stacked charts stay synced.
        view.restore_x = Some((5_000.0, 5_060.0));
        run_charts_frame(&ctx, &mut view, Vec::new(), 0.1);
        for kind in [
            ChartKind::Cpu,
            ChartKind::Memory,
            ChartKind::Disk,
            ChartKind::Network,
        ] {
            let x = chart_x_bounds(&ctx, 106, kind);
            assert!(
                !live::bounds_moved((5_000.0, 5_060.0), x),
                "{kind:?} should zoom cleanly on dense session: got {x:?}"
            );
        }

        // Reset restores the full 4-hour span.
        view.reset_all_charts(&ctx, "reset dense session");
        run_charts_frame(&ctx, &mut view, Vec::new(), 0.2);
        let after_reset = chart_x_bounds(&ctx, 106, ChartKind::Cpu);
        assert!(!live::bounds_moved(initial, after_reset));
    }
}
