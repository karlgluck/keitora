//! The data connection's bytes: its binary handshake, and splitting a terminal's stream into
//! program output and rex's own messages.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::Deserialize;

pub(crate) const PATH: &str = "/api/data";
pub(crate) const PROTOCOL: &str = "rex.data.terminal.v1";
/// The block data source that streams a terminal.
pub(crate) const DATA_REF: &str = "terminal";

const HELLO: u8 = 0x01;
const RESUME: u8 = 0x02;
const WELCOME: u8 = 0x81;
const REJECT: u8 = 0x82;

/// Decodes a ticket: 16 bytes as 22 base64url characters without padding.
pub(crate) fn decode_ticket(text: &str) -> Option<[u8; 16]> {
    URL_SAFE_NO_PAD.decode(text).ok()?.try_into().ok()
}

pub(crate) fn encode_hello(ticket: &[u8; 16]) -> Vec<u8> {
    let mut hello = vec![HELLO];
    hello.extend_from_slice(ticket);
    hello
}

/// Asks to go on with a stream whose connection dropped: the token of its latest welcome, and
/// how many of the stream's bytes were received, counted over all its connections.
pub(crate) fn encode_resume(token: &[u8; 16], received: u64) -> Vec<u8> {
    let mut resume = vec![RESUME];
    resume.extend_from_slice(token);
    resume.extend_from_slice(&received.to_le_bytes());
    resume
}

/// The server's acceptance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Welcome {
    /// What resumes the stream on a later connection. Each welcome brings a new one.
    pub token: [u8; 16],
    /// How long the server keeps a dropped stream.
    pub resume_window_ms: u32,
    /// Marks rex's own messages in the stream, so a program cannot forge them.
    pub nonce: u64,
}

/// Why the server refused a data connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reject {
    UnknownTicket,
    AlreadyConnected,
    Unavailable,
    LimitReached,
    Malformed,
    ServerFailed,
    WrongSubprotocol,
    Other(u8),
}

impl Reject {
    fn from_reason(reason: u8) -> Reject {
        match reason {
            0x01 => Reject::UnknownTicket,
            0x02 => Reject::AlreadyConnected,
            0x03 => Reject::Unavailable,
            0x04 => Reject::LimitReached,
            0x05 => Reject::Malformed,
            0x06 => Reject::ServerFailed,
            0x07 => Reject::WrongSubprotocol,
            other => Reject::Other(other),
        }
    }

    pub(crate) fn describe(self) -> String {
        match self {
            Reject::UnknownTicket => "the ticket is unknown or used up".into(),
            Reject::AlreadyConnected => "this client already has a connection to the pane".into(),
            Reject::Unavailable => "the stream is not available".into(),
            Reject::LimitReached => "too many connections".into(),
            Reject::Malformed => "the handshake was malformed or late".into(),
            Reject::ServerFailed => "the server failed".into(),
            Reject::WrongSubprotocol => "the ticket is for another subprotocol".into(),
            Reject::Other(reason) => format!("reason {reason:#04x}"),
        }
    }
}

/// The server's answer to the hello.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reply {
    Welcome(Welcome),
    Reject(Reject),
}

/// Decodes the server's answer; `None` if it is neither a WELCOME nor a REJECT.
pub(crate) fn decode_reply(msg: &[u8]) -> Option<Reply> {
    match *msg.first()? {
        WELCOME => {
            // Tag, 16 bytes of reconnect token, 3 zero bytes, then the two integers.
            let msg: &[u8; 32] = msg.try_into().ok()?;
            let resume_window_ms = u32::from_le_bytes(msg[20..24].try_into().ok()?);
            let nonce = u64::from_le_bytes(msg[24..].try_into().ok()?);
            (nonce != 0).then_some(Reply::Welcome(Welcome {
                token: msg[1..17].try_into().ok()?,
                resume_window_ms,
                nonce,
            }))
        }
        REJECT if msg.len() == 2 => Some(Reply::Reject(Reject::from_reason(msg[1]))),
        _ => None,
    }
}

const ESC: u8 = 0x1b;
/// The longest body one of rex's messages may have. One that has not ended by then is no
/// message, and holding it back any longer would hold the screen back.
const MESSAGE_CAP: usize = 64 * 1024;

/// The size of a terminal, as its stream says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub(crate) struct Geometry {
    pub cols: u16,
    pub rows: u16,
    #[serde(default)]
    pub cell_width_px: u32,
    #[serde(default)]
    pub cell_height_px: u32,
}

/// One of rex's own messages in the stream. The pane's theme decides the colours, so `theme`
/// is among the ones not known here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum RexMessage {
    Resize(Geometry),
    /// The program exited; the stream stays open but carries no more output.
    ChildExited,
    #[serde(other)]
    Unknown,
}

/// A piece of the stream after its snapshot, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Piece {
    /// Program output; `offset` counts program bytes only.
    Bytes {
        offset: u64,
        bytes: Vec<u8>,
    },
    Message(RexMessage),
}

/// Splits a terminal's stream. It drops the binary snapshot the stream begins with, which ends
/// where the first `resize` message starts, then separates program output from rex's messages.
pub(crate) struct Splitter {
    /// What each of rex's messages starts with, up to its JSON.
    marker: Vec<u8>,
    /// Bytes that may be the start of a message, held back until that is settled.
    held: Vec<u8>,
    /// The snapshot is over.
    live: bool,
    offset: u64,
    /// Program output not yet made into a piece.
    run: Vec<u8>,
}

impl Splitter {
    pub(crate) fn new(nonce: u64) -> Splitter {
        Splitter {
            marker: format!("\x1b_rex1;{nonce};").into_bytes(),
            held: Vec::new(),
            live: false,
            offset: 0,
            run: Vec::new(),
        }
    }

    /// Takes the next bytes of the stream, however they were cut.
    pub(crate) fn push(&mut self, chunk: &[u8]) -> Vec<Piece> {
        let mut pieces = Vec::new();
        let mut buf = std::mem::take(&mut self.held);
        buf.extend_from_slice(chunk);
        let mut rest = &buf[..];
        while !rest.is_empty() {
            let Some(at) = find(rest, &self.marker) else {
                // The end may be a marker cut short: at most its length less one is held.
                let keep = partial_suffix(rest, &self.marker);
                self.output(&rest[..rest.len() - keep]);
                rest = &rest[rest.len() - keep..];
                break;
            };
            self.output(&rest[..at]);
            rest = &rest[at..];
            let body = &rest[self.marker.len()..];
            match body.iter().position(|&b| b == ESC) {
                Some(end) if body.get(end + 1) == Some(&b'\\') => {
                    self.message(&body[..end], &mut pieces);
                    rest = &body[end + 2..];
                }
                // Another escape cuts the sequence short: a terminal drops it, so it may as
                // well have it.
                Some(end) if end + 1 < body.len() => {
                    let cut = self.marker.len() + end;
                    self.output(&rest[..cut]);
                    rest = &rest[cut..];
                }
                _ if body.len() > MESSAGE_CAP => {
                    self.output(rest);
                    rest = &[];
                }
                _ => break,
            }
        }
        self.held = rest.to_vec();
        self.flush(&mut pieces);
        pieces
    }

    fn output(&mut self, bytes: &[u8]) {
        if self.live {
            self.run.extend_from_slice(bytes);
        }
    }

    fn message(&mut self, json: &[u8], pieces: &mut Vec<Piece>) {
        let message = serde_json::from_slice(json).unwrap_or(RexMessage::Unknown);
        self.live |= matches!(message, RexMessage::Resize(_));
        if self.live && message != RexMessage::Unknown {
            self.flush(pieces);
            pieces.push(Piece::Message(message));
        }
    }

    fn flush(&mut self, pieces: &mut Vec<Piece>) {
        if !self.run.is_empty() {
            let bytes = std::mem::take(&mut self.run);
            let offset = self.offset;
            self.offset += bytes.len() as u64;
            pieces.push(Piece::Bytes { offset, bytes });
        }
    }
}

/// Where `needle`, which starts with an escape, first is in `hay`.
fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    let mut from = 0;
    while let Some(i) = hay[from..].iter().position(|&b| b == ESC) {
        if hay[from + i..].starts_with(needle) {
            return Some(from + i);
        }
        from += i + 1;
    }
    None
}

/// The length of the longest end of `hay` that `needle` starts with (and goes on after).
fn partial_suffix(hay: &[u8], needle: &[u8]) -> usize {
    (1..needle.len().min(hay.len() + 1))
        .rev()
        .find(|&n| hay.ends_with(&needle[..n]))
        .unwrap_or(0)
}

/// The most of an unfinished sequence kept: a longer one is an image or the like.
const UNFINISHED_CAP: usize = 64 * 1024;

/// Private modes that show the alternate screen while set.
const ALT_SCREEN_MODES: [&[u8]; 3] = [b"47", b"1047", b"1049"];

/// Follows program output, however it is cut.
///
/// It knows the bytes of the escape sequence or character the output was cut in: a replay
/// starts the parser over, so output that goes on after one must start with these again or the
/// rest of the sequence would show as text. And it notices the output leave the alternate
/// screen.
#[derive(Default)]
pub(crate) struct Scanner {
    state: Scan,
    bytes: Vec<u8>,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Scan {
    #[default]
    Ground,
    /// After an escape, or its intermediate bytes.
    Escape,
    Csi,
    /// In a string (OSC, DCS and the like), which a terminator ends; only an OSC ends at BEL.
    Text {
        osc: bool,
    },
    /// After an escape inside a string.
    TextEscape,
    /// In a UTF-8 character with this many bytes to go.
    Char(u8),
}

impl Scanner {
    /// Takes the next output; whether a sequence that leaves the alternate screen ended in it.
    pub(crate) fn feed(&mut self, bytes: &[u8]) -> bool {
        let mut left_alt = false;
        for &b in bytes {
            left_alt |= self.state == Scan::Csi && b == b'l' && self.resets_alt_screen();
            let next = self.next(b);
            match next {
                Scan::Ground => self.bytes.clear(),
                _ if self.bytes.len() < UNFINISHED_CAP => self.bytes.push(b),
                _ => {}
            }
            self.state = next;
        }
        left_alt
    }

    /// Whether the control sequence so far (`ESC [ ? n ; n ...`) names an alternate-screen mode.
    fn resets_alt_screen(&self) -> bool {
        let Some(params) = self.bytes.strip_prefix(b"\x1b[?") else {
            return false;
        };
        params
            .split(|&b| b == b';')
            .any(|mode| ALT_SCREEN_MODES.contains(&mode))
    }

    /// The bytes since the last point between sequences. Empty as well for a sequence longer
    /// than is kept.
    pub(crate) fn unfinished(&self) -> &[u8] {
        if self.bytes.len() < UNFINISHED_CAP {
            &self.bytes
        } else {
            &[]
        }
    }

    /// The state after `b`; starts the kept bytes over when `b` begins a new sequence.
    fn next(&mut self, b: u8) -> Scan {
        match (self.state, b) {
            // CAN and SUB abort whatever is under way.
            (_, 0x18 | 0x1a) => Scan::Ground,
            (Scan::Text { .. }, ESC) => Scan::TextEscape,
            (_, ESC) => {
                self.bytes.clear();
                Scan::Escape
            }
            (Scan::Text { osc: true }, 0x07) => Scan::Ground,
            (text @ Scan::Text { .. }, _) => text,
            (Scan::TextEscape, b'\\') => Scan::Ground,
            (Scan::TextEscape, _) => {
                // The escape ended the string and began a sequence of its own.
                self.bytes.clear();
                self.bytes.push(ESC);
                after_escape(b)
            }
            (Scan::Escape, _) => after_escape(b),
            (Scan::Csi, 0x40..=0x7e) => Scan::Ground,
            (Scan::Csi, _) => Scan::Csi,
            (Scan::Char(left), 0x80..=0xbf) if left > 1 => Scan::Char(left - 1),
            (Scan::Char(_), 0x80..=0xbf) => Scan::Ground,
            (Scan::Ground | Scan::Char(_), _) => {
                self.bytes.clear();
                match b {
                    0xc2..=0xdf => Scan::Char(1),
                    0xe0..=0xef => Scan::Char(2),
                    0xf0..=0xf4 => Scan::Char(3),
                    _ => Scan::Ground,
                }
            }
        }
    }
}

fn after_escape(b: u8) -> Scan {
    match b {
        b'[' => Scan::Csi,
        b']' => Scan::Text { osc: true },
        b'P' | b'X' | b'^' | b'_' => Scan::Text { osc: false },
        // Control characters act without ending the sequence; intermediates belong to it.
        0x00..=0x2f => Scan::Escape,
        _ => Scan::Ground,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONCE: u64 = 77;
    const RESIZE: &str = r#"{"type":"resize","cols":80,"rows":24,"cell_width_px":8,"cell_height_px":16,"owner":null}"#;

    fn apc(nonce: u64, json: &str) -> Vec<u8> {
        format!("\x1b_rex1;{nonce};{json}\x1b\\").into_bytes()
    }

    fn resize(cols: u16, rows: u16) -> Piece {
        Piece::Message(RexMessage::Resize(Geometry {
            cols,
            rows,
            cell_width_px: 8,
            cell_height_px: 16,
        }))
    }

    fn bytes(offset: u64, bytes: &[u8]) -> Piece {
        Piece::Bytes {
            offset,
            bytes: bytes.to_vec(),
        }
    }

    /// Joins neighbouring output, checking that its offsets are contiguous, so runs cut
    /// differently compare equal.
    fn joined(pieces: Vec<Piece>) -> Vec<Piece> {
        let mut out: Vec<Piece> = Vec::new();
        let mut next = 0;
        for piece in pieces {
            if let Piece::Bytes { offset, bytes } = &piece {
                assert_eq!(*offset, next, "contiguous offsets");
                next += bytes.len() as u64;
                if let Some(Piece::Bytes { bytes: last, .. }) = out.last_mut() {
                    last.extend_from_slice(bytes);
                    continue;
                }
            }
            out.push(piece);
        }
        out
    }

    fn split(chunks: impl IntoIterator<Item = Vec<u8>>) -> Vec<Piece> {
        let mut splitter = Splitter::new(NONCE);
        let pieces = chunks.into_iter().flat_map(|c| splitter.push(&c)).collect();
        joined(pieces)
    }

    /// A stream already past its snapshot.
    fn live() -> Splitter {
        let mut splitter = Splitter::new(NONCE);
        assert_eq!(splitter.push(&apc(NONCE, RESIZE)), [resize(80, 24)]);
        splitter
    }

    // A stream with everything in it splits the same way whatever its chunks: the snapshot is
    // dropped (escapes, a look-alike and an early message in it too), rex's messages come out,
    // foreign ones stay in the output, and offsets count output only.
    #[test]
    fn splits_the_same_in_every_chunking() {
        let foreign = apc(NONCE + 1, RESIZE);
        let mut stream = b"GHOSTSNP\x00\x01\x1b\xff\x1b_rex1".to_vec();
        stream.extend(&foreign);
        stream.extend(apc(NONCE, r#"{"type":"theme"}"#));
        stream.extend(apc(NONCE, RESIZE));
        stream.extend(b"one\x1b[31m");
        stream.extend(&foreign);
        stream.extend(apc(NONCE, r#"{"type":"theme","scheme":"dark"}"#));
        stream.extend(apc(NONCE, r#"{"type":"later","x":[1]}"#));
        stream.extend(b"two");
        stream.extend(apc(NONCE, &RESIZE.replace("80", "100")));
        stream.extend(b"three\x1b]0;t\x1b\\");
        stream.extend(apc(NONCE, r#"{"type":"child_exited","exit_code":3}"#));

        let first = [&b"one\x1b[31m"[..], &foreign, b"two"].concat();
        let expected = vec![
            resize(80, 24),
            bytes(0, &first),
            resize(100, 24),
            bytes(first.len() as u64, b"three\x1b]0;t\x1b\\"),
            Piece::Message(RexMessage::ChildExited),
        ];
        assert_eq!(split([stream.clone()]), expected, "whole");
        for size in 1..40 {
            let chunks = stream.chunks(size).map(<[u8]>::to_vec);
            assert_eq!(split(chunks), expected, "chunks of {size}");
        }
        for at in 0..stream.len() {
            let (a, b) = stream.split_at(at);
            assert_eq!(split([a.to_vec(), b.to_vec()]), expected, "cut at {at}");
        }
    }

    // An escape at the end of a chunk may begin a message; it goes out as soon as it does not.
    #[test]
    fn a_trailing_escape_waits_for_the_next_bytes() {
        let mut splitter = live();
        assert_eq!(splitter.push(b"a\x1b"), [bytes(0, b"a")]);
        assert_eq!(splitter.push(b"[1m"), [bytes(1, b"\x1b[1m")]);
        assert_eq!(splitter.push(b"\x1b_rex1;"), []);
        assert_eq!(splitter.push(b"8;x"), [bytes(5, b"\x1b_rex1;8;x")]);
    }

    // A message that never ends is let through once it is too long to be one, and one cut
    // short by another sequence at once.
    #[test]
    fn a_message_without_an_end_is_passed_through() {
        let mut splitter = live();
        let mut endless = format!("\x1b_rex1;{NONCE};").into_bytes();
        assert_eq!(splitter.push(&endless), []);
        endless.resize(endless.len() + MESSAGE_CAP + 1, b'x');
        let body = &endless[splitter.marker.len()..];
        assert_eq!(splitter.push(body), [bytes(0, &endless)]);
        assert_eq!(
            splitter.push(b"after"),
            [bytes(endless.len() as u64, b"after")]
        );

        let mut splitter = live();
        let cut = format!("\x1b_rex1;{NONCE};{{\x1b[0mtext");
        assert_eq!(splitter.push(cut.as_bytes()), [bytes(0, cut.as_bytes())]);
    }

    // A message that does not parse is dropped, not shown.
    #[test]
    fn an_unreadable_message_is_skipped() {
        let mut splitter = live();
        for json in ["{", "[]", r#"{"type":"resize","cols":"wide"}"#] {
            assert_eq!(splitter.push(&apc(NONCE, json)), [], "{json}");
        }
    }

    #[test]
    fn the_hello_is_the_tag_and_the_ticket() {
        let ticket = decode_ticket("AAECAwQFBgcICQoLDA0ODw").unwrap();
        assert_eq!(ticket, std::array::from_fn(|i| i as u8));
        let hello = encode_hello(&ticket);
        assert_eq!(hello.len(), 17);
        assert_eq!((hello[0], &hello[1..]), (0x01, &ticket[..]));
    }

    #[test]
    fn the_resume_is_the_tag_the_token_and_the_count() {
        let resume = encode_resume(&[7; 16], 0x0102_0304);
        assert_eq!(resume.len(), 25);
        assert_eq!((resume[0], &resume[1..17]), (0x02, &[7u8; 16][..]));
        assert_eq!(&resume[17..], &[4, 3, 2, 1, 0, 0, 0, 0]);
    }

    #[test]
    fn a_bad_ticket_is_refused() {
        for bad in [
            "",
            "AAECAwQFBgcICQoLDA0O",
            "AAECAwQFBgcICQoLDA0ODw==",
            "AAECAwQFBgcICQoLDA0OD+",
            "AAECAwQFBgcICQoLDA0ODxAR",
        ] {
            assert_eq!(decode_ticket(bad), None, "{bad:?}");
        }
    }

    fn welcome(nonce: u64) -> Vec<u8> {
        let mut msg = vec![0x81];
        msg.extend([9; 16]);
        msg.extend([0; 3]);
        msg.extend(60_000u32.to_le_bytes());
        msg.extend(nonce.to_le_bytes());
        msg
    }

    #[test]
    fn decodes_the_welcome() {
        assert_eq!(
            decode_reply(&welcome(0x0102_0304_0506_0708)),
            Some(Reply::Welcome(Welcome {
                token: [9; 16],
                resume_window_ms: 60_000,
                nonce: 0x0102_0304_0506_0708,
            }))
        );
        assert_eq!(decode_reply(&welcome(0)), None, "the nonce is never zero");
        assert_eq!(decode_reply(&welcome(1)[..31]), None, "too short");
        assert_eq!(decode_reply(&[&welcome(1)[..], &[0]].concat()), None);
        assert_eq!(decode_reply(&[]), None);
        assert_eq!(decode_reply(&[0x01; 32]), None, "another tag");
    }

    #[test]
    fn decodes_every_reject_reason() {
        let reasons = [
            (0x01, Reject::UnknownTicket),
            (0x02, Reject::AlreadyConnected),
            (0x03, Reject::Unavailable),
            (0x04, Reject::LimitReached),
            (0x05, Reject::Malformed),
            (0x06, Reject::ServerFailed),
            (0x07, Reject::WrongSubprotocol),
            (0x7f, Reject::Other(0x7f)),
        ];
        for (byte, reason) in reasons {
            assert_eq!(decode_reply(&[0x82, byte]), Some(Reply::Reject(reason)));
        }
        assert_eq!(decode_reply(&[0x82]), None);
        assert_eq!(Reject::Other(0x7f).describe(), "reason 0x7f");
    }

    fn unfinished(bytes: &[u8]) -> Vec<u8> {
        let mut scan = Scanner::default();
        scan.feed(bytes);
        scan.unfinished().to_vec()
    }

    // Wherever output is cut, the bytes of the sequence it was cut in are known.
    #[test]
    fn unfinished_sequences_are_remembered_whole() {
        for whole in [
            &b"\x1b[38;5;1m"[..],
            b"\x1b]0;a title\x07",
            b"\x1b]8;;https://example.com\x1b\\",
            b"\x1bP1$r0m\x1b\\",
            b"\x1b(B",
            b"\x1bM",
            "\u{e9}".as_bytes(),
            "\u{65e5}".as_bytes(),
            "\u{1f600}".as_bytes(),
        ] {
            for cut in 1..whole.len() {
                let text = [b"text", &whole[..cut]].concat();
                assert_eq!(unfinished(&text), whole[..cut], "{whole:?} at {cut}");
            }
            assert_eq!(unfinished(whole), b"", "{whole:?}");
        }
        assert_eq!(unfinished(b"\x1b[3\x18x"), b"", "aborted");
        assert_eq!(unfinished(b"\x1b[3\x1b[4"), b"\x1b[4", "restarted");
        assert_eq!(unfinished(b"\x1b]0;t\x1b[4"), b"\x1b[4", "string cut short");
        assert_eq!(unfinished(b"\xe6\x97x"), b"", "a broken character");
        let long = [&b"\x1bP"[..], &vec![b'q'; UNFINISHED_CAP]].concat();
        assert_eq!(unfinished(&long), b"", "too long to keep");
    }

    // Leaving the alternate screen is noticed once, wherever the output is cut and whatever
    // other modes the sequence resets.
    #[test]
    fn leaving_the_alternate_screen_is_noticed_in_every_chunking() {
        for (output, leaves) in [
            (&b"text\x1b[?1049lmore"[..], true),
            (b"\x1b[?1047l", true),
            (b"\x1b[?47l", true),
            (b"\x1b[?25;1049l", true),
            (b"\x1b[?1049;2004l", true),
            (b"\x1b[?1;47;25l", true),
            (b"\x1b[?1049h\x1b[?1049l", true),
            (b"\x1b[3\x1b[?1049l", true),
            (b"\x1b[?1049h", false),
            (b"\x1b[1049l", false),
            (b"\x1b[?2004l", false),
            (b"\x1b[?10490;147l", false),
            (b"\x1b[?1049\x18l", false),
            (b"\x1b]0;[?1049l\x07", false),
            (b"[?1049l", false),
        ] {
            for size in 1..=output.len() {
                let mut scan = Scanner::default();
                let noticed = output.chunks(size).filter(|c| scan.feed(c)).count();
                assert_eq!(noticed, usize::from(leaves), "{output:?} by {size}");
            }
        }
    }
}
