# GhostPerf Brand Assets

This folder holds all of GhostPerf's icons and logos.

**The idea behind the logo:** a friendly little ghost (for the intermittent "ghost" PC problems the app catches) whose tail turns into a bar chart — with the tallest, mint-green bar representing the spike it caught.

## App Icons

GhostPerf ships as a single **`GhostPerf.exe`** that embeds three icon resources so the app, tray recording indicator, and Session Viewer window remain distinct at a glance (even at tiny taskbar sizes):

| Where it's used | Icon file | Resource ID | Appearance |
|---|---|---|---|
| **Main App, Installer & Tray (idle)** | `icon/ghostperf.ico` | `1` (index 0) | Indigo ghost, no badge. Used in File Explorer, the installer, Start Menu, and the idle system tray icon. |
| **System Tray (while recording)** | `icon/ghostperf-recording.ico` | `2` (index 1) | Indigo ghost with a red recording dot. |
| **Session Viewer window & shortcut** | `icon/ghostperf-ui.ico` | `3` (index 2) | Violet ghost with an amber magnifying glass badge (shown in the viewer's title bar, taskbar, Alt-Tab, and Start Menu shortcut). |
| **Background Agent artwork** *(legacy / brand set)* | `icon/ghostperf-agent.ico` | — | Slate gray ghost with a mint gear badge (kept in the brand asset set from the pre-1.0 multi-exe layout). |

## Logos & Other Files

| Files | What they're for |
|---|---|
| `logo/ghostperf-logo-dark.{svg,png}` | Full icon + "GhostPerf" wordmark for **dark backgrounds**. |
| `logo/ghostperf-logo-light.{svg,png}` | Full icon + "GhostPerf" wordmark for **light backgrounds**. |
| `icon/png/<name>-<size>.png` | Individual PNG images from 16×16 up to 512×512 px for each icon. |
| `icon/<name>.svg`, `icon/<name>-small.svg` | Master vector graphics — detailed artwork for 48 px and up, plus simplified artwork tuned to stay crisp at 16–32 px. |

> **Tip:** The logo SVGs use live text set in *Segoe UI Bold*, which may look slightly different on systems without that font. Use the `.png` files whenever exact appearance matters.

### Brand Colors
- **Tray / main background:** `#2B3070` → `#13152E`
- **Agent background:** `#4A5263` → `#15181F`
- **Session Viewer background:** `#6A35A0` → `#1D1038`
- **Ghost:** `#F3F5FF` · **Accent mint:** `#3DE0B5` (`#12A884` on white) · **Recording red:** `#FF3B52` · **Viewer amber:** `#FFC247`

---

## Technical Notes & Regenerating Assets

- Each `.ico` file bundles 9 sizes (16–256 px). Sizes 32 px and smaller use the simplified ghost (and at 16–24 px, the gear and magnifying glass simplify into plain colored dots so they stay readable).
- On Windows, `crates/ghostperf/build.rs` embeds `ghostperf.ico` (ID 1), `ghostperf-recording.ico` (ID 2), and `ghostperf-ui.ico` (ID 3) plus version info (`ProductName`/`FileDescription` = `"GhostPerf"`) into `GhostPerf.exe` using `winresource`.
- `crates/ui/src/icon.rs` loads resource ID 3 at the monitor's exact DPI size (falling back to the compiled-in `ghostperf-ui-256.png` on non-Windows builds).
- `crates/tray/src/icons.rs` loads resource ID 1 (idle) or ID 2 (recording) at the system small-icon size (falling back to `ghostperf[-recording]-32.png` on non-Windows builds).
- The NSIS installer (`installer/ghostperf.nsi`) points the *GhostPerf Session Viewer* Start Menu shortcut at `GhostPerf.exe --ui` with icon index `2` (resource ID 3).

All icons and logos are generated from [`build_icons.py`](build_icons.py). To tweak the artwork and regenerate everything:

```sh
pip install resvg-py Pillow
python assets/build_icons.py
```

After regenerating, rebuild the Rust workspace — `crates/ghostperf/build.rs` automatically detects updated `.ico` files.
