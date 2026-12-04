//! The sticky note as plain data: where it may sit over the stage, and which worktree's
//! note is loaded, edited and waiting to be saved. No GPUI here; the view feeds the
//! project and worktree, the loads' results and the edits in, and runs the saves and loads
//! this hands back.

use std::time::Duration;

use keitora_surfaces::StickyNote;

/// The gap kept between the note and the stage's edges.
pub const NOTE_MARGIN: f64 = 12.0;
/// The note's size.
pub const NOTE_WIDTH: f64 = 260.0;
pub const NOTE_HEIGHT: f64 = 180.0;
/// How long typing (or a move) waits before it is saved; showing or hiding saves at once.
pub const SAVE_DEBOUNCE: Duration = Duration::from_millis(400);

/// A note never saved before: hidden, empty, parked top-right (the x clamps to the right
/// edge, out of the way of a prompt at the bottom left).
pub fn empty_note() -> StickyNote {
    StickyNote {
        text: String::new(),
        visible: false,
        x: 1e6,
        y: NOTE_MARGIN,
    }
}

/// A note's top-left corner clamped so the whole note stays inside a `stage` (width,
/// height) [`NOTE_MARGIN`] from each edge. When the stage is smaller than the note the
/// top-left edge wins, so the drag handle stays reachable; a non-finite position reads as
/// the top-left corner.
pub fn clamp_note_position(pos: (f64, f64), note: (f64, f64), stage: (f64, f64)) -> (f64, f64) {
    let clamp = |v: f64, max: f64| {
        let v = if v.is_finite() { v } else { NOTE_MARGIN };
        v.min(max).max(NOTE_MARGIN)
    };
    (
        clamp(pos.0, stage.0 - note.0 - NOTE_MARGIN),
        clamp(pos.1, stage.1 - note.1 - NOTE_MARGIN),
    )
}

/// Whose note: a project (registry key) and one of its worktrees.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoteKey {
    pub project: String,
    pub worktree: String,
}

impl NoteKey {
    pub fn new(project: &str, worktree: &str) -> Self {
        NoteKey {
            project: project.to_string(),
            worktree: worktree.to_string(),
        }
    }
}

/// A save to run: the note, for the worktree it belongs to.
pub type Save = (NoteKey, StickyNote);

/// What a change of worktree asks for.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Retarget {
    /// What was typed for the worktree being left, saved now.
    pub flush: Option<Save>,
    /// The note to read, and the read's generation (an older read's answer is dropped).
    pub load: Option<(u64, NoteKey)>,
}

/// An edit to the loaded note.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NotePatch {
    pub text: Option<String>,
    pub visible: Option<bool>,
    /// The top-left corner, px from the stage's top-left.
    pub pos: Option<(f64, f64)>,
}

/// The selected worktree's note: which one, as loaded and edited, and the edit not yet
/// saved (`useStickyNote`).
#[derive(Debug, Default)]
pub struct NoteStore {
    key: Option<NoteKey>,
    /// `None` while loading, and with no worktree or the feature off.
    note: Option<StickyNote>,
    pending: Option<Save>,
    gen: u64,
}

impl NoteStore {
    /// The worktree whose note shows; `None` with no worktree or the feature off.
    pub fn key(&self) -> Option<&NoteKey> {
        self.key.as_ref()
    }

    /// The loaded note.
    pub fn note(&self) -> Option<&StickyNote> {
        self.note.as_ref()
    }

    /// Whether the loaded note shows; `None` while there is none.
    pub fn visible(&self) -> Option<bool> {
        self.note.as_ref().map(|n| n.visible)
    }

    /// Follow `key`: the edit waiting for the old worktree is flushed and the new one's
    /// note is read. Nothing for the same key.
    pub fn retarget(&mut self, key: Option<NoteKey>) -> Retarget {
        if key == self.key {
            return Retarget::default();
        }
        let flush = self.pending.take();
        self.note = None;
        self.gen += 1;
        self.key = key;
        Retarget {
            flush,
            load: self.key.clone().map(|k| (self.gen, k)),
        }
    }

    /// A read came back: the note, or a fresh hidden one when it has none. False (and
    /// nothing changes) for a read that a newer one replaced.
    pub fn loaded(&mut self, gen: u64, note: Option<StickyNote>) -> bool {
        if gen != self.gen || self.key.is_none() {
            return false;
        }
        self.note = Some(note.unwrap_or_else(empty_note));
        true
    }

    /// Apply `patch` to the loaded note and keep it as the pending save. False when no
    /// note is loaded or nothing changed.
    pub fn update(&mut self, patch: NotePatch) -> bool {
        let (Some(key), Some(note)) = (self.key.as_ref(), self.note.as_mut()) else {
            return false;
        };
        let before = note.clone();
        if let Some(text) = patch.text {
            note.text = text;
        }
        if let Some(v) = patch.visible {
            note.visible = v;
        }
        if let Some((x, y)) = patch.pos {
            (note.x, note.y) = (x, y);
        }
        if *note == before {
            return false;
        }
        self.pending = Some((key.clone(), note.clone()));
        true
    }

    /// The save waiting to run, taken.
    pub fn take_pending(&mut self) -> Option<Save> {
        self.pending.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOTE: (f64, f64) = (200.0, 100.0);
    const STAGE: (f64, f64) = (800.0, 600.0);

    // ── clamp_note_position ──────────────────────────────────────────────────

    #[test]
    fn keeps_a_position_that_already_fits() {
        assert_eq!(
            clamp_note_position((300.0, 200.0), NOTE, STAGE),
            (300.0, 200.0)
        );
    }

    #[test]
    fn pulls_a_note_back_inside_the_right_and_bottom_edges() {
        assert_eq!(
            clamp_note_position((5000.0, 5000.0), NOTE, STAGE),
            (800.0 - 200.0 - NOTE_MARGIN, 600.0 - 100.0 - NOTE_MARGIN)
        );
    }

    #[test]
    fn pulls_a_note_back_inside_the_left_and_top_edges() {
        assert_eq!(
            clamp_note_position((-50.0, -50.0), NOTE, STAGE),
            (NOTE_MARGIN, NOTE_MARGIN)
        );
    }

    #[test]
    fn parks_a_never_saved_note_at_the_top_right_corner() {
        let n = empty_note();
        assert_eq!(
            clamp_note_position((n.x, n.y), NOTE, STAGE),
            (800.0 - 200.0 - NOTE_MARGIN, NOTE_MARGIN)
        );
    }

    #[test]
    fn favours_the_top_left_edge_when_the_stage_is_smaller_than_the_note() {
        assert_eq!(
            clamp_note_position((100.0, 100.0), NOTE, (150.0, 80.0)),
            (NOTE_MARGIN, NOTE_MARGIN)
        );
    }

    #[test]
    fn treats_a_non_finite_position_as_the_top_left_corner() {
        assert_eq!(
            clamp_note_position((f64::NAN, f64::INFINITY), NOTE, STAGE),
            (NOTE_MARGIN, NOTE_MARGIN)
        );
    }

    // ── NoteStore ────────────────────────────────────────────────────────────

    fn key(wt: &str) -> Option<NoteKey> {
        Some(NoteKey::new("proj", wt))
    }

    fn text(t: &str) -> NotePatch {
        NotePatch {
            text: Some(t.into()),
            ..NotePatch::default()
        }
    }

    #[test]
    fn a_worktree_s_note_loads_and_a_missing_one_starts_hidden_and_parked() {
        let mut s = NoteStore::default();
        let r = s.retarget(key("alpha"));
        assert_eq!(r.flush, None);
        let (gen, k) = r.load.unwrap();
        assert_eq!(k, NoteKey::new("proj", "alpha"));
        assert_eq!(s.visible(), None, "nothing until the read answers");
        assert!(s.loaded(gen, None));
        assert_eq!(s.note(), Some(&empty_note()));
        assert_eq!(s.visible(), Some(false));
    }

    #[test]
    fn the_same_worktree_again_reads_nothing() {
        let mut s = NoteStore::default();
        s.retarget(key("alpha"));
        assert_eq!(s.retarget(key("alpha")), Retarget::default());
    }

    #[test]
    fn a_read_replaced_by_a_newer_one_is_dropped() {
        let mut s = NoteStore::default();
        let (old, _) = s.retarget(key("alpha")).load.unwrap();
        let (new, _) = s.retarget(key("bravo")).load.unwrap();
        let alpha = StickyNote {
            text: "alpha's".into(),
            ..empty_note()
        };
        assert!(!s.loaded(old, Some(alpha)));
        assert_eq!(s.note(), None);
        assert!(s.loaded(new, None));
        assert_eq!(s.note().unwrap().text, "");
    }

    #[test]
    fn an_edit_waits_as_the_pending_save_of_its_worktree() {
        let mut s = NoteStore::default();
        let (gen, _) = s.retarget(key("alpha")).load.unwrap();
        assert!(!s.update(text("too early")), "nothing loaded yet");
        s.loaded(gen, None);
        assert!(s.update(text("rebase pending")));
        assert!(!s.update(text("rebase pending")), "no change");
        let (k, n) = s.take_pending().unwrap();
        assert_eq!(k, NoteKey::new("proj", "alpha"));
        assert_eq!(n.text, "rebase pending");
        assert_eq!(s.take_pending(), None);
    }

    #[test]
    fn leaving_a_worktree_flushes_what_was_typed_for_it() {
        let mut s = NoteStore::default();
        let (gen, _) = s.retarget(key("alpha")).load.unwrap();
        s.loaded(gen, None);
        s.update(NotePatch {
            text: Some("half a thought".into()),
            visible: Some(true),
            pos: Some((40.0, 50.0)),
        });
        let r = s.retarget(key("bravo"));
        let (k, n) = r.flush.unwrap();
        assert_eq!(k, NoteKey::new("proj", "alpha"));
        assert_eq!(
            (n.text.as_str(), n.visible, n.x, n.y),
            ("half a thought", true, 40.0, 50.0)
        );
        assert_eq!(r.load.unwrap().1, NoteKey::new("proj", "bravo"));
        assert_eq!(s.note(), None, "bravo's note is read afresh");
    }

    #[test]
    fn turning_the_feature_off_flushes_and_loads_nothing() {
        let mut s = NoteStore::default();
        let (gen, _) = s.retarget(key("alpha")).load.unwrap();
        s.loaded(gen, None);
        s.update(text("x"));
        let r = s.retarget(None);
        assert!(r.flush.is_some());
        assert_eq!(r.load, None);
        assert_eq!((s.key(), s.note()), (None, None));
        assert!(!s.loaded(gen, None));
    }
}
