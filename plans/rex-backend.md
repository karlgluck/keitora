# Rex as Keitora's terminal backend

Branch `llm/<user>/keitora/rex-backend`.

Reading convention: **Decision** lines are binding. **Verified** lines were checked against a
running rex server (1.0.1, API revision 31, Windows). **Open** lines are still to be decided, and
each says who decides. Code and commit messages never carry task numbers, stage names or plan
paths (`AGENTS.md`). Line counts are `wc -l` over `*.rs`, tests included, for the tree this was
written against.

## Goal

Run Keitora's sessions in a [rex](https://www.superlogical.com/rex/docs/what-is-rex) server
instead of the keitora-herdr fork, so that:

- agents get rex's command line for reading, typing into and waiting on any terminal;
- sessions can live on other machines, reached over SSH or Tailscale;
- Keitora stays the top-level interface and keeps the workflow layer (lanes per worktree, the task
  board, dispatch, diff, status), while the code that exists only to ship, supervise and recover a
  terminal server goes away.

**Done when** a lane's session is created, shown, typed into, restarted and recovered through rex
with no herdr process, and the herdr-only code named in the inventory below is deleted.

## Why now

- The fork Keitora depends on (`scripts/herdr-fork.json` pins it) is no longer maintained by its
  author. Keitora cannot run on a stock herdr (`crates/keitora-live/src/host.rs:431`), so the fork
  is a hard dependency.
- rex's Windows client is an alpha by invitation; its server and command line are released.

## What was verified

A throwaway client and the rex command line established the following.

| Fact | Consequence |
|---|---|
| A third-party client can open the control WebSocket (`/api/control`) and a per-terminal data WebSocket (`/api/data`) on the local named pipe. | Keitora can be a rex client. |
| The server documents its own wire protocol at `GET /llms.txt` and `GET /api/help`. The API is revisioned; the server translates for older clients. | The protocol is a stated interface, though only the running server publishes it. |
| The pipe must be opened with the identification impersonation level, or every request is refused with 403. | One option on the open call. |
| Live output is plain VT bytes, about 1 ms behind input. rex's own messages (`resize`, `theme`, `child_exited`) are tagged APC sequences. | `keitora-term`'s model can consume it. |
| Each stream starts with a binary Ghostty snapshot. It ends at the first `resize` message. `terminal.format` returns the screen as VT. | The snapshot is skipped and the model is seeded from `format` (see the stage doc for the race this leaves). |
| `terminal.resize` applies at once when the block has no owner. | No ownership dance for the common case. |
| `terminal.process` reports the foreground process, its path, arguments and cwd. | Replaces herdr `pane process-info`. |
| A terminal is created with `command`, `cwd`, `env`, `path_prepend`, `size`, `initial_input` and an exit policy. | Agents are started directly, not by typing a shell line into a pane. |
| `terminal.program_status` holds what programs report with OSC 7501: `idle`, `working`, `done`, `blocked` (kind `permission`, `question` or `auth`), `error`, plus `progress` 0-100, `title`, `msg`, and nested records. Changes arrive as events. | Maps onto Keitora's idle / busy / waiting and its build progress. |
| `terminal.program_resume_records` lists how rex would restart each program after a server restart, from OSC 7577 reports or from rex's own trust rules (one is named `claude`). | rex resumes agents itself. |
| A child process whose output is captured can report status by writing the OSC 7501 sequence to the console (`CONOUT$` on Windows). rex attributes the record to the terminal's foreground program and drops it when that program exits. | Keitora's hooks can report lane state through rex without the agents adopting the protocol. |
| `rex skill status` on this machine: skill and hook not installed for Claude Code; Codex has no hook support. `rex skill show` teaches an agent the command line; it does not report status. | Agent status still needs a reporter. |

Not verified: whether Claude Code, Codex or Antigravity emit OSC 7501 or OSC 7577 themselves;
the same console write from a hook on macOS or Linux (`/dev/tty`); the data stream's RESUME path;
scrollback paging; anything over SSH or Tailscale; rex's licence, which was not found.

## Architecture

**Decision: Keitora becomes a rex client; rex is installed and updated by the user.** Keitora
stops bundling, patching, starting and upgrading a terminal server.

**Decision: three seams carry the change.** They exist today and are where herdr is called from.

| Seam | Where | rex side |
|---|---|---|
| `StreamPort` / `Link` | `crates/keitora-term/src/stream/port.rs` | `RexPort` in a new crate `keitora-rex` (stage `010-rex-client.md`). |
| `SessionHost` | `crates/keitora-live/src/sessions/host.rs:119` | `RexHost`: `session.create` with a shell flavour, `block.close`, `session.list`, `terminal.process`. |
| `PaneIo` | `crates/keitora-live/src/sessions/pane_io.rs:96` | `terminal.write`, `block.event` (paste, key), `terminal.format`. |

**Decision: both backends build until rex is proven.** `RexHost` is a second implementation behind
the seams; a setting picks the backend per home. herdr is deleted only after rex has carried real
work, in its own change.

**Decision: `RexHost` implements the seams as they are; neutral types come with herdr's
deletion.** With drive gone the seams are small enough to implement directly. `HostPane.pane_id`
carries rex's `"<session_id> <block_id>"`; `agents()` builds `herdr_agents::AgentInfo` from
`terminal.process` and `terminal.program_status`, whose states match herdr's; `rules()` supplies
only the shell and the typed launch line. Renaming those types is cheaper once one backend is
left.

**Decision: how `RexHost` behaves.**
- It connects to the user's running rex server and never starts, stops or configures it.
- One rex session per pane, one terminal block in it, labelled
  `keitora/<home tag>/<worktree folder>`. The label prefix is the ownership test, so two Keitora
  homes on one machine never see each other's sessions, and the label is what an agent uses to
  address a lane with rex's command line.
- Stopping the host destroys Keitora's sessions and nothing else.
- A setting picks the backend per home; herdr is the default until rex has carried real work.

## Stages

1. **The rex client crate and stream port** (`plans/rex-backend/010-rex-client.md`). Additive.
2. **`RexHost`.** Create, close, list, process facts, typed input, screen read; the backend
   setting; the app's boot wiring; lane status read from `program_status` on the existing poll.
3. **A check that rex is present and reachable,** replacing the herdr dependency rows under the
   rex backend.
4. **Status from rex events.** Lane state fed from `program_status` events instead of the poll.
5. **Recovery on rex.** Keitora's recovery machine re-pointed at rex, with rex's own resume off.
6. **Delete herdr.** Everything the inventory marks "retire with herdr", and neutral names for
   the seam types.
7. **Remote hosts.** A design of its own: see "What rex does not solve".

Drive's removal (`plans/remove-drive.md`) is done and this branch sits on it.

Status: stages 1 to 4 are built. With `KEITORA_TERMINAL=rex` the app runs a home's sessions on
rex, shows rex where it showed herdr, and follows lane status from rex's events. Verified with the
harness's session smoke on a Test home and with the real Claude Code and Codex through the session
host. Stage 5 needs no code of its own so far: recovery runs through the host seam, and what is
left is to test it (a resumed conversation on rex, and a rex server restart). Stages 6 and 7 are
not started; stage 6 waits until rex has carried real work.

## Inventory: what rerouting through rex retires

Three groups: what goes because herdr goes, what can go if a decision is made, and what stays.
Sizes are whole directories unless a file is named, so they overstate what a careful removal
deletes where a directory mixes concerns; the notes say where.

### A. Retire with herdr (no product decision needed)

| Part | Where | Lines | Why it goes |
|---|---|---|---|
| Server lifecycle: start, adopt, prove ownership, stop, stock-herdr collision gate, isolation | `keitora-live/src/server/` | 23,900 | rex runs as the user's own service. Keep the agent path and argument vetting and the one-session-per-worktree guard (in `agent.rs` and the launch path). |
| Dependency management for herdr: find, version-gate, download, install, upgrade, its dialog and settings copy | `keitora-core/src/deps/`; `keitora-app/src/{deps_ctl,deps_intents}.rs`, `dialog/deps_upgrade.rs`, `settings/deps*.rs`; `keitora-live/src/deps_net.rs` | about 12,000 | rex updates through its installer. The doctor rows for git and the agent CLIs stay. |
| Bundling and building the fork | `keitora-core/src/herdr_{bundle,build}.rs`, `scripts/herdr-fork*`, the herdr parts of `tools/keitora-bundle`, the installer's herdr block, the release workflow's sidecar jobs, `keitora-updater`'s herdr directory and stop step | about 1,300 plus tooling | Nothing is bundled. |
| The herdr stream transport | `keitora-term/src/stream/pipe*`, `wire/codec.rs`, `herdr_paste.rs` | about 2,500 of 5,970 | Replaced by `RexPort`. `byte_stream.rs`, the model and the renderer stay. |
| herdr's agent list parser | `keitora-core/src/herdr_agents.rs` | 250 | herdr-specific. |
| Migration from the old app and herdr re-homing | `keitora-live/src/migrate/`, `first_run/herdr.rs`, `sessions/{moved,hold}.rs` | about 6,000 | Nothing to re-home. The UI preference import is unrelated and can go separately. |
| Isolated-server test tooling | `tools/keitora-harness/src/isolated/`, `patched.rs`, the fake herdr in `tools/keitora-fake-agents` | about 4,800 | Tests run against a fake rex host instead. |

Rough total: 45,000 to 55,000 lines of about 419,000.

### B. Retire if rex is trusted to do it (each needs a decision)

**B1. Crash recovery and resume.** `keitora-core/src/recovery/` (7,500) plus about 2,100 of
banners and pane states. Today Keitora turns herdr's own restore off and resumes conversations
itself, with backoff, a crash-loop breaker, a memory headroom gate and staggered resume. rex
restores sessions and re-runs programs from its resume records.
- **Decision (user): Keitora resumes.** rex's own resume stays off for Keitora's sessions, as
  herdr's is today, so that only one of the two resumes a conversation. The recovery machine stays
  and is re-pointed at rex; what goes is only the herdr-specific server restart.
- Open: how to keep rex from resuming a program itself (its `claude` trust rule applies without
  any report from the program). **Not verified.**

**B2. The status engine.** `keitora-core/src/status/` (4,800), `keitora-live/src/flows/turns.rs`,
`keitora-tasks/src/status_store.rs` (1,400). There are two state pipelines today: the rail reads
hook rows from `tasks.db`, found by a 2.5 s poll; a second engine derives state from herdr's agent
list for the command line and drive.
- With rex, one source is enough: `program_status`, delivered as events.
- **Decision (user): Keitora's hooks report.** Each hook writes an OSC 7501 report to the console
  after recording its event. It is in Keitora's control and does not wait on the agents adopting
  the protocol. **Verified** on Windows: a captured child of the foreground program reports by
  writing to `CONOUT$`; rex attributes the record to the foreground program and drops it when
  that program exits. Pairs are joined with `:`; `title` and `msg` are base64.
- What stays either way: the hooks that capture session ids and last replies, and the board rules
  that consume state.
- A side benefit: build progress (`keitora-core/src/activity/progress/`, tailing the Unreal build
  log) could be reported as `progress` by a wrapper, which also makes it work on a remote machine.

**B3. Drive.** One worktree's agent steering another's: `keitora-cli/src/{drive,gate}.rs`,
`keitora-live/src/flows/drive*.rs`, `keitora-core/src/drive/`, `keitora-tasks/src/drive*.rs`,
`status/turns.rs`, `status/transcripts.rs`. About 17,000 lines with tests.

Drive is four things, and rex replaces only the first:

| Piece | rex equivalent |
|---|---|
| Typing a prompt into another session and reading its reply | `rex send`, `rex capture`. Fully covered. |
| Knowing the turn finished, and delivering the reply exactly once | Partly: a `done` or `idle` status says the turn ended; the reply text would be read off the screen, not from the transcript. |
| Answering the driven agent's permission prompts and questions from the driver | None. rex reports `blocked` with kind `permission`; it does not broker an answer. A driver could type the answer with `rex send`. |
| Who may drive whom, take over, pause, release | None. |

- **Decision (user): drop drive.** Coordination between agents is rebuilt on rex's command line
  later, as its own design. The removal is its own change off `main`, independent of rex.
- What a replacement must not forget. The permission gate (`keitora-cli/src/gate.rs`) is the one
  piece with no screen-level equivalent: it is a hook that hands the driven agent's permission
  request to the driver as data and returns the decision to the agent before any dialog is drawn.
  With rex alone a driver can still answer, by reading the screen and pressing a key, but that
  depends on each agent's dialog layout. The gate does not depend on herdr and can be lifted into
  whatever replaces drive.
- Already-installed hooks call `keitora session gate`. The removal must leave that entry point
  answering "no decision" so a stale hook falls through to the agent's own dialog, and the hook
  fill must take the gate entries out.
- Note: there is no general agent-to-agent messaging in Keitora today. Drive and dispatch are the
  only cross-worktree paths, and both go through rows in `tasks.db` that the app serves on its
  poll. rex's command line is the first general one.

**B4. The command line's app round trip.** `drive send`, `drive read` and `task dispatch` write a
request row that the running app serves. With rex reachable from any process, the command line can
act directly and the request rows, their claim and sweep code go. The idle check, the
foreground-is-the-agent check and the lock shared with dispatch must move with it.

### C. Retire now, independent of rex

| Part | Where | Note |
|---|---|---|
| Chunked paste sender | `keitora-term/src/stream/herdr_paste.rs`, `PaneIo::paste_chunk`, its allowlist arm | No production caller sends with it; `drive_serve.rs:202` uses it only to validate text. Keep a length and control-character check. |
| Per-launch Claude settings file | `launch_hooks_settings`, `CLAUDE_LAUNCH_SETTINGS` in `keitora-core/src/hooks/claude.rs` | No production caller found. Confirm nothing outside the repo relies on it. |
| Stock-herdr install guidance | README "Install herdr"; `HomeDepsHost::restart` and `refresh_integration` are no-ops | Describes a setup the app no longer runs on. |

### D. Stays

Tasks and the board; the dispatch queue, pool, gates and holds (only the final "type and press
Enter" is transport); transfers between Claude and Codex (11,250 lines; one typed line touches the
terminal); diff; agent CLI update checks; the paste, file-drop and clipboard-image handling;
`keitora-term`'s model, selection, links and history search; the app.

## What rex does not solve

Putting sessions on another machine breaks assumptions well beyond the terminal:

- Hooks write to a local `tasks.db` and embed a local path to the `keitora` command line.
- Diff, worktree discovery and branch reading run local `git` on local files.
- Resume and transfers read the agents' transcripts from the local home directory.
- Pasted images and dropped files are pasted as local paths.
- Build progress tails a local log.

Status can travel with the terminal (B2). The rest needs a `keitora` helper on each host or remote
execution through rex. That is stage 7 and wants its own proposal.

## Risks

- **A closed, moving dependency.** No licence was found and there is no public client library.
  The seams keep rex behind Keitora's own interfaces, and the API is revisioned.
- **The seed race.** Output printed between the snapshot and the `format` reply is applied twice
  on attach, which was seen to leave a wrong screen. The link re-seeds once the stream is quiet
  (stage doc). A stream position in `format`, or a VT snapshot, would remove the race; both are
  requests for rex's authors.
- **Trust model.** rex trusts a caller by how it connects; fuller authentication is planned by its
  authors. Never use an anonymous listener.
- **Two resumers.** rex has no per-terminal switch for its own resume. In a live check with the
  real Claude Code and Codex, `program_resume_records` stayed empty for both, at their start-up
  dialogs, at the prompt and after a finished turn, so rex recorded nothing to resume. What rex
  does after its server restarts is still untested.
- **Two reporters.** Claude Code and Codex report their own status to rex (both showed `blocked`
  at their folder-trust dialogs before any Keitora hook had run), under the same app names
  Keitora's hooks use. The two agree so far; a disagreement would show as a flickering lane
  state.
- **Typing speed.** Codex takes an Enter that follows typed text too closely as part of a paste.
  The host holds an Enter until 300 ms after the last typed text; a large or multi-line prompt
  may need more and is untested.

## Decisions and open questions

Decided by the user:
1. Drive is dropped (B3). Removal is its own change off `main`.
2. Lane status comes from Keitora's hooks reporting to rex (B2).
3. Keitora resumes sessions after a restart; rex's own resume stays off (B1).

4. `RexHost` implements the seams as they are (above).

Open:
5. Whether to take over the upstream repository or fork and rename, since releases and updates
   point at the original author's.
