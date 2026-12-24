//! A rex server in this process, for tests: [`FakeRex`] listens on a named pipe or a Unix
//! socket of its own and speaks the part of rex's protocol this crate and a session host use,
//! so a whole session (made, typed into, read, watched, ended) runs where no rex is installed.
//! Built only for tests and behind the `test-support` feature, never into a release.
//!
//! It keeps what was seen of the real server: the two WebSockets and their handshakes, the
//! response and event envelopes with their `seq`, the error codes (`session_not_found`,
//! `not_found`, `conflict` for a call on a session the connection is not attached to,
//! `method_not_found`, `bad_request`), one-time data tickets, the opaque snapshot that opens a
//! data stream, rex's own messages tagged with the connection's nonce, and status records
//! made from the OSC 7501 reports a program writes.
//!
//! Where it is simpler than the real server, the spot says so. The large ones:
//!
//! - A terminal is no pseudo terminal. Its shell is a few lines of this file ([`parse_line`]):
//!   it echoes what is typed, and understands an empty line, `exit`, `echo <text>` and the two
//!   lines a session host types to run an agent. The program such a line names is a real
//!   process on pipes, so it has no terminal of its own to open.
//! - The screen is the output so far, not a rendered grid ([`plain`]).
//! - Only sessions of one terminal block are made, and only the methods named in [`answer`]
//!   and [`terminal_call`] exist.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::io::{self, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc as std_mpsc, Arc, Mutex};
use std::thread;

use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

use crate::{lock, Endpoint};

const SHELL_FLAVOR: &str = "com.superlogical.terminal.shell";
const CREATOR: &str = "com.superlogical.terminal";
const TERMINAL: &str = "com.superlogical.terminal.";
/// The API revision the fake says it serves.
const REVISION: u32 = 31;
/// The largest control message, as the real server's welcome names it.
const MAX_MESSAGE: usize = 1_048_576;
/// How much output a terminal keeps.
const OUTPUT_CAP: usize = 1 << 20;
/// How many overlong renderings are kept for `blob_read`.
const BLOBS_KEPT: usize = 8;
/// The fake shell's prompt.
pub const PROMPT: &str = "$ ";

/// One connection to the server, whatever it is made of.
pub(crate) trait Wire: AsyncRead + AsyncWrite + Unpin + Send + 'static {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + 'static> Wire for T {}
pub(crate) type Socket = Box<dyn Wire>;
type Ws = WebSocketStream<Socket>;

/// An endpoint no other server in this process or another uses.
pub(crate) fn unique_endpoint() -> Endpoint {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let name = format!("krex-{}-{n}", std::process::id());
    if cfg!(windows) {
        Endpoint::Pipe(format!(r"\\.\pipe\{name}"))
    } else {
        Endpoint::Unix(std::env::temp_dir().join(format!("{name}.sock")))
    }
}

#[cfg(windows)]
struct Listener {
    name: String,
    next: tokio::net::windows::named_pipe::NamedPipeServer,
}

#[cfg(windows)]
impl Listener {
    /// Fails when a server already listens there: the fake never joins another's pipe.
    fn bind(endpoint: &Endpoint) -> io::Result<Listener> {
        use tokio::net::windows::named_pipe::ServerOptions;
        let Endpoint::Pipe(name) = endpoint else {
            return Err(io::Error::other("a Unix socket on Windows"));
        };
        let next = ServerOptions::new()
            .first_pipe_instance(true)
            .create(name)?;
        Ok(Listener {
            name: name.clone(),
            next,
        })
    }

    async fn accept(&mut self) -> io::Result<Socket> {
        use tokio::net::windows::named_pipe::ServerOptions;
        self.next.connect().await?;
        let fresh = ServerOptions::new().create(&self.name)?;
        Ok(Box::new(std::mem::replace(&mut self.next, fresh)))
    }

    fn close(self) {}
}

#[cfg(unix)]
struct Listener {
    path: std::path::PathBuf,
    socket: tokio::net::UnixListener,
}

#[cfg(unix)]
impl Listener {
    /// Fails when the path is taken: the fake never replaces another's socket.
    fn bind(endpoint: &Endpoint) -> io::Result<Listener> {
        let Endpoint::Unix(path) = endpoint else {
            return Err(io::Error::other("a named pipe on Unix"));
        };
        Ok(Listener {
            path: path.clone(),
            socket: tokio::net::UnixListener::bind(path)?,
        })
    }

    async fn accept(&mut self) -> io::Result<Socket> {
        let (socket, _) = self.socket.accept().await?;
        Ok(Box::new(socket))
    }

    fn close(self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// A server's thread. Dropping it stops the server and waits until nothing listens any more
/// and every connection is closed.
pub(crate) struct Serving {
    stop: Option<oneshot::Sender<()>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Drop for Serving {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Listens on `endpoint` on a thread of its own and hands each connection to `handler`, until
/// the returned [`Serving`] is dropped. Returns once it listens.
pub(crate) fn serve<H, F>(endpoint: Endpoint, handler: H) -> io::Result<Serving>
where
    H: Fn(Socket) -> F + Send + 'static,
    F: Future<Output = ()> + Send + 'static,
{
    let (stop, stopped) = oneshot::channel::<()>();
    let (listening, ready) = std_mpsc::channel::<io::Result<()>>();
    let thread = thread::Builder::new()
        .name("fake-rex".into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = listening.send(Err(e));
                    return;
                }
            };
            rt.block_on(async {
                let mut listener = match Listener::bind(&endpoint) {
                    Ok(listener) => listener,
                    Err(e) => {
                        let _ = listening.send(Err(e));
                        return;
                    }
                };
                let _ = listening.send(Ok(()));
                let accept = async {
                    while let Ok(socket) = listener.accept().await {
                        tokio::spawn(handler(socket));
                    }
                };
                tokio::select! {
                    () = accept => {}
                    _ = stopped => {}
                }
                listener.close();
            });
        })?;
    ready
        .recv()
        .map_err(|_| io::Error::other("the fake server's thread ended"))??;
    Ok(Serving {
        stop: Some(stop),
        thread: Some(thread),
    })
}

/// The WebSocket upgrade of either kind of connection: the path asked for and the socket, or
/// `None` when the request named another path or the wrong subprotocol.
async fn upgrade(socket: Socket) -> Option<(String, Ws)> {
    let mut path = String::new();
    // The callback's error type is the library's.
    #[allow(clippy::result_large_err)]
    let agree = |request: &Request, mut response: Response| -> Result<Response, ErrorResponse> {
        path = request.uri().path().to_owned();
        let expected = match path.as_str() {
            "/api/control" => "rex.control.v1",
            "/api/data" => "rex.data.terminal.v1",
            _ => return Err(ErrorResponse::new(Some("no such path".into()))),
        };
        match request.headers().get("Sec-WebSocket-Protocol") {
            Some(protocol) if protocol == expected => {
                response
                    .headers_mut()
                    .insert("Sec-WebSocket-Protocol", protocol.clone());
                Ok(response)
            }
            _ => Err(ErrorResponse::new(Some("wrong subprotocol".into()))),
        }
    };
    let ws = tokio_tungstenite::accept_hdr_async(socket, agree)
        .await
        .ok()?;
    Some((path, ws))
}

/// A failed call: rex's error code, a message and the HTTP status that goes with the code.
struct Fail {
    code: &'static str,
    message: &'static str,
    status: u16,
}

const fn fail(code: &'static str, message: &'static str, status: u16) -> Fail {
    Fail {
        code,
        message,
        status,
    }
}

const NO_SESSION: Fail = fail("session_not_found", "session not found", 404);
const NO_BLOCK: Fail = fail("not_found", "block not found", 404);
const NO_METHOD: Fail = fail("method_not_found", "no such method", 404);
const NOT_ATTACHED: Fail = fail("conflict", "not attached to the session", 409);
const BAD_REQUEST: Fail = fail("bad_request", "malformed arguments", 400);

/// What goes out on a control connection, in order.
enum Out {
    Text(String),
    /// Break the connection without a close frame.
    HangUp,
}

struct Client {
    out: mpsc::UnboundedSender<Out>,
    /// The events sent on this connection so far.
    seq: u64,
    attached: HashSet<String>,
}

/// What goes out on a data connection, in order.
enum Feed {
    Bytes(Vec<u8>),
    /// One of rex's own messages, which each connection tags with its nonce.
    Message(Value),
}

/// A program a fake shell started.
struct Program {
    pid: u32,
    path: String,
    argv: Vec<String>,
    /// Which of the terminal's programs this is: late output of an earlier one is dropped.
    run: u64,
    /// What is typed goes to the thread that writes the program's input.
    input: std_mpsc::Sender<Vec<u8>>,
    child: Arc<Mutex<Child>>,
    /// The program took the shell's place (`exec`): it is the terminal's own process.
    replaced_shell: bool,
}

impl Program {
    fn kill(&self) {
        let _ = lock(&self.child).kill();
    }
}

struct Terminal {
    block: String,
    shell: String,
    cwd: Option<String>,
    env: Vec<(String, String)>,
    path_prepend: Vec<String>,
    cols: u16,
    rows: u16,
    /// Everything shown so far, the oldest cut off past [`OUTPUT_CAP`].
    output: Vec<u8>,
    /// The line typed into the shell so far.
    typed: String,
    program: Option<Program>,
    runs: u64,
    /// Whether the last byte a program wrote was a carriage return.
    after_cr: bool,
    reports: Reports,
    /// What the program last reported.
    status: Option<Value>,
    last_exit: Option<i32>,
    streams: Vec<mpsc::UnboundedSender<Feed>>,
}

struct Session {
    id: String,
    label: String,
    window: String,
    /// `None` once its shell ended or its block was closed.
    terminal: Option<Terminal>,
}

#[derive(Default)]
struct State {
    stopped: bool,
    ids: u64,
    sessions: Vec<Session>,
    clients: HashMap<u64, Client>,
    /// Unused data tickets: the session and block each is for.
    tickets: HashMap<[u8; 16], (String, String)>,
    blobs: Vec<(u64, String)>,
}

type Shared = Arc<Mutex<State>>;

/// An id's second half, as rex writes ids.
fn uuid(n: u64) -> String {
    format!("00000000-0000-7000-8000-{n:012x}")
}

impl State {
    fn next(&mut self) -> u64 {
        self.ids += 1;
        self.ids
    }

    fn session(&mut self, id: &str) -> Option<&mut Session> {
        self.sessions.iter_mut().find(|s| s.id == id)
    }

    fn terminal(&mut self, session: &str) -> Option<&mut Terminal> {
        self.session(session)?.terminal.as_mut()
    }

    /// Sends `event` of `session` to every connection attached to it.
    fn emit(&mut self, session: &str, kind: &str, payload: Value) {
        for client in self.clients.values_mut() {
            if !client.attached.contains(session) {
                continue;
            }
            client.seq += 1;
            let event = json!({"type": "event", "seq": client.seq,
                "payload": {"type": kind, "payload": payload}});
            let _ = client.out.send(Out::Text(event.to_string()));
        }
    }

    fn session_event(&mut self, session: &str, kind: &str, payload: Value) {
        let event = json!({"session_id": session, "event": {"type": kind, "payload": payload}});
        self.emit(session, "session_event", event);
    }

    /// The terminal's own event `name`, as an attached connection gets it.
    fn block_event(&mut self, session: &str, block: &str, name: &str, payload: Value) {
        let event = json!({"block_id": block, "creator_name": CREATOR,
            "name": name, "payload": payload});
        self.session_event(session, "block_event", event);
    }

    /// Shows `bytes` in `session`'s terminal: they join its output and go to its streams.
    fn show(&mut self, session: &str, bytes: &[u8]) {
        let Some(t) = self.terminal(session) else {
            return;
        };
        t.output.extend_from_slice(bytes);
        if t.output.len() > OUTPUT_CAP {
            // The oldest half goes, up to the end of a line.
            let half = t.output.len() / 2;
            let line = t.output[half..].iter().position(|&b| b == b'\n');
            t.output.drain(..half + line.map_or(0, |at| at + 1));
        }
        t.streams
            .retain(|s| s.send(Feed::Bytes(bytes.to_vec())).is_ok());
    }

    fn prompt(&mut self, session: &str) {
        self.show(session, PROMPT.as_bytes());
    }

    /// Takes `session`'s terminal away, ending its program and its streams. With `exit`, its
    /// shell ended by itself: the streams and the attached connections are told first.
    fn close_terminal(&mut self, session: &str, exit: Option<i32>) {
        let Some(t) = self.session(session).and_then(|s| s.terminal.take()) else {
            return;
        };
        if let Some(program) = &t.program {
            program.kill();
        }
        if let Some(code) = exit {
            for stream in &t.streams {
                let _ = stream.send(Feed::Message(
                    json!({"type": "child_exited", "exit_code": code}),
                ));
            }
            self.block_event(
                session,
                &t.block,
                "child_exited",
                json!({"exit_code": code}),
            );
        }
        // The real server's block goes with its shell under the default `exit` option; the
        // session stays, with no block in it. Dropping the terminal ends its data streams.
        self.session_event(session, "block_closed", json!({"block_id": t.block}));
    }
}

/// Finds OSC 7501 reports in a program's output, whatever chunks it arrives in.
#[derive(Default)]
struct Reports {
    /// The start of a sequence that may be a report and has not ended.
    held: Vec<u8>,
}

impl Reports {
    /// The bodies of the reports that ended in `bytes`.
    fn feed(&mut self, bytes: &[u8]) -> Vec<String> {
        const START: &[u8] = b"\x1b]7501;";
        const LONGEST: usize = 4096;
        let mut out = Vec::new();
        for &b in bytes {
            if self.held.is_empty() {
                if b == 0x1b {
                    self.held.push(b);
                }
                continue;
            }
            self.held.push(b);
            let n = self.held.len();
            if n <= START.len() {
                if self.held[..] != START[..n] {
                    self.held.clear();
                    if b == 0x1b {
                        self.held.push(b);
                    }
                }
                continue;
            }
            let end = match b {
                0x07 => Some(n - 1),
                b'\\' if self.held[n - 2] == 0x1b => Some(n - 2),
                _ => None,
            };
            if let Some(end) = end {
                out.push(String::from_utf8_lossy(&self.held[START.len()..end]).into_owned());
                self.held.clear();
            } else if n > LONGEST {
                self.held.clear();
            }
        }
        out
    }
}

/// The status record a report makes: `Some(None)` for a `clear`, `None` for a report with no
/// state rex knows. The record is the terminal's own program's (its `id` is null) and holds
/// only what this one report said; what the real server carries over from the report before
/// is not known here.
fn record_of(report: &str) -> Option<Option<Value>> {
    let mut record = json!({"id": null});
    for pair in report.split(':') {
        let (key, value) = pair.split_once('=')?;
        match key {
            "state" | "app" | "kind" => record[key] = json!(value),
            "title" => {
                let title = STANDARD
                    .decode(value)
                    .ok()
                    .and_then(|b| String::from_utf8(b).ok());
                record[key] = json!(title);
            }
            _ => {}
        }
    }
    match record["state"].as_str()? {
        "clear" => Some(None),
        "idle" | "working" | "done" | "blocked" | "error" => Some(Some(record)),
        _ => None,
    }
}

/// A line typed into the fake shell.
#[derive(Debug, PartialEq, Eq)]
enum Line {
    Empty,
    Exit,
    Echo(String),
    /// Run the program at `path` with `words`, the shell ending when it does. `replaces`: the
    /// program takes the shell's place.
    Run {
        path: String,
        words: Vec<String>,
        replaces: bool,
    },
    Unknown,
}

/// Reads a typed line. A real shell reads far more; these are the lines a session host and
/// its tests type: `"<path>" <words> & exit` (how a Windows host runs an agent),
/// `exec '<path>' <words>` (how a Unix one does), `echo <text>` and `exit`.
fn parse_line(line: &str) -> Line {
    let line = line.trim();
    let words = |rest: &str| -> Option<Vec<String>> {
        match rest.strip_prefix(' ') {
            None if rest.is_empty() => Some(Vec::new()),
            None => None,
            Some(tail) => Some(tail.split(' ').map(str::to_owned).collect()),
        }
    };
    if line.is_empty() {
        return Line::Empty;
    }
    if line == "exit" {
        return Line::Exit;
    }
    if let Some(text) = line.strip_prefix("echo ") {
        return Line::Echo(text.to_owned());
    }
    let windows = line
        .strip_suffix(" & exit")
        .and_then(|s| s.strip_prefix('"'))
        .and_then(|s| s.split_once('"'));
    let unix = line.strip_prefix("exec '").and_then(|s| s.split_once('\''));
    let (found, replaces) = match (windows, unix) {
        (Some(found), _) => (found, false),
        (None, Some(found)) => (found, true),
        (None, None) => return Line::Unknown,
    };
    match words(found.1) {
        Some(words) if !found.0.is_empty() => Line::Run {
            path: found.0.to_owned(),
            words,
            replaces,
        },
        _ => Line::Unknown,
    }
}

/// The text of `bytes` as a screen of plain rows. No grid is kept: escape sequences are left
/// out, a line break is a row's end, a backspace takes a character back, and a carriage
/// return on its own is dropped, where a real terminal would move the cursor and overwrite.
fn plain(bytes: &[u8], trim: bool) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => match chars.next() {
                // A control sequence ends at its final byte.
                Some('[') => {
                    for c in chars.by_ref() {
                        if ('\x40'..='\x7e').contains(&c) {
                            break;
                        }
                    }
                }
                // A string sequence ends at a bell or at ESC \.
                Some(']' | '_' | 'P' | '^' | 'X') => {
                    while let Some(c) = chars.next() {
                        if c == '\x07' || (c == '\x1b' && chars.next_if_eq(&'\\').is_some()) {
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\x08' => {
                if !out.ends_with('\n') {
                    out.pop();
                }
            }
            '\n' | '\t' => out.push(c),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    if !trim {
        return out;
    }
    let rows: Vec<&str> = out.lines().map(str::trim_end).collect();
    rows.join("\n").trim_end().to_owned()
}

/// The largest index at most `at` that is a character boundary of `text`.
fn boundary(text: &str, at: usize) -> usize {
    let mut at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// One of rex's own messages on a data stream.
fn apc(nonce: u64, message: &Value) -> Vec<u8> {
    format!("\x1b_rex1;{nonce};{message}\x1b\\").into_bytes()
}

fn resized(cols: u16, rows: u16) -> Value {
    json!({"type": "resize", "cols": cols, "rows": rows,
        "cell_width_px": 8, "cell_height_px": 16, "owner": null})
}

/// The answer to `method`. Everything but the three server-wide methods names a session,
/// which must exist and, for all but `session.attach`, be attached on this connection.
fn answer(
    shared: &Shared,
    st: &mut State,
    client: u64,
    method: &str,
    payload: &Value,
) -> Result<Value, Fail> {
    match method {
        "server.status" => return Ok(json!({"pid": std::process::id()})),
        "session.list" => {
            let all: Vec<Value> = (st.sessions.iter())
                .map(|s| json!({"session_id": s.id, "label": s.label}))
                .collect();
            return Ok(json!({"sessions": all}));
        }
        "session.create" => return create(st, payload),
        _ => {}
    }
    let session = payload["session_id"]
        .as_str()
        .ok_or(BAD_REQUEST)?
        .to_owned();
    if st.session(&session).is_none() {
        return Err(NO_SESSION);
    }
    let me = st.clients.get_mut(&client).ok_or(BAD_REQUEST)?;
    if method == "session.attach" {
        me.attached.insert(session);
        // The real answer also carries the session's view, which nothing here reads.
        return Ok(json!({"client_id": format!("client:{}", uuid(client))}));
    }
    if !me.attached.contains(&session) {
        return Err(NOT_ATTACHED);
    }
    let block = payload["block_id"].as_str();
    let in_session = |st: &mut State| {
        let found = st.terminal(&session).map(|t| t.block.clone());
        found.filter(|b| Some(b.as_str()) == block).ok_or(NO_BLOCK)
    };
    match method {
        "session.list_blocks" => {
            let s = st.session(&session).ok_or(NO_SESSION)?;
            let blocks: Vec<Value> = (s.terminal.iter())
                .map(|t| {
                    json!({"block_id": t.block, "label": "shell", "creator_name": CREATOR,
                        "flavor": SHELL_FLAVOR, "placement": "placed", "window_id": s.window})
                })
                .collect();
            Ok(json!({"blocks": blocks}))
        }
        "session.destroy" => {
            // Whether the real server also sends `block_closed` for each block first is not
            // known here; a client must not need it.
            if let Some(program) = st.terminal(&session).and_then(|t| t.program.as_ref()) {
                program.kill();
            }
            st.emit(
                &session,
                "session_destroyed",
                json!({"session_id": session}),
            );
            st.sessions.retain(|s| s.id != session);
            st.tickets.retain(|_, (s, _)| *s != session);
            for client in st.clients.values_mut() {
                client.attached.remove(&session);
            }
            Ok(json!({}))
        }
        "block.close" => {
            in_session(st)?;
            st.close_terminal(&session, None);
            Ok(json!({}))
        }
        "data.connect" => {
            let block = in_session(st)?;
            if payload["data_ref_id"] != "terminal" {
                return Err(NO_BLOCK);
            }
            let n = st.next();
            let mut ticket = [0u8; 16];
            ticket[..8].copy_from_slice(&n.to_le_bytes());
            ticket[8..].copy_from_slice(&n.wrapping_mul(0x9e37_79b9_7f4a_7c15).to_le_bytes());
            st.tickets.insert(ticket, (session, block));
            Ok(json!({"ticket": URL_SAFE_NO_PAD.encode(ticket), "expires_in_ms": 60_000}))
        }
        _ => match method.strip_prefix(TERMINAL) {
            Some(name) => {
                in_session(st)?;
                terminal_call(shared, st, &session, name, &payload["args"])
            }
            None => Err(NO_METHOD),
        },
    }
}

/// `session.create`: a session with the one terminal block its first window asks for, or
/// with none. The real server takes any layout; this takes one block per session.
fn create(st: &mut State, payload: &Value) -> Result<Value, Fail> {
    let label = match payload["label"].as_str() {
        Some(label) if label.len() > 128 => return Err(BAD_REQUEST),
        Some(label) if !label.is_empty() => label.to_owned(),
        _ => format!("fake-{}", st.ids),
    };
    let (session, window) = (st.next(), st.next());
    let session = format!("session:{}", uuid(session));
    let window = format!("window:{}", uuid(window));
    let layout = &payload["initial_windows"][0]["layout"]["block"];
    let terminal = match layout["flavor"].as_str() {
        None => None,
        Some(SHELL_FLAVOR) => {
            let options = &layout["options"];
            let text = |key: &str| options[key].as_str().map(str::to_owned);
            let env = options["env"].as_object();
            Some(Terminal {
                block: format!("block:{}", uuid(st.next())),
                shell: text("shell").unwrap_or_default(),
                cwd: text("cwd"),
                env: (env.into_iter().flatten())
                    .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
                    .collect(),
                path_prepend: (options["path_prepend"].as_array().into_iter().flatten())
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect(),
                cols: 80,
                rows: 24,
                output: Vec::new(),
                typed: String::new(),
                program: None,
                runs: 0,
                after_cr: false,
                reports: Reports::default(),
                status: None,
                last_exit: None,
                streams: Vec::new(),
            })
        }
        Some(_) => return Err(fail("not_found", "no creator provides the flavor", 404)),
    };
    let blocks: Vec<&str> = terminal.iter().map(|t| t.block.as_str()).collect();
    let windows = match blocks.is_empty() {
        true => json!([]),
        false => json!([{"window_id": window, "block_ids": blocks, "revision": 1}]),
    };
    let reply = json!({"session_id": session, "initial_windows": windows});
    st.sessions.push(Session {
        id: session.clone(),
        label,
        window,
        terminal,
    });
    // `session_created` goes to connections that asked for the whole server's events
    // (`session.attach_all`), which the fake does not serve: nobody is told.
    st.prompt(&session);
    Ok(reply)
}

/// One of the terminal block's methods, on the terminal of `session`.
fn terminal_call(
    shared: &Shared,
    st: &mut State,
    session: &str,
    name: &str,
    args: &Value,
) -> Result<Value, Fail> {
    match name {
        "write" => {
            let data = args["data"].as_str().ok_or(BAD_REQUEST)?;
            typed(shared, st, session, data);
            Ok(json!({"bytes_written": data.len()}))
        }
        "resize" => {
            let side = |key: &str| args[key].as_u64().and_then(|n| u16::try_from(n).ok());
            let (cols, rows) = side("columns").zip(side("rows")).ok_or(BAD_REQUEST)?;
            let t = st.terminal(session).ok_or(NO_BLOCK)?;
            (t.cols, t.rows) = (cols, rows);
            t.streams
                .retain(|s| s.send(Feed::Message(resized(cols, rows))).is_ok());
            Ok(json!({}))
        }
        "modes" => Ok(json!({"screen": "primary", "modes": []})),
        "format" => {
            let t = st.terminal(session).ok_or(NO_BLOCK)?;
            let content = match args["format"].as_str() {
                // The real server renders its grid as escape sequences; the output so far,
                // played again, draws the same screen.
                Some("vt") => String::from_utf8_lossy(&t.output).into_owned(),
                _ => plain(&t.output, args["trim"].as_bool().unwrap_or(false)),
            };
            let max = args["max_bytes"]
                .as_u64()
                .map_or(MAX_MESSAGE / 2, |n| n as usize);
            if content.len() <= max {
                return Ok(json!({"content": content, "total": content.len(), "eof": true}));
            }
            // A rendering too long for one answer is kept, and read on with `blob_read`.
            let id = st.next();
            let first = content[..boundary(&content, max)].to_owned();
            let total = content.len();
            st.blobs.push((id, content));
            if st.blobs.len() > BLOBS_KEPT {
                st.blobs.remove(0);
            }
            Ok(json!({"content": first, "id": id, "total": total}))
        }
        "blob_read" => {
            let id = args["id"].as_u64().ok_or(BAD_REQUEST)?;
            let (_, content) = (st.blobs.iter().find(|(i, _)| *i == id)).ok_or(fail(
                "not_found",
                "no such result",
                404,
            ))?;
            let bytes = content.as_bytes();
            let from = (args["offset"].as_u64().unwrap_or(0) as usize).min(bytes.len());
            let max = args["max_bytes"]
                .as_u64()
                .map_or(MAX_MESSAGE / 2, |n| n as usize);
            let to = bytes.len().min(from.saturating_add(max));
            // A read that starts or ends inside a character gets replacement characters
            // there, as the real server's does.
            let data = String::from_utf8_lossy(&bytes[from..to]);
            Ok(json!({"id": id, "data": data, "total": bytes.len(), "eof": to == bytes.len()}))
        }
        "process" => {
            let t = st.terminal(session).ok_or(NO_BLOCK)?;
            let named = |path: &str| path.rsplit(['\\', '/']).next().unwrap_or(path).to_owned();
            // The fake shell is no process: it answers with this process's id.
            let shell = json!({"pid": std::process::id(), "name": named(&t.shell),
                "path": t.shell, "cwd": t.cwd});
            let running = t.program.as_ref().map(|p| {
                let argv: Vec<&str> = [p.path.as_str()]
                    .into_iter()
                    .chain(p.argv.iter().map(String::as_str))
                    .collect();
                let process = json!({"pid": p.pid, "name": named(&p.path), "path": p.path,
                    "argv": argv, "cwd": t.cwd});
                (process, p.replaced_shell)
            });
            let (child, foreground) = match running {
                None => (shell.clone(), shell),
                Some((program, true)) => (program.clone(), program),
                Some((program, false)) => (shell, program),
            };
            Ok(
                json!({"child": child, "foreground": foreground, "ancestors": [],
                "last_exit": t.last_exit}),
            )
        }
        "program_status" => {
            let t = st.terminal(session).ok_or(NO_BLOCK)?;
            let records: Vec<&Value> = t.status.iter().collect();
            Ok(json!({"records": records}))
        }
        _ => Err(NO_METHOD),
    }
}

/// `data` is typed into `session`'s terminal: to its program when one runs, else to the fake
/// shell, which runs each line. Either way it is echoed.
fn typed(shared: &Shared, st: &mut State, session: &str, data: &str) {
    let Some(t) = st.terminal(session) else {
        return;
    };
    if let Some(program) = &t.program {
        // No terminal sits between, so the fake plays one that reads lines for its program:
        // what is typed is echoed, Enter reaches the program as a line feed, and Ctrl-C ends
        // it outright, where a real terminal would signal it. A program that reads keys
        // itself (a full-screen agent) would get them raw and unechoed from a real terminal.
        if data.contains('\x03') {
            program.kill();
            return;
        }
        let input = data.replace("\r\n", "\n").replace('\r', "\n");
        let _ = program.input.send(input.clone().into_bytes());
        let echo: String = (input.chars())
            .filter(|c| !c.is_control() || *c == '\n')
            .collect();
        st.show(session, echo.replace('\n', "\r\n").as_bytes());
        return;
    }
    for (at, c) in data.char_indices() {
        let Some(t) = st.terminal(session) else {
            return;
        };
        match c {
            '\r' | '\n' => {
                let line = std::mem::take(&mut t.typed);
                st.show(session, b"\r\n");
                run_line(shared, st, session, &line);
                // What follows is typed into whatever the line left: its program, or the
                // shell again.
                return typed(shared, st, session, &data[at + 1..]);
            }
            '\x03' => {
                t.typed.clear();
                st.show(session, b"^C\r\n");
                st.prompt(session);
            }
            '\x08' | '\x7f' => {
                if t.typed.pop().is_some() {
                    st.show(session, b"\x08 \x08");
                }
            }
            c if c.is_control() => {}
            c => {
                t.typed.push(c);
                st.show(session, c.to_string().as_bytes());
            }
        }
    }
}

fn run_line(shared: &Shared, st: &mut State, session: &str, line: &str) {
    match parse_line(line) {
        Line::Empty => st.prompt(session),
        Line::Exit => st.close_terminal(session, Some(0)),
        Line::Echo(text) => {
            st.show(session, format!("{text}\r\n").as_bytes());
            st.prompt(session);
        }
        Line::Unknown => {
            st.show(session, b"fake shell: not a line it knows\r\n");
            st.prompt(session);
        }
        Line::Run {
            path,
            words,
            replaces,
        } => {
            if let Err(e) = start(shared, st, session, &path, words, replaces) {
                st.show(session, format!("fake shell: {path}: {e}\r\n").as_bytes());
                // Either line ends its shell when the program can't run.
                st.close_terminal(session, Some(127));
            }
        }
    }
}

/// The `PATH` a program of `t` gets: the folders the terminal was made with first, then the
/// terminal's own `PATH`, else the server's.
fn path_of(t: &Terminal) -> Option<std::ffi::OsString> {
    if t.path_prepend.is_empty() {
        return None;
    }
    let given = t.env.iter().find(|(k, _)| k.eq_ignore_ascii_case("PATH"));
    // The fake stands for a server process: like one, it hands its own environment on.
    #[allow(clippy::disallowed_methods)]
    let base = match given {
        Some((_, path)) => Some(std::ffi::OsString::from(path)),
        None => std::env::var_os("PATH"),
    };
    let front = t.path_prepend.iter().map(std::path::PathBuf::from);
    let rest = base.iter().flat_map(std::env::split_paths);
    std::env::join_paths(front.chain(rest)).ok()
}

/// Starts the program at `path` in `session`'s terminal: in the terminal's folder, with the
/// server's environment under the terminal's own, and `REX_BLOCK` naming the block.
fn start(
    shared: &Shared,
    st: &mut State,
    session: &str,
    path: &str,
    words: Vec<String>,
    replaces: bool,
) -> io::Result<()> {
    let t = st
        .terminal(session)
        .ok_or(io::Error::other("no terminal"))?;
    let mut cmd = Command::new(path);
    cmd.args(&words)
        .envs(t.env.iter().map(|(k, v)| (k, v)))
        .env("REX_BLOCK", &t.block)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(path) = path_of(t) {
        cmd.env("PATH", path);
    }
    if let Some(cwd) = &t.cwd {
        cmd.current_dir(cwd);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        /// `CREATE_NO_WINDOW`: no console flashes up when the server has none.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn()?;
    let pipes = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    let (Some(mut stdin), Some(stdout), Some(stderr)) = pipes else {
        let _ = child.kill();
        return Err(io::Error::other("the program has no pipes"));
    };
    t.runs += 1;
    let run = t.runs;
    let pid = child.id();
    let child = Arc::new(Mutex::new(child));
    let (input, inputs) = std_mpsc::channel::<Vec<u8>>();
    // A program that does not read must not hold the server up: its input is written from a
    // thread of its own, and ends when the terminal lets go of the program.
    thread::spawn(move || {
        for bytes in inputs {
            if stdin
                .write_all(&bytes)
                .and_then(|()| stdin.flush())
                .is_err()
            {
                return;
            }
        }
    });
    let reader = |mut from: Box<dyn Read + Send>| {
        let (shared, session) = (shared.clone(), session.to_owned());
        thread::spawn(move || {
            let mut buf = [0u8; 8192];
            while let Ok(n @ 1..) = from.read(&mut buf) {
                output(&shared, &session, run, &buf[..n]);
            }
        })
    };
    let readers = [reader(Box::new(stdout)), reader(Box::new(stderr))];
    let waiter = (shared.clone(), session.to_owned(), child.clone());
    thread::spawn(move || {
        let (shared, session, child) = waiter;
        for reader in readers {
            let _ = reader.join();
        }
        let status = lock(&child).wait();
        let code = status.ok().and_then(|s| s.code());
        let mut st = lock(&shared);
        let ours = (st.terminal(&session))
            .is_some_and(|t| t.program.as_ref().is_some_and(|p| p.run == run));
        if ours && !st.stopped {
            // Both lines that start a program end the shell with it.
            st.close_terminal(&session, Some(code.unwrap_or(1)));
        }
    });
    t.program = Some(Program {
        pid,
        path: path.to_owned(),
        argv: words,
        run,
        input,
        child,
        replaced_shell: replaces,
    });
    let block = t.block.clone();
    st.block_event(session, &block, "process_changed", json!({}));
    Ok(())
}

/// Output of the program `run` of `session`'s terminal.
fn output(shared: &Shared, session: &str, run: u64, bytes: &[u8]) {
    let mut st = lock(shared);
    let Some(t) = st.terminal(session) else {
        return;
    };
    if t.program.as_ref().is_none_or(|p| p.run != run) {
        return;
    }
    // A pipe carries a bare line feed where a terminal would show a new row at its start.
    let mut shown = Vec::with_capacity(bytes.len() + 8);
    for &b in bytes {
        if b == b'\n' && !t.after_cr {
            shown.push(b'\r');
        }
        shown.push(b);
        t.after_cr = b == b'\r';
    }
    let block = t.block.clone();
    let mut reported = false;
    for report in t.reports.feed(bytes) {
        if let Some(record) = record_of(&report) {
            t.status = record;
            reported = true;
        }
    }
    // The report stays in the stream; whether the real server takes it out is not known
    // here, and a terminal model passes over an OSC it does not know.
    st.show(session, &shown);
    if reported {
        st.block_event(session, &block, "program_status_changed", json!({}));
    }
}

async fn control(mut ws: Ws, shared: Shared) {
    let Some(Ok(Message::Text(hello))) = ws.next().await else {
        return;
    };
    let hello: Value = serde_json::from_str(&hello).unwrap_or_default();
    if hello["type"] != "hello" {
        return;
    }
    let welcome = json!({"type": "welcome", "protocol": "rex.control.v1",
        "api_server_revision": REVISION, "limits": {"max_message_bytes": MAX_MESSAGE}});
    if ws.send(Message::text(welcome.to_string())).await.is_err() {
        return;
    }
    let (tx, mut out) = mpsc::unbounded_channel();
    let id = {
        let mut st = lock(&shared);
        let id = st.next();
        st.clients.insert(
            id,
            Client {
                out: tx,
                seq: 0,
                attached: HashSet::new(),
            },
        );
        id
    };
    loop {
        tokio::select! {
            queued = out.recv() => match queued {
                Some(Out::Text(text)) => {
                    if ws.send(Message::text(text)).await.is_err() {
                        break;
                    }
                }
                Some(Out::HangUp) | None => break,
            },
            msg = ws.next() => match msg {
                Some(Ok(Message::Text(text))) => request(&shared, id, &text),
                Some(Ok(Message::Close(_)) | Err(_)) | None => break,
                Some(Ok(_)) => {}
            },
        }
    }
    lock(&shared).clients.remove(&id);
}

/// Answers one request. The response joins the connection's queue behind the events already
/// in it, and carries the `seq` of the last of them.
fn request(shared: &Shared, client: u64, text: &str) {
    let Ok(request) = serde_json::from_str::<Value>(text) else {
        return;
    };
    if request["type"] != "request" {
        return;
    }
    let mut st = lock(shared);
    let seq = st.clients.get(&client).map_or(0, |c| c.seq);
    let method = request["method"].as_str().unwrap_or_default();
    let mut response = json!({"type": "response", "id": request["id"], "seq": seq});
    match answer(shared, &mut st, client, method, &request["payload"]) {
        Ok(payload) => response["payload"] = payload,
        Err(f) => {
            response["error"] = json!({"code": f.code, "message": f.message, "status": f.status});
        }
    }
    if let Some(client) = st.clients.get(&client) {
        let _ = client.out.send(Out::Text(response.to_string()));
    }
}

async fn data(mut ws: Ws, shared: Shared) {
    let Some(Ok(hello)) = ws.next().await else {
        return;
    };
    let hello = hello.into_data();
    let ticket: Option<[u8; 16]> = match hello.first() {
        Some(0x01) => <[u8; 16]>::try_from(&hello[1..]).ok(),
        _ => None,
    };
    let Some(ticket) = ticket else {
        // Malformed.
        let _ = ws.send(Message::binary(vec![0x82, 0x05])).await;
        return;
    };
    let opened = {
        let mut st = lock(&shared);
        let nonce = 1000 + st.next();
        match st.tickets.remove(&ticket) {
            // Unknown, or used before.
            None => Err(0x01),
            Some((session, _)) => match st.terminal(&session) {
                // The stream is not available.
                None => Err(0x03),
                Some(t) => {
                    let (tx, feed) = mpsc::unbounded_channel();
                    t.streams.push(tx);
                    Ok((feed, nonce, (t.cols, t.rows)))
                }
            },
        }
    };
    let (mut feed, nonce, (cols, rows)) = match opened {
        Ok(opened) => opened,
        Err(reason) => {
            let _ = ws.send(Message::binary(vec![0x82, reason])).await;
            return;
        }
    };
    // WELCOME: the tag, a reconnect token, three zero bytes, the resume window and the nonce.
    let mut welcome = vec![0x81];
    welcome.extend([7; 16]);
    welcome.extend([0; 3]);
    welcome.extend(60_000u32.to_le_bytes());
    welcome.extend(nonce.to_le_bytes());
    // The stream opens with a snapshot only rex's own emulator reads, up to the first of
    // rex's messages. The fake's is filler: a client must skip it, whatever is in it.
    let snapshot = [
        &b"GHOSTSNP\x00\x01\x02"[..],
        &apc(nonce, &resized(cols, rows)),
    ]
    .concat();
    for first in [welcome, snapshot] {
        if ws.send(Message::binary(first)).await.is_err() {
            return;
        }
    }
    loop {
        tokio::select! {
            fed = feed.recv() => {
                let bytes = match fed {
                    Some(Feed::Bytes(bytes)) => bytes,
                    Some(Feed::Message(message)) => apc(nonce, &message),
                    // The terminal is gone: close code 4000, "the block closed".
                    None => {
                        let frame = CloseFrame { code: 4000.into(), reason: "".into() };
                        let _ = ws.close(Some(frame)).await;
                        return;
                    }
                };
                if ws.send(Message::binary(bytes)).await.is_err() {
                    return;
                }
            }
            msg = ws.next() => match msg {
                Some(Ok(Message::Close(_)) | Err(_)) | None => return,
                Some(Ok(_)) => {}
            },
        }
    }
}

/// A rex server in this process. It serves until dropped, which ends every program its
/// terminals started and returns once nothing listens at its endpoint.
pub struct FakeRex {
    endpoint: Endpoint,
    state: Shared,
    _serving: Serving,
}

impl FakeRex {
    /// A server on an endpoint of its own.
    ///
    /// # Panics
    /// When it cannot listen there.
    pub fn start() -> FakeRex {
        match FakeRex::start_at(unique_endpoint()) {
            Ok(server) => server,
            Err(e) => panic!("the fake rex server cannot listen: {e}"),
        }
    }

    /// A server on `endpoint`. Fails when something already listens there.
    pub fn start_at(endpoint: Endpoint) -> io::Result<FakeRex> {
        let state = Shared::default();
        let shared = state.clone();
        let serving = serve(endpoint.clone(), move |socket| {
            let shared = shared.clone();
            async move {
                match upgrade(socket).await {
                    Some((path, ws)) if path == "/api/control" => control(ws, shared).await,
                    Some((_, ws)) => data(ws, shared).await,
                    None => {}
                }
            }
        })?;
        Ok(FakeRex {
            endpoint,
            state,
            _serving: serving,
        })
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// The endpoint as `rex server status` prints one, which [`Endpoint::parse`] reads.
    pub fn address(&self) -> String {
        match &self.endpoint {
            Endpoint::Pipe(name) => format!("npipe://{}", name.replace('\\', "/")),
            Endpoint::Unix(path) => format!("unix://{}", path.display()),
        }
    }

    /// The label of every session, in the order they were made.
    pub fn labels(&self) -> Vec<String> {
        let st = lock(&self.state);
        st.sessions.iter().map(|s| s.label.clone()).collect()
    }

    /// Breaks every control connection without a close frame, as a server that went away
    /// does. The sessions stay.
    pub fn hang_up(&self) {
        for client in lock(&self.state).clients.values() {
            let _ = client.out.send(Out::HangUp);
        }
    }
}

impl Drop for FakeRex {
    fn drop(&mut self) {
        let mut st = lock(&self.state);
        st.stopped = true;
        for session in st.sessions.drain(..) {
            if let Some(program) = session.terminal.and_then(|t| t.program) {
                program.kill();
            }
        }
    }
}

#[cfg(test)]
#[path = "fake_tests.rs"]
mod tests;
