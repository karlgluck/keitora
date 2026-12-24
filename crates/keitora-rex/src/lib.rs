//! A client for a rex terminal server.
//!
//! [`RexPort`] implements [`keitora_term::stream::StreamPort`], so a
//! [`ByteStream`](keitora_term::stream::ByteStream) can show and drive one rex terminal the way
//! it does any other pane. A terminal is named by a [`RexPane`] (its session and its block),
//! which a [`PaneId`](keitora_term::stream::PaneId) carries as text.
//!
//! rex serves two kinds of WebSocket on one local [`Endpoint`]: a control connection that
//! carries method calls and events ([`Control`]; [`RexClient`] calls through one from ordinary
//! threads), and one data connection per shown terminal that carries its output. The data
//! connection opens with a binary snapshot only rex's own terminal emulator reads, so this
//! crate skips it and builds the first [`Snapshot`](keitora_term::stream::Snapshot) from the
//! server's escape-sequence rendering of the screen instead.
//!
//! Connections are expected to drop, as they do over a network. Each one pings the server and
//! counts as down after a silence ([`LinkPolicy`]); it is then left without a close frame, so
//! the server keeps its client and its streams for a while. The next control connection sends
//! the reconnect token of the one before and is the same client again, still attached to its
//! sessions, having missed only the events in between. A terminal's link takes its stream up
//! again on a new data connection from the first byte it has not received. When the server
//! no longer keeps either (it restarted, or the client was away too long) the link ends and
//! is opened afresh, with a new Snapshot.

mod client;
mod control;
mod data;
mod endpoint;
#[cfg(any(test, feature = "test-support"))]
pub mod fake;
mod port;
mod reseed;
mod seed;
#[cfg(test)]
mod tests;
mod tls;

pub use client::{ClientEvent, RexClient};
pub use control::{ApiError, Control, ControlError, ControlEvent, LinkPolicy};
pub use endpoint::{AddressError, Endpoint, EndpointError};
pub use port::{RexDiagnostics, RexPane, RexPort};

use std::sync::{Mutex, MutexGuard};

/// Locks `m`, carrying on past a poisoned lock: everything guarded here stays consistent
/// between statements.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}
