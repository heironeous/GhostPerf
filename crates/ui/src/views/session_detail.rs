use std::time::{Duration, Instant};

use egui_plot::{HoverPosition, Legend, Line, Plot, PlotPoint, VLine};
use storage::{Event, MetricSample, NewEvent, PendingData, Session};

use crate::agent_link::AgentLink;
use crate::app::Action;
use crate::chart_data::{first_visible, visible, ChartData};
use crate::data::Db;
use crate::export;
use crate::format::{
    format_celsius, format_datetime, format_duration, format_mb, format_mhz, format_pct,
    format_queue, format_rate,
};
use crate::live;
use crate::process_agg::{aggregate_processes, ProcessAgg};
use crate::views::confirm_delete::{self, Choice};

/// How often a live view reads the database when no `tail` has come in
/// (the agent isn't answering, or answers without new data). Cheap: two
/// indexed queries for rows it doesn't have yet.
const LIVE_DB_POLL: Duration = Duration::from_secs(1);

/// At most how often a live session's per-process table is re-aggregated
/// as samples arrive. It walks every process of every sample in the
/// selection (or the whole session), which for a long recording is far
/// more work than drawing the charts.
const PROCESS_TABLE_REFRESH: Duration = Duration::from_secs(1);

/// The per-process table's rows, and what they were computed from.
struct ProcessTable {
    sample_count: usize,
    selection: Option<(f64, f64)>,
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

/// One y-axis width (ui points) for every chart *and* the overview strip.
/// `egui_plot` otherwise sizes each plot's y-axis to its own tick labels
/// ("100" vs "20000000"), so each plot area started at a different x and
/// the same timestamp was drawn up to ~50 px apart from one chart to the
/// next (measured on the first Windows run), which defeats reading down
/// the stack. The axis still grows if a label is wider than this, so the
/// `format_*` label functions are kept short enough to fit (see the
/// `format` tests).
const Y_AXIS_WIDTH: f32 = 72.0;
const PLOT_HEIGHT: f32 = 140.0;
const OVERVIEW_HEIGHT: f32 = 60.0;
/// Width of the title column left of every plot. Fixed, and the same for
/// all of them including the overview strip, for the same reason as
/// `Y_AXIS_WIDTH`: the plots must start at the same x. Wide enough for the
/// longest title ("Temperature") on one line.
const TITLE_WIDTH: f32 = 96.0;
/// Height of the one-line row shown in place of a chart with no data.
const UNAVAILABLE_HEIGHT: f32 = 24.0;

const DISK_QUEUE_HINT: &str = "Average number of disk requests waiting or in service, \
    all physical disks. Sustained values above about 2 per disk mean I/O is backing up, \
    even when the byte rates above look low.";
const CPU_PERF_HINT: &str = "Performance: the CPU's speed relative to its base clock \
    (over 100% is turbo; the clock is on hover). Limit: the most the CPU is currently \
    allowed, 100% when nothing holds it back. A limit dropping under load is the CPU \
    throttling for heat or power (marked as cpu_throttle). Windows doesn't say which.";
const TEMP_HINT: &str = "Every temperature sensor Windows exposes without admin rights: \
    GPUs (as Task Manager reads them) and ACPI thermal zones (a motherboard or chassis \
    sensor, never the CPU die). The CPU's own temperature isn't readable this way.";

const PERF_SERIES: &str = "Performance";

const CPU_HINT: &str = "Whole-machine CPU use. Tick \"Per core\" in the legend to add a \
    line for each logical processor; hover one to see which (CPU 0, CPU 1, … as Task \
    Manager numbers them).";

/// The legend entry, and the name of every line, of the CPU chart's
/// per-processor series. One name, so the legend has a single entry that
/// shows or hides them all, however many processors there are: a legend
/// entry each would overflow the chart on a many-core machine. The hover
/// text tells them apart instead (`cpu_hover_label`).
const PER_CORE_SERIES: &str = "Per core";

/// Muted and thin, so the total stays the line that stands out.
const PER_CORE_COLOR: egui::Color32 = egui::Color32::from_rgb(110, 135, 170);

/// The CPU chart's hover. Every per-processor line has the same name, so
/// which processor it is comes from finding the point under the cursor in
/// `cores`: `CPU 3: 45%`, or `CPU 3, CPU 7: 45%` when lines meet there.
fn cpu_hover_label(
    pos: &HoverPosition<'_>,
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
                    "{}: {}\n{:.1} s",
                    names.join(", "),
                    format_pct(position.y),
                    position.x
                ));
            }
        }
    }
    hover_label(pos, format_pct, event_kinds)
}

/// Lays out one plot with its title in a column to its left, vertically
/// centered, with `hint` on hover. The title used to be only the legend's
/// series name, inside the plot's corner, which is easy to miss when
/// scanning down the stack.
fn titled(
    ui: &mut egui::Ui,
    title: &str,
    hint: &str,
    height: f32,
    add_plot: impl FnOnce(&mut egui::Ui),
) {
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(
            egui::vec2(TITLE_WIDTH, height),
            egui::Layout::centered_and_justified(egui::Direction::TopDown),
            |ui| ui.strong(title).on_hover_text(hint),
        );
        add_plot(ui);
    });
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
/// markers (`VLine`s, named after their kind) get just their name and time:
/// the "value" of a vertical line is only wherever the cursor happens to be.
fn hover_label(
    pos: &HoverPosition<'_>,
    fmt: fn(f64) -> String,
    event_kinds: &[String],
) -> Option<String> {
    Some(match pos {
        HoverPosition::NearDataPoint {
            plot_name,
            position,
            ..
        } if event_kinds.iter().any(|k| k == plot_name) => {
            format!("{plot_name}\n{:.1} s", position.x)
        }
        HoverPosition::NearDataPoint {
            plot_name,
            position,
            ..
        } => format!("{plot_name}: {}\n{:.1} s", fmt(position.y), position.x),
        HoverPosition::Elsewhere { position } => {
            format!("{}\n{:.1} s", fmt(position.y), position.x)
        }
    })
}

const MEM_SERIES: &str = "Mem used";

/// The memory chart plots percent of total, so the absolute figures that
/// used to be its y-axis live in its hover text instead:
/// `Mem used: 35% (22848 MB of 65329 MB)`. `mem_mb[i]` is `(used, total)`
/// for the `i`th plotted point, which is what `index` refers to.
fn mem_hover_label(
    pos: &HoverPosition<'_>,
    mem_mb: &[(f32, f32)],
    event_kinds: &[String],
) -> Option<String> {
    if let HoverPosition::NearDataPoint {
        plot_name,
        position,
        index,
    } = pos
    {
        if *plot_name == MEM_SERIES {
            if let Some(&(used, total)) = mem_mb.get(*index) {
                return Some(format!(
                    "{MEM_SERIES}: {} ({} of {})\n{:.1} s",
                    format_pct(position.y),
                    format_mb(used as f64),
                    format_mb(total as f64),
                    position.x
                ));
            }
        }
    }
    hover_label(pos, format_pct, event_kinds)
}

/// The CPU performance chart's hover adds the clock behind the percentage:
/// `Performance: 107% (3.85 GHz)`. `freq_mhz[i]` belongs to the `i`th
/// plotted point, as in [`mem_hover_label`].
fn perf_hover_label(
    pos: &HoverPosition<'_>,
    freq_mhz: &[f32],
    event_kinds: &[String],
) -> Option<String> {
    if let HoverPosition::NearDataPoint {
        plot_name,
        position,
        index,
    } = pos
    {
        if *plot_name == PERF_SERIES {
            if let Some(&mhz) = freq_mhz.get(*index) {
                return Some(format!(
                    "{PERF_SERIES}: {} ({})\n{:.1} s",
                    format_pct(position.y),
                    format_mhz(mhz as f64),
                    position.x
                ));
            }
        }
    }
    hover_label(pos, format_pct, event_kinds)
}

/// A one-line row in place of a chart that has nothing to show, so a
/// missing sensor reads as "not available" rather than as a recording fault.
fn unavailable(ui: &mut egui::Ui, title: &str, hint: &str, message: &str) {
    titled(ui, title, hint, UNAVAILABLE_HEIGHT, |ui| {
        ui.weak(message);
    });
}

/// Color per event `kind`, shared between the chart markers and the legend
/// so a stall always looks like a stall across the view.
fn event_color(kind: &str) -> egui::Color32 {
    match kind {
        "stall" => egui::Color32::from_rgb(255, 165, 0),
        "cpu_spike" => egui::Color32::RED,
        "mem_spike" => egui::Color32::from_rgb(200, 0, 200),
        "temp_spike" => egui::Color32::from_rgb(255, 90, 60),
        "cpu_throttle" => egui::Color32::from_rgb(0, 190, 190),
        k if k.starts_with("eventlog_") => egui::Color32::GRAY,
        _ => egui::Color32::LIGHT_BLUE,
    }
}

/// The overview/selector strip under the charts: CPU over the whole session,
/// where dragging selects a time range (`selection`, in seconds since the
/// start) for the per-process table. A free function over the fields it
/// changes, so `DetailView::charts` can call it while it still borrows the
/// chart data for the points.
fn overview(
    ui: &mut egui::Ui,
    session_id: i64,
    points: &[PlotPoint],
    selection: &mut Option<(f64, f64)>,
    drag_start: &mut Option<f64>,
) {
    let response = Plot::new(("overview", session_id))
        .height(OVERVIEW_HEIGHT)
        .show_axes([true, true])
        .show_grid([true, false])
        .y_axis_min_width(Y_AXIS_WIDTH)
        .y_axis_formatter(|_mark, _range| String::new())
        .label_formatter(|pos| {
            let x = match pos {
                HoverPosition::NearDataPoint { position, .. }
                | HoverPosition::Elsewhere { position } => position.x,
            };
            Some(format!("{x:.1} s"))
        })
        .allow_drag(false)
        .allow_zoom(false)
        .allow_scroll(false)
        .allow_boxed_zoom(false)
        .show(ui, |plot_ui| {
            plot_ui.line(Line::new("CPU %", points));
            if let Some((a, b)) = *selection {
                plot_ui.vline(VLine::new("start", a).color(egui::Color32::YELLOW));
                plot_ui.vline(VLine::new("end", b).color(egui::Color32::YELLOW));
            }

            let plot_response = plot_ui.response();
            if plot_response.drag_started() {
                *drag_start = plot_ui.pointer_coordinate().map(|p| p.x);
            }
            if plot_response.dragged() {
                if let (Some(start), Some(cur)) = (*drag_start, plot_ui.pointer_coordinate()) {
                    *selection = Some(if start <= cur.x {
                        (start, cur.x)
                    } else {
                        (cur.x, start)
                    });
                }
            }
            if plot_response.drag_stopped() {
                *drag_start = None;
            }
            if plot_response.double_clicked() {
                *selection = None;
            }
        });
    response
        .response
        .on_hover_text("Drag to select a time range");
}

pub struct DetailView {
    session: Session,
    metrics: Vec<MetricSample>,
    events: Vec<Event>,
    /// The charts' points, extended along with `metrics`.
    chart_data: ChartData,
    /// Cached, see `process_table`.
    process_table: Option<ProcessTable>,
    /// Brush-selected window, in seconds-since-session-start (the same unit
    /// used for the plots' x axis) — `None` means "whole session".
    selection: Option<(f64, f64)>,
    drag_start: Option<f64>,
    label_edit: String,
    export_path: String,
    export_as_json: bool,
    /// Result of the last Export click (`Ok(path)` / `Err(message)`), shown
    /// next to the export controls rather than in `status`; see
    /// `export_controls`.
    export_status: Option<Result<String, String>>,
    /// Rename/delete failures, shown under the header next to those buttons.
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
    /// Whether the CPU chart draws every logical processor, toggled from its
    /// legend's "Per core" entry. Off when a session opens: a line per
    /// processor buries the total on a many-core machine.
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
        let label_edit = session.label.clone().unwrap_or_default();
        let default_ext = "csv";
        let export_path = agent_config::data_dir()
            .join("exports")
            .join(format!("session-{id}.{default_ext}"))
            .display()
            .to_string();
        let chart_data = ChartData::new(session.started_at, &metrics);
        Ok(Self {
            session,
            metrics,
            events,
            chart_data,
            process_table: None,
            selection: None,
            drag_start: None,
            label_edit,
            export_path,
            export_as_json: false,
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
        let Some(feed) = &self.live else {
            link.watch(None);
            return;
        };
        let id = self.session.id;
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
        self.chart_data.append(&new_samples);
        self.metrics.extend(new_samples);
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

        ui.horizontal(|ui| {
            if ui.button("← Sessions").clicked() {
                action = Some(Action::BackToSessions);
            }
            ui.separator();
            ui.label(format!("Session #{}", self.session.id));
            ui.label(format_datetime(self.session.started_at));
            if self.live.is_some() {
                ui.label(format_duration(
                    self.session.started_at,
                    Some(live::now_millis()),
                ));
                if link.is_recording(self.session.id) {
                    ui.colored_label(egui::Color32::RED, "● Recording");
                } else {
                    // A session left open by an agent that crashed looks
                    // the same in the database until the agent restarts and
                    // closes it; don't present it as live data.
                    ui.colored_label(egui::Color32::YELLOW, "● Recording?")
                        .on_hover_text(
                            "The agent isn't answering, so this shows only what it has \
                             written to the database so far (every 10 s by default). If \
                             the agent stopped unexpectedly, it closes this session the \
                             next time it starts.",
                        );
                }
            } else {
                ui.label(format_duration(
                    self.session.started_at,
                    self.session.ended_at,
                ));
            }
        });

        ui.horizontal(|ui| {
            ui.label("Label:");
            ui.text_edit_singleline(&mut self.label_edit);
            if ui.button("Save").clicked() {
                let label = (!self.label_edit.trim().is_empty())
                    .then(|| self.label_edit.trim().to_string());
                if let Err(e) = db.rename(self.session.id, label.as_deref()) {
                    self.status = Some(format!("rename failed: {e:#}"));
                } else {
                    self.session.label = label;
                }
            }
            ui.separator();
            if ui.button("Delete session").clicked() {
                self.delete_confirm = true;
            }
        });
        if self.delete_confirm {
            match confirm_delete::show(ui.ctx(), &self.session) {
                Some(Choice::Delete) => {
                    self.delete_confirm = false;
                    if let Err(e) = db.delete(self.session.id) {
                        self.status = Some(format!("delete failed: {e:#}"));
                    } else {
                        action = Some(Action::BackToSessions);
                    }
                }
                Some(Choice::Cancel) => self.delete_confirm = false,
                None => {}
            }
        }

        if let Some(status) = &self.status {
            ui.colored_label(egui::Color32::YELLOW, status);
        }

        if self.metrics.is_empty() {
            ui.label(if self.live.is_some() {
                "Waiting for the first sample…"
            } else {
                "No samples recorded for this session."
            });
            return action;
        }

        ui.separator();
        if self.live.is_some() {
            ui.horizontal(|ui| {
                if self.follow {
                    ui.weak(format!(
                        "Following the last {:.0} minutes as they're recorded. Drag or zoom a \
                         chart to look back.",
                        live::FOLLOW_WINDOW_SECS / 60.0
                    ));
                } else if ui
                    .button("▶ Jump to live")
                    .on_hover_text("Follow the newest data again")
                    .clicked()
                {
                    self.follow = true;
                }
            });
        }
        self.charts(ui);

        ui.separator();
        ui.horizontal(|ui| {
            if let Some((a, b)) = self.selection {
                ui.label(format!("Selected: {a:.1}s – {b:.1}s"));
                if ui.button("Clear selection").clicked() {
                    self.selection = None;
                }
            } else {
                ui.weak("Drag on the overview strip below the charts to select a time range.");
            }
        });

        ui.separator();
        self.process_table(ui);

        // Export controls aren't drawn here: they live in a bottom panel,
        // always visible like a status bar; see `app.rs`.
        action
    }

    fn charts(&mut self, ui: &mut egui::Ui) {
        // Follow mode (Phase 7): every chart is pinned to the trailing
        // window, and given only the points in it (see `first_visible`) so
        // the y axis fits what's shown.
        let follow_x = self.follow_range();
        let set_x = follow_x.or(self.restore_x.take());
        let reset = std::mem::take(&mut self.reset_bounds);
        let from_x = follow_x.map(|(lo, _)| lo);

        let session_id = self.session.id;
        let link_group = egui::Id::unique(("ghostperf-link", session_id));
        // Field by field rather than `all_events()`, which would borrow all
        // of `self` and rule out updating `selection` below.
        let events: Vec<&Event> = self
            .events
            .iter()
            .chain(self.live.iter().flat_map(|l| &l.pending_events))
            .collect();
        let data = &self.chart_data;
        let x_of = |ts: i64| data.x_of(ts);

        // Hover text for memory and CPU speed comes from arrays aligned with
        // their points, so those are cut at the same index.
        let mem_from = first_visible(&data.mem, from_x);
        let (mem_points, mem_mb) = (&data.mem[mem_from..], &data.mem_mb[mem_from..]);
        let perf_from = first_visible(&data.perf, from_x);
        let (perf_points, perf_freq_mhz) =
            (&data.perf[perf_from..], &data.perf_freq_mhz[perf_from..]);
        let constant_sensors = data.temps.constant_sensors();

        // Set by `watch` below when a chart comes back from the user with a
        // different x range than following gave it.
        let moved: std::cell::Cell<Option<(f64, f64)>> = Default::default();
        let watch = |response: egui_plot::PlotResponse<()>| {
            if let Some(set) = follow_x {
                let bounds = response.transform.bounds();
                let got = (bounds.min()[0], bounds.max()[0]);
                if live::bounds_moved(set, got) {
                    moved.set(Some(got));
                }
            }
        };

        // Called last in every chart: its event markers, and while following
        // (or restoring the user's range) its x range.
        let add_events = |plot_ui: &mut egui_plot::PlotUi| {
            if let Some((lo, hi)) = set_x {
                plot_ui.set_plot_bounds_x(lo..=hi);
            }
            for e in &events {
                plot_ui.vline(VLine::new(e.kind.clone(), x_of(e.ts)).color(event_color(&e.kind)));
            }
        };
        let event_kinds: Vec<String> = events.iter().map(|e| e.kind.clone()).collect();

        // Everything the stacked charts share. Scroll-wheel is left to the
        // page's outer ScrollArea, not the individual plots: this whole view
        // can be taller than the window, and a plot capturing the wheel while
        // the user scrolls past it pans the plot into a nonsensical range
        // instead of scrolling the page. Left-drag-to-pan and
        // right-drag-to-box-zoom (both on by default) still cover "zoom/pan
        // on charts" without the wheel.
        let chart = |id: &'static str, fmt: fn(f64) -> String| {
            let event_kinds = event_kinds.clone();
            let plot = Plot::new((id, session_id));
            let plot = if reset { plot.reset() } else { plot };
            plot.height(PLOT_HEIGHT)
                .allow_scroll(false)
                .legend(Legend::default())
                .link_axis(link_group, [true, false])
                .link_cursor(link_group, [true, false])
                .y_axis_min_width(Y_AXIS_WIDTH)
                .y_axis_formatter(move |mark, _range| fmt(mark.value))
                .y_grid_spacer(egui_plot::uniform_grid_spacer(nice_grid_steps))
                .label_formatter(move |pos| hover_label(pos, fmt, &event_kinds))
        };

        // The "Per core" legend entry's state is kept here (`show_cores`),
        // not left to egui_plot: its memory of hidden entries starts empty
        // (everything shown) and is wiped by `reset`, which ends a followed
        // session. So the legend is handed the hidden set every frame, the
        // rest of it taken from egui_plot's memory so the user's other
        // choices stay, and a click on the entry is read back afterwards.
        let cpu_plot_id = egui::Id::unique(("ghostperf-cpu", session_id));
        let per_core_id = egui_plot::ItemId::new(PER_CORE_SERIES);
        let mut hidden = egui_plot::PlotMemory::load(ui.ctx(), cpu_plot_id)
            .map(|m| m.hidden_items)
            .unwrap_or_default();
        if self.show_cores {
            hidden.remove(&per_core_id);
        } else {
            hidden.insert(per_core_id);
        }
        let show_cores = self.show_cores;
        let cpu_kinds = event_kinds.clone();
        titled(ui, "CPU", CPU_HINT, PLOT_HEIGHT, |ui| {
            watch(
                chart("cpu", format_pct)
                    .id(cpu_plot_id)
                    .legend(Legend::default().hidden_items(hidden))
                    .label_formatter(move |pos| cpu_hover_label(pos, &data.cores, &cpu_kinds))
                    .show(ui, |plot_ui| {
                        // Before the total, so it's drawn on top of them.
                        if show_cores {
                            for core in &data.cores {
                                plot_ui.line(
                                    Line::new(PER_CORE_SERIES, visible(core, from_x))
                                        .color(PER_CORE_COLOR)
                                        .width(1.0),
                                );
                            }
                        } else if !data.cores.is_empty() {
                            // Only the legend entry to tick, nothing drawn.
                            // Handing egui_plot the real lines to hide would
                            // draw them for a frame whenever its memory of
                            // hidden entries is empty: when the chart first
                            // shows, and on `reset`. A line with no points
                            // gets no legend entry, so this is one point of
                            // the total's own line (no change to the axes),
                            // drawn zero wide.
                            let cpu = visible(&data.cpu, from_x);
                            plot_ui.line(
                                Line::new(PER_CORE_SERIES, &cpu[..cpu.len().min(1)])
                                    .color(PER_CORE_COLOR)
                                    .width(0.0)
                                    .allow_hover(false),
                            );
                        }
                        plot_ui.line(Line::new("CPU", visible(&data.cpu, from_x)));
                        add_events(plot_ui);
                    }),
            );
        });
        // Without per-core figures there was no entry to click, and its
        // absence from the hidden set mustn't read as "ticked".
        if !data.cores.is_empty() {
            if let Some(memory) = egui_plot::PlotMemory::load(ui.ctx(), cpu_plot_id) {
                self.show_cores = !memory.hidden_items.contains(&per_core_id);
            }
        }
        if data.perf.is_empty() {
            unavailable(
                ui,
                "CPU speed",
                CPU_PERF_HINT,
                "Not available: Windows' processor performance counters couldn't be read, \
                 or this session was recorded before GhostPerf recorded them.",
            );
        } else {
            let perf_kinds = event_kinds.clone();
            titled(ui, "CPU speed", CPU_PERF_HINT, PLOT_HEIGHT, |ui| {
                watch(
                    chart("cpu_perf", format_pct)
                        .label_formatter(move |pos| {
                            perf_hover_label(pos, perf_freq_mhz, &perf_kinds)
                        })
                        .show(ui, |plot_ui| {
                            plot_ui.line(Line::new(PERF_SERIES, perf_points));
                            plot_ui.line(Line::new("Limit", visible(&data.limit, from_x)));
                            add_events(plot_ui);
                        }),
                );
            });
        }
        let mem_kinds = event_kinds.clone();
        titled(
            ui,
            "Memory",
            "Memory in use, as a percentage of total (absolute figures on hover)",
            PLOT_HEIGHT,
            |ui| {
                watch(
                    chart("mem", format_pct)
                        .label_formatter(move |pos| mem_hover_label(pos, mem_mb, &mem_kinds))
                        .show(ui, |plot_ui| {
                            plot_ui.line(Line::new(MEM_SERIES, mem_points));
                            add_events(plot_ui);
                        }),
                );
            },
        );
        titled(
            ui,
            "Disk I/O",
            "Bytes read and written per second, all processes",
            PLOT_HEIGHT,
            |ui| {
                watch(chart("disk", format_rate).show(ui, |plot_ui| {
                    plot_ui.line(Line::new("Disk read", visible(&data.disk_read, from_x)));
                    plot_ui.line(Line::new("Disk write", visible(&data.disk_write, from_x)));
                    add_events(plot_ui);
                }));
            },
        );
        // Sessions recorded before the queue length existed (or on a machine
        // without the counter) have none, and an empty chart would only
        // look like a recording fault.
        if !data.disk_queue.is_empty() {
            titled(ui, "Disk queue", DISK_QUEUE_HINT, PLOT_HEIGHT, |ui| {
                watch(chart("disk_queue", format_queue).show(ui, |plot_ui| {
                    plot_ui.line(Line::new("Disk queue", visible(&data.disk_queue, from_x)));
                    add_events(plot_ui);
                }));
            });
        }
        titled(
            ui,
            "Network",
            "Bytes received (rx) and sent (tx) per second, all adapters",
            PLOT_HEIGHT,
            |ui| {
                watch(chart("net", format_rate).show(ui, |plot_ui| {
                    plot_ui.line(Line::new("Net rx", visible(&data.net_rx, from_x)));
                    plot_ui.line(Line::new("Net tx", visible(&data.net_tx, from_x)));
                    add_events(plot_ui);
                }));
            },
        );
        if data.temps.lines.is_empty() {
            unavailable(
                ui,
                "Temperature",
                TEMP_HINT,
                "Not available: no temperature sensor was readable while this session \
                 recorded, or it was recorded before GhostPerf recorded temperatures.",
            );
        } else {
            titled(ui, "Temperature", TEMP_HINT, PLOT_HEIGHT, |ui| {
                watch(chart("temp", format_celsius).show(ui, |plot_ui| {
                    for (sensor, _, points) in &data.temps.lines {
                        plot_ui.line(Line::new(sensor.clone(), visible(points, from_x)));
                    }
                    add_events(plot_ui);
                }));
            });
            // Under the chart, lined up with the plot area rather than the
            // title or the axis labels.
            for (sensor, value) in &constant_sensors {
                ui.horizontal(|ui| {
                    ui.add_space(TITLE_WIDTH + ui.spacing().item_spacing.x + Y_AXIS_WIDTH);
                    ui.weak(format!(
                        "{sensor} read {value:.2} °C for the whole session: probably a fixed \
                         value from the firmware, not a real sensor."
                    ));
                });
            }
        }
        if let Some(range) = moved.get() {
            log::info!("chart moved to {range:?}; no longer following");
            self.follow = false;
            self.restore_x = Some(range);
        }

        // Overview/selector strip: drag is reserved entirely for brush
        // selection (see `drag_start`/`selection`), so pan/zoom/box-zoom are
        // all disabled here — the charts above already provide those via
        // their native egui_plot interactions.
        //
        // Deliberately *not* in `link_group`: it's the whole-session map you
        // brush-select on, so it must keep showing the whole session while
        // the charts above are zoomed in (when it was linked, zooming the
        // charts zoomed it too, and you could then only select inside the
        // zoomed range). Its y-axis is shown but blank, at the same width as
        // the charts', purely so its x positions line up with theirs. It
        // isn't pinned by follow mode either, so a live session's strip keeps
        // growing with it.
        titled(
            ui,
            "Select",
            "CPU over the whole session. Drag here to select a time range for the \
             per-process table; double-click to clear it.",
            OVERVIEW_HEIGHT,
            |ui| {
                overview(
                    ui,
                    session_id,
                    &data.cpu,
                    &mut self.selection,
                    &mut self.drag_start,
                )
            },
        );
    }

    /// The per-process rows, re-aggregated only when something they depend
    /// on changed: straight away for a new selection (the user is looking
    /// for the result), at most every `PROCESS_TABLE_REFRESH` for new
    /// samples (a live session gets one or more a second).
    fn process_rows(&mut self) -> &[ProcessAgg] {
        let stale = match &self.process_table {
            None => true,
            Some(t) => {
                t.selection != self.selection
                    || (t.sample_count != self.metrics.len()
                        && t.computed_at.elapsed() >= PROCESS_TABLE_REFRESH)
            }
        };
        if stale {
            let mut rows = aggregate_processes(&self.metrics, self.selection_ts_range());
            rows.sort_by(|a, b| b.peak_cpu_pct.total_cmp(&a.peak_cpu_pct));
            self.process_table = Some(ProcessTable {
                sample_count: self.metrics.len(),
                selection: self.selection,
                computed_at: Instant::now(),
                rows,
            });
        }
        self.process_table.as_ref().map_or(&[], |t| &t.rows)
    }

    fn process_table(&mut self, ui: &mut egui::Ui) {
        let procs = self.process_rows();

        ui.label("Per-process breakdown (CPU normalized to whole-machine scale):");
        egui_extras::TableBuilder::new(ui)
            .striped(true)
            .column(egui_extras::Column::auto().at_least(60.0))
            .column(egui_extras::Column::remainder().at_least(150.0))
            .column(egui_extras::Column::auto().at_least(80.0))
            .column(egui_extras::Column::auto().at_least(80.0))
            .column(egui_extras::Column::auto().at_least(90.0))
            .column(egui_extras::Column::auto().at_least(70.0))
            .column(egui_extras::Column::auto().at_least(70.0))
            .header(20.0, |mut header| {
                for label in [
                    "PID", "Name", "Avg CPU", "Peak CPU", "Peak Mem", "Handles", "Threads",
                ] {
                    header.col(|ui| {
                        ui.strong(label);
                    });
                }
            })
            .body(|mut body| {
                for p in procs {
                    body.row(20.0, |mut tr| {
                        tr.col(|ui| {
                            ui.label(p.pid.to_string());
                        });
                        tr.col(|ui| {
                            ui.label(&p.name);
                        });
                        tr.col(|ui| {
                            ui.label(format!("{:.1}%", p.avg_cpu_pct));
                        });
                        tr.col(|ui| {
                            ui.label(format!("{:.1}%", p.peak_cpu_pct));
                        });
                        tr.col(|ui| {
                            ui.label(format!("{:.0} MB", p.peak_mem_mb));
                        });
                        tr.col(|ui| {
                            ui.label(
                                p.peak_handle_count
                                    .map_or_else(|| "—".into(), |v| v.to_string()),
                            );
                        });
                        tr.col(|ui| {
                            ui.label(
                                p.peak_thread_count
                                    .map_or_else(|| "—".into(), |v| v.to_string()),
                            );
                        });
                    });
                }
            });
    }

    /// The export bar. Drawn by `app.rs` in a bottom panel outside the page's
    /// ScrollArea, so it's always on screen like a status bar. At the end of
    /// the scrolling page it was only reachable by scrolling past every
    /// chart and the whole process table.
    pub fn export_controls(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("Export to:");
            ui.add(egui::TextEdit::singleline(&mut self.export_path).desired_width(480.0));
            let was_json = self.export_as_json;
            ui.radio_value(&mut self.export_as_json, false, "CSV");
            ui.radio_value(&mut self.export_as_json, true, "JSON");
            if self.export_as_json != was_json {
                self.export_path = export::path_for_format(&self.export_path, self.export_as_json);
                self.export_status = None;
            }
            if ui.button("Export").clicked() {
                self.export_status = Some(self.do_export());
            }
            // In this same row, right of the button, so the bar keeps one
            // fixed height. The message used to go in the page's top status
            // line, which was off-screen when you clicked and pushed the
            // whole page down ~30 px under the cursor. Kept short (file name
            // only, truncated if needed) so it fits; the full path or error
            // is on hover.
            match &self.export_status {
                Some(Ok(path)) => {
                    let name = std::path::Path::new(path)
                        .file_name()
                        .map_or_else(|| path.clone(), |n| n.to_string_lossy().into_owned());
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(format!("✔ Saved {name}"))
                                .color(egui::Color32::LIGHT_GREEN),
                        )
                        .truncate(),
                    )
                    .on_hover_text(path);
                }
                Some(Err(e)) => {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(format!("Export failed: {e}"))
                                .color(egui::Color32::RED),
                        )
                        .truncate(),
                    )
                    .on_hover_text(e);
                }
                None => {}
            }
        });
    }

    fn do_export(&self) -> Result<String, String> {
        let path = std::path::Path::new(&self.export_path);
        let result = (|| -> anyhow::Result<()> {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let file = std::fs::File::create(path)?;
            if self.export_as_json {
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
                Ok(path.display().to_string())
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
        let mem_mb = [(20_000.0, 65_329.0), (22_848.0, 65_329.0)];
        let pos = HoverPosition::NearDataPoint {
            plot_name: MEM_SERIES,
            position: egui_plot::PlotPoint::new(17.4, 34.97),
            index: 1,
        };
        assert_eq!(
            mem_hover_label(&pos, &mem_mb, &[]).as_deref(),
            Some("Mem used: 35% (22848 MB of 65329 MB)\n17.4 s")
        );
        // Event markers on the memory chart still hover as name + time.
        let kinds = vec!["mem_spike".to_string()];
        let pos = HoverPosition::NearDataPoint {
            plot_name: "mem_spike",
            position: egui_plot::PlotPoint::new(3.0, 50.0),
            index: 0,
        };
        assert_eq!(
            mem_hover_label(&pos, &mem_mb, &kinds).as_deref(),
            Some("mem_spike\n3.0 s")
        );
    }

    #[test]
    fn per_core_hover_names_the_processor() {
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
        assert_eq!(
            cpu_hover_label(&at(1.0, 75.5), &cores, &[]).as_deref(),
            Some("CPU 1: 76%\n1.0 s")
        );
        assert_eq!(
            cpu_hover_label(&at(1.0, 40.0), &cores, &[]).as_deref(),
            Some("CPU 0, CPU 2: 40%\n1.0 s"),
            "lines meeting at the point"
        );
        // The total is labelled as before.
        let total = HoverPosition::NearDataPoint {
            plot_name: "CPU",
            position: PlotPoint::new(1.0, 52.0),
            index: 1,
        };
        assert_eq!(
            cpu_hover_label(&total, &cores, &[]).as_deref(),
            Some("CPU: 52%\n1.0 s")
        );
    }

    /// The legend's hidden set is keyed by item id, and the CPU chart hides
    /// the per-core lines by putting `ItemId::new(PER_CORE_SERIES)` in it:
    /// that only works while a line's id is its name's.
    #[test]
    fn a_line_is_identified_by_its_name() {
        use egui_plot::PlotItem;
        let line = Line::new(PER_CORE_SERIES, &[] as &[PlotPoint]);
        assert_eq!(PlotItem::id(&line), egui_plot::ItemId::new(PER_CORE_SERIES));
    }

    #[test]
    fn cpu_performance_hover_shows_the_clock() {
        let freqs = [3600.0, 3850.1];
        let pos = HoverPosition::NearDataPoint {
            plot_name: PERF_SERIES,
            position: egui_plot::PlotPoint::new(12.0, 106.9),
            index: 1,
        };
        assert_eq!(
            perf_hover_label(&pos, &freqs, &[]).as_deref(),
            Some("Performance: 107% (3.85 GHz)\n12.0 s")
        );
        // The limit line is a plain percentage.
        let pos = HoverPosition::NearDataPoint {
            plot_name: "Limit",
            position: egui_plot::PlotPoint::new(12.0, 100.0),
            index: 1,
        };
        assert_eq!(
            perf_hover_label(&pos, &freqs, &[]).as_deref(),
            Some("Limit: 100%\n12.0 s")
        );
    }

    #[test]
    fn event_markers_hover_with_name_and_time_only() {
        let kinds = vec!["cpu_spike".to_string()];
        let pos = HoverPosition::NearDataPoint {
            plot_name: "cpu_spike",
            position: egui_plot::PlotPoint::new(17.4, 55.0),
            index: 0,
        };
        assert_eq!(
            hover_label(&pos, format_pct, &kinds).as_deref(),
            Some("cpu_spike\n17.4 s")
        );
        let pos = HoverPosition::NearDataPoint {
            plot_name: "Disk read",
            position: egui_plot::PlotPoint::new(16.0, 21_700_000.0),
            index: 3,
        };
        assert_eq!(
            hover_label(&pos, format_rate, &kinds).as_deref(),
            Some("Disk read: 22 MB/s\n16.0 s")
        );
    }
}
