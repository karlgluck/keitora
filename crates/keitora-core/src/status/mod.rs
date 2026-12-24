//! Keitora's machine-wide status file (`status.db`) from the app side: the one writer
//! that holds its lease and heartbeats ([`publisher`]), the link to rex it reports,
//! and which project columns go out at once ([`presence`]). The file and its readers
//! are `keitora_tasks::status_store`.

pub mod derive;
pub mod model;
pub mod pending;
pub mod presence;
pub mod publisher;

/// How the engine's link to rex stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerLink {
    /// The server is not up yet, or the launch decision is still pending.
    Starting,
    /// Snapshots arrive.
    Up,
    /// Recovery owns the server.
    Recovering,
    /// The server is stopped or not running.
    Down,
    /// No rex backend at all.
    Unavailable,
}

impl ServerLink {
    /// The `status.db` spelling (one of `keitora_tasks::HERDR_LINKS`).
    pub fn as_str(self) -> &'static str {
        match self {
            ServerLink::Starting => "starting",
            ServerLink::Up => "up",
            ServerLink::Recovering => "recovering",
            ServerLink::Down => "down",
            ServerLink::Unavailable => "unavailable",
        }
    }
}
