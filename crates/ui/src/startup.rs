//! Command-line arguments: which view the UI opens on (Phase 7).
//!
//! - `--session <id>` (or `--session=<id>`): that session's detail view.
//! - `--live`: the session recording right now, or the session list if
//!   nothing is. What the tray's "Open UI" passes while recording, so the
//!   click lands on the recording instead of a list to pick it from.
//!
//! Anything else is logged and ignored rather than refusing to start: the
//! UI is normally started by the tray, not typed by hand.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Startup {
    #[default]
    Sessions,
    Session(i64),
    Live,
}

pub fn parse_args(args: impl IntoIterator<Item = String>) -> Startup {
    let mut startup = Startup::Sessions;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let session_value = match arg.as_str() {
            "--live" => {
                startup = Startup::Live;
                continue;
            }
            "--session" => args.next(),
            other => match other.strip_prefix("--session=") {
                Some(value) => Some(value.to_string()),
                None => {
                    log::warn!("ignoring unknown argument {other:?}");
                    continue;
                }
            },
        };
        match session_value.as_deref().map(str::parse) {
            Some(Ok(id)) => startup = Startup::Session(id),
            _ => log::warn!("ignoring --session without a session number"),
        }
    }
    startup
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Startup {
        parse_args(args.iter().map(|s| s.to_string()))
    }

    #[test]
    fn each_form_opens_its_view() {
        assert_eq!(parse(&[]), Startup::Sessions);
        assert_eq!(parse(&["--live"]), Startup::Live);
        assert_eq!(parse(&["--session", "12"]), Startup::Session(12));
        assert_eq!(parse(&["--session=7"]), Startup::Session(7));
        // The last one given wins.
        assert_eq!(parse(&["--session", "3", "--live"]), Startup::Live);
    }

    #[test]
    fn bad_or_unknown_arguments_are_ignored() {
        assert_eq!(parse(&["--session"]), Startup::Sessions);
        assert_eq!(parse(&["--session", "latest"]), Startup::Sessions);
        assert_eq!(parse(&["--frobnicate", "--live"]), Startup::Live);
    }
}
