# GhostPerf

**Catch the random freezes, game stutters, overheating, and memory leaks that vanish the moment you open Task Manager.**

GhostPerf is a lightweight Windows app that runs quietly in the background and records what your PC is actually doing. When your computer hiccups, slows down, or drops frames, you can open GhostPerf to see *exactly* what happened at that second — which app spiked, whether your CPU or GPU got too hot, or whether Windows logged a hidden error in the background.

![GhostPerf session viewer showing summary cards, synced CPU, memory, disk and network charts with timestamps and event markers, interactive timeline strip, filterable Events table, and sortable Processes table](docs/screenshot-session-detail.png)

## Why GhostPerf?

- **Built for "ghost" problems:** Runs with almost no overhead so you can leave it recording — or turn on **Flight Recorder** mode to keep a rolling instant replay of the last few minutes in memory.
- **No guessing:** Automatically marks freezes, CPU/memory spikes, overheating, CPU throttling, frametime hitches, and Windows Event Log errors right on your charts.
- **Easy-to-read viewer:** Zoom into any moment, click an event to jump straight to it, see which apps were busiest (or leaking memory), and compare two recordings side by side.
- **Optional in-game overlay:** A small, click-through live readout of CPU, RAM, GPU, temperatures, and FPS with mini trend graphs (sparklines) that never steals your mouse or keyboard focus.
- **Safe and private:** Everything stays 100% on your computer. No account, no cloud uploads, no kernel drivers, and no injecting code into games.

---

## Quick Start (Windows)

Download the latest release from the **Releases** page on GitHub. Choose whichever version fits how you like to install apps:

### Option 1: Standard Installer (Recommended)
Download and run **`GhostPerf-Setup-<version>.exe`**.
- **No administrator password required** — installs just for your Windows user account (in `%LocalAppData%\Programs\GhostPerf`).
- Adds **GhostPerf** and **GhostPerf Session Viewer** to your Start Menu.
- Sets GhostPerf to start automatically when Windows starts (you can turn this off anytime from the tray icon or Settings).
- Uninstalling removes the app cleanly while **keeping your saved recordings** in `%APPDATA%\GhostPerf` so you don't lose your data by accident.

### Option 2: Portable Version (No Install)
Download **`GhostPerf-portable-<version>.zip`**, unzip it anywhere (including a USB drive), and double-click **`GhostPerf.exe`**.
- Because the unzipped folder contains a `data` folder, GhostPerf automatically stores all settings, recordings, and logs right inside that `data` folder.
- Leaves nothing behind in Windows settings or startup. You can move the whole folder to another drive or PC and keep all your recordings.
- *(Want to switch a portable copy back to normal installed-style storage later? Just delete its `data` folder.)*

### First Run
When you start GhostPerf, it runs quietly in your **Windows system tray** (the small icon area near the bottom-right clock; click the `^` arrow if Windows hides new icons).
- On your first run, Windows shows a one-time **"GhostPerf is running"** notification so you know it started.
- **Double-click** the ghost icon to open the **Session Viewer** window.
- **Right-click** the ghost icon to start/stop recordings, turn on the overlay, or quit.

> **Icon guide:** An **indigo ghost** means GhostPerf is idle (or watching quietly in Flight Recorder mode). A **red dot** on the ghost means a recording is in progress. Hover your mouse over the icon to see the current status and recording duration.

---

## Everyday Guide

### System Tray Menu & Keyboard Shortcuts

Right-click the GhostPerf ghost icon in your system tray for quick controls:

| Menu item | What it does |
|---|---|
| **Start recording** / **Stop recording** | Starts or stops saving a performance recording. |
| **Add Bookmark** | Drops a manual marker at the exact second you felt a stutter or freeze (enabled while recording or in Flight Recorder mode). |
| **Save Flight Recorder Buffer** | Saves the last few minutes from memory and keeps recording for ~10 s of aftermath context; pressing it again within the Flight Recorder window merges into the same session (enabled when Flight Recorder is on and you aren't already manually recording). |
| **Open UI** | Opens the Session Viewer window (or brings it to the front). Same as double-clicking the tray icon. |
| **Show Overlay** | Turns the live in-game readout on or off. |
| **Move Overlay** | Lets you drag the overlay anywhere on screen; click again to lock it back in place. |
| **Start with Windows** | Starts GhostPerf automatically when you sign in (hidden in Portable mode). |
| **Quit** | Safely stops any active recording, closes the overlay, and exits GhostPerf completely. |

**Default keyboard shortcuts** (work anywhere, even inside a game, and can be changed in **Settings**):
- **`Ctrl + Alt + O`** — Show or hide the in-game overlay instantly.
- **`Ctrl + Alt + S`** — Save the Flight Recorder buffer right now.
- **`Ctrl + Alt + B`** — Drop a manual bookmark right now.

---

### Two Ways to Record

1. **Manual Recording** — Great when you're testing a specific game, app, or workflow.
   - Click **Start recording** in the tray menu or the top bar of the GhostPerf window.
   - Do whatever usually causes the problem.
   - Click **Stop recording** when you're done. GhostPerf automatically attaches any Windows warnings or errors that happened during that window.
2. **Flight Recorder Mode (Instant Replay for Stutters)** — Great for problems that happen randomly when you weren't expecting them.
   - Turn on **Flight Recorder** in the **Settings** tab (keeps the last **5 minutes** by default, adjustable up to 60 minutes).
   - GhostPerf keeps recent data in memory (RAM) with **zero disk writes** while you use your PC normally.
   - When something stutters, press **`Ctrl + Alt + S`** (or click **Save Flight Recorder Buffer** in the tray, or **Save Flight Recorder** in the Session Viewer top bar) to save those last few minutes as a regular recording and **keep recording for 10 seconds** afterwards (configurable in Settings) so you also capture what happens right after the issue.
   - Pressing save again in succession — either while the post-trigger capture is still running or anytime within the configured Flight Recorder time limit — **merges** into the same continuous session (dropping a bookmark for each press and extending the post-trigger window) instead of creating duplicate overlapping recordings.
   - You can also let GhostPerf **auto-save** the buffer whenever a severe freeze happens (default: freezes of 500 ms or longer).

---

### Reading Your Recordings (The Session Viewer)

Open the Session Viewer by double-clicking the tray icon, clicking **Open UI**, or opening **GhostPerf Session Viewer** from the Start Menu. You can also browse past recordings even if the background collector is stopped.

#### 1. Sessions List
- Shows every saved recording with its date, length, label, peak CPU usage, and how many notable events occurred (hover over the event count for a quick breakdown).
- Use the **search box** to find sessions by name, date, `#id`, or PC hardware, or click **Has events** to show only sessions where something went wrong.
- Click any row to open it, or click **`⋯`** at the start of a row to **Open**, **Compare…**, **Rename**, or **Delete** it.

#### 2. Watching Live
- If you open a recording while it's still running (or click **Start recording** inside the app), the charts update live about once a second and follow the last 5 minutes.
- Click **Bookmark** anytime to mark a moment you want to check later.
- Drag or zoom a chart to look back, then click **▶ Jump to live** to snap back to real time.
- When you stop recording, GhostPerf automatically pulls in any matching Windows Event Log entries and zooms out to show the full session.

#### 3. Session Detail View
- **Top summary cards:** At-a-glance averages and peaks for CPU, Memory, Disk, Network, GPU, Average FPS (hover for worst 1% low), Peak Temperature, and total Events. Hover over the session date/duration line at the top to see the PC's hardware info (Windows version, CPU, RAM, and graphics card).
- **Synced charts:** CPU, Memory, Disk, and Network are shown by default. Click the toggle buttons above the charts to show or hide **GPU**, **FPS**, **CPU speed**, **Disk queue**, **Temperature**, **Context switches**, and **Page faults** (greyed-out buttons explain on hover why that data wasn't available).
  - **Left-drag** on any chart to pan sideways; **right-drag** to zoom into a box. All charts stay lined up together. Click **Reset zoom** to zoom back out.
  - Tick **Per core** on the CPU chart to see each processor core individually (hover a line to see which core it is).
- **Timeline strip:** Drag across the compact strip underneath the charts to highlight a time window — this zooms the charts and filters the **Processes** list to just that window.
- **Events table:** Lists every automatically detected issue and bookmark with the exact clock time and full details (including readable Windows Event Log messages). Use the filter chips to show only certain event types, or **click any event row** to zoom the charts around it (±30 seconds) and filter the Processes list to the exact ±10 seconds around that moment.
- **Processes table:** Shows the busiest apps and background programs by CPU, memory, and disk activity (top 10 by default; click **Show all** for the rest).
  - Click any column header to sort.
  - Watch the **`Δ Mem`** (memory growth), **`Δ Hdl`** (handle growth), and **`Δ Thr`** (thread growth) columns to spot apps that slowly leak resources over time.
  - Click **Use visible chart range** to see only what was running during the section you're currently zoomed into.
- **Actions menu** (top right): **Rename** the session, **Export** to CSV (for spreadsheets) or JSON (complete raw data) saved to the `exports` folder with a **Show in folder** button, or **Delete** the session.

#### Plain-English Guide to Charts & Events

| Term | What it means in plain English |
|---|---|
| **Stall** | Windows was briefly too busy to run a lightweight check on time — a strong sign of a micro-freeze or driver hitch. |
| **CPU / Memory spike** | Processor or RAM usage jumped past your alert threshold (90% by default). |
| **Frametime spike** | A single game frame took much longer than normal to draw (50 ms or more by default, which feels like a visible stutter). |
| **Temperature spike** | A CPU, GPU, or motherboard sensor crossed its warning temperature. |
| **CPU throttling** | Your processor slowed itself down because of heat or power limits. |
| **Bookmark** | A marker you dropped yourself using the button or `Ctrl + Alt + B`. |
| **System sleep** | Your PC went to sleep or hibernated mid-recording (marked separately so it isn't mistaken for a freeze). |
| **Event Log (warning / error / critical)** | A problem Windows itself recorded in the System or Application Event Log while you were recording (such as a graphics driver reset). |
| **Disk queue** | How many read/write requests are waiting in line for your drive. Consistently above ~2 per drive means storage is bottlenecking, even if speed looks low. |
| **Context switches** | How rapidly Windows is juggling tasks between apps and drivers. Huge sudden jumps can point to misbehaving drivers or background contention. |
| **Page faults** | How often apps are requesting or swapping memory pages. Big sustained spikes mean heavy memory churn or running low on RAM. |

---

### Comparing Two Sessions

Click **Compare** in the top bar (or pick **Compare…** from any session's `⋯` menu) to compare two recordings side by side — great for checking whether a driver update, graphics setting, or app change actually helped.
- Shows **average**, **median (p50)**, **95th percentile (p95)**, and **maximum** numbers with color-coded differences (**B − A**).
- Alerts you if the two sessions were recorded on different hardware or Windows versions.
- Compares total events, stalls, and which individual apps used more or less CPU, memory, and disk between the two runs.

---

### Using the In-Game Overlay

Turn the overlay on from the tray menu (**Show Overlay**) or inside **Settings** (**Show Overlay** / **Stop Overlay**).

- Displays a small, semi-transparent panel with live **CPU**, **RAM**, **GPU**, and (when available) **FPS** bars, optional mini history graphs (**sparklines**) underneath, and temperatures on the right.
- Usage bars automatically turn **amber at 70%** and **red at 90%** so you can spot trouble out of the corner of your eye.
- **Click-through & non-intrusive:** Has no taskbar button or Alt-Tab entry and never steals clicks or keyboard focus from your game.
- **Works without recording:** Simply turning the overlay on shows live numbers without writing anything to disk.
- **Hide/show anytime:** Press **`Ctrl + Alt + O`** to toggle it out of the way for screenshots or menus.
- **Move it anywhere:** Click **Move Overlay** in the tray menu or Settings. An orange border appears so you can drag the panel anywhere on your screen; click **Move Overlay** again (or **Lock Overlay Position** in Settings) to lock it back into click-through mode. GhostPerf remembers that exact spot until you click **Reset saved position** in Settings.

> **Game tip:** The overlay appears over **Borderless** and **Windowed Fullscreen** games (the default for most modern games). Windows does not allow overlays to draw over legacy **Exclusive Fullscreen** mode without injecting code into the game — if you don't see the overlay in a game, switch the game's display mode to **Borderless Fullscreen**.

---

### Temperatures & FPS (Safe, Driver-Free Design)

Many monitoring tools install low-level kernel drivers that can conflict with game anti-cheat or cause blue screens. **GhostPerf never installs a kernel driver and never injects DLLs into your games.** Here is how it reads temperatures and FPS safely:

- **GPU Temperature:** Works out of the box on NVIDIA and AMD graphics cards (the same reading Windows Task Manager shows). Most integrated Intel graphics chips do not expose a temperature sensor to Windows.
- **CPU Temperature (optional):** Because Windows doesn't expose CPU core temperatures to normal apps without a kernel driver, GhostPerf automatically reads CPU die temperature if you already have **[HWiNFO64](https://www.hwinfo.com/)** (with *Shared Memory Support* turned on) or **[LibreHardwareMonitor](https://github.com/LibreHardwareMonitor/LibreHardwareMonitor)** / **OpenHardwareMonitor** running alongside it.
- **Motherboard ("Board") Temperature:** Reads standard Windows ACPI thermal zones. Many desktop motherboards report a fixed dummy number (like `27.85 °C`) instead of a real sensor — if a sensor never changes during a session, GhostPerf flags it and leaves it out of your Peak Temperature card.
- **CPU Speed & Throttling:** Always available without extra tools. Even if you don't have a CPU temperature sensor, watching the **CPU speed** chart lets you see if your processor slowed itself down under load due to heat or power limits.
- **FPS & Frametimes:** Uses Windows' built-in passive ETW graphics event stream (similar to PresentMon) — no game hooks or overlays injected. On Windows, reading that system trace requires your Windows account to be in the **`Performance Log Users`** group (or running elevated). If your account doesn't have that permission, GhostPerf simply leaves FPS off and everything else keeps working normally.

---

### Settings & Where Your Files Live

Open the **Settings** tab inside GhostPerf to adjust everything without editing files by hand:
- **Agent & Recording:** Sample speed, buffering, automatic cleanup (delete recordings older than *N* days, plus an optional maximum database size), stall/spike/frametime/temperature thresholds, Windows Event Log correlation, passive FPS tracking, Flight Recorder buffer length & auto-save threshold, and global hotkeys.
- **Startup:** Toggle **Start GhostPerf tray with Windows**.
- **In-Game Overlay:** Start/stop the overlay, move/lock position, opacity slider, screen corner, monitor, edge margin, refresh speed, history sparklines toggle & duration, and toggle hotkey.

All changes apply **immediately** when you click Save — even if a recording is already running.

#### Where GhostPerf stores your files
- **Installed version:** `%APPDATA%\GhostPerf\` (paste that into the File Explorer address bar and press Enter).
- **Portable version:** The `data\` folder right next to `GhostPerf.exe`.

Inside that folder you'll find:
- `ghostperf.db` — Your saved recordings.
- `agent.toml` and `overlay.toml` — Your settings files (plain text, created automatically on first run).
- `exports\` — Any CSV or JSON reports you export.
- `logs\` — Diagnostic log files (`agent.log`, `tray.log`, `ui.log`, `overlay.log`, auto-rotated past 5 MB) — helpful if you ever need to troubleshoot an issue.

---

### Troubleshooting & Common Questions

**I opened GhostPerf, where did the window go?**
Launching `GhostPerf.exe` (or **GhostPerf** from the Start Menu) starts GhostPerf quietly in the **system tray** near the Windows clock (bottom-right). Look for the little ghost icon (you may need to click the `^` overflow arrow) and double-click it to open the main window.

**The in-game overlay doesn't show up inside my game.**
Switch the game's video setting from *Exclusive Fullscreen* to **Borderless** or **Windowed Fullscreen**. Also check that you didn't accidentally hide it with `Ctrl + Alt + O`.

**Why is my "Board" temperature stuck at 27.85 °C (or another constant number)?**
Many desktop motherboards report a placeholder value to Windows' ACPI thermal sensor. GhostPerf automatically detects sensors that never move and excludes them from your headline Peak Temperature.

**Why isn't CPU temperature or FPS showing up?**
- For **CPU temperature**, run HWiNFO64 (with Shared Memory Support enabled) or LibreHardwareMonitor in the background — GhostPerf picks it up automatically.
- For **FPS**, Windows requires `Performance Log Users` group membership (or running elevated) to read passive DXGI frame events. You can add your account via *Computer Management → Local Users and Groups → Groups → Performance Log Users* (or `net localgroup "Performance Log Users" "%USERNAME%" /add` in an Administrator command prompt, then sign out and back in).

**How do I check logs if something goes wrong?**
Open your data folder (`%APPDATA%\GhostPerf\logs\` or `data\logs\` in portable mode) and check `agent.log`, `tray.log`, `ui.log`, or `overlay.log`.

---

## For Developers & Contributors

Windows is the only shipping target. Parts of the project were also developed in a Linux dev container, so Windows-only modules have a Linux/generic stand-in so `cargo build` and `cargo test` work off Windows too. See [`AGENTS.md`](AGENTS.md) for environment setup, cross-compilation checks, and coding conventions, [`TODO.md`](TODO.md) for architecture and verification status, [`planning/DONE-TODO.md`](planning/DONE-TODO.md) for archived phase history, and [`assets/README.md`](assets/README.md) for brand/icon assets.

### Project Layout

One unified native Rust executable (`GhostPerf.exe`) that spawns isolated child processes for each role via hidden CLI flags, sharing one SQLite database and talking over local loopback TCP control channels:

| Crate | Kind | Purpose |
|---|---|---|
| `crates/ghostperf` | **`GhostPerf.exe` (bin)** | Single entry point: dispatches to Tray (default / `--tray`), Agent (`--agent`), Session Viewer (`--ui`), or Overlay (`--overlay`), and embeds Windows icons & version info. |
| `crates/agent` | *(lib)* | Background collector: samples metrics/temps/FPS, detects stalls & spikes, manages Flight Recorder buffer, writes to SQLite, serves `agent.port`. |
| `crates/tray` | *(lib)* | System tray supervisor & controller: launches/restarts the agent (`GhostPerf --agent`), handles tray menu & global hotkeys, toggles UI/overlay and Windows autostart. |
| `crates/ui` | *(lib)* | Native `egui`/`eframe` session viewer, live monitor, side-by-side comparison tool, and live Settings editor. |
| `crates/overlay` | *(lib)* | Click-through, always-on-top `egui`/`eframe` (DirectComposition DX12 on Windows) in-game readout with sparklines and `overlay.port` control server. |
| `crates/storage` | *(lib)* | Shared SQLite schema, migrations, summary cache, and queries. |
| `crates/agent_config` | *(lib)* | Shared `AgentConfig` (`agent.toml`), `OverlayConfig` (`overlay.toml`), `agent.port` / `overlay.port` helpers, OS instance locks & PID files, and Windows autostart. |
| `crates/logging` | *(lib)* | File logging (`logs/<role>.log` with 5 MiB runtime rotation) and panic logging for windowless processes. |

### Building & Testing

Requires a stable Rust toolchain ([rustup.rs](https://rustup.rs)).

**Windows:**
```powershell
./build.ps1              # release build (target\release\)
./build.ps1 -Debug       # debug build (target\debug\)
./build.ps1 -Test        # build and run the full workspace test suite
```

**Linux / macOS (dev builds & tests):**
```sh
cargo build --workspace --release
cargo test --workspace
```
On Linux, building `crates/tray`, `crates/ui`, and `crates/overlay` requires GTK/X11/D-Bus dev packages (and `mesa-vulkan-drivers` to run GPU-rendered windows headlessly) — see [`AGENTS.md`](AGENTS.md) for the exact package list.

### Packaging & Code Signing

```powershell
./build.ps1 -Package
```
Produces in `dist\`:
- `GhostPerf-portable-<version>.zip` — the single release `GhostPerf.exe` plus a `data\` folder containing `README.txt`.
- `GhostPerf-Setup-<version>.exe` — per-user NSIS installer (`installer/ghostperf.nsi`), built when [NSIS](https://nsis.sourceforge.io/) (`makensis`) is on `PATH` or in its default install folder (`winget install NSIS.NSIS`); skipped with a warning otherwise. Upgrading over a pre-1.0 four-exe install cleanly removes the old executables.

Optional Authenticode signing (`signtool.exe`, SHA-256 + RFC 3161 timestamp) can be enabled via `-CertPath` / `-CertPassword` / `-CertThumbprint` / `-TimestampUrl` (or `SIGNTOOL_CERT_PFX`, `SIGNTOOL_CERT_PASSWORD`, `SIGNTOOL_CERT_SHA1`, `SIGNTOOL_TIMESTAMP_URL` environment variables).

### Automated Releases (CI)

[`.github/workflows/release.yml`](.github/workflows/release.yml) runs on GitHub's Windows runners:
- **Push to `main`:** checks `cargo fmt`, runs `./build.ps1 -Test -Package`, tags `vX.Y.Z`, and publishes a GitHub Release with both the installer and portable ZIP. Doc-only pushes (`**/*.md`, `docs/**`, `LICENSE*`) are skipped.
- **Pull request to `main`:** runs the same build, test, and package checks and uploads packages as workflow artifacts without creating a release.
- **Manual dispatch:** *Actions → Build & Release → Run workflow* lets you pick `auto`, `patch`, `minor`, or `major` bump.
- **Optional CI signing:** Configure `CODE_SIGN_PFX_BASE64`, `CODE_SIGN_PFX_PASSWORD`, and (optionally) `CODE_SIGN_TIMESTAMP_URL` as repository secrets.

Semantic version bumps are computed from commit messages since the last tag (`.github/scripts/next-version.ps1`):
- **Major:** `#major`, `BREAKING CHANGE:`, or `type!:` (e.g. `feat!: …`)
- **Minor:** `#minor` or `feat:` / `feat(scope):`
- **Patch:** everything else (default). `Cargo.toml`'s workspace version acts as a floor.

### CLI & Control Channel Reference

- **Role flags on `GhostPerf.exe`:**
  - `GhostPerf.exe` (or `--tray`) — starts the system tray (and automatically launches the background agent).
  - `GhostPerf.exe --agent` — runs the background collector directly.
  - `GhostPerf.exe --ui` — opens the Session Viewer; accepts `--session <id>` or `--live` (which also work directly as `GhostPerf.exe --session <id>` / `GhostPerf.exe --live`).
  - `GhostPerf.exe --overlay` — launches the in-game overlay.
- **Single-instance locks:** `agent.lock`, `tray.lock`, `ui.lock` (paired with `ui.pid` for focusing an already-open window), and `overlay.lock` in the data folder prevent duplicate role instances.
- **Agent control port (`agent.port`):** OS-assigned loopback TCP port accepting one newline-terminated command per connection: `start [label]`, `stop`, `status`, `reload`, `live [after_ts]`, `tail [since_ts]`, `save_buffer [label]`, `mark [note]`, `shutdown`.
- **Overlay control port (`overlay.port`):** OS-assigned loopback TCP port accepting `status`, `edit on`, `edit off`, `reload`, `shutdown`.

Example quick check from a shell:
```sh
PORT=$(cat "$APPDATA/GhostPerf/agent.port")   # on Linux dev builds: $TMPDIR/GhostPerf
echo "status" | timeout 2 bash -c "exec 3<>/dev/tcp/127.0.0.1/$PORT; cat >&3; cat <&3"
```
