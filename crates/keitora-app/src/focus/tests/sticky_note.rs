//! The sticky note over the stage: the drawer's switch, the TopBar toggle and the chord,
//! the debounced saves, the flush on a worktree switch, the drag and Escape, on the mock.

use super::*;
use crate::state_file::STICKY_NOTES_KEY;
use crate::sticky_note::rules::{NoteKey, NOTE_HEIGHT, NOTE_MARGIN, NOTE_WIDTH, SAVE_DEBOUNCE};
use keitora_surfaces::StickyNote;

/// The shell in Focus with the sticky notes on (the state file's switch).
fn open_on(cx: &mut TestAppContext) -> (TempDir, Rig) {
    let dir = TempDir::new("sticky-notes");
    let file = dir.0.join("state.json");
    StateFile::at(&file).save_sticky_notes(true).unwrap();
    let r = open_with(cx, "normal", StateFile::at(&file));
    r.settle(cx);
    cx.update(|cx| cx.set_reduce_motion(true));
    r.mock.clear_log();
    (dir, r)
}

impl Rig {
    fn note_key(&self, cx: &mut TestAppContext) -> Option<NoteKey> {
        cx.read(|cx| self.shell.read(cx).sticky().read(cx).key().cloned())
    }

    fn note(&self, cx: &mut TestAppContext) -> Option<StickyNote> {
        cx.read(|cx| self.shell.read(cx).sticky().read(cx).note().cloned())
    }

    /// The sticky note saves called so far: worktree and note.
    fn note_saves(&self) -> Vec<(String, StickyNote)> {
        self.actions()
            .into_iter()
            .filter_map(|a| match a {
                Action::SaveStickyNote { worktree, note, .. } => Some((worktree, note)),
                _ => None,
            })
            .collect()
    }

    /// Type `text` into the note's textarea, as a user does.
    fn type_note(&self, cx: &mut TestAppContext, text: &str) {
        let field = cx.read(|cx| {
            let s = self.shell.read(cx).sticky().read(cx);
            gpui_kit::Focusable::focus_handle(s.text_state().read(cx), cx)
        });
        self.act(cx, |w, cx| w.focus(&field, cx));
        self.type_text(cx, text);
    }
}

/// Off by default: no toggle, no note, nothing read.
#[gpui::test]
fn the_sticky_notes_are_off_by_default(cx: &mut TestAppContext) {
    let r = open(cx, "normal");
    assert!(!r.exists(cx, ids::TOPBAR_NOTE));
    assert_eq!(r.note_key(cx), None);
    r.press(cx, &chord("shift-n"));
    assert!(!r.exists(cx, ids::STICKY_NOTE));
    assert!(r.note_saves().is_empty());
}

/// The drawer's switch saves the setting, and the shell follows at once: the TopBar
/// offers the toggle, which shows the selected worktree's note and saves it shown.
#[gpui::test]
fn the_switch_turns_them_on_and_the_toggle_shows_the_note(cx: &mut TestAppContext) {
    let dir = TempDir::new("sticky-notes-switch");
    let file = dir.0.join("state.json");
    let r = super::settings::open_tall(cx, StateFile::at(&file));
    cx.update(|cx| cx.set_reduce_motion(true));
    r.open_settings(cx, keitora_surfaces::SettingsSection::General);
    r.settle(cx);
    r.click(cx, ids::SETTINGS_STICKY_NOTES);
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(v[STICKY_NOTES_KEY], serde_json::json!(true));
    r.press(cx, "escape");
    let key = r.note_key(cx).expect("the selected worktree's note");
    assert!(r.exists(cx, ids::TOPBAR_NOTE));
    assert!(!r.exists(cx, ids::STICKY_NOTE), "a new note starts hidden");
    r.mock.clear_log();
    r.click(cx, ids::TOPBAR_NOTE);
    assert!(r.exists(cx, ids::STICKY_NOTE));
    let saves = r.note_saves();
    assert_eq!(saves.len(), 1, "showing saves at once");
    assert_eq!(saves[0].0, key.worktree);
    assert!(saves[0].1.visible);
}

/// The chord shows and hides the note, each saved at once; × and Escape hide it too.
#[gpui::test]
fn the_chord_x_and_escape_show_and_hide_the_note(cx: &mut TestAppContext) {
    let (_dir, r) = open_on(cx);
    r.press(cx, &chord("shift-n"));
    assert!(r.exists(cx, ids::STICKY_NOTE));
    r.press(cx, &chord("shift-n"));
    assert!(!r.exists(cx, ids::STICKY_NOTE));
    let shown: Vec<bool> = r.note_saves().iter().map(|(_, n)| n.visible).collect();
    assert_eq!(shown, [true, false]);

    r.press(cx, &chord("shift-n"));
    r.click(cx, ids::STICKY_NOTE_CLOSE);
    assert!(!r.exists(cx, ids::STICKY_NOTE), "× hides it");

    r.press(cx, &chord("shift-n"));
    r.type_note(cx, "x");
    r.press(cx, "escape");
    assert!(
        !r.exists(cx, ids::STICKY_NOTE),
        "Escape in the note hides it"
    );
    assert_eq!(r.note(cx).map(|n| n.text), Some("x".into()));
}

/// Typing saves once it pauses; a worktree switch flushes what was typed to the worktree
/// it was typed for, and the next worktree's note is read on its own.
#[gpui::test]
fn typing_saves_after_a_pause_and_a_switch_flushes_it(cx: &mut TestAppContext) {
    let (_dir, r) = open_on(cx);
    let first = r.note_key(cx).unwrap();
    r.press(cx, &chord("shift-n"));
    r.mock.clear_log();
    r.type_note(cx, "rebase pending");
    assert!(r.note_saves().is_empty(), "not before the pause");
    cx.executor().advance_clock(SAVE_DEBOUNCE);
    cx.run_until_parked();
    let saves = r.note_saves();
    assert_eq!(
        saves.last().map(|(_, n)| n.text.as_str()),
        Some("rebase pending")
    );
    assert_eq!(
        saves.last().map(|(w, _)| w.clone()),
        Some(first.worktree.clone())
    );

    r.mock.clear_log();
    r.type_note(cx, " later");
    r.press(cx, &chord("down"));
    let next = r.note_key(cx).unwrap();
    assert_ne!(next.worktree, first.worktree);
    let saves = r.note_saves();
    assert_eq!(saves.len(), 1, "flushed before the switch");
    assert_eq!(saves[0].0, first.worktree);
    assert_eq!(saves[0].1.text, "rebase pending later");
    let n = r.note(cx).expect("the next worktree's note");
    assert_eq!((n.text.as_str(), n.visible), ("", false));
    assert!(!r.exists(cx, ids::STICKY_NOTE));

    // Back again: the first worktree's note as it was left.
    r.press(cx, &chord("up"));
    assert_eq!(r.note_key(cx), Some(first));
    let n = r.note(cx).unwrap();
    assert_eq!((n.text.as_str(), n.visible), ("rebase pending later", true));
    assert!(r.exists(cx, ids::STICKY_NOTE));
}

/// A never-saved note parks top-right; a drag by its header moves it, and where it ends
/// (clamped inside the stage) is saved.
#[gpui::test]
fn the_note_parks_top_right_and_a_drag_moves_and_saves_it(cx: &mut TestAppContext) {
    let (_dir, r) = open_on(cx);
    r.press(cx, &chord("shift-n"));
    let (stage, note, head) = r.win(cx, |w, cx| {
        w.render_frame(cx);
        (
            w.find(ids::STAGE).bounds(),
            w.find(ids::STICKY_NOTE).bounds(),
            w.find(ids::STICKY_NOTE_HEAD).bounds(),
        )
    });
    let f = |p: gpui::Pixels| f64::from(f32::from(p));
    let margin = NOTE_MARGIN as f32;
    assert_eq!(f(note.size.width), NOTE_WIDTH);
    assert_eq!(f(note.size.height), NOTE_HEIGHT);
    assert!(
        (f32::from(stage.right() - note.right()) - margin).abs() < 0.5,
        "right edge"
    );
    assert!(
        (f32::from(note.top() - stage.top()) - margin).abs() < 0.5,
        "top edge"
    );

    r.mock.clear_log();
    let grab = point(head.left() + px(20.), head.center().y);
    let to = point(grab.x - px(200.), grab.y + px(100.));
    r.down(cx, grab);
    r.move_to(cx, point(grab.x - px(100.), grab.y + px(50.)), true);
    r.move_to(cx, to, true);
    r.up(cx, to);
    let moved = r.win(cx, |w, cx| {
        w.render_frame(cx);
        w.find(ids::STICKY_NOTE).bounds()
    });
    assert!((f32::from(note.left() - moved.left()) - 200.).abs() < 0.5);
    assert!((f32::from(moved.top() - note.top()) - 100.).abs() < 0.5);
    let saves = r.note_saves();
    assert_eq!(saves.len(), 1, "the drag's end saves at once");
    let n = &saves[0].1;
    assert!((n.x as f32 - f32::from(moved.left() - stage.left())).abs() < 0.5);
    assert!((n.y as f32 - f32::from(moved.top() - stage.top())).abs() < 0.5);

    // Dragged past the stage's top-left corner, it stays inside.
    let head = r.win(cx, |w, cx| {
        w.render_frame(cx);
        w.find(ids::STICKY_NOTE_HEAD).bounds()
    });
    let grab = point(head.left() + px(20.), head.center().y);
    let corner = point(stage.left() + px(4.), stage.top() + px(4.));
    r.down(cx, grab);
    r.move_to(cx, corner, true);
    r.up(cx, corner);
    let n = r.note(cx).unwrap();
    assert_eq!((n.x, n.y), (NOTE_MARGIN, NOTE_MARGIN));
}

/// Board view shows no note and no toggle; the chord does nothing there.
#[gpui::test]
fn the_board_shows_no_note(cx: &mut TestAppContext) {
    let (_dir, r) = open_on(cx);
    r.press(cx, &chord("shift-n"));
    assert!(r.exists(cx, ids::STICKY_NOTE));
    r.click(cx, ids::view_button("board"));
    assert!(!r.exists(cx, ids::STICKY_NOTE));
    assert!(!r.exists(cx, ids::TOPBAR_NOTE));
    r.mock.clear_log();
    r.press(cx, &chord("shift-n"));
    assert!(r.note_saves().is_empty());
    r.click(cx, ids::view_button("focus"));
    assert!(r.exists(cx, ids::STICKY_NOTE), "it still shows in Focus");
}

/// The drawer's worktree emoji switch saves `rail.emoji`, and the rail follows at once: a
/// lane offers to set an emoji.
#[gpui::test]
fn the_worktree_emoji_switch_saves_and_the_rail_follows(cx: &mut TestAppContext) {
    let dir = TempDir::new("worktree-emoji-switch");
    let file = dir.0.join("state.json");
    let r = super::settings::open_tall(cx, StateFile::at(&file));
    r.open_settings(cx, keitora_surfaces::SettingsSection::General);
    r.settle(cx);
    let emoji_on = |r: &Rig, cx: &mut TestAppContext| {
        cx.read(|cx| r.rail.read(cx).model().read(cx).store().rail_view().emoji)
    };
    assert!(!emoji_on(&r, cx));
    r.click(cx, ids::SETTINGS_WORKTREE_EMOJI);
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(
        v[crate::state_file::RAIL_EMOJI_KEY],
        serde_json::json!(true)
    );
    assert!(emoji_on(&r, cx));
    assert!(StateFile::at(&file).load_rail_view().emoji);
}

/// The text fills the note: a click near the note's bottom edge, well below the first
/// line, lands in the text and gives it the keyboard.
#[gpui::test]
fn the_text_fills_the_whole_note(cx: &mut TestAppContext) {
    let (_dir, r) = open_on(cx);
    r.press(cx, &chord("shift-n"));
    let note = r.win(cx, |w, cx| {
        w.render_frame(cx);
        w.find(ids::STICKY_NOTE).bounds()
    });
    let field = cx.read(|cx| {
        let s = r.shell.read(cx).sticky().read(cx);
        gpui_kit::Focusable::focus_handle(s.text_state().read(cx), cx)
    });
    let low = point(note.center().x, note.bottom() - px(14.));
    r.down(cx, low);
    r.up(cx, low);
    r.win(cx, |w, _| {
        assert!(field.is_focused(w), "a click low in the note types into it")
    });
}
