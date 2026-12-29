//! Served terminals: the panes run on a terminal server the shell holds a run of
//! ([`ServerRun`]; the home's rex run is `home_run`).
//!
//! - **While running**, the shell waits on the server's exit ([`ServerRun::exited`]: one
//!   message, no polling); if it goes, the stage shows the error, the panes close and the
//!   run is torn down. A run on a server that can come back ([`ServerRun::comes_back`])
//!   is kept instead: its panes wait for the server, and its next loss is heard too.
//! - **Teardown** ([`ServerHandle::teardown`]) runs once, after the panes are closed and
//!   the source dropped. Dropping the last handle without a teardown still runs it.

use std::sync::{Arc, Mutex};

#[cfg(test)]
use serde_json::json;
use serde_json::Value;

/// One message once the server has exited (its exit code, if known).
pub type Exited = async_channel::Receiver<Option<i32>>;

/// What a teardown found.
#[derive(Clone, Debug, PartialEq)]
pub struct ServerReport {
    pub clean: bool,
    /// One line for the log.
    pub summary: String,
    /// The details, for a run's report.
    pub json: Value,
}

/// A started run on the server the panes are served from.
pub trait ServerRun: Send {
    /// What the server is called in the shell's failure text.
    fn label(&self) -> &'static str {
        "terminal server"
    }
    /// What the teardown's log line says was torn down.
    fn torn_down(&self) -> &'static str {
        "the terminal server's run"
    }
    /// What the start found (for a run's report).
    fn start_json(&self) -> Value {
        Value::Null
    }
    /// `Err` once the server is gone.
    fn check(&self) -> Result<(), String>;
    /// One message once the server has exited.
    fn exited(&self) -> Exited;
    /// Whether a server that went away may answer again during this run (one the app does
    /// not own). Then [`ServerRun::check`] is `Ok` again once it does, and
    /// [`ServerRun::exited`], asked again, hears its next loss.
    fn comes_back(&self) -> bool {
        false
    }
    /// End the run and say what it left. Called once, after the source is dropped.
    fn teardown(self: Box<Self>) -> ServerReport;
}

struct Inner {
    label: &'static str,
    comes_back: bool,
    run: Mutex<Option<Box<dyn ServerRun>>>,
    report: Mutex<Option<ServerReport>>,
    exited: Exited,
    #[cfg(any(test, feature = "perf"))]
    start: Value,
}

impl Inner {
    fn teardown(&self) -> Option<ServerReport> {
        let run = lock(&self.run).take();
        if let Some(run) = run {
            let what = run.torn_down();
            let report = run.teardown();
            eprintln!("keitora-app: {what} torn down: {}", report.summary);
            *lock(&self.report) = Some(report);
        }
        lock(&self.report).clone()
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        // The last handle went without a teardown: run it now.
        self.teardown();
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The running server, shared by clones; torn down once.
#[derive(Clone)]
pub struct ServerHandle(Arc<Inner>);

impl ServerHandle {
    pub fn new(run: Box<dyn ServerRun>) -> Self {
        ServerHandle(Arc::new(Inner {
            label: run.label(),
            comes_back: run.comes_back(),
            #[cfg(any(test, feature = "perf"))]
            start: run.start_json(),
            exited: run.exited(),
            run: Mutex::new(Some(run)),
            report: Mutex::new(None),
        }))
    }

    /// What the start found, for a run's report.
    #[cfg(any(test, feature = "perf"))]
    pub fn start_json(&self) -> &Value {
        &self.0.start
    }

    /// `Ok` while the server runs; `Err` once it is gone or torn down.
    pub fn check(&self) -> Result<(), String> {
        match lock(&self.0.run).as_ref() {
            Some(run) => run.check(),
            None => Err("torn down".into()),
        }
    }

    /// What the server is called in the shell's failure text.
    pub fn label(&self) -> &'static str {
        self.0.label
    }

    /// One message once the server has exited.
    pub fn exited(&self) -> Exited {
        self.0.exited.clone()
    }

    /// Whether the server may answer again after it went away.
    pub fn comes_back(&self) -> bool {
        self.0.comes_back
    }

    /// One message at the server's next loss, for a server that came back. `None` once the
    /// run is torn down.
    pub fn watch_again(&self) -> Option<Exited> {
        lock(&self.0.run).as_ref().map(|run| run.exited())
    }

    /// Tear down (the first call) and return the report (every call).
    pub fn teardown(&self) -> Option<ServerReport> {
        self.0.teardown()
    }

    pub fn report(&self) -> Option<ServerReport> {
        lock(&self.0.report).clone()
    }
}

#[cfg(test)]
pub mod fakes {
    //! A run that counts what the app asks of it.

    use super::*;
    use crate::focus::Terminals;
    use keitora_terminal::source::mock::MockSource;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Clone)]
    pub struct FakeServer {
        pub teardowns: Arc<AtomicUsize>,
        /// Set to make the next check fail.
        pub fail: Arc<Mutex<Option<String>>>,
        /// A server the app does not own: it may answer again.
        pub comes_back: bool,
        exit: (async_channel::Sender<Option<i32>>, Exited),
    }

    impl Default for FakeServer {
        fn default() -> Self {
            Self {
                teardowns: Arc::default(),
                fail: Arc::default(),
                comes_back: false,
                exit: async_channel::bounded(1),
            }
        }
    }

    impl FakeServer {
        pub fn teardowns(&self) -> usize {
            self.teardowns.load(Ordering::SeqCst)
        }

        /// The server exits: checks fail, and its exit message goes out.
        pub fn kill(&self, why: &str) {
            *lock(&self.fail) = Some(why.into());
            let _ = self.exit.0.try_send(Some(1));
        }

        /// The server answers again: checks pass.
        pub fn revive(&self) {
            *lock(&self.fail) = None;
        }
    }

    pub struct FakeRun(pub FakeServer);

    impl ServerRun for FakeRun {
        fn start_json(&self) -> Value {
            json!({ "server": "fake" })
        }
        fn check(&self) -> Result<(), String> {
            match lock(&self.0.fail).clone() {
                Some(e) => Err(e),
                None => Ok(()),
            }
        }
        fn exited(&self) -> Exited {
            self.0.exit.1.clone()
        }
        fn comes_back(&self) -> bool {
            self.0.comes_back
        }
        fn teardown(self: Box<Self>) -> ServerReport {
            self.0.teardowns.fetch_add(1, Ordering::SeqCst);
            ServerReport {
                clean: true,
                summary: "clean".into(),
                json: json!({ "clean": true }),
            }
        }
    }

    /// The panes' terminals served from `source` by a run on `server`.
    pub fn served(server: &FakeServer, source: &MockSource) -> Terminals {
        Terminals::Served {
            source: Arc::new(source.clone()),
            run: ServerHandle::new(Box::new(FakeRun(server.clone()))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fakes::*;
    use super::*;

    #[test]
    fn a_handle_tears_down_once_and_on_its_last_drop() {
        let server = FakeServer::default();
        let h = ServerHandle::new(Box::new(FakeRun(server.clone())));
        assert_eq!(h.check(), Ok(()));
        assert_eq!(h.start_json()["server"], "fake");
        let again = h.clone();
        assert!(h.teardown().is_some_and(|r| r.clean));
        assert!(again.teardown().is_some());
        assert_eq!(server.teardowns(), 1);
        assert!(h.check().is_err(), "a torn-down server is not running");
        drop((h, again));
        assert_eq!(server.teardowns(), 1);

        let server = FakeServer::default();
        let h = ServerHandle::new(Box::new(FakeRun(server.clone())));
        let c = h.clone();
        drop(h);
        assert_eq!(server.teardowns(), 0, "a clone still holds it");
        drop(c);
        assert_eq!(server.teardowns(), 1, "the last drop tears down");
    }

    #[test]
    fn an_exit_is_one_message_and_the_check_says_why() {
        let server = FakeServer::default();
        let h = ServerHandle::new(Box::new(FakeRun(server.clone())));
        let exited = h.exited();
        assert!(exited.try_recv().is_err(), "running");
        server.kill("the server exited (Some(1))");
        assert_eq!(exited.try_recv(), Ok(Some(1)));
        assert_eq!(h.check(), Err("the server exited (Some(1))".into()));
    }
}
