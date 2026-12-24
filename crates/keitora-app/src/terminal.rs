//! The terminal server this run's sessions are on, for the views' wording and for the
//! actions only a server Keitora manages has.
//!
//! One process runs on one terminal server, chosen at boot from the Run settings and never
//! changed. A run that chooses none (the demo, a view test) reads as herdr: the Demo world's
//! server is one Keitora manages, with the restart and stop its views show.

use std::sync::OnceLock;

use keitora_core::run::TerminalBackend;

static CHOSEN: OnceLock<TerminalBackend> = OnceLock::new();
/// What a run that chose nothing reads as.
const UNCHOSEN: TerminalBackend = TerminalBackend::Herdr;

/// Record the run's terminal server. The first call wins.
pub fn choose(backend: TerminalBackend) {
    let _ = CHOSEN.set(backend);
}

pub fn backend() -> TerminalBackend {
    CHOSEN.get().copied().unwrap_or(UNCHOSEN)
}

/// Whether Keitora starts, stops and restarts the server itself. It does for its bundled
/// herdr and never for the user's rex.
pub fn managed() -> bool {
    managed_on(backend())
}

pub fn managed_on(backend: TerminalBackend) -> bool {
    backend == TerminalBackend::Herdr
}

/// The dock card's name for the server with the `version` it reports. herdr reports a bare
/// version; rex's host already names itself in it.
pub fn card_name(backend: TerminalBackend, version: Option<&str>) -> String {
    match (backend, version) {
        (TerminalBackend::Herdr, Some(v)) => format!("herdr {v}"),
        (TerminalBackend::Rex, Some(v)) if v.starts_with(backend.name()) => v.to_string(),
        (TerminalBackend::Rex, Some(v)) => format!("rex {v}"),
        (b, None) => b.name().to_string(),
    }
}

/// The recovery line while the link to the server comes back.
pub fn restarting_line(backend: TerminalBackend) -> &'static str {
    match backend {
        TerminalBackend::Herdr => {
            "herdr is restarting \u{2014} your session will resume automatically"
        }
        TerminalBackend::Rex => {
            "Reconnecting to rex \u{2014} your session will resume automatically"
        }
    }
}

/// A suspended pane's line.
pub fn suspended_line(backend: TerminalBackend) -> &'static str {
    match backend {
        TerminalBackend::Herdr => "Suspended after herdr crash — click to resume",
        TerminalBackend::Rex => "Suspended after rex went away — click to resume",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use TerminalBackend::{Herdr, Rex};

    #[test]
    fn only_herdr_is_managed() {
        assert!(managed_on(Herdr));
        assert!(!managed_on(Rex));
        // A run that chose nothing has the managed server's views.
        assert!(managed_on(UNCHOSEN));
    }

    #[test]
    fn the_card_names_the_server_once() {
        assert_eq!(card_name(Herdr, Some("0.9.5")), "herdr 0.9.5");
        assert_eq!(card_name(Herdr, None), "herdr");
        assert_eq!(
            card_name(Rex, Some("rex (API revision 31)")),
            "rex (API revision 31)"
        );
        assert_eq!(card_name(Rex, Some("1.0.1")), "rex 1.0.1");
        assert_eq!(card_name(Rex, None), "rex");
    }

    /// Where Keitora manages no server, the autonomy prompt offers no restart of one.
    #[test]
    fn the_restart_prompt_offers_a_restart_only_of_a_managed_server() {
        use crate::settings::provider::{restart_prompt, RESTART_PROMPT};
        assert_eq!(restart_prompt(true), (RESTART_PROMPT, true));
        let (text, offers) = restart_prompt(false);
        assert!(!offers);
        assert!(
            !text.contains("daemon") && !text.contains("herdr"),
            "{text}"
        );
        assert!(text.contains("restart that session from its lane"));
    }

    #[test]
    fn no_rex_line_names_herdr() {
        for line in [restarting_line(Rex), suspended_line(Rex)] {
            assert!(line.contains("rex") && !line.contains("herdr"), "{line}");
        }
        assert!(restarting_line(Herdr).starts_with("herdr is restarting"));
        assert_eq!(
            suspended_line(Herdr),
            "Suspended after herdr crash — click to resume"
        );
    }
}
