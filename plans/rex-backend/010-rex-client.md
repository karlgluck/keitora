# Stage: the rex client crate and its stream port

Branch `llm/<user>/keitora/rex-backend`. Proposal: `plans/rex-backend.md`.

Reading convention: **Decision** lines are binding. **Verified** lines were checked against a
running rex server (1.0.1, API revision 31, Windows). **Open** lines are not settled.
Code and commit messages never carry task numbers, stage names or plan paths (`AGENTS.md`).

## Goal

A new workspace crate, `crates/keitora-rex`, that lets Keitora show and drive one rex terminal
through the seam it already has: `keitora_term::stream::StreamPort` / `Link`
(`crates/keitora-term/src/stream/port.rs`). Nothing in the app is rewired in this stage, and no
herdr code changes. The crate is additive.

**Done when:**
- `RexPort` implements `StreamPort`; a `ByteStream` built on it renders a live rex terminal into a
  `TermModel`, takes input and resizes.
- `cargo test --workspace` and `cargo clippy --workspace --all-targets` are green.
- The crate's unit tests cover every piece of pure logic listed under Tests, and an in-process
  fake server test covers the open path end to end.
- An `#[ignore]`d live test passes against a locally running rex server.

## Where the protocol is written down

A running rex server serves its own wire documentation: `GET /llms.txt` (Markdown) and
`GET /api/help` (JSON Schema for every method) on its local endpoint. `rex api describe <method>`
prints one method. The public website does not carry the transport sections. Do not commit copies
of that documentation.

## The protocol, as verified

**Endpoint.** `rex server status` prints an `endpoint:` line: on Windows
`npipe:////./pipe/rex-<account SID>`, elsewhere a Unix socket path. The server speaks HTTP/1.1 on
it; any host name works.

**Verified: opening the Windows pipe.** The pipe must be opened with
`SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION`. A plain open is answered `403` with
`{"error":"connection was not classified by its listener"}` on every path.
`tokio::net::windows::named_pipe::ClientOptions::security_qos_flags` sets it.

**Control connection.** One WebSocket at `GET /api/control`, subprotocol `rex.control.v1`. Every
message is one JSON object in one text message.
- Client sends, within 5 s: `{"type":"hello","api_revision":31,"client":{"kind":"app","platform":"windows","name":"keitora","version":"…"}}`. Keep it under 512 bytes, uncompressed.
- Server answers `{"type":"welcome","protocol":"rex.control.v1","limits":{"max_message_bytes":1048576},"client":{"id":"client:<uuid>","reconnect_token":"…"},…}`. Check `type` and `protocol`.
- Request: `{"type":"request","id":"<unique non-empty string>","method":"…","payload":{…}}`.
- Response (**verified** shape): `{"type":"response","id":"…","seq":N,"payload":{…}}`. Read the
  server's `/llms.txt` for the error shape before coding it.
- `event` messages arrive unasked; skip any `type` you don't know.
- Block methods are called as `com.superlogical.terminal.<name>` with payload
  `{"session_id","block_id","args":{…}}`.
- The server pings; answer with pongs.

**Data connection.** One WebSocket per shown block at `GET /api/data`, subprotocol
`rex.data.terminal.v1`, never compressed. Bytes flow server to client only.
1. The control connection must be attached to the block's session: `session.attach {session_id}`.
2. `data.connect {session_id, block_id, data_ref_id:"terminal", subprotocol:"rex.data.terminal.v1"}`
   returns `{ticket, expires_in_ms}`. The ticket is 16 bytes as 22 base64url characters, no padding,
   single use.
3. Within 5 s send HELLO as one binary message: `0x01` then the 16 ticket bytes.
4. The server answers with one binary message. WELCOME is exactly 32 bytes: `0x81`, a 16-byte
   reconnect token, 3 zero bytes, a little-endian `u32` resume window in ms, a little-endian `u64`
   channel nonce (never zero). REJECT is 2 bytes: `0x82` then a reason (`0x01` unknown or used
   ticket, `0x02` this client already has a connection to that source, `0x03` stream unavailable,
   `0x05` malformed or late, `0x06` server failed, `0x07` wrong subprotocol).
5. After WELCOME every binary message is 1 to 65,536 stream bytes. Message boundaries mean nothing.

**The terminal stream.**
- **Verified:** it begins with a binary snapshot whose first 8 bytes are `GHOSTSNP`. It is not VT
  and `alacritty_terminal` cannot replay it.
- **Verified:** the snapshot ends exactly where the first Rex message begins. Rex messages are APC
  sequences `ESC _ rex1;<nonce>;<json> ESC \`, with `<nonce>` the WELCOME's nonce in decimal. The
  first is always `resize`: `{"type":"resize","cols":80,"rows":24,"cell_width_px":8,"cell_height_px":16,"owner":null}`.
- Later Rex messages: another `resize` on each size change; `theme` (default colours);
  `child_exited` with `exit_code` (no more program output follows, the stream stays open). Skip an
  unknown `type`. An APC whose nonce does not match was printed by a program: pass it through.
- Everything else after the snapshot is the program's raw VT output.

**Close codes on a data connection.** `1000` stream ended; `1001` keepalive timeout or provider
cancelled; `1008` no such data source; `1011` block failed; `1013` start a new stream with a new
ticket; `4000` the block closed, do not reconnect.

**Methods this stage calls** (all **verified** to exist; shapes from `rex api describe`):
- `com.superlogical.terminal.format` args `{format:"vt", extra_cursor:true, extra_modes:true,
  extra_style:true, extra_scrolling_region:true, extra_keyboard:true, extra_kitty_keyboard:true,
  max_bytes:N}` → `{content, id?, total?, eof?}`. `content` is escape sequences that redraw the
  screen and scrollback. With `max_bytes`, a reply carrying `id` has more: read it with
  `com.superlogical.terminal.blob_read {id, offset, max_bytes}`.
- `com.superlogical.terminal.write` args `{data: string}` → `{bytes_written}`. Types text as if
  the user typed it; may hold escape sequences.
- `com.superlogical.terminal.resize` args `{columns, rows, cell_width_px?, cell_height_px?}`.
  **Verified:** applies at once when the block has no owner.
- `com.superlogical.terminal.modes` → a list of `{name, number, ansi, set, default?}`; `ansi:false`
  entries are DEC private modes.

## Design

**Decision: crate layout.** `crates/keitora-rex`, added to the root `members`, `[lints] workspace
= true`. Dependencies: `keitora-term` (default features off: the `herdr` feature is not needed),
`tokio` (current-thread runtime, net, time, sync, io-util), `tokio-tungstenite` (no TLS, no
default features beyond the client handshake), `serde`, `serde_json`, `base64`. Modules:

| Module | Holds |
|---|---|
| `endpoint` | `Endpoint` (Windows pipe name or Unix socket path), parsing the `endpoint:` line, `Endpoint::local()` that asks `rex server status`, and the async connect (pipe with the QoS flags; `UnixStream`). |
| `control` | The control connection: hello/welcome, request ids, response matching, error mapping, event fan-out. |
| `data` | HELLO/WELCOME/REJECT encode and decode, and the stream splitter. |
| `seed` | Building a `Snapshot` from `format` + `modes`. |
| `port` | `RexPort: StreamPort` and its `Link`. |

**Decision: threading.** The crate owns one current-thread tokio runtime on one dedicated thread,
shared by every link of a `RexPort`. All sockets live there. The `Link` contract is synchronous:
`recv` blocks on a std channel fed by the link's task; `send` hands the message to the link's task
over a tokio channel and returns; `close` cancels the task and wakes a blocked `recv` with
`Err(LinkError::Closed)`. Nothing polls. One control connection per `RexPort`, opened lazily and
reopened on the next `open` after it drops.

**Decision: pane addressing.** `PaneId` carries `"<session_id> <block_id>"`
(`session:<uuid> block:<uuid>`, one space). A `RexPane { session, block }` type parses and prints
it; a malformed id is `LinkError::NotFound`.

**Decision: `open`.**
1. Ensure the control connection; `session.attach` (attaching twice must be harmless: confirm
   against the live server, and tolerate the error if it is not).
2. `data.connect`, open the data WebSocket, HELLO, read WELCOME. REJECT `0x01`/`0x03` →
   `LinkError::NotFound`; other reasons → `LinkError::Refused` with the reason named.
3. Feed stream bytes to the splitter until it yields the first `resize`. Everything before it is
   the snapshot: drop it.
4. Send `terminal.resize` to the size `open` was given if it differs.
5. Seed: call `format` (vt, with the extras above) and `modes`, build a `Snapshot`, and deliver it
   as the first `LinkMsg`. `open` returns once the WELCOME arrived; the Snapshot is the first
   `recv`, as the trait requires.
6. From then on: program bytes → `LinkMsg::Bytes { offset, bytes }` with the link's own running
   offset (the count of program bytes delivered, Rex messages excluded, starting at the
   Snapshot's `offset`); `resize` → `LinkMsg::Event { StreamEvent::Resize }`; `theme` → ignored
   (the pane's theme decides colours); `child_exited` → `LinkMsg::Ended(WireEndReason::PaneExited)`.

**Decision: the seed race.** `format` carries no stream position, so program output between the
snapshot and the `format` reply is in both the seed and the byte stream. Bytes received after the
first `resize` are all delivered, in order, after the Snapshot, and never trimmed: trimming could
split an escape sequence.
**Verified:** this can leave a wrong screen, not only a brief double draw. In one live run the
shell banner arrived during the `format` call, was drawn twice, and later cursor-addressed output
landed on stale rows and stayed there. So a seed that had output held behind it is followed by one
more seed once the stream has been quiet, repeated while a re-seed is itself contended, bounded by
a small number of tries and an overall deadline.

**Decision: leaving the alternate screen.** `format` returns only the alternate screen while a
full-screen program runs, so a seed taken then has no primary screen. When the output later leaves
the alternate screen, the link fetches a fresh seed.

**Open:** the cursor shape is not in `format` or `modes`, so a seed starts with the default shape
until the program sets it again.

**Decision: building the Snapshot.** `SnapshotPayload::VtReplay { ansi, state }`.
- `ansi`: the `format` content.
- `cols`/`rows`/cell pixels: from the most recent `resize`.
- Cursor position and visibility, and `alternate_screen`: replay `ansi` into a headless
  `alacritty_terminal` `Term` of that size and read them off it, rather than parsing escape
  sequences by hand. (`keitora-term` already depends on `alacritty_terminal = "=0.26.0"`; use the
  same pin, or a helper in `keitora-term` if one is cleaner to add.)
- `modes`: the DEC private entries of `terminal.modes` as `(number, set)`.
- History: this stage does not page history. Set `history_first_row = oldest_row = 0`,
  `history_epoch` to a per-link counter bumped on each Snapshot, and
  `history_rows_sent = window_rows` so `ByteStream` never asks for more
  (`crates/keitora-term/src/stream/byte_stream.rs:119`). Scrollback already in the `format`
  content lands in the model's own history through the replay.
- **Decision: bounding the seed.** Call `format` with `max_bytes`. If the reply is whole, use it.
  If more remains, keep the head only as far as the mode prelude needs and fetch the tail of the
  result with `blob_read` so the seed is the most recent output, cut at a row boundary (`\r\n`)
  and capped at 2 MiB. **Open:** whether a tail cut at a row boundary replays cleanly must be
  checked against the live server with a long scrollback; if it does not, fall back to fetching
  the whole result up to the cap and say so in the report.

**Decision: `ClientMsg` mapping.**
| `ClientMsg` | rex call |
|---|---|
| `Input(bytes)` | `terminal.write {data}`. `data` is a JSON string: valid UTF-8 goes as is. Input that is not valid UTF-8 cannot be sent this way; drop it and count it in a diagnostic, never panic. |
| `Resize(size)` | `terminal.resize {columns, rows}`. The confirmation is the stream's `resize`. |
| `SnapshotRequest` | Re-run the seed and deliver a new `Snapshot` at the current offset. |
| `HistoryRequest` | Never sent, given the history fields above; answer nothing. |
| `Detach` | Close the data WebSocket with status 1000, then end the link. |

Calls for one link run one at a time in send order, so input is never reordered.

**Decision: ending and errors.** Data close `4000` → `LinkMsg::Ended(PaneNotFound)`. `1000` →
`Ended(Detached)`. Any other close, or a dropped socket → `recv` returns `Err(LinkError::Closed)`;
`ByteStream` reconnects with a fresh `open` and resets from the new Snapshot. The RESUME handshake
is out of scope for this stage. A control connection that drops fails pending calls and closes
its links the same way.

## Tests (same change as the code)

Pure logic, unit-tested:
- The stream splitter, fed in every chunking: snapshot dropped up to the first matching `resize`;
  a Rex message split across chunks at each byte; an APC with a foreign nonce passed through
  untouched; `ESC` at a chunk end held back, then released when it is not an APC; an unterminated
  APC bounded (a cap after which it is passed through); unknown Rex `type` skipped; byte offsets
  count program bytes only.
- HELLO encoding, WELCOME decoding (length, tag, nonce, resume window), every REJECT reason.
- Ticket decoding (22 base64url characters, no padding; a bad one is an error).
- `RexPane` parse and print; endpoint line parsing for both forms.
- Control: request/response matching by id with interleaved events; the error shape; unknown
  message types skipped.
- Seed: a `Snapshot` built from a sample `format` content has the right size, cursor and modes.

In-process fake server (a tokio named pipe server on Windows, a Unix socket elsewhere, speaking
just enough of both WebSockets): `open` delivers a Snapshot then bytes with contiguous offsets; a
`resize` message becomes an event; `child_exited` ends the link; `Input` and `Resize` arrive as the
right calls in order; close `4000` ends with `PaneNotFound`; a dropped data socket gives
`Err(Closed)`; `close` wakes a blocked `recv`.

Live test, `#[ignore]`: creates its own session with `rex new`, opens it through a real
`ByteStream` into a `TermModel`, types a command, sees its output in the model, resizes, and kills
the session it created. It touches no other session.

## Out of scope

Wiring into the app, `keitora-core` or `keitora-live`; session creation and lifecycle; remote
endpoints (SSH, Tailscale); RESUME; history paging; block ownership.

## Rules that apply

- Placeholder names only in fixtures, examples and tests (`AGENTS.md`): `proj`, `main`, `alpha`,
  `C:/Users/x/…`. Never a real machine, user, SID or path; build fixtures by hand.
- No task numbers, stage names or plan paths in code or commit messages.
- New logic ships with `#[cfg(test)]` coverage in the same change.
