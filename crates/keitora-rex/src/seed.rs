//! Building a [`Snapshot`] from the server's own rendering of a terminal: its screen and
//! scrollback as escape sequences, and its modes.

use alacritty_terminal::event::VoidListener;
use alacritty_terminal::term::test::TermSize;
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::vte::ansi::Processor;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};

use keitora_term::stream::{Snapshot, SnapshotPayload, SnapshotReason, StateRecord};

use crate::control::{Control, ControlError};
use crate::data::Geometry;
use crate::port::RexPane;

/// The most replay a seed carries; of a longer one, the most recent rows.
const SEED_CAP: usize = 2 * 1024 * 1024;
/// How much of the rendering the first call asks for: most terminals whole.
const FIRST_READ: usize = 256 * 1024;
/// The most the server puts in one reply.
const READ_MAX: usize = 960 * 1024;
/// Room in a message for everything around the text it carries.
const MESSAGE_OVERHEAD: usize = 64 * 1024;

/// Synchronized output: a terminal shows nothing between its set and its reset.
const SYNC_OUTPUT: &str = "?2026";
/// 132-column mode, which clears the screen whenever it is set or reset.
const COLUMN_MODE: u16 = 3;

/// What a seed is made of, as the server rendered it.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Rendering {
    content: String,
    modes: Vec<(u16, bool)>,
}

#[derive(Deserialize)]
struct Formatted {
    content: String,
    /// Set when more remains.
    id: Option<u64>,
    #[serde(default)]
    total: usize,
}

#[derive(Deserialize)]
struct Blob {
    data: String,
    eof: bool,
}

#[derive(Deserialize)]
struct Modes {
    modes: Option<Vec<Mode>>,
}

#[derive(Deserialize)]
struct Mode {
    number: u16,
    /// Left out for a DEC private mode.
    #[serde(default)]
    ansi: bool,
    set: bool,
}

fn decode<T: DeserializeOwned>(value: Value) -> Result<T, ControlError> {
    serde_json::from_value(value)
        .map_err(|e| ControlError::Io(format!("unexpected reply from the server: {e}")))
}

/// Asks the server for `pane`'s screen, recent scrollback and modes.
pub(crate) async fn fetch(control: &Control, pane: &RexPane) -> Result<Rendering, ControlError> {
    let args = json!({
        "format": "vt",
        "extra_cursor": true,
        "extra_modes": true,
        "extra_style": true,
        "extra_scrolling_region": true,
        "extra_keyboard": true,
        "extra_kitty_keyboard": true,
        "max_bytes": FIRST_READ,
    });
    let first: Formatted = decode(control.call_terminal(pane, "format", args).await?)?;
    let content = match first.id {
        None => first.content,
        Some(id) if first.total <= SEED_CAP => {
            let rest = read_from(control, pane, id, first.content.len()).await?;
            first.content + &rest
        }
        Some(id) => {
            let (modes, _) = split_prelude(&first.content);
            let start = first.total - SEED_CAP + modes.len();
            let tail = read_from(control, pane, id, start).await?;
            with_tail(modes, &tail)
        }
    };
    let modes: Modes = decode(control.call_terminal(pane, "modes", json!({})).await?)?;
    Ok(Rendering {
        content,
        modes: private_modes(modes),
    })
}

/// Reads the result `id` from byte `offset`, or up to three bytes on, to its end.
async fn read_from(
    control: &Control,
    pane: &RexPane,
    id: u64,
    mut offset: usize,
) -> Result<String, ControlError> {
    let max_bytes = control
        .max_message()
        .saturating_sub(MESSAGE_OVERHEAD)
        .clamp(MESSAGE_OVERHEAD / 2, READ_MAX);
    let mut text = String::new();
    let mut skipped = 0;
    loop {
        let args = json!({"id": id, "offset": offset, "max_bytes": max_bytes});
        let blob: Blob = decode(control.call_terminal(pane, "blob_read", args).await?)?;
        // A start inside a character comes back as replacement characters, whose length says
        // nothing about where the next read starts: move on to the character after it.
        if text.is_empty() && skipped < 3 && blob.data.starts_with(char::REPLACEMENT_CHARACTER) {
            skipped += 1;
            offset += 1;
            continue;
        }
        offset += blob.data.len();
        text += &blob.data;
        if blob.eof {
            return Ok(text);
        }
        if blob.data.is_empty() {
            return Err(ControlError::Io(
                "the server stopped short of a result's end".to_owned(),
            ));
        }
    }
}

fn private_modes(modes: Modes) -> Vec<(u16, bool)> {
    modes
        .modes
        .unwrap_or_default()
        .into_iter()
        // A Snapshot's modes are applied on top of its replay, which 132-column mode, set or
        // not, would wipe.
        .filter(|m| !m.ansi && m.number != COLUMN_MODE)
        .map(|m| (m.number, m.set))
        .collect()
}

/// Splits a rendering into the mode changes it starts with and the rows after them.
fn split_prelude(content: &str) -> (&str, &str) {
    let mut end = 0;
    while let Some((_, len)) = leading_mode(&content[end..]) {
        end += len;
    }
    content.split_at(end)
}

/// The mode sequence `text` starts with (`ESC [ … h` or `l`): its parameters and its length.
fn leading_mode(text: &str) -> Option<(&str, usize)> {
    let body = text.strip_prefix("\x1b[")?;
    let end = body.find(|c: char| !matches!(c, '?' | ';' | '0'..='9'))?;
    matches!(body.as_bytes()[end], b'h' | b'l').then(|| (&body[..end], end + 3))
}

/// The rendering that `modes` and the end of a longer one make. The end starts at its first
/// whole row: the server resets the style around every row, so a row needs none before it.
fn with_tail(modes: &str, tail: &str) -> String {
    let rows = tail.find("\r\n").map_or(tail, |i| &tail[i + 2..]);
    format!("{modes}{rows}")
}

/// `content` without a synchronized-output set among its leading modes. A program caught in the
/// middle of an update would otherwise keep the whole replay from showing until its update ends.
fn without_sync(content: &str) -> String {
    let (mut modes, rows) = split_prelude(content);
    let mut out = String::with_capacity(content.len());
    while let Some((params, len)) = leading_mode(modes) {
        if params != SYNC_OUTPUT {
            out += &modes[..len];
        }
        modes = &modes[len..];
    }
    out + rows
}

/// Builds the Snapshot at Stream offset `offset`, for a terminal of size `geometry`.
pub(crate) fn snapshot(
    rendering: &Rendering,
    geometry: Geometry,
    offset: u64,
    reason: SnapshotReason,
    epoch: u32,
) -> Snapshot {
    let (cols, rows) = (geometry.cols.max(1), geometry.rows.max(1));
    let ansi = without_sync(&rendering.content).into_bytes();

    // The rendering says where the cursor is only in its own escape sequences: replay it the
    // way the pane will, and look.
    let config = Config {
        scrolling_history: 0,
        kitty_keyboard: true,
        ..Config::default()
    };
    let size = TermSize::new(usize::from(cols), usize::from(rows));
    let mut term = Term::new(config, &size, VoidListener);
    let mut parser: Processor = Processor::new();
    parser.advance(&mut term, &ansi);
    let cursor = term.grid().cursor.point;
    let mode = *term.mode();

    let state = StateRecord {
        cols,
        rows,
        cell_width_px: geometry.cell_width_px,
        cell_height_px: geometry.cell_height_px,
        alternate_screen: mode.contains(TermMode::ALT_SCREEN),
        // The server renders only the screen that is showing.
        primary_omitted: mode.contains(TermMode::ALT_SCREEN),
        cursor_x: u16::try_from(cursor.column.0).unwrap_or(cols - 1),
        cursor_y: u16::try_from(cursor.line.0).unwrap_or(0),
        cursor_visible: mode.contains(TermMode::SHOW_CURSOR),
        cursor_blinking: term.cursor_style().blinking,
        // The rendering does not say; 0 is the terminal's default.
        cursor_style: 0,
        modes: rendering.modes.clone(),
        kitty_keyboard_flags: kitty_flags(mode),
        modify_other_keys: false,
        default_fg: None,
        default_bg: None,
        cursor_color: None,
        palette: Vec::new(),
        // The replay carries all the history there is: with nothing older and nothing missing
        // from the window, the stream never asks for more.
        history_first_row: 0,
        oldest_row: 0,
        history_epoch: epoch,
        history_rows_sent: 0,
        window_rows: 0,
    };
    Snapshot {
        offset,
        reason,
        cols,
        rows,
        payload: SnapshotPayload::VtReplay { ansi, state },
    }
}

/// The Kitty keyboard protocol's flags, numbered as the protocol does.
fn kitty_flags(mode: TermMode) -> u8 {
    [
        TermMode::DISAMBIGUATE_ESC_CODES,
        TermMode::REPORT_EVENT_TYPES,
        TermMode::REPORT_ALTERNATE_KEYS,
        TermMode::REPORT_ALL_KEYS_AS_ESC,
        TermMode::REPORT_ASSOCIATED_TEXT,
    ]
    .iter()
    .enumerate()
    .filter(|(_, flag)| mode.contains(**flag))
    .map(|(bit, _)| 1 << bit)
    .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use keitora_term::model::TermModel;
    use keitora_term::stream::Screen;

    fn geometry(cols: u16, rows: u16) -> Geometry {
        Geometry {
            cols,
            rows,
            cell_width_px: 8,
            cell_height_px: 16,
        }
    }

    fn rendering(content: &str, modes: &str) -> Rendering {
        Rendering {
            content: content.to_owned(),
            modes: private_modes(serde_json::from_str(modes).unwrap()),
        }
    }

    fn shown(snapshot: &Snapshot) -> TermModel {
        let mut model = TermModel::new(20, 5);
        model.reset(snapshot);
        model
    }

    const MODES: &str = r#"{"screen":"primary","modes":[
        {"name":"insert","number":4,"ansi":true,"set":true},
        {"name":"132_column","number":3,"set":false},
        {"name":"origin","number":6,"set":false},
        {"name":"cursor_visible","number":25,"set":true,"default":true},
        {"name":"bracketed_paste","number":2004,"set":true}]}"#;

    // Size, cursor and modes come out of a rendering as the server sends it, and the model
    // that resets to it shows the text with its cursor in place.
    #[test]
    fn a_rendering_becomes_a_snapshot() {
        let r = rendering(
            "\x1b[?2004hone\r\n\x1b[0m\x1b[38;5;1mtwo\x1b[0m\r\nC:/Users/x> \r\n\r\n\x1b[3;13H\x1b[0m",
            MODES,
        );
        let s = snapshot(&r, geometry(40, 5), 7, SnapshotReason::Subscribe, 3);
        assert_eq!((s.offset, s.cols, s.rows), (7, 40, 5));
        let state = s.state();
        assert_eq!((state.cols, state.rows), (40, 5));
        assert_eq!((state.cell_width_px, state.cell_height_px), (8, 16));
        assert_eq!((state.cursor_x, state.cursor_y), (12, 2));
        assert!(state.cursor_visible && !state.alternate_screen && !state.primary_omitted);
        assert_eq!(state.modes, [(6, false), (25, true), (2004, true)]);
        assert_eq!(state.history_epoch, 3);
        assert_eq!(state.history_rows_sent, state.window_rows);

        let model = shown(&s);
        assert_eq!(model.size(), (40, 5));
        assert_eq!(model.row_text(1), "two");
        assert_eq!(model.cursor(), (2, 12));
        assert!(model.bracketed_paste());
    }

    #[test]
    fn a_full_screen_program_is_on_the_alternate_screen() {
        let r = rendering(
            "\x1b[?25l\x1b[?1049h\r\n\x1b[4Ctext\x1b[2;9H\x1b[0m\x1b[=5;1u",
            r#"{"screen":"alternate","modes":null}"#,
        );
        let s = snapshot(&r, geometry(20, 5), 0, SnapshotReason::Subscribe, 1);
        let state = s.state();
        assert!(state.alternate_screen && state.primary_omitted && !state.cursor_visible);
        assert_eq!((state.cursor_x, state.cursor_y), (8, 1));
        assert_eq!(state.kitty_keyboard_flags, 5);
        assert!(shown(&s).alt_screen());
    }

    // A program in the middle of a synchronized update still shows.
    #[test]
    fn a_synchronized_update_does_not_hide_the_replay() {
        let r = rendering("\x1b[?1004h\x1b[?2026h\x1b[?2004hhere", MODES);
        let s = snapshot(&r, geometry(20, 5), 0, SnapshotReason::Subscribe, 1);
        assert_eq!(s.ansi(), b"\x1b[?1004h\x1b[?2004hhere");
        assert_eq!(s.state().cursor_x, 4);
        assert_eq!(shown(&s).row_text(0), "here");
    }

    #[test]
    fn the_prelude_is_the_leading_modes_only() {
        let modes = "\x1b[?1004h\x1b[4h\x1b[?25l";
        for rest in ["", "text\x1b[?1h", "\x1b[0mtext", "\x1b[5C", "\x1b["] {
            let content = format!("{modes}{rest}");
            assert_eq!(split_prelude(&content), (modes, rest));
        }
    }

    // The end of a long rendering keeps the modes and starts at a whole row.
    #[test]
    fn a_tail_starts_at_a_row() {
        assert_eq!(
            with_tail("\x1b[?1h", "8;5;1mcut\x1b[0m\r\n\x1b[0mnext\r\nlast"),
            "\x1b[?1h\x1b[0mnext\r\nlast"
        );
        assert_eq!(with_tail("", "one endless row"), "one endless row");
    }
}
