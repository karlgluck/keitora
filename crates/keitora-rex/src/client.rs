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

use crate::control::{Control, ControlError, ControlEvent};
use crate::endpoint::Endpoint;
use crate::lock;
use crate::port::{Alive, RexPane, Runtime};

/// What a [`RexClient`]'s listener hears.
#[derive(Debug, Clone, PartialEq)]
pub enum ClientEvent {
    /// A connection was made, the first or one after a drop. A new connection is attached to
    /// no session, and whatever the server sent between the two connections was not heard.
    Connected,
    /// An event the server sent.
    Event(ControlEvent),
    /// The server sent events faster than they were read and some were dropped.
    Missed,
}

struct Shared {
    endpoint: Endpoint,
    control: tokio::sync::Mutex<Option<Arc<Control>>>,
    listeners: Mutex<Vec<std_mpsc::Sender<ClientEvent>>>,
}

impl Shared {
    async fn control(self: &Arc<Self>, alive: &Alive) -> Result<Arc<Control>, ControlError> {
        let mut slot = self.control.lock().await;
        if let Some(control) = slot.as_ref().filter(|c| !c.is_closed()) {
            return Ok(control.clone());
        }
        let control = Arc::new(Control::connect_guarded(&self.endpoint, alive.clone()).await?);
        *slot = Some(control.clone());
        // Subscribed before anyone can call through the connection, so no event it brings
        // is lost.
        let mut events = control.events();
        self.tell(ClientEvent::Connected);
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
        Ok(control)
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
    pub fn new(endpoint: Endpoint) -> RexClient {
        RexClient {
            shared: Arc::new(Shared {
                endpoint,
                control: tokio::sync::Mutex::new(None),
                listeners: Mutex::new(Vec::new()),
            }),
            runtime: Mutex::new(None),
        }
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.shared.endpoint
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

    /// Waits at most `wait` for the connection to end. `true` when it has ended, or when none
    /// was ever opened; never opens one.
    pub fn closed_within(&self, wait: Duration) -> bool {
        let Some(rt) = lock(&self.runtime).clone() else {
            return true;
        };
        let (done, result) = std_mpsc::sync_channel(1);
        let shared = self.shared.clone();
        let task = rt.handle.spawn(async move {
            let control = shared.control.lock().await.clone();
            if let Some(control) = control {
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
