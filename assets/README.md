# GhostPerf Brand Assets

This folder holds all of GhostPerf's icons and logos.

**The idea behind the logo:** a friendly little ghost (for the intermittent "ghost" PC problems the app catches) whose tail turns into a bar chart — with the tallest, mint-green bar representing the spike it caught.

## App Icons

GhostPerf ships as four Windows apps. They share the same ghost mark, using distinct background colors and small corner badges so you can tell them apart at a glance (even at tiny taskbar sizes):

| App | Icon file | Appearance |
|---|---|---|
| **System Tray** (`ghostperf-tray.exe`) | `icon/ghostperf.ico` | Indigo ghost, no badge. Also used as the main app, installer, and shortcut icon. |
| **System Tray (while recording)** | `icon/ghostperf-recording.ico` | Indigo ghost with a red recording dot. |
| **Background Agent** (`ghostperf-agent.exe`) | `icon/ghostperf-agent.ico` | Slate gray ghost with a mint gear badge (the background collector). |
| **Session Viewer** (`ghostperf-ui.exe`) | `icon/ghostperf-ui.ico` | Violet ghost with an amber magnifying glass badge. |
| **In-Game Overlay** (`ghostperf-overlay.exe`) | `icon/ghostperf.ico` | Shares the main indigo ghost icon in File Explorer and Task Manager (the overlay itself has no taskbar or Alt-Tab icon by design). |

## Logos & Other Files

| Files | What they're for |
|---|---|
| `logo/ghostperf-logo-dark.{svg,png}` | Full icon + "GhostPerf" wordmark for **dark backgrounds**. |
| `logo/ghostperf-logo-light.{svg,png}` | Full icon + "GhostPerf" wordmark for **light backgrounds**. |
| `icon/png/<name>-<size>.png` | Individual PNG images from 16×16 up to 512×512 px for each icon. |
| `icon/<name>.svg`, `icon/<name>-small.svg` | Master vector graphics — detailed artwork for 48 px and up, plus simplified artwork tuned to stay crisp at 16–32 px. |

> **Tip:** The logo SVGs use live text set in *Segoe UI Bold*, which may look slightly different on systems without that font. Use the `.png` files whenever exact appearance matters.

### Brand Colors
- **Tray background:** `#2B3070` → `#13152E`
- **Agent background:** `#4A5263` → `#15181F`
- **Session Viewer background:** `#6A35A0` → `#1D1038`
- **Ghost:** `#F3F5FF` · **Accent mint:** `#3DE0B5` (`#12A884` on white) · **Recording red:** `#FF3B52` · **Viewer amber:** `#FFC247`

---

## Technical Notes & Regenerating Assets

- Each `.ico` file bundles 9 sizes (16–256 px). Sizes 32 px and smaller use the simplified ghost (and at 16–24 px, the gear and magnifying glass simplify into plain colored dots so they stay readable).
- On Windows, each binary crate's `build.rs` embeds its `.ico` and friendly Task Manager / File Explorer name (`"GhostPerf Tray"`, `"GhostPerf Agent"`, `"GhostPerf"`, and `"GhostPerf Overlay"`) using `winresource`.
- `crates/ui/src/icon.rs` loads the embedded icon resource at the monitor's exact DPI size (falling back to the compiled-in `ghostperf-ui-256.png` on non-Windows builds).
- `crates/tray/src/icons.rs` embeds both the idle icon (resource ID 1) and the recording icon (resource ID 2), falling back to `ghostperf[-recording]-32.png` on non-Windows builds.

All icons and logos are generated from [`build_icons.py`](build_icons.py). To tweak the artwork and regenerate everything:

```sh
pip install resvg-py Pillow
python assets/build_icons.py
```

After regenerating, rebuild the Rust workspace — each `build.rs` automatically detects updated `.ico` files.
