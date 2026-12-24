//! How the rail orders and filters a project's worktrees: custom order (what a drag sets),
//! alphabetical, or grouped by emoji, with worktrees whose emoji is toggled off left out.
//! Emoji are gated by the view's `emoji` switch: with it off the rail behaves as if no
//! worktree had one. Pure, keyed by worktree name.
//!
//! The view (sort, hidden emoji, the emoji switch) is an app-only preference kept in the
//! state file (`crate::state_file`); each project's custom order and emoji live on its
//! registry entry and come with the project list.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap, HashSet};

use keitora_surfaces::types::ProjectSummary;

use crate::rail::order::{apply_order, same_order};

/// How the rail sorts each project's worktrees.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WorktreeSort {
    /// The project's custom order (what a drag sets), then registry order.
    #[default]
    Custom,
    /// By worktree name, numbers in number order.
    Alpha,
    /// Grouped by emoji (worktrees without one last), custom order within a group.
    Emoji,
}

impl WorktreeSort {
    pub const ALL: [WorktreeSort; 3] = [
        WorktreeSort::Custom,
        WorktreeSort::Alpha,
        WorktreeSort::Emoji,
    ];

    /// The stored value.
    pub fn as_str(self) -> &'static str {
        match self {
            WorktreeSort::Custom => "custom",
            WorktreeSort::Alpha => "alpha",
            WorktreeSort::Emoji => "emoji",
        }
    }

    /// A stored value; `None` for anything else.
    pub fn parse(s: &str) -> Option<Self> {
        WorktreeSort::ALL.into_iter().find(|w| w.as_str() == s)
    }

    /// The menu's label.
    pub fn label(self) -> &'static str {
        match self {
            WorktreeSort::Custom => "Custom order",
            WorktreeSort::Alpha => "Alphabetical",
            WorktreeSort::Emoji => "By emoji",
        }
    }
}

/// How the rail lists worktrees, as stored.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RailViewPrefs {
    /// Worktrees show (and can be given) an emoji.
    pub emoji: bool,
    pub worktree_sort: WorktreeSort,
    /// Emoji whose worktrees the rail leaves out.
    pub hidden_emoji: Vec<String>,
}

impl RailViewPrefs {
    /// The view actually applied: with emoji off, no emoji sort and nothing hidden.
    pub fn effective(&self) -> RailViewPrefs {
        if self.emoji {
            return self.clone();
        }
        RailViewPrefs {
            emoji: false,
            worktree_sort: match self.worktree_sort {
                WorktreeSort::Emoji => WorktreeSort::Custom,
                s => s,
            },
            hidden_emoji: Vec::new(),
        }
    }

    /// The sort button's title: the sort, and how many emoji are hidden.
    pub fn title(&self) -> String {
        let shown = self.effective();
        let mut title = format!("Sort worktrees: {}", shown.worktree_sort.label());
        if !shown.hidden_emoji.is_empty() {
            title.push_str(&format!(" · {} emoji hidden", shown.hidden_emoji.len()));
        }
        title
    }
}

/// How many emoji the picker lays out in a row.
pub const EMOJI_COLUMNS: usize = 6;

/// The emoji the picker offers, in the order "sort by emoji" groups them. Kept to full
/// rows of the picker's grid.
#[rustfmt::skip]
pub const EMOJI_PALETTE: [&str; 30] = [
    // Priority and ideas
    "🔥", "⭐", "🚀", "🎯", "💡", "🐛",
    // Experiments, building and moving
    "🧪", "🧑‍🔬", "🛠️", "🚧", "🪓", "🚗",
    // Kinds of work
    "📝", "📦", "🔒", "🧹", "🗺️", "🔭",
    // Warnings
    "⚠️", "☢️", "🚫",
    // Time: scheduled, waiting, asleep
    "⏰", "📅", "⏳", "💤",
    // Outcomes, then a few plain colors
    "✅", "❌", "🪦", "🟥", "🟦",
];

/// Palette emoji first, in palette order; any other emoji after, by code point.
fn compare_emoji(a: &str, b: &str) -> Ordering {
    let at = |e: &str| EMOJI_PALETTE.iter().position(|p| *p == e);
    match (at(a), at(b)) {
        (Some(x), Some(y)) => x.cmp(&y),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => a.cmp(b),
    }
}

/// Case-insensitive, with runs of digits compared as numbers (`wt-2` before `wt-10`).
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    fn chunks(s: &str) -> Vec<(bool, String)> {
        let mut out: Vec<(bool, String)> = Vec::new();
        for c in s.chars() {
            let digit = c.is_ascii_digit();
            match out.last_mut() {
                Some((d, run)) if *d == digit => run.push(c),
                _ => out.push((digit, c.to_string())),
            }
        }
        out
    }
    let (ca, cb) = (chunks(a), chunks(b));
    for ((da, ra), (db, rb)) in ca.iter().zip(&cb) {
        let o = if *da && *db {
            let (ta, tb) = (ra.trim_start_matches('0'), rb.trim_start_matches('0'));
            ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb))
        } else {
            ra.to_lowercase().cmp(&rb.to_lowercase())
        };
        if o != Ordering::Equal {
            return o;
        }
    }
    ca.len().cmp(&cb.len()).then_with(|| a.cmp(b))
}

/// `items` sorted for the rail. Custom: in `order`, the rest after in their incoming
/// order. Alphabetical: by name, numbers in number order. Emoji: grouped by `emoji_of`
/// (no emoji last), custom order within a group.
pub fn sort_worktrees<T: Clone>(
    items: &[T],
    sort: WorktreeSort,
    order: &[String],
    name_of: impl Fn(&T) -> &str,
    emoji_of: impl Fn(&str) -> Option<String>,
) -> Vec<T> {
    if sort == WorktreeSort::Alpha {
        let mut out = items.to_vec();
        out.sort_by(|a, b| natural_cmp(name_of(a), name_of(b)));
        return out;
    }
    let mut custom = apply_order(items, Some(order), &name_of);
    if sort == WorktreeSort::Emoji {
        // Stable: the custom order holds within a group.
        custom.sort_by(|a, b| match (emoji_of(name_of(a)), emoji_of(name_of(b))) {
            (Some(x), Some(y)) => compare_emoji(&x, &y),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        });
    }
    custom
}

/// Whether a worktree with `emoji` is filtered out by the toggled-off `hidden` emoji.
pub fn is_hidden(emoji: Option<&str>, hidden: &[String]) -> bool {
    emoji.is_some_and(|e| hidden.iter().any(|h| h == e))
}

/// The emoji the filter lists: every one in use plus every hidden one (so a hidden emoji
/// can be turned back on after its last worktree lost it), in sort order.
pub fn emoji_choices<'a>(
    in_use: impl IntoIterator<Item = &'a str>,
    hidden: &'a [String],
) -> Vec<String> {
    let set: BTreeSet<&str> = in_use
        .into_iter()
        .chain(hidden.iter().map(String::as_str))
        .collect();
    let mut out: Vec<String> = set.into_iter().map(str::to_string).collect();
    out.sort_by(|a, b| compare_emoji(a, b));
    out
}

/// `hidden` with `emoji` toggled: removed when there, appended when not.
pub fn toggle_hidden(hidden: &[String], emoji: &str) -> Vec<String> {
    if hidden.iter().any(|h| h == emoji) {
        hidden.iter().filter(|h| *h != emoji).cloned().collect()
    } else {
        let mut out = hidden.to_vec();
        out.push(emoji.to_string());
        out
    }
}

/// Hidden emoji as stored: trimmed, blanks and repeats dropped (the first one wins).
pub fn clean_hidden(hidden: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    hidden
        .into_iter()
        .map(|e| e.trim().to_string())
        .filter(|e| !e.is_empty() && seen.insert(e.clone()))
        .collect()
}

/// The new custom order after dropping `active` onto `over`'s place, both names in
/// `names` (the full list as shown, hidden worktrees included); `None` when nothing moves.
pub fn move_worktree(names: &[String], active: &str, over: &str) -> Option<Vec<String>> {
    let from = names.iter().position(|n| n == active)?;
    let to = names.iter().position(|n| n == over)?;
    if from == to {
        return None;
    }
    let mut out = names.to_vec();
    let item = out.remove(from);
    out.insert(to, item);
    Some(out)
}

/// The board's worktree rows: `names` in the rail's `rail_order` (the active group's
/// `order`: sort applied, filtered-out worktrees included so their cards stay on the
/// board). Worktrees the rail has not listed yet follow in their incoming order; with no
/// rail order, `names` as given.
pub fn board_worktree_order(names: &[String], rail_order: Option<&[String]>) -> Vec<String> {
    apply_order(names, rail_order, |n| n.as_str())
}

/// The dropped orders (by project key) still worth showing once the project list reports
/// `projects`: an entry goes once its project reports that order, or is gone.
pub fn settle_worktree_orders(
    overrides: &HashMap<String, Vec<String>>,
    projects: &[ProjectSummary],
) -> HashMap<String, Vec<String>> {
    overrides
        .iter()
        .filter(|(key, order)| {
            projects
                .iter()
                .find(|p| &p.name == *key)
                .is_some_and(|p| !same_order(order, &p.worktree_order))
        })
        .map(|(k, o)| (k.clone(), o.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    fn emoji_map(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let m: HashMap<String, String> = pairs
            .iter()
            .map(|(k, e)| (k.to_string(), e.to_string()))
            .collect();
        move |n: &str| m.get(n).cloned()
    }

    fn sorted(
        names: &[&str],
        sort: WorktreeSort,
        order: &[&str],
        e: &[(&str, &str)],
    ) -> Vec<String> {
        sort_worktrees(&v(names), sort, &v(order), |s| s.as_str(), emoji_map(e))
    }

    #[test]
    fn custom_order_puts_the_listed_names_first_and_keeps_the_rest_in_place() {
        assert_eq!(
            sorted(
                &["main", "alpha", "bravo", "charlie"],
                WorktreeSort::Custom,
                &["charlie", "gone", "alpha"],
                &[]
            ),
            v(&["charlie", "alpha", "main", "bravo"])
        );
    }

    #[test]
    fn alphabetical_compares_numbers_as_numbers_and_ignores_case() {
        assert_eq!(
            sorted(
                &["wt-10", "Bravo", "wt-2", "alpha"],
                WorktreeSort::Alpha,
                &["wt-10"],
                &[]
            ),
            v(&["alpha", "Bravo", "wt-2", "wt-10"])
        );
    }

    #[test]
    fn emoji_sort_groups_by_palette_order_with_the_custom_order_inside_and_none_last() {
        let e = [
            ("alpha", "🧪"),
            ("bravo", "🔥"),
            ("charlie", "🧪"),
            ("wt", "🦀"),
        ];
        assert_eq!(
            sorted(
                &["main", "alpha", "bravo", "charlie", "wt"],
                WorktreeSort::Emoji,
                &["charlie", "alpha"],
                &e
            ),
            v(&["bravo", "charlie", "alpha", "wt", "main"])
        );
    }

    #[test]
    fn the_palette_has_no_repeats_and_fills_the_pickers_rows() {
        let unique: std::collections::HashSet<_> = EMOJI_PALETTE.iter().collect();
        assert_eq!(unique.len(), EMOJI_PALETTE.len());
        assert_eq!(EMOJI_PALETTE.len() % EMOJI_COLUMNS, 0);
    }

    #[test]
    fn with_emoji_off_the_view_drops_the_emoji_sort_and_the_filter() {
        let on = RailViewPrefs {
            emoji: true,
            worktree_sort: WorktreeSort::Emoji,
            hidden_emoji: v(&["💤"]),
        };
        assert_eq!(on.effective(), on);
        assert_eq!(on.title(), "Sort worktrees: By emoji · 1 emoji hidden");
        let off = RailViewPrefs { emoji: false, ..on };
        assert_eq!(
            off.effective(),
            RailViewPrefs {
                emoji: false,
                worktree_sort: WorktreeSort::Custom,
                hidden_emoji: vec![]
            }
        );
        assert_eq!(off.title(), "Sort worktrees: Custom order");
    }

    #[test]
    fn sorts_round_trip_through_their_stored_names() {
        for s in WorktreeSort::ALL {
            assert_eq!(WorktreeSort::parse(s.as_str()), Some(s));
        }
        assert_eq!(WorktreeSort::parse("random"), None);
    }

    #[test]
    fn a_hidden_emoji_hides_only_its_worktrees() {
        let hidden = v(&["💤"]);
        assert!(is_hidden(Some("💤"), &hidden));
        assert!(!is_hidden(Some("🔥"), &hidden));
        assert!(!is_hidden(None, &hidden));
    }

    #[test]
    fn the_filter_lists_every_emoji_in_use_and_every_hidden_one_in_sort_order() {
        assert_eq!(
            emoji_choices(["🧪", "🦀", "🔥", "🧪"], &v(&["💤"])),
            v(&["🔥", "🧪", "💤", "🦀"])
        );
        assert!(emoji_choices([], &[]).is_empty());
    }

    #[test]
    fn toggling_and_cleaning_the_hidden_emoji() {
        assert_eq!(toggle_hidden(&v(&["💤"]), "🔥"), v(&["💤", "🔥"]));
        assert_eq!(toggle_hidden(&v(&["💤", "🔥"]), "💤"), v(&["🔥"]));
        assert_eq!(clean_hidden(v(&["💤", " 🔥 ", "", "💤"])), v(&["💤", "🔥"]));
    }

    #[test]
    fn moving_a_worktree_onto_another_takes_its_place() {
        let names = v(&["main", "alpha", "bravo", "charlie"]);
        assert_eq!(
            move_worktree(&names, "charlie", "alpha"),
            Some(v(&["main", "charlie", "alpha", "bravo"]))
        );
        assert_eq!(
            move_worktree(&names, "main", "bravo"),
            Some(v(&["alpha", "bravo", "main", "charlie"]))
        );
        assert_eq!(move_worktree(&names, "main", "main"), None);
        assert_eq!(move_worktree(&names, "gone", "main"), None);
    }

    #[test]
    fn a_dropped_order_settles_once_the_list_reports_it_or_its_project_goes() {
        let summary = |key: &str, order: &[&str]| ProjectSummary {
            name: key.into(),
            resolved_name: key.into(),
            root: format!("D:/repos/{key}"),
            active: false,
            db_path: String::new(),
            worktrees: vec![],
            backend: "sqlite".into(),
            worktree_order: v(order),
            worktree_emoji: Default::default(),
            host: None,
        };
        let overrides: HashMap<String, Vec<String>> = [
            ("proj".to_string(), v(&["bravo", "alpha"])),
            ("other-proj".to_string(), v(&["main"])),
            ("gone".to_string(), v(&["main"])),
        ]
        .into();
        let left = settle_worktree_orders(
            &overrides,
            &[
                summary("proj", &["alpha", "bravo"]),
                summary("other-proj", &["main"]),
            ],
        );
        assert_eq!(left.len(), 1);
        assert_eq!(left["proj"], v(&["bravo", "alpha"]));
    }

    #[test]
    fn the_board_follows_the_rail_order_with_unlisted_worktrees_after() {
        let names = v(&["main", "alpha", "bravo", "wt"]);
        assert_eq!(
            board_worktree_order(&names, Some(&v(&["bravo", "main"]))),
            v(&["bravo", "main", "alpha", "wt"])
        );
    }

    #[test]
    fn the_board_skips_rail_names_it_has_no_worktree_for() {
        let names = v(&["main", "alpha"]);
        assert_eq!(
            board_worktree_order(&names, Some(&v(&["gone", "alpha", "main"]))),
            v(&["alpha", "main"])
        );
    }

    #[test]
    fn the_board_keeps_the_incoming_order_when_the_rail_has_none_yet() {
        let names = v(&["bravo", "alpha"]);
        assert_eq!(board_worktree_order(&names, None), names);
    }
}
