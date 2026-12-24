# Keitora

A desktop app for running several Claude Code sessions at once, one per git worktree, from a
single window.

![Keitora with a Claude Code session open, and each project's worktrees, tasks and status in the sidebar](docs/images/focus.png)

If you keep a few worktrees of a repo and a Claude Code session in each, you probably also keep a
pile of terminal tabs and a rough idea in your head of which session is doing what. Keitora puts
those sessions in one window next to a shared task list. You can see which ones are busy, which are
waiting on you, and which are free for the next task.

## What you get

- **Every session in one place.** Each worktree gets its own terminal running `claude`, `codex`
  or `agy` (Antigravity). Look at one at a time in Focus view, or at all of them in Grid view.
- **Status at a glance.** The sidebar shows each worktree as idle, busy, waiting for you, or
  offline, along with its branch, the task it's on, and progress for long builds. Keitora gets
  these states from the agents' hooks (Claude Code and Codex hooks, and Antigravity's global
  hook), which it installs for you.
- **A task board shared by every worktree.** Create tasks, claim them, and mark them done from the
  app or from the `keitora` command line. Both read and write the same task list, so a claim made
  in one worktree shows up everywhere straight away.
- **A diff view per worktree.** See what a worktree has changed relative to `main` (or any base you
  choose), with syntax highlighting.
- **Sessions that outlive the window.** Terminals run in a [herdr](https://herdr.dev) server, so
  closing Keitora doesn't end them. If that server goes down, Keitora brings your sessions back and
  resumes their conversations.
- **More than one project.** Each repo you add becomes a group in the sidebar, and you can switch
  between them without losing anything.

## Setup

Keitora is released for Windows and for Macs with Apple silicon. The Windows installer and the Mac
DMG are on the [Releases page](https://github.com/rudoi/keitora/releases). The Mac DMG is signed and
notarized by Apple. You can also build from source; that means installing a couple of tools and
building the app once.

### 1. Install Claude Code

Follow Anthropic's [Claude Code setup guide](https://code.claude.com/docs/en/setup), then check
that `claude` starts from a new terminal. Keitora runs `claude` in each worktree, so it needs to
work on its own first. Codex and Antigravity are optional; install them too if you want to use
them in some worktrees. Install the Antigravity CLI (`agy`) with its official installer from
<https://antigravity.google/product/antigravity-cli/>. A fresh `agy` install is noticed without
restarting Keitora.

### 2. Install herdr

> On this development line Keitora runs its sessions on a [rex](https://www.superlogical.com/rex/docs/what-is-rex)
> server instead: install rex and start it yourself (`rex server start`); Keitora connects to it
> and never starts or stops it. This section applies when you run them on herdr, with
> `KEITORA_TERMINAL=herdr` in Keitora's environment.

[herdr](https://herdr.dev) is the terminal server Keitora runs every session in. It's what keeps
your sessions alive when Keitora's window is closed. The
[herdr install guide](https://herdr.dev/docs/install/) covers every option (Homebrew, mise, Nix,
manual downloads). The quickest routes are:

```sh
# macOS
curl -fsSL https://herdr.dev/install.sh | sh
```

```powershell
# Windows (PowerShell)
powershell -ExecutionPolicy Bypass -c "irm https://herdr.dev/install.ps1 | iex"
```

Open a new terminal and run `herdr --version` to check it's on your `PATH`. You don't need to start
herdr yourself: Keitora starts its server when it opens.

You can also let Keitora do it. When herdr is missing or too old, Keitora offers to install or
upgrade it from the first-run screen, the sidebar card, and **Settings > Dependencies**. That works
on Windows (x86_64) and macOS (Apple Silicon and Intel); elsewhere Keitora shows the commands to run
yourself. Keitora needs herdr 0.9.5 or newer (protocol 22). A herdr that came from a package manager
is left alone: Keitora shows that manager's upgrade command and offers to install its own copy
instead.

### 3. Install the build tools

You need:

- **Rust**, stable, installed with [rustup](https://rustup.rs).
- **Node.js** (current LTS) and **Yarn** 1.x (`npm install -g yarn`), only for the release scripts
  and the commit hook.
- **git**.
- On **macOS**, the Xcode Command Line Tools (`xcode-select --install`) to compile it.
- On **Windows**, the Microsoft C++ Build Tools ("Desktop development with C++"), PowerShell 7
  (`pwsh`) and Git for Windows.

### 4. Build and install Keitora

```sh
git clone https://github.com/rudoi/keitora.git
cd keitora
python scripts/herdr-fork-build.py     # builds keitora-herdr (see packaging/README.md)
pwsh scripts/bundle.ps1 -SidecarDir target\keitora-herdr\<build id>\sidecar
```

On Windows, a bundle without keitora-herdr is refused. `-NoSidecar` skips it for development only:
that installer has no terminal server and leaves an installed one alone.

The first build compiles a lot of Rust and can take several minutes. When it finishes:

- **Windows:** run the installer in `target/keitora-bundle/<version>/` (or the one you
  downloaded). It isn't code-signed, so SmartScreen may warn you; choose **More info**, then
  **Run anyway**. [packaging/README.md](packaging/README.md) covers signing and bundling the
  keitora-herdr build.
- **macOS:** download the DMG from the Releases page (or open the one the build made in
  `target/keitora-bundle/<version>/`) and drag Keitora to Applications. Intel Macs are not
  supported.

### 5. Add your first project

1. Open Keitora and click **+** next to *Projects*, then choose your repo's folder.
2. Pick which of its git worktrees to track. You can create more from the sidebar later; new ones
   go in `~/.keitora/<project>` unless you choose another folder in **Settings**.
3. Click a worktree to open its Claude Code session (or its Codex / Antigravity equivalent), and add tasks with **New** on the board.

Keitora saves a project's settings in a `keitora.toml` at the repo root and installs the hooks
for each agent that report each session's status. Antigravity's hook lives in the global
`~/.gemini/config/hooks.json` and only acts inside Keitora panes. If the `keitora` command isn't on your `PATH`, Keitora
offers to add it to `~/.local/bin`. Make sure that folder is on your `PATH`; on Windows it usually
isn't by default.

### If something isn't working

- **The sidebar says herdr wasn't found.** The card lists everywhere Keitora looked. Either fix your
  `PATH` or point Keitora at the binary with `herdr_bin` under `[pty]` in `keitora.toml`, then
  press **Restart** on that card.
- **A session shows offline and never starts.** Check that the worktree's agent (`claude`, `codex` or `agy`) runs in a terminal opened in
  that worktree. If it does, look in Keitora's log at `~/.keitora/logs/keitora.log`.
- **Something looks off and you don't know why.** Open **Settings → Health**, or run
  `keitora status` in the project (see [Health](#health)). The app checks its own plumbing as it
  runs and says what it found.

## The `keitora` command

The command-line tool works with the same task list as the app, so you, or Claude, can manage tasks
from inside any worktree:

```sh
keitora task list                   # open and in-progress tasks
keitora task new "Fix pause menu"   # add a task
keitora task claim <id>             # take a task for this worktree
keitora task review <id> --pr <url> # hand finished work over for review
keitora task update <id> --pr <url> # set or change the task's PR
keitora task ready <id> --pending merge  # pause it in Ready until its next step is done
keitora task done <id>              # mark it done after review, and see what it unblocked
```

With the app running, a script can also dispatch and monitor work without the board:

```sh
keitora task dispatch <id> --worktree alpha --wait 30  # put it on alpha's lane; sent once alpha is free
keitora task dispatch <id> --wait 30                   # let the app pick a lane from the dispatch pool
keitora task reopen <id>                               # bring a backlog task back (alias: unbacklog)
keitora task watch --json                              # stream session and dispatch changes
```

`task dispatch` asks the app to dispatch the task the same way a drop on the board does: the task
is assigned to the worktree's lane at once, and sent to its session when the lane is free (the
agent is idle, has no active task, and nothing sent to it is still unclaimed) and the task is at the
front of the lane. Until then it is pending there, and the app sends it by itself later (dispatch
never starts an agent). Without `--worktree` the app picks a lane from the dispatch pool: an idle
one first (the least recently dispatched), else the one with the shortest queue. A worktree's
menu in the app takes it in or out of the pool; every worktree starts in it. A
backlog task is never dispatched. The app picks up requests for any project in its registry,
active or not (see [When a request isn't picked up](#when-a-request-isnt-picked-up)). Add
`--until-claimed` to keep waiting, within `--wait`, until the agent in that worktree has claimed
the task.

An agent finishes by pushing its branch, opening a PR and running `task review` with the PR's URL
(the current branch is recorded too): the task keeps its worktree's lane on the board, showing its
branch and PR, until a human marks it done in the Inspector or with `task done`.
`task reopen` brings a done task back to open. Inside an agent session
`task done` refuses without `--force`, so a habit or an old prompt can't skip the review.

A task whose work in its worktree is paused on a next step goes to **Ready**: drag its card from
the worktree onto the Ready column, use **Move to Ready** in the card menu, or run `task ready`.
Ready remembers the worktree the task came from, and dispatching the task again sends it back there
when that worktree is in the dispatch pool. A Ready task's **pending** field says what it waits on:
Planning, Implementation, Merge, CI Playtest, Editor Playtest, Quiet Machine or Unblocking (pick it
under **Waiting on** in the Ready card's menu, or `task update <id> --pending <value>`). While it waits on Merge or CI Playtest and has
a PR, the card shows the PR's merge state (Tests Failing, Tests Running, Ready to Merge, Conflicted,
Queued, Merged) or the build from its latest `[ci]` push (Building, Build Available), read with `gh`
when the board refreshes (at most every 30 seconds) and every minute while it shows. A CI Playtest whose PR reaches the merge queue moves on to Merge by
itself. Once a Ready card's PR is merged (whatever it waits on), **Mark Done** takes Dispatch's place:
it confirms the merge with `gh`, marks the task done, and parks the worktree the task came from on
its parking branch at the latest base branch, as `/park` does, but only when that worktree is still
on the PR's branch, is clean, and holds nothing past the PR's head; otherwise the toast says why it
was left alone. The GitHub task backend stores `pending` but can't move tasks to Ready yet.

The dispatch pool, pending cards that send themselves, one-click Dispatch, the review hand-off
and Ready are this fork's dispatch workflow. Turn it off in Settings (`[fork] dispatch_workflow =
false` in the user config) to dispatch the way upstream Keitora does: a card is sent only to an idle
session and otherwise stays queued until you dispatch it again, `task dispatch` needs `--worktree`,
and agents finish with `task done`.

If `keitora` isn't on your `PATH`, the app offers to install it for you.

### When a request isn't picked up

`task dispatch` files a request in the project's task DB for the running app, which serves it when
the DB is written and on its regular poll.

When a `--wait` runs out first, the CLI withdraws the request and says which case applies, also as
`diagnosis.code` in `--json`:

| `code` | Meaning |
|---|---|
| `no_status` | No app status to read: no Keitora app picked the request up. |
| `app_stale` | No app is updating its status (it quit, or never ran): start Keitora. |
| `project_unknown` | The app runs but hasn't reported the project (an older app, or the project was just registered). |
| `window_unreported` | The app runs but its window hasn't reported its open projects yet. |
| `project_not_open` | The app runs but the project isn't open in its window: open it. |
| `watcher_not_running` / `watcher_silent` | The app's watcher for the project is down or saw no write; it restarts on its own. |
| `not_examined` | The app runs but hasn't looked at the request yet. |

The app also publishes each project's pickup state (open in the window, watcher state, last pass,
pending count) in its status DB, which is where these causes come from.

## Health

Keitora checks its own plumbing as it runs: whether each session's hooks report, whether the project's
task DB is being watched, whether the link to herdr is up. What it finds shows in three places:

- **The sidebar.** A small `!` badge next to a worktree (or a project) with a problem: amber for a
  warning, red for an error. Hover it for the message; click a worktree's badge to open the Health
  section.
- **Settings → Health.** Every finding, grouped by project and worktree, with when it was first and
  last seen, how often it came back, and what Keitora did about it (`fixed by: ...`). Findings
  that cleared in the last day are kept under **recently cleared**. **Copy as JSON** copies the
  same list `keitora status --json` prints, for a bug report.
- **`keitora status`** in a terminal (below).

Informational findings show only in Settings and `keitora status`. A finding clears by itself once
the cause is gone. Some are fixed automatically: missing hooks are reinstalled, the Antigravity hook
entry is re-asserted, a stale managed `keitora` on `PATH` is
refreshed. Keitora never edits Codex's own configuration.

| Finding | What it means | What to do |
|---|---|---|
| `hooks_vs_herdr` | herdr sees an agent, but its hooks haven't reported since it started. Keitora goes by herdr. | Check the worktree's hook setup (see `hooks_missing`); restart the agent. |
| `hooks_missing` | The worktree's hooks aren't in place, or its last Codex launch ran without the hook-trust bypass. The worktree's session state may go unreported. | Keitora reinstalls them; restart the agent to pick them up. |
| `agent_start_refused` | herdr couldn't start the agent, e.g. while Claude asks whether to trust a new folder. | Open the pane and answer the prompt. |
| `codex_project_untrusted` | Codex's config doesn't trust this project, so a Codex started by hand may skip its hooks. | Trust the project in Codex. |
| `agy_plumbing` | Antigravity's hook entry is missing or broken, or the app runs from a location that offers no CLI. | Keitora re-asserts the entry; move the app if it is translocated. |
| `worktree_identity` | The worktree's folder name differs from its configured name, so `keitora` run there names itself after the folder. | Rename the folder or the worktree. |
| `watcher_restarted` / `watcher_silent` | A project's task-DB watcher died, hung, or missed a request and was restarted. | Nothing, unless it keeps happening. |
| `herdr_link` | Keitora has had no answer from herdr for a while; session states are stale. | Check the herdr card in the sidebar. |
| `herdr_unknown` | herdr reports an agent's status as unknown; Keitora keeps the last known state. | Usually clears by itself. |
| `status_writer` | Another Keitora instance owns the status file; this one is read-only. | Quit the other instance. |
| `version_skew` | The `keitora` on `PATH` isn't the one shipped with the app. | Reinstall the CLI from the app, or update your copy. |
| `unconfigured_sessions` | Hooks report from worktrees the project doesn't configure. | Add the worktrees, or ignore. |

### `keitora status`

```sh
keitora status           # the app, the project's pipeline, every worktree, every finding
keitora status bravo     # one worktree: its findings in full
keitora status --json    # the same as JSON
```

`keitora status` reads what the running app publishes (its status file) and the project's task
DB. It never talks to herdr and never changes anything. With the app running it shows the app's
version and herdr link, whether the project is open and its watcher alive, each worktree's state
as the app sees it (herdr's view, and the hook row when they disagree), and the findings. Without a
running app it says so and shows the hook rows only (`"source": "legacy"` in `--json`).

It exits 0 whenever it printed something, 1 when it can't work out the project, and 4 for an
unknown worktree.

**How the app decides a session's state.** The sidebar and `keitora status` read the same
answer: herdr's agent list says whether an agent runs and whether it is idle; the agent's hooks
add what herdr can't see (that it waits on a permission prompt). A hook row from an earlier
session, or a hook that never ran, doesn't make a running agent look offline.

## Configuration

A minimal `keitora.toml`:

```toml
[project]
name = "my-game"
worktrees_dir = "../my-game-worktrees"

[tasks]
db_path = "../my-game-worktrees/shared/tasks.db"
worktrees = ["alpha", "bravo", "charlie"]

[dispatch]
# typed into a worktree's session when you hand it a task. Without steps, Keitora sends
# a prompt that has the agent push a branch, open a PR and end with
# `./keitora task review <id> --pr <url>`; custom steps should too
# (e.g. "... then run ./keitora task review {task_id} --pr <url> and stop").
# Placeholders: {task_number} {task_id} {task_title} {task_description} {branch} {worktree}
steps = ["/clear", "/workflow {task_number}"]
```

`keitora config init` creates one for you. Tasks can also live on a GitHub Projects board instead
of the local database; see [docs/github-backend.md](docs/github-backend.md).

### A worktree's agent command

A worktree can start its agent with extra arguments. Keitora still adds its own autonomy and
resume flags, so you only give the extras:

```sh
# every session of this worktree starts with these
keitora config agent-command -- claude --model opus
# only the next session starts with these; then the worktree's own command is back
keitora config agent-command --project D:/repos/proj --next -- claude --channels plugin:name@marketplace
# show both, or clear one
keitora config agent-command --project proj --worktree alpha
keitora config agent-command --next --clear
```

`--project` takes a registered name or a folder (a worktree's folder picks that worktree);
without it, the current folder decides. The command applies when the worktree's agent next starts:
a restart, a wake, or the app starting it. Arguments are limited to letters, digits and
`- _ . : @ / =`, and the flags Keitora sets itself (`--resume`, `--continue`,
`--dangerously-…`) are refused.

## Contributing

Bug reports and pull requests are welcome. [CONTRIBUTING.md](CONTRIBUTING.md) explains how to run
a development build safely next to your installed copy, plus linting, tests and how releases are
built. [docs/build-plan.md](docs/build-plan.md) covers the design in more depth.

## License

[MIT](LICENSE) © 2026 Andrew Rudoi
