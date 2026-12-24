//! A control connection for ordinary threads: each call blocks its caller until the server
//! answers or a deadline passes. The connection is opened by the first call and again after it
//! drops, so a server that restarted is reached by the next call.

use std::future::Future;
use std::io;
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;

use tokio::sync::broadcast::error::RecvError;

use crate::control::{Control, ControlError, ControlEvent, LinkPolicy, Reconnecting};
use crate::endpoint::Endpoint;
use crate::lock;
use crate::port::{Alive, RexPane, Runtime};

/// What a [`RexClient`]'s listener hears.
#[derive(Debug, Clone, PartialEq)]
pub enum ClientEvent {
    /// A connection was made, the first or one after a drop. A new connection is attached to
    /// no session, and whatever the server sent between the two connections was not heard.
    Connected,
    /// A connection was made after a drop and the server continued this client on it: it is
    /// still attached to the sessions it was attached to. Whatever the server sent between
    /// the two connections was not heard.
    Resumed,
    /// An event the server sent.
    Event(ControlEvent),
    /// The server sent events faster than they were read and some were dropped.
    Missed,
}

struct Shared {
    connection: Reconnecting,
    listeners: Mutex<Vec<std_mpsc::Sender<ClientEvent>>>,
}

impl Shared {
    async fn control(self: &Arc<Self>, alive: &Alive) -> Result<Arc<Control>, ControlError> {
        let opened = |control: &Arc<Control>| {
            // Subscribed before anyone can call through the connection, so no event it
            // brings is lost.
            let mut events = control.events();
            self.tell(match control.resumed() {
                true => ClientEvent::Resumed,
                false => ClientEvent::Connected,
            });
            let shared = Arc::downgrade(self);
            tokio::spawn(async move {
                loop {
                    let heard = match events.recv().await {
                        Ok(event) => ClientEvent::Event(event),
                        Err(RecvError::Lagged(_)) => ClientEvent::Missed,
                        Err(RecvError::Closed) => return,
                    };
                    match shared.upgrade() {
                        Some(shared) => shared.tell(heard),
                        None => return,
                    }
                }
            });
        };
        self.connection.get(alive.clone(), opened).await
    }

    /// Hand `event` to every listener still there.
    fn tell(&self, event: ClientEvent) {
        lock(&self.listeners).retain(|tx| tx.send(event.clone()).is_ok());
    }
}

/// Calls one rex server's control API from any thread.
pub struct RexClient {
    shared: Arc<Shared>,
    /// Started by the first call.
    runtime: Mutex<Option<Arc<Runtime>>>,
}

impl RexClient {
    /// A client of the server at `endpoint`, kept up the way its kind of endpoint asks
    /// ([`Endpoint::policy`]).
    pub fn new(endpoint: Endpoint) -> RexClient {
        let policy = endpoint.policy();
        RexClient::with_policy(endpoint, policy)
    }

    /// A client that talks only to the server naming `host_id`: on every connection it makes
    /// the server is asked who it is first, and another one fails every call with
    /// [`ControlError::WrongHost`].
    pub fn for_host(endpoint: Endpoint, host_id: &str) -> RexClient {
        let policy = endpoint.policy();
        RexClient {
            shared: Arc::new(Shared {
                connection: Reconnecting::new(endpoint, policy).expecting(host_id.to_owned()),
                listeners: Mutex::new(Vec::new()),
            }),
            runtime: Mutex::new(None),
        }
    }

    /// A client that keeps its connection up the way `policy` says.
    pub fn with_policy(endpoint: Endpoint, policy: LinkPolicy) -> RexClient {
        RexClient {
            shared: Arc::new(Shared {
                connection: Reconnecting::new(endpoint, policy),
                listeners: Mutex::new(Vec::new()),
            }),
            runtime: Mutex::new(None),
        }
    }

    pub fn endpoint(&self) -> &Endpoint {
        self.shared.connection.endpoint()
    }

    fn runtime(&self) -> io::Result<Arc<Runtime>> {
        let mut slot = lock(&self.runtime);
        if let Some(rt) = &*slot {
            return Ok(rt.clone());
        }
        let rt = Runtime::start()?;
        *slot = Some(rt.clone());
        Ok(rt)
    }

    /// What the connection brings from now on: each connection made (so a listener that
    /// starts before the first call hears that one too) and every event the server sends on
    /// it. The server sends a session's events only to a connection attached to it.
    pub fn events(&self) -> std_mpsc::Receiver<ClientEvent> {
        let (tx, rx) = std_mpsc::channel();
        lock(&self.shared.listeners).push(tx);
        rx
    }

    /// Runs `work` with the connection, opening it first when there is none, and waits at most
    /// `deadline` for its result.
    fn with_control<T, F, Fut>(&self, deadline: Duration, work: F) -> Result<T, ControlError>
    where
        T: Send + 'static,
        F: FnOnce(Arc<Control>) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T, ControlError>> + Send,
    {
        let rt = self
            .runtime()
            .map_err(|e| ControlError::Io(format!("start the rex client: {e}")))?;
        let (done, result) = std_mpsc::sync_channel(1);
        let shared = self.shared.clone();
        let alive = rt.alive.clone();
        let task = rt.handle.spawn(async move {
            let out = match shared.control(&alive).await {
                Ok(control) => work(control).await,
                Err(e) => Err(e),
            };
            let _ = done.send(out);
            drop(alive);
        });
        match result.recv_timeout(deadline) {
            Ok(out) => out,
            Err(std_mpsc::RecvTimeoutError::Timeout) => {
                task.abort();
                Err(ControlError::TimedOut)
            }
            Err(std_mpsc::RecvTimeoutError::Disconnected) => Err(ControlError::Closed),
        }
    }

    /// Opens the connection if there is none. Gives the newest revision of the control API the
    /// server speaks (0 when it does not say).
    pub fn connect(&self, deadline: Duration) -> Result<u32, ControlError> {
        self.with_control(
            deadline,
            |control| async move { Ok(control.server_revision()) },
        )
    }

    /// Calls `method` and waits at most `deadline` for its result.
    pub fn call(
        &self,
        method: &str,
        payload: Value,
        deadline: Duration,
    ) -> Result<Value, ControlError> {
        let method = method.to_owned();
        self.with_control(deadline, move |control| async move {
            control.call(&method, payload).await
        })
    }

    /// Calls the terminal method `name` (its short name, such as `write`) on `pane`.
    pub fn call_terminal(
        &self,
        pane: &RexPane,
        name: &str,
        args: Value,
        deadline: Duration,
    ) -> Result<Value, ControlError> {
        let (pane, name) = (pane.clone(), name.to_owned());
        self.with_control(deadline, move |control| async move {
            control.call_terminal(&pane, &name, args).await
        })
    }

    /// Breaks the connection without a close frame, as a network that drops does. The server
    /// keeps the client for a while, and the next call continues it. For tests of that path.
    #[doc(hidden)]
    pub fn drop_connection(&self) {
        self.shared.connection.sever();
    }

    /// Waits at most `wait` for the connection to end. `true` when it has ended, or when none
    /// was ever opened; never opens one.
    pub fn closed_within(&self, wait: Duration) -> bool {
        let Some(rt) = lock(&self.runtime).clone() else {
            return true;
        };
        let (done, result) = std_mpsc::sync_channel(1);
        let shared = self.shared.clone();
        let task = rt.handle.spawn(async move {
            if let Some(control) = shared.connection.last().await {
                control.closed().await;
            }
            let _ = done.send(());
        });
        let closed = result.recv_timeout(wait).is_ok();
        if !closed {
            task.abort();
        }
        closed
    }
}
