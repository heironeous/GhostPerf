//! Unified entry point for `GhostPerf.exe`.
//!
//! All four roles (tray, background agent, Session Viewer UI, and in-game
//! overlay) live inside this single executable and run in isolated processes
//! dispatched by a leading CLI flag:
//!
//! - `GhostPerf` (or `--tray`): system tray supervisor & menu (default)
//! - `GhostPerf --agent`: background metric/event collector & IPC server
//! - `GhostPerf --ui [--live | --session <id>]`: Session Viewer window
//!   (also accepts `--live` / `--session <id>` directly as a convenience)
//! - `GhostPerf --overlay`: click-through, always-on-top in-game overlay
//!
//! Windowless on Windows (`windows_subsystem = "windows"`), so double-clicking
//! `GhostPerf.exe` or spawning background roles never flashes a console window.

#![cfg_attr(windows, windows_subsystem = "windows")]

#[derive(Debug, PartialEq, Eq)]
enum Role {
    Tray,
    Agent,
    Ui(Vec<String>),
    Overlay,
}

fn parse_role(args: impl IntoIterator<Item = String>) -> Role {
    let mut iter = args.into_iter();
    let Some(first) = iter.next() else {
        return Role::Tray;
    };
    match first.as_str() {
        "--tray" => Role::Tray,
        "--agent" => Role::Agent,
        "--ui" => Role::Ui(iter.collect()),
        "--overlay" => Role::Overlay,
        // Convenience: passing UI startup flags directly (`GhostPerf --live`
        // or `GhostPerf --session 12`) opens the UI with those flags intact.
        "--live" | "--session" => Role::Ui(std::iter::once(first).chain(iter).collect()),
        other if other.starts_with("--session=") => {
            Role::Ui(std::iter::once(first).chain(iter).collect())
        }
        _ => Role::Tray,
    }
}

fn main() {
    match parse_role(std::env::args().skip(1)) {
        Role::Tray => tray::run(),
        Role::Agent => agent::run(),
        Role::Ui(ui_args) => ui::run(ui_args),
        Role::Overlay => overlay::run(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn role(args: &[&str]) -> Role {
        parse_role(args.iter().map(|s| s.to_string()))
    }

    #[test]
    fn no_args_or_tray_flag_runs_tray() {
        assert_eq!(role(&[]), Role::Tray);
        assert_eq!(role(&["--tray"]), Role::Tray);
    }

    #[test]
    fn explicit_role_flags_dispatch_correctly() {
        assert_eq!(role(&["--agent"]), Role::Agent);
        assert_eq!(role(&["--overlay"]), Role::Overlay);
        assert_eq!(role(&["--ui"]), Role::Ui(vec![]));
        assert_eq!(role(&["--ui", "--live"]), Role::Ui(vec!["--live".into()]));
        assert_eq!(
            role(&["--ui", "--session", "42"]),
            Role::Ui(vec!["--session".into(), "42".into()])
        );
    }

    #[test]
    fn direct_ui_view_flags_route_to_ui() {
        assert_eq!(role(&["--live"]), Role::Ui(vec!["--live".into()]));
        assert_eq!(
            role(&["--session", "7"]),
            Role::Ui(vec!["--session".into(), "7".into()])
        );
        assert_eq!(role(&["--session=9"]), Role::Ui(vec!["--session=9".into()]));
    }

    #[cfg(windows)]
    #[test]
    fn all_three_embedded_icon_resources_load() {
        assert!(
            tray::icons::embedded_icons_loadable(),
            "tray idle (ID 1) and recording (ID 2) icon resources must be embedded"
        );
        assert!(
            ui::icon::embedded_ui_icon_loadable(),
            "UI window icon resource (ID 3) must be embedded"
        );
    }
}
