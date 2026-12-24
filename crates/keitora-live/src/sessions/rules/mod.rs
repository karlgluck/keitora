//! The rules a session's pane and its agent are held to, whatever terminal server runs them.
//!
//! - [`agent`]: which of the user's own agent CLIs may run, the exact words each takes, and
//!   the `PATH` an agent pane gets.
//! - [`platform`]: what differs between systems, as pure rules: a pane's shell, the line
//!   typed to run an agent, how paths and programs compare.
//! - [`pane`]: the limits of one typed text and one screen read, the agent marker, and the
//!   check of a pane's variables against its home's.
//! - [`path`]: paths and environment names as Windows compares them.
//! - `winproc`: reading a process by its PID on Windows.

pub mod agent;
pub mod pane;
pub mod path;
pub mod platform;
#[cfg(windows)]
pub mod winproc;
