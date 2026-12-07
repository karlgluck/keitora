//! The rail's two menus as rows (`WorktreeMenu` and `ProjectMenu` in
//! `src/components/Rail.tsx`): every entry with its label, separators and heading, and
//! why an entry is disabled. The app draws these rows as a popup menu.

use crate::board::lane_state::{
    action_disabled_reason, session_item_disabled_reason, worktree_menu_items, LaneAction,
    WorktreeMenuItem,
};
use crate::rail::drive_badge::{drive_menu_disabled_reason, LaneDrive};
use crate::rail::worktree_order::{RailViewPrefs, WorktreeSort};
use crate::rail::OpenTarget;
use keitora_surfaces::providers::{cli_title, ByCli};
use keitora_surfaces::rules;
use keitora_surfaces::types::CliKind;

/// How an entry's label is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Emphasis {
    Normal,
    /// The inactive lane's "Focus" (medium weight, primary text).
    Strong,
    /// "Remove project…" (the urgent colour).
    Danger,
}

/// One row of a menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuRow<I> {
    /// A small upper-cased heading; `title` is its tooltip.
    Heading {
        text: String,
        title: String,
    },
    Separator,
    Entry {
        item: I,
        label: String,
        /// `Some` disables the entry and is its tooltip.
        disabled: Option<String>,
        emphasis: Emphasis,
    },
}

impl<I: Copy> MenuRow<I> {
    /// The entry's item, when the row is an entry.
    #[cfg(test)]
    pub fn item(&self) -> Option<I> {
        match self {
            MenuRow::Entry { item, .. } => Some(*item),
            _ => None,
        }
    }
}

/// A worktree menu entry's label (`WORKTREE_ITEM_LABEL`, plus the provider moves).
pub fn worktree_item_label(item: WorktreeMenuItem) -> String {
    use crate::rail::drive_badge::DriveMenuItem as D;
    match item {
        WorktreeMenuItem::Focus => "Focus".into(),
        WorktreeMenuItem::Restart => "Restart session".into(),
        WorktreeMenuItem::Fresh => "Start fresh conversation".into(),
        WorktreeMenuItem::Park => "Park".into(),
        WorktreeMenuItem::Terminate => "Terminate session".into(),
        WorktreeMenuItem::Launch => "Launch".into(),
        WorktreeMenuItem::LaunchFresh => "Launch fresh".into(),
        WorktreeMenuItem::Transfer(to) => format!("Transfer to {}", cli_title(to)),
        WorktreeMenuItem::Switch(to) => format!("Switch to {}", cli_title(to)),
        WorktreeMenuItem::Drive(D::TakeOver) => "Take over".into(),
        WorktreeMenuItem::Drive(D::PauseDriver) => "Pause driver".into(),
        WorktreeMenuItem::Drive(D::ResumeDriver) => "Resume driver".into(),
        WorktreeMenuItem::Drive(D::Release) => "Release".into(),
        WorktreeMenuItem::DispatchPool(true) => format!("✓ {DISPATCH_POOL_LABEL}"),
        WorktreeMenuItem::DispatchPool(false) => DISPATCH_POOL_LABEL.into(),
        WorktreeMenuItem::Open(OpenTarget::Folder) => "Open folder".into(),
        WorktreeMenuItem::Open(OpenTarget::Shell) => "Open terminal here".into(),
        WorktreeMenuItem::SetEmoji => "Set emoji…".into(),
    }
}

/// The dispatch pool toggle's label (checked with a leading `✓`).
pub const DISPATCH_POOL_LABEL: &str = "Accept dispatched tasks";

/// What the worktree menu is opened on.
#[derive(Clone, Copy, Debug)]
pub struct WorktreeMenuInput<'a> {
    /// The lane's project registry key.
    pub project_key: &'a str,
    pub name: &'a str,
    pub cli: CliKind,
    pub terminated: bool,
    /// The lane's project is not the active one.
    pub inactive: bool,
    pub drive: Option<&'a LaneDrive>,
    /// Which providers are installed.
    pub available: &'a ByCli<bool>,
    /// A transfer or switch is already in flight for this worktree.
    pub transfer_busy: bool,
    /// Whether the worktree is in the dispatch pool, for the toggle; `None` (an inactive
    /// project's lane) shows none.
    pub dispatch: Option<bool>,
    /// Worktree emoji are on: the menu offers "Set emoji…".
    pub emoji_on: bool,
}

/// Why a worktree menu entry is disabled, or `None`.
pub fn worktree_item_disabled_reason(
    item: WorktreeMenuItem,
    drive: Option<&LaneDrive>,
    available: &ByCli<bool>,
    transfer_busy: bool,
) -> Option<String> {
    match item {
        WorktreeMenuItem::Transfer(to) => {
            action_disabled_reason(LaneAction::Transfer, to, available, transfer_busy)
        }
        WorktreeMenuItem::Switch(to) => {
            action_disabled_reason(LaneAction::Switch, to, available, transfer_busy)
        }
        WorktreeMenuItem::Drive(d) => {
            drive.and_then(|lane| drive_menu_disabled_reason(d, lane).map(str::to_string))
        }
        _ => session_item_disabled_reason(item, transfer_busy).map(str::to_string),
    }
}

/// The worktree menu's rows: a heading naming the lane on an inactive project's lane, then
/// the entries of `worktree_menu_items`, with a separator after "Focus" and before the
/// drive entries; after a separator, "Open folder" and "Open terminal here" (any
/// project's lane); with worktree emoji on, after a separator, "Set emoji…"; and last,
/// after a separator, the dispatch pool toggle (an active project's lane only).
pub fn worktree_menu_rows(i: &WorktreeMenuInput<'_>) -> Vec<MenuRow<WorktreeMenuItem>> {
    let mut rows = Vec::new();
    if i.inactive {
        let text = format!("{} / {}", i.project_key, i.name);
        rows.push(MenuRow::Heading {
            title: text.clone(),
            text,
        });
    }
    for item in worktree_menu_items(i.cli, i.terminated, i.inactive, i.drive) {
        if matches!(
            item,
            WorktreeMenuItem::Drive(crate::rail::drive_badge::DriveMenuItem::TakeOver)
        ) {
            rows.push(MenuRow::Separator);
        }
        rows.push(MenuRow::Entry {
            item,
            label: worktree_item_label(item),
            disabled: worktree_item_disabled_reason(item, i.drive, i.available, i.transfer_busy),
            emphasis: if item == WorktreeMenuItem::Focus {
                Emphasis::Strong
            } else {
                Emphasis::Normal
            },
        });
        if item == WorktreeMenuItem::Focus {
            rows.push(MenuRow::Separator);
        }
    }
    rows.push(MenuRow::Separator);
    for target in [OpenTarget::Folder, OpenTarget::Shell] {
        let item = WorktreeMenuItem::Open(target);
        rows.push(MenuRow::Entry {
            item,
            label: worktree_item_label(item),
            disabled: None,
            emphasis: Emphasis::Normal,
        });
    }
    if i.emoji_on {
        let item = WorktreeMenuItem::SetEmoji;
        rows.push(MenuRow::Separator);
        rows.push(MenuRow::Entry {
            item,
            label: worktree_item_label(item),
            disabled: None,
            emphasis: Emphasis::Normal,
        });
    }
    if let Some(on) = i.dispatch.filter(|_| !i.inactive) {
        let item = WorktreeMenuItem::DispatchPool(on);
        rows.push(MenuRow::Separator);
        rows.push(MenuRow::Entry {
            item,
            label: worktree_item_label(item),
            disabled: None,
            emphasis: Emphasis::Normal,
        });
    }
    rows
}

/// One entry of the rail's worktree view menu (the button beside "Projects").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ViewMenuItem {
    Sort(WorktreeSort),
    /// Toggle the emoji at this index of the menu's choices.
    Emoji(usize),
    /// "No emoji set yet" (always disabled).
    NoEmoji,
}

/// The worktree view menu's rows: the sorts (the emoji one only with emoji on), the one in
/// use checked; then, with emoji on, every emoji in `choices` to show or hide, checked
/// while shown.
pub fn view_menu_rows(view: &RailViewPrefs, choices: &[String]) -> Vec<MenuRow<ViewMenuItem>> {
    let shown = view.effective();
    let check = |on: bool, label: &str| {
        if on {
            format!("✓ {label}")
        } else {
            label.to_string()
        }
    };
    let mut rows = vec![MenuRow::Heading {
        text: "Sort worktrees".into(),
        title: view.title(),
    }];
    for sort in WorktreeSort::ALL {
        if sort == WorktreeSort::Emoji && !view.emoji {
            continue;
        }
        rows.push(MenuRow::Entry {
            item: ViewMenuItem::Sort(sort),
            label: check(sort == shown.worktree_sort, sort.label()),
            disabled: None,
            emphasis: Emphasis::Normal,
        });
    }
    if !view.emoji {
        return rows;
    }
    rows.push(MenuRow::Separator);
    rows.push(MenuRow::Heading {
        text: "Show".into(),
        title: "Worktrees with an emoji turned off are hidden".into(),
    });
    if choices.is_empty() {
        rows.push(MenuRow::Entry {
            item: ViewMenuItem::NoEmoji,
            label: "No emoji set yet".into(),
            disabled: Some("Give a worktree an emoji from its menu or its lane".into()),
            emphasis: Emphasis::Normal,
        });
    }
    for (i, e) in choices.iter().enumerate() {
        let on = !view.hidden_emoji.contains(e);
        rows.push(MenuRow::Entry {
            item: ViewMenuItem::Emoji(i),
            label: check(on, e),
            disabled: None,
            emphasis: Emphasis::Normal,
        });
    }
    rows
}

/// One entry of the project menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProjectMenuItem {
    NewTask,
    NewWorktree,
    Reveal,
    /// Collapse the project's group, or expand it when collapsed.
    ToggleOpen,
    CollapseOthers,
    ExpandAll,
    Remove,
}

/// The reveal entry's label on each platform (`REVEAL_LABEL`).
pub fn reveal_label(os: &str) -> &'static str {
    match os {
        "macos" => "Reveal in Finder",
        "windows" => "Show in Explorer",
        _ => "Reveal in file manager",
    }
}

/// The project menu's rows: the project's key as a heading (its root as the tooltip),
/// New task… (on that project, without switching to it), New worktree… and reveal, then
/// Collapse (Expand while `open` is false), Collapse others and Expand all, then Remove
/// project…, disabled with the seam's reason when it would be refused (`active` is the
/// active project's registry key).
pub fn project_menu_rows(
    key: &str,
    root: &str,
    active: Option<&str>,
    open: bool,
    os: &str,
) -> Vec<MenuRow<ProjectMenuItem>> {
    let entry = |item, label: &str| MenuRow::Entry {
        item,
        label: label.to_string(),
        disabled: None,
        emphasis: Emphasis::Normal,
    };
    vec![
        MenuRow::Heading {
            text: key.to_string(),
            title: root.to_string(),
        },
        entry(ProjectMenuItem::NewTask, "New task…"),
        entry(ProjectMenuItem::NewWorktree, "New worktree…"),
        entry(ProjectMenuItem::Reveal, reveal_label(os)),
        MenuRow::Separator,
        entry(
            ProjectMenuItem::ToggleOpen,
            if open { "Collapse" } else { "Expand" },
        ),
        entry(ProjectMenuItem::CollapseOthers, "Collapse others"),
        entry(ProjectMenuItem::ExpandAll, "Expand all"),
        MenuRow::Separator,
        MenuRow::Entry {
            item: ProjectMenuItem::Remove,
            label: "Remove project…".into(),
            disabled: rules::remove_project_refusal(key, active),
            emphasis: Emphasis::Danger,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::lane_state::PendingAction;
    use crate::rail::drive_badge::DriveMenuItem;
    use CliKind::*;
    use WorktreeMenuItem as M;

    fn avail(codex: bool, antigravity: bool) -> ByCli<bool> {
        ByCli {
            claude: true,
            codex,
            antigravity,
        }
    }

    fn input<'a>(cli: CliKind, available: &'a ByCli<bool>) -> WorktreeMenuInput<'a> {
        WorktreeMenuInput {
            project_key: "my-game",
            name: "alpha",
            cli,
            terminated: false,
            inactive: false,
            drive: None,
            available,
            transfer_busy: false,
            dispatch: None,
            emoji_on: false,
        }
    }

    /// Rows as `(label, enabled)`, with `---` for a separator and `# text` for a heading.
    fn flat<I>(rows: &[MenuRow<I>]) -> Vec<(String, bool)> {
        rows.iter()
            .map(|r| match r {
                MenuRow::Heading { text, .. } => (format!("# {text}"), false),
                MenuRow::Separator => ("---".into(), false),
                MenuRow::Entry {
                    label, disabled, ..
                } => (label.clone(), disabled.is_none()),
            })
            .collect()
    }

    fn s(v: &[(&str, bool)]) -> Vec<(String, bool)> {
        v.iter().map(|(l, e)| (l.to_string(), *e)).collect()
    }

    /// The open entries every lane's menu ends with (an inactive project's lane included).
    const OPEN: [(&str, bool); 3] = [
        ("---", false),
        ("Open folder", true),
        ("Open terminal here", true),
    ];

    /// `v` then the open entries.
    fn then_open(v: &[(&str, bool)]) -> Vec<(String, bool)> {
        let mut out = s(v);
        out.extend(s(&OPEN));
        out
    }

    #[test]
    fn a_live_claude_lane_offers_restart_moves_park_and_terminate() {
        let a = avail(true, false);
        let rows = worktree_menu_rows(&input(Claude, &a));
        assert_eq!(
            flat(&rows),
            then_open(&[
                ("Restart session", true),
                ("Start fresh conversation", true),
                ("Transfer to Codex", true),
                ("Switch to Antigravity", false),
                ("Park", true),
                ("Terminate session", true),
            ])
        );
        let reason = match &rows[3] {
            MenuRow::Entry { disabled, .. } => disabled.clone(),
            _ => None,
        };
        assert_eq!(reason.as_deref(), Some("Antigravity isn't installed"));
    }

    #[test]
    fn only_claude_offers_park() {
        let a = avail(true, true);
        for cli in [Codex, Antigravity] {
            assert!(worktree_menu_rows(&input(cli, &a))
                .iter()
                .all(|r| r.item() != Some(M::Park)));
        }
        assert_eq!(
            worktree_item_disabled_reason(M::Park, None, &a, true).as_deref(),
            Some("A transfer or switch is in progress")
        );
        assert_eq!(lane_menu_action_of(M::Park), Some(PendingAction::Park));
    }

    #[test]
    fn a_terminated_lane_offers_only_launch() {
        let a = avail(true, true);
        let i = WorktreeMenuInput {
            terminated: true,
            ..input(Antigravity, &a)
        };
        assert_eq!(
            flat(&worktree_menu_rows(&i)),
            then_open(&[("Launch", true), ("Launch fresh", true)])
        );
    }

    #[test]
    fn an_inactive_lane_leads_with_a_heading_and_focus() {
        let a = avail(true, true);
        let i = WorktreeMenuInput {
            inactive: true,
            project_key: "shared-tools",
            name: "main",
            ..input(Codex, &a)
        };
        let rows = worktree_menu_rows(&i);
        assert_eq!(
            flat(&rows)[..3],
            s(&[
                ("# shared-tools / main", false),
                ("Focus", true),
                ("---", false)
            ])[..]
        );
        assert!(matches!(
            rows[1],
            MenuRow::Entry {
                emphasis: Emphasis::Strong,
                ..
            }
        ));
        // Codex transfers to Claude and switches to Antigravity.
        assert_eq!(rows[4].item(), Some(M::Fresh));
        assert_eq!(rows[5].item(), Some(M::Transfer(Claude)));
        assert_eq!(rows[6].item(), Some(M::Switch(Antigravity)));
    }

    #[test]
    fn a_driven_lane_ends_with_the_drive_entries_after_a_separator() {
        let a = avail(true, true);
        let drive = LaneDrive {
            driven_by: Some("bravo".into()),
            drives: vec![],
            pending_prompts: 0,
            paused: false,
            brokered: false,
            escalated_reason: None,
        };
        let i = WorktreeMenuInput {
            drive: Some(&drive),
            ..input(Codex, &a)
        };
        let f = flat(&worktree_menu_rows(&i));
        let f = &f[..f.len() - OPEN.len()];
        assert_eq!(
            f[f.len() - 4..],
            s(&[
                ("---", false),
                ("Take over", false),
                ("Pause driver", true),
                ("Release", true),
            ])[..]
        );
        assert_eq!(
            worktree_item_disabled_reason(
                M::Drive(DriveMenuItem::TakeOver),
                Some(&drive),
                &a,
                false
            )
            .as_deref(),
            Some("No pending prompts")
        );
        let paused = LaneDrive {
            paused: true,
            pending_prompts: 2,
            ..drive
        };
        let i = WorktreeMenuInput {
            drive: Some(&paused),
            ..input(Codex, &a)
        };
        let f = flat(&worktree_menu_rows(&i));
        let f = &f[..f.len() - OPEN.len()];
        assert_eq!(f[f.len() - 3], ("Take over".to_string(), true));
        assert_eq!(f[f.len() - 2], ("Resume driver".to_string(), true));
    }

    #[test]
    fn a_busy_transfer_disables_the_session_killers_and_the_moves() {
        let a = avail(true, true);
        let i = WorktreeMenuInput {
            transfer_busy: true,
            ..input(Claude, &a)
        };
        let rows = worktree_menu_rows(&i);
        let f = flat(&rows);
        assert!(f[..f.len() - OPEN.len()]
            .iter()
            .all(|(_, enabled)| !enabled));
        assert_eq!(
            f[f.len() - OPEN.len()..],
            s(&OPEN)[..],
            "opening still works"
        );
        assert_eq!(
            worktree_item_disabled_reason(M::Transfer(Codex), None, &a, true).as_deref(),
            Some("A transfer is already in progress")
        );
        assert_eq!(
            worktree_item_disabled_reason(M::Terminate, None, &a, true).as_deref(),
            Some("A transfer or switch is in progress")
        );
    }

    #[test]
    fn an_active_lane_ends_with_the_dispatch_pool_toggle() {
        let a = avail(true, true);
        let on = WorktreeMenuInput {
            dispatch: Some(true),
            ..input(Claude, &a)
        };
        let f = flat(&worktree_menu_rows(&on));
        assert_eq!(
            f[f.len() - 2..],
            s(&[("---", false), ("✓ Accept dispatched tasks", true)])[..]
        );
        let off = WorktreeMenuInput {
            dispatch: Some(false),
            ..input(Claude, &a)
        };
        let rows = worktree_menu_rows(&off);
        assert_eq!(
            rows.last().and_then(MenuRow::item),
            Some(M::DispatchPool(false))
        );
        assert_eq!(
            flat(&rows).last().unwrap().0,
            "Accept dispatched tasks",
            "unchecked"
        );
        // An inactive project's lane has none.
        let inactive = WorktreeMenuInput {
            inactive: true,
            ..on
        };
        assert!(worktree_menu_rows(&inactive)
            .iter()
            .all(|r| !matches!(r.item(), Some(M::DispatchPool(_)))));
        assert_eq!(lane_menu_action_of(M::DispatchPool(true)), None);
    }

    #[test]
    fn set_emoji_shows_only_with_worktree_emoji_on() {
        let a = avail(true, true);
        let off = input(Claude, &a);
        assert!(worktree_menu_rows(&off)
            .iter()
            .all(|r| r.item() != Some(M::SetEmoji)));
        let on = WorktreeMenuInput {
            emoji_on: true,
            dispatch: Some(true),
            ..input(Claude, &a)
        };
        let f = flat(&worktree_menu_rows(&on));
        assert_eq!(
            f[f.len() - 4..],
            s(&[
                ("---", false),
                ("Set emoji…", true),
                ("---", false),
                ("✓ Accept dispatched tasks", true)
            ])[..]
        );
        assert_eq!(lane_menu_action_of(M::SetEmoji), None);
    }

    #[test]
    fn the_view_menu_lists_the_sorts_and_with_emoji_on_the_filter() {
        let off = RailViewPrefs::default();
        assert_eq!(
            flat(&view_menu_rows(&off, &[])),
            s(&[
                ("# Sort worktrees", false),
                ("✓ Custom order", true),
                ("Alphabetical", true)
            ])
        );
        let on = RailViewPrefs {
            emoji: true,
            worktree_sort: WorktreeSort::Emoji,
            hidden_emoji: vec!["💤".into()],
        };
        assert_eq!(
            flat(&view_menu_rows(&on, &["🔥".to_string(), "💤".to_string()])),
            s(&[
                ("# Sort worktrees", false),
                ("Custom order", true),
                ("Alphabetical", true),
                ("✓ By emoji", true),
                ("---", false),
                ("# Show", false),
                ("✓ 🔥", true),
                ("💤", true)
            ])
        );
        let none = view_menu_rows(&on, &[]);
        assert_eq!(
            flat(&none).last().unwrap(),
            &("No emoji set yet".to_string(), false)
        );
    }

    fn lane_menu_action_of(item: WorktreeMenuItem) -> Option<PendingAction> {
        crate::board::lane_state::lane_menu_action(item)
    }

    #[test]
    fn labels_match_the_react_menu() {
        assert_eq!(worktree_item_label(M::LaunchFresh), "Launch fresh");
        assert_eq!(
            worktree_item_label(M::Transfer(Claude)),
            "Transfer to Claude"
        );
        assert_eq!(
            worktree_item_label(M::Drive(DriveMenuItem::ResumeDriver)),
            "Resume driver"
        );
    }

    #[test]
    fn the_project_menu_lists_every_entry_in_order() {
        let rows = project_menu_rows("proj", "D:/repos/proj", Some("my-game"), true, "windows");
        assert_eq!(
            flat(&rows),
            s(&[
                ("# proj", false),
                ("New task…", true),
                ("New worktree…", true),
                ("Show in Explorer", true),
                ("---", false),
                ("Collapse", true),
                ("Collapse others", true),
                ("Expand all", true),
                ("---", false),
                ("Remove project…", true),
            ])
        );
        assert!(matches!(
            &rows[0],
            MenuRow::Heading { title, .. } if title == "D:/repos/proj"
        ));
    }

    #[test]
    fn the_active_project_cannot_be_removed() {
        let rows = project_menu_rows(
            "my-game",
            "D:/repos/my-game",
            Some("my-game"),
            false,
            "linux",
        );
        match rows.last() {
            Some(MenuRow::Entry {
                disabled, emphasis, ..
            }) => {
                assert_eq!(disabled.as_deref(), Some("Switch to another project first"));
                assert_eq!(*emphasis, Emphasis::Danger);
            }
            other => panic!("{other:?}"),
        }
        assert!(
            matches!(&rows[3], MenuRow::Entry { label, .. } if label == "Reveal in file manager")
        );
    }

    #[test]
    fn a_collapsed_project_offers_expand() {
        let label = |open| {
            project_menu_rows("proj", "D:/repos/proj", None, open, "linux")
                .into_iter()
                .find_map(|r| match r {
                    MenuRow::Entry {
                        item: ProjectMenuItem::ToggleOpen,
                        label,
                        ..
                    } => Some(label),
                    _ => None,
                })
        };
        assert_eq!(label(true).as_deref(), Some("Collapse"));
        assert_eq!(label(false).as_deref(), Some("Expand"));
    }

    #[test]
    fn reveal_labels_per_platform() {
        assert_eq!(reveal_label("macos"), "Reveal in Finder");
        assert_eq!(reveal_label("windows"), "Show in Explorer");
        assert_eq!(reveal_label("linux"), "Reveal in file manager");
    }
}
