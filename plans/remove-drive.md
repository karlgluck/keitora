# Remove drive

## Goal

Delete the drive feature: one worktree's agent steering another worktree's session. That covers
the `keitora drive` family of commands, the permission gate, the request rows the app serves, the
session swap, the drive badge and banner, and the turn and reply tracking that exists only to
serve them.

Coordination between agents will be rebuilt later on the rex terminal server's command line, as
its own design (`plans/rex-backend.md` on the rex branch, section B3). This change is independent
of rex and lands on `main` first, because it shrinks the session seams the rex work has to carry.

Nothing replaces drive in this change. After it, an agent in one worktree has two ways to reach
another: `keitora task dispatch`, which stays, and nothing else.

## Scope

In:

- Every drive command, the gate's brokering, the app's serving of drive requests, the swap.
- Drive's UI: rail badge, "N driven" header, lane chip, pane banner, menu entries, demos.
- Turn tracking for driven lanes, transcript reading for replies, reply capture at turn end.
- The five drive tables in each project's `tasks.db`.
- The health checks that only drive can trigger.
- Documentation of all of the above.

Out:

- `keitora task dispatch` and everything it shares with drive (the send lock, the idle check, the
  "foreground is the agent" check, the dispatch holds, the lane pump).
- Session transfer and handoff.
- The session hooks' state reporting, including the `--stdin` and `--failed` forms of
  `session idle`. Those keep being installed and accepted: they record the session id and tell a
  finished turn from a failed one, which the status engine uses.
- Lane view derivation in `keitora-live/src/flows/turns.rs`, which feeds `status.db` and health.
- Things that share a word with drive and nothing else: the recovery and migration drivers, the
  harness's scripted UI runs (`tools/keitora-harness/src/drive.rs`, `drive/`), the perf gate
  (`tools/keitora-perf/src/gate.rs`), the live-server safety gate
  (`keitora-live/src/server/gate.rs`), `flows/guard.rs`.

## What changes for the user

- These commands are gone: `drive`, `release`, `drives`, `send`, `wait`, `read`, `prompts`,
  `answer`, `reset`, `swap`, `wake`.
- `keitora status` loses "driven by" and the "turns" block; its JSON loses `driven_by` and
  `detail.turns`. `task watch` session rows lose `driven_by`, `brokered`, `escalated_reason`.
- A lane's "brokered" dot state is gone. A lane waiting on a permission prompt is always plain
  "waiting" and raises attention, the taskbar badge, toasts and notifications like any other.
- The lane menu loses Drive, Take over, Pause, Resume and Release. The pane overlay area loses the
  drive banner; the top padding that the banner used to replace is always applied.
- Health no longer reports `completion_without_stop` or `turn_start_not_observed`.
  `pipeline_stalled` goes too if the implementation confirms only drive requests feed it (one
  research pass says so, one guessed otherwise).

## Design

### The cut, by crate

Line counts include tests and are approximate. The total is about 20,000 lines.

| Crate | Delete whole | Trim |
|---|---|---|
| `keitora-cli` | `drive.rs`, `drive_tests.rs`, `gate_tests.rs`, `registry.rs`, `stop_capture.rs` (about 8,000) | `main.rs`, `status.rs`, `gate.rs` (becomes the stub below), their tests |
| `keitora-tasks` | `drive.rs`, `drive_store.rs`, `drive_store_tests.rs`, `transcript.rs`, `transcript_agy.rs`, `tests/transcript_fixtures.rs`, `tests/fixtures/transcripts/` (about 6,000) | `lib.rs`, `local_store.rs`, `model.rs`, `status_store.rs`, `sqlite_backend.rs`, `rules.rs`, `hook_event.rs`, `existing.rs` |
| `keitora-core` | `drive/`, `status/turns.rs`, `status/transcripts.rs`, `status/transcripts_tests.rs` (about 3,200) | `status/{model,derive,publisher,pending}.rs`, `activity/mod.rs` (about 350), `health/`, `hooks/{claude,codex,fill,facts}.rs`, `projects/sessions.rs`, `run/layout.rs` |
| `keitora-live` | `flows/drive.rs`, `drive_live.rs`, `drive_serve.rs`, `drive_swap.rs`, `tests/home_drive.rs` (about 2,300) | `flows/turns.rs` (about half), `real/mod.rs` (the serve worker), `real/exec.rs`, `real/surface/sessions.rs`, `poll.rs`, `status.rs`, `health.rs`, `tasks.rs`, `sessions/{mod,pane_io,overlay}.rs`; about 3,700 lines of tests |
| `keitora-surfaces` | `drive.rs` | `types.rs`, `world.rs`, `event.rs`, `rules.rs`, `surface/sessions.rs`, `contract/` (eight contract cases) |
| `keitora-demo` | none | `mock/mod.rs` (about 270), `mock/surface/sessions.rs`, `scenario.rs`, `world_scenario.rs`, both fixtures, tests |
| `keitora-app` | `rail/drive_badge.rs` (1,300) | `rail/{attention,groups,menus,titles,layout,group_view,mod}.rs`, `store.rs`, `board/lane_state.rs`, `group.rs`, `focus/pane_overlays*`, `pane_overlay_store.rs`, `demo.rs`, `ids.rs`, `theme/mod.rs`, `model.rs`, `rail_controller.rs` |
| `tools/` | none | `keitora-test-home/src/{seed,home}.rs`, `keitora-harness/src/cli.rs` (demo name list), `keitora-perf` (`read_drives` phase and its baselines), `keitora-fake-agents/tests/hooks.rs` |

### Shared code that must move before its file is deleted

- `keitora-cli/src/drive.rs` holds what `task dispatch` uses to diagnose a timeout
  (`REQUEST_POLL`, `presence_at`, `diagnose_dispatch_timeout` and their types) and the CLI's
  common error and output types (`ExitError`, `store_err`, `exit_code`, `Output`). They move to
  their own modules.
- `keitora-cli/src/gate.rs` holds `read_bounded`, which the session command also uses.
- `keitora-tasks/src/drive_store.rs` holds `stale_sql` (used by `local_store.rs`) and
  `data_version`. `keitora-tasks/src/drive.rs` holds `truncate_bytes`.
- `keitora-live/src/tasks_tests.rs` has helpers named for drive (`drive_rig` and friends) that
  the kept view-publishing tests use. They are renamed, not deleted.
- Several kept tests in the app use the drive banner as their sample overlay
  (`focus/tests/pane_overlays.rs`, the `overlay:stack` demo). They get another overlay.

### The gate

Agent hook files in existing worktrees call `keitora session gate --provider <agent>` on every
permission request. Those files are rewritten only when the app next fills hooks for that
worktree, so the command has to keep working.

- Decision: `session gate` stays as a small stub that never brokers.
  - It always exits 0 and prints nothing, which every agent reads as "no decision" and shows its
    own dialog.
  - For Codex it records the lane as waiting, as the gate does today when nothing brokers. This is
    the only source of Codex's waiting state.
  - For Claude it records nothing. Claude's waiting state comes from its notification hook.
- Decision: hook fill stops installing gate entries and removes stale ones.
  - Claude: the `PermissionRequest` and `PreToolUse` gate entries are removed. Fill today leaves
    alone any event it no longer wants, so this needs an explicit removal step for entries
    carrying Keitora's marker.
  - Codex: the `PermissionRequest` entry becomes a plain `session waiting` report. Fill today
    keeps a live entry of ours as it is, so the old gate entry must be recognised and replaced.
  - `HOOK_VERSION` is bumped.
- The rex branch adds a status report to the gate (blocked, with permission or question). When
  that branch is rebased over this change, the Codex report moves to the `session waiting` path
  and the Claude one is already covered by the notification hook.

### Reply capture

At the end of a turn the Stop hook reads the agent's last reply from its transcript and stores it
in `session_replies`. Only `keitora read` and the drive serve path read it back.

- Decision: remove the capture, the table and the transcript readers in `keitora-tasks` and
  `keitora-core/src/status`. The hook flags that triggered capture stay, because they also carry
  the session id and the failed-turn signal.
- Why not keep it for a future replacement: the readers are about 3,000 lines that would have no
  caller and no test of their use. They stay in history. The transfer feature's own transcript
  reader (`keitora-core/src/transfer/transcript.rs`) is separate and stays.
- Open: say so if a rex-based replacement should read replies from transcripts, not the screen.
  Then the readers stay and only the storage goes.

### The database

- `tasks.db` has no version number. Its schema is created additively on every read-write open,
  and a read-only open (`existing.rs`) refuses a file whose tables, columns and indexes differ
  from the expected set.
- Decision: the schema step drops the five drive tables (`drives`, `drive_prompts`,
  `drive_requests`, `drive_turns`, `session_replies`) with `DROP TABLE IF EXISTS`, and the
  expected set no longer lists them. Their rows are discarded: bindings, queued prompts and
  captured replies have no meaning once the feature is gone.
- Mixed versions. If an older build opens the same project afterwards it recreates the tables
  empty, and a newer build's read-only open refuses the file until its next read-write open drops
  them again. This is the same behaviour as any schema change here; it matters only while two
  builds share one home.
- `status.db` keeps its `brokered` and `escalated_reason` columns, written as their defaults. Its
  version number is not bumped, so no file is recreated.
- A leftover `drive-claims.txt` in the data folder is harmless and is not cleaned up.

### What is left of turn tracking

`flows/turns.rs` loses the driven-lane half (delivery tracking, transcript lookups, the store
writes) and keeps deriving each lane's view for `status.db` and health. The type is renamed to
say what it still does.

### Session seams

- `PaneIo::agent_prompt` has drive as its only caller. It goes from the trait, the host, the fake,
  the server's handler and the server's command allowlist.
- `SessionHost::launch_agent` and the `require_agent` parameter go.
- `PaneIo::paste_chunk` and `herdr_paste.rs` have no production caller once drive is gone. They
  go in this change if the server allowlist edit is already being made; otherwise in the rex work.

## Stages

Each stage leaves the workspace building and the tests green. The order is consumers first.

1. **App, demo and the surface contract.** Drive's UI, demos and fixtures; the four trait
   methods, two events and the view types in `keitora-surfaces`; their implementations in
   `keitora-live` and `keitora-demo` reduced to nothing.
2. **The live side.** The four drive flow files, the serve worker, the poll's drive step, the
   turn-tracking half, the seam methods.
3. **Commands, gate and hooks.** The drive commands, the gate stub, hook fill's removal and
   replacement of gate entries, `keitora status` output.
4. **Core and the store.** `keitora-core/src/drive`, turns, transcripts, the activity cache, the
   health checks, the `keitora-tasks` drive store, the table drop.
5. **Documentation and baselines.** README ("Driving other worktrees" and the rows that mention
   brokering), `docs/architecture.md`, `packaging/README.md`, a note in `docs/build-plan.md`, a
   release note, the perf suite's `read_drives` phase and baselines.

## Verification

- `cargo test --workspace`, `cargo clippy --workspace --all-targets`, `yarn test` after each
  stage.
- New tests: the gate stub (no output, exit 0, Codex records waiting); hook fill removing a stale
  Claude gate entry and replacing a stale Codex one; a `tasks.db` holding the drive tables opens
  read-write, loses them, and then passes the read-only check.
- On a Test home: launch Claude Code and Codex in worktrees whose hook files still carry the old
  gate entries, trigger a permission prompt in each, and confirm the agent's own dialog shows and
  the lane reads as waiting. Then confirm the hook files were rewritten.
- `task dispatch` end to end on the Test home, including its timeout diagnosis.

## Risks

- **A stale hook with no stub.** If `session gate` ever stops parsing, Claude's hook swallows the
  error and Codex's falls back to `session waiting`, so both degrade safely. The stub is still
  kept so the behaviour is deliberate and tested.
- **Dispatch regressions.** Dispatch and drive share the send lock, the idle check and the holds.
  The cut removes only drive's callers; dispatch's tests and an end-to-end run cover it.
- **The perf suite.** A declared startup phase missing from a report counts as a broken run, so
  the phase list and the baselines change in the same commit as the code that emits the phase.
- **Size.** About 20,000 lines across 280 files. A mistake is most likely in a shared file where
  drive is one arm of several, not in the whole-file deletions.

## Open questions

1. Reply capture: remove with the rest (proposed), or keep the transcript readers for a later
   replacement?
2. `paste_chunk` and `herdr_paste.rs`: remove here, or leave for the rex work?
3. Release note wording, and whether the removal needs a version bump of its own.
