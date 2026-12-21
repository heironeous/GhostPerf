# GhostPerf — TODO

**Status at a glance:** Phases 1–8 (agent core, intermittent-issue detection, tray, session viewer UI, packaging & CI releases, gaming overlay, live session view, temperatures & throttling) and post-Phase-7 UI/overlay polish are complete. All completed phase checklists, verification logs, and "Fixes from first Windows run" write-ups live in [`planning/DONE-TODO.md`](planning/DONE-TODO.md). New to this repo? Read [`AGENTS.md`](AGENTS.md) for environment setup, cross-compilation/testing workflows, and conventions; this file covers the architecture and the prioritized list of open work.

---

## Architecture

Four separate binaries, one shared storage format, talking over a local loopback TCP control channel.

| Component | Language / Stack | Why |
|---|---|---|
| **Agent** (`crates/agent`) | Rust (`windows` crate for PDH/D3DKMT/WinEvt, `sysinfo`, `rusqlite`) | Small native binary, no runtime/GC, minimal idle CPU & memory footprint — critical since it runs continuously on the machine it measures. |
| **Tray** (`crates/tray`) | Rust (`tray-icon` + `tao`) | Lightweight always-running supervisor & controller; spawns/restarts the agent and launches UI/overlay. |
| **UI** (`crates/ui`) | Rust (`egui` / `eframe`, `egui_plot`, DX12/GL on Windows) | Fast native rendering with no webview/GC overhead, sharing SQLite types and config directly with the agent. |
| **Overlay** (`crates/overlay`) | Rust (`egui` / `eframe`, DirectComposition DX12 on Windows) | Click-through, always-on-top, borderless in-game readout sharing the same stack. |
| **Shared libs** | `crates/storage`, `crates/agent_config`, `crates/logging` | Single SQLite schema/queries, TOML config + `agent.port` client, and file/panic logging for windowless binaries. |

### IPC & Data Model

- **Agent control channel:** Loopback TCP on an OS-assigned port (`127.0.0.1:0`), published to `agent.port` in `data_dir()` (`%APPDATA%\GhostPerf`, or `./data` in portable mode). One newline-terminated text command per connection (`start [label]`, `stop`, `status`, `reload`, `live [after_ts]`, `tail [since_ts]`, `save_buffer [label]`, `mark [note]`, `shutdown`), shared via `agent_config::send_command`.
- **UI & Overlay:** The UI reads SQLite directly and polls `status`/`tail` from a background thread (`crates/ui/src/agent_link.rs`), syncing with the overlay via `live <after_ts>` (`crates/overlay/src/poller.rs`). The overlay advertises its own loopback control port (`overlay.port`) accepting `status`, `edit on`, `edit off`, `reload`, and `shutdown` so both the tray and UI Settings stay in sync.
- **SQLite tables (`crates/storage/src/lib.rs`):**
  - `sessions(id, started_at, ended_at, label, host_info)`
  - `session_summaries(session_id, sample_count, avg_cpu_pct, peak_cpu_pct, peak_mem_used_mb, peak_mem_used_pct, event_counts_json, peak_temps_json, last_sample_ts)` — cached immutable summaries for completed sessions
  - `metrics(session_id, ts, cpu_pct, cpu_per_core_json, mem_used_mb, mem_available_mb, disk_read_bps, disk_write_bps, net_rx_bps, net_tx_bps, top_processes_json, context_switches_per_sec, page_faults_per_sec, gpu_pct, disk_queue_len, temps_json, cpu_freq_mhz, cpu_perf_pct, cpu_perf_limit_pct, cpu_perf_limit_flags, fps, frametime_p99_ms)` — indexed on `(session_id, ts)`
  - `events(id, session_id, ts, kind, value, detail)` — indexed on `(session_id, ts)`

---

## Prioritized Improvement Plan

Ordered from highest-impact reliability/diagnostic wins to longer-term platform extensions.

### P0 — Reliability, Data Integrity & Correctness Fixes

Bugs, silent data-loss paths, and measurement inaccuracies that affect sessions today.

- [x] **SQLite concurrency & durability hardening (`crates/storage/src/lib.rs`, `crates/agent/src/core.rs`, `crates/ui/src/data.rs`)** — `Store::open`/`open_read_only`/`open_existing` configure a 5 s `busy_timeout`, skip DDL when `schema_is_current()`, and let `ui::data::Db::open` fall back to read-only; `delete_session` runs in a transaction; `core::flush` retains/caps failed batches for retry (`flush_with_caps`). Tests: `storage::tests::{busy_timeout_is_configured_and_waits_out_a_brief_write_lock, open_read_only_and_open_existing_read_a_readonly_db_without_migrating, delete_session_removes_metrics_events_and_session_together}`, `agent::core::tests::failed_flush_retains_and_caps_buffers_until_retry_succeeds`.
- [x] **Fix Windows GPU utilization aggregation (`crates/agent/src/platform/windows_impl.rs`, `crates/agent/src/platform/gpu.rs`)** — `gpu::aggregate_utilization` strips the `pid_<N>_` prefix to group `\GPU Engine(*)` instances by hardware engine `(luid, phys, eng, engtype)`, sums across PIDs per engine, and takes the max engine across adapters (matching Task Manager). Tests: `platform::gpu::tests::*`.
- [x] **Edge-trigger `cpu_spike` and `mem_spike` with hysteresis (`crates/agent/src/core.rs`)** — `SpikeWatch` fires once per threshold crossing with a 5% hysteresis band (`SPIKE_HYSTERESIS_PCT`) and resets per session, matching `ThermalWatch`. Test: `agent::core::tests::spike_watch_edge_triggers_cpu_and_mem_spikes_with_hysteresis`.
- [x] **Guard stall detector against system sleep/hibernate & stamp stall start (`crates/agent/src/stall.rs`, `crates/ui/src/summary.rs`, `crates/ui/src/views/session_detail.rs`)** — uses `QueryUnbiasedInterruptTime` on Windows (`Instant` on Linux) compared against wall time to detect suspend/resume gaps (`>= 5 s`) and record `system_sleep` instead of a bogus stall; real stalls are stamped at onset (`now_millis - active_ms`). Tests: `stall::tests::{classify_wakeup_stamps_stall_at_start_not_end, classify_wakeup_records_system_sleep_instead_of_bogus_stall, classify_wakeup_ignores_small_wall_clock_skew_and_backward_ntp_step}` (actual OS sleep/hibernate cycle still needs manual verification).
- [x] **Bound IPC server connections (`crates/agent/src/ipc.rs`)** — `handle_connection` sets 2 s read/write socket timeouts (`CONN_IO_TIMEOUT`) and caps command lines at 4096 bytes (`MAX_COMMAND_LINE_BYTES`). Tests: `ipc::tests::{silent_client_times_out_instead_of_hanging_handler, oversized_command_line_is_rejected}`.
- [x] **Runtime log rotation (`crates/logging/src/lib.rs`)** — `FileLogger` tracks `bytes_written` and closes, rotates to `.log.1`, and re-opens the log file at runtime whenever it exceeds `MAX_LOG_BYTES` (5 MiB). Test: `logging::tests::runtime_logging_rotates_once_size_cap_is_exceeded`.
- [x] **Single-instance guard for `ghostperf-tray` (`crates/agent_config/src/instance_lock.rs`, `crates/tray/src/main.rs`, `crates/agent/src/main.rs`)** — extracted `acquire_instance_lock` into `agent_config` so both `agent.lock` and `tray.lock` share one exclusive OS lock implementation; a second tray exits cleanly before creating a duplicate icon. Test: `agent_config::instance_lock::tests::second_acquire_fails_until_first_is_released`.
- [x] **Fix `README.md` typo ([README.md](README.md#L115))** — replaced literal tab in `	emp_spike` with `` `temp_spike` `` (and code-formatted `` `cpu_throttle` ``).

**P0 verification (2026-12-07, Windows 11, RTX 3060 Ti):** `cargo fmt --check`, `cargo clippy --workspace --all-targets` (no new warnings), `cargo build --workspace`, and `cargo test --workspace` all pass (all crates, including new tests for SQLite `busy_timeout`/read-only open/transactional delete/flush retry+cap, Windows GPU engine aggregation, `SpikeWatch` hysteresis, `stall::classify_wakeup` sleep vs. stall start-stamping, IPC timeouts/line limits, runtime log rotation, and shared `acquire_instance_lock`). Smoke-tested `target\debug\ghostperf-agent.exe` and `ghostperf-tray.exe` in an isolated scratch `%APPDATA%`: real PDH GPU aggregation reported `gpu_pct=1.4`, recording/stop/shutdown exited 0 cleanly, and a duplicate `ghostperf-tray.exe` exited 0 immediately when `tray.lock` was held.

**P0 still unverified / needs manual testing:**
- Real OS sleep / hibernate / Modern Standby cycle mid-recording (to confirm `QueryUnbiasedInterruptTime` pauses as expected on your hardware and records `system_sleep` rather than a multi-hour `stall`).
- Comparing `gpu_pct` against Task Manager under simultaneous multi-engine load (3D + Video Decode / Copy) and on a multi-GPU (iGPU + dGPU) machine.
- Opening `ghostperf-ui.exe` interactively against a read-only `ghostperf.db` (tested at the `storage::Store` layer, not end-to-end in the GUI).
- Launching a second `ghostperf-tray.exe` interactively alongside a live tray instance (tested via a held `tray.lock` in scratch `APPDATA`).
- Non-Windows/Linux compilation (`stall.rs`, `platform/gpu.rs`, `agent_config::instance_lock`) and a release/package build (`./build.ps1 -Test -Package`).

---

### P1 — Core Troubleshooting & Diagnostic Gaps

Making recorded sessions substantially more useful for pinpointing root causes.

- [x] **Inspectable, interactive Events table in `DetailView` (`crates/ui/src/views/session_detail.rs`)** — filterable Events card with kind chips, formatted `value`, hoverable full `detail`, "Show all" toggle, and click-to-focus (±30 s chart zoom + ±10 s process selection, pausing live follow). Tests: `views::session_detail::tests::{event_values_format_with_kind_specific_units, event_focus_window_clamps_to_session_bounds, filter_events_sorts_chronologically_and_respects_kind_filter}`.
- [x] **Capture Windows Event Log messages, not just provider + EventID (`crates/agent/src/eventlog/windows_impl.rs`, `format.rs`)** — caches `EvtOpenPublisherMetadata` handles per correlation pass and formats event text via `EvtFormatMessage` (falling back to `<EventData>` values), collapsed/truncated to 240 chars. Verified against real Windows 11 System/Application logs (38/38 events formatted in 0.13 s) + unit tests `eventlog::format::tests::{extract_event_data_reads_named_and_unnamed_values, clean_message_collapses_whitespace_and_truncates_with_ellipsis, format_event_detail_combines_source_and_cleaned_message}`.
- [x] **Sample top processes by Memory and Disk I/O, not only CPU (`crates/agent/src/sampler.rs`, `crates/storage/src/lib.rs`)** — `ProcessSample` now records backwards-compatible `disk_read_bps`/`disk_write_bps` (`#[serde(default)]`); `select_top_processes` keeps the deduplicated union of top-N by CPU, top-N by memory, and top-N by active disk I/O (`> 0 B/s`). Tests: `sampler::tests::{select_top_processes_keeps_cpu_memory_and_disk_hogs_without_duplicates, select_top_processes_ignores_zero_disk_processes_for_disk_quota}`, `storage::tests::start_stop_and_roundtrip_metrics`.
- [x] **Surface already-recorded metrics in `DetailView` (`crates/ui/src/views/session_detail.rs`, `chart_data.rs`, `summary.rs`, `format.rs`)** — added `GPU`, `Context switches`, and `Page faults` chart toggles (`ChartKind`), `Peak GPU` summary tile, and compact `format_per_sec` axis labels. Tests: `chart_data::tests::appending_in_pieces_equals_loading_at_once`, `summary::tests::averages_and_peaks`, `format::tests::axis_labels_stay_short_enough_for_the_shared_axis_width`, `views::session_detail::tests::four_charts_on_by_default_and_unrecorded_ones_say_why`.
- [x] **Upgrade the Processes table: sorting, leak deltas & narrow-window support (`crates/ui/src/views/session_detail.rs`, `crates/ui/src/process_agg.rs`)** — clickable column headers (`ProcessSort`) re-sort cached rows in place; added `Peak disk`, `Δ Mem`, `Δ Hdl`, and `Δ Thr` start→end growth columns (color-coded for leaks); wrapped the table in a horizontal `ScrollArea` so narrow windows don't clip columns. Tests: `process_agg::tests::{tracks_memory_handle_thread_deltas_and_peak_disk, sort_processes_orders_by_requested_column_and_direction}`, `views::session_detail::tests::signed_delta_formatters_show_sign_and_missing_dash`.
- [x] **Populate real machine context in `sessions.host_info` (`crates/agent/src/core.rs`, `crates/agent/src/platform/windows_gpu.rs`, `crates/ui/src/views/session_detail.rs`)** — lazily captures OS build/arch, CPU model & logical core count, total RAM, and deduplicated physical GPU adapter names via `OnceLock`, and shows `host_info` on hover of the session metadata line in `DetailView`. Tests: `core::tests::{format_host_info_combines_os_cpu_ram_and_gpus, format_host_info_omits_missing_hardware_fields_cleanly, live_host_info_includes_real_machine_context}`.

**P1 verification (2026-12-09, Windows 11, i7-12700KF / RTX 3060 Ti):** `cargo fmt --check`, `cargo clippy --workspace --all-targets` (no new warnings), `cargo build --workspace`, and `cargo test --workspace` all pass. Verified live Windows Event Log message rendering (`correlate_reads_real_event_log --ignored`: 38/38 real System/Application events formatted via `EvtFormatMessage` in 0.13 s). Smoke-tested `target\debug\ghostperf-agent.exe` in a scratch `%APPDATA%`: `tail` captured 12 processes including 0%-CPU memory/disk consumers with `disk_read_bps`/`disk_write_bps`, and `sessions.host_info` recorded `"Windows 11 Pro N (x86_64) · 12th Gen Intel(R) Core(TM) i7-12700KF (20 logical cores) · 63.8 GB RAM · NVIDIA GeForce RTX 3060 Ti"`.

**P1 still unverified / needs manual testing:**
- Interactive UI testing of the **Events table**: toggling event-kind filter chips, clicking an event row to confirm charts zoom to ±30 s (pausing follow mode if live) and Processes filter to ±10 s, hovering truncated Event Log detail text, and "Show all" / "Show fewer".
- Interactive UI testing of the new **GPU**, **Context switches**, and **Page faults** chart toggles + **Peak GPU** summary tile (on both new recordings and an older recording where some counters are absent/greyed out).
- Interactive UI testing of the upgraded **Processes table**: clicking column headers to toggle sort/direction (`Peak mem`, `Δ Mem`, `Peak disk`, `Handles`, `Δ Hdl`, `Threads`, `Δ Thr`), verifying horizontal scroll at narrow window widths (~560–700 px), and confirming leak-delta color thresholds look right during a real memory/handle-growing workload.
- Hovering the session metadata line (`Session #N · date · duration`) in `DetailView` to verify the new `host_info` tooltip appears cleanly.
- Verifying Event Log `<EventData>` fallback on a provider whose `EvtOpenPublisherMetadata` / `EvtFormatMessage` fails (unit-tested in `eventlog::format::tests`, not observed on the 38 live events which all had publisher metadata).
- Non-Windows/Linux compilation (`crates/agent/src/platform/mod.rs::gpu_names`) and a release/package build (`./build.ps1 -Test -Package`).

---

### P2 — Performance & Scaling for Continuous / Long-Running Use

Keeping background footprint tiny and the UI responsive over weeks of multi-hour recordings.

- [x] **Replace `ProcessRefreshKind::everything()` in `Sampler::sample` (`crates/agent/src/sampler.rs`)** — `process_refresh_kind()` now requests only `.with_cpu().with_memory().with_disk_usage()` in both `Sampler::new` (`System::new_with_specifics`) and `Sampler::sample`, skipping env vars, command lines, exe paths, working dirs, and users on every tick. Tests: `sampler::tests::{process_refresh_kind_requests_only_cpu_memory_and_disk, sampler_populates_process_names_and_metrics_with_narrow_refresh}`.
- [x] **Eliminate the `N+1` full-table JSON scan in `SessionsView::refresh` (`crates/storage/src/lib.rs`, `crates/ui/src/data.rs`)** — added a `session_summaries` cache table populated transactionally in `stop_session` and `close_orphaned_sessions` (cleaned up on `delete_session`/`prune_older_than`, invalidated on metric/event writes), plus `Store::list_sessions_with_summaries` which joins cached summaries in a single query, lazily backfills legacy completed sessions once (skipped on read-only DBs), and computes live stats only for still-recording sessions. Tests: `storage::tests::{stop_session_caches_summary_and_list_uses_cached_rows, list_sessions_with_summaries_backfills_completed_sessions_and_keeps_active_live, close_orphaned_sessions_and_prune_keep_summary_cache_consistent, open_read_only_reads_legacy_db_without_session_summaries_table}`.
- [x] **Use a `HashMap` in `aggregate_processes` (`crates/ui/src/process_agg.rs`)** — replaced the `O(N)` `Vec::iter_mut().find(...)` inside the sample × process loop with `HashMap<(u32, &str), Acc>` (borrowing process names for zero-allocation lookups). Tests: `process_agg::tests::*`.
- [x] **Downsample dense charts when zoomed out (`crates/ui/src/views/session_detail.rs`, `crates/ui/src/chart_data.rs`, `crates/ui/src/app.rs`)** — added `downsample_visible` / `SeriesSlice` min/max-bucket downsampling (preserving exact endpoints, spikes, troughs, and original indices for `mem_hover_label`/`perf_hover_label`, zero-copy borrowed when within the plot-width budget) across all stacked charts (including per-core CPU lines) and the timeline strip; also cached `DetailView::summary` per sample batch and tracked `has_ctx_switches`/`has_page_faults` in `ChartData::append` for O(1) availability checks. Tests: `chart_data::tests::{visible_bounds_include_one_margin_point_on_each_side, downsample_visible_borrows_without_allocating_when_within_budget, downsample_visible_preserves_spikes_troughs_endpoints_and_orig_indices}`, `views::session_detail::tests::{memory_hover_shows_percent_and_absolute_megabytes, dense_multi_hour_session_renders_zooms_and_resets_cleanly}`.

**P2 verification (2026-12-21, Windows 11, RTX 3060 Ti):** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets` (no new warnings), `cargo build --workspace`, and `cargo test --workspace` all pass (including 28 storage tests, 69 UI tests with headless 4-hour 14,401-sample chart zoom/reset verification, and live Windows `Sampler` narrow-refresh test). Smoke-tested `target\debug\ghostperf-agent.exe` in an isolated scratch `%APPDATA%`: recorded a session, confirmed `tail` returned named processes under the narrow refresh, and stopped/shut down cleanly with exit code 0.

**P2 still unverified / needs manual testing:**
- Interactive visual inspection of multi-hour sessions (especially with **Per core** enabled) in `ghostperf-ui.exe` while panning, box-zooming, hovering Memory/CPU speed tooltips on downsampled curves, and resetting zoom.
- Measuring real-world agent CPU reduction before vs. after narrowing `ProcessRefreshKind` under an active recording on a busy machine, and confirming `SessionsView::refresh` stays snappy with dozens of long recordings in SQLite.
- Non-Windows/Linux compilation and a release/package build (`./build.ps1 -Test -Package`).

---

### P3 — Always-On Capture, Settings & Overlay Enhancements

High-value workflow upgrades, incorporating the former Phase 9 and Phase 10 plans.

- [x] **Always-on Ring-Buffer ("Flight Recorder") mode + manual bookmark hotkey (`crates/agent/src/ring_buffer.rs`, `core.rs`, `ipc.rs`, `stall.rs`, `crates/tray/src/main.rs`, `crates/ui/src/views/{session_detail,settings}.rs`)** — `FlightRingBuffer` retains the last `flight_recorder_minutes` of samples & events in RAM with zero disk writes while idle; supports retroactive save (`save_buffer [label]`), severe-stall auto-save (`flight_recorder_auto_save_stall_ms` with 60 s cooldown), manual bookmarks (`mark [note]`), tray menu items + global hotkeys (`save_buffer_hotkey` / `bookmark_hotkey`), live Bookmark button in `DetailView`, and Settings controls. Tests: `ring_buffer::tests::retains_only_samples_and_events_within_the_time_window`, `core::tests::flight_recorder_buffers_with_zero_disk_writes_and_saves_retroactively`.
- [x] **Full Settings coverage & overlay control port (formerly Phase 9, `crates/agent_config/src/{autostart,control_port,overlay_config}.rs`, `crates/overlay/src/{commands,app}.rs`, `crates/tray/src/overlay.rs`, `crates/ui/src/views/settings.rs`)** — moved `autostart` into `agent_config` (resolving sibling `ghostperf-tray` from any binary, with portable-mode guard); replaced the tray-private overlay stdin pipe with a loopback TCP server (`overlay.port`) supporting `status`, `edit on`, `edit off`, `reload`, and `shutdown`; exposed all remaining `AgentConfig` fields, shared autostart, live overlay status + "Move Overlay" toggle + opacity slider + corner/margin/refresh/hotkey/sparklines + "Reset saved position", and 1 s live-state polling in Settings. Tests: `agent_config::autostart::format::tests::*`, `agent_config::control_port::tests::overlay_status_parses_editing_flag`, `overlay::commands::tests::tcp_control_roundtrip_handles_status_edit_reload_and_shutdown`.
- [x] **Overlay history sparklines & table-driven metrics (formerly Phase 10, `crates/overlay/src/{live_reply,history,readout,app}.rs`)** — refactored overlay rows around `live_reply::METRICS` (CPU, RAM, GPU, plus optional FPS); added `OverlayHistory` ring buffer covering `OverlayConfig::history_seconds` (deduplicating timestamps, falling back to `now - age_ms`, treating `-` as a gap, and breaking lines across pauses); painted compact sparklines directly with `ui.painter()` and derived panel height + edge clamping dynamically from active rows & `show_history`. Tests: `overlay::history::tests::*`, `overlay::readout::tests::*`, `overlay::app::tests::*`.
- [x] **Chart & session-list ergonomics (`crates/ui/src/format.rs`, `crates/ui/src/views/{session_detail,session_list}.rs`)** — chart and timeline x-axes now show local wall-clock `HH:MM:SS` with `HH:MM:SS (+elapsed s)` on hover; added `"Use visible chart range"` + `"Whole session"` buttons to the Processes header; added search (label, date, `#id`, host info) and `"Has events"` filter to `SessionsView`. Tests: `format::tests::datetime_formats_a_known_instant`, `views::session_list::tests::session_filter_matches_label_date_id_and_has_events`.
- [x] **Dynamic tray tooltip (`crates/tray/src/main.rs`)** — updates tooltip on status/duration changes (`"GhostPerf — Recording #12 (14m)"`, `"GhostPerf — Idle"`, `"GhostPerf — Starting…"`). Test: `tray::tests::tooltip_reflects_starting_idle_and_recording_duration`.

**P3 verification (2026-12-21, Windows 11, RTX 3060 Ti):** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets` (no new warnings), `cargo build --workspace`, and `cargo test --workspace` all pass across all 7 workspace crates.

**P3 still unverified / needs manual testing:**
- Interactive verification of tray global hotkeys (`Ctrl+Alt+S`, `Ctrl+Alt+B`), tray/UI Settings edit-mode sync over `overlay.port`, and live overlay sparkline rendering & CPU footprint in a real desktop session.
- Interactive verification of the dynamic tray tooltip text in the Windows taskbar notification area.

---

### P4 — Platform Extensions & Release Polish

Larger spikes and external-dependency items.

- [x] **CPU die temperature via a safe source (open item from Phase 8, `crates/agent/src/platform/{cpu_temp,windows_cpu_temp,windows_impl}.rs`, `crates/agent/src/thermal_watch.rs`, `crates/agent_config/src/lib.rs`, `crates/ui/src/views/settings.rs`)** — added zero-driver user-mode pass-through readers for HWiNFO64 shared memory (`Global\HWiNFO_SENS_SM2`, read-only `OpenFileMappingW`) and LibreHardwareMonitor/OpenHardwareMonitor WMI (`root\LibreHardwareMonitor`, with 30 s re-probe backoff when not installed), emitting `SensorKind::Cpu` readings, plus `cpu_temp_threshold_c` (default `90 °C`) in `AgentConfig`, `ThermalWatch`, and Settings. Tests: `platform::cpu_temp::tests::*`, `thermal_watch::tests::cpu_temperatures_fire_at_cpu_temp_threshold`.
- [x] **Passive ETW FPS & frametime-spike tracking (open item from Phase 6, `crates/agent/src/fps/{mod,stats,windows_impl,generic_impl}.rs`, `crates/storage/src/lib.rs`, `crates/agent/src/{sampler,telemetry,ipc,core}.rs`, `crates/ui/src/{chart_data,views/session_detail,views/settings}.rs`)** — added passive real-time ETW `Microsoft-Windows-DXGI` Present consumer (no DLL injection/hooking) with foreground-PID preference and graceful dormant fallback when lacking `Performance Log Users`/admin rights; persists `fps` and `frametime_p99_ms` columns, publishes `fps=` in `live` replies (automatically shown by the table-driven overlay), emits `frametime_spike` events above `frametime_spike_threshold_ms`, and adds an `FPS` (FPS + 1% low) chart toggle in `DetailView`. Tests: `fps::stats::tests::*`, `storage::tests::*`, `overlay::live_reply::tests::parses_a_full_reading`.
- [x] **Side-by-side session comparison (`crates/ui/src/views/compare.rs`, `app.rs`, `views/session_list.rs`)** — added a `Compare` top-bar view (and `"Compare…"` row menu item) comparing baseline vs. comparison sessions with `avg`/`p50`/`p95`/`max` distributions, color-coded `B − A` deltas, event/stall counts, and per-process peak shifts matched by executable name across runs. Tests: `views::compare::tests::{percentile_and_session_stats_compute_distributions, compare_processes_matches_by_name_across_different_pids}`.
- [x] **Code signing integration for release packages (open item from Phase 5, `build.ps1`, `.github/workflows/release.yml`)** — integrated `signtool.exe` (SHA-256 + RFC 3161 timestamping) into `build.ps1 -Package` (`-CertPath`/`-CertPassword`/`-CertThumbprint`/`-TimestampUrl` or `SIGNTOOL_*` env vars) signing all four exes before zipping/NSIS packaging plus the resulting installer, and wired optional `CODE_SIGN_PFX_BASE64` / `CODE_SIGN_PFX_PASSWORD` GitHub Actions secrets into `.github/workflows/release.yml` (with `always()` cleanup). *Note:* acquiring/provisioning a commercial or Azure Trusted Signing / SignPath certificate secret in GitHub remains an external administrative step.

**P4 verification (2026-12-21, Windows 11, RTX 3060 Ti):** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets` (no new warnings), `cargo build --workspace`, and `cargo test --workspace` all pass (including 81 agent tests, 27 agent_config tests, 25 overlay tests, 28 storage tests, 20 tray tests, and 72 UI tests). Smoke-tested `target\debug\ghostperf-agent.exe` in an isolated scratch `%APPDATA%` verifying Flight Recorder `save_buffer`, `mark`, `live` reply with `fps=`, and graceful non-elevated ETW fallback.

**P4 still unverified / needs manual testing:**
- Live end-to-end test of HWiNFO64 shared memory and LibreHardwareMonitor WMI CPU die temperature collection with those tools actively running on Windows.
- Live end-to-end test of passive ETW `Microsoft-Windows-DXGI` FPS & `frametime_spike` capture against a real DirectX game while running in `Performance Log Users` or elevated.
- Interactive UI inspection of the `Compare` view with two real sessions and the `FPS` chart toggle in `DetailView`.
- End-to-end signed `./build.ps1 -Package` run once a code-signing certificate (`.pfx` or store thumbprint) is provisioned.
- Non-Windows/Linux compilation (`crates/agent/src/fps/generic_impl.rs`, `crates/agent_config/src/autostart/linux_impl.rs`).
