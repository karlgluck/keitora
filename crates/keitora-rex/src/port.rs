//! [`RexPort`], the stream port, and the link it opens for one terminal.
//!
//! All sockets live on one current-thread runtime on a thread of its own, shared by every link
//! of the port. Each link is one task there. It reads the data connection all the time and runs
//! the link's calls on the control connection one after another, so input keeps its order while
//! output keeps flowing. The caller's side of a link is synchronous: `recv` waits on a channel
//! the task fills, and a message sent goes to the task over another.

use std::fmt;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc as std_mpsc, Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::runtime::Handle;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{sleep_until, timeout, Instant};
use tokio_tungstenite::tungstenite::Message;

use keitora_term::stream::{
    ClientMsg, Link, LinkError, LinkMsg, PaneId, Size, Snapshot, SnapshotReason, StreamEvent,
    StreamPort, TrySend, WireEndReason,
};

use crate::control::{
    close, ping_ticker, upgrade_error, Control, ControlError, LinkPolicy, Reconnecting,
    HANDSHAKE_WAIT, RESUME_RETRY,
};
use crate::data::{self, Geometry, Piece, Reject, Reply, RexMessage, Scanner, Splitter};
use crate::endpoint::{Endpoint, WebSocket};
use crate::lock;
use crate::reseed::Reseed;
use crate::seed;

/// How long the terminal's first size message may take after the handshake.
const FIRST_SIZE_WAIT: Duration = Duration::from_secs(10);
/// How long a requested size may take to show up in the stream before going on without it:
/// while another client owns the terminal it does not apply.
const RESIZE_WAIT: Duration = Duration::from_millis(500);
/// How often a seed is fetched again because the size changed under it.
const SEED_TRIES: u32 = 3;
/// Output kept while a seed is on its way; past this the rest waits on the server.
const HOLD_CAP: usize = 8 * 1024 * 1024;
/// How long closing connections may keep the runtime after its last user is gone.
const DRAIN_WAIT: Duration = Duration::from_secs(1);
/// Room in a request for everything around the text it types.
const REQUEST_OVERHEAD: usize = 4096;
/// The WebSocket status of a block that closed for good.
const BLOCK_CLOSED: u16 = 4000;
const STREAM_ENDED: u16 = 1000;
/// The status of a data connection the server gave up on for want of pongs: its stream waits
/// for a resume.
const GOING_AWAY: u16 = 1001;

/// One terminal on a rex server: its session and its block. As text, and so in a [`PaneId`],
/// it is `session:<uuid> block:<uuid>`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RexPane {
    session: String,
    block: String,
}

impl RexPane {
    /// `None` unless both are well-formed ids.
    pub fn new(session: &str, block: &str) -> Option<RexPane> {
        (is_id(session, "session:") && is_id(block, "block:")).then(|| RexPane {
            session: session.to_owned(),
            block: block.to_owned(),
        })
    }

    pub fn parse(text: &str) -> Option<RexPane> {
        let (session, block) = text.split_once(' ')?;
        RexPane::new(session, block)
    }

    /// The session's id, `session:` included.
    pub fn session(&self) -> &str {
        &self.session
    }

    /// The block's id, `block:` included.
    pub fn block(&self) -> &str {
        &self.block
    }

    pub fn pane_id(&self) -> PaneId {
        PaneId(self.to_string())
    }
}

impl fmt::Display for RexPane {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.session, self.block)
    }
}

fn is_id(text: &str, prefix: &str) -> bool {
    text.strip_prefix(prefix).is_some_and(|uuid| {
        uuid.len() == 36
            && uuid.bytes().enumerate().all(|(i, b)| match i {
                8 | 13 | 18 | 23 => b == b'-',
                _ => b.is_ascii_hexdigit(),
            })
    })
}

/// What went wrong on a port's links without ending them.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RexDiagnostics {
    /// Inputs dropped because they were not UTF-8, which the server cannot be sent.
    pub dropped_inputs: u64,
    /// Input and resize calls the server did not carry out.
    pub failed_calls: u64,
    pub last_error: Option<String>,
}

#[derive(Default)]
struct Diagnostics(Mutex<RexDiagnostics>);

impl Diagnostics {
    fn dropped_input(&self) {
        let mut d = lock(&self.0);
        d.dropped_inputs += 1;
        d.last_error = Some("dropped input that is not UTF-8".to_owned());
    }

    fn failed_call(&self, name: &str, e: &ControlError) {
        let mut d = lock(&self.0);
        d.failed_calls += 1;
        d.last_error = Some(format!("{name}: {e}"));
    }
}

/// Held by every task that has a connection to close; the runtime waits for them to go.
pub(crate) type Alive = mpsc::Sender<()>;

/// The runtime thread. It ends once the port and every link are gone and their connections
/// are closed.
pub(crate) struct Runtime {
    pub(crate) handle: Handle,
    pub(crate) alive: Alive,
    _stop: oneshot::Sender<()>,
}

impl Runtime {
    pub(crate) fn start() -> io::Result<Arc<Runtime>> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()?;
        let handle = rt.handle().clone();
        let (stop, stopped) = oneshot::channel::<()>();
        let (alive, mut all_gone) = mpsc::channel::<()>(1);
        std::thread::Builder::new()
            .name("keitora-rex".to_owned())
            .spawn(move || {
                rt.block_on(async {
                    let _ = stopped.await;
                    let _ = timeout(DRAIN_WAIT, all_gone.recv()).await;
                });
                rt.shutdown_background();
            })?;
        Ok(Arc::new(Runtime {
            handle,
            alive,
            _stop: stop,
        }))
    }
}

/// What a port's links share.
struct Shared {
    /// The one control connection, opened by the first link and again after it drops.
    connection: Reconnecting,
    diagnostics: Diagnostics,
}

impl Shared {
    async fn control(&self, alive: &Alive) -> Result<Arc<Control>, ControlError> {
        self.connection.get(alive.clone(), |_| {}).await
    }
}

/// Opens stream links to the terminals of one rex server. A pane is named by a [`RexPane`].
pub struct RexPort {
    shared: Arc<Shared>,
    /// Started by the first `open`.
    runtime: Mutex<Option<Arc<Runtime>>>,
}

impl RexPort {
    /// A port to the server at `endpoint`, its links kept up the way its kind of endpoint
    /// asks ([`Endpoint::policy`]).
    pub fn new(endpoint: Endpoint) -> RexPort {
        let policy = endpoint.policy();
        RexPort::with_policy(endpoint, policy)
    }

    /// A port that opens terminals only on the server naming `host_id`
    /// ([`crate::RexClient::for_host`]).
    pub fn for_host(endpoint: Endpoint, host_id: &str) -> RexPort {
        let policy = endpoint.policy();
        RexPort {
            shared: Arc::new(Shared {
                connection: Reconnecting::new(endpoint, policy).expecting(host_id.to_owned()),
                diagnostics: Diagnostics::default(),
            }),
            runtime: Mutex::new(None),
        }
    }

    /// A port whose links keep their connections up the way `policy` says.
    pub fn with_policy(endpoint: Endpoint, policy: LinkPolicy) -> RexPort {
        RexPort {
            shared: Arc::new(Shared {
                connection: Reconnecting::new(endpoint, policy),
                diagnostics: Diagnostics::default(),
            }),
            runtime: Mutex::new(None),
        }
    }

    /// Breaks the control connection and every link's data connection without a close frame,
    /// as a network that drops does. The server keeps the client and its streams for a
    /// while, and the links take them up again. For tests of that path.
    #[doc(hidden)]
    pub fn drop_connections(&self) {
        self.shared.connection.sever();
    }

    pub fn diagnostics(&self) -> RexDiagnostics {
        lock(&self.shared.diagnostics.0).clone()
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
}

impl StreamPort for RexPort {
    /// The history window is not used: a Snapshot carries the scrollback there is, up to a
    /// size of its own.
    fn open(
        &self,
        pane: &PaneId,
        size: Size,
        _history_rows: u16,
    ) -> Result<Box<dyn Link>, LinkError> {
        let pane = RexPane::parse(&pane.0).ok_or(LinkError::NotFound)?;
        let rt = self
            .runtime()
            .map_err(|e| LinkError::Io(format!("start the rex client: {e}")))?;
        let (opened_tx, opened) = std_mpsc::channel();
        let (out, received) = std_mpsc::channel();
        let (sender, commands) = mpsc::unbounded_channel();
        let (cancel, cancelled) = oneshot::channel();
        let shared = self.shared.clone();
        let alive = rt.alive.clone();
        rt.handle.spawn(async move {
            match connect(&shared, &alive, &pane).await {
                Ok((control, ws, welcome)) => {
                    let _ = opened_tx.send(Ok(()));
                    let task = LinkTask {
                        shared: &shared,
                        alive: &alive,
                        control,
                        pane: &pane,
                        diagnostics: &shared.diagnostics,
                        outbox: Outbox::new(out),
                        stream: Resumable {
                            token: welcome.token,
                            nonce: welcome.nonce,
                            window: Duration::from_millis(u64::from(welcome.resume_window_ms)),
                            received: 0,
                        },
                    };
                    task.run(ws, size, commands, cancelled).await;
                }
                Err(e) => {
                    let _ = opened_tx.send(Err(e));
                }
            }
            drop(alive);
        });
        opened.recv().unwrap_or(Err(LinkError::Closed))?;
        Ok(Box::new(RexLink {
            received: Mutex::new(received),
            sender,
            closed: AtomicBool::new(false),
            cancel: Mutex::new(Some(cancel)),
            _runtime: rt,
        }))
    }
}

/// Opens the data connection to `pane`, up to and including its handshake.
async fn connect(
    shared: &Shared,
    alive: &Alive,
    pane: &RexPane,
) -> Result<(Arc<Control>, WebSocket, data::Welcome), LinkError> {
    let control = shared.control(alive).await?;
    // Only an attached connection gets tickets. Attaching again changes nothing.
    control
        .call("session.attach", json!({"session_id": pane.session()}))
        .await?;
    let payload = json!({
        "session_id": pane.session(),
        "block_id": pane.block(),
        "data_ref_id": data::DATA_REF,
        "subprotocol": data::PROTOCOL,
    });
    let reply = control.call("data.connect", payload).await?;
    let ticket = reply["ticket"]
        .as_str()
        .and_then(data::decode_ticket)
        .ok_or_else(|| LinkError::Incompatible("the server's ticket is malformed".to_owned()))?;

    let (ws, answer) = data_connection(shared.connection.endpoint(), data::encode_hello(&ticket))
        .await
        .map_err(|e| match e {
            Unopened::Unreachable(e) => e,
            Unopened::Unanswered(text) => LinkError::Io(text),
        })?;
    match answer {
        Reply::Welcome(welcome) => Ok((control, ws, welcome)),
        Reply::Reject(reject) => Err(refusal(reject)),
    }
}

/// Why a data connection got no answer to its first message.
enum Unopened {
    /// No WebSocket could be opened at the endpoint.
    Unreachable(LinkError),
    /// The connection was made and then failed, or brought something else than an answer.
    Unanswered(String),
}

/// Opens a data connection and sends `first`, a HELLO or a RESUME: the connection and the
/// server's answer to it.
async fn data_connection(
    endpoint: &Endpoint,
    first: Vec<u8>,
) -> Result<(WebSocket, Reply), Unopened> {
    let late = || "the data connection's handshake timed out".to_owned();
    let mut ws = timeout(
        HANDSHAKE_WAIT,
        endpoint.websocket(data::PATH, data::PROTOCOL),
    )
    .await
    .map_err(|_| Unopened::Unreachable(LinkError::Io(late())))?
    .map_err(|e| Unopened::Unreachable(upgrade_error(e).into()))?;
    let answer = timeout(HANDSHAKE_WAIT, handshake(&mut ws, first))
        .await
        .map_err(|_| Unopened::Unanswered(late()))?
        .map_err(Unopened::Unanswered)?;
    Ok((ws, answer))
}

async fn handshake(ws: &mut WebSocket, first: Vec<u8>) -> Result<Reply, String> {
    let io = |e: tokio_tungstenite::tungstenite::Error| e.to_string();
    ws.send(Message::binary(first)).await.map_err(io)?;
    loop {
        match ws.next().await {
            Some(Ok(Message::Binary(msg))) => {
                return data::decode_reply(&msg).ok_or_else(|| {
                    "unknown answer to the data connection's first message".to_owned()
                });
            }
            Some(Ok(Message::Close(_))) | None => {
                return Err("the server closed the data connection during its handshake".into())
            }
            Some(Ok(_)) => {}
            Some(Err(e)) => return Err(io(e)),
        }
    }
}

fn refusal(reject: Reject) -> LinkError {
    match reject {
        Reject::UnknownTicket | Reject::Unavailable => LinkError::NotFound,
        other => LinkError::Refused(other.describe()),
    }
}

/// What resumes a stream whose connection dropped.
struct Resumable {
    /// The token of the latest welcome.
    token: [u8; 16],
    /// Marks rex's messages in the stream; a resumed stream keeps it.
    nonce: u64,
    /// How long the server keeps the stream after its connection drops.
    window: Duration,
    /// Every stream byte taken off any of its connections, the count a resume must name
    /// exactly.
    received: u64,
}

/// What a try to resume came to.
enum Resumed {
    Yes(Box<WebSocket>),
    /// The server could not be reached: worth another try while patience lasts.
    Unreachable,
    /// The server refused, or the stream it offers is not this one: only a new stream will do.
    No,
}

/// The caller's end of one link.
struct RexLink {
    /// Only the reader thread receives, so the lock is never contended.
    received: Mutex<std_mpsc::Receiver<LinkMsg>>,
    sender: mpsc::UnboundedSender<ClientMsg>,
    closed: AtomicBool,
    cancel: Mutex<Option<oneshot::Sender<()>>>,
    /// Keeps the link's task running after the port is gone.
    _runtime: Arc<Runtime>,
}

impl RexLink {
    /// Hands `msg` to the link's task, or gives it back if the link has ended.
    fn hand_over(&self, msg: ClientMsg) -> Result<(), ClientMsg> {
        if self.closed.load(Ordering::Acquire) {
            return Err(msg);
        }
        self.sender.send(msg).map_err(|e| e.0)
    }
}

impl Link for RexLink {
    fn recv(&self) -> Result<LinkMsg, LinkError> {
        // The task drops its end when the link ends, which wakes this.
        let msg = lock(&self.received).recv();
        if self.closed.load(Ordering::Acquire) {
            return Err(LinkError::Closed);
        }
        msg.map_err(|_| LinkError::Closed)
    }

    fn send(&self, msg: ClientMsg) -> Result<(), LinkError> {
        self.hand_over(msg).map_err(|_| LinkError::Closed)
    }

    /// Handing a message over never waits, so it always goes at once.
    fn try_send(&self, msg: ClientMsg) -> TrySend {
        match self.hand_over(msg) {
            Ok(()) => TrySend::Sent,
            Err(msg) => TrySend::Failed(msg, LinkError::Closed),
        }
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Release);
        // The task ends on the dropped sender.
        lock(&self.cancel).take();
    }
}

impl Drop for RexLink {
    fn drop(&mut self) {
        self.close();
    }
}

/// The messages to the caller, and the ones held back while a Snapshot that must come before
/// them is on its way.
struct Outbox {
    out: std_mpsc::Sender<LinkMsg>,
    held: Option<Vec<LinkMsg>>,
    held_bytes: usize,
    /// The Stream offset after the last output taken.
    offset: u64,
    scanner: Scanner,
    /// The first message held back repeats output delivered already.
    repeats: bool,
    /// Output came since the hold: the Snapshot may have it already.
    contended: bool,
    /// The last Snapshot was of the alternate screen, so the model has no primary one.
    primary_missing: bool,
    /// Output held back leaves the alternate screen.
    held_leaves_alt: bool,
}

impl Outbox {
    /// Holding from the start: the first message is the Snapshot.
    fn new(out: std_mpsc::Sender<LinkMsg>) -> Outbox {
        Outbox {
            out,
            held: Some(Vec::new()),
            held_bytes: 0,
            offset: 0,
            scanner: Scanner::default(),
            repeats: false,
            contended: false,
            primary_missing: false,
            held_leaves_alt: false,
        }
    }

    fn put(&mut self, msg: LinkMsg) {
        match &mut self.held {
            Some(held) => held.push(msg),
            // The caller is gone only when the link is being closed.
            None => drop(self.out.send(msg)),
        }
    }

    /// Takes program output; whether it goes to a primary screen the model does not have.
    fn bytes(&mut self, offset: u64, bytes: Vec<u8>) -> bool {
        let leaves_alt = self.scanner.feed(&bytes);
        self.offset = offset + bytes.len() as u64;
        let held = self.held.is_some();
        if held {
            self.held_bytes += bytes.len();
            self.contended = true;
            self.held_leaves_alt |= leaves_alt;
        }
        self.put(LinkMsg::Bytes { offset, bytes });
        // For held output, the Snapshot on its way decides.
        !held && leaves_alt && self.primary_missing
    }

    fn resize(&mut self, g: Geometry) {
        self.put(LinkMsg::Event {
            offset: self.offset,
            event: StreamEvent::Resize {
                cols: g.cols,
                rows: g.rows,
                cell_width_px: g.cell_width_px,
                cell_height_px: g.cell_height_px,
            },
        });
    }

    /// Holds messages back from here on and returns the offset for the Snapshot they wait for.
    /// If output was cut inside an escape sequence, that sequence is repeated after the
    /// Snapshot: its first bytes went to a parser the Snapshot starts over.
    fn hold(&mut self) -> u64 {
        if self.held.is_none() {
            let again = self.scanner.unfinished().to_vec();
            self.contended = false;
            self.held_leaves_alt = false;
            self.repeats = !again.is_empty();
            let offset = self.offset - again.len() as u64;
            self.held_bytes = again.len();
            self.held = Some(if again.is_empty() {
                Vec::new()
            } else {
                vec![LinkMsg::Bytes {
                    offset,
                    bytes: again,
                }]
            });
            return offset;
        }
        self.offset
    }

    /// Delivers the Snapshot, then the output held back for it. The Snapshot is of the size the
    /// held size changes led to, so they are dropped, unless one came too late for it.
    ///
    /// Returns whether the screen may be wrong now: output came that the Snapshot may have
    /// already, or that goes to a primary screen the Snapshot lacks. A size change is no such
    /// doubt: a rendering of another size is fetched again before it gets here.
    fn release(&mut self, snapshot: Snapshot) -> bool {
        let held = self.held.take().unwrap_or_default();
        self.held_bytes = 0;
        self.repeats = false;
        self.primary_missing = snapshot.state().primary_omitted;
        let size = (snapshot.cols, snapshot.rows);
        self.put(LinkMsg::Snapshot(snapshot));
        let mut latest = None;
        for msg in held {
            match msg {
                LinkMsg::Event { event, .. } => latest = Some(event),
                msg => self.put(msg),
            }
        }
        if let Some(event @ StreamEvent::Resize { cols, rows, .. }) = latest {
            if (cols, rows) != size {
                self.put(LinkMsg::Event {
                    offset: self.offset,
                    event,
                });
            }
        }
        self.contended || (self.held_leaves_alt && self.primary_missing)
    }

    /// The Snapshot is not coming: the stream goes on from where it was held.
    fn abandon(&mut self) {
        let held = self.held.take().unwrap_or_default();
        self.held_bytes = 0;
        for msg in held
            .into_iter()
            .skip(usize::from(std::mem::take(&mut self.repeats)))
        {
            self.put(msg);
        }
    }

    /// The last message, delivered whether or not a Snapshot is still owed.
    fn end(&mut self, reason: WireEndReason) {
        self.held = None;
        self.put(LinkMsg::Ended(reason));
    }

    fn is_full(&self) -> bool {
        self.held_bytes >= HOLD_CAP
    }
}

/// What a finished call means to the link.
enum Done {
    Seeded(Result<Box<Snapshot>, ControlError>),
    Called,
}

type Job<'a> = Pin<Box<dyn Future<Output = Done> + Send + 'a>>;

/// One link's task.
struct LinkTask<'a> {
    shared: &'a Shared,
    alive: &'a Alive,
    /// The control connection the link's calls go through: replaced when it drops and the
    /// server continues this client on a new one.
    control: Arc<Control>,
    pane: &'a RexPane,
    diagnostics: &'a Diagnostics,
    outbox: Outbox,
    stream: Resumable,
}

impl<'a> LinkTask<'a> {
    /// Runs the link until either side ends it, then closes its connection.
    async fn run(
        mut self,
        mut ws: WebSocket,
        size: Size,
        commands: mpsc::UnboundedReceiver<ClientMsg>,
        cancelled: oneshot::Receiver<()>,
    ) {
        if let Some(reason) = self.drive(&mut ws, size, commands, cancelled).await {
            self.outbox.end(reason);
        }
        // Wakes a blocked `recv` before the close handshake, not after.
        drop(self.outbox);
        // Without a close frame the server would keep the stream for a client that resumes.
        close(&mut ws).await;
    }

    /// Goes on with the stream on a new data connection, from the first byte not yet
    /// received. `false` when only a new stream will do: the server refused, or could not be
    /// reached for as long as the link's patience and the server's own window last.
    async fn resume(&mut self, ws: &mut WebSocket) -> bool {
        let patience = (self.shared.connection.policy().resume_patience).min(self.stream.window);
        let started = Instant::now();
        loop {
            match self.try_resume().await {
                Resumed::Yes(new) => {
                    // The old connection goes without a close frame: one would end the stream.
                    *ws = *new;
                    return true;
                }
                Resumed::No => return false,
                Resumed::Unreachable => {}
            }
            if started.elapsed() + RESUME_RETRY > patience {
                return false;
            }
            tokio::time::sleep(RESUME_RETRY).await;
        }
    }

    async fn try_resume(&mut self) -> Resumed {
        let first = data::encode_resume(&self.stream.token, self.stream.received);
        match data_connection(self.shared.connection.endpoint(), first).await {
            Ok((ws, Reply::Welcome(welcome))) if welcome.nonce == self.stream.nonce => {
                self.stream.token = welcome.token;
                self.stream.window = Duration::from_millis(u64::from(welcome.resume_window_ms));
                Resumed::Yes(Box::new(ws))
            }
            Ok(_) | Err(Unopened::Unanswered(_)) => Resumed::No,
            Err(Unopened::Unreachable(_)) => Resumed::Unreachable,
        }
    }

    /// Takes up the control connection again after it dropped. `false` unless the server
    /// continued this client on the new one: a new client's streams are new ones too.
    async fn regain(&mut self) -> bool {
        let patience = self.shared.connection.policy().resume_patience;
        let started = Instant::now();
        loop {
            match self.shared.control(self.alive).await {
                Ok(control) => {
                    let resumed = control.resumed();
                    self.control = control;
                    return resumed;
                }
                Err(_) if started.elapsed() + RESUME_RETRY <= patience => {
                    tokio::time::sleep(RESUME_RETRY).await;
                }
                Err(_) => return false,
            }
        }
    }

    /// Returns why the server ended the stream; `None` if the link dropped or was closed here.
    async fn drive(
        &mut self,
        ws: &mut WebSocket,
        size: Size,
        mut commands: mpsc::UnboundedReceiver<ClientMsg>,
        mut cancelled: oneshot::Receiver<()>,
    ) -> Option<WireEndReason> {
        let policy = self.shared.connection.policy();
        let mut ticker = ping_ticker(policy);
        // When the data connection last brought anything, and whether it has dropped.
        let mut heard = Instant::now();
        let mut broken = false;
        let mut severed = self.shared.connection.severed();
        let mut splitter = Splitter::new(self.stream.nonce);
        let (size_tx, size_rx) = watch::channel(None::<Geometry>);
        let mut epoch = 0;
        let mut reseed = Reseed::default();
        // The one call under way, and what for if it fetches a seed.
        let mut job: Option<Job<'a>> = None;
        let mut seeding = None;
        let mut ending = None;
        let no_size = tokio::time::sleep(FIRST_SIZE_WAIT);
        tokio::pin!(no_size);
        loop {
            // The program's last output still gets its Snapshot if one is on its way or owed.
            // Nothing more is printed then, so there is no quiet to wait for.
            let owed = reseed.due();
            let exited = ending == Some(WireEndReason::PaneExited);
            if ending.is_some() && seeding.is_none() && !(exited && owed.is_some()) {
                return ending;
            }
            if self.control.is_closed() {
                let regained = tokio::select! {
                    _ = &mut cancelled => return None,
                    regained = self.regain() => regained,
                };
                if !regained {
                    return None;
                }
            }
            if broken {
                let resumed = tokio::select! {
                    _ = &mut cancelled => return None,
                    resumed = self.resume(ws) => resumed,
                };
                if !resumed {
                    return None;
                }
                broken = false;
                heard = Instant::now();
            }
            let control = self.control.clone();
            let ready = size_tx.borrow().is_some();
            let reseed_at = owed.filter(|_| !exited).unwrap_or_else(Instant::now);
            // A connection nobody reads brings nothing: its silence says nothing.
            let reading = ending.is_none() && !self.outbox.is_full();
            if !reading {
                heard = Instant::now();
            }
            tokio::select! {
                _ = &mut cancelled => return None,
                () = control.closed() => {}
                Ok(()) = severed.changed() => broken = true,
                () = &mut no_size, if !ready => return None,
                _ = ticker.tick(), if reading => {
                    let silent = heard.elapsed() > policy.silence_limit;
                    broken = silent || ws.send(Message::Ping(Vec::new().into())).await.is_err();
                }
                msg = ws.next(), if reading => {
                    heard = Instant::now();
                    let pieces = match msg {
                        Some(Ok(Message::Binary(bytes))) => {
                            self.stream.received += bytes.len() as u64;
                            splitter.push(&bytes)
                        }
                        Some(Ok(Message::Close(frame))) => {
                            match frame.map(|f| u16::from(f.code)) {
                                Some(BLOCK_CLOSED) => ending = Some(WireEndReason::PaneNotFound),
                                Some(STREAM_ENDED) => ending = Some(WireEndReason::Detached),
                                // Refused when the server is the one that ended the stream.
                                Some(GOING_AWAY) => broken = true,
                                _ => return None,
                            }
                            continue;
                        }
                        Some(Ok(_)) => continue,
                        Some(Err(_)) | None => {
                            broken = true;
                            continue;
                        }
                    };
                    for piece in pieces {
                        match piece {
                            Piece::Bytes { offset, bytes } => {
                                let now = Instant::now();
                                reseed.output(now);
                                if self.outbox.bytes(offset, bytes) {
                                    reseed.want(now);
                                }
                            }
                            Piece::Message(RexMessage::Resize(geometry)) => {
                                let first = size_tx.send_replace(Some(geometry)).is_none();
                                if first {
                                    let offset = self.outbox.hold();
                                    epoch += 1;
                                    seeding = Some(SnapshotReason::Subscribe);
                                    job = Some(self.open(size, size_rx.clone(), offset, epoch));
                                } else {
                                    self.outbox.resize(geometry);
                                }
                            }
                            Piece::Message(RexMessage::ChildExited) => {
                                ending = Some(WireEndReason::PaneExited);
                            }
                            Piece::Message(RexMessage::Unknown) => {}
                        }
                    }
                }
                done = async { job.as_mut().expect("guarded").await }, if job.is_some() => {
                    job = None;
                    match done {
                        Done::Seeded(Ok(snapshot)) => {
                            if self.outbox.release(*snapshot) {
                                reseed.want(Instant::now());
                            } else {
                                reseed.settled();
                            }
                        }
                        // The caller did not ask for this one and can do without.
                        Done::Seeded(Err(_)) if seeding == Some(SnapshotReason::Invalidated) => {
                            self.outbox.abandon();
                            reseed.settled();
                        }
                        // Nothing after a missing Snapshot can be shown: open afresh.
                        Done::Seeded(Err(_)) => return ending,
                        Done::Called => {}
                    }
                    seeding = None;
                }
                () = sleep_until(reseed_at), if owed.is_some() && job.is_none() => {
                    reseed.started();
                    let offset = self.outbox.hold();
                    epoch += 1;
                    let reason = SnapshotReason::Invalidated;
                    seeding = Some(reason);
                    job = Some(self.seed(size_rx.clone(), offset, reason, epoch));
                }
                msg = commands.recv(), if ready && job.is_none() && ending.is_none() => match msg {
                    Some(ClientMsg::Input(bytes)) => job = Some(self.input(bytes)),
                    Some(ClientMsg::Resize(size)) => job = Some(self.resize(size)),
                    Some(ClientMsg::SnapshotRequest { .. }) => {
                        // This one does for a fetch that is owed too, and has tries of its own.
                        reseed.settled();
                        let offset = self.outbox.hold();
                        epoch += 1;
                        let reason = SnapshotReason::Requested;
                        seeding = Some(reason);
                        job = Some(self.seed(size_rx.clone(), offset, reason, epoch));
                    }
                    // Never asked for: a Snapshot says there is no older history.
                    Some(ClientMsg::HistoryRequest { .. }) => {}
                    Some(ClientMsg::Detach) | None => return None,
                },
            }
        }
    }

    /// The first thing a link does: take the size it was opened with, then the first Snapshot.
    fn open(
        &self,
        size: Size,
        mut sizes: watch::Receiver<Option<Geometry>>,
        offset: u64,
        epoch: u32,
    ) -> Job<'a> {
        let is_size = move |g: &Option<Geometry>| {
            g.is_some_and(|g| (g.cols, g.rows) == (size.cols, size.rows))
        };
        let differs = !is_size(&sizes.borrow());
        let resize = differs.then(|| self.resize(size));
        let seed = self.seed(sizes.clone(), offset, SnapshotReason::Subscribe, epoch);
        Box::pin(async move {
            if let Some(resize) = resize {
                resize.await;
                let _ = timeout(RESIZE_WAIT, sizes.wait_for(is_size)).await;
            }
            seed.await
        })
    }

    /// Fetches the screen as it is now and makes it a Snapshot.
    fn seed(
        &self,
        sizes: watch::Receiver<Option<Geometry>>,
        offset: u64,
        reason: SnapshotReason,
        epoch: u32,
    ) -> Job<'a> {
        let (control, pane) = (self.control.clone(), self.pane);
        Box::pin(async move {
            let mut tries = 0;
            let (rendering, geometry) = loop {
                tries += 1;
                let before = *sizes.borrow();
                let rendering = match seed::fetch(&control, pane).await {
                    Ok(rendering) => rendering,
                    Err(e) => return Done::Seeded(Err(e)),
                };
                // A rendering made at another size would wrap wrongly.
                let after = *sizes.borrow();
                match after {
                    Some(geometry) if after == before || tries == SEED_TRIES => {
                        break (rendering, geometry)
                    }
                    _ => {}
                }
            };
            // Replaying a long scrollback takes a while: not on the thread all links share.
            let built = tokio::task::spawn_blocking(move || {
                Box::new(seed::snapshot(&rendering, geometry, offset, reason, epoch))
            });
            Done::Seeded(built.await.map_err(|e| ControlError::Io(e.to_string())))
        })
    }

    fn resize(&self, size: Size) -> Job<'a> {
        self.call(
            "resize",
            vec![json!({"columns": size.cols, "rows": size.rows})],
        )
    }

    fn input(&self, bytes: Vec<u8>) -> Job<'a> {
        let Ok(text) = String::from_utf8(bytes) else {
            self.diagnostics.dropped_input();
            return Box::pin(async { Done::Called });
        };
        let limit = self.control.max_message() - REQUEST_OVERHEAD;
        let calls = json_chunks(&text, limit)
            .map(|chunk| json!({"data": chunk}))
            .collect();
        self.call("write", calls)
    }

    /// Calls the terminal method `name` once for each of `calls`, in order. A failure is
    /// counted and stops the rest.
    fn call(&self, name: &'static str, calls: Vec<Value>) -> Job<'a> {
        let (control, pane, diagnostics) = (self.control.clone(), self.pane, self.diagnostics);
        Box::pin(async move {
            for args in calls {
                if let Err(e) = control.call_terminal(pane, name, args).await {
                    diagnostics.failed_call(name, &e);
                    break;
                }
            }
            Done::Called
        })
    }
}

/// Cuts `text` between characters into parts of at most `limit` bytes as JSON strings: a
/// request over the server's message limit would end the control connection.
fn json_chunks(text: &str, limit: usize) -> impl Iterator<Item = &str> {
    let mut rest = text;
    std::iter::from_fn(move || {
        let mut size = 0;
        let end = rest
            .char_indices()
            .find(|&(i, c)| {
                size += json_len(c);
                size > limit && i > 0
            })
            .map_or(rest.len(), |(i, _)| i);
        let (chunk, after) = rest.split_at(end);
        rest = after;
        (!chunk.is_empty()).then_some(chunk)
    })
}

/// The bytes `c` takes at most in a JSON string.
fn json_len(c: char) -> usize {
    match c {
        '"' | '\\' => 2,
        '\0'..='\x1f' => 6,
        c => c.len_utf8(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use keitora_term::stream::SnapshotPayload;

    const SESSION: &str = "session:00000000-0000-7000-8000-00000000000a";
    const BLOCK: &str = "block:00000000-0000-7000-8000-00000000000b";

    #[test]
    fn a_pane_prints_as_it_parses() {
        let text = format!("{SESSION} {BLOCK}");
        let pane = RexPane::parse(&text).unwrap();
        assert_eq!((pane.session(), pane.block()), (SESSION, BLOCK));
        assert_eq!(pane.to_string(), text);
        assert_eq!(pane.pane_id(), PaneId(text));
    }

    #[test]
    fn a_malformed_pane_is_not_found() {
        let port = RexPort::new(Endpoint::Unix("/tmp/none.sock".into()));
        for bad in [
            String::new(),
            "w1:p1".to_owned(),
            SESSION.to_owned(),
            format!("{BLOCK} {SESSION}"),
            format!("{SESSION}  {BLOCK}"),
            format!("{SESSION} {BLOCK} "),
            format!("{SESSION} block:proj"),
        ] {
            assert_eq!(RexPane::parse(&bad), None, "{bad:?}");
            let opened = port.open(&PaneId(bad), Size::new(80, 24), 0);
            assert_eq!(opened.err(), Some(LinkError::NotFound));
        }
    }

    #[test]
    fn rejects_say_whether_the_pane_is_gone() {
        assert_eq!(refusal(Reject::UnknownTicket), LinkError::NotFound);
        assert_eq!(refusal(Reject::Unavailable), LinkError::NotFound);
        for other in [
            Reject::AlreadyConnected,
            Reject::LimitReached,
            Reject::Malformed,
            Reject::ServerFailed,
            Reject::WrongSubprotocol,
            Reject::Other(9),
        ] {
            assert_eq!(refusal(other), LinkError::Refused(other.describe()));
        }
    }

    // No part is over the limit as JSON, no character is cut, and nothing is lost.
    #[test]
    fn long_input_is_cut_between_characters() {
        let text = "ab\x1b[A\u{e9}\u{1f600}\"\\\r\n".repeat(20);
        for limit in [6, 7, 16, 100] {
            let chunks: Vec<&str> = json_chunks(&text, limit).collect();
            assert_eq!(chunks.concat(), text);
            for chunk in chunks {
                let json = serde_json::to_string(chunk).unwrap();
                assert!(json.len() - 2 <= limit, "{json} over {limit}");
            }
        }
        assert_eq!(json_chunks("short", 100).collect::<Vec<_>>(), ["short"]);
        assert_eq!(json_chunks("", 100).count(), 0);
    }

    fn outbox() -> (Outbox, std_mpsc::Receiver<LinkMsg>) {
        let (tx, rx) = std_mpsc::channel();
        (Outbox::new(tx), rx)
    }

    fn a_snapshot(offset: u64) -> Snapshot {
        let rendering = seed::Rendering::default();
        let geometry = Geometry {
            cols: 80,
            rows: 24,
            cell_width_px: 0,
            cell_height_px: 0,
        };
        seed::snapshot(&rendering, geometry, offset, SnapshotReason::Subscribe, 1)
    }

    fn bytes(offset: u64, bytes: &[u8]) -> LinkMsg {
        LinkMsg::Bytes {
            offset,
            bytes: bytes.to_vec(),
        }
    }

    // Output that arrives before its Snapshot follows it, and a Snapshot asked for in the
    // middle of an escape sequence starts at that sequence, so it is never cut in two.
    #[test]
    fn held_output_follows_its_snapshot_whole() {
        let (mut outbox, rx) = outbox();
        assert_eq!(outbox.hold(), 0);
        outbox.bytes(0, b"one".to_vec());
        assert_eq!(rx.try_iter().count(), 0, "nothing before the Snapshot");
        outbox.release(a_snapshot(0));
        outbox.bytes(3, b"two\x1b[3".to_vec());
        assert_eq!(outbox.hold(), 6);
        outbox.bytes(9, b"1mred".to_vec());
        outbox.release(a_snapshot(6));
        let expected = [
            LinkMsg::Snapshot(a_snapshot(0)),
            bytes(0, b"one"),
            bytes(3, b"two\x1b[3"),
            LinkMsg::Snapshot(a_snapshot(6)),
            bytes(6, b"\x1b[3"),
            bytes(9, b"1mred"),
        ];
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), expected);
    }

    // Size changes held back are in the Snapshot already, except one it came too early for.
    #[test]
    fn a_size_change_the_snapshot_missed_follows_it() {
        let size = |cols| Geometry {
            cols,
            rows: 24,
            cell_width_px: 0,
            cell_height_px: 0,
        };
        for (last, events) in [(80, 0), (90, 1)] {
            let (mut outbox, rx) = outbox();
            outbox.resize(size(100));
            outbox.resize(size(last));
            outbox.bytes(0, b"text".to_vec());
            outbox.release(a_snapshot(0));
            let msgs: Vec<_> = rx.try_iter().collect();
            assert_eq!(
                msgs[..2],
                [LinkMsg::Snapshot(a_snapshot(0)), bytes(0, b"text")]
            );
            assert_eq!(msgs.len(), 2 + events);
            if let Some(event) = msgs.get(2) {
                assert!(matches!(
                    event,
                    LinkMsg::Event {
                        offset: 4,
                        event: StreamEvent::Resize { cols: 90, .. }
                    }
                ));
            }
        }
    }

    fn alt_snapshot(offset: u64) -> Snapshot {
        let mut snapshot = a_snapshot(offset);
        let SnapshotPayload::VtReplay { state, .. } = &mut snapshot.payload;
        state.primary_omitted = true;
        snapshot
    }

    // Only new output makes a Snapshot doubtful, not a size change or a repeated sequence.
    #[test]
    fn a_snapshot_is_in_doubt_after_output_came_with_it() {
        let (mut outbox, _rx) = outbox();
        assert!(!outbox.release(a_snapshot(0)));
        outbox.bytes(0, b"\x1b[3".to_vec());
        outbox.hold();
        outbox.resize(Geometry {
            cols: 80,
            rows: 24,
            cell_width_px: 0,
            cell_height_px: 0,
        });
        assert!(!outbox.release(a_snapshot(0)));
        outbox.hold();
        outbox.bytes(3, b"1m".to_vec());
        assert!(outbox.release(a_snapshot(0)));
    }

    // Leaving the alternate screen matters only after a Snapshot of it.
    #[test]
    fn the_primary_screen_is_missed_after_an_alternate_snapshot() {
        let leave = || b"\x1b[?1049l".to_vec();
        let (mut outbox, _rx) = outbox();
        outbox.release(a_snapshot(0));
        assert!(!outbox.bytes(0, leave()));
        outbox.hold();
        outbox.release(alt_snapshot(8));
        assert!(!outbox.bytes(8, b"text".to_vec()));
        assert!(outbox.bytes(12, leave()));
    }

    // Without its Snapshot the held output goes on where the stream was, repeating nothing.
    #[test]
    fn an_abandoned_hold_goes_on_without_a_gap() {
        let (mut outbox, rx) = outbox();
        outbox.release(a_snapshot(0));
        outbox.bytes(0, b"a\x1b[3".to_vec());
        outbox.hold();
        outbox.bytes(4, b"1mb".to_vec());
        outbox.abandon();
        outbox.bytes(7, b"c".to_vec());
        let msgs: Vec<_> = rx.try_iter().skip(1).collect();
        assert_eq!(
            msgs,
            [bytes(0, b"a\x1b[3"), bytes(4, b"1mb"), bytes(7, b"c")]
        );
    }
}
