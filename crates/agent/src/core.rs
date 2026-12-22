use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use storage::{MetricSample, NewEvent, PendingData, Store};
use sysinfo::{CpuRefreshKind, MemoryRefreshKind, RefreshKind, System};

use crate::eventlog;
use crate::live::LiveSettings;
use crate::now_millis;
use crate::platform;
use crate::ring_buffer::FlightRingBuffer;
use crate::thermal_watch::ThermalWatch;
use agent_config::AgentConfig;

/// Minimum cooldown between automatic Flight Recorder saves triggered by
/// severe stalls, so a cluster of stalls produces one rich retroactive session
/// instead of spamming duplicates.
const AUTO_SAVE_COOLDOWN: Duration = Duration::from_secs(60);

/// Upper bounds on in-memory buffers when flushes fail repeatedly (e.g. disk
/// full or persistent lock): keeps transient failures from losing data while
/// bounding memory if the store stays unwritable.
const MAX_BUFFERED_SAMPLES: usize = 3_600;
const MAX_BUFFERED_EVENTS: usize = 10_000;

/// How far below the threshold CPU or memory must drop before crossing it
/// again emits a new spike event, matching `ThermalWatch`'s hysteresis.
const SPIKE_HYSTERESIS_PCT: f32 = 5.0;

/// Per-session state for edge-triggered `cpu_spike` and `mem_spike` events.
/// Reset on each new session so an already-spiking machine is still flagged
/// at the start of a recording.
#[derive(Default)]
struct SpikeWatch {
    cpu_high: bool,
    mem_high: bool,
    frametime_high: bool,
}

impl SpikeWatch {
    fn check(&mut self, sample: &MetricSample, config: &AgentConfig, out: &mut Vec<NewEvent>) {
        if sample.cpu_pct >= config.cpu_spike_threshold_pct {
            if !self.cpu_high {
                self.cpu_high = true;
                out.push(NewEvent {
                    ts: sample.ts,
                    kind: "cpu_spike".to_string(),
                    value: sample.cpu_pct as f64,
                    detail: Some(format!(
                        "CPU reached {:.1}% (threshold {:.0}%)",
                        sample.cpu_pct, config.cpu_spike_threshold_pct
                    )),
                });
            }
        } else if sample.cpu_pct < config.cpu_spike_threshold_pct - SPIKE_HYSTERESIS_PCT {
            self.cpu_high = false;
        }

        if let Some(mem_pct) = sample.mem_used_pct() {
            if mem_pct >= config.mem_spike_threshold_pct {
                if !self.mem_high {
                    self.mem_high = true;
                    out.push(NewEvent {
                        ts: sample.ts,
                        kind: "mem_spike".to_string(),
                        value: mem_pct as f64,
                        detail: Some(format!(
                            "Memory reached {:.1}% (threshold {:.0}%)",
                            mem_pct, config.mem_spike_threshold_pct
                        )),
                    });
                }
            } else if mem_pct < config.mem_spike_threshold_pct - SPIKE_HYSTERESIS_PCT {
                self.mem_high = false;
            }
        }

        if let Some(p99_ms) = sample.frametime_p99_ms {
            if p99_ms >= config.frametime_spike_threshold_ms {
                if !self.frametime_high {
                    self.frametime_high = true;
                    let fps_note = sample
                        .fps
                        .map(|f| format!(" ({f:.0} FPS)"))
                        .unwrap_or_default();
                    out.push(NewEvent {
                        ts: sample.ts,
                        kind: "frametime_spike".to_string(),
                        value: p99_ms as f64,
                        detail: Some(format!(
                            "1% low frametime reached {p99_ms:.1} ms{fps_note} (threshold {:.0} ms)",
                            config.frametime_spike_threshold_ms
                        )),
                    });
                }
            } else if p99_ms < config.frametime_spike_threshold_ms * 0.85 {
                self.frametime_high = false;
            }
        }
    }
}

pub enum CoreMsg {
    Start {
        label: Option<String>,
        reply: Sender<anyhow::Result<i64>>,
    },
    Stop {
        reply: Sender<anyhow::Result<Option<i64>>>,
    },
    Status {
        reply: Sender<StatusSnapshot>,
    },
    /// The recording session's samples and events not yet flushed to the
    /// database (the `tail` command, Phase 7's live view). Only samples newer
    /// than `since_ts` are included, so a client polling every second gets
    /// one or two instead of the whole buffer each time. Events are always
    /// all included: there are few, and they aren't in `ts` order.
    Tail {
        since_ts: i64,
        reply: Sender<PendingData>,
    },
    /// Apply a freshly loaded `agent.toml` while running (the `reload`
    /// command, sent by the UI after saving its settings). Replies with the
    /// changes it applied.
    Reload {
        config: Box<AgentConfig>,
        reply: Sender<Vec<String>>,
    },
    Sample(MetricSample),
    /// A stall, threshold spike, or (eventually) a correlated OS event —
    /// anything timestamped that isn't a regular metric sample.
    Event {
        ts: i64,
        kind: String,
        value: f64,
        detail: Option<String>,
    },
    /// Retroactively persist the Flight Recorder in-memory ring buffer as a
    /// completed session (zero disk writes until triggered).
    SaveBuffer {
        label: Option<String>,
        reply: Sender<anyhow::Result<(i64, usize)>>,
    },
    /// Stamp a manual `bookmark` event at `now_millis()` into the active
    /// recording (or into the Flight Recorder buffer when not recording).
    Mark {
        note: Option<String>,
        reply: Sender<anyhow::Result<i64>>,
    },
    Shutdown,
}

#[derive(Debug, Clone)]
pub struct StatusSnapshot {
    pub recording: bool,
    pub session_id: Option<i64>,
    pub started_at: Option<i64>,
    pub samples_buffered: usize,
    pub flight_recorder: bool,
}

/// Runs on a dedicated thread and is the sole owner of the SQLite `Store`.
/// All reads/writes to session state funnel through `rx` so there's never
/// cross-thread contention on the connection itself.
pub fn run(
    store: Store,
    rx: Receiver<CoreMsg>,
    mut config: AgentConfig,
    recording_flag: Arc<AtomicBool>,
    live: Arc<LiveSettings>,
) {
    let mut buffer: Vec<MetricSample> = Vec::with_capacity(config.flush_batch_size);
    let mut events_buffer: Vec<NewEvent> = Vec::new();
    let mut current_session: Option<(i64, i64)> = None; // (id, started_at)
    let mut flush_interval = Duration::from_millis(config.flush_interval_ms);
    // The time-based flush is tracked against a deadline rather than relying on
    // `recv_timeout` alone: while recording, samples arrive every
    // `sample_interval_ms`, so a plain `recv_timeout(flush_interval)` would
    // never time out and only the size-based flush would ever fire.
    let mut last_flush = Instant::now();
    // After a failed flush, wait until `flush_interval` before retrying rather
    // than hitting the DB (and its busy_timeout) on every incoming sample.
    let mut last_flush_failed = false;
    let mut spike_watch = SpikeWatch::default();
    let mut thermal_watch = ThermalWatch::default();
    let mut ring = FlightRingBuffer::default();
    let mut ring_spike_watch = SpikeWatch::default();
    let mut ring_thermal_watch = ThermalWatch::default();
    let mut last_auto_save: Option<Instant> = None;

    loop {
        let wait = flush_interval.saturating_sub(last_flush.elapsed());
        match rx.recv_timeout(wait) {
            Ok(CoreMsg::Start { label, reply }) => {
                let result = if current_session.is_some() {
                    Err(anyhow::anyhow!("a session is already recording"))
                } else {
                    let started_at = now_millis();
                    store
                        .start_session(started_at, label.as_deref(), Some(host_info()))
                        .map_err(anyhow::Error::from)
                        .inspect(|&id| {
                            current_session = Some((id, started_at));
                            spike_watch = SpikeWatch::default();
                            thermal_watch = ThermalWatch::default();
                            // Clear any pre-recording Flight Recorder history so
                            // stale data from hours before this session can't
                            // linger after recording ends.
                            ring.clear();
                            ring_spike_watch = SpikeWatch::default();
                            ring_thermal_watch = ThermalWatch::default();
                            recording_flag.store(true, Ordering::SeqCst);
                            log::info!("session {id} started (label: {label:?})");
                        })
                };
                if let Err(e) = &result {
                    log::warn!("start refused: {e:#}");
                }
                let _ = reply.send(result);
            }
            Ok(CoreMsg::Stop { reply }) => {
                let mut should_prune = false;
                let result = if let Some((id, started_at)) = current_session.take() {
                    recording_flag.store(false, Ordering::SeqCst);
                    should_prune = true;
                    finish_session(
                        &store,
                        &config,
                        id,
                        started_at,
                        &mut buffer,
                        &mut events_buffer,
                    )
                    .map(|_| Some(id))
                } else {
                    Ok(None)
                };
                if let Err(e) = &result {
                    log::error!("failed to stop session: {e:#}");
                }
                // Reply before retention pruning: a size-cap prune runs
                // VACUUM, which can outlast the client's 2 s IPC timeout.
                let _ = reply.send(result);
                if should_prune {
                    prune_by_retention(&store, &config);
                }
            }
            Ok(CoreMsg::Status { reply }) => {
                let snapshot = StatusSnapshot {
                    recording: current_session.is_some(),
                    session_id: current_session.map(|(id, _)| id),
                    started_at: current_session.map(|(_, started_at)| started_at),
                    samples_buffered: buffer.len(),
                    flight_recorder: config.flight_recorder_enabled,
                };
                let _ = reply.send(snapshot);
            }
            Ok(CoreMsg::Tail { since_ts, reply }) => {
                let _ = reply.send(pending_data(
                    current_session.map(|(id, _)| id),
                    &buffer,
                    &events_buffer,
                    since_ts,
                ));
            }
            Ok(CoreMsg::Reload {
                config: new_config,
                reply,
            }) => {
                let new_config = keep_db_path(&config, *new_config);
                let changes = config.changed_settings(&new_config);
                config = new_config;
                live.apply(&config);
                flush_interval = Duration::from_millis(config.flush_interval_ms);
                if changes.is_empty() {
                    log::info!("reload: no settings changed");
                } else {
                    log::info!("reload applied: {}", changes.join(", "));
                }
                if !config.flight_recorder_enabled {
                    ring.clear();
                } else {
                    ring.prune_to_latest(config.flight_recorder_minutes);
                }
                // Reply before pruning: a size-cap prune ends in a VACUUM,
                // which on a large database can outlast the client's 2 s
                // read timeout, and the settings are already in effect.
                let _ = reply.send(changes);
                prune_by_retention(&store, &config);
            }
            Ok(CoreMsg::Sample(sample)) => {
                if current_session.is_some() {
                    spike_watch.check(&sample, &config, &mut events_buffer);
                    thermal_watch.check(&sample, &config, &mut events_buffer);
                    buffer.push(sample);
                    if !last_flush_failed && buffer.len() >= config.flush_batch_size {
                        if let Some((id, _)) = current_session {
                            last_flush_failed = !flush(&store, id, &mut buffer, &mut events_buffer);
                        }
                        last_flush = Instant::now();
                    }
                } else if config.flight_recorder_enabled {
                    let mut ring_events = Vec::new();
                    ring_spike_watch.check(&sample, &config, &mut ring_events);
                    ring_thermal_watch.check(&sample, &config, &mut ring_events);
                    ring.push_sample(sample, config.flight_recorder_minutes);
                    for ev in ring_events {
                        ring.push_event(ev, config.flight_recorder_minutes);
                    }
                }
            }
            Ok(CoreMsg::Event {
                ts,
                kind,
                value,
                detail,
            }) => {
                if current_session.is_some() {
                    events_buffer.push(NewEvent {
                        ts,
                        kind,
                        value,
                        detail,
                    });
                } else if config.flight_recorder_enabled {
                    let auto_save_trigger = kind == "stall"
                        && config
                            .flight_recorder_auto_save_stall_ms
                            .is_some_and(|thresh| value >= thresh as f64)
                        && last_auto_save.is_none_or(|t| t.elapsed() >= AUTO_SAVE_COOLDOWN);
                    ring.push_event(
                        NewEvent {
                            ts,
                            kind: kind.clone(),
                            value,
                            detail,
                        },
                        config.flight_recorder_minutes,
                    );
                    if auto_save_trigger && !ring.is_empty() {
                        let label = format!("Flight recorder (auto: stall {value:.0} ms)");
                        match save_ring_buffer(&store, &config, &ring, Some(&label), false) {
                            Ok((id, count)) => {
                                last_auto_save = Some(Instant::now());
                                log::info!(
                                    "flight recorder auto-saved session {id} ({count} samples) after {value:.0} ms stall"
                                );
                                prune_by_retention(&store, &config);
                            }
                            Err(e) => log::warn!("flight recorder auto-save failed: {e:#}"),
                        }
                    }
                }
            }
            Ok(CoreMsg::SaveBuffer { label, reply }) => {
                let res = if current_session.is_some() {
                    Err(anyhow::anyhow!(
                        "a session is already recording; stop it instead of saving the flight recorder buffer"
                    ))
                } else {
                    save_ring_buffer(&store, &config, &ring, label.as_deref(), true)
                };
                let saved = res.is_ok();
                if let Ok((id, count)) = &res {
                    log::info!("flight recorder saved session {id} ({count} samples)");
                }
                let _ = reply.send(res);
                if saved {
                    prune_by_retention(&store, &config);
                }
            }
            Ok(CoreMsg::Mark { note, reply }) => {
                let ts = now_millis();
                let res = if current_session.is_some() {
                    events_buffer.push(NewEvent {
                        ts,
                        kind: "bookmark".to_string(),
                        value: 0.0,
                        detail: note,
                    });
                    log::info!("bookmark stamped at ts={ts}");
                    Ok(ts)
                } else if config.flight_recorder_enabled && !ring.is_empty() {
                    ring.push_event(
                        NewEvent {
                            ts,
                            kind: "bookmark".to_string(),
                            value: 0.0,
                            detail: note,
                        },
                        config.flight_recorder_minutes,
                    );
                    log::info!("bookmark stamped into flight recorder at ts={ts}");
                    Ok(ts)
                } else {
                    Err(anyhow::anyhow!(
                        "no active session or flight recorder data to bookmark"
                    ))
                };
                let _ = reply.send(res);
            }
            Ok(CoreMsg::Shutdown) => {
                log::info!("shutdown requested");
                recording_flag.store(false, Ordering::SeqCst);
                if let Some((id, started_at)) = current_session.take() {
                    if let Err(e) = finish_session(
                        &store,
                        &config,
                        id,
                        started_at,
                        &mut buffer,
                        &mut events_buffer,
                    ) {
                        // Nobody is waiting on a reply here, so this is the
                        // only trace. The session isn't lost either way: the
                        // next agent start closes it as orphaned.
                        log::error!("failed to close session {id} on shutdown: {e:#}");
                    } else {
                        prune_by_retention(&store, &config);
                    }
                }
                break;
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }

        if last_flush.elapsed() >= flush_interval {
            if let Some((id, _)) = current_session {
                last_flush_failed = !flush(&store, id, &mut buffer, &mut events_buffer);
            }
            last_flush = Instant::now();
        }
    }
}

/// `new` with `db_path` reset to the running one. The store stays open on
/// the database the agent started with, so a changed `db_path` (only
/// editable by hand; the UI shows it read-only) applies at the next start.
fn keep_db_path(running: &AgentConfig, mut new: AgentConfig) -> AgentConfig {
    if new.db_path != running.db_path {
        log::warn!(
            "reload: db_path changed to {}; it takes effect when the agent restarts",
            new.db_path.display()
        );
        new.db_path = running.db_path.clone();
    }
    new
}

/// Everything that ends a session, shared by an explicit `stop` and by
/// `shutdown` (the tray's Quit) so the two can't drift apart — they already
/// did once: shutdown used to skip Event Log correlation, so a session
/// ended by quitting the tray had none.
fn finish_session(
    store: &Store,
    config: &AgentConfig,
    id: i64,
    started_at: i64,
    buffer: &mut Vec<MetricSample>,
    events_buffer: &mut Vec<NewEvent>,
) -> anyhow::Result<()> {
    let ended_at = now_millis();
    let mut correlated = 0;
    if config.eventlog_correlation {
        let events = eventlog::correlate(started_at, ended_at);
        correlated = events.len();
        events_buffer.extend(events);
    }
    if !flush(store, id, buffer, events_buffer) {
        // The session is ending: clear any data that still couldn't be written
        // so it can't leak into the next session.
        if !buffer.is_empty() || !events_buffer.is_empty() {
            log::error!(
                "dropping {} unflushed sample(s) and {} event(s) on session {id} stop",
                buffer.len(),
                events_buffer.len()
            );
            buffer.clear();
            events_buffer.clear();
        }
    }
    store.stop_session(id, ended_at)?;
    log::info!(
        "session {id} stopped after {:.1}s ({correlated} Event Log entries correlated)",
        (ended_at - started_at) as f64 / 1000.0
    );
    Ok(())
}

/// Persists a snapshot of the Flight Recorder in-memory ring buffer into a
/// completed session in SQLite. Cleans up the partial session row on error so
/// failed writes never leave an orphaned open session behind.
fn save_ring_buffer(
    store: &Store,
    config: &AgentConfig,
    ring: &FlightRingBuffer,
    label: Option<&str>,
    add_bookmark: bool,
) -> anyhow::Result<(i64, usize)> {
    let (samples, mut events) = ring.snapshot();
    if samples.is_empty() {
        anyhow::bail!("flight recorder buffer is empty (enable Flight Recorder in Settings)");
    }
    let started_at = samples.first().unwrap().ts;
    let ended_at = samples.last().unwrap().ts.max(started_at);
    let default_label = format!("Flight recorder (last {}m)", config.flight_recorder_minutes);
    let final_label = label
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&default_label);

    if add_bookmark {
        events.push(NewEvent {
            ts: ended_at,
            kind: "bookmark".to_string(),
            value: 0.0,
            detail: Some("Saved flight recorder buffer".to_string()),
        });
    }
    if config.eventlog_correlation {
        events.extend(eventlog::correlate(started_at, ended_at));
    }

    let id = store.start_session(started_at, Some(final_label), Some(host_info()))?;
    let write_res = (|| -> storage::Result<()> {
        store.insert_metrics_batch(id, &samples)?;
        if !events.is_empty() {
            store.insert_events_batch(id, &events)?;
        }
        store.stop_session(id, ended_at)?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = store.delete_session(id);
        return Err(e.into());
    }
    Ok((id, samples.len()))
}

/// Runs retention (Phase 5): deletes completed sessions older than
/// `retention_days`, then, if `retention_max_db_mb` is set and the
/// database is still over that size, the oldest remaining ones too. Called
/// after every session ends (here) and once at agent startup
/// (`crates/agent/src/main.rs`) — the former keeps a long-running agent's
/// database in check between restarts, the latter catches a config edited
/// while the agent wasn't running.
pub(crate) fn prune_by_retention(store: &Store, config: &AgentConfig) {
    let cutoff = now_millis() - config.retention_days as i64 * 86_400_000;
    let max_bytes = config.retention_max_db_mb.map(|mb| mb * 1024 * 1024);
    match store.prune(cutoff, max_bytes) {
        Ok(0) => {}
        Ok(n) => log::info!(
            "pruned {n} session(s) past retention ({} days{})",
            config.retention_days,
            max_bytes.map_or_else(String::new, |b| format!(", {} MB cap", b / 1024 / 1024))
        ),
        Err(e) => log::warn!("retention prune failed: {e:#}"),
    }
}

/// Writes buffered samples and events to SQLite. Returns `true` if every
/// non-empty write succeeded. On error, retains the unwritten entries (up to
/// `MAX_BUFFERED_*`) so a transient lock failure retries on the next flush
/// instead of silently dropping data.
fn flush(
    store: &Store,
    session_id: i64,
    buffer: &mut Vec<MetricSample>,
    events_buffer: &mut Vec<NewEvent>,
) -> bool {
    flush_with_caps(
        store,
        session_id,
        buffer,
        events_buffer,
        MAX_BUFFERED_SAMPLES,
        MAX_BUFFERED_EVENTS,
    )
}

fn flush_with_caps(
    store: &Store,
    session_id: i64,
    buffer: &mut Vec<MetricSample>,
    events_buffer: &mut Vec<NewEvent>,
    max_samples: usize,
    max_events: usize,
) -> bool {
    let mut ok = true;
    if !buffer.is_empty() {
        match store.insert_metrics_batch(session_id, buffer) {
            Ok(()) => buffer.clear(),
            Err(e) => {
                ok = false;
                log::error!(
                    "failed to flush {} metric sample(s) (retaining for retry): {e}",
                    buffer.len()
                );
                if buffer.len() > max_samples {
                    let drop_count = buffer.len() - max_samples;
                    buffer.drain(..drop_count);
                    log::warn!(
                        "dropped {drop_count} oldest buffered sample(s) after exceeding cap of {max_samples}"
                    );
                }
            }
        }
    }
    if !events_buffer.is_empty() {
        match store.insert_events_batch(session_id, events_buffer) {
            Ok(()) => events_buffer.clear(),
            Err(e) => {
                ok = false;
                log::error!(
                    "failed to flush {} event(s) (retaining for retry): {e}",
                    events_buffer.len()
                );
                if events_buffer.len() > max_events {
                    let drop_count = events_buffer.len() - max_events;
                    events_buffer.drain(..drop_count);
                    log::warn!(
                        "dropped {drop_count} oldest buffered event(s) after exceeding cap of {max_events}"
                    );
                }
            }
        }
    }
    ok
}

/// The `tail` reply: copies of what's buffered, so the next flush is
/// unaffected. The buffers only hold anything while a session records, and
/// are emptied when it ends, so nothing from a previous session can leak in.
fn pending_data(
    session_id: Option<i64>,
    buffer: &[MetricSample],
    events_buffer: &[NewEvent],
    since_ts: i64,
) -> PendingData {
    PendingData {
        session_id,
        samples: buffer.iter().filter(|s| s.ts > since_ts).cloned().collect(),
        events: events_buffer.to_vec(),
    }
}

/// Captures machine context once per agent process (OS build, arch, CPU model
/// & logical core count, total RAM, and physical GPU names) to store on every
/// session row so archived and exported recordings are self-describing.
fn host_info() -> &'static str {
    static INFO: OnceLock<String> = OnceLock::new();
    INFO.get_or_init(|| {
        let sys = System::new_with_specifics(
            RefreshKind::new()
                .with_cpu(CpuRefreshKind::new())
                .with_memory(MemoryRefreshKind::new().with_ram()),
        );
        let os = System::long_os_version().or_else(System::name);
        let cpu = sys
            .cpus()
            .first()
            .map(|c| c.brand().trim().to_string())
            .filter(|s| !s.is_empty());
        let gpus = platform::gpu_names();
        format_host_info(
            os.as_deref(),
            std::env::consts::ARCH,
            cpu.as_deref(),
            sys.cpus().len(),
            sys.total_memory(),
            &gpus,
        )
    })
}

fn format_host_info(
    os: Option<&str>,
    arch: &str,
    cpu: Option<&str>,
    logical_cores: usize,
    total_ram_bytes: u64,
    gpus: &[String],
) -> String {
    let mut parts = Vec::new();
    let os_str = os
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(std::env::consts::OS);
    parts.push(format!("{os_str} ({arch})"));

    match (cpu.map(str::trim).filter(|s| !s.is_empty()), logical_cores) {
        (Some(brand), n) if n > 0 => parts.push(format!("{brand} ({n} logical cores)")),
        (Some(brand), _) => parts.push(brand.to_string()),
        (None, n) if n > 0 => parts.push(format!("{n} logical cores")),
        _ => {}
    }

    if total_ram_bytes > 0 {
        let gib = total_ram_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
        if (gib - gib.round()).abs() < 0.05 {
            parts.push(format!("{:.0} GB RAM", gib.round()));
        } else {
            parts.push(format!("{gib:.1} GB RAM"));
        }
    }

    if !gpus.is_empty() {
        parts.push(gpus.join(", "));
    }

    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    fn run_core(store: Store, rx: Receiver<CoreMsg>, config: AgentConfig, flag: Arc<AtomicBool>) {
        let live = LiveSettings::new(&config);
        run(store, rx, config, flag, live)
    }

    fn temp_db(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "ghostperf-core-{name}-test-{}-{}.db",
            std::process::id(),
            now_millis()
        ))
    }

    fn remove_db(path: &std::path::Path) {
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
    }

    /// `reload` mid-session: the core applies new thresholds to the very
    /// next sample, updates the threads' live settings, keeps the running
    /// database, and reports what changed.
    #[test]
    fn reload_applies_new_settings_mid_session() {
        let db_path = temp_db("reload");
        let store = Store::open(&db_path).unwrap();
        let config = AgentConfig {
            flush_batch_size: 1,
            cpu_spike_threshold_pct: 90.0,
            eventlog_correlation: false,
            ..AgentConfig::default()
        };
        let live = LiveSettings::new(&config);
        let (tx, rx) = channel();
        let flag = Arc::new(AtomicBool::new(false));
        let core = {
            let live = live.clone();
            std::thread::spawn(move || run(store, rx, config, flag, live))
        };

        let (reply, reply_rx) = channel();
        tx.send(CoreMsg::Start { label: None, reply }).unwrap();
        let session_id = reply_rx.recv().unwrap().unwrap();

        let mut busy = sample(1);
        busy.cpu_pct = 60.0;
        tx.send(CoreMsg::Sample(busy.clone())).unwrap(); // under 90: no spike

        let (reply, reply_rx) = channel();
        tx.send(CoreMsg::Reload {
            config: Box::new(AgentConfig {
                cpu_spike_threshold_pct: 50.0,
                sample_interval_ms: 250,
                db_path: "somewhere-else.db".into(),
                flush_batch_size: 1,
                eventlog_correlation: false,
                ..AgentConfig::default()
            }),
            reply,
        })
        .unwrap();
        let changes = reply_rx.recv().unwrap();
        assert_eq!(
            changes,
            [
                "cpu_spike_threshold_pct: 90.0 -> 50.0",
                "sample_interval_ms: 1000 -> 250"
            ],
            "db_path must not be reported (or applied) as changed"
        );
        assert_eq!(live.sample_interval(), Duration::from_millis(250));

        busy.ts = 2;
        tx.send(CoreMsg::Sample(busy)).unwrap(); // over 50: spike

        let (reply, reply_rx) = channel();
        tx.send(CoreMsg::Stop { reply }).unwrap();
        reply_rx.recv().unwrap().unwrap();
        tx.send(CoreMsg::Shutdown).unwrap();
        core.join().unwrap();

        let reader = Store::open(&db_path).unwrap();
        assert_eq!(reader.metrics_for_session(session_id).unwrap().len(), 2);
        let events = reader.events_for_session(session_id).unwrap();
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!((events[0].kind.as_str(), events[0].ts), ("cpu_spike", 2));
        drop(reader);
        remove_db(&db_path);
    }

    fn sample(ts: i64) -> MetricSample {
        MetricSample {
            ts,
            cpu_pct: 1.0,
            cpu_per_core_pct: vec![1.0],
            mem_used_mb: 1.0,
            mem_available_mb: 1.0,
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

    /// Regression: samples arriving faster than `flush_interval_ms` used to
    /// keep resetting `recv_timeout`, so the time-based flush never fired and
    /// data only reached disk once `flush_batch_size` was hit.
    #[test]
    fn time_based_flush_fires_while_samples_keep_arriving() {
        let db_path = std::env::temp_dir().join(format!(
            "ghostperf-core-test-{}-{}.db",
            std::process::id(),
            now_millis()
        ));
        let store = Store::open(&db_path).unwrap();
        let config = AgentConfig {
            flush_batch_size: 10_000, // never reached in this test
            flush_interval_ms: 100,
            ..AgentConfig::default()
        };

        let (tx, rx) = channel();
        let flag = Arc::new(AtomicBool::new(false));
        let core = std::thread::spawn(move || run_core(store, rx, config, flag));

        let (reply, reply_rx) = channel();
        tx.send(CoreMsg::Start { label: None, reply }).unwrap();
        let session_id = reply_rx.recv().unwrap().unwrap();

        // Send a sample every 20ms for ~400ms: always well inside the 100ms
        // flush interval, so only a deadline-based flush can write anything.
        for i in 0..20 {
            tx.send(CoreMsg::Sample(sample(i))).unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }

        // Read through a second connection while the session is still recording.
        let reader = Store::open(&db_path).unwrap();
        let persisted = reader.metrics_for_session(session_id).unwrap().len();
        assert!(persisted > 0, "no samples flushed by the time-based flush");

        tx.send(CoreMsg::Shutdown).unwrap();
        core.join().unwrap();
        drop(reader);
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", db_path.display()));
        }
    }

    /// Retention (Phase 5) must actually run as part of ending a session,
    /// not just exist as a `Store` method nobody calls.
    #[test]
    fn stopping_a_session_prunes_old_sessions_past_retention() {
        let db_path = std::env::temp_dir().join(format!(
            "ghostperf-core-retention-test-{}-{}.db",
            std::process::id(),
            now_millis()
        ));
        let ten_days_ms = 10 * 86_400_000;
        let old_id = {
            let store = Store::open(&db_path).unwrap();
            let started = now_millis() - ten_days_ms;
            let id = store.start_session(started, None, None).unwrap();
            store.stop_session(id, started + 1000).unwrap();
            id
        };

        let store = Store::open(&db_path).unwrap();
        // Cutoff lands a day ago: well after the 10-day-old session above,
        // safely before the brand new one this test is about to record.
        let config = AgentConfig {
            retention_days: 1,
            eventlog_correlation: false,
            ..AgentConfig::default()
        };
        let (tx, rx) = channel();
        let flag = Arc::new(AtomicBool::new(false));
        let core = std::thread::spawn(move || run_core(store, rx, config, flag));

        let (reply, reply_rx) = channel();
        tx.send(CoreMsg::Start { label: None, reply }).unwrap();
        let new_id = reply_rx.recv().unwrap().unwrap();
        let (reply, reply_rx) = channel();
        tx.send(CoreMsg::Stop { reply }).unwrap();
        reply_rx.recv().unwrap().unwrap();
        tx.send(CoreMsg::Shutdown).unwrap();
        core.join().unwrap();

        let reader = Store::open(&db_path).unwrap();
        assert!(
            reader.get_session(old_id).unwrap().is_none(),
            "10-day-old completed session should have been pruned"
        );
        assert!(
            reader.get_session(new_id).unwrap().is_some(),
            "the session that was just recorded must survive its own retention check"
        );

        drop(reader);
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", db_path.display()));
        }
    }

    /// The tray's Quit sends `shutdown` while a session may still be
    /// recording: buffered samples and events must reach disk and the
    /// session must be closed, exactly as an explicit `stop` would.
    #[test]
    fn shutdown_while_recording_flushes_and_closes_the_session() {
        let db_path = std::env::temp_dir().join(format!(
            "ghostperf-core-shutdown-test-{}-{}.db",
            std::process::id(),
            now_millis()
        ));
        let store = Store::open(&db_path).unwrap();
        let config = AgentConfig {
            flush_batch_size: 10_000, // nothing reaches disk before shutdown
            flush_interval_ms: 60_000,
            // Real Event Log contents would make the event count
            // machine-dependent; correlation itself is covered separately.
            eventlog_correlation: false,
            ..AgentConfig::default()
        };

        let (tx, rx) = channel();
        let flag = Arc::new(AtomicBool::new(false));
        let core = {
            let flag = flag.clone();
            std::thread::spawn(move || run_core(store, rx, config, flag))
        };

        let (reply, reply_rx) = channel();
        tx.send(CoreMsg::Start { label: None, reply }).unwrap();
        let session_id = reply_rx.recv().unwrap().unwrap();
        for i in 0..3 {
            tx.send(CoreMsg::Sample(sample(i))).unwrap();
        }
        tx.send(CoreMsg::Event {
            ts: 1,
            kind: "stall".into(),
            value: 60.0,
            detail: None,
        })
        .unwrap();

        tx.send(CoreMsg::Shutdown).unwrap();
        core.join().unwrap();
        assert!(!flag.load(Ordering::SeqCst), "sampling should be stopped");

        let reader = Store::open(&db_path).unwrap();
        let session = reader.get_session(session_id).unwrap().unwrap();
        assert!(session.ended_at.is_some(), "session left open by shutdown");
        assert_eq!(reader.metrics_for_session(session_id).unwrap().len(), 3);
        assert_eq!(reader.events_for_session(session_id).unwrap().len(), 1);

        drop(reader);
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", db_path.display()));
        }
    }

    /// `tail` (Phase 7): what's buffered and not yet on disk, newer than the
    /// client's `since_ts`, and nothing at all once the session has ended.
    #[test]
    fn tail_returns_only_unflushed_data_of_the_recording_session() {
        let db_path = temp_db("tail");
        let store = Store::open(&db_path).unwrap();
        let config = AgentConfig {
            flush_batch_size: 3,
            flush_interval_ms: 60_000,
            eventlog_correlation: false,
            ..AgentConfig::default()
        };
        let (tx, rx) = channel();
        let flag = Arc::new(AtomicBool::new(false));
        let core = std::thread::spawn(move || run_core(store, rx, config, flag));
        let tail = |since_ts| {
            let (reply, reply_rx) = channel();
            tx.send(CoreMsg::Tail { since_ts, reply }).unwrap();
            reply_rx.recv().unwrap()
        };

        assert_eq!(tail(0), PendingData::default(), "nothing recording");

        let (reply, reply_rx) = channel();
        tx.send(CoreMsg::Start { label: None, reply }).unwrap();
        let session_id = reply_rx.recv().unwrap().unwrap();
        // 3 samples flush as a batch; the next 2 stay buffered.
        for ts in 1..=5 {
            tx.send(CoreMsg::Sample(sample(ts))).unwrap();
        }
        tx.send(CoreMsg::Event {
            ts: 4,
            kind: "stall".into(),
            value: 60.0,
            detail: None,
        })
        .unwrap();

        let pending = tail(0);
        assert_eq!(pending.session_id, Some(session_id));
        let ts: Vec<i64> = pending.samples.iter().map(|s| s.ts).collect();
        assert_eq!(ts, [4, 5]);
        assert_eq!(pending.events.len(), 1);
        let ts: Vec<i64> = tail(4).samples.iter().map(|s| s.ts).collect();
        assert_eq!(ts, [5], "only samples after since_ts");

        let (reply, reply_rx) = channel();
        tx.send(CoreMsg::Stop { reply }).unwrap();
        reply_rx.recv().unwrap().unwrap();
        assert_eq!(tail(0), PendingData::default(), "flushed by stop");

        tx.send(CoreMsg::Shutdown).unwrap();
        core.join().unwrap();
        remove_db(&db_path);
    }

    #[test]
    fn spike_watch_edge_triggers_cpu_and_mem_spikes_with_hysteresis() {
        let config = AgentConfig {
            cpu_spike_threshold_pct: 90.0,
            mem_spike_threshold_pct: 80.0,
            ..AgentConfig::default()
        };
        let make = |ts: i64, cpu: f32, mem_pct: f32| {
            let mut s = sample(ts);
            s.cpu_pct = cpu;
            s.mem_used_mb = mem_pct;
            s.mem_available_mb = 100.0 - mem_pct;
            s
        };

        let mut watch = SpikeWatch::default();
        let mut events = Vec::new();
        for s in [
            make(1, 50.0, 50.0), // below both: nothing
            make(2, 95.0, 85.0), // crosses both: cpu_spike + mem_spike
            make(3, 98.0, 88.0), // sustained high: nothing
            make(4, 87.0, 77.0), // below threshold but inside 5% hysteresis band: stays armed
            make(5, 92.0, 82.0), // bounces back without re-arming: nothing
            make(6, 84.0, 74.0), // below threshold - 5%: re-arms both
            make(7, 90.0, 80.0), // exact threshold crossing: both fire again
        ] {
            watch.check(&s, &config, &mut events);
        }

        let summary: Vec<(i64, &str)> = events.iter().map(|e| (e.ts, e.kind.as_str())).collect();
        assert_eq!(
            summary,
            [
                (2, "cpu_spike"),
                (2, "mem_spike"),
                (7, "cpu_spike"),
                (7, "mem_spike"),
            ]
        );
    }

    /// End-to-end through the core thread: a spiking sample should produce
    /// both a metrics row and an events row for the same session.
    #[test]
    fn spiking_sample_persists_an_event_alongside_the_metric() {
        let db_path = std::env::temp_dir().join(format!(
            "ghostperf-core-spike-test-{}-{}.db",
            std::process::id(),
            now_millis()
        ));
        let store = Store::open(&db_path).unwrap();
        let config = AgentConfig {
            flush_batch_size: 1, // flush immediately so the test doesn't need to wait
            cpu_spike_threshold_pct: 90.0,
            ..AgentConfig::default()
        };

        let (tx, rx) = channel();
        let flag = Arc::new(AtomicBool::new(false));
        let core = std::thread::spawn(move || run_core(store, rx, config, flag));

        let (reply, reply_rx) = channel();
        tx.send(CoreMsg::Start { label: None, reply }).unwrap();
        let session_id = reply_rx.recv().unwrap().unwrap();

        let mut spike = sample(1);
        spike.cpu_pct = 99.0;
        tx.send(CoreMsg::Sample(spike)).unwrap();

        let (reply, reply_rx) = channel();
        tx.send(CoreMsg::Stop { reply }).unwrap();
        reply_rx.recv().unwrap().unwrap();

        tx.send(CoreMsg::Shutdown).unwrap();
        core.join().unwrap();

        let reader = Store::open(&db_path).unwrap();
        let metrics = reader.metrics_for_session(session_id).unwrap();
        let events = reader.events_for_session(session_id).unwrap();
        assert_eq!(metrics.len(), 1);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, "cpu_spike");

        drop(reader);
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", db_path.display()));
        }
    }

    #[test]
    fn explicit_core_event_is_buffered_and_flushed() {
        let db_path = std::env::temp_dir().join(format!(
            "ghostperf-core-event-test-{}-{}.db",
            std::process::id(),
            now_millis()
        ));
        let store = Store::open(&db_path).unwrap();
        let config = AgentConfig {
            flush_batch_size: 1,
            ..AgentConfig::default()
        };

        let (tx, rx) = channel();
        let flag = Arc::new(AtomicBool::new(false));
        let core = std::thread::spawn(move || run_core(store, rx, config, flag));

        let (reply, reply_rx) = channel();
        tx.send(CoreMsg::Start { label: None, reply }).unwrap();
        let session_id = reply_rx.recv().unwrap().unwrap();

        tx.send(CoreMsg::Event {
            ts: 123,
            kind: "stall".into(),
            value: 77.0,
            detail: Some("x".into()),
        })
        .unwrap();
        // Events alone don't trigger the size-based flush (only samples do),
        // so stop the session, which flushes unconditionally.
        let (reply, reply_rx) = channel();
        tx.send(CoreMsg::Stop { reply }).unwrap();
        reply_rx.recv().unwrap().unwrap();

        tx.send(CoreMsg::Shutdown).unwrap();
        core.join().unwrap();

        let reader = Store::open(&db_path).unwrap();
        let events = reader.events_for_session(session_id).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, "stall");
        assert_eq!(events[0].value, 77.0);

        drop(reader);
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", db_path.display()));
        }
    }

    #[test]
    fn failed_flush_retains_and_caps_buffers_until_retry_succeeds() {
        let db_path = temp_db("flush-retry");
        let writable = Store::open(&db_path).unwrap();
        let session_id = writable.start_session(1, None, None).unwrap();
        let readonly = Store::open_read_only(&db_path).unwrap();

        let mut samples = vec![sample(10), sample(20), sample(30)];
        let mut events = vec![
            NewEvent {
                ts: 10,
                kind: "stall".into(),
                value: 60.0,
                detail: None,
            },
            NewEvent {
                ts: 20,
                kind: "stall".into(),
                value: 70.0,
                detail: None,
            },
            NewEvent {
                ts: 30,
                kind: "stall".into(),
                value: 80.0,
                detail: None,
            },
        ];

        // Read-only store fails both writes; buffers keep the newest 2 items each.
        assert!(!flush_with_caps(
            &readonly,
            session_id,
            &mut samples,
            &mut events,
            2,
            2
        ));
        assert_eq!(samples.iter().map(|s| s.ts).collect::<Vec<_>>(), [20, 30]);
        assert_eq!(events.iter().map(|e| e.ts).collect::<Vec<_>>(), [20, 30]);

        // Retrying against the writable store persists the retained entries and clears buffers.
        assert!(flush_with_caps(
            &writable,
            session_id,
            &mut samples,
            &mut events,
            2,
            2
        ));
        assert!(samples.is_empty());
        assert!(events.is_empty());
        assert_eq!(
            writable
                .metrics_for_session(session_id)
                .unwrap()
                .iter()
                .map(|s| s.ts)
                .collect::<Vec<_>>(),
            [20, 30]
        );
        assert_eq!(
            writable
                .events_for_session(session_id)
                .unwrap()
                .iter()
                .map(|e| e.ts)
                .collect::<Vec<_>>(),
            [20, 30]
        );

        drop(readonly);
        drop(writable);
        remove_db(&db_path);
    }

    #[test]
    fn format_host_info_combines_os_cpu_ram_and_gpus() {
        let info = format_host_info(
            Some("Windows 11 Pro 24H2 (26100)"),
            "x86_64",
            Some("12th Gen Intel(R) Core(TM) i7-12700KF"),
            20,
            64 * 1024 * 1024 * 1024,
            &["NVIDIA GeForce RTX 3060 Ti".to_string()],
        );
        assert_eq!(
            info,
            "Windows 11 Pro 24H2 (26100) (x86_64) · 12th Gen Intel(R) Core(TM) i7-12700KF \
             (20 logical cores) · 64 GB RAM · NVIDIA GeForce RTX 3060 Ti"
        );
    }

    #[test]
    fn format_host_info_omits_missing_hardware_fields_cleanly() {
        let info = format_host_info(None, "x86_64", None, 0, 0, &[]);
        assert_eq!(info, format!("{} (x86_64)", std::env::consts::OS));
    }

    #[test]
    fn live_host_info_includes_real_machine_context() {
        let info = host_info();
        assert!(info.contains("logical cores"), "{info}");
        assert!(info.contains("GB RAM"), "{info}");
    }

    #[test]
    fn flight_recorder_buffers_with_zero_disk_writes_and_saves_retroactively() {
        let db_path = temp_db("flight-recorder");
        let store = Store::open(&db_path).unwrap();
        let config = AgentConfig {
            flight_recorder_enabled: true,
            flight_recorder_minutes: 5,
            flight_recorder_auto_save_stall_ms: Some(500),
            eventlog_correlation: false,
            ..AgentConfig::default()
        };

        let (tx, rx) = channel();
        let flag = Arc::new(AtomicBool::new(false));
        let core = std::thread::spawn(move || run_core(store, rx, config, flag));

        let t0 = now_millis() - 2_000;
        tx.send(CoreMsg::Sample(sample(t0))).unwrap();
        tx.send(CoreMsg::Sample(sample(t0 + 1_000))).unwrap();

        // Stamp a manual bookmark into the ring buffer.
        let (reply, rx_mark) = channel();
        tx.send(CoreMsg::Mark {
            note: Some("micro-stutter".into()),
            reply,
        })
        .unwrap();
        assert!(rx_mark.recv().unwrap().is_ok());

        // Nothing should be on disk yet while idle in Flight Recorder mode.
        let reader = Store::open(&db_path).unwrap();
        assert!(reader.list_sessions().unwrap().is_empty());

        // Retroactively save the ring buffer.
        let (reply, rx_save) = channel();
        tx.send(CoreMsg::SaveBuffer {
            label: Some("Saved stutter".into()),
            reply,
        })
        .unwrap();
        let (saved_id, count) = rx_save.recv().unwrap().unwrap();
        assert_eq!(count, 2);

        // A severe stall >= 500 ms triggers an automatic save.
        tx.send(CoreMsg::Event {
            ts: t0 + 1_500,
            kind: "stall".into(),
            value: 750.0,
            detail: None,
        })
        .unwrap();

        tx.send(CoreMsg::Shutdown).unwrap();
        core.join().unwrap();

        let sessions = reader.list_sessions().unwrap();
        assert_eq!(sessions.len(), 2, "manual save + severe-stall auto-save");
        let manual = reader.get_session(saved_id).unwrap().unwrap();
        assert_eq!(manual.label.as_deref(), Some("Saved stutter"));
        let evs = reader.events_for_session(saved_id).unwrap();
        assert!(evs
            .iter()
            .any(|e| e.kind == "bookmark" && e.detail.as_deref() == Some("micro-stutter")));

        drop(reader);
        remove_db(&db_path);
    }

    #[test]
    fn start_clears_stale_ring_buffer_and_save_buffer_refuses_while_recording() {
        let db_path = temp_db("flight-recorder-start-clears");
        let store = Store::open(&db_path).unwrap();
        let config = AgentConfig {
            flight_recorder_enabled: true,
            flight_recorder_minutes: 5,
            eventlog_correlation: false,
            ..AgentConfig::default()
        };

        let (tx, rx) = channel();
        let flag = Arc::new(AtomicBool::new(false));
        let core = std::thread::spawn(move || run_core(store, rx, config, flag));

        // Seed pre-recording ring buffer sample.
        tx.send(CoreMsg::Sample(sample(1_000))).unwrap();

        // Start a manual recording: ring buffer is cleared and save_buffer is refused.
        let (reply, rx_start) = channel();
        tx.send(CoreMsg::Start { label: None, reply }).unwrap();
        let _id = rx_start.recv().unwrap().unwrap();

        let (reply, rx_save) = channel();
        tx.send(CoreMsg::SaveBuffer { label: None, reply }).unwrap();
        assert!(
            rx_save.recv().unwrap().is_err(),
            "save_buffer must be refused while a manual session is recording"
        );

        let (reply, rx_stop) = channel();
        tx.send(CoreMsg::Stop { reply }).unwrap();
        rx_stop.recv().unwrap().unwrap();

        // After stopping, the stale pre-recording sample must not be saved.
        let (reply, rx_save2) = channel();
        tx.send(CoreMsg::SaveBuffer { label: None, reply }).unwrap();
        assert!(
            rx_save2.recv().unwrap().is_err(),
            "ring buffer should be empty right after stopping a recording"
        );

        tx.send(CoreMsg::Shutdown).unwrap();
        core.join().unwrap();
        remove_db(&db_path);
    }
}
