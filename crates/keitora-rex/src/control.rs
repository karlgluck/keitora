//! The control connection: method calls and their responses, and the events the server sends
//! unasked, all as JSON text messages on one WebSocket.

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio::time::{timeout, Instant, MissedTickBehavior};
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};

use keitora_term::stream::LinkError;

use crate::endpoint::{Endpoint, WebSocket};
use crate::lock;
use crate::port::RexPane;

const PATH: &str = "/api/control";
const PROTOCOL: &str = "rex.control.v1";
/// The revision of the control API whose message shapes this crate reads and writes.
const API_REVISION: u32 = 31;
/// Every block method of a terminal is named after its creator.
const TERMINAL: &str = "com.superlogical.terminal";
/// The largest message any server is sure to take.
const MIN_MESSAGE_LIMIT: usize = 65_536;

/// How long connecting, the upgrade and the welcome may each take.
pub(crate) const HANDSHAKE_WAIT: Duration = Duration::from_secs(5);
/// How long a call may go unanswered.
const CALL_WAIT: Duration = Duration::from_secs(15);
/// How long to wait for the server's side of a close.
const CLOSE_WAIT: Duration = Duration::from_millis(500);
/// Events kept for a subscriber that has fallen behind.
const EVENT_BACKLOG: usize = 256;

/// How often each connection pings the server.
pub(crate) const PING_EVERY: Duration = Duration::from_secs(5);
/// How long a connection may bring nothing at all, pongs included, before it counts as down.
pub(crate) const SILENCE_LIMIT: Duration = Duration::from_secs(15);
/// How long to wait between tries to resume a link while its patience lasts.
pub(crate) const RESUME_RETRY: Duration = Duration::from_millis(500);

/// How a client keeps its connections up.
///
/// The server pings rarely (every two minutes), so each connection pings it as well: a link
/// that died without a word, as one over a network does, is then noticed in seconds. A
/// connection found dead is left without a close frame, which is what lets the server keep
/// its client and its streams for a resume.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkPolicy {
    /// How often a connection pings the server.
    pub ping_every: Duration,
    /// How long a connection may stay silent before it counts as down.
    pub silence_limit: Duration,
    /// How long a terminal's link keeps trying to resume after its server could not be
    /// reached. Zero for a local server: one that cannot be connected to is gone.
    pub resume_patience: Duration,
}

impl LinkPolicy {
    /// For a server on this machine.
    pub const LOCAL: LinkPolicy = LinkPolicy {
        ping_every: PING_EVERY,
        silence_limit: SILENCE_LIMIT,
        resume_patience: Duration::ZERO,
    };
}

impl Default for LinkPolicy {
    fn default() -> LinkPolicy {
        LinkPolicy::LOCAL
    }
}

/// Why the server refused a call.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ApiError {
    /// The kind of failure, such as `not_found`: what to branch on.
    #[serde(default)]
    pub code: String,
    /// Text for people.
    #[serde(default)]
    pub message: String,
    /// Same meaning as an HTTP status code, for a `code` this client does not know.
    #[serde(default)]
    pub status: u16,
}

/// Why connecting or a call failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlError {
    /// The server answered the call with an error.
    Api(ApiError),
    /// The connection ended before the answer came.
    Closed,
    /// No answer came in time.
    TimedOut,
    /// The request is larger than the server takes; it was not sent.
    TooLarge,
    /// The server does not speak this client's protocol.
    Incompatible(String),
    /// A transport error.
    Io(String),
    /// Nothing listens at the server's address: the machine answered and refused the
    /// connection. Unlike a connection that goes silent, waiting does not bring this back.
    Refused(String),
    /// The server that answered is not the one expected: it names another `host_id` (`None`
    /// when it names none). Nothing else was asked of it.
    WrongHost {
        expected: String,
        found: Option<String>,
    },
}

impl fmt::Display for ControlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ControlError::Api(e) => write!(f, "{} ({} {})", e.message, e.status, e.code),
            ControlError::Closed => f.write_str("the control connection closed"),
            ControlError::TimedOut => f.write_str("the server did not answer in time"),
            ControlError::TooLarge => f.write_str("the request exceeds the message limit"),
            ControlError::Incompatible(text)
            | ControlError::Io(text)
            | ControlError::Refused(text) => f.write_str(text),
            ControlError::WrongHost { .. } => {
                f.write_str("another machine answers at this host's address")
            }
        }
    }
}

impl std::error::Error for ControlError {}

impl From<ControlError> for LinkError {
    fn from(e: ControlError) -> LinkError {
        let text = e.to_string();
        match e {
            ControlError::Api(api) => match api.code.as_str() {
                "not_found" | "session_not_found" => LinkError::NotFound,
                "method_not_found" | "revision_too_low" => LinkError::Incompatible(text),
                _ => LinkError::Refused(text),
            },
            ControlError::Closed => LinkError::Closed,
            ControlError::Incompatible(text) => LinkError::Incompatible(text),
            ControlError::WrongHost { .. } => LinkError::Refused(text),
            ControlError::TimedOut
            | ControlError::TooLarge
            | ControlError::Io(_)
            | ControlError::Refused(_) => LinkError::Io(text),
        }
    }
}

/// An event the server sent unasked.
#[derive(Debug, Clone, PartialEq)]
pub struct ControlEvent {
    /// Its place among the events of this connection, from 1.
    pub seq: u64,
    /// The event's name, such as `session_created`.
    pub kind: String,
    pub payload: Value,
}

/// One message from the server.
#[derive(Debug, PartialEq)]
enum Incoming {
    Response {
        id: String,
        result: Result<Value, ApiError>,
    },
    Event(ControlEvent),
    /// A type this client does not know, or a message it cannot read.
    Skipped,
}

#[derive(Deserialize)]
struct Envelope {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    id: String,
    #[serde(default)]
    seq: u64,
    #[serde(default)]
    payload: Value,
    #[serde(default)]
    error: Option<ApiError>,
}

fn parse_incoming(text: &str) -> Incoming {
    let Ok(msg) = serde_json::from_str::<Envelope>(text) else {
        return Incoming::Skipped;
    };
    match msg.kind.as_str() {
        "response" => Incoming::Response {
            id: msg.id,
            result: match msg.error {
                Some(e) => Err(e),
                None => Ok(msg.payload),
            },
        },
        "event" => {
            let mut payload = msg.payload;
            let Some(kind) = payload["type"].as_str().map(str::to_owned) else {
                return Incoming::Skipped;
            };
            Incoming::Event(ControlEvent {
                seq: msg.seq,
                kind,
                payload: payload["payload"].take(),
            })
        }
        _ => Incoming::Skipped,
    }
}

/// The hello, which must stay under 512 bytes. With `token`, the reconnect token of an
/// earlier welcome, it asks to continue that client.
fn hello(token: Option<&str>) -> String {
    let platform = match std::env::consts::OS {
        os @ ("windows" | "macos" | "linux" | "freebsd") => os,
        _ => "other",
    };
    let mut hello = json!({
        "type": "hello",
        "api_revision": API_REVISION,
        "client": {
            "kind": "app",
            "platform": platform,
            "name": "keitora",
            "version": env!("CARGO_PKG_VERSION"),
        },
    });
    if let Some(token) = token {
        hello["reconnect_token"] = json!(token);
    }
    hello.to_string()
}

/// What a welcome says that this client keeps.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Welcome {
    max_message: usize,
    /// The newest revision of the control API the server speaks; 0 when it does not say.
    server_revision: u32,
    /// What continues this client on a later connection. `None` from a server that cannot.
    token: Option<String>,
    /// This connection continued an earlier client: it is still attached to its sessions.
    resumed: bool,
}

fn parse_welcome(text: &str) -> Result<Welcome, ControlError> {
    let bad = |what: &str| ControlError::Incompatible(format!("the server's welcome {what}"));
    let msg: Value = serde_json::from_str(text).map_err(|_| bad("is not JSON"))?;
    if msg["type"] != "welcome" {
        return Err(bad("is some other message"));
    }
    if msg["protocol"] != PROTOCOL {
        return Err(bad(&format!("names the protocol {}", msg["protocol"])));
    }
    let limit = msg["limits"]["max_message_bytes"]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(MIN_MESSAGE_LIMIT);
    let server_revision = msg["api_server_revision"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(0);
    Ok(Welcome {
        max_message: limit.max(MIN_MESSAGE_LIMIT),
        server_revision,
        token: msg["client"]["reconnect_token"].as_str().map(str::to_owned),
        resumed: msg["client"]["resumed"] == true,
    })
}

/// A WebSocket that failed to open, as a control error.
pub(crate) fn upgrade_error(e: WsError) -> ControlError {
    match e {
        WsError::Http(response) => {
            let body = response.body().as_deref().unwrap_or_default();
            ControlError::Io(format!(
                "the server answered {}: {}",
                response.status(),
                String::from_utf8_lossy(body).trim()
            ))
        }
        WsError::Protocol(e) => ControlError::Incompatible(format!("not a rex server: {e}")),
        WsError::Io(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
            ControlError::Refused(format!("nothing listens at the rex server's address: {e}"))
        }
        e => ControlError::Io(format!("connect to the rex server: {e}")),
    }
}

type Reply = oneshot::Sender<Result<Value, ApiError>>;

/// The calls sent and not answered yet, by request id.
#[derive(Default)]
struct Pending(HashMap<String, Reply>);

impl Pending {
    fn settle(&mut self, id: &str, result: Result<Value, ApiError>) {
        if let Some(reply) = self.0.remove(id) {
            // The caller may have given up on it.
            let _ = reply.send(result);
        }
    }
}

struct Call {
    id: String,
    text: String,
    reply: Reply,
}

/// A connected control connection. Dropping it closes the connection.
pub struct Control {
    calls: mpsc::UnboundedSender<Call>,
    events: broadcast::Sender<ControlEvent>,
    closed: watch::Receiver<bool>,
    next_id: AtomicU64,
    max_message: usize,
    server_revision: u32,
    token: Option<String>,
    resumed: bool,
}

impl Control {
    /// Connects and shakes hands. Must run in a tokio runtime with I/O and time enabled, which
    /// then drives the connection.
    pub async fn connect(endpoint: &Endpoint) -> Result<Control, ControlError> {
        Control::connect_guarded(endpoint, (), None, LinkPolicy::LOCAL).await
    }

    /// [`Control::connect`]; `guard` is dropped once the connection has fully closed. With
    /// `token`, the reconnect token of an earlier connection, it asks the server to continue
    /// that client; [`Control::resumed`] says whether it did.
    pub(crate) async fn connect_guarded(
        endpoint: &Endpoint,
        guard: impl Send + 'static,
        token: Option<&str>,
        policy: LinkPolicy,
    ) -> Result<Control, ControlError> {
        let (_never, severed) = watch::channel(0);
        Control::connect_severable(endpoint, guard, token, policy, severed).await
    }

    /// [`Control::connect_guarded`]; a change of `severed` breaks the connection without a
    /// close frame.
    async fn connect_severable(
        endpoint: &Endpoint,
        guard: impl Send + 'static,
        token: Option<&str>,
        policy: LinkPolicy,
        mut severed: watch::Receiver<u64>,
    ) -> Result<Control, ControlError> {
        let mut ws = timeout(HANDSHAKE_WAIT, endpoint.websocket(PATH, PROTOCOL))
            .await
            .map_err(|_| ControlError::TimedOut)?
            .map_err(upgrade_error)?;
        ws.send(Message::text(hello(token)))
            .await
            .map_err(|e| ControlError::Io(e.to_string()))?;
        let welcome = timeout(HANDSHAKE_WAIT, read_welcome(&mut ws))
            .await
            .map_err(|_| ControlError::TimedOut)??;

        let (calls, call_rx) = mpsc::unbounded_channel();
        let (events, _) = broadcast::channel(EVENT_BACKLOG);
        let (closed_tx, closed) = watch::channel(false);
        let event_tx = events.clone();
        tokio::spawn(async move {
            severed.mark_unchanged();
            tokio::select! {
                () = run(ws, call_rx, event_tx, &closed_tx, policy) => {}
                // Dropped as it is: no close frame, and its calls fail as closed.
                Ok(()) = severed.changed() => {
                    closed_tx.send_replace(true);
                }
            }
            drop(guard);
        });
        Ok(Control {
            calls,
            events,
            closed,
            next_id: AtomicU64::new(1),
            max_message: welcome.max_message,
            server_revision: welcome.server_revision,
            token: welcome.token,
            resumed: welcome.resumed,
        })
    }

    /// Calls `method` and waits for its result.
    pub async fn call(&self, method: &str, payload: Value) -> Result<Value, ControlError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed).to_string();
        let text = json!({"type": "request", "id": id, "method": method, "payload": payload});
        let text = text.to_string();
        if text.len() > self.max_message {
            // Sending it would make the server drop the whole connection.
            return Err(ControlError::TooLarge);
        }
        let (reply, answer) = oneshot::channel();
        self.calls
            .send(Call { id, text, reply })
            .map_err(|_| ControlError::Closed)?;
        match timeout(CALL_WAIT, answer).await {
            Ok(Ok(result)) => result.map_err(ControlError::Api),
            Ok(Err(_)) => Err(ControlError::Closed),
            Err(_) => Err(ControlError::TimedOut),
        }
    }

    /// Calls the terminal method `name` (its short name, such as `write`) on `pane`.
    pub async fn call_terminal(
        &self,
        pane: &RexPane,
        name: &str,
        args: Value,
    ) -> Result<Value, ControlError> {
        let payload = json!({
            "session_id": pane.session(),
            "block_id": pane.block(),
            "args": args,
        });
        self.call(&format!("{TERMINAL}.{name}"), payload).await
    }

    /// The events from now on, from the sessions this connection is attached to.
    pub fn events(&self) -> broadcast::Receiver<ControlEvent> {
        self.events.subscribe()
    }

    /// The largest message the server takes, in bytes.
    pub fn max_message(&self) -> usize {
        self.max_message
    }

    /// The newest revision of the control API the server speaks; 0 when it did not say.
    pub fn server_revision(&self) -> u32 {
        self.server_revision
    }

    /// Whether this connection continued an earlier client, which stayed attached to its
    /// sessions. The events between the two connections were not heard either way.
    pub fn resumed(&self) -> bool {
        self.resumed
    }

    /// What continues this client on a later connection. Never logged.
    pub(crate) fn reconnect_token(&self) -> Option<&str> {
        self.token.as_deref()
    }

    pub fn is_closed(&self) -> bool {
        *self.closed.borrow()
    }

    /// Returns once the connection has ended.
    pub async fn closed(&self) {
        // An error means its task is gone, which ends the connection as well.
        let _ = self.closed.clone().wait_for(|closed| *closed).await;
    }
}

/// One client's control connection over time: opened when first asked for and again after it
/// drops. A later connection sends the reconnect token of the one before, so a server that
/// kept the client continues it, still attached to its sessions; a server that did not (it
/// restarted, or the client was away too long) starts a new one.
pub(crate) struct Reconnecting {
    endpoint: Endpoint,
    policy: LinkPolicy,
    slot: tokio::sync::Mutex<Slot>,
    /// The `host_id` the server must name, checked on every connection made before anything
    /// else is asked through it. `None`: any server (this machine's own).
    expected_host: Option<String>,
    /// Counts the times the connections were broken on purpose ([`Reconnecting::sever`]).
    severed: watch::Sender<u64>,
}

#[derive(Default)]
struct Slot {
    control: Option<Arc<Control>>,
    /// The newest token any welcome brought. Kept when a connection fails before its
    /// welcome: the one already held is still the one to send.
    token: Option<String>,
}

impl Reconnecting {
    pub(crate) fn new(endpoint: Endpoint, policy: LinkPolicy) -> Reconnecting {
        Reconnecting {
            endpoint,
            policy,
            slot: tokio::sync::Mutex::default(),
            expected_host: None,
            severed: watch::channel(0).0,
        }
    }

    /// Only the server that names `host_id` is talked to: a connection to any other is closed
    /// and every call fails with [`ControlError::WrongHost`].
    pub(crate) fn expecting(mut self, host_id: String) -> Reconnecting {
        self.expected_host = Some(host_id);
        self
    }

    /// Breaks the control connection, and whatever else follows [`Reconnecting::severed`],
    /// without a close frame: what a network that drops does to them.
    pub(crate) fn sever(&self) {
        self.severed.send_modify(|n| *n += 1);
    }

    /// Changes each time the connections are broken on purpose.
    pub(crate) fn severed(&self) -> watch::Receiver<u64> {
        self.severed.subscribe()
    }

    pub(crate) fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    pub(crate) fn policy(&self) -> LinkPolicy {
        self.policy
    }

    /// The connection, made first when there is none that is open. `opened` runs for a
    /// connection made here, before anyone else can call through it.
    pub(crate) async fn get(
        &self,
        guard: impl Send + 'static,
        opened: impl FnOnce(&Arc<Control>),
    ) -> Result<Arc<Control>, ControlError> {
        let mut slot = self.slot.lock().await;
        if let Some(control) = slot.control.as_ref().filter(|c| !c.is_closed()) {
            return Ok(control.clone());
        }
        let token = slot.token.as_deref();
        let severed = self.severed.subscribe();
        let control =
            Control::connect_severable(&self.endpoint, guard, token, self.policy, severed).await?;
        if let Some(expected) = &self.expected_host {
            // Asked on every connection, a continued one too: the address may now lead to
            // another machine. The token is kept either way; another server does not know it.
            let status = control.call("server.status", serde_json::json!({})).await?;
            let found = status["host_id"].as_str().filter(|id| !id.is_empty());
            if found != Some(expected.as_str()) {
                return Err(ControlError::WrongHost {
                    expected: expected.clone(),
                    found: found.map(str::to_owned),
                });
            }
        }
        let control = Arc::new(control);
        if let Some(token) = control.reconnect_token() {
            slot.token = Some(token.to_owned());
        }
        slot.control = Some(control.clone());
        opened(&control);
        Ok(control)
    }

    /// The connection last made, open or not; never makes one.
    pub(crate) async fn last(&self) -> Option<Arc<Control>> {
        self.slot.lock().await.control.clone()
    }
}

async fn read_welcome(ws: &mut WebSocket) -> Result<Welcome, ControlError> {
    loop {
        match ws.next().await {
            Some(Ok(Message::Text(text))) => return parse_welcome(&text),
            // The server closes instead of welcoming a client it cannot serve, and says why.
            Some(Ok(Message::Close(frame))) => {
                let reason = frame.map(|f| f.reason.to_string()).unwrap_or_default();
                return Err(ControlError::Incompatible(format!(
                    "the server refused the connection: {reason}"
                )));
            }
            Some(Ok(_)) => {}
            Some(Err(e)) => return Err(ControlError::Io(e.to_string())),
            None => return Err(ControlError::Closed),
        }
    }
}

/// Drives one connection until either side ends it, then fails the calls still waiting.
async fn run(
    ws: WebSocket,
    calls: mpsc::UnboundedReceiver<Call>,
    events: broadcast::Sender<ControlEvent>,
    closed: &watch::Sender<bool>,
    policy: LinkPolicy,
) {
    let pending = Arc::new(Mutex::new(Pending::default()));
    let heard = Heard::now();
    let (mut sink, mut stream) = ws.split();
    // Reads and writes run side by side, so a large write never keeps responses waiting.
    let ours = tokio::select! {
        () = read_loop(&mut stream, &pending, &events, &heard) => false,
        ours = write_loop(&mut sink, calls, &pending, &heard, policy) => ours,
    };
    closed.send_replace(true);
    lock(&pending).0.clear();
    if ours {
        // A close frame ends this client on the server at once, instead of being kept for a
        // reconnect that will not come.
        if let Ok(mut ws) = sink.reunite(stream) {
            close(&mut ws).await;
        }
    }
}

/// Closes `ws` from this side and waits briefly for the server to agree, so the close frame is
/// not lost with the connection.
pub(crate) async fn close(ws: &mut WebSocket) {
    let frame = CloseFrame {
        code: CloseCode::Normal,
        reason: "".into(),
    };
    let _ = timeout(CLOSE_WAIT, async {
        if ws.close(Some(frame)).await.is_ok() {
            while let Some(Ok(_)) = ws.next().await {}
        }
    })
    .await;
}

/// When a connection last brought anything, a pong included.
pub(crate) struct Heard(Mutex<Instant>);

impl Heard {
    pub(crate) fn now() -> Heard {
        Heard(Mutex::new(Instant::now()))
    }

    pub(crate) fn mark(&self) {
        *lock(&self.0) = Instant::now();
    }

    /// Whether the connection has been silent for longer than `policy` allows.
    pub(crate) fn silent(&self, policy: LinkPolicy) -> bool {
        lock(&self.0).elapsed() > policy.silence_limit
    }
}

/// A ticker for a connection's own pings. The first tick comes one interval from now.
pub(crate) fn ping_ticker(policy: LinkPolicy) -> tokio::time::Interval {
    let every = policy.ping_every.max(Duration::from_millis(1));
    let mut ticker = tokio::time::interval_at(Instant::now() + every, every);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    ticker
}

/// Returns when the connection ends. Reading on also answers the server's pings.
async fn read_loop(
    stream: &mut SplitStream<WebSocket>,
    pending: &Mutex<Pending>,
    events: &broadcast::Sender<ControlEvent>,
    heard: &Heard,
) {
    while let Some(Ok(msg)) = stream.next().await {
        heard.mark();
        let Message::Text(text) = msg else {
            continue;
        };
        match parse_incoming(&text) {
            Incoming::Response { id, result } => lock(pending).settle(&id, result),
            Incoming::Event(event) => {
                // Nobody has to be listening.
                let _ = events.send(event);
            }
            Incoming::Skipped => {}
        }
    }
}

/// Sends calls, and a ping now and then, until the [`Control`] is dropped (`true`), or a write
/// fails or the server has gone silent (`false`).
async fn write_loop(
    sink: &mut SplitSink<WebSocket, Message>,
    mut calls: mpsc::UnboundedReceiver<Call>,
    pending: &Mutex<Pending>,
    heard: &Heard,
    policy: LinkPolicy,
) -> bool {
    let mut ticker = ping_ticker(policy);
    loop {
        let message = tokio::select! {
            call = calls.recv() => match call {
                Some(call) => {
                    lock(pending).0.insert(call.id, call.reply);
                    Message::text(call.text)
                }
                None => return true,
            },
            _ = ticker.tick() => {
                if heard.silent(policy) {
                    return false;
                }
                Message::Ping(Vec::new().into())
            }
        };
        if sink.send(message).await.is_err() {
            return false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response(id: &str, body: &str) -> String {
        format!(r#"{{"type":"response","id":"{id}","seq":3,{body}}}"#)
    }

    /// Feeds one message to `pending` the way the read loop does.
    fn feed(pending: &mut Pending, text: &str) {
        if let Incoming::Response { id, result } = parse_incoming(text) {
            pending.settle(&id, result);
        }
    }

    // Responses find their call by id, in whatever order they come and whatever comes between.
    #[test]
    fn responses_match_their_calls_by_id() {
        let mut pending = Pending::default();
        let (tx1, mut rx1) = oneshot::channel();
        let (tx2, mut rx2) = oneshot::channel();
        pending.0.insert("1".into(), tx1);
        pending.0.insert("2".into(), tx2);
        feed(
            &mut pending,
            r#"{"type":"event","seq":1,"payload":{"type":"x"}}"#,
        );
        feed(&mut pending, &response("2", r#""payload":{"n":2}"#));
        assert!(rx1.try_recv().is_err(), "still waiting");
        assert_eq!(rx2.try_recv().unwrap(), Ok(json!({"n": 2})));
        feed(&mut pending, &response("9", r#""payload":{}"#));
        feed(&mut pending, &response("1", r#""payload":{"n":1}"#));
        assert_eq!(rx1.try_recv().unwrap(), Ok(json!({"n": 1})));
        assert!(pending.0.is_empty());
    }

    // A failed call carries `error` instead of `payload`.
    #[test]
    fn an_error_response_is_an_error() {
        let text = response(
            "4",
            r#""error":{"code":"not_found","message":"block not found","status":404}"#,
        );
        let Incoming::Response { id, result } = parse_incoming(&text) else {
            panic!("a response");
        };
        let error = result.unwrap_err();
        assert_eq!((id.as_str(), error.code.as_str()), ("4", "not_found"));
        assert_eq!(error.status, 404);
        assert_eq!(
            LinkError::from(ControlError::Api(error)),
            LinkError::NotFound
        );
        let refused = ControlError::Api(ApiError {
            code: "conflict".into(),
            message: "not attached".into(),
            status: 409,
        });
        assert_eq!(
            LinkError::from(refused),
            LinkError::Refused("not attached (409 conflict)".into())
        );
    }

    #[test]
    fn events_carry_their_name_and_payload() {
        let text = r#"{"type":"event","seq":7,"payload":{"type":"session_created","payload":{"label":"proj"}}}"#;
        assert_eq!(
            parse_incoming(text),
            Incoming::Event(ControlEvent {
                seq: 7,
                kind: "session_created".into(),
                payload: json!({"label": "proj"}),
            })
        );
    }

    // A newer server's messages and anything unreadable are passed over.
    #[test]
    fn unknown_messages_are_skipped() {
        for text in [
            r#"{"type":"later","payload":1}"#,
            r#"{"type":"event","seq":1}"#,
            r#"{"id":"1"}"#,
            "[]",
            "nonsense",
        ] {
            assert_eq!(parse_incoming(text), Incoming::Skipped, "{text}");
        }
    }

    #[test]
    fn the_welcome_must_name_the_protocol() {
        let ok = r#"{"type":"welcome","protocol":"rex.control.v1","limits":{"max_message_bytes":1048576}}"#;
        let welcome = parse_welcome(ok).unwrap();
        assert_eq!(
            (welcome.max_message, welcome.server_revision),
            (1_048_576, 0)
        );
        assert_eq!((welcome.token, welcome.resumed), (None, false));
        let revised = r#"{"type":"welcome","protocol":"rex.control.v1","limits":{"max_message_bytes":1},"api_server_revision":31}"#;
        let welcome = parse_welcome(revised).unwrap();
        assert_eq!((welcome.max_message, welcome.server_revision), (65_536, 31));
        for bad in [
            r#"{"type":"event","protocol":"rex.control.v1"}"#,
            r#"{"type":"welcome","protocol":"rex.control.v2"}"#,
            "hi",
        ] {
            assert!(
                matches!(parse_welcome(bad), Err(ControlError::Incompatible(_))),
                "{bad}"
            );
        }
    }

    #[test]
    fn the_hello_is_small_and_names_the_revision() {
        let text = hello(None);
        assert!(text.len() < 512);
        assert!(!text.contains("reconnect_token"));
        let msg: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(msg["type"], "hello");
        assert_eq!(msg["api_revision"], 31);
        assert_eq!(msg["client"]["name"], "keitora");
    }

    // A hello that continues a client carries its token and still fits.
    #[test]
    fn a_hello_can_ask_to_continue_a_client() {
        let token = "AAAAAAAAAAAAAAAAAAAAAA";
        let text = hello(Some(token));
        assert!(text.len() < 512);
        let msg: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(msg["reconnect_token"], token);
    }

    // A new client's welcome leaves `resumed` out; a continued one says so.
    #[test]
    fn the_welcome_says_whether_the_client_was_continued() {
        let fresh = r#"{"type":"welcome","protocol":"rex.control.v1","limits":{"max_message_bytes":65536},"client":{"id":"client:a","reconnect_token":"tok-1"}}"#;
        let welcome = parse_welcome(fresh).unwrap();
        assert_eq!(
            (welcome.token.as_deref(), welcome.resumed),
            (Some("tok-1"), false)
        );
        let resumed = r#"{"type":"welcome","protocol":"rex.control.v1","limits":{"max_message_bytes":65536},"client":{"id":"client:a","reconnect_token":"tok-2","resumed":true}}"#;
        let welcome = parse_welcome(resumed).unwrap();
        assert_eq!(
            (welcome.token.as_deref(), welcome.resumed),
            (Some("tok-2"), true)
        );
    }

    #[test]
    fn a_connection_is_silent_only_past_the_limit() {
        let policy = LinkPolicy {
            ping_every: Duration::from_millis(5),
            silence_limit: Duration::from_millis(40),
            resume_patience: Duration::ZERO,
        };
        let heard = Heard::now();
        assert!(!heard.silent(policy));
        std::thread::sleep(Duration::from_millis(60));
        assert!(heard.silent(policy));
        heard.mark();
        assert!(!heard.silent(policy));
    }
}
