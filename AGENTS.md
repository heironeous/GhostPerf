# AGENTS.md

Developer and AI coding agent guide for working in this repository. *(If you're just looking to download and use GhostPerf on Windows, see [`README.md`](README.md) instead.)*

## Read this first

1. **`TODO.md` is the single source of truth for project status.** It has the architecture, the completed/open improvement milestones, and remaining manual verification checks. Earlier completed phases' detailed history — per-phase notes on what was verified vs. what still needed a real Windows run — lives in [`planning/DONE-TODO.md`](planning/DONE-TODO.md) (see "Documentation conventions" below for when that move happens). Read both files, not just the checkboxes, before starting anything. The prose under each phase documents gotchas that will bite you again if you don't know about them.
2. Much of this repo was initially developed in a **Debian Linux container with no real Windows machine available**, even though Windows is the only shipping target. That constraint shaped a lot of the architecture and workflow below — most importantly, every Windows-only module has a second, real (not stubbed-out) implementation that runs on Linux purely so the code builds and its surrounding logic is testable off Windows. Check the environment you're actually in — if you do have a real Windows machine this time, prefer testing there directly with `./build.ps1 -Test` and skip the cross-compile workarounds below.

## Environment setup (fresh Linux container)

None of this is needed if you're on an actual Windows machine — just use `./build.ps1`.

**Rust targets**, so Windows-only code can be compile-checked without a Windows machine:

```sh
rustup target add x86_64-pc-windows-msvc   # for completeness; see note below
rustup target add x86_64-pc-windows-gnu    # the one that actually works here
```

**mingw-w64, to cross-compile the `gnu` target** (needed because `storage` depends on `rusqlite` with the `bundled` feature, which compiles a C file — `cargo check` alone isn't enough, you need a real cross C compiler):

```sh
apt-get update && apt-get install -y gcc-mingw-w64-x86-64
```

**GTK/X11/D-Bus dev packages, to build `crates/tray` at all on Linux** (`tray-icon` + `tao` pull in a GTK3 backend on Linux):

```sh
apt-get install -y pkg-config libdbus-1-dev libgtk-3-dev libxdo-dev libayatana-appindicator3-dev
```

**Xvfb + dbus-x11, only if you need to actually run (not just build) the tray binary** for a smoke test:

```sh
apt-get install -y xvfb dbus-x11
```

**To actually run (not just build) `crates/ui`**, on top of the above: `eframe`'s default renderer is `wgpu`, which needs a real adapter even on a headless box — a software Vulkan ICD is enough, and `winit` separately needs `libxkbcommon-x11` to create an X11 event loop at all:

```sh
apt-get install -y mesa-vulkan-drivers libxkbcommon-x11-0
```

Without `mesa-vulkan-drivers`, `eframe::run_native` fails to find an adapter; without `libxkbcommon-x11-0`, it panics on startup (`Library libxkbcommon-x11.so could not be loaded`) — the panic hook logs this to `ui.log` same as any other panic, which is how it was first diagnosed here. Driving/verifying the UI beyond "it launches" (clicking, dragging, typing) additionally needs `xdotool` (input) and `imagemagick`'s `import` (screenshots of the Xvfb window, since there's nothing else to look at it with) — see the next section.

**NSIS, to build (not just syntax-check) the installer** (`installer/ghostperf.nsi`, Phase 5) — `makensis` itself is a native Linux binary, it just produces a Windows-only `.exe`:

```sh
apt-get install -y nsis
```

## Verifying Windows-only code without a Windows machine

This is the single most important workflow in this repo. Don't skip it for anything touching `#[cfg(target_os = "windows")]` code, a `windows_impl.rs`, or a `build.rs` that embeds resources.

**Use the `gnu` target, not `msvc`.** `cargo check --target x86_64-pc-windows-msvc` fails in this container — not because of your code, but because `rusqlite`'s bundled SQLite needs a C compiler for that target and there's no MSVC `lib.exe`/linker available. `x86_64-pc-windows-gnu` works because mingw provides a real, complete cross C toolchain:

```sh
CC_x86_64_pc_windows_gnu=x86_64-w64-mingw32-gcc cargo check --workspace --target x86_64-pc-windows-gnu --tests
```

Run this after touching any Windows-only code. It has repeatedly caught real bugs before ever reaching a Windows machine — wrong struct field paths, wrong argument types (`Option<u32>` vs. a bare integer, a `WIN32_ERROR` return instead of a `Result`), etc. A thing that "looks right" by eye in `windows`-crate code is not the same as a thing that compiles; always check.

**When writing new code against the `windows` crate, don't guess the API from memory or docs alone.** Spin up a disposable scratch crate, add just the `windows` features you need, and iterate there with `cargo check --target x86_64-pc-windows-gnu` until it compiles — *then* port the verified code into the real crate:

```sh
mkdir -p /tmp/scratch && cd /tmp/scratch && cargo init -q
cargo add windows --features "Win32_System_Whatever,Win32_Foundation"
# write a minimal snippet exercising the exact calls you need, then:
CC_x86_64_pc_windows_gnu=x86_64-w64-mingw32-gcc cargo check --target x86_64-pc-windows-gnu
```

This is how the PDH counters (Phase 2), the registry autostart (Phase 3, later moved to `crates/agent_config`), and the Event Log correlation (Phase 2) were all written and verified — each one got this scratch-crate treatment before being ported into the workspace.

**Even after this, "compiles" is not "works."** Every phase's TODO.md entry says explicitly which Windows-only code is still unverified by an actual run, and every phase so far has needed a handful of real fixes on first contact with real Windows (see the "Fixes from first Windows run" sections in `TODO.md`). Expect the same for whatever you add. If you get access to a real Windows machine, build with `./build.ps1 -Test`, actually exercise the feature, and record what broke and what you fixed in TODO.md the same way previous phases did (see "Documentation conventions" below) — that record is what lets the next session (possibly back in a Linux-only container) know what's actually trustworthy.

## Verifying the installer/packaging without a Windows machine

`cargo check --target x86_64-pc-windows-gnu` (above) only proves the code compiles; it doesn't link, and it definitely doesn't produce something `installer/ghostperf.nsi` can embed. Go one step further for Phase 5 work: a real cross-compiled **release** build, which does link, with mingw providing both the C compiler (for `rusqlite`'s bundled SQLite) and the resource compiler (for `winresource`'s icon/version embedding in each `build.rs`):

```sh
CC_x86_64_pc_windows_gnu=x86_64-w64-mingw32-gcc cargo build --workspace --release --target x86_64-pc-windows-gnu
```

This produces real `target/x86_64-pc-windows-gnu/release/ghostperf-{agent,tray,ui,overlay}.exe` — genuine PE executables (confirm with the `MZ`/`PE\0\0` header check, or `objdump -p` for the subsystem/resource directory) that just can't be *run* here. Two things this unlocks:

- **Building the installer for real**, not just checking the `.nsi` syntax: `makensis` needs the exes to exist at compile time (`File` embeds them), so point it at a `target/release/` that actually has them — e.g. `cp target/x86_64-pc-windows-gnu/release/*.exe target/release/` first, matching the layout `build.ps1 -Package` expects on a real Windows build. Then `makensis -INPUTCHARSET UTF8 -DPRODUCT_VERSION=x.y.z installer/ghostperf.nsi` (note: `-`, not `/`, on this Linux build of NSIS; both work on Windows. `INPUTCHARSET UTF8` matches what `build.ps1` passes: the script is UTF-8, and without it any non-ASCII string is mis-decoded) produces a real `GhostPerf-Setup-x.y.z.exe`, checkable the same way as the other exes. This is strictly more verification than a syntax check — a script with a wrong path or a missing file fails here exactly like it would on Windows.
- **Exercising agent-only features against the real binary** instead of only `cargo test`: copy `ghostperf-agent` somewhere and run it directly (`APPDATA=/tmp/scratch ./ghostperf-agent`) to smoke-test things like portable-mode detection (create a `data` folder next to the copied exe first) or crash recovery (`kill -9` it mid-session, restart, check the log and the DB) against the actual release artifact, not just the logic in isolation.

`build.ps1 -Package` itself can't be run here at all — there's no PowerShell in this container, and installing one isn't something to do without asking (it reaches outside the repo). Review `.ps1` changes carefully by eye instead, the same way `build.ps1` itself was reviewed before its first real Windows run found a real bug in it (see TODO.md Phase 1) — this script already has a scar for exactly the kind of mistake eyeballing can still catch (PowerShell's array-unwrapping-a-single-result gotcha) and likely has others nothing here will reveal.

## Smoke-testing the tray on headless Linux

The tray has no visible window on its own — just a tray icon via `tray-icon`/`tao`'s GTK backend, which needs an X display and a D-Bus session bus to initialize at all, even though a real tray icon won't actually render without a status-notifier host (no desktop environment here). Set up a disposable display + bus and run it:

```sh
Xvfb :98 -screen 0 1280x1024x24 &
eval "$(DISPLAY=:98 dbus-launch --sh-syntax)"
DISPLAY=:98 DBUS_SESSION_BUS_ADDRESS="$DBUS_SESSION_BUS_ADDRESS" APPDATA=/tmp/scratch-appdata \
    ./target/debug/ghostperf-tray
```

This is enough to exercise supervision, the control-channel client, and the autostart file logic for real (confirm via `ps aux` for the spawned agent process, and by talking to the control port directly as in the README). It does *not* exercise actual icon rendering or real mouse clicks on the menu — that still needs a real desktop or a real Windows machine.

Two gotchas hit while doing this, now fixed but worth knowing if you're debugging something similar:
- **`pkill -f <pattern>` can match its own argv** and kill something unintended (including, confusingly, itself) if `<pattern>` appears in the `pkill` invocation's own command line. Use `pkill -x <exact-process-name>` instead when cleaning up test processes.
- **`sysinfo`'s process scan includes zombies** (dead, unreaped processes) on Linux. Any "is process X still running" check needs to filter `ProcessStatus::Zombie` out, or a crashed-and-not-yet-reaped child looks alive forever. See `crates/tray/src/supervisor.rs` for the fix and why it mattered (it broke crash-relaunch entirely until found).
- **`tao`'s `ControlFlow::WaitUntil`/`Poll` didn't reliably wake the event loop** in this headless, no-window-manager setup — only `Event::UserEvent` pushed in from a background thread via `EventLoopProxy` did. See `crates/tray/src/main.rs`. Don't revert to a `WaitUntil`-based poll loop without testing it on a real desktop/Windows first.

## Smoke-testing the UI on headless Linux

Unlike the tray, `ghostperf-ui` has a real window, so a screenshot tool and a way to drive input are worth having (neither is needed to just build/run it — only to verify what's actually on screen):

```sh
apt-get install -y imagemagick xdotool
```

```sh
Xvfb :97 -screen 0 1280x1024x24 &
eval "$(DISPLAY=:97 dbus-launch --sh-syntax)"
mkdir -p /tmp/xdgrt && chmod 700 /tmp/xdgrt   # silences a winit warning, harmless either way
XDG_RUNTIME_DIR=/tmp/xdgrt DISPLAY=:97 DBUS_SESSION_BUS_ADDRESS="$DBUS_SESSION_BUS_ADDRESS" APPDATA=/tmp/scratch-appdata \
    ./target/debug/ghostperf-ui &
WIN=$(DISPLAY=:97 xdotool search --name "GhostPerf" | head -1)
DISPLAY=:97 xdotool mousemove --window "$WIN" <x> <y> click 1   # drive it like a user would
DISPLAY=:97 import -window "$WIN" /tmp/shot.png                  # then look
```

Two things that aren't bugs, just this environment:
- **`xdotool type`/`key` need the window focused first**, and there's no window manager here to do that on click — `xdotool windowfocus "$WIN"` before typing. `windowactivate` logs a harmless `_NET_ACTIVE_WINDOW` warning and can be skipped.
- **A single `xdotool mousedown`/`mousemove`/`mouseup` without intermediate steps can collapse a drag to one point** (egui_plot's `dragged()` reads the pointer position once per rendered frame, and X can coalesce a fast synthetic drag into too few frames to see it move) — loop a few `xdotool mousemove --sync` calls with short sleeps between down and up when testing a drag gesture (e.g. the detail view's brush-select).

## Smoke-testing the overlay on headless Linux

Same setup as the UI's section just above (`mesa-vulkan-drivers`, `libxkbcommon-x11-0`, a running agent, `Xvfb`) — `ghostperf-overlay` is `eframe`/`egui` too. Two things specific to this one:

- **Transparency needs a real compositor to actually blend, which this headless setup (`Xvfb`, no window manager at all) doesn't have.** A screenshot of the real window is empty even though it's genuinely rendering (confirmed by temporarily flipping `with_transparent(true)` to `false` in `app.rs::viewport`, rebuilding, and screenshotting again — the CPU/RAM/GPU text showed up fine). Don't read "empty screenshot" here as "broken"; it just can't confirm or rule out the real (opaque-capable) case either way. Revert the flip before committing anything — it was a one-line diagnostic, not a real change.
- **The global hotkey can be tested for real, not just by calling Rust functions**, and doesn't need the window focused — `global_hotkey`'s X11 backend uses `XGrabKey`, which fires regardless:
  ```sh
  DISPLAY=:97 xdotool key --clearmodifiers ctrl+alt+o
  tail -f "$APPDATA/GhostPerf/logs/overlay.log"   # "hotkey toggled overlay hidden/visible"
  ```
- Window position is checkable for real too: `xdotool getwindowgeometry "$WIN"` against the monitor size Xvfb was started with and `OverlayConfig`'s `corner`/`margin_px` — this is what first confirmed `app.rs::corner_position`'s math against a real X server, not just its unit tests.

## Smoke-testing the UI on Windows

On a real Windows machine that's also someone's working desktop (as for Phase 7), don't move the real mouse or raise windows over their work. What works and what doesn't, from that session:

- **Capture with `PrintWindow(hwnd, hdc, 3)`** (`PW_CLIENTONLY | PW_RENDERFULLCONTENT`; the second flag is what captures a DirectX-rendered window instead of a black box). It captures the window's own content even when other windows cover it. A screen copy (`Graphics.CopyFromScreen`) captures whatever is on top instead, and `SetForegroundWindow` from a background process is refused, so the window can't be reliably raised first.
- **Input posted as window messages doesn't reach egui.** On the first posted `WM_MOUSEMOVE`, winit calls `TrackMouseEvent`. The real cursor isn't over the window, so Windows sends `WM_MOUSELEAVE` straight away and egui forgets the pointer before the click arrives. Posting move, down and up in one burst didn't help either.
- **So open the view you need from the command line and drive the agent directly:** `ghostperf-ui --session <id>` or `--live` (Phase 7), with `start`/`stop` sent to the agent's control port. To see below the fold, make the window taller than the page with `SetWindowPos(hwnd, 0, 0, 0, w, h, SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOMOVE)`, which resizes it without raising it. The window can be taller than the screen.
- **Use a scratch `APPDATA`** for test agents (`$env:APPDATA = <scratch dir>` before `Start-Process`), so an installed GhostPerf's own agent and tray keep running untouched. To keep a long test recording alive while rebuilding, run a copy of `ghostperf-agent.exe` from outside `target\`.
- **`cargo test -p ui` doesn't rebuild `target\debug\ghostperf-ui.exe`**, only the test binary. Run `cargo build` before launching, or you're looking at the previous build.

Anything that needs real clicks or drags is then left as "not verified" in `TODO.md` for a run where someone can drive it by hand.

## Observing the windowless binaries (logs)

On Windows all four binaries (`agent`, `tray`, `ui`, and `overlay`) are GUI-subsystem binaries (`#![cfg_attr(windows, windows_subsystem = "windows")]`), so none of them open or print to a console. Their output goes to `%APPDATA%\GhostPerf\logs\{agent,tray,ui,overlay}.log` (`$TMPDIR/GhostPerf/logs` on Linux, or `./data/logs` in portable mode), with runtime rotation to `.log.1` once a file passes 5 MiB. Read those after a smoke test instead of watching a terminal. Two consequences when testing on Windows:
- **PowerShell doesn't wait for a GUI binary.** `.\ghostperf-agent.exe` returns immediately and `$LASTEXITCODE` is meaningless. Use `Start-Process … -PassThru -Wait` and `.ExitCode`, or pipe the output (`& .\ghostperf-agent.exe | Out-Null`), which makes PowerShell wait.
- **Log lines are also copied to stderr**, which is discarded when there's no console but shows up when stderr is redirected. So `Start-Process … -RedirectStandardError <file>`, a pipe, or any Linux run still shows everything live.

Use the `log` macros (`log::info!`, `log::warn!`, `log::error!`), never `println!`/`eprintln!`, in non-test code in these binaries, or the output is lost on Windows. Errors that end the process go through `main`'s `log::error!("fatal: …")` and `exit(1)`, not a `Result` returned from `main`, for the same reason.

## Code conventions

These are patterns established consistently across the codebase — follow them for consistency rather than inventing a new approach each time.

- **Platform split**: a `mod.rs` re-exports either a `windows_impl` (under `#[cfg(target_os = "windows")]`) or a Linux/generic stand-in (`linux_impl.rs`/`generic_impl.rs`), both exposing the same function signatures. See `crates/agent/src/platform/`, `crates/agent/src/eventlog/`, `crates/agent/src/fps/`, and `crates/agent_config/src/autostart/` for examples of this shape.
- **Pure logic gets pulled out for testability**: anything parseable/formattable that a Windows-only module needs (date math, XML field extraction, registry-value string formatting) lives in its own always-compiled `format.rs`, imported by `windows_impl.rs`. This is what lets code that will only ever *run* on Windows still get real unit test coverage in this Linux container. When the pure half isn't used by anything on the current platform, it gets `#![allow(dead_code)]` with a one-line comment explaining why, rather than being `#[cfg]`'d away (which would also hide it from tests).
- **New Cargo dependencies**: use `cargo add`, not hand-edited `Cargo.toml` entries, so version/feature resolution is correct. Windows-only dependencies go under `[target.'cfg(windows)'.dependencies]` (see `crates/agent/Cargo.toml`, `crates/tray/Cargo.toml`).
- **Comments explain WHY, not WHAT** — a hidden constraint, a prior incident, a platform quirk, a reason an alternative was rejected. No comment restates what a well-named function already says.
- **`cargo fmt`** before calling anything done. No custom `rustfmt.toml`; defaults.
- **Don't duplicate config/state across crates.** When a second binary needed to read the agent's config (the tray needing what was then `control_port`; it now reads the `agent.port` runtime file through the same crate), the fix was extracting a shared `agent_config` lib crate (Phase 3), not re-parsing `agent.toml` independently.

## Documentation conventions

- `TODO.md` is updated as part of landing a phase, not as an afterthought: check off each bullet with a one-line pointer to the file/test that implements it, then a short paragraph of what was and wasn't verified and how (unit tests run, smoke test performed and on what platform, what's still only compile-checked).
- After a real run on hardware that wasn't available during initial implementation (so far: a real Windows machine), add a dated "Fixes from first Windows run" (or similarly named) subsection under that phase, one bullet per bug: **what broke**, the root cause, the fix, and the file(s)/regression test. This is the mechanism that lets a future session — possibly back in a Linux-only container — know which parts of a "done" phase are actually proven vs. still just plausible-looking code.
- **Archiving done items into `planning/DONE-TODO.md` happens when starting the next phase, not continuously.** A phase stays in `TODO.md` in full — checkboxes, verification notes, Windows-run fixes and all — for as long as it's the most recently landed one; that's where a reviewer or the next session expects to find it. Only when you pick up a *new* phase (or come back to add one) do you cut the previous, fully-checked-off phase(s) out of `TODO.md` and paste them into `planning/DONE-TODO.md` verbatim, leaving a short pointer behind. Checking off an individual bullet mid-phase is not a trigger for this move — a phase isn't "done" until every bullet in it is, or the remaining open ones have been deliberately left open and called out (for example, Phase 5's code signing and Phase 6's FPS counter stayed in `TODO.md` as open items until they were later completed in P4).
- Keep `README.md` user/contributor-facing (what this is, how to build/run/test) and this file (`AGENTS.md`) agent/workflow-facing (how to actually get work done in this specific environment). `TODO.md` owns current status and open work; `planning/DONE-TODO.md` owns the archived history of finished phases. Don't let the same information drift out of sync across all four — update the one it actually belongs in and cross-reference.
