//! How long a run's sessions live.

/// How long the sessions a run starts live.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ServerLife {
    /// The sessions outlive the app, and a later run adopts them. A run's default.
    #[default]
    Detached,
    /// The sessions end with the app that started them (tests and harness lanes).
    KillOnClose,
}

impl ServerLife {
    /// `detached` or `kill-on-close`.
    pub fn parse(s: &str) -> Option<ServerLife> {
        match s.trim() {
            "detached" => Some(ServerLife::Detached),
            "kill-on-close" => Some(ServerLife::KillOnClose),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_life_parses_its_two_names_only() {
        assert_eq!(ServerLife::parse("detached"), Some(ServerLife::Detached));
        assert_eq!(
            ServerLife::parse(" kill-on-close "),
            Some(ServerLife::KillOnClose)
        );
        for bad in ["", "Detached", "job", "kill_on_close"] {
            assert_eq!(ServerLife::parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_server_outlives_its_app_by_default() {
        assert_eq!(ServerLife::default(), ServerLife::Detached);
    }
}
