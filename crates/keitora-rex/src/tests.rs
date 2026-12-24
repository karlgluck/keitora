//! The port against a server in this process that speaks just enough of rex's two WebSockets,
//! over a real named pipe or Unix socket.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc as std_mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

use keitora_term::stream::{
    ClientMsg, Link, LinkError, LinkMsg, Size, SnapshotReason, StreamEvent, StreamPort,
    WireEndReason,
};

use crate::{lock, ClientEvent, ControlError, Endpoint, RexClient, RexPane, RexPort};

const SESSION: &str = "session:00000000-0000-7000-8000-00000000000a";
const BLOCK: &str = "block:00000000-0000-7000-8000-00000000000b";
const TICKET: &str = "AAECAwQFBgcICQoLDA0ODw";
const NONCE: u64 = 1234;
/// Long enough for a loaded machine; nothing waits this long when it works.
const PATIENCE: Duration = Duration::from_secs(20);

fn message(json: &Value) -> Vec<u8> {
    format!("\x1b_rex1;{NONCE};{json}\x1b\\").into_bytes()
}

fn resized(cols: u64, rows: u64) -> Vec<u8> {
    message(&json!({"type": "resize", "cols": cols, "rows": rows,
        "cell_width_px": 8, "cell_height_px": 16, "owner": null}))
}

/// What a test tells the data connection to do.
enum Act {
    Send(Vec<u8>),
    Close(u16),
    /// Break the connection without a close frame.
    Drop,
}

/// What the server does differently from a plain one.
#[derive(Default)]
struct Script {
    /// Answers a data connection's hello with this REJECT reason.
    reject: Option<u8>,
    /// Sent on the data connection when the screen is asked for, before the answer.
    during_format: Option<Vec<u8>>,
    /// Sends `during_format` every time, not just the next.
    every_format: bool,
    /// Methods that fail, with their error code.
    failing: Option<(&'static str, &'static str)>,
    /// The rendering, when it is not the usual small one.
    content: Option<String>,
}

#[derive(Default)]
struct State {
    script: Script,
    /// Every call but the ones `open` makes, in order: the method's last word and its `args`.
    calls: Vec<(String, Value)>,
    controls: usize,
    /// Codes of the close frames the client sent on data connections.
    closes: Vec<u16>,
    data: Option<mpsc::UnboundedSender<Act>>,
    drop_control: Option<mpsc::UnboundedSender<()>>,
}

struct Server {
    endpoint: Endpoint,
    state: Arc<Mutex<State>>,
    _stop: tokio::sync::oneshot::Sender<()>,
}

fn unique_endpoint() -> Endpoint {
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
async fn accept_all(endpoint: Endpoint, state: Arc<Mutex<State>>, listening: std_mpsc::Sender<()>) {
    use tokio::net::windows::named_pipe::ServerOptions;
    let Endpoint::Pipe(name) = endpoint else {
        unreachable!("a pipe on Windows");
    };
    let mut next = ServerOptions::new()
        .first_pipe_instance(true)
        .create(&name)
        .unwrap();
    listening.send(()).unwrap();
    loop {
        next.connect().await.unwrap();
        let pipe = std::mem::replace(&mut next, ServerOptions::new().create(&name).unwrap());
        tokio::spawn(serve(pipe, state.clone()));
    }
}

#[cfg(unix)]
async fn accept_all(endpoint: Endpoint, state: Arc<Mutex<State>>, listening: std_mpsc::Sender<()>) {
    let Endpoint::Unix(path) = endpoint else {
        unreachable!("a socket on Unix");
    };
    let listener = tokio::net::UnixListener::bind(path).unwrap();
    listening.send(()).unwrap();
    loop {
        let (socket, _) = listener.accept().await.unwrap();
        tokio::spawn(serve(socket, state.clone()));
    }
}

async fn serve<S: AsyncRead + AsyncWrite + Unpin>(socket: S, state: Arc<Mutex<State>>) {
    let mut path = String::new();
    // The callback's error type is the library's.
    #[allow(clippy::result_large_err)]
    let agree = |request: &Request, mut response: Response| -> Result<Response, ErrorResponse> {
        path = request.uri().path().to_owned();
        let protocol = request.headers()["Sec-WebSocket-Protocol"].clone();
        let expected = match path.as_str() {
            "/api/control" => "rex.control.v1",
            _ => "rex.data.terminal.v1",
        };
        assert_eq!(protocol, expected);
        response
            .headers_mut()
            .insert("Sec-WebSocket-Protocol", protocol);
        Ok(response)
    };
    let Ok(ws) = tokio_tungstenite::accept_hdr_async(socket, agree).await else {
        return;
    };
    match path.as_str() {
        "/api/control" => serve_control(ws, state).await,
        "/api/data" => serve_data(ws, state).await,
        other => panic!("no such path: {other}"),
    }
}

async fn serve_control<S: AsyncRead + AsyncWrite + Unpin>(
    mut ws: WebSocketStream<S>,
    state: Arc<Mutex<State>>,
) {
    let hello = ws.next().await.unwrap().unwrap().into_text().unwrap();
    let hello: Value = serde_json::from_str(&hello).unwrap();
    assert_eq!(hello["type"], "hello");
    let welcome = json!({"type": "welcome", "protocol": "rex.control.v1",
        "limits": {"max_message_bytes": 1_048_576}});
    ws.send(Message::text(welcome.to_string())).await.unwrap();
    let (tx, mut dropped) = mpsc::unbounded_channel();
    {
        let mut st = lock(&state);
        st.controls += 1;
        st.drop_control = Some(tx);
    }
    loop {
        let msg = tokio::select! {
            _ = dropped.recv() => return,
            msg = ws.next() => msg,
        };
        let Some(Ok(Message::Text(text))) = msg else {
            return;
        };
        let request: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(request["type"], "request");
        // An event and an unknown message come between a call and its answer.
        for noise in [
            json!({"type": "event", "seq": 1, "payload": {"type": "x", "payload": {}}}),
            json!({"type": "later"}),
        ] {
            ws.send(Message::text(noise.to_string())).await.unwrap();
        }
        let method = request["method"].as_str().unwrap();
        let mut response = json!({"type": "response", "id": request["id"], "seq": 1});
        match answer(&state, method, &request["payload"]) {
            Ok(payload) => response["payload"] = payload,
            Err(code) => {
                response["error"] = json!({"code": code, "message": "scripted", "status": 400});
            }
        }
        ws.send(Message::text(response.to_string())).await.unwrap();
    }
}

fn answer(state: &Mutex<State>, method: &str, payload: &Value) -> Result<Value, &'static str> {
    let mut st = lock(state);
    let name = method.rsplit('.').next().unwrap();
    if let Some((failing, code)) = st.script.failing {
        if failing == name {
            return Err(code);
        }
    }
    assert_eq!(payload["session_id"], SESSION);
    match method {
        "session.attach" => return Ok(json!({})),
        "data.connect" => {
            assert_eq!(payload["block_id"], BLOCK);
            assert_eq!(payload["data_ref_id"], "terminal");
            return Ok(json!({"ticket": TICKET, "expires_in_ms": 60_000}));
        }
        _ => {}
    }
    assert!(method.starts_with("com.superlogical.terminal."), "{method}");
    assert_eq!(payload["block_id"], BLOCK);
    let args = &payload["args"];
    st.calls.push((name.to_owned(), args.clone()));
    let text = |text: &str| Value::from(text);
    Ok(match name {
        "format" => {
            let during = match st.script.every_format {
                true => st.script.during_format.clone(),
                false => st.script.during_format.take(),
            };
            if let (Some(bytes), Some(data)) = (during, &st.data) {
                let _ = data.send(Act::Send(bytes));
            }
            match &st.script.content {
                None => json!({"content": "\x1b[?2004hscreen\x1b[1;7H", "total": 21, "eof": true}),
                Some(content) => {
                    let first = &content[..content.len().min(1000)];
                    json!({"content": first, "id": 5, "total": content.len()})
                }
            }
        }
        "blob_read" => {
            assert_eq!(args["id"], 5);
            let content = st.script.content.as_ref().unwrap();
            let from = args["offset"].as_u64().unwrap() as usize;
            // Smaller parts than asked for, as the server may answer.
            let to = content.len().min(from + 900_000);
            let part = String::from_utf8_lossy(&content.as_bytes()[from..to]);
            json!({"id": 5, "data": text(&part), "total": content.len(), "eof": to == content.len()})
        }
        "modes" => json!({"screen": "primary",
            "modes": [{"name": "bracketed_paste", "number": 2004, "set": true}]}),
        "resize" => {
            if let Some(data) = &st.data {
                let (cols, rows) = (args["columns"].as_u64(), args["rows"].as_u64());
                let _ = data.send(Act::Send(resized(cols.unwrap(), rows.unwrap())));
            }
            json!({})
        }
        "write" => json!({"bytes_written": args["data"].as_str().unwrap().len()}),
        other => panic!("unexpected call: {other}"),
    })
}

async fn serve_data<S: AsyncRead + AsyncWrite + Unpin>(
    mut ws: WebSocketStream<S>,
    state: Arc<Mutex<State>>,
) {
    let hello = ws.next().await.unwrap().unwrap().into_data();
    assert_eq!(
        hello[..],
        [&[1][..], &(0..16).collect::<Vec<u8>>()].concat()
    );
    let reject = lock(&state).script.reject;
    if let Some(reason) = reject {
        let _ = ws.send(Message::binary(vec![0x82, reason])).await;
        return;
    }
    let mut welcome = vec![0x81; 1];
    welcome.extend([7; 16]);
    welcome.extend([0; 3]);
    welcome.extend(60_000u32.to_le_bytes());
    welcome.extend(NONCE.to_le_bytes());
    ws.send(Message::binary(welcome)).await.unwrap();
    let (tx, mut acts) = mpsc::unbounded_channel();
    lock(&state).data = Some(tx);
    let start = [&b"GHOSTSNP\x00\x01\x02"[..], &resized(80, 24)].concat();
    // Cut inside the first message.
    let (a, b) = start.split_at(20);
    for part in [a, b] {
        ws.send(Message::binary(part.to_vec())).await.unwrap();
    }
    loop {
        tokio::select! {
            act = acts.recv() => match act {
                Some(Act::Send(bytes)) => ws.send(Message::binary(bytes)).await.unwrap(),
                Some(Act::Close(code)) => {
                    let frame = CloseFrame { code: code.into(), reason: "".into() };
                    let _ = ws.close(Some(frame)).await;
                }
                Some(Act::Drop) | None => return,
            },
            msg = ws.next() => match msg {
                Some(Ok(Message::Close(Some(frame)))) => {
                    lock(&state).closes.push(frame.code.into());
                }
                Some(Ok(_)) => {}
                _ => return,
            },
        }
    }
}

impl Server {
    fn start(script: Script) -> Server {
        let endpoint = unique_endpoint();
        let state = Arc::new(Mutex::new(State {
            script,
            ..State::default()
        }));
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let (listening, ready) = std_mpsc::channel();
        let (to, shared) = (endpoint.clone(), state.clone());
        thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                tokio::select! {
                    () = accept_all(to, shared, listening) => {}
                    _ = stopped => {}
                }
            });
        });
        ready.recv().unwrap();
        Server {
            endpoint,
            state,
            _stop: stop,
        }
    }

    fn port(&self) -> RexPort {
        RexPort::new(self.endpoint.clone())
    }

    fn act(&self, act: Act) {
        let st = lock(&self.state);
        assert!(st.data.as_ref().unwrap().send(act).is_ok());
    }

    fn send(&self, bytes: impl Into<Vec<u8>>) {
        self.act(Act::Send(bytes.into()));
    }

    /// Like [`Server::send`], for a sender that may outlast the link: nothing is sent once the
    /// data connection has gone.
    fn offer(&self, bytes: impl Into<Vec<u8>>) {
        if let Some(data) = &lock(&self.state).data {
            let _ = data.send(Act::Send(bytes.into()));
        }
    }

    /// The input and resize calls so far.
    fn driven(&self) -> Vec<(String, Value)> {
        let st = lock(&self.state);
        let seeds = ["format", "modes", "blob_read"];
        let driven = st.calls.iter().filter(|(m, _)| !seeds.contains(&&**m));
        driven.cloned().collect()
    }

    fn wait_for(&self, what: &str, done: impl Fn(&Server) -> bool) {
        let start = Instant::now();
        while !done(self) {
            assert!(start.elapsed() < PATIENCE, "waiting for {what}");
            thread::sleep(Duration::from_millis(1));
        }
    }
}

#[cfg(unix)]
impl Drop for Server {
    fn drop(&mut self) {
        if let Endpoint::Unix(path) = &self.endpoint {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn open_sized(port: &RexPort, size: Size) -> Result<Box<dyn Link>, LinkError> {
    port.open(&RexPane::new(SESSION, BLOCK).unwrap().pane_id(), size, 500)
}

fn open(port: &RexPort) -> Box<dyn Link> {
    open_sized(port, Size::new(80, 24)).unwrap()
}

/// The next message, which must be a Snapshot: its offset, size, replay and epoch.
fn snapshot(link: &dyn Link) -> (u64, (u16, u16), String, u32) {
    match link.recv() {
        Ok(LinkMsg::Snapshot(s)) => (
            s.offset,
            (s.cols, s.rows),
            String::from_utf8(s.ansi().to_vec()).unwrap(),
            s.state().history_epoch,
        ),
        other => panic!("not a Snapshot: {other:?}"),
    }
}

/// Receives output until there are `len` bytes, checking that it starts at `from` and has no
/// gap.
fn output(link: &dyn Link, from: u64, len: usize) -> Vec<u8> {
    let mut all = Vec::new();
    while all.len() < len {
        match link.recv() {
            Ok(LinkMsg::Bytes { offset, bytes }) => {
                assert_eq!(offset, from + all.len() as u64);
                all.extend(bytes);
            }
            other => panic!("not output: {other:?}"),
        }
    }
    all
}

fn size_event(offset: u64, cols: u16, rows: u16) -> LinkMsg {
    LinkMsg::Event {
        offset,
        event: StreamEvent::Resize {
            cols,
            rows,
            cell_width_px: 8,
            cell_height_px: 16,
        },
    }
}

const SCREEN: &str = "\x1b[?2004hscreen\x1b[1;7H";

// A link opens with a Snapshot of the screen, then output from its offset on, and a size
// change comes in its place among the output.
#[test]
fn a_link_delivers_a_snapshot_then_the_stream() {
    let server = Server::start(Script::default());
    let port = server.port();
    let link = open(&port);
    assert_eq!(snapshot(&*link), (0, (80, 24), SCREEN.into(), 1));
    server.send(*b"one ");
    server.send([&b"two"[..], &resized(100, 30), b"three"].concat());
    assert_eq!(output(&*link, 0, 7), b"one two");
    assert_eq!(link.recv(), Ok(size_event(7, 100, 30)));
    assert_eq!(output(&*link, 7, 5), b"three");
    assert_eq!(server.driven(), [], "already the right size");
}

// The terminal takes the size the link was opened with before its screen is read, and output
// that comes meanwhile follows the Snapshot.
#[test]
fn opening_at_another_size_resizes_first() {
    let server = Server::start(Script {
        during_format: Some(b"meanwhile".to_vec()),
        ..Script::default()
    });
    let port = server.port();
    let link = open_sized(&port, Size::new(120, 40)).unwrap();
    assert_eq!(snapshot(&*link), (0, (120, 40), SCREEN.into(), 1));
    assert_eq!(output(&*link, 0, 9), b"meanwhile");
    let calls: Vec<String> = lock(&server.state)
        .calls
        .iter()
        .map(|c| c.0.clone())
        .collect();
    assert_eq!(calls, ["resize", "format", "modes"]);
}

// Input and resizes arrive as the right calls in the order they were sent; input the server
// cannot be sent is dropped and counted.
#[test]
fn input_and_resizes_arrive_in_order() {
    let server = Server::start(Script::default());
    let port = server.port();
    let link = open(&port);
    snapshot(&*link);
    for i in 0..20 {
        link.send(ClientMsg::Input(format!("k{i}\r").into_bytes()))
            .unwrap();
    }
    link.send(ClientMsg::Input(vec![0x1b, b'[', b'M', 0xff]))
        .unwrap();
    link.send(ClientMsg::Resize(Size::new(90, 20))).unwrap();
    link.send(ClientMsg::Input(b"\x1b[A".to_vec())).unwrap();
    assert_eq!(link.recv(), Ok(size_event(0, 90, 20)));
    server.wait_for("every call", |s| s.driven().len() == 22);
    let mut expected: Vec<(String, Value)> = (0..20)
        .map(|i| ("write".into(), json!({"data": format!("k{i}\r")})))
        .collect();
    expected.push(("resize".into(), json!({"columns": 90, "rows": 20})));
    expected.push(("write".into(), json!({"data": "\x1b[A"})));
    assert_eq!(server.driven(), expected);
    assert_eq!(port.diagnostics().dropped_inputs, 1);
}

// A paste larger than one message goes out in several, and the connection survives it.
#[test]
fn a_large_paste_is_sent_in_parts() {
    let server = Server::start(Script::default());
    let port = server.port();
    let link = open(&port);
    snapshot(&*link);
    let paste = "\x1b".repeat(400_000);
    link.send(ClientMsg::Input(paste.clone().into_bytes()))
        .unwrap();
    link.send(ClientMsg::Input(b"end".to_vec())).unwrap();
    let sent = |s: &Server| -> String {
        let calls = s.driven();
        calls
            .iter()
            .map(|c| c.1["data"].as_str().unwrap())
            .collect()
    };
    server.wait_for("the paste", |s| sent(s).ends_with("end"));
    assert_eq!(sent(&server), paste + "end");
    assert!(server.driven().len() > 2, "in parts");
    assert_eq!(port.diagnostics(), Default::default());
}

// A call the server refuses is counted and the link goes on.
#[test]
fn a_refused_call_does_not_end_the_link() {
    let server = Server::start(Script {
        failing: Some(("write", "conflict")),
        ..Script::default()
    });
    let port = server.port();
    let link = open(&port);
    snapshot(&*link);
    link.send(ClientMsg::Input(b"x".to_vec())).unwrap();
    server.wait_for("the failure", |_| port.diagnostics().failed_calls == 1);
    server.send(*b"still here");
    assert_eq!(output(&*link, 0, 10), b"still here");
}

// A Snapshot asked for later starts where the stream is, repeats the escape sequence the
// output was cut in, and loses nothing that came meanwhile.
#[test]
fn a_requested_snapshot_continues_the_stream() {
    let server = Server::start(Script::default());
    let port = server.port();
    let link = open(&port);
    snapshot(&*link);
    server.send(*b"red\x1b[3");
    assert_eq!(output(&*link, 0, 6), b"red\x1b[3");
    lock(&server.state).script.during_format = Some(b"1mtext".to_vec());
    link.send(ClientMsg::SnapshotRequest { history_rows: 0 })
        .unwrap();
    assert_eq!(snapshot(&*link), (3, (80, 24), SCREEN.into(), 2));
    assert_eq!(output(&*link, 3, 9), b"\x1b[31mtext");
}

// Of a rendering over the cap the Snapshot keeps the modes and the most recent whole rows,
// even when the cut lands inside a character.
#[test]
fn a_long_scrollback_is_seeded_from_its_end() {
    let row =
        |i: usize| format!("\x1b[0m\x1b[38;5;1mrow {i:06} \u{65e5}\u{672c}\u{8a9e}\x1b[0m\r\n");
    for shift in 0..3 {
        let rows: String = (0..90_000).map(row).collect();
        let content = format!("\x1b[?2004h{}\r\n{rows}\x1b[24;1H", "x".repeat(shift));
        assert!(content.len() > 3 * 1024 * 1024);
        let server = Server::start(Script {
            content: Some(content.clone()),
            ..Script::default()
        });
        let port = server.port();
        let link = open(&port);
        let (_, _, ansi, _) = snapshot(&*link);
        let kept = ansi.strip_prefix("\x1b[?2004h").unwrap();
        assert!(content.ends_with(kept), "the end, unbroken");
        assert!(kept.starts_with("\x1b[0m\x1b[38;5;1mrow "), "a whole row");
        assert!(ansi.len() <= 2 * 1024 * 1024 && ansi.len() > 2 * 1024 * 1024 - 100);
    }
}

#[test]
fn an_exited_program_ends_the_link_after_its_output() {
    let server = Server::start(Script::default());
    let port = server.port();
    let link = open(&port);
    snapshot(&*link);
    let exited = message(&json!({"type": "child_exited", "exit_code": 0}));
    server.send([&b"bye"[..], &exited].concat());
    assert_eq!(output(&*link, 0, 3), b"bye");
    assert_eq!(link.recv(), Ok(LinkMsg::Ended(WireEndReason::PaneExited)));
    assert_eq!(link.recv(), Err(LinkError::Closed));
}

// A program that exits while its screen is being read is still shown before the end.
#[test]
fn an_exit_during_the_seed_still_shows_the_screen() {
    let server = Server::start(Script {
        during_format: Some(message(&json!({"type": "child_exited", "exit_code": 1}))),
        ..Script::default()
    });
    let port = server.port();
    let link = open(&port);
    snapshot(&*link);
    assert_eq!(link.recv(), Ok(LinkMsg::Ended(WireEndReason::PaneExited)));
}

#[test]
fn close_codes_say_whether_the_pane_is_gone() {
    for (code, expected) in [
        (4000, Ok(LinkMsg::Ended(WireEndReason::PaneNotFound))),
        (1000, Ok(LinkMsg::Ended(WireEndReason::Detached))),
        (1001, Err(LinkError::Closed)),
        (1011, Err(LinkError::Closed)),
        (1013, Err(LinkError::Closed)),
    ] {
        let server = Server::start(Script::default());
        let port = server.port();
        let link = open(&port);
        snapshot(&*link);
        server.act(Act::Close(code));
        assert_eq!(link.recv(), expected, "close code {code}");
    }
}

// A broken data connection ends only its link; the next open uses the same control
// connection.
#[test]
fn a_dropped_data_connection_closes_the_link() {
    let server = Server::start(Script::default());
    let port = server.port();
    let link = open(&port);
    snapshot(&*link);
    server.act(Act::Drop);
    assert_eq!(link.recv(), Err(LinkError::Closed));
    server.wait_for("sends to fail", |_| {
        link.send(ClientMsg::Input(b"x".to_vec())).is_err()
    });
    let again = open(&port);
    snapshot(&*again);
    assert_eq!(lock(&server.state).controls, 1);
}

// A broken control connection ends the links that call through it, and the next open makes
// a new one.
#[test]
fn a_dropped_control_connection_closes_its_links() {
    let server = Server::start(Script::default());
    let port = server.port();
    let link = open(&port);
    snapshot(&*link);
    let tx = lock(&server.state).drop_control.take().unwrap();
    tx.send(()).unwrap();
    assert_eq!(link.recv(), Err(LinkError::Closed));
    let again = open(&port);
    snapshot(&*again);
    assert_eq!(lock(&server.state).controls, 2);
}

// `close` wakes a `recv` that waits in another thread, later sends fail, and the server is
// told the stream is over.
#[test]
fn close_wakes_a_blocked_recv() {
    let server = Server::start(Script::default());
    let port = server.port();
    let link: Arc<dyn Link> = Arc::from(open(&port));
    snapshot(&*link);
    let (tx, woken) = std_mpsc::channel();
    let reader = {
        let link = link.clone();
        thread::spawn(move || tx.send(link.recv()).unwrap())
    };
    assert!(woken.recv_timeout(Duration::from_millis(50)).is_err());
    link.close();
    link.close();
    assert_eq!(woken.recv_timeout(PATIENCE), Ok(Err(LinkError::Closed)));
    reader.join().unwrap();
    let input = ClientMsg::Input(b"x".to_vec());
    assert_eq!(link.send(input), Err(LinkError::Closed));
    server.wait_for("the close frame", |s| lock(&s.state).closes == [1000]);
}

// Dropping the port and the link at once still tells the server, though nothing is left to
// drive the runtime but the runtime itself.
#[test]
fn dropping_everything_closes_the_connection() {
    let server = Server::start(Script::default());
    let port = server.port();
    let link = open(&port);
    drop(port);
    snapshot(&*link);
    drop(link);
    server.wait_for("the close frame", |s| lock(&s.state).closes == [1000]);
}

#[test]
fn detach_closes_the_stream_and_ends_the_link() {
    let server = Server::start(Script::default());
    let port = server.port();
    let link = open(&port);
    snapshot(&*link);
    link.send(ClientMsg::Detach).unwrap();
    assert_eq!(link.recv(), Err(LinkError::Closed));
    server.wait_for("the close frame", |s| lock(&s.state).closes == [1000]);
}

#[test]
fn refused_opens_say_why() {
    let refused = |script: Script| {
        let server = Server::start(script);
        open_sized(&server.port(), Size::new(80, 24)).err().unwrap()
    };
    for reason in [1, 3] {
        let error = refused(Script {
            reject: Some(reason),
            ..Script::default()
        });
        assert_eq!(error, LinkError::NotFound);
    }
    let error = refused(Script {
        reject: Some(2),
        ..Script::default()
    });
    assert!(matches!(error, LinkError::Refused(text) if text.contains("already")));
    for method in ["attach", "connect"] {
        let error = refused(Script {
            failing: Some((method, "session_not_found")),
            ..Script::default()
        });
        assert_eq!(error, LinkError::NotFound);
    }
    let nobody = RexPort::new(unique_endpoint());
    let error = open_sized(&nobody, Size::new(80, 24)).err().unwrap();
    assert!(matches!(error, LinkError::Io(_)));
}

/// Every message for `time`, as they come.
fn messages_for(link: &Arc<dyn Link>, time: Duration) -> Vec<LinkMsg> {
    let (tx, rx) = std_mpsc::channel();
    let reader = {
        let link = link.clone();
        thread::spawn(move || {
            while let Ok(msg) = link.recv() {
                let _ = tx.send(msg);
            }
        })
    };
    thread::sleep(time);
    link.close();
    reader.join().unwrap();
    rx.try_iter().collect()
}

fn reasons(msgs: &[LinkMsg]) -> Vec<SnapshotReason> {
    msgs.iter()
        .filter_map(|msg| match msg {
            LinkMsg::Snapshot(s) => Some(s.reason),
            _ => None,
        })
        .collect()
}

// Output that came while the screen was fetched may be on it twice, so the screen is fetched
// again once the output pauses; that Snapshot continues the stream.
#[test]
fn a_contended_snapshot_is_followed_by_another() {
    let server = Server::start(Script {
        during_format: Some(b"meanwhile".to_vec()),
        ..Script::default()
    });
    let port = server.port();
    let link: Arc<dyn Link> = Arc::from(open(&port));
    let msgs = messages_for(&link, Duration::from_millis(800));
    assert_eq!(
        reasons(&msgs),
        [SnapshotReason::Subscribe, SnapshotReason::Invalidated]
    );
    let Some(LinkMsg::Snapshot(last)) = msgs.last() else {
        panic!("ends with the Snapshot: {msgs:?}");
    };
    assert_eq!((last.offset, last.state().history_epoch), (9, 2));
}

#[test]
fn an_uncontended_snapshot_is_the_only_one() {
    let server = Server::start(Script::default());
    let port = server.port();
    let link: Arc<dyn Link> = Arc::from(open_sized(&port, Size::new(90, 20)).unwrap());
    let msgs = messages_for(&link, Duration::from_millis(800));
    assert_eq!(reasons(&msgs), [SnapshotReason::Subscribe]);
}

// A program that prints all the time, during every fetch too, causes only so many.
#[test]
fn endless_output_gets_a_bounded_number_of_snapshots() {
    let server = Server::start(Script {
        during_format: Some(b"x".to_vec()),
        every_format: true,
        ..Script::default()
    });
    let port = server.port();
    let link: Arc<dyn Link> = Arc::from(open(&port));
    let reader = {
        let link = link.clone();
        thread::spawn(move || messages_for(&link, Duration::from_secs(7)))
    };
    // The reader closes the link when its time is up, a moment before it is seen to finish.
    while !reader.is_finished() {
        server.offer(*b"y");
        thread::sleep(Duration::from_millis(10));
    }
    let msgs = reader.join().unwrap();
    let mut expected = vec![SnapshotReason::Subscribe];
    expected.extend([SnapshotReason::Invalidated; 3]);
    assert_eq!(reasons(&msgs), expected);
    // Nothing of the stream is lost or out of place around them.
    let mut next = 0;
    for msg in &msgs {
        match msg {
            LinkMsg::Snapshot(s) => assert_eq!(s.offset, next),
            LinkMsg::Bytes { offset, bytes } => {
                assert_eq!(*offset, next);
                next += bytes.len() as u64;
            }
            other => panic!("{other:?}"),
        }
    }
}

// A Snapshot of the alternate screen has no primary one, which is fetched when the program
// goes back to it. After that, leaving the alternate screen fetches nothing.
#[test]
fn leaving_the_alternate_screen_fetches_the_primary_one() {
    let server = Server::start(Script {
        content: Some("\x1b[?1049hfull screen".into()),
        ..Script::default()
    });
    let port = server.port();
    let link: Arc<dyn Link> = Arc::from(open(&port));
    assert_eq!(snapshot(&*link).2, "\x1b[?1049hfull screen");
    lock(&server.state).script.content = Some("history\r\nprompt".into());
    server.send(*b"\x1b[?25h\x1b[?10");
    server.send(*b"49;2004l");
    assert_eq!(output(&*link, 0, 19).len(), 19);
    assert_eq!(
        snapshot(&*link),
        (19, (80, 24), "history\r\nprompt".into(), 2)
    );
    server.send(*b"\x1b[?1049h\x1b[?1049l");
    let msgs = messages_for(&link, Duration::from_millis(500));
    assert_eq!(reasons(&msgs), []);
}

// A Snapshot the caller asks for while another is owed does for both.
#[test]
fn a_requested_snapshot_replaces_the_one_owed() {
    let server = Server::start(Script {
        during_format: Some(b"meanwhile".to_vec()),
        ..Script::default()
    });
    let port = server.port();
    let link: Arc<dyn Link> = Arc::from(open(&port));
    snapshot(&*link);
    link.send(ClientMsg::SnapshotRequest { history_rows: 0 })
        .unwrap();
    let msgs = messages_for(&link, Duration::from_millis(500));
    assert_eq!(reasons(&msgs), [SnapshotReason::Requested]);
}

// A program that exits while a Snapshot is owed leaves the right screen behind it.
#[test]
fn an_exit_with_a_snapshot_owed_delivers_it_first() {
    let exited = message(&json!({"type": "child_exited", "exit_code": 0}));
    let server = Server::start(Script {
        during_format: Some([&b"bye"[..], &exited].concat()),
        ..Script::default()
    });
    let port = server.port();
    let link = open(&port);
    assert_eq!(snapshot(&*link).0, 0);
    assert_eq!(output(&*link, 0, 3), b"bye");
    assert_eq!(snapshot(&*link).0, 3);
    assert_eq!(link.recv(), Ok(LinkMsg::Ended(WireEndReason::PaneExited)));
}

// A program that exits while the screen is fetched again: its last output is shown even if
// that fetch fails because the terminal went with it.
#[test]
fn an_exit_during_another_fetch_loses_no_output() {
    let server = Server::start(Script {
        during_format: Some(b"one".to_vec()),
        ..Script::default()
    });
    let port = server.port();
    let link = open(&port);
    snapshot(&*link);
    let exited = message(&json!({"type": "child_exited", "exit_code": 0}));
    {
        let mut st = lock(&server.state);
        st.script.during_format = Some([&b"two"[..], &exited].concat());
        st.script.failing = Some(("modes", "not_found"));
    }
    assert_eq!(output(&*link, 0, 6), b"onetwo");
    assert_eq!(link.recv(), Ok(LinkMsg::Ended(WireEndReason::PaneExited)));
}

const CALL: Duration = Duration::from_secs(5);

fn pane() -> RexPane {
    RexPane::new(SESSION, BLOCK).unwrap()
}

// A blocking client opens its connection with the first call, and its calls reach the server.
#[test]
fn a_blocking_client_calls_from_an_ordinary_thread() {
    let server = Server::start(Script::default());
    let client = RexClient::new(server.endpoint.clone());
    assert!(client.closed_within(Duration::ZERO), "none opened yet");
    assert_eq!(client.connect(CALL), Ok(0));
    let args = json!({"data": "ls\r"});
    let reply = client.call_terminal(&pane(), "write", args.clone(), CALL);
    assert_eq!(reply, Ok(json!({"bytes_written": 3})));
    assert_eq!(server.driven(), [("write".to_owned(), args)]);
    assert_eq!(
        client.call("session.attach", json!({"session_id": SESSION}), CALL),
        Ok(json!({}))
    );
    assert!(!client.closed_within(Duration::from_millis(20)));
    assert_eq!(lock(&server.state).controls, 1, "one connection for all");
}

// The server's refusal comes back as its error, and the connection stays.
#[test]
fn a_blocking_client_reports_a_refused_call() {
    let server = Server::start(Script {
        failing: Some(("write", "not_found")),
        ..Script::default()
    });
    let client = RexClient::new(server.endpoint.clone());
    let reply = client.call_terminal(&pane(), "write", json!({"data": "x"}), CALL);
    match reply {
        Err(ControlError::Api(e)) => assert_eq!(e.code, "not_found"),
        other => panic!("{other:?}"),
    }
    assert!(!client.closed_within(Duration::from_millis(20)));
}

// A dropped connection is seen as closed, and the next call opens another.
#[test]
fn a_blocking_client_reconnects_after_a_drop() {
    let server = Server::start(Script::default());
    let client = RexClient::new(server.endpoint.clone());
    client.connect(CALL).unwrap();
    let tx = lock(&server.state).drop_control.take().unwrap();
    tx.send(()).unwrap();
    assert!(client.closed_within(PATIENCE));
    let reply = client.call_terminal(&pane(), "write", json!({"data": "x"}), CALL);
    assert_eq!(reply, Ok(json!({"bytes_written": 1})));
    assert_eq!(lock(&server.state).controls, 2);
}

// A listener hears each connection as it is made and every event the server sends on it; a
// second listener hears the same from when it began.
#[test]
fn a_blocking_clients_listener_hears_connections_and_events() {
    let server = Server::start(Script::default());
    let client = RexClient::new(server.endpoint.clone());
    let heard = client.events();
    let next = |rx: &std_mpsc::Receiver<ClientEvent>| rx.recv_timeout(PATIENCE).unwrap();
    let kind = |e: ClientEvent| match e {
        ClientEvent::Event(e) => e.kind,
        other => panic!("{other:?}"),
    };
    client.connect(CALL).unwrap();
    assert_eq!(next(&heard), ClientEvent::Connected);
    // The scripted server sends one event before each answer.
    client
        .call("session.attach", json!({"session_id": SESSION}), CALL)
        .unwrap();
    assert_eq!(kind(next(&heard)), "x");
    let late = client.events();
    let tx = lock(&server.state).drop_control.take().unwrap();
    tx.send(()).unwrap();
    assert!(client.closed_within(PATIENCE));
    client
        .call("session.attach", json!({"session_id": SESSION}), CALL)
        .unwrap();
    for rx in [&heard, &late] {
        assert_eq!(next(rx), ClientEvent::Connected);
        assert_eq!(kind(next(rx)), "x");
    }
    assert!(heard.try_recv().is_err());
}

// No server at the endpoint: the call fails, and a later one tries again.
#[test]
fn a_blocking_client_fails_without_a_server() {
    let client = RexClient::new(unique_endpoint());
    assert!(client.connect(CALL).is_err());
    assert!(client.call("server.status", json!({}), CALL).is_err());
    assert!(client.closed_within(PATIENCE));
}
