//! Side-by-side comparison of two recorded sessions (headline stats,
//! p50/p95/max distributions, event counts, and per-process peak deltas).

use std::collections::HashMap;

use egui::{Color32, RichText};
use storage::{Event, MetricSample, Session};

use crate::app::Action;
use crate::chart_data::ChartData;
use crate::data::Db;
use crate::format::{
    format_celsius, format_datetime, format_duration, format_fps, format_mb, format_pct,
    format_rate,
};
use crate::process_agg::{aggregate_processes, ProcessAgg};
use crate::summary::Summary;
use crate::theme;

const PROCESS_ROWS_DEFAULT: usize = 15;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Dist {
    pub avg: f64,
    pub p50: f64,
    pub p95: f64,
    pub max: f64,
}

#[derive(Debug, Clone, Default)]
pub struct SessionStats {
    pub sample_count: usize,
    pub cpu: Option<Dist>,
    pub mem: Option<Dist>,
    pub disk_bps: Option<Dist>,
    pub net_bps: Option<Dist>,
    pub gpu: Option<Dist>,
    pub fps: Option<Dist>,
    pub fps_1pct_low: Option<Dist>,
    pub peak_temp: Option<f64>,
    pub event_count: usize,
    pub stall_count: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProcessCompareRow {
    pub name: String,
    pub a_peak_cpu: f32,
    pub b_peak_cpu: f32,
    pub a_peak_mem_mb: f32,
    pub b_peak_mem_mb: f32,
    pub a_peak_disk_bps: f64,
    pub b_peak_disk_bps: f64,
}

impl ProcessCompareRow {
    pub fn delta_cpu(&self) -> f32 {
        self.b_peak_cpu - self.a_peak_cpu
    }

    pub fn delta_mem_mb(&self) -> f32 {
        self.b_peak_mem_mb - self.a_peak_mem_mb
    }
}

pub fn percentile(sorted: &[f64], pct: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() as f64 * (pct / 100.0)).ceil() as usize)
        .saturating_sub(1)
        .min(sorted.len() - 1);
    sorted[idx]
}

fn dist_of(mut values: Vec<f64>) -> Option<Dist> {
    values.retain(|v| v.is_finite());
    if values.is_empty() {
        return None;
    }
    let avg = values.iter().sum::<f64>() / values.len() as f64;
    values.sort_by(f64::total_cmp);
    Some(Dist {
        avg,
        p50: percentile(&values, 50.0),
        p95: percentile(&values, 95.0),
        max: *values.last().unwrap(),
    })
}

impl SessionStats {
    pub fn compute(session: &Session, metrics: &[MetricSample], events: &[Event]) -> Self {
        let chart = ChartData::new(session.started_at, metrics);
        let summary = Summary::of(&chart);

        let cpu = dist_of(metrics.iter().map(|m| m.cpu_pct as f64).collect());
        let mem = dist_of(
            metrics
                .iter()
                .filter_map(|m| m.mem_used_pct().map(|v| v as f64))
                .collect(),
        );
        let disk_bps = dist_of(
            metrics
                .iter()
                .map(|m| m.disk_read_bps + m.disk_write_bps)
                .collect(),
        );
        let net_bps = dist_of(
            metrics
                .iter()
                .map(|m| m.net_rx_bps + m.net_tx_bps)
                .collect(),
        );
        let gpu = dist_of(
            metrics
                .iter()
                .filter_map(|m| m.gpu_pct.map(|v| v as f64))
                .collect(),
        );
        let fps = dist_of(
            metrics
                .iter()
                .filter_map(|m| m.fps.map(|v| v as f64))
                .collect(),
        );
        let fps_1pct_low = dist_of(
            metrics
                .iter()
                .filter_map(|m| {
                    m.frametime_p99_ms
                        .filter(|&v| v > 0.0)
                        .map(|v| 1000.0 / v as f64)
                })
                .collect(),
        );

        let stall_count = events.iter().filter(|e| e.kind == "stall").count();

        Self {
            sample_count: metrics.len(),
            cpu,
            mem,
            disk_bps,
            net_bps,
            gpu,
            fps,
            fps_1pct_low,
            peak_temp: summary.peak_temp,
            event_count: events.len(),
            stall_count,
        }
    }
}

/// Groups per-process peaks by executable name (PIDs differ across runs) and
/// returns rows sorted by the largest absolute CPU/memory difference first.
pub fn compare_processes(a_procs: &[ProcessAgg], b_procs: &[ProcessAgg]) -> Vec<ProcessCompareRow> {
    let mut by_name: HashMap<String, ProcessCompareRow> = HashMap::new();
    for p in a_procs {
        let entry = by_name
            .entry(p.name.clone())
            .or_insert_with(|| ProcessCompareRow {
                name: p.name.clone(),
                a_peak_cpu: 0.0,
                b_peak_cpu: 0.0,
                a_peak_mem_mb: 0.0,
                b_peak_mem_mb: 0.0,
                a_peak_disk_bps: 0.0,
                b_peak_disk_bps: 0.0,
            });
        entry.a_peak_cpu = entry.a_peak_cpu.max(p.peak_cpu_pct);
        entry.a_peak_mem_mb = entry.a_peak_mem_mb.max(p.peak_mem_mb);
        entry.a_peak_disk_bps = entry.a_peak_disk_bps.max(p.peak_disk_bps);
    }
    for p in b_procs {
        let entry = by_name
            .entry(p.name.clone())
            .or_insert_with(|| ProcessCompareRow {
                name: p.name.clone(),
                a_peak_cpu: 0.0,
                b_peak_cpu: 0.0,
                a_peak_mem_mb: 0.0,
                b_peak_mem_mb: 0.0,
                a_peak_disk_bps: 0.0,
                b_peak_disk_bps: 0.0,
            });
        entry.b_peak_cpu = entry.b_peak_cpu.max(p.peak_cpu_pct);
        entry.b_peak_mem_mb = entry.b_peak_mem_mb.max(p.peak_mem_mb);
        entry.b_peak_disk_bps = entry.b_peak_disk_bps.max(p.peak_disk_bps);
    }

    let mut rows: Vec<ProcessCompareRow> = by_name.into_values().collect();
    rows.sort_by(|x, y| {
        y.delta_cpu()
            .abs()
            .total_cmp(&x.delta_cpu().abs())
            .then_with(|| y.delta_mem_mb().abs().total_cmp(&x.delta_mem_mb().abs()))
            .then_with(|| x.name.cmp(&y.name))
    });
    rows
}

struct LoadedSide {
    session: Session,
    stats: SessionStats,
    procs: Vec<ProcessAgg>,
}

pub struct CompareView {
    sessions: Vec<Session>,
    seen_version: Option<i64>,
    id_a: Option<i64>,
    id_b: Option<i64>,
    side_a: Option<LoadedSide>,
    side_b: Option<LoadedSide>,
    proc_rows: Vec<ProcessCompareRow>,
    show_all_procs: bool,
    error: Option<String>,
}

impl CompareView {
    pub fn load(db: &Db, initial_a: Option<i64>, initial_b: Option<i64>) -> Self {
        let seen_version = db.data_version().ok();
        let sessions: Vec<Session> = db
            .list_session_rows()
            .map(|rows| rows.into_iter().map(|r| r.session).collect())
            .unwrap_or_default();

        let id_a = initial_a
            .filter(|id| sessions.iter().any(|s| s.id == *id))
            .or_else(|| sessions.get(1).map(|s| s.id))
            .or_else(|| sessions.first().map(|s| s.id));
        let id_b = initial_b
            .filter(|id| sessions.iter().any(|s| s.id == *id))
            .or_else(|| sessions.iter().find(|s| Some(s.id) != id_a).map(|s| s.id))
            .or(id_a);

        let mut view = Self {
            sessions,
            seen_version,
            id_a,
            id_b,
            side_a: None,
            side_b: None,
            proc_rows: Vec::new(),
            show_all_procs: false,
            error: None,
        };
        view.reload_pair(db);
        view
    }

    fn refresh_sessions_if_changed(&mut self, db: &Db) {
        let ver = db.data_version().ok();
        if ver == self.seen_version {
            return;
        }
        self.seen_version = ver;
        if let Ok(rows) = db.list_session_rows() {
            self.sessions = rows.into_iter().map(|r| r.session).collect();
            if self
                .id_a
                .is_some_and(|id| !self.sessions.iter().any(|s| s.id == id))
            {
                self.id_a = self.sessions.get(1).or(self.sessions.first()).map(|s| s.id);
            }
            if self
                .id_b
                .is_some_and(|id| !self.sessions.iter().any(|s| s.id == id))
            {
                self.id_b = self
                    .sessions
                    .iter()
                    .find(|s| Some(s.id) != self.id_a)
                    .map(|s| s.id)
                    .or(self.id_a);
            }
            self.reload_pair(db);
        }
    }

    fn load_one(db: &Db, id: i64) -> anyhow::Result<Option<LoadedSide>> {
        let Some(session) = db.session(id)? else {
            return Ok(None);
        };
        let metrics = db.metrics(id)?;
        let events = db.events(id)?;
        let stats = SessionStats::compute(&session, &metrics, &events);
        let procs = aggregate_processes(&metrics, None);
        Ok(Some(LoadedSide {
            session,
            stats,
            procs,
        }))
    }

    fn reload_pair(&mut self, db: &Db) {
        self.error = None;
        self.side_a = match self.id_a {
            Some(id) => match Self::load_one(db, id) {
                Ok(s) => s,
                Err(e) => {
                    self.error = Some(format!("Failed to load session #{id}: {e:#}"));
                    None
                }
            },
            None => None,
        };
        self.side_b = match self.id_b {
            Some(id) => match Self::load_one(db, id) {
                Ok(s) => s,
                Err(e) => {
                    self.error = Some(format!("Failed to load session #{id}: {e:#}"));
                    None
                }
            },
            None => None,
        };
        self.proc_rows = match (&self.side_a, &self.side_b) {
            (Some(a), Some(b)) => compare_processes(&a.procs, &b.procs),
            _ => Vec::new(),
        };
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, db: &Db) -> Option<Action> {
        self.refresh_sessions_if_changed(db);
        let mut action = None;
        ui.horizontal(|ui| {
            if ui
                .add(egui::Button::new(RichText::new("←").size(18.0)).frame(false))
                .on_hover_text("Back to sessions")
                .clicked()
            {
                action = Some(Action::BackToSessions);
            }
            ui.heading("Compare Sessions");
        });
        ui.weak("Compare headline stats, metric distributions (avg / p50 / p95 / max), and per-process peaks side by side.");
        ui.add_space(8.0);

        if self.sessions.len() < 2 {
            ui.label("Record at least two sessions to compare them side by side.");
            return action;
        }

        let mut changed = false;
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Baseline (A):").strong());
                egui::ComboBox::from_id_salt("compare_select_a")
                    .selected_text(session_choice_label(&self.sessions, self.id_a))
                    .show_ui(ui, |ui| {
                        for s in &self.sessions {
                            if ui
                                .selectable_value(&mut self.id_a, Some(s.id), session_label(s))
                                .changed()
                            {
                                changed = true;
                            }
                        }
                    });

                if ui.button("⇄ Swap").clicked() {
                    std::mem::swap(&mut self.id_a, &mut self.id_b);
                    changed = true;
                }

                ui.label(RichText::new("Comparison (B):").strong());
                egui::ComboBox::from_id_salt("compare_select_b")
                    .selected_text(session_choice_label(&self.sessions, self.id_b))
                    .show_ui(ui, |ui| {
                        for s in &self.sessions {
                            if ui
                                .selectable_value(&mut self.id_b, Some(s.id), session_label(s))
                                .changed()
                            {
                                changed = true;
                            }
                        }
                    });
            });
        });

        if changed {
            self.reload_pair(db);
        }

        if let Some(err) = &self.error {
            ui.colored_label(theme::BAD, err);
            return action;
        }

        let (Some(a), Some(b)) = (&self.side_a, &self.side_b) else {
            return action;
        };

        if let (Some(ha), Some(hb)) = (
            a.session
                .host_info
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
            b.session
                .host_info
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
        ) {
            if ha != hb {
                ui.add_space(6.0);
                ui.colored_label(
                    theme::WARN,
                    format!("Note: hardware/OS differs between sessions.\nA: {ha}\nB: {hb}"),
                );
            }
        }

        ui.add_space(10.0);

        // --- Headline & distribution comparison ---
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("Metrics & Distributions (B − A)").strong());
            ui.add_space(4.0);
            egui::Grid::new("compare_metrics_grid")
                .striped(true)
                .num_columns(4)
                .spacing([20.0, 6.0])
                .show(ui, |ui| {
                    ui.label(theme::caption("Metric"));
                    ui.label(theme::caption(format!(
                        "A: #{} ({}, {} samples)",
                        a.session.id,
                        format_duration(a.session.started_at, a.session.ended_at),
                        a.stats.sample_count
                    )));
                    ui.label(theme::caption(format!(
                        "B: #{} ({}, {} samples)",
                        b.session.id,
                        format_duration(b.session.started_at, b.session.ended_at),
                        b.stats.sample_count
                    )));
                    ui.label(theme::caption("Delta (B − A)"));
                    ui.end_row();

                    dist_rows(ui, "CPU", &a.stats.cpu, &b.stats.cpu, format_pct, false);
                    dist_rows(ui, "Memory", &a.stats.mem, &b.stats.mem, format_pct, false);
                    if a.stats.gpu.is_some() || b.stats.gpu.is_some() {
                        dist_rows(ui, "GPU", &a.stats.gpu, &b.stats.gpu, format_pct, false);
                    }
                    if a.stats.fps.is_some() || b.stats.fps.is_some() {
                        dist_rows(ui, "FPS", &a.stats.fps, &b.stats.fps, format_fps, true);
                        dist_rows(
                            ui,
                            "1% low FPS",
                            &a.stats.fps_1pct_low,
                            &b.stats.fps_1pct_low,
                            format_fps,
                            true,
                        );
                    }
                    dist_rows(
                        ui,
                        "Disk I/O",
                        &a.stats.disk_bps,
                        &b.stats.disk_bps,
                        format_rate,
                        false,
                    );
                    dist_rows(
                        ui,
                        "Network I/O",
                        &a.stats.net_bps,
                        &b.stats.net_bps,
                        format_rate,
                        false,
                    );

                    if a.stats.peak_temp.is_some() || b.stats.peak_temp.is_some() {
                        scalar_row(
                            ui,
                            "Peak temperature",
                            a.stats.peak_temp,
                            b.stats.peak_temp,
                            format_celsius,
                            false,
                        );
                    }
                    count_row(ui, "Total events", a.stats.event_count, b.stats.event_count);
                    count_row(ui, "Stalls", a.stats.stall_count, b.stats.stall_count);
                });
        });

        ui.add_space(10.0);

        // --- Per-process peak comparison ---
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("Per-Process Peak Comparison").strong())
                .on_hover_text("Grouped by process name and sorted by largest CPU/memory shift");
            ui.add_space(4.0);
            if self.proc_rows.is_empty() {
                ui.weak("No process samples recorded.");
                return;
            }
            let total = self.proc_rows.len();
            let shown = if self.show_all_procs {
                &self.proc_rows[..]
            } else {
                &self.proc_rows[..total.min(PROCESS_ROWS_DEFAULT)]
            };

            egui::ScrollArea::horizontal()
                .id_salt("compare_procs_hscroll")
                .show(ui, |ui| {
                    egui::Grid::new("compare_procs_grid")
                        .striped(true)
                        .num_columns(9)
                        .spacing([14.0, 5.0])
                        .show(ui, |ui| {
                            for hdr in [
                                "Process",
                                "A Peak CPU",
                                "B Peak CPU",
                                "Δ CPU",
                                "A Peak Mem",
                                "B Peak Mem",
                                "Δ Mem",
                                "A Disk",
                                "B Disk",
                            ] {
                                ui.label(theme::caption(hdr));
                            }
                            ui.end_row();

                            for r in shown {
                                ui.label(&r.name);
                                ui.label(format!("{:.1}%", r.a_peak_cpu));
                                ui.label(format!("{:.1}%", r.b_peak_cpu));
                                let dcpu = r.delta_cpu();
                                ui.label(RichText::new(format!("{dcpu:+.1}%")).color(delta_color(
                                    dcpu as f64,
                                    2.0,
                                    false,
                                )));
                                ui.label(format_mb(r.a_peak_mem_mb as f64));
                                ui.label(format_mb(r.b_peak_mem_mb as f64));
                                let dmem = r.delta_mem_mb();
                                ui.label(
                                    RichText::new(format!("{dmem:+.0} MB")).color(delta_color(
                                        dmem as f64,
                                        50.0,
                                        false,
                                    )),
                                );
                                ui.label(if r.a_peak_disk_bps > 0.0 {
                                    format_rate(r.a_peak_disk_bps)
                                } else {
                                    "—".into()
                                });
                                ui.label(if r.b_peak_disk_bps > 0.0 {
                                    format_rate(r.b_peak_disk_bps)
                                } else {
                                    "—".into()
                                });
                                ui.end_row();
                            }
                        });
                });

            if total > PROCESS_ROWS_DEFAULT {
                ui.add_space(4.0);
                let label = if self.show_all_procs {
                    "Show fewer".to_string()
                } else {
                    format!("Show all {total}")
                };
                if ui.small_button(label).clicked() {
                    self.show_all_procs = !self.show_all_procs;
                }
            }
        });

        action
    }
}

fn session_label(s: &Session) -> String {
    let name = s
        .label
        .as_deref()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| format!(" — {l}"))
        .unwrap_or_default();
    format!("#{} ({}){name}", s.id, format_datetime(s.started_at))
}

fn session_choice_label(sessions: &[Session], id: Option<i64>) -> String {
    id.and_then(|id| sessions.iter().find(|s| s.id == id))
        .map(session_label)
        .unwrap_or_else(|| "Select session".to_string())
}

fn delta_color(delta: f64, neutral_band: f64, higher_is_better: bool) -> Color32 {
    if delta.abs() <= neutral_band {
        return theme::MUTED;
    }
    let improved = if higher_is_better {
        delta > 0.0
    } else {
        delta < 0.0
    };
    if improved {
        theme::GOOD
    } else {
        theme::BAD
    }
}

fn dist_rows(
    ui: &mut egui::Ui,
    name: &str,
    a: &Option<Dist>,
    b: &Option<Dist>,
    fmt: fn(f64) -> String,
    higher_is_better: bool,
) {
    let entries: [(&str, Option<f64>, Option<f64>); 4] = [
        ("avg", a.as_ref().map(|d| d.avg), b.as_ref().map(|d| d.avg)),
        ("p50", a.as_ref().map(|d| d.p50), b.as_ref().map(|d| d.p50)),
        ("p95", a.as_ref().map(|d| d.p95), b.as_ref().map(|d| d.p95)),
        ("max", a.as_ref().map(|d| d.max), b.as_ref().map(|d| d.max)),
    ];
    for (stat, va, vb) in entries {
        scalar_row(
            ui,
            &format!("{name} ({stat})"),
            va,
            vb,
            fmt,
            higher_is_better,
        );
    }
}

/// Formats a signed delta via `fmt`, avoiding `-0%` / `-0 fps` when a tiny
/// negative value rounds to zero.
fn format_signed_delta(delta: f64, fmt: fn(f64) -> String) -> String {
    let raw = fmt(delta);
    if raw.starts_with("-0") && raw[2..].chars().all(|c| !c.is_ascii_digit() || c == '0') {
        raw[1..].to_string()
    } else if delta > 0.0 && !raw.starts_with('+') {
        format!("+{raw}")
    } else {
        raw
    }
}

fn scalar_row(
    ui: &mut egui::Ui,
    label: &str,
    va: Option<f64>,
    vb: Option<f64>,
    fmt: fn(f64) -> String,
    higher_is_better: bool,
) {
    ui.label(label);
    ui.label(va.map_or_else(|| "—".into(), fmt));
    ui.label(vb.map_or_else(|| "—".into(), fmt));
    match (va, vb) {
        (Some(a), Some(b)) => {
            let d = b - a;
            let text = format_signed_delta(d, fmt);
            let band = a.abs().max(1.0) * 0.02;
            ui.label(RichText::new(text).color(delta_color(d, band, higher_is_better)));
        }
        _ => {
            ui.label(theme::caption("—"));
        }
    }
    ui.end_row();
}

fn count_row(ui: &mut egui::Ui, label: &str, a: usize, b: usize) {
    ui.label(label);
    ui.label(a.to_string());
    ui.label(b.to_string());
    let d = b as isize - a as isize;
    let text = if d > 0 {
        format!("+{d}")
    } else {
        d.to_string()
    };
    ui.label(RichText::new(text).color(delta_color(d as f64, 0.0, false)));
    ui.end_row();
}

#[cfg(test)]
mod tests {
    use super::*;
    use storage::ProcessSample;

    fn sample(ts: i64, cpu: f32, fps: Option<f32>) -> MetricSample {
        MetricSample {
            ts,
            cpu_pct: cpu,
            cpu_per_core_pct: vec![cpu],
            mem_used_mb: 8_000.0,
            mem_available_mb: 8_000.0,
            disk_read_bps: 1000.0,
            disk_write_bps: 500.0,
            net_rx_bps: 200.0,
            net_tx_bps: 100.0,
            context_switches_per_sec: 0.0,
            page_faults_per_sec: 0.0,
            gpu_pct: Some(50.0),
            disk_queue_len: None,
            temps: Vec::new(),
            cpu_perf: None,
            fps,
            frametime_p99_ms: fps.map(|f| 1000.0 / (f * 0.8)),
            top_processes: vec![ProcessSample {
                pid: 10,
                name: "game.exe".into(),
                cpu_pct: cpu,
                mem_mb: 4_000.0,
                disk_read_bps: 0.0,
                disk_write_bps: 0.0,
                handle_count: None,
                thread_count: None,
            }],
        }
    }

    #[test]
    fn percentile_and_session_stats_compute_distributions() {
        assert_eq!(percentile(&[10.0, 20.0, 30.0, 40.0, 100.0], 50.0), 30.0);
        assert_eq!(percentile(&[10.0, 20.0, 30.0, 40.0, 100.0], 95.0), 100.0);

        let session = Session {
            id: 1,
            started_at: 0,
            ended_at: Some(5_000),
            label: None,
            host_info: None,
        };
        let metrics = vec![
            sample(1000, 20.0, Some(100.0)),
            sample(2000, 40.0, Some(120.0)),
            sample(3000, 60.0, Some(140.0)),
        ];
        let stats = SessionStats::compute(&session, &metrics, &[]);
        let cpu = stats.cpu.unwrap();
        assert_eq!(cpu.avg, 40.0);
        assert_eq!(cpu.p50, 40.0);
        assert_eq!(cpu.max, 60.0);
        assert_eq!(stats.fps.unwrap().avg, 120.0);
    }

    #[test]
    fn compare_processes_matches_by_name_across_different_pids() {
        let a = vec![ProcessAgg {
            pid: 100,
            name: "game.exe".into(),
            sample_count: 10,
            avg_cpu_pct: 20.0,
            peak_cpu_pct: 30.0,
            peak_mem_mb: 4000.0,
            mem_delta_mb: 0.0,
            peak_disk_bps: 0.0,
            peak_handle_count: None,
            handle_delta: None,
            peak_thread_count: None,
            thread_delta: None,
        }];
        let b = vec![ProcessAgg {
            pid: 9999, // different PID in second run
            name: "game.exe".into(),
            sample_count: 10,
            avg_cpu_pct: 40.0,
            peak_cpu_pct: 55.0,
            peak_mem_mb: 5200.0,
            mem_delta_mb: 0.0,
            peak_disk_bps: 0.0,
            peak_handle_count: None,
            handle_delta: None,
            peak_thread_count: None,
            thread_delta: None,
        }];
        let rows = compare_processes(&a, &b);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].delta_cpu(), 25.0);
        assert_eq!(rows[0].delta_mem_mb(), 1200.0);
    }

    #[test]
    fn signed_delta_avoids_negative_zero() {
        assert_eq!(format_signed_delta(-0.2, format_pct), "0%");
        assert_eq!(format_signed_delta(-0.2, format_fps), "0 fps");
        assert_eq!(format_signed_delta(5.0, format_pct), "+5%");
        assert_eq!(format_signed_delta(-5.0, format_pct), "-5%");
    }
}
