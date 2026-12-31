# Workflow roles and open questions on the rail

Status: proposal, approved to build.

Job it serves: a project outside Keitora runs the staged agent workflow with a concierge and
several coordinators on one machine. Today the owner cannot see from Keitora which session is
which role, or that questions wait for `/judge`.

## What Keitora shows

- Each worktree's **workflow role**: concierge, coordinator, lane (with its coordinator), or none.
- On the concierge's row, a **badge** with the number of open question batches across every
  coordinator Keitora knows, in the urgent colour when any batch is blocking. Hover: per
  coordinator count, what waits, the nearest deadline. Each coordinator row shows its own count.
- Clicking the badge focuses the concierge session. Keitora never types `/judge`: only the
  person answers (staying-on-course, rules 7 and 10).

## How each fact is read (read-only; the workflow owns every file)

| Fact | Rule | Source |
|---|---|---|
| Concierge | branch `concierge/*` and `concierge.md` at the worktree root | branch reader, one file check |
| Coordinator | ledger `execution.mode == "coordinated"`; an older ledger without `execution` counts when `coordinator.session` or `coordinator.record` is non-empty | `WORKFLOW_STATE.json` (existing reader) |
| Lane and its coordinator | the worktree's branch equals some coordinator ledger's `lanes.<name>.branch` (also gives that lane's `stage` and `status`) | coordinator ledgers |
| Open batch | `questions/<id>.md` with no `<id>.answers.md` beside it, under the ledger's `task_workspace`; for the concierge, `state/questions/*.md` | directory listing, header lines only |
| Blocking / deadline | header lines `Waits: blocking…` and `Deadline: <yyyy-mm-dd hh:mm>…` | first ~20 lines of the batch file |

Reads ride the existing activity tick and are cached by directory and file mtime, so an
unchanged folder is not re-read. A malformed file counts as open and not blocking. Nothing is
stored: deleting Keitora's caches loses nothing (rule 8).

## Limits

- Only coordinators whose checkouts are registered in Keitora are counted. The concierge
  worktree is a separate clone and is registered as its own project.
- One machine only: files are read from disk.

## Not in this change

- A timeline panel of coordinators and lanes. A first version can show actual work (ledger
  `workers`, `planned`, machine locks). Planned timing needs the workflow to write a schedule
  file on the concierge branch (for example `state/schedule.json`: coordinator, lane, stage or
  dispatch, start time or "after X", expected duration; holds; quiet hours). That format is the
  workflow's to define; Keitora would only draw it.
- Writing answers files from the app.
