//! Pure rendering for custom dispatch steps, the pure dispatch precondition
//! ([`task_refusal`]) a CLI dispatch request is checked against, and the lane rules
//! shared by the board and the app's auto-send: [`lane_queue`] (send order),
//! [`lane_hold`] (what keeps a lane from taking a send), [`pending_reason`] and
//! [`pick_worktree`] (one-click Dispatch).
//!
//! A dispatched task's prompt lines (configured in `[dispatch].steps`, see
//! [`crate::DispatchConfig`]) are templates with a fixed placeholder set. This
//! module turns a template + a [`DispatchContext`] into the final text
//! ([`interpolate`], [`render_steps`]), and holds the injection's shared decisions: the
//! step loop over an app's own line writer ([`inject_steps`]), its timing
//! ([`SUBMIT_DELAY`], [`INTER_STEP_DELAY`]) and what its result means for the audit log
//! and the caller ([`injection_outcome`]). It is deliberately app-free and fully
//! unit-tested; the app supplies the writer into its own
//! sessions.

use std::time::Duration;

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::{DispatchLogEntry, Task, TaskSource, TaskWithDeps};

/// Pause between a step's text and its submit byte. The pause matters: a contiguous
/// `text\r` burst reads to the TUI as a paste (embedded newline, no submit), so the Enter
/// must arrive as a distinct, later keystroke. Empirically tunable; raise it if the TUI
/// still fails to submit.
pub const SUBMIT_DELAY: Duration = Duration::from_millis(60);

/// Delay between dispatch steps so the target TUI finishes processing one submitted line
/// before the next arrives. Empirically tunable.
pub const INTER_STEP_DELAY: Duration = Duration::from_millis(80);

/// The detail recorded when a dispatch found the worktree's session terminated: how to
/// recover.
pub const TERMINATED_DETAIL: &str = "session is terminated; launch it to dispatch";

/// Why a dispatch into `worktree` is refused while a transfer or switch runs in it
/// (before anything is reserved).
pub fn transfer_refusal(worktree: &str) -> String {
    format!(
        "a transfer or switch is in progress for worktree `{worktree}`; try again when it finishes"
    )
}

/// How old a pending CLI dispatch request may be before the app refuses it rather than
/// acting on it: a request made while the app was closed shouldn't fire whenever it next
/// opens.
pub const REQUEST_MAX_AGE_SECS: i64 = 600;

/// Pure: why a CLI dispatch request for `task_id` onto `worktree` must be refused before
/// anything is reserved, or `None` to go ahead. `configured` is the project's worktree
/// list; an empty list doesn't restrict. Only the task is judged, never the session: like
/// a board drop, a request assigns the card at once and it waits on the lane as pending
/// until the lane is free.
pub fn request_refusal(
    task: Option<&TaskWithDeps>,
    task_id: i64,
    worktree: &str,
    configured: &[String],
) -> Option<String> {
    if let Some(reason) = unknown_worktree_refusal(worktree, configured) {
        return Some(reason);
    }
    let Some(task) = task else {
        return Some(format!("task #{task_id} not found"));
    };
    task_refusal(task, worktree)
}

/// Pure: upstream's request rule, used while the fork's dispatch workflow is off: as
/// [`request_refusal`], then the session's own refusal ([`session_refusal`]) for a session
/// in `state`. Only an idle session takes a request; nothing is queued for later.
pub fn upstream_request_refusal(
    task: Option<&TaskWithDeps>,
    task_id: i64,
    worktree: &str,
    configured: &[String],
    state: &str,
) -> Option<String> {
    request_refusal(task, task_id, worktree, configured)
        .or_else(|| session_refusal(state, worktree))
}

/// Pure: why a board dispatch of `task_id` onto `worktree` must be refused before anything
/// is reserved, or `None` to go ahead. As [`request_refusal`]'s task checks, except that a
/// card pending on another lane (assigned there, not yet sent: `sent` holds the ids of
/// cards typed into a session and not yet claimed) may move here.
pub fn board_refusal(
    task: Option<&TaskWithDeps>,
    task_id: i64,
    worktree: &str,
    sent: &HashSet<i64>,
) -> Option<String> {
    let Some(task) = task else {
        return Some(format!("task #{task_id} not found"));
    };
    let t = &task.task;
    match t.assigned_to.as_deref() {
        Some(other) if other != worktree && t.status == "open" => {
            if sent.contains(&task_id) {
                return Some(format!(
                    "task #{task_id} was already sent to @{other}; release it first"
                ));
            }
            // Movable: judge the rest as if unassigned.
            let mut probe = task.clone();
            probe.task.assigned_to = None;
            task_refusal(&probe, worktree)
        }
        _ => task_refusal(task, worktree),
    }
}

/// The refusal for a worktree outside the project's dispatch pool.
pub fn pool_refusal(worktree: &str) -> String {
    format!(
        "@{worktree} is not in the dispatch pool, so it takes no tasks; add it from its worktree menu"
    )
}

/// The refusal of a one-click Dispatch when no worktree is in the dispatch pool.
pub const EMPTY_POOL_REFUSAL: &str =
    "no worktree is in the dispatch pool; add one from its worktree menu";

/// A request's refusal for a session whose status is stale (`link` names rex's link).
pub fn stale_refusal(worktree: &str, link: &str) -> String {
    format!("@{worktree}: rex status is stale ({link}); try again shortly")
}

/// A request's refusal for an agent not ready for input yet (`why`: `starting`,
/// `settling`, `a send to it is still settling`, ...).
pub fn not_ready_refusal(worktree: &str, why: &str) -> String {
    format!("@{worktree} is not ready for input yet ({why}); try again shortly")
}

/// Pure: upstream's refusal for a request whose inject sent nothing (the fork's dispatch
/// workflow off). `detail` is the write error (may be empty); `reserved_before` says the
/// card was already queued on that lane, so it stays there rather than being released.
pub fn request_miss_reason(worktree: &str, detail: &str, reserved_before: bool) -> String {
    let why = if detail.is_empty() {
        String::new()
    } else {
        format!(" ({detail})")
    };
    let left = if reserved_before {
        "it stays queued on the board as before"
    } else {
        "nothing is left reserved"
    };
    format!("could not send to @{worktree}{why}; {left}")
}

/// Pure: upstream's `(status, reason)` for a request (the fork's dispatch workflow off),
/// from its apply result (`Ok((dispatched, reason))`, or the refusal): an inject (or an
/// idempotent re-apply) is `applied`; anything else is `refused`: an error (nothing was
/// reserved) or an inject that sent nothing (its reserve was undone).
pub fn upstream_request_outcome(
    result: Result<(bool, Option<String>), String>,
) -> (&'static str, String) {
    match result {
        Ok((true, reason)) => ("applied", reason.unwrap_or_default()),
        Ok((false, reason)) => (
            "refused",
            reason.unwrap_or_else(|| "nothing was sent".to_string()),
        ),
        Err(e) => ("refused", e),
    }
}

/// Pure: the `(status, reason)` a dispatch request resolves to, from its apply result
/// (`Ok(reason)`: the task is on the lane, sent or pending there, the reason saying which;
/// `Err`: the refusal, with nothing changed). Any `Ok` is `applied`; an `Err` is `refused`.
pub fn request_outcome(result: Result<Option<String>, String>) -> (&'static str, String) {
    match result {
        Ok(reason) => ("applied", reason.unwrap_or_default()),
        Err(e) => ("refused", e),
    }
}

/// Pure: map every control char (incl. ESC, BEL, newline, tab) to a space, THEN
/// collapse whitespace runs — so an interpolated title/description can't submit the
/// line early or smuggle an escape sequence. `split_whitespace` alone leaves
/// non-whitespace C0 controls like ESC intact, hence the explicit map first.
pub fn collapse(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Pure: Keitora's built-in dispatch prompt, used when no custom `[dispatch].steps`
/// are configured. The agent publishes its work (a pushed branch and a PR, unless the
/// task says otherwise) and ends in `review`, not `done`: the task keeps its lane,
/// showing that PR, until a human has reviewed the work and marks it done. The submit
/// byte is appended separately at injection time.
pub fn default_line(ctx: &DispatchContext) -> String {
    let id = ctx.task.id;
    format!(
        "Please pick up Keitora task #{id}. Run `./keitora task claim {id}` to claim it, then implement it: {title}. {desc}. When your work is ready for review, commit it on a branch, push the branch to origin and open a pull request (unless the task says otherwise), then run `./keitora task review {id} --pr <PR URL>` and stop. Don't run `task done` unless a human has told you to; they usually do it after review.",
        title = ctx.task.title,
        desc = ctx.task.description,
    )
}

/// The tag a file dispatch's delivery note carries.
pub const FILE_DISPATCH_TAG: &str = "file-dispatch";

/// The longest dispatch id taken.
pub const DISPATCH_ID_LEN_MAX: usize = 80;

/// Pure: `id` as a dispatch id, or why it is refused: one word of letters, digits, `.`,
/// `_` and `-`, so it reads the same in a typed line, a title and a file name.
pub fn check_dispatch_id(id: &str) -> Result<String, String> {
    let id = id.trim();
    let ok = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-');
    if id.is_empty() {
        return Err("the dispatch id is empty".into());
    }
    if id.len() > DISPATCH_ID_LEN_MAX {
        return Err(format!(
            "the dispatch id is longer than {DISPATCH_ID_LEN_MAX} characters"
        ));
    }
    if !id.chars().all(ok) || id.starts_with('-') {
        return Err(format!(
            "the dispatch id \"{id}\" may hold only letters, digits, `.`, `_` and `-`, and not start with `-`"
        ));
    }
    Ok(id.to_string())
}

/// Pure: the dispatch id a file gives when none is named: its name without the extension.
pub fn dispatch_id_of(file: &str) -> String {
    let name = file.rsplit(['/', '\\']).next().unwrap_or(file);
    match name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem.to_string(),
        _ => name.to_string(),
    }
}

/// Pure: the title of a file dispatch's delivery note.
pub fn file_dispatch_title(source: &TaskSource) -> String {
    format!("Dispatch {}", source.dispatch_id)
}

/// Pure: the one line typed into a lane for a file dispatch. It only points: the file says
/// what the work is and how to report it, and the project's records say how it went, so the
/// agent is told to leave the note alone.
pub fn file_line(source: &TaskSource) -> String {
    format!(
        "Dispatch {id}: read `{file}` as committed at {commit} (fetch first if this checkout doesn't have that commit) and carry it out. The file says what to do and how to report it. Don't run `keitora task` commands for this dispatch: Keitora only delivered it.",
        id = source.dispatch_id,
        file = source.file,
        commit = source.commit,
    )
}

/// Pure: the one line typed into the lane that asked for a file dispatch, once the lane it
/// went to has ended its turn. It says only what Keitora saw; the project's records say
/// whether the work is done.
pub fn file_finished_line(source: &TaskSource, worktree: &str) -> String {
    format!(
        "Keitora: @{worktree} ended its turn on dispatch {id} (`{file}` at {commit}). Read its report in the project's records.",
        id = source.dispatch_id,
        file = source.file,
        commit = source.commit,
    )
}

/// Pure: whether a lane that was sent a file dispatch has ended that turn: its session is
/// free to take a send again (`free`), and since the line was typed its agent was seen in a
/// turn (`turn_seen`) or its hook has written (the row's heartbeat then was
/// `sent_heartbeat`; unknown after an app restart, which counts as written). The heartbeat
/// alone would miss a turn that starts and ends within the one second it resolves.
pub fn file_turn_ended(
    free: bool,
    turn_seen: bool,
    sent_heartbeat: Option<&str>,
    heartbeat: &str,
) -> bool {
    free && (turn_seen || sent_heartbeat != Some(heartbeat))
}

/// Pure: upstream's built-in dispatch prompt, used while the fork's dispatch workflow is
/// off: the agent finishes with `task done`, with no review hand-off.
pub fn upstream_default_line(ctx: &DispatchContext) -> String {
    let id = ctx.task.id;
    format!(
        "Please pick up Keitora task #{id}. Run `./keitora task claim {id}` to claim it, then implement it: {title}. {desc}. When finished, run `./keitora task done {id}`.",
        title = ctx.task.title,
        desc = ctx.task.description,
    )
}

/// Pure: the ordered lines to inject for a dispatch, given the already-selected per-CLI
/// step list ([`crate::DispatchConfig::steps_for`]). It carries no CLI-awareness itself.
/// Each step is interpolated against `ctx`, then control-char/whitespace collapsed, and
/// lines that render empty are dropped (no blank submits). If nothing remains — no steps
/// configured, or every configured step rendered blank — falls back to the built-in
/// [`default_line`], so a dispatch ALWAYS injects at least one line (a misconfigured
/// all-blank list can't silently produce a no-op that still reports success). The submit
/// byte is appended per line at injection time, NOT here.
pub fn render_steps(steps: &[String], ctx: &DispatchContext) -> Vec<String> {
    render_steps_for(steps, ctx, true)
}

/// [`render_steps`], falling back to [`upstream_default_line`] instead while the fork's
/// dispatch workflow is off (`workflow` false).
pub fn render_steps_for(steps: &[String], ctx: &DispatchContext, workflow: bool) -> Vec<String> {
    // A file dispatch is never a project's task steps: those tell the agent to claim it.
    if let Some(source) = &ctx.task.source {
        return vec![collapse(&file_line(source))];
    }
    let rendered: Vec<String> = steps
        .iter()
        .map(|s| collapse(&interpolate(s, ctx)))
        .filter(|l| !l.is_empty())
        .collect();
    if rendered.is_empty() {
        let line = if workflow {
            default_line(ctx)
        } else {
            upstream_default_line(ctx)
        };
        vec![collapse(&line)]
    } else {
        rendered
    }
}

/// Inject each rendered step through `write` (which types one line and submits it),
/// sleeping `inter_step` between steps. Returns the AUTHORITATIVE final write result and
/// whether at least one step's text+submit reached the pane (`sent_any`). Stops at the
/// first failed step: nothing more should land.
pub fn inject_steps<E>(
    steps: &[String],
    inter_step: Duration,
    mut write: impl FnMut(&str) -> Result<(), E>,
) -> (Result<(), E>, bool) {
    let mut result: Result<(), E> = Ok(());
    let mut sent_any = false;
    for (i, line) in steps.iter().enumerate() {
        result = write(line);
        if result.is_err() {
            break;
        }
        sent_any = true; // text + submit reached the pane
        if i + 1 < steps.len() {
            std::thread::sleep(inter_step);
        }
    }
    (result, sent_any)
}

/// What an injection's final write result means: the dispatch audit decision to record,
/// whether the caller is told the task was dispatched, and why when it wasn't (or was only
/// partly).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Injection {
    pub decision: &'static str,
    pub dispatched: bool,
    pub reason: Option<String>,
}

/// Pure: map an injection's final write result (`delivered`: the last step's text and
/// submit reached the pane) into the audit decision and the caller's answer. `sent_any`
/// records whether at least one earlier step reached the pane; `detail` is the write
/// error's text.
///
/// NB: the task is already reserved, so this NEVER yields an error (a retry would
/// re-inject). A partial inject reports `dispatched` (the agent has input and may be
/// acting); a clean miss reports [`FAILED_DECISION`]: the card stays pending on its lane,
/// safe to retry.
pub fn injection_outcome(
    delivered: bool,
    sent_any: bool,
    worktree: &str,
    detail: &str,
) -> Injection {
    if delivered {
        return Injection {
            decision: "dispatched",
            dispatched: true,
            reason: None,
        };
    }
    if sent_any {
        // Partial: earlier lines already reached the pane (the agent may be acting).
        // Report dispatched so the caller doesn't re-dispatch; record for diagnostics.
        return Injection {
            decision: "dispatched",
            dispatched: true,
            reason: Some(format!("{worktree}: partially injected ({detail})")),
        };
    }
    // Nothing reached the pane: the card stays pending there, safe to retry.
    Injection {
        decision: FAILED_DECISION,
        dispatched: false,
        reason: Some(failed_send_reason(worktree, detail)),
    }
}

/// Pure: why a send that reached nothing left the card pending (`detail`: the write
/// error, may be empty).
pub fn failed_send_reason(worktree: &str, detail: &str) -> String {
    if detail.is_empty() {
        format!("could not send to @{worktree}; it stays pending")
    } else {
        format!("could not send to @{worktree} ({detail}); it stays pending")
    }
}

/// Everything a dispatch step can interpolate: the reserved task plus the
/// worktree it is being dispatched into (authoritative — equals `assigned_to`
/// once the task is reserved, but passed explicitly so rendering never depends on
/// read-after-write ordering).
pub struct DispatchContext<'a> {
    pub task: &'a Task,
    pub worktree: &'a str,
}

/// The 4-digit zero-padded work number for a task id: `19` → `"0019"`. Ids with
/// more than four digits render at full width (`12345` → `"12345"`).
pub fn work_number(id: i64) -> String {
    format!("{id:04}")
}

pub use crate::rules::{queued_reason, unknown_worktree_refusal};

/// Substitute the fixed placeholder set into `template`:
///
/// | placeholder          | source                                |
/// |----------------------|---------------------------------------|
/// | `{task_number}`      | [`work_number`] of the task id        |
/// | `{task_id}`          | the raw task id                       |
/// | `{task_title}`       | the task title                        |
/// | `{task_description}` | the task description                  |
/// | `{branch}`           | the task branch, or `""` when unset   |
/// | `{worktree}`         | the dispatch target worktree          |
///
/// Unknown `{...}` tokens are left literal so templates can contain stray braces
/// without surprises. Substitution is SINGLE-PASS: a substituted value is appended
/// to the output and never re-scanned, so a task title/description that happens to
/// contain a placeholder token (e.g. a title literally `"{worktree}"`) is emitted
/// verbatim rather than being recursively expanded.
pub fn interpolate(template: &str, ctx: &DispatchContext) -> String {
    let resolve = |key: &str| -> Option<String> {
        Some(match key {
            "task_number" => work_number(ctx.task.id),
            "task_id" => ctx.task.id.to_string(),
            "task_title" => ctx.task.title.clone(),
            "task_description" => ctx.task.description.clone(),
            "branch" => ctx.task.branch.clone().unwrap_or_default(),
            "worktree" => ctx.worktree.to_string(),
            _ => return None,
        })
    };

    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        // Look for the matching close brace for this token.
        match rest[open + 1..].find('}') {
            Some(close_off) => {
                let close = open + 1 + close_off;
                let key = &rest[open + 1..close];
                match resolve(key) {
                    Some(val) => out.push_str(&val),
                    None => out.push_str(&rest[open..=close]), // unknown → literal
                }
                rest = &rest[close + 1..];
            }
            // Unbalanced `{` with no closing brace: emit the remainder verbatim.
            None => {
                out.push_str(&rest[open..]);
                return out;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Pure: a dispatch is a redundant re-apply (skip the inject) iff the task is still
/// reserved to THIS worktree (open + assigned here) and its most recent dispatch
/// decision into this worktree was already `dispatched`.
pub fn already_dispatched(
    status: &str,
    assigned_to: Option<&str>,
    worktree: &str,
    latest_decision: Option<&str>,
) -> bool {
    status == "open" && assigned_to == Some(worktree) && latest_decision == Some("dispatched")
}

/// Pure: why `task` can't be dispatched onto `worktree`, judged from the task alone,
/// or `None` when it can. The task-side half of the board's lane rule (`decideLane`):
/// terminal and blocked cards are refused, and so is anything `assign` would reject
/// (backlog, active, in review, reserved to another worktree), worded so a CLI caller knows what
/// to do. A task already reserved to `worktree` passes: re-dispatching it there sends
/// a card queued on that lane once the session is idle, and an already-sent one no-ops.
pub fn task_refusal(task: &TaskWithDeps, worktree: &str) -> Option<String> {
    let t = &task.task;
    let id = t.id;
    match t.status.as_str() {
        "done" | "cancelled" => return Some(format!("task #{id} is {}", t.status)),
        "backlog" => {
            return Some(format!(
                "task #{id} is in the backlog; reopen it first (`keitora task reopen {id}`)"
            ))
        }
        "active" => {
            let who = t.assigned_to.as_deref().unwrap_or("someone");
            return Some(format!("task #{id} is already active on @{who}"));
        }
        "review" => {
            let who = t.assigned_to.as_deref().unwrap_or("someone");
            return Some(format!(
                "task #{id} is in review on @{who}; mark it done once reviewed"
            ));
        }
        _ => {}
    }
    if !task.blocked_by.is_empty() {
        let ids = task
            .blocked_by
            .iter()
            .map(|b| format!("#{b}"))
            .collect::<Vec<_>>()
            .join(", ");
        return Some(format!("task #{id} is blocked by {ids}"));
    }
    match t.assigned_to.as_deref() {
        Some(other) if other != worktree => Some(format!(
            "task #{id} is reserved for @{other}; release it first"
        )),
        _ => None,
    }
}

/// Pure: why a session in `state` can't take a CLI dispatch, or `None` when it can.
/// Only an `idle` session takes one. A `busy` or `waiting` session is refused rather
/// than queued: the board's lanes are the queue, and a CLI request is a "send it now"
/// that either lands or doesn't. `offline` is refused too, since dispatch only types
/// into a live session and never starts one. Upstream's request rule, used while the
/// fork's dispatch workflow is off.
pub fn session_refusal(state: &str, worktree: &str) -> Option<String> {
    match state {
        "idle" => None,
        "busy" | "waiting" => Some(format!(
            "@{worktree} is {state}; dispatch only sends to an idle session (queue it on the board instead)"
        )),
        other => Some(format!(
            "@{worktree} is {other}; start its session first (dispatch never launches an agent)"
        )),
    }
}

/// Send order within a lane: priority rank (urgent first). Unknown priorities sort
/// with `normal`.
pub fn priority_rank(priority: &str) -> u8 {
    match priority {
        "urgent" => 0,
        "high" => 1,
        "low" => 3,
        _ => 2,
    }
}

/// Pure: a worktree lane's queue of *pending* cards, in the order they are sent:
/// open cards reserved to `worktree` that have not been sent yet (`sent` holds the
/// ids of cards already typed into a session) and are not blocked, highest priority
/// first, then lowest id. The board mirrors this order (`laneQueue` in the frontend).
pub fn lane_queue<'a>(
    tasks: &'a [TaskWithDeps],
    worktree: &str,
    sent: &HashSet<i64>,
) -> Vec<&'a TaskWithDeps> {
    let mut q: Vec<&TaskWithDeps> = tasks
        .iter()
        .filter(|t| {
            t.task.status == "open"
                && t.task.assigned_to.as_deref() == Some(worktree)
                && !sent.contains(&t.task.id)
                && t.blocked_by.is_empty()
        })
        .collect();
    q.sort_by_key(|t| (priority_rank(&t.task.priority), t.task.id));
    q
}

/// Why a lane can't take a send right now. A lane is *free* (its front pending card
/// may be typed in) only when none of these hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaneHold {
    /// No live session: dispatch never starts one.
    Offline,
    /// The worktree's agent has an active (claimed) task. Its session may be idle
    /// between workflow stages; typing a new task in would break into that work.
    Working(i64),
    /// A card was sent and the agent has not claimed it yet.
    AwaitingClaim(i64),
    /// The session is `busy` or `waiting`.
    Busy(String),
}

impl LaneHold {
    /// A short reason, e.g. "@alpha is busy".
    pub fn describe(&self, worktree: &str) -> String {
        match self {
            LaneHold::Offline => format!("@{worktree} is offline"),
            LaneHold::Working(id) => format!("@{worktree} is working on #{id}"),
            LaneHold::AwaitingClaim(id) => {
                format!("@{worktree} was sent #{id} and has not claimed it yet")
            }
            LaneHold::Busy(state) => format!("@{worktree} is {state}"),
        }
    }
}

/// Pure: what holds `worktree`'s lane (session in `state`), or `None` when it is
/// free. Offline is checked first, then an active task, then a sent-but-unclaimed
/// card, then a non-idle session.
pub fn lane_hold(
    tasks: &[TaskWithDeps],
    worktree: &str,
    state: &str,
    sent: &HashSet<i64>,
) -> Option<LaneHold> {
    if state == "offline" || state.is_empty() {
        return Some(LaneHold::Offline);
    }
    let here = |t: &&TaskWithDeps| t.task.assigned_to.as_deref() == Some(worktree);
    if let Some(t) = tasks
        .iter()
        .filter(here)
        .find(|t| t.task.status == "active")
    {
        return Some(LaneHold::Working(t.task.id));
    }
    if let Some(t) = tasks
        .iter()
        .filter(here)
        .find(|t| t.task.status == "open" && sent.contains(&t.task.id))
    {
        return Some(LaneHold::AwaitingClaim(t.task.id));
    }
    if state != "idle" {
        return Some(LaneHold::Busy(state.to_string()));
    }
    None
}

/// Pure: the reason shown for a pending card on `worktree`: what holds the lane (if
/// anything) and how many pending cards are ahead of it.
pub fn pending_reason(worktree: &str, hold: Option<&LaneHold>, ahead: usize) -> String {
    let behind = match ahead {
        0 => String::new(),
        1 => "behind 1 card".to_string(),
        n => format!("behind {n} cards"),
    };
    match (hold, behind.is_empty()) {
        (Some(h), true) => format!("pending: {}", h.describe(worktree)),
        (Some(h), false) => format!("pending: {}, {behind}", h.describe(worktree)),
        (None, false) => format!("pending: {behind} on @{worktree}"),
        (None, true) => format!("pending: next on @{worktree}"),
    }
}

/// One pool worktree as auto-pick sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolLane {
    pub worktree: String,
    /// The lane is free (live, idle, nothing active or awaiting a claim).
    pub free: bool,
    /// Pending cards already queued on the lane.
    pub queue_len: usize,
    /// When the lane was last sent a card (dispatch-log `created_at`), if ever.
    pub last_dispatched: Option<String>,
}

/// Pure: the worktree a task last left for Ready, when it is one of the pool `lanes`, so
/// dispatching the task again resumes there (queued if the lane is busy) rather than
/// wherever [`pick_worktree`] would send it.
pub fn resume_worktree<'a>(task: &Task, lanes: &'a [PoolLane]) -> Option<&'a str> {
    let last = task.last_worktree.as_deref()?;
    lanes
        .iter()
        .map(|l| l.worktree.as_str())
        .find(|w| *w == last)
}

/// Pure: auto-pick a worktree for a one-click Dispatch from the pool `lanes` (in
/// config order). A free lane with an empty queue wins, least recently dispatched
/// first (never-dispatched before any); otherwise the lane with the shortest queue,
/// then least recently dispatched, so the card waits there as pending. Ties keep
/// config order. `None` when the pool is empty.
pub fn pick_worktree(lanes: &[PoolLane]) -> Option<&PoolLane> {
    // `None` (never dispatched) sorts before any timestamp; `min_by_key` keeps the
    // first of equal keys, so ties fall back to config order.
    let free = lanes
        .iter()
        .filter(|l| l.free && l.queue_len == 0)
        .min_by_key(|l| l.last_dispatched.clone());
    free.or_else(|| {
        lanes
            .iter()
            .min_by_key(|l| (l.queue_len, l.last_dispatched.clone()))
    })
}

/// Pure: the lane a one-click Dispatch of `task` goes to, from the pool `lanes` (in config
/// order): a card already pending on a pool lane stays there (Dispatch on it retries that
/// lane); a card back from Ready resumes on the worktree it left ([`resume_worktree`]);
/// otherwise [`pick_worktree`]. `None` when the pool is empty.
pub fn auto_pick(task: &TaskWithDeps, lanes: &[PoolLane]) -> Option<String> {
    let here = task
        .task
        .assigned_to
        .as_deref()
        .filter(|_| task.task.status == "open")
        .filter(|a| lanes.iter().any(|l| l.worktree == *a));
    here.or_else(|| resume_worktree(&task.task, lanes))
        .map(str::to_string)
        .or_else(|| pick_worktree(lanes).map(|l| l.worktree.clone()))
}

/// Pure: when `worktree` was last sent a card (the newest `dispatched` entry's
/// `created_at` in `log`), if ever.
pub fn last_dispatched(log: &[DispatchLogEntry], worktree: &str) -> Option<String> {
    log.iter()
        .filter(|e| e.worktree == worktree && e.decision == "dispatched")
        .map(|e| e.created_at.clone())
        .max()
}

/// The dispatch-log decision a send that reached nothing records: the card stays pending
/// on its lane, and the board shows why.
pub const FAILED_DECISION: &str = "failed";

/// A pending card whose latest dispatch-log entry for its lane is a failed send.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DispatchFailure {
    pub task_id: i64,
    pub worktree: String,
    pub reason: String,
    pub at: String,
}

/// How many recent dispatch-log entries a board read scans for failed sends.
pub const FAILURE_SCAN: i64 = 300;

/// Pure: the failed sends still standing. For each open card reserved to a lane, its newest
/// log entry for that lane (`log` is newest first) decides: `failed` is a standing failure;
/// anything later (a send, a queue, a release) clears it.
pub fn dispatch_failures(tasks: &[TaskWithDeps], log: &[DispatchLogEntry]) -> Vec<DispatchFailure> {
    tasks
        .iter()
        .filter(|t| t.task.status == "open")
        .filter_map(|t| {
            let wt = t.task.assigned_to.as_deref()?;
            let latest = log
                .iter()
                .find(|e| e.task_id == t.task.id && e.worktree == wt)?;
            (latest.decision == FAILED_DECISION).then(|| DispatchFailure {
                task_id: t.task.id,
                worktree: wt.to_string(),
                reason: latest.rationale.clone(),
                at: latest.created_at.clone(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file_source() -> TaskSource {
        TaskSource {
            file: "work/dispatches/d-7.md".into(),
            commit: "0123abcd".into(),
            dispatch_id: "d-7".into(),
        }
    }

    #[test]
    fn a_file_dispatch_types_one_pointing_line_whatever_steps_are_configured() {
        let source = file_source();
        let mut t = task();
        t.source = Some(source.clone());
        let ctx = DispatchContext {
            task: &t,
            worktree: "alpha",
        };
        let steps = vec!["/clear".to_string(), "claim {task_id}".to_string()];
        for workflow in [true, false] {
            let lines = render_steps_for(&steps, &ctx, workflow);
            assert_eq!(lines, vec![collapse(&file_line(&source))]);
        }
        let line = file_line(&source);
        assert!(line
            .starts_with("Dispatch d-7: read `work/dispatches/d-7.md` as committed at 0123abcd"));
        assert!(!line.contains("task claim") && !line.contains("task review"));
        assert_eq!(file_dispatch_title(&source), "Dispatch d-7");
        let told = file_finished_line(&source, "alpha");
        assert!(
            told.contains("@alpha ended its turn on dispatch d-7"),
            "{told}"
        );
    }

    #[test]
    fn a_dispatch_id_is_one_plain_word_and_defaults_to_the_files_name() {
        assert_eq!(check_dispatch_id(" d-7 ").as_deref(), Ok("d-7"));
        assert_eq!(
            check_dispatch_id("stage_2.alpha").as_deref(),
            Ok("stage_2.alpha")
        );
        for bad in ["", "  ", "two words", "-flag", "a/b", "a`b", "é"] {
            assert!(check_dispatch_id(bad).is_err(), "{bad:?}");
        }
        assert!(check_dispatch_id(&"a".repeat(DISPATCH_ID_LEN_MAX)).is_ok());
        assert!(check_dispatch_id(&"a".repeat(DISPATCH_ID_LEN_MAX + 1)).is_err());
        assert_eq!(dispatch_id_of("work/dispatches/d-7.md"), "d-7");
        assert_eq!(dispatch_id_of("work\\d-8.alpha.md"), "d-8.alpha");
        assert_eq!(dispatch_id_of("README"), "README");
        assert_eq!(dispatch_id_of(".hidden"), ".hidden");
    }

    #[test]
    fn a_file_turn_has_ended_once_the_lane_is_free_and_its_hook_wrote_since() {
        // Just typed: the row is as it was.
        assert!(!file_turn_ended(true, false, Some("hb1"), "hb1"));
        // Working.
        assert!(!file_turn_ended(false, true, Some("hb1"), "hb2"));
        // Idle again after a hook write.
        assert!(file_turn_ended(true, false, Some("hb1"), "hb3"));
        // Idle again within the heartbeat's own second, after a turn that was seen.
        assert!(file_turn_ended(true, true, Some("hb1"), "hb1"));
        // Nothing remembered (the app restarted): free is enough.
        assert!(file_turn_ended(true, false, None, "hb1"));
        assert!(!file_turn_ended(false, false, None, "hb1"));
    }

    #[test]
    fn resume_worktree_prefers_the_last_worktree_in_the_pool() {
        let pool = vec![pool("alpha", true, 0, None), pool("bravo", false, 3, None)];
        let mut t = task();
        assert_eq!(resume_worktree(&t, &pool), None);
        t.last_worktree = Some("bravo".to_string());
        assert_eq!(resume_worktree(&t, &pool), Some("bravo"));
        t.last_worktree = Some("charlie".to_string());
        assert_eq!(resume_worktree(&t, &pool), None);
    }

    fn task() -> Task {
        Task {
            id: 19,
            title: "custom dispatch".to_string(),
            description: "wire it up".to_string(),
            status: "active".to_string(),
            priority: "high".to_string(),
            assigned_to: Some("sol".to_string()),
            created_by: None,
            tags: vec![],
            branch: Some("llm/user/keitora/0019".to_string()),
            pr_url: None,
            pending: None,
            last_worktree: None,
            source: None,
            created_at: "2026-06-21".to_string(),
            updated_at: "2026-06-21".to_string(),
        }
    }

    #[test]
    fn work_number_pads_to_four_then_overflows() {
        assert_eq!(work_number(1), "0001");
        assert_eq!(work_number(19), "0019");
        assert_eq!(work_number(1234), "1234");
        assert_eq!(work_number(12345), "12345");
    }

    #[test]
    fn each_placeholder_substitutes() {
        let t = task();
        let ctx = DispatchContext {
            task: &t,
            worktree: "sol",
        };
        assert_eq!(interpolate("{task_number}", &ctx), "0019");
        assert_eq!(interpolate("{task_id}", &ctx), "19");
        assert_eq!(interpolate("{task_title}", &ctx), "custom dispatch");
        assert_eq!(interpolate("{task_description}", &ctx), "wire it up");
        assert_eq!(interpolate("{branch}", &ctx), "llm/user/keitora/0019");
        assert_eq!(interpolate("{worktree}", &ctx), "sol");
    }

    #[test]
    fn all_placeholders_in_one_template() {
        let t = task();
        let ctx = DispatchContext {
            task: &t,
            worktree: "sol",
        };
        assert_eq!(
            interpolate(
                "/workflow #{task_number} ({task_id}) {task_title} -> {worktree}",
                &ctx
            ),
            "/workflow #0019 (19) custom dispatch -> sol"
        );
    }

    #[test]
    fn branch_is_empty_when_none() {
        let mut t = task();
        t.branch = None;
        let ctx = DispatchContext {
            task: &t,
            worktree: "sol",
        };
        assert_eq!(interpolate("b=[{branch}]", &ctx), "b=[]");
    }

    #[test]
    fn unknown_token_left_literal_and_plain_text_unchanged() {
        let t = task();
        let ctx = DispatchContext {
            task: &t,
            worktree: "sol",
        };
        assert_eq!(interpolate("{nope} stays", &ctx), "{nope} stays");
        assert_eq!(interpolate("/clear", &ctx), "/clear");
    }

    #[test]
    fn substituted_values_are_not_re_expanded() {
        // A title that literally contains a placeholder token must be emitted
        // verbatim, NOT recursively expanded into the worktree/branch value.
        let mut t = task();
        t.title = "{worktree} and {branch}".to_string();
        t.branch = Some("BR".to_string());
        let ctx = DispatchContext {
            task: &t,
            worktree: "sol",
        };
        assert_eq!(
            interpolate("title={task_title}; wt={worktree}", &ctx),
            "title={worktree} and {branch}; wt=sol"
        );
    }

    #[test]
    fn unbalanced_open_brace_is_literal() {
        let t = task();
        let ctx = DispatchContext {
            task: &t,
            worktree: "sol",
        };
        assert_eq!(interpolate("a {task_id} b {oops", &ctx), "a 19 b {oops");
    }

    #[test]
    fn already_dispatched_truth_table() {
        // True ONLY when open + assigned to this worktree + latest decision == dispatched.
        assert!(already_dispatched(
            "open",
            Some("feng"),
            "feng",
            Some("dispatched")
        ));

        // Non-open status → false.
        assert!(!already_dispatched(
            "active",
            Some("feng"),
            "feng",
            Some("dispatched")
        ));
        assert!(!already_dispatched(
            "done",
            Some("feng"),
            "feng",
            Some("dispatched")
        ));

        // Wrong assignee → false.
        assert!(!already_dispatched(
            "open",
            Some("sayo"),
            "feng",
            Some("dispatched")
        ));

        // None assignee → false.
        assert!(!already_dispatched(
            "open",
            None,
            "feng",
            Some("dispatched")
        ));

        // Latest decision is not dispatched → false.
        assert!(!already_dispatched(
            "open",
            Some("feng"),
            "feng",
            Some("queued")
        ));
        assert!(!already_dispatched(
            "open",
            Some("feng"),
            "feng",
            Some("suggested")
        ));
        assert!(!already_dispatched("open", Some("feng"), "feng", None));
    }

    fn card(status: &str, assigned_to: Option<&str>, blocked_by: Vec<i64>) -> TaskWithDeps {
        let mut t = task();
        t.status = status.to_string();
        t.assigned_to = assigned_to.map(str::to_string);
        TaskWithDeps {
            task: t,
            blocked_by,
            blocks: vec![],
        }
    }

    #[test]
    fn task_refusal_passes_open_unassigned_and_reserved_here() {
        assert_eq!(task_refusal(&card("open", None, vec![]), "alpha"), None);
        // Reserved to this worktree: re-dispatch sends a queued task / no-ops a sent one.
        assert_eq!(
            task_refusal(&card("open", Some("alpha"), vec![]), "alpha"),
            None
        );
    }

    #[test]
    fn task_refusal_rejects_what_the_board_or_assign_would() {
        let refuse = |c: TaskWithDeps| task_refusal(&c, "alpha").expect("refused");
        assert_eq!(refuse(card("done", None, vec![])), "task #19 is done");
        assert_eq!(
            refuse(card("cancelled", None, vec![])),
            "task #19 is cancelled"
        );
        assert_eq!(
            refuse(card("backlog", None, vec![])),
            "task #19 is in the backlog; reopen it first (`keitora task reopen 19`)"
        );
        assert_eq!(
            refuse(card("active", Some("bravo"), vec![])),
            "task #19 is already active on @bravo"
        );
        assert_eq!(
            refuse(card("review", Some("alpha"), vec![])),
            "task #19 is in review on @alpha; mark it done once reviewed"
        );
        assert_eq!(
            refuse(card("open", None, vec![3, 4])),
            "task #19 is blocked by #3, #4"
        );
        assert_eq!(
            refuse(card("open", Some("bravo"), vec![])),
            "task #19 is reserved for @bravo; release it first"
        );
        // Terminal beats blocked, matching the board's order of checks.
        assert_eq!(refuse(card("done", None, vec![3])), "task #19 is done");
    }

    fn task_fixture(id: i64, title: &str, desc: &str) -> Task {
        let mut t = task();
        t.id = id;
        t.title = title.to_string();
        t.description = desc.to_string();
        t.branch = None;
        t
    }

    fn steps_of(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn render_steps_empty_config_uses_default_line() {
        let task = task_fixture(42, "Fix\tthe   parser", "It crashes\non  empty\n\ninput");
        let ctx = DispatchContext {
            task: &task,
            worktree: "sol",
        };
        let steps = render_steps(&[], &ctx);
        assert_eq!(
            steps.len(),
            1,
            "empty config yields exactly the default line"
        );
        let line = &steps[0];
        // Embedded newlines/tabs/multi-spaces collapse to single spaces.
        assert!(
            line.contains("Fix the parser"),
            "title not collapsed: {line}"
        );
        assert!(
            line.contains("It crashes on empty input"),
            "desc not collapsed: {line}"
        );
        // Built-in claim/review guidance: the agent publishes its work, then stops at
        // review with the PR recorded, never done.
        assert!(line.contains("./keitora task claim 42"));
        assert!(line.contains("push the branch to origin and open a pull request"));
        assert!(line.contains("./keitora task review 42 --pr <PR URL>"));
        assert!(!line.contains("./keitora task done"));
        // The submit byte is NOT carried in-band — it is written separately.
        assert!(
            !line.chars().any(|c| c.is_control()),
            "no control byte: {line:?}"
        );
    }

    #[test]
    fn the_default_line_is_the_desktop_apps_wording() {
        let task = task_fixture(7, "Fix it", "It broke");
        let ctx = DispatchContext {
            task: &task,
            worktree: "sol",
        };
        assert_eq!(
            render_steps(&[], &ctx),
            vec![
                "Please pick up Keitora task #7. Run `./keitora task claim 7` to claim it, then \
                 implement it: Fix it. It broke. When your work is ready for review, commit \
                 it on a branch, push the branch to origin and open a pull request (unless \
                 the task says otherwise), then run `./keitora task review 7 --pr <PR URL>` \
                 and stop. Don't run `task done` unless a human has told you to; they usually do it after review."
                    .to_string()
            ]
        );
    }

    #[test]
    fn render_steps_default_line_strips_control_bytes() {
        // ESC/ANSI in the title and a BEL in the desc must both be neutralised.
        let task = task_fixture(7, "a\u{1b}[31mb", "x\x07y");
        let ctx = DispatchContext {
            task: &task,
            worktree: "sol",
        };
        let line = &render_steps(&[], &ctx)[0];
        assert!(line.contains("a [31mb"), "title: {line:?}");
        assert!(line.contains("x y"), "desc: {line:?}");
        assert!(!line.chars().any(|c| c.is_control()), "{line:?}");
    }

    #[test]
    fn render_steps_interpolates_configured_steps_in_order() {
        let task = task_fixture(19, "custom dispatch", "wire it up");
        let ctx = DispatchContext {
            task: &task,
            worktree: "sol",
        };
        let steps = steps_of(&[
            "/clear",
            "/park",
            "/workflow pick up {task_number}: {task_title}",
        ]);
        assert_eq!(
            render_steps(&steps, &ctx),
            steps_of(&["/clear", "/park", "/workflow pick up 0019: custom dispatch"])
        );
    }

    #[test]
    fn render_steps_drops_blank_steps() {
        let task = task_fixture(1, "t", "d");
        let ctx = DispatchContext {
            task: &task,
            worktree: "sol",
        };
        let steps = steps_of(&["/clear", "   ", "/park"]);
        assert_eq!(render_steps(&steps, &ctx), steps_of(&["/clear", "/park"]));
    }

    #[test]
    fn render_steps_all_blank_config_falls_back_to_default() {
        // A misconfigured all-blank list must NOT yield an empty injection (reported as a
        // successful no-op): it falls back to the built-in default line.
        let task = task_fixture(42, "the title", "the desc");
        let ctx = DispatchContext {
            task: &task,
            worktree: "sol",
        };
        let steps = render_steps(&steps_of(&["   ", "\t"]), &ctx);
        assert_eq!(steps.len(), 1, "must fall back to one default line");
        assert!(
            steps[0].contains("./keitora task claim 42"),
            "{:?}",
            steps[0]
        );
    }

    #[test]
    fn render_steps_collapses_interpolated_control_chars() {
        let task = task_fixture(5, "line1\nline2\u{1b}[0m", "d");
        let ctx = DispatchContext {
            task: &task,
            worktree: "sol",
        };
        let line = &render_steps(&steps_of(&["go {task_title}"]), &ctx)[0];
        assert!(!line.chars().any(|c| c.is_control()), "{line:?}");
        assert!(line.starts_with("go line1 line2"), "collapsed: {line:?}");
    }

    #[test]
    fn inject_steps_writes_every_step_in_order() {
        let mut wrote = Vec::new();
        let steps = steps_of(&["/clear", "/go"]);
        let (result, sent_any) = inject_steps(&steps, Duration::ZERO, |l| {
            wrote.push(l.to_string());
            Ok::<(), String>(())
        });
        assert!(result.is_ok() && sent_any);
        assert_eq!(wrote, steps);
    }

    #[test]
    fn inject_steps_stops_at_the_first_failed_step() {
        let mut wrote = Vec::new();
        let (result, sent_any) = inject_steps(&steps_of(&["a", "b", "c"]), Duration::ZERO, |l| {
            wrote.push(l.to_string());
            if l == "b" {
                Err("gone")
            } else {
                Ok(())
            }
        });
        assert_eq!(result, Err("gone"), "the failing step's result is final");
        assert!(sent_any, "step one reached the pane");
        assert_eq!(wrote, steps_of(&["a", "b"]), "step three never runs");

        let (result, sent_any) =
            inject_steps(&steps_of(&["a", "b"]), Duration::ZERO, |_| Err("down"));
        assert_eq!(result, Err("down"));
        assert!(!sent_any);
    }

    #[test]
    fn injection_outcome_never_fails_after_the_reserve() {
        assert_eq!(
            injection_outcome(true, true, "sayo", ""),
            Injection {
                decision: "dispatched",
                dispatched: true,
                reason: None
            }
        );
        assert_eq!(
            injection_outcome(false, true, "sayo", "gone"),
            Injection {
                decision: "dispatched",
                dispatched: true,
                reason: Some("sayo: partially injected (gone)".into())
            }
        );
        assert_eq!(
            injection_outcome(false, false, "sayo", TERMINATED_DETAIL),
            Injection {
                decision: "failed",
                dispatched: false,
                reason: Some(
                    "could not send to @sayo (session is terminated; launch it to dispatch); \
                     it stays pending"
                        .into()
                )
            }
        );
        assert_eq!(
            failed_send_reason("sayo", ""),
            "could not send to @sayo; it stays pending"
        );
    }

    #[test]
    fn request_refusal_checks_worktree_then_task_never_the_session() {
        let wts = vec!["alpha".to_string(), "bravo".to_string()];
        let open = card("open", None, vec![]);
        assert_eq!(request_refusal(Some(&open), 19, "alpha", &wts), None);
        assert_eq!(
            request_refusal(Some(&open), 19, "zulu", &wts),
            Some("unknown worktree `zulu`; expected one of: alpha, bravo".to_string())
        );
        assert_eq!(
            request_refusal(None, 9, "alpha", &wts),
            Some("task #9 not found".to_string())
        );
        assert_eq!(
            request_refusal(Some(&card("open", None, vec![2])), 19, "alpha", &wts),
            Some("task #19 is blocked by #2".to_string()),
        );
        assert_eq!(
            request_refusal(
                Some(&card("open", Some("bravo"), vec![])),
                19,
                "alpha",
                &wts
            ),
            Some("task #19 is reserved for @bravo; release it first".to_string()),
            "a request never moves a card between lanes"
        );
        assert_eq!(request_refusal(Some(&open), 19, "zulu", &[]), None);
    }

    #[test]
    fn board_refusal_lets_a_pending_card_move_but_not_a_sent_one() {
        let none = HashSet::new();
        let pending_elsewhere = card("open", Some("bravo"), vec![]);
        assert_eq!(
            board_refusal(Some(&pending_elsewhere), 19, "alpha", &none),
            None
        );
        let sent: HashSet<i64> = [19].into();
        assert_eq!(
            board_refusal(Some(&pending_elsewhere), 19, "alpha", &sent),
            Some("task #19 was already sent to @bravo; release it first".to_string())
        );
        // Moving keeps the task's other refusals.
        assert_eq!(
            board_refusal(
                Some(&card("open", Some("bravo"), vec![4])),
                19,
                "alpha",
                &none
            ),
            Some("task #19 is blocked by #4".to_string())
        );
        assert_eq!(
            board_refusal(Some(&card("backlog", None, vec![])), 19, "alpha", &none),
            Some("task #19 is in the backlog; reopen it first (`keitora task reopen 19`)".into())
        );
        assert_eq!(
            board_refusal(None, 3, "alpha", &none),
            Some("task #3 not found".to_string())
        );
        // Its own lane: a retry.
        assert_eq!(
            board_refusal(
                Some(&card("open", Some("alpha"), vec![])),
                19,
                "alpha",
                &sent
            ),
            None
        );
    }

    #[test]
    fn pool_refusal_names_the_lane_and_the_fix() {
        assert_eq!(
            pool_refusal("main"),
            "@main is not in the dispatch pool, so it takes no tasks; add it from its worktree menu"
        );
    }

    #[test]
    fn a_request_refuses_a_stale_or_unready_session_in_the_desktop_apps_words() {
        assert_eq!(
            stale_refusal("alpha", "recovering"),
            "@alpha: rex status is stale (recovering); try again shortly"
        );
        assert_eq!(
            not_ready_refusal("alpha", "settling"),
            "@alpha is not ready for input yet (settling); try again shortly"
        );
    }

    #[test]
    fn request_outcome_maps_apply_results() {
        assert_eq!(request_outcome(Ok(None)), ("applied", String::new()));
        assert_eq!(
            request_outcome(Ok(Some("pending: @alpha is busy".into()))),
            ("applied", "pending: @alpha is busy".to_string())
        );
        assert_eq!(
            request_outcome(Err("task #5 is done".into())),
            ("refused", "task #5 is done".to_string())
        );
        assert_eq!(REQUEST_MAX_AGE_SECS, 600);
    }

    #[test]
    fn a_mid_transfer_worktree_is_refused_in_the_desktop_apps_words() {
        assert_eq!(
            transfer_refusal("alpha"),
            "a transfer or switch is in progress for worktree `alpha`; try again when it finishes"
        );
    }

    fn lane_card(id: i64, status: &str, wt: Option<&str>, priority: &str) -> TaskWithDeps {
        let mut c = card(status, wt, vec![]);
        c.task.id = id;
        c.task.priority = priority.to_string();
        c
    }

    #[test]
    fn lane_queue_orders_by_priority_then_id_and_skips_sent_blocked_and_others() {
        let mut blocked = lane_card(1, "open", Some("alpha"), "urgent");
        blocked.blocked_by = vec![9];
        let tasks = vec![
            blocked,
            lane_card(7, "open", Some("alpha"), "normal"),
            lane_card(3, "open", Some("alpha"), "normal"),
            lane_card(9, "open", Some("alpha"), "high"),
            lane_card(4, "open", Some("alpha"), "urgent"), // sent
            lane_card(5, "open", Some("bravo"), "urgent"), // another lane
            lane_card(6, "active", Some("alpha"), "urgent"),
            lane_card(8, "open", None, "urgent"),
        ];
        let sent: HashSet<i64> = [4].into();
        let ids: Vec<i64> = lane_queue(&tasks, "alpha", &sent)
            .iter()
            .map(|t| t.task.id)
            .collect();
        assert_eq!(ids, vec![9, 3, 7]);
    }

    #[test]
    fn lane_hold_checks_offline_then_active_then_sent_then_state() {
        let none = HashSet::new();
        let idle_lane = vec![lane_card(3, "open", Some("alpha"), "normal")];
        assert_eq!(lane_hold(&idle_lane, "alpha", "idle", &none), None);
        assert_eq!(
            lane_hold(&idle_lane, "alpha", "offline", &none),
            Some(LaneHold::Offline)
        );
        for state in ["busy", "waiting"] {
            assert_eq!(
                lane_hold(&idle_lane, "alpha", state, &none),
                Some(LaneHold::Busy(state.to_string()))
            );
        }
        // An active task holds an idle lane (an agent idle between workflow stages).
        let working = vec![
            lane_card(3, "open", Some("alpha"), "normal"),
            lane_card(6, "active", Some("alpha"), "normal"),
        ];
        assert_eq!(
            lane_hold(&working, "alpha", "idle", &none),
            Some(LaneHold::Working(6))
        );
        // A sent, unclaimed card holds it too.
        let sent: HashSet<i64> = [3].into();
        assert_eq!(
            lane_hold(&idle_lane, "alpha", "idle", &sent),
            Some(LaneHold::AwaitingClaim(3))
        );
        // Another lane's active task doesn't hold this one.
        let other = vec![lane_card(6, "active", Some("bravo"), "normal")];
        assert_eq!(lane_hold(&other, "alpha", "idle", &none), None);
        // A card in review stays on the lane but doesn't hold it: the agent is done.
        let reviewing = vec![
            lane_card(3, "open", Some("alpha"), "normal"),
            lane_card(6, "review", Some("alpha"), "normal"),
        ];
        assert_eq!(lane_hold(&reviewing, "alpha", "idle", &none), None);
    }

    #[test]
    fn pending_reason_names_the_hold_and_the_position() {
        assert_eq!(
            pending_reason("alpha", Some(&LaneHold::Busy("busy".into())), 0),
            "pending: @alpha is busy"
        );
        assert_eq!(
            pending_reason("alpha", Some(&LaneHold::Offline), 2),
            "pending: @alpha is offline, behind 2 cards"
        );
        assert_eq!(
            pending_reason("alpha", None, 1),
            "pending: behind 1 card on @alpha"
        );
        assert_eq!(
            pending_reason("alpha", Some(&LaneHold::Working(6)), 0),
            "pending: @alpha is working on #6"
        );
    }

    fn pool(name: &str, free: bool, queue_len: usize, last: Option<&str>) -> PoolLane {
        PoolLane {
            worktree: name.to_string(),
            free,
            queue_len,
            last_dispatched: last.map(str::to_string),
        }
    }

    #[test]
    fn pick_prefers_a_free_lane_least_recently_dispatched() {
        let lanes = vec![
            pool("a", true, 0, Some("2026-11-10 10:00:00")),
            pool("b", false, 0, None),
            pool("c", true, 0, Some("2026-11-10 09:00:00")),
            pool("d", true, 0, Some("2026-11-10 11:00:00")),
        ];
        assert_eq!(pick_worktree(&lanes).unwrap().worktree, "c");
        // Never dispatched beats any timestamp.
        let lanes = vec![
            pool("a", true, 0, Some("2026-11-10 09:00:00")),
            pool("b", true, 0, None),
        ];
        assert_eq!(pick_worktree(&lanes).unwrap().worktree, "b");
    }

    #[test]
    fn upstream_requests_refuse_a_session_that_is_not_idle() {
        let open = card("open", None, vec![]);
        let wts = vec!["alpha".to_string()];
        assert_eq!(
            upstream_request_refusal(Some(&open), 19, "alpha", &wts, "idle"),
            None
        );
        let busy = upstream_request_refusal(Some(&open), 19, "alpha", &wts, "busy").unwrap();
        assert!(busy.starts_with("@alpha is busy"), "{busy}");
        // The task's own refusals come first.
        assert_eq!(
            upstream_request_refusal(None, 9, "alpha", &wts, "busy").as_deref(),
            Some("task #9 not found")
        );
    }

    #[test]
    fn upstream_request_outcomes_refuse_a_send_that_missed() {
        assert_eq!(
            upstream_request_outcome(Ok((true, None))),
            ("applied", String::new())
        );
        assert_eq!(
            upstream_request_outcome(Ok((false, None))),
            ("refused", "nothing was sent".to_string())
        );
        assert_eq!(
            upstream_request_outcome(Err("nope".into())),
            ("refused", "nope".to_string())
        );
        assert_eq!(
            request_miss_reason("alpha", "pipe closed", false),
            "could not send to @alpha (pipe closed); nothing is left reserved"
        );
        assert_eq!(
            request_miss_reason("alpha", "", true),
            "could not send to @alpha; it stays queued on the board as before"
        );
    }

    #[test]
    fn with_the_workflow_off_the_default_line_finishes_with_task_done() {
        let task = task_fixture(7, "Fix it", "");
        let ctx = DispatchContext {
            task: &task,
            worktree: "alpha",
        };
        let line = &render_steps_for(&[], &ctx, false)[0];
        assert!(
            line.ends_with("When finished, run `./keitora task done 7`."),
            "{line}"
        );
        assert!(!line.contains("task review"), "{line}");
        assert_eq!(render_steps_for(&[], &ctx, true), render_steps(&[], &ctx));
    }

    #[test]
    fn session_refusal_truth_table() {
        assert_eq!(session_refusal("idle", "alpha"), None);
        // Busy and waiting are refused, not queued: the board is the queue.
        for state in ["busy", "waiting"] {
            let msg = session_refusal(state, "alpha").expect("refused");
            assert!(msg.starts_with(&format!("@alpha is {state}")), "{msg}");
            assert!(msg.contains("only sends to an idle session"), "{msg}");
        }
        let msg = session_refusal("offline", "alpha").expect("refused");
        assert!(msg.starts_with("@alpha is offline"), "{msg}");
        assert!(session_refusal("", "alpha").is_some());
    }

    #[test]
    fn pick_falls_back_to_the_shortest_queue() {
        let lanes = vec![
            pool("a", false, 2, None),
            pool("b", false, 1, Some("2026-11-10 10:00:00")),
            pool("c", false, 1, Some("2026-11-10 09:00:00")),
            // Free, but already has a queue: not "idle first".
            pool("d", true, 3, None),
        ];
        assert_eq!(pick_worktree(&lanes).unwrap().worktree, "c");
        // Ties keep config order.
        let lanes = vec![pool("x", false, 0, None), pool("y", false, 0, None)];
        assert_eq!(pick_worktree(&lanes).unwrap().worktree, "x");
        assert_eq!(pick_worktree(&[]), None);
    }

    fn log_entry(id: i64, task_id: i64, wt: &str, decision: &str) -> DispatchLogEntry {
        DispatchLogEntry {
            id,
            task_id,
            worktree: wt.to_string(),
            decision: decision.to_string(),
            rationale: format!("why {id}"),
            created_at: format!("2026-11-10 10:00:{id:02}"),
        }
    }

    #[test]
    fn dispatch_failures_keep_only_standing_failures_on_the_current_lane() {
        let tasks = vec![
            lane_card(1, "open", Some("alpha"), "normal"), // failed last: standing
            lane_card(2, "open", Some("alpha"), "normal"), // failed, then sent: cleared
            lane_card(3, "open", Some("bravo"), "normal"), // failed on alpha, moved: not here
            lane_card(4, "active", Some("alpha"), "normal"), // claimed: no failure
            lane_card(5, "open", None, "normal"),
        ];
        // Newest first.
        let log = vec![
            log_entry(9, 2, "alpha", "dispatched"),
            log_entry(8, 1, "alpha", "failed"),
            log_entry(7, 3, "alpha", "failed"),
            log_entry(6, 2, "alpha", "failed"),
            log_entry(5, 4, "alpha", "failed"),
        ];
        assert_eq!(
            dispatch_failures(&tasks, &log),
            vec![DispatchFailure {
                task_id: 1,
                worktree: "alpha".into(),
                reason: "why 8".into(),
                at: "2026-11-10 10:00:08".into(),
            }]
        );
    }

    #[test]
    fn last_dispatched_is_the_newest_send_to_that_lane() {
        let log = vec![
            log_entry(3, 1, "alpha", "queued"),
            log_entry(2, 1, "alpha", "dispatched"),
            log_entry(1, 2, "alpha", "dispatched"),
            log_entry(4, 2, "bravo", "dispatched"),
        ];
        assert_eq!(
            last_dispatched(&log, "alpha").as_deref(),
            Some("2026-11-10 10:00:02")
        );
        assert_eq!(last_dispatched(&log, "charlie"), None);
    }

    #[test]
    fn auto_pick_keeps_a_pending_card_on_its_pool_lane() {
        let lanes = vec![pool("alpha", false, 2, None), pool("bravo", true, 0, None)];
        let here = lane_card(5, "open", Some("alpha"), "normal");
        assert_eq!(auto_pick(&here, &lanes).as_deref(), Some("alpha"));
        // Off the pool (or unassigned): a fresh pick.
        let off = lane_card(5, "open", Some("main"), "normal");
        assert_eq!(auto_pick(&off, &lanes).as_deref(), Some("bravo"));
        let free = lane_card(5, "open", None, "normal");
        assert_eq!(auto_pick(&free, &lanes).as_deref(), Some("bravo"));
        assert_eq!(auto_pick(&free, &[]), None);
    }

    #[test]
    fn auto_pick_resumes_a_ready_card_on_the_worktree_it_left() {
        let lanes = vec![pool("alpha", true, 0, None), pool("bravo", false, 3, None)];
        let mut back = lane_card(5, "ready", None, "normal");
        back.task.last_worktree = Some("bravo".to_string());
        // Busy and queued, but it is where the work is.
        assert_eq!(auto_pick(&back, &lanes).as_deref(), Some("bravo"));
        back.task.last_worktree = Some("charlie".to_string());
        assert_eq!(auto_pick(&back, &lanes).as_deref(), Some("alpha"));
    }
}
