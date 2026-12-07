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

- **Agent control channel:** Loopback TCP on an OS-assigned port (`127.0.0.1:0`), published to `agent.port` in `data_dir()` (`%APPDATA%\GhostPerf`, or `./data` in portable mode). One newline-terminated text command per connection (`start [label]`, `stop`, `status`, `reload`, `live [after_ts]`, `tail [since_ts]`, `shutdown`), shared via `agent_config::send_command`.
- **UI & Overlay:** The UI reads SQLite directly and polls `status`/`tail` from a background thread (`crates/ui/src/agent_link.rs`), syncing with the overlay via `live <after_ts>` (`crates/overlay/src/poller.rs`). The tray currently controls the overlay's edit mode over its stdin pipe (see P3 below for migrating it to `overlay.port`).
- **SQLite tables (`crates/storage/src/lib.rs`):**
  - `sessions(id, started_at, ended_at, label, host_info)`
  - `metrics(session_id, ts, cpu_pct, cpu_per_core_json, mem_used_mb, mem_available_mb, disk_read_bps, disk_write_bps, net_rx_bps, net_tx_bps, top_processes_json, context_switches_per_sec, page_faults_per_sec, gpu_pct, disk_queue_len, temps_json, cpu_freq_mhz, cpu_perf_pct, cpu_perf_limit_pct, cpu_perf_limit_flags)` — indexed on `(session_id, ts)`
  - `events(id, session_id, ts, kind, value, detail)` — indexed on `(session_id, ts)`

---

## Prioritized Improvement Plan

Ordered from highest-impact reliability/diagnostic wins to longer-term platform extensions.

### P0 — Reliability, Data Integrity & Correctness Fixes

Bugs, silent data-loss paths, and measurement inaccuracies that affect sessions today.

- [ ] **SQLite concurrency & durability hardening (`crates/storage/src/lib.rs`, `crates/agent/src/core.rs`, `crates/ui/src/data.rs`)**
  - Set `PRAGMA busy_timeout = 5000` in `Store::open` so concurrent UI renames/deletes vs. agent flushes or `VACUUM` don't fail immediately with `SQLITE_BUSY`.
  - Don't call `buffer.clear()` / `events_buffer.clear()` in `core::flush` when `insert_metrics_batch` / `insert_events_batch` fails; retain and retry on the next flush up to a bounded cap so transient lock errors don't drop samples.
  - Wrap `Store::delete_session` in a transaction (matching `prune_older_than`) so a crash or concurrent read can't see a half-deleted session.
  - Add a read-only / no-migrate `Store::open_read_only` (or skip `migrate()` on read-only paths) for UI reads so opening a database while the agent writes—or inspecting a copied read-only DB—never contends on DDL.
- [ ] **Fix Windows GPU utilization aggregation (`crates/agent/src/platform/windows_impl.rs`)**
  - `read_gpu_array` currently sums every `\GPU Engine(*)\Utilization Percentage` instance across all engine types (3D, Copy, Video Decode, Compute) and all adapters, then clamps to 100%. This double-counts parallel engines and mixes iGPU + dGPU.
  - Parse instance names to group by `(luid, engtype)`: sum across PIDs within each engine, then take the max engine per adapter (matching Task Manager).
- [ ] **Edge-trigger `cpu_spike` and `mem_spike` with hysteresis (`crates/agent/src/core.rs`)**
  - `ThermalWatch` fires once per threshold crossing with hysteresis (`crates/agent/src/thermal_watch.rs`), but `check_thresholds` still emits a `cpu_spike`/`mem_spike` on *every* sample above threshold—flooding `events` and burying chart markers during sustained load. Apply edge-triggering + hysteresis (e.g. 5% below threshold to re-arm), or record spike onset with duration.
- [ ] **Guard stall detector against system sleep/hibernate & stamp stall start (`crates/agent/src/stall.rs`)**
  - `Instant` advances across sleep/Modern Standby on Windows, turning a laptop resume into a bogus multi-hour `stall` event. Detect suspend/resume (`WM_POWERBROADCAST` or large wall-clock/overshoot jump) and emit a `system_sleep` marker instead.
  - Stamp stall events at `now_millis() - actual_ms` (when the freeze started) rather than when it ended.
- [ ] **Bound IPC server connections (`crates/agent/src/ipc.rs`)**
  - Add server-side read/write timeouts (e.g. 2 s) and a max command line length in `handle_connection` so a hung or misbehaving local client can't leak a thread forever.
- [ ] **Runtime log rotation (`crates/logging/src/lib.rs`)**
  - `rotate_if_large` currently runs only at startup. Check file size periodically inside `FileLogger::log` so a long-running agent or tray hitting a recurring warning stays within the 5 MiB cap without needing a restart.
- [ ] **Single-instance guard for `ghostperf-tray` (`crates/tray/src/main.rs`)**
  - Take an exclusive lock file (`tray.lock`, same pattern as `agent.lock`) so launching the tray twice exits cleanly instead of spawning duplicate tray icons.
- [ ] **Fix `README.md` typo ([README.md](README.md#L115))**
  - Replace the literal tab character in `	emp_spike` with `` `temp_spike` ``.

---

### P1 — Core Troubleshooting & Diagnostic Gaps

Making recorded sessions substantially more useful for pinpointing root causes.

- [ ] **Inspectable, interactive Events table in `DetailView` (`crates/ui/src/views/session_detail.rs`)**
  - Today events only render as vertical lines whose hover shows kind + timestamp; `Event::value` and `Event::detail` are never shown in the UI.
  - Add a filterable Events table (time, kind, value, detail) under/beside the charts. Clicking an event zooms the charts around its timestamp and sets a surrounding ±10 s process-table window so the user immediately sees what spiked or stalled.
- [ ] **Capture Windows Event Log messages, not just provider + EventID (`crates/agent/src/eventlog/windows_impl.rs`)**
  - Use `EvtFormatMessage` (falling back to `<EventData>` values from the XML) to store a concise human-readable summary alongside `channel`/`provider`/`event_id`, so driver resets, disk timeouts, and app crashes are diagnosable directly inside GhostPerf.
- [ ] **Sample top processes by Memory and Disk I/O, not only CPU (`crates/agent/src/sampler.rs`, `crates/storage/src/lib.rs`)**
  - Currently `Sampler::sample` sorts strictly by `cpu_pct` and truncates to `top_n` (default 5), missing low-CPU memory/handle leakers and processes causing disk queue stalls.
  - Keep the union of top-N by CPU, top-K by memory, and top-K by disk I/O, and record per-process `disk_read_bps` / `disk_write_bps` (with `#[serde(default)]` for backwards compatibility) in `ProcessSample`.
- [ ] **Surface already-recorded metrics in `DetailView` (`crates/ui/src/views/session_detail.rs`, `crates/ui/src/chart_data.rs`)**
  - `gpu_pct`, `context_switches_per_sec`, and `page_faults_per_sec` are already sampled and persisted in SQLite—expose them as optional chart toggles in `DetailView` (and add Peak GPU to the summary tiles when recorded).
- [ ] **Upgrade the Processes table: sorting, leak deltas & narrow-window support (`crates/ui/src/views/session_detail.rs`, `crates/ui/src/process_agg.rs`)**
  - Allow sorting by any column (Avg CPU, Peak CPU, Peak Memory, Handles, Threads).
  - Track start→end deltas (`Δ Mem`, `Δ Handles`, `Δ Threads`) across the session or selected window to highlight leaks directly.
  - Fix horizontal overflow on narrow windows (horizontal scroll area or responsive column hiding; left open from narrow-window polish).
- [ ] **Populate real machine context in `sessions.host_info` (`crates/agent/src/core.rs`)**
  - Replace the `"windows x86_64"` stub with OS build, CPU model, logical core count, total RAM, and GPU adapter name(s) captured once per session so archived and exported sessions are self-describing.

---

### P2 — Performance & Scaling for Continuous / Long-Running Use

Keeping background footprint tiny and the UI responsive over weeks of multi-hour recordings.

- [ ] **Replace `ProcessRefreshKind::everything()` in `Sampler::sample` (`crates/agent/src/sampler.rs`)**
  - Stop fetching environment variables, command lines, exe paths, working dirs, and users on every tick; refresh only CPU, memory, and disk usage (`ProcessRefreshKind::new().with_cpu().with_memory().with_disk_usage()`) to significantly cut sampler CPU overhead.
- [ ] **Eliminate the `N+1` full-table JSON scan in `SessionsView::refresh` (`crates/storage/src/lib.rs`, `crates/ui/src/data.rs`)**
  - Currently every DB commit (every 10 s while recording) re-runs `Store::session_summary` (including a `json_each(temps_json)` scan) for *every* session in SQLite on the UI thread.
  - Cache immutable summaries for completed sessions (in a `session_summaries` table or summary columns populated on `stop_session` / lazily backfilled once), so refreshing only computes live data for the active session.
- [ ] **Use a `HashMap` in `aggregate_processes` (`crates/ui/src/process_agg.rs`)**
  - Replace the `O(N)` linear `Vec::iter_mut().find(...)` inside the sample × process loop with `HashMap<(u32, String), ProcessAgg>`.
- [ ] **Downsample dense charts when zoomed out (`crates/ui/src/views/session_detail.rs`, `crates/ui/src/chart_data.rs`)**
  - Apply min/max-bucket or LTTB downsampling based on visible x-range and plot width for multi-hour sessions (especially with "Per core" enabled) so panning/zooming stays smooth while preserving spikes.

---

### P3 — Always-On Capture, Settings & Overlay Enhancements

High-value workflow upgrades, incorporating the former Phase 9 and Phase 10 plans.

- [ ] **Always-on Ring-Buffer ("Flight Recorder") mode + manual bookmark hotkey (`crates/agent`, `crates/tray`, `crates/overlay`)**
  - Optional continuous in-memory ring buffer holding the last N minutes (e.g. 5–15 min) with zero disk writes while idle.
  - Trigger a retroactive save ("Save last N minutes") via global hotkey, tray menu, or automatically when a severe stall / critical event fires.
  - Add a `mark [note]` IPC command + global hotkey during active recordings so users can stamp the exact instant a stutter occurs.
- [ ] **Full Settings coverage & overlay control port (formerly Phase 9)**
  - **Expose remaining `AgentConfig` fields** in `crates/ui/src/views/settings.rs`: `flush_batch_size`, `flush_interval_ms`, `stall_check_interval_ms`, `stall_threshold_ms` (already wired through `reload`).
  - **"Start with Windows" in Settings:** Move `crates/tray/src/autostart/` into `crates/agent_config` so both `tray` and `ui` share one registry implementation and the same portable-mode guard (`agent_config::is_portable()`, with the escape hatch if already registered).
  - **Overlay control port (`overlay.port`) + live Settings controls:** Give `ghostperf-overlay` its own loopback control port (`127.0.0.1:0`, written to `overlay.port` next to `agent.port`) accepting `edit on`, `edit off`, and `reload`—replacing the tray-private stdin pipe (`crates/tray/src/overlay.rs`) so both the tray and UI stay in sync without stale edit state. Add a **"Move Overlay"** toggle, **opacity slider**, and **"Reset saved position"** button to Settings (applying immediately via `reload` when `overlay.port` answers).
  - **Live state in Settings:** Poll external changes (autostart registry, overlay running state) on a timer while the Settings screen is open.
- [ ] **Overlay history sparklines & table-driven metrics (formerly Phase 10, `crates/overlay`)**
  - Keep an overlay-side ring buffer of `(timestamp, value)` per metric covering `OverlayConfig::history_seconds` (default 60) with `show_history` (default on), exposed in Settings alongside P3's overlay controls.
  - Timestamp points as `ts` (or poll time minus `age_ms`), deduplicate repeated timestamps, treat `-` as missing (gap, not `0`), and break lines across gaps > ~2× `sample_interval_ms` (e.g. while hidden or agent stopped).
  - Paint compact sparklines directly with `ui.painter()` (fixed 0–100 scale for percentages; auto/fixed scale for °C and future FPS) inside the painted panel in `crates/overlay/src/readout.rs` (currently `232×108`), deriving window height from the metric table and re-verifying corner/edge clamping.
  - Refactor `live_reply.rs` and `readout.rs` around a single table of metric definitions (key, label, unit, scale, thresholds) so future metrics (CPU temp, FPS) automatically get a row + sparkline. Re-measure overlay CPU footprint once graphs are painted.
- [ ] **Chart & session-list ergonomics (`crates/ui/src/views/session_detail.rs`, `crates/ui/src/views/session_list.rs`)**
  - Show wall-clock timestamps (`HH:MM:SS`) on the chart x-axis (with elapsed seconds on hover) for easy correlation with external app logs.
  - Add a **"Use visible chart range"** button to filter the Processes table to the currently zoomed chart bounds without having to drag the small Timeline strip.
  - Add session search (by label/date) and a **"Has events"** filter in `SessionsView`.
- [ ] **Dynamic tray tooltip (`crates/tray/src/main.rs`)**
  - Update the tray tooltip on status changes (e.g., `"GhostPerf — Recording #12 (14m)"` vs. `"GhostPerf — Idle"`) instead of leaving it permanently `"GhostPerf"`.

---

### P4 — Platform Extensions & Release Polish

Larger spikes and external-dependency items.

- [ ] **CPU die temperature via a safe source (open item from Phase 8)**
  - No user-mode Windows API exposes CPU package/die temperature, and **WinRing0 must not be used** (on Microsoft's vulnerable-driver blocklist and flagged by Defender).
  - Implement an optional pass-through reader when the user runs LibreHardwareMonitor (WMI, `root\LibreHardwareMonitor`) or HWiNFO (shared memory), or evaluate a signed modern driver (e.g. PawnIO) weighed against the per-user non-admin installer.
  - Plug readings into `SystemCounters::temps` as `SensorKind::Cpu` (the overlay `cpu_temp_c`, session list peaks, and temperature chart already support it) and add `cpu_temp_threshold_c` to `AgentConfig` / `thermal_watch.rs`.
- [ ] **Passive ETW FPS & frametime-spike tracking (open item from Phase 6)**
  - **Approach (research summary):** Prefer passive ETW observation (`Microsoft-Windows-DxgKrnl` / `Microsoft-Windows-DXGI`, PresentMon-style) over DLL injection / `Present` hooking (`IDXGISwapChain::Present`, OpenGL/Vulkan detours) to avoid anti-cheat false positives and per-API hook maintenance.
  - **Spike questions to resolve first:** exact provider GUIDs/schemas (PresentMon is MIT-licensed); whether starting a real-time ETW trace session requires admin or `Performance Log Users` membership (and if so, whether to keep it opt-in / separate elevated helper); filtering the system-wide stream to the foreground/fullscreen game PID; and continuous consumer CPU overhead.
  - Beyond live FPS in the overlay, emit **frametime spike / 1% low** metrics or events during recordings so micro-stutters correlate directly with CPU/GPU/disk/stall timelines.
- [ ] **Side-by-side session comparison (`crates/ui`)**
  - Compare headline stats, distributions, and per-process peaks between two sessions (e.g. before vs. after a driver update or settings change).
- [ ] **Code signing for release packages (open item from Phase 5)**
  - Acquire a code-signing certificate (or set up Azure Trusted Signing / SignPath) and integrate `signtool` into `build.ps1 -Package` for all four binaries and the NSIS installer to eliminate Windows SmartScreen warnings.
