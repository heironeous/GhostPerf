# GhostPerf

A lightweight Windows performance monitor built to catch *intermittent* problems — stalls, spikes, leaks — that only show up occasionally and are gone by the time you go looking for them. A background agent records CPU/mem/disk/net/GPU, temperatures and CPU throttling, per-process stats, stall and threshold events, and correlated Event Log entries into a local SQLite file; a tray icon controls it; a session viewer lets you scrub back through a recording afterwards; an optional in-game overlay shows live CPU/RAM/GPU use and temperatures while you play.

![GhostPerf session viewer: headline stats, synced CPU, memory, disk and network charts with wall-clock timestamps and event markers, interactive timeline strip, filterable Events table, and sortable Processes table with leak deltas](docs/screenshot-session-detail.png)

The shipping target is Windows. It's developed partly in a Linux container (no Windows machine on hand during initial development), so Windows-only code has both a real implementation and a Linux stand-in used purely to keep the build and test suite running during development — see `AGENTS.md` for how that split works and how to verify Windows-only code without a Windows machine.

**Status:** Phases 1–8 and the P0–P4 improvement roadmap (Flight Recorder ring buffer, bookmarks, side-by-side session compare, overlay sparklines & Settings controls, safe user-mode CPU die temperature pass-through, passive ETW FPS & frametime tracking, and code-signing integration) are implemented and verified. Full architecture, verification notes, and open manual checks live in [`TODO.md`](TODO.md) — read it before picking up work here.

## Layout

Four binaries, one shared storage format, talking over a local loopback TCP control channel:

| Crate | Binary | What it is |
|---|---|---|
| `crates/agent` | `ghostperf-agent` | Background collector: samples metrics, detects stalls/spikes, writes to SQLite. Runs the control server. |
| `crates/tray` | `ghostperf-tray` | System tray icon: start/stop recording, shows idle/recording state, launches the agent if it isn't running and relaunches it if it crashes, autostart toggle, "Open UI" or a double-click on the icon (on the live session while recording), "Show Overlay"/"Move Overlay". |
| `crates/ui` | `ghostperf-ui` | Session viewer: list recorded sessions, chart CPU/mem/disk/net with event markers (live, while a session records), drill into per-process stats, rename/delete/export, start/stop recording, and a settings screen — see "Using the UI" below. |
| `crates/overlay` | `ghostperf-overlay` | Click-through, always-on-top in-game readout of live CPU/RAM/GPU — see "Using the overlay" below. |
| `crates/storage` | (lib) | SQLite schema + queries, shared by `agent` and `ui`. |
| `crates/logging` | (lib) | File logging for the (windowless) binaries: the `log` facade backed by `%APPDATA%\GhostPerf\logs\<binary>.log`, plus panic logging. |
| `crates/agent_config` | (lib) | `AgentConfig`/`OverlayConfig` and their `agent.toml`/`overlay.toml` load/default logic, plus the `agent.port` file the agent advertises its control port in — shared by all four binaries so they agree on these without duplicating the format. |

See [`TODO.md`](TODO.md) for the full architecture write-up (data model, IPC protocol, why each language/library choice was made) and [`assets/README.md`](assets/README.md) for the icon/branding assets and how to regenerate them.

## Building

Requires a stable Rust toolchain ([rustup.rs](https://rustup.rs)).

**Windows** (the shipping target):

```powershell
./build.ps1              # release build
./build.ps1 -Debug        # debug build
./build.ps1 -Test         # also runs the test suite after building
```

Binaries land in `target\release\` (or `target\debug\` with `-Debug`).

**Any platform** (e.g. for development on Linux/macOS):

```sh
cargo build --workspace --release
cargo test --workspace
```

On Linux, building `crates/tray` (and, via the same underlying X11/Wayland/GTK packages, `crates/ui`) needs some system packages first — see `AGENTS.md` for the exact install command. `crates/agent`, `crates/agent_config`, and `crates/storage` have no such requirement. Actually *running* `crates/ui` additionally needs a working GPU adapter — on Linux without a real GPU, install `mesa-vulkan-drivers` for a software one (see `AGENTS.md`).

## Packaging

```powershell
./build.ps1 -Package
```

Produces, in `dist\`:
- `GhostPerf-portable-<version>.zip` — the four exes plus an empty `data` folder. Unzip anywhere and run `ghostperf-tray.exe`; that folder's presence (not a flag) is what makes config/database/logs live next to the exe instead of `%APPDATA%\GhostPerf` — no installer, no registry entries, no autostart (the tray doesn't offer "Start with Windows" in a portable copy). Delete the `data` folder to switch that copy back to installed-style behavior. The folder can be moved or copied elsewhere (another drive, a USB stick) and keeps working with its recordings.
- `GhostPerf-Setup-<version>.exe` — an NSIS installer (`installer/ghostperf.nsi`), only if [NSIS](https://nsis.sourceforge.io/) is installed (`makensis` on `PATH`, or in NSIS's default install folder, where `winget install NSIS.NSIS` puts it without adding it to `PATH`); skipped with a warning otherwise. Installs per-user under `%LocalAppData%\Programs\GhostPerf` (no admin prompt), adds Start Menu shortcuts, registers autostart (the same `HKCU\...\Run` entry the tray's own "Start with Windows" checkbox manages, so either one can toggle it off), and ships an uninstaller that removes all of that but leaves `%APPDATA%\GhostPerf` (your recordings) alone.

## Releases (CI)

`.github/workflows/release.yml` runs on GitHub's Windows runners:

- **Push to `main`**: checks formatting, then runs `./build.ps1 -Test -Package`. If that passes, it tags the commit `vX.Y.Z` and publishes a GitHub release with both `GhostPerf-Setup-X.Y.Z.exe` and `GhostPerf-portable-X.Y.Z.zip` attached. A push that changes only docs (`*.md` anywhere, `docs/`, `LICENSE*`) doesn't run it.
- **Pull request to `main`**: the same build, test and package, with no tag or release. The packages are kept as a workflow artifact.
- **Manual run** (Actions → Build & Release → Run workflow): releases the branch it's run on (only `main` releases), with a choice of which version part to bump.

Versions follow semantic versioning. The commit messages since the last tag decide the bump (`.github/scripts/next-version.ps1`):

| Bump | Write this in any commit message since the last release |
|---|---|
| major (`1.4.2` → `2.0.0`) | `#major`, `BREAKING CHANGE:`, or a Conventional Commits `!` (`feat!: …`, `fix(ui)!: …`) |
| minor (`1.4.2` → `1.5.0`) | `#minor`, or a Conventional Commits `feat: …` / `feat(scope): …` |
| patch (`1.4.2` → `1.4.3`) | anything else (the default) |

Git tags are the record of released versions. CI writes the new version into its own copy of `Cargo.toml` before building, so the exes' version info, the installer and the file names all match the tag, but it doesn't commit that back. The `version` in `Cargo.toml` is therefore a floor: the first release uses it as is, and setting it above the latest tag (say to `1.0.0`) makes the next release exactly that version. Local builds keep reporting the `Cargo.toml` version.

## Running

1. Start `ghostperf-tray` (the agent doesn't need to be started separately — the tray launches it if it isn't already running, and relaunches it if it crashes).
2. Use the tray menu (right-click the icon) or the UI's top bar to start/stop a recording session. Double-click the icon to open the UI, same as "Open UI" in the menu.
3. **Quit** in the tray menu also shuts the agent down: any recording in progress is stopped and saved, then both processes exit.

Neither binary opens a window or console on Windows (the tray is just the tray icon). So that a first start isn't silent, the tray shows a one-time "GhostPerf is running" notification from its icon (once per data folder; delete `tray-welcome-shown` there to see it again). It waits for the next start if Windows notifications are turned off. Their output goes to `%APPDATA%\GhostPerf\logs\agent.log` and `tray.log`: startup, the control port, session start/stop, relaunches, and any errors or panics. Each file is rotated to `.log.1` once it passes 5 MiB. Check these logs first when something doesn't behave.

Config lives at `%APPDATA%\GhostPerf\agent.toml` (TOML, auto-created with defaults on first run — see `AgentConfig` in `crates/agent_config/src/lib.rs` for every field and what it does), unless a `data` folder exists next to the running exe, in which case everything below lives there instead (portable mode — see Packaging). The SQLite database defaults to `ghostperf.db` in that same folder (`db_path = "ghostperf.db"`; a relative `db_path` is relative to that folder, an absolute one is used as is). On non-Windows dev builds, both (and the `logs` directory) default under the OS temp dir instead, since `%APPDATA%` doesn't exist. Completed sessions older than `retention_days` (and, if `retention_max_db_mb` is set, the oldest ones beyond that size too) are auto-pruned after every recording and when the agent starts; a session still recording is never pruned.

The agent also exposes a plain-text control protocol on a loopback TCP port: one newline-terminated command per connection (`start [label]`, `stop`, `status`, `reload` (re-read `agent.toml` and apply it, even mid-recording), `live [after_ts]` (CPU/RAM/GPU/temps/FPS for the overlay; also what keeps the sampler running with no session active. With a timestamp, it waits up to 1.5 s for a sample newer than that, which is how the overlay and the UI's live view update together), `tail [since_ts]` (the recording session's samples and events not yet written to the database, as one line of JSON; what the UI's live view merges with what's on disk), `save_buffer [label]` (retroactively save the in-memory Flight Recorder ring buffer as a session), `mark [note]` (stamp a manual `bookmark` event into the active session or Flight Recorder buffer), `shutdown`), one line of reply. The port isn't configurable: the OS assigns a free one each time the agent starts, and the agent writes it to `agent.port` next to `agent.toml` (deleted again on clean shutdown). This is what the tray uses, and you can drive it directly for debugging, e.g. from a shell:

```sh
PORT=$(cat "$APPDATA/GhostPerf/agent.port")   # on Linux dev builds: $TMPDIR/GhostPerf, usually /tmp/GhostPerf
echo "status" | timeout 2 bash -c "exec 3<>/dev/tcp/127.0.0.1/$PORT; cat >&3; cat <&3"
```

Only one agent runs at a time: each one takes an exclusive lock on `agent.lock` (same directory) at startup, and a second one prints which port the running agent is on and exits.

## Using the UI

Launch `ghostperf-ui` directly, or click "Open UI" in the tray menu, which brings the window to the front if it's already open; while recording, a newly opened window starts on the recording session. From the command line, `ghostperf-ui --session <id>` opens one session and `ghostperf-ui --live` opens the one recording now (or the list, if nothing is). It reads recordings from the same SQLite database the agent writes to (read-only except for the rename/delete actions below), so it works with the agent stopped entirely. While the agent runs, the top bar also shows its state: **Start recording**, or **● Recording #N** (opens that session) and **Stop recording**.

- **Sessions** lists every recorded session with its start time, duration, label, peak CPU and number of events (hover the count for which kinds), plus search (by label, date, `#id`, or hardware info) and a **Has events** filter. The session being recorded shows its running time in red with a **●**, and its figures update with each sample. Click a row to open it; the **⋯** at the start of each row has Open, Compare…, Rename (in place) and Delete (a dialog asks first).
- **Watching a session live:** opening the session that's recording shows it as it records, about a second behind (the agent writes to disk only every 10 s; the rest comes straight from the agent). The charts follow the last 5 minutes; pan or zoom one to look back, click **Bookmark** to stamp a manual marker at the current instant, and **▶ Jump to live** to follow again. When the recording stops, the view picks up the Event Log entries matched to it and shows the whole session.
- **Session detail** opens with the session's name, when it ran and how long (hover for the machine's OS/CPU/RAM/GPU `host_info`), then a row of headline figures: average and peak CPU, peak memory, disk, network, GPU, average FPS (with worst 1% low on hover when ETW FPS is active), peak temperature, and how many events (stalls, spikes, frametime spikes, throttling, bookmarks, sleep gaps, Event Log entries; hover for the breakdown). Below them, charts of CPU, memory, disk and network; **GPU**, **FPS**, **CPU speed**, **Disk queue**, **Temperature**, **Context switches** and **Page faults** are one click away in the row of toggles above the charts, which the viewer remembers until it's closed (a toggle is greyed out, with the reason on hover, when the session didn't record that figure; see "Temperatures" below). Events are marked on every chart as coloured vertical lines, with a key beside the toggles, and listed in a filterable **Events** table underneath showing each event's wall-clock time, kind, value and formatted detail (including Windows Event Log messages) — click any row to zoom the charts around it and filter the process list to ±10 s. Tick **Per core** on the CPU chart for a line per logical processor, and hover one to see which (CPU 0, CPU 1, … as in Task Manager). Left-drag pans a chart, right-drag box-zooms it (all of them stay in sync); drag across the **Timeline** strip under them to pick a time range, which filters the process list underneath (or click **Use visible chart range**). The **Processes** list captures the busiest processes by CPU, memory and disk I/O (showing the top ten by default; **Show all** for the rest), supports clicking any column header to sort, scrolls horizontally on narrow windows, and shows peak disk I/O plus start→end growth deltas (`Δ Mem`, `Δ Hdl`, `Δ Thr`) to spot leaks; its CPU is a share of the whole machine (the raw per-core value `sysinfo` reports can exceed 100% per process; see `planning/DONE-TODO.md` Phase 1). **Actions** at the top right renames, exports to CSV or JSON (to `exports\session-<id>.csv` or `.json` in the data folder, with **Show in folder** afterwards), or deletes the session.
- **Compare** compares any two sessions side by side with `avg` / `p50` / `p95` / `max` metric distributions, color-coded `B − A` deltas, hardware/OS diff warnings, event/stall counts, and per-process peak shifts matched by executable name across runs.
- **Settings** edits `agent.toml` (sampling, buffering, retention days and optional max database size, stall/spike/frametime/temperature thresholds, Event Log correlation, passive ETW FPS, Flight Recorder ring-buffer mode and global hotkeys), manages Windows startup, and configures and controls the live **In-Game Overlay** (`overlay.toml` — Show/Stop, Move/Lock, opacity, corner, monitor, margin, refresh interval, history sparklines, and toggle hotkey). Saving applies changes live to the running agent, tray hotkeys, and overlay right away, including mid-recording.

### Temperatures

GhostPerf records temperatures without shipping or loading any kernel driver:
- **GPU temperature**, for each graphics card, the same reading Task Manager shows. NVIDIA and AMD cards report it; integrated Intel graphics usually don't.
- **CPU die temperature** (optional pass-through): read automatically when [HWiNFO64](https://www.hwinfo.com/) (with Shared Memory Support enabled) or [LibreHardwareMonitor](https://github.com/LibreHardwareMonitor/LibreHardwareMonitor) / OpenHardwareMonitor (WMI) is running alongside GhostPerf.
- **ACPI thermal zones** ("Board"): a motherboard or chassis sensor, never the CPU itself. Many desktop motherboards report a fixed placeholder here instead of a real temperature (27.85 °C is a common one). The detail view points out a sensor that never changed during a recording.
- **CPU speed and throttling**: the effective clock and how much the CPU is currently allowed to run (100% when nothing holds it back). A CPU slowing itself down under load is how a heat or power problem shows up, even without a CPU temperature sensor. Windows doesn't say whether heat or power is the cause.

Two kinds of thermal event are marked on the charts: `temp_spike` marks a CPU, GPU, or board sensor reaching its configured threshold in Settings (90 °C, 85 °C, and 80 °C by default), once per crossing with hysteresis; `cpu_throttle` marks the CPU starting to be limited.

## Using the overlay

Tick "Show Overlay" in the tray menu or click **Show Overlay** in UI Settings (unticking / **Stop Overlay** closes it cleanly). It shows live CPU, RAM, GPU, and (when passive ETW FPS tracking is active) FPS, each as a bar that turns amber from 70% and red from 90% with optional history sparklines underneath, plus CPU/GPU temperatures beside their rows and the board temperature at the bottom (`—` or hidden where the machine has none; see "Temperatures" above), in a small rounded panel: a click-through, always-on-top window with no border, taskbar button or Alt-Tab entry, so it never steals input or focus from whatever's running underneath it — including a game. It stays on top of borderless/windowed-fullscreen games, including ones whose own window is always-on-top; it can't draw over a game in *exclusive* fullscreen, so switch the game to borderless fullscreen to see it. It updates as the agent takes each sample, at the same moment as the UI's live view. It doesn't need a recording session running: it asks the agent's `live` command directly, which makes the sampler tick on its own while anything is actually asking for live numbers, and goes back to idle a few seconds after you stop.

Once it's running, the configured global hotkey (`Ctrl+Alt+O` by default) shows/hides it instantly without relaunching — handy for toggling it off for a screenshot or a menu, then back on. Position (corner, monitor, margin), opacity, refresh rate, sparklines, and hotkey all live in `overlay.toml` next to `agent.toml` and can be edited live in UI **Settings** (changes apply immediately over `overlay.port`).

To put it somewhere else, tick "Move Overlay" in the tray menu or click **Move Overlay** in Settings. It gets an orange outline and can be dragged with the mouse; untick / click **Lock Overlay Position** to lock it there, click-through again. The spot is saved to `overlay.toml` as `position = [x, y]` and used on every start instead of the corner; click **Reset saved position** in Settings (or delete that line) to snap back to the corner.

Targeting a monitor other than the first one, and drawing over genuine exclusive-fullscreen games (rather than the borderless/windowed-fullscreen most games default to today) are both best-effort. Passive ETW FPS (`Microsoft-Windows-DXGI` Present events, zero DLL injection) requires membership in Windows' `Performance Log Users` group or running elevated, and stays cleanly dormant otherwise.

## Testing

```sh
cargo test --workspace
```

Every phase so far has end-to-end-smoke-tested the agent (and, from Phase 3, the tray supervising it) against a real control-channel session, not just unit tests — see the "Smoke-tested..." notes under each phase in `TODO.md` for exactly what was exercised and on which platform.
