# Architecture

How Keitora is put together today: the crates, the seam the views talk through, how a run is
told where its data lives, and how releases reach installed copies. The words in **bold** are
defined in [GLOSSARY.md](../GLOSSARY.md); the decisions behind them are in [adr/](adr/).

## 1. What Keitora is

Keitora is a desktop workspace for running coding agents across many git worktrees. Each agent
lives in a **Session**: a terminal on the user's **rex server**, which outlives the app. The app is one native window drawn with GPUI: the **Rail**, the board, and the
selected lane's terminal, which Keitora renders itself from the Pane's **Byte stream**.

## 2. Crate map

```
crates/
  keitora-app/          the app: lib (`boot`, `config`, and the `harness` facade in a perf or
                        screenshot build) + the thin `keitora-app` bin; window, views, store,
                        view logic, assets
  keitora-surfaces/     the Surface traits, the Keitora handle and its events, the wire types,
                        the seam rules; the contract suites and World behind `contract`
  keitora-live/         every Surface over a home: sessions, the rex session host, flows,
                        poll, status, the first-run migration
  keitora-demo/         the Demo world (`Demo`): in memory, loaded from JSON scenarios
  keitora-terminal/     the pane source seam, pane status, prompt chrome, themes, file drops
                        (no process spawning)
  keitora-term/         the terminal model, the byte-stream client and its port seam, keys, paste,
                        selection, links (tagged term-vX.Y.Z)
  keitora-rex/          the rex terminal server client: a stream port over its local socket
                        and a blocking control client (keitora-live's rex host uses both)
  keitora-probe-counters/
                        the perf counters, histograms, stamps and Tracy zones (a std-only leaf)
  keitora-core/         domain logic with no UI: registry, worktrees, sessions, status,
                        transfer, diff, deps, agent updates; `run` (Run settings and the
                        tool discovery they drive)
  keitora-tasks/        the task store, registry and config resolution under the path roots
                        it is given, `rules`; reads no environment
  keitora-cli/          the `keitora` CLI (its bin package is `keitora`)
  keitora-updater/      the self-updater (GitHub's latest release, Tauri-compatible signatures)
tools/
  keitora-bundle/       the installer and packager, plus the frozen Tauri-updater oracle
                        (`tests/tauri_updater.rs`)
  keitora-harness/      the `keitora-harness` bin (demo, screenshot, perf, smoke runs over the
                        keitora-app lib) and the perf fork (its own sessions on a rex server)
  keitora-probe/        the perf measurement core: key injector, typing state machine,
                        scrubbed results writer
  keitora-perf/         the perf regression gate and `baselines.json`
  keitora-test-home/    lib + bin: seed a Test home, install Fake agents, the rails, the Run
                        settings of a run on it
  keitora-fake-agents/  the Fake agent CLIs (claude, codex, agy, npm), one bin
vendor/                 GPUI and its component crates, vendored (built through [patch.crates-io])
patches/                the patch sets the vendored copies carry, and apply.ps1
packaging/              icons, the NSIS installer script, packaging/README.md
```

Dependency direction (only `[dependencies]`; dev-dependencies may reach further):

- `keitora-app` → `keitora-surfaces` for everything its views call. It also links
  `keitora-demo` and `keitora-live`, but only `boot` names them: it builds one world, takes its
  `Keitora` handle and hands that to the views.
- `keitora-live` → `keitora-core`, `keitora-tasks`, `keitora-terminal`, `keitora-term`,
  `keitora-rex`, `keitora-surfaces`.
- `keitora-demo` → `keitora-surfaces`, `keitora-tasks`, `keitora-core`.
- `keitora-surfaces` → `keitora-terminal`, `keitora-term`, `keitora-tasks`. The terminal crate
  never depends on the surfaces.
- `keitora-terminal` → `keitora-term`. `keitora-term` → `keitora-probe-counters` only.
- `keitora-rex` → `keitora-term` only.
- `keitora-core` → `keitora-tasks`. Neither knows anything of the UI.
- `keitora-cli` → `keitora-tasks` only, so the CLI and the app agree on task rules.
- The tools sit on top: the harness on the app lib, the test home on core, tasks and surfaces
  (never on `keitora-live`, so live's own tests can use it).

GPUI is a dependency, not a crate of ours: `vendor/` holds the copies, `patches/` the changes
they carry, and the workspace `Cargo.toml` points `[patch.crates-io]` at them (ADR 0003).

## 3. The Surface seam and the Keitora handle

Views never call Keitora's backend directly. They go through **Surfaces**, one trait per thing
acted on, in `crates/keitora-surfaces/src/surface/` (the updater's lives in `updates.rs`):

| Surface | What it covers |
|---|---|
| `Sessions` | lanes and their panes, launch/restart/terminate, transfer, the server's state and recovery |
| `Tasks` | the board: tasks, claims, dispatch |
| `Projects` | the registry: projects, worktrees, the active project, order |
| `Diff` | a worktree's diff and its Diff base |
| `Settings` | the settings drawer, deps install and upgrade |
| `AgentUpdates` | the agent CLIs' versions and update panes |
| `Updates` | the app's own updater |
| `Hosts` | the other machines rex lists: their state, adding and removing one, a lane on one |
| `Perf` | the perf overlay's samples (one lease per watcher) |

The **Keitora handle** (`keitora_surfaces::Keitora`, `keitora.rs`) bundles one world's Surfaces
as `Arc<dyn …>` fields plus its single event stream. It is cheap to clone. A view takes only the
Surfaces it uses: a dialog that adds a project holds an `Arc<dyn Projects>`; a view that follows
events (the board, the banners, the perf overlay) takes the handle or the parts plus an event
receiver.

Two worlds implement every Surface:

- `keitora_live::Live`: every Surface on one executor (`real/exec.rs`, the Diff Surface a struct over it), acting on
  the home the Run settings name. `Live::open` builds it; `.keitora(updates)` gives the handle.
- `keitora_demo::Demo`, the **Demo world**: in-memory state and scripted timing, for the demo
  run, screenshots, perf baselines and UI tests. `Demo::keitora()` gives the handle.

Rules live once. Store refusals (claim, assign, release, done, worktree names) are in
`keitora_tasks::rules`, which the task store and the Demo both call; seam refusals and the
dispatch gate are in `keitora_surfaces::rules`. The Demo holds no rule of its own.

The **Contract suite** (`keitora-surfaces/src/contract/`, feature `contract`) has one module and
one macro per Surface. The Demo runs every case; `keitora-live` runs them over a Test home (its
lib tests and `tests/live_canary.rs`), including the `launches` cases, over `FakeHost` on every OS;
the release updater runs the updates cases.

### The app model

The app's shared state lives in one GPUI entity, the **App model** (`crates/keitora-app/src/model.rs`).
It owns the Keitora handle, the plain store inside it (`RailStore`, `store.rs`: projects and their
lanes, the selection, attention, health, deps, the daemon), what the user is viewing (Board,
Focus or Grid) and whether the window is focused. It holds no rules: refusals stay in the rule
modules above.

Views subscribe to the model and read it; they never keep a copy. It emits four events:

| Event | When |
|---|---|
| `Changed { changes, slices }` | after a fold that changed something: the groups whose props changed, and which slices of the store did (focus, board, health, deps, daemon, recovery, badge) |
| `Attention(news)` | worktrees newly need input; each item says whether it is suppressed (on screen in a focused window) |
| `LaneSelected { key }` | a lane was selected in project `key` |
| `OpenDiff { key, worktree }` | a lane's diff should open |

Views never call a Surface; they dispatch an **Intent**. A controller runs it through a Surface and a
plain function folds the answer, which is where the behaviour is tested:

| Intents | Controller | Fold |
|---|---|---|
| `RailIntent` (projects, worktrees, lanes) | `rail_controller.rs` | into the model |
| `TaskCall` (board inspector, task form) | `board/controller.rs` | `board/task_calls.rs` |
| `SettingsIntent` (the settings form) | `settings/controller.rs` | `settings/intents.rs` |
| `DepsIntent` (the dependency rows, re-check, copy details) | `deps_ctl.rs` | `deps_intents.rs` |

A few views still call a Surface themselves, because their calls are effects or reads that never fold
into the model: the transfer phase machine (`pane_overlay_store.rs`), the diff view (`diff/`, a watch
lease and its reads), the agent update and agent settings flows (`dialog/agent_update.rs`,
`settings/agents.rs`), and the add-project, create-worktree and worktree-picker dialogs.

## 4. Run settings

`keitora_core::run::RunSettings` is everything a run is told when it starts: the Keitora home,
the registry's config folder, the data folder, the sessions' record folder, where the rex
server listens (`KEITORA_REX_ENDPOINT`), the user's profile with Claude's config folder and Codex's home, how agent CLIs are found, where pane env
comes from (`PaneEnv`), how long the server lives (`ServerLife`) and a few knobs. A Demo run has
no homes at all.

- They are resolved once, in `main` (`run::resolve`), from flags (`--home ROOT` or one flag per
  path), then the environment, then the OS folders. Nothing below `main` reads the environment:
  the root `clippy.toml` bans `std::env::var` and the `dirs` folders outside the crates that are
  their own process, and `crates/keitora-live/clippy.toml` bans the helpers that still resolve
  from the process (`keitora_tasks::resolve` walks up from the working directory) and the
  registry writers outside the registry funnel.
- Project resolution in `keitora-tasks` takes its folders as a value, `PathRoots` (the Keitora
  home, the config home and the user's profile): the app's come from `Homes::path_roots`, the
  CLI's from its own environment (`keitora-cli`'s `roots`). A file-less project's
  `~/.keitora/<name>` lands in the run's Keitora home. `keitora-tasks` reads no environment
  outside its test-support guard, and a source-scan test says so.
- Tools are found through `RunSettings::tool_env` (`keitora_core::run::ToolEnv`): the agent
  CLIs, the `keitora` CLI on `PATH` and, on unix, the login shell's `PATH`, asked once per run.
  `keitora-tasks` starts `git` and `gh` with the `PATH` its host set once
  (`set_unix_spawn_path`), never one it looked up.
- An uninstalled build (`cargo run`, the harness) must be given its homes. Defaulting to the
  user's real ones is refused (`RunError::NeedsHome`). Only the installed app uses the real home
  by default.
- In a test build, a home that is or holds one of the user's real homes is refused
  (`RunError::RealHome`), and `keitora-tasks` keeps its compile-time live-path guard, which also
  refuses `PathRoots` outside the temp dir. Tests can not reach the user's registry by accident.

There is no sandbox mode and no capability tier: isolating a run means passing different Run
settings (ADR 0004).

## 5. Test homes and Fake agents

A **Test home** is a throwaway Keitora home under one root:

```
<root>/home     Keitora home (status.db, hook log)
<root>/config   the registry's config folder
<root>/data     the data folder (state files, transfers)
<root>/user     the user profile the agents see
<root>/bin      the Fake agents, the only agent CLIs a run on it discovers
<root>/herdr    the sessions' records (`resume.db`, the session flags); the name is kept
<root>/tmp      scratch space
```

`tools/keitora-test-home` seeds it from a `World` (placeholder git projects with their own
registry), installs the **Fake agents** (`tools/keitora-fake-agents`) into `bin`, and builds the
command line and environment of a run on it: `--home <root>`, plus the agent CLIs' env
(`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, the profile) set on the process it starts. Its rails refuse a
root that overlaps the user's real homes; they run in test code only.

`scripts/test-home.ps1` is the hand-held way in: it builds or resets the Test home and, with
`-Launch app` or `-Launch harness`, starts that exe on it and prints its PID. Fake agents go
through the same launch path as real ones. Only test code knows a home is a Test home. A Fake
agent's hooks write through `LocalStore::record_hook_event`, the same operation the CLI's
`keitora session` uses, so its session rows match a real agent's.

## 6. The rex server and Sessions

A home runs its Sessions on the user's own rex server, the only terminal server Keitora runs
on (`KEITORA_TERMINAL` may say `rex` or nothing; `herdr` is a start-up error).
`keitora_live::rex_host` is the session host: it connects to the server that already runs (the
address `rex server status` prints, or `KEITORA_REX_ENDPOINT`) and never starts, stops or
reconfigures it. Keitora bundles, installs and updates no terminal server: the Settings
"Dependencies" rows (`keitora_core::deps::doctor`, with the rex row from
`keitora_live::rex_deps`) only say what was found, and a missing server's row says how to start
it.

Each Pane is one rex session with one shell terminal, labelled
`keitora/<home tag>/<worktree folder>`; the tag is made at random once and kept in the home's
data folder (`home-id`), so two homes never see each other's sessions, on this machine or on a
host they share, and only sessions with the home's label prefix are ever typed into, read or
ended. Sessions an earlier version labelled by the data folder's path are still the home's on
this machine's server. An empty `home-id` (a write that never finished) is filled; one that
holds something else is left alone and the path's tag stands in, and sessions under a tag the
home can no longer show is its own are nobody's and are never touched. This machine's own
server is reached through the user's own socket and is not held to an identity: its `host_id`
is asked each time and kept nowhere, so a reinstall that changes it changes nothing.
A lane's agent and status are read from the terminal: what runs in its
foreground, and the status its program last reported, which is what Keitora's hooks write.
Stopping the "server" ends the home's sessions and leaves rex running.

A **Session** is linked to its Pane by id; the sessions module
(`keitora-live/src/sessions/`) launches, restarts and terminates them, and keeps which
conversation a lane resumes in `resume.db` in the home's session folder (rex's own resume is
off: Keitora resumes its lanes). After a restart of the app the panes are still there: the
server kept them, and the next run takes them back. When the server itself goes away, the
recovery machine (`sessions/recovery.rs`) waits for it to answer again and resumes the lanes
on a pool of `resume_concurrency` threads, active project first; a user launch is admitted
while they resume, and a per-lane claim keeps the two off the same lane. A rex server that itself starts again brings its sessions back as empty shells with no
agent in them: the home notes which run of the server it last saw (`rex-server` in its data
folder), ends the sessions another run restored and resumes its lanes in new panes. That also
happens under a running app: the watch on the connection asks which run answers, and tells the
sessions a server that started again went away, so recovery resumes each lane once (after its
memory check, about a minute). On another machine nothing is started again: those lanes end,
saying the host's server restarted. One limit there: a host kept in a file from before the run
was noted has none to compare on its first look, so a restart before that look is not seen. An
empty shell at a prompt is also what a lane whose agent left by itself looks like, and that
shell is the user's to keep, so it is not guessed at; the run is noted from that look on.

A home under a `--home` root never asks `rex` for the machine's server: its sessions go only
to the server its launch names in `KEITORA_REX_ENDPOINT`, so a test never reaches the user's
own. The tests' server is `keitora_rex::fake::FakeRex` (the `test-support` feature): rex's two
WebSockets served in the test's process, each terminal a small scripted shell that runs real
programs on pipes. The same host tests run on it and, ignored, on a real server
(`keitora-live/tests/rex_flow`).

**Other machines.** A host is a rex server on another machine, reached over TLS
(`https://host`, certificate verified against the system's roots with nothing to turn that
off) or, for the local end of a forward the user set up, plain `http://` on this machine's
loopback (`keitora_rex::Endpoint`). That second form has no supported use yet: rex offers a
plain TCP listener only with anonymous access (`--allow-anonymous`), which Keitora never
suggests, so only the tests' own servers answer it. Rex keeps the host list; a home keeps which hosts it uses
and the `host_id` each named when the user added it, with its lanes there, in
`remote-hosts.json` (`keitora_live::remote`). Every connection asks the server who it is
before anything else, and one that names another id is asked nothing more until the user
accepts the change. A remote lane is a terminal only: a folder on the host, in the host's own
form, and an agent started there by name. The host's terminal is asked whether the folder is
there (`list_dir`), since the server opens a terminal in its own default folder without a word
when it is not: a missing folder closes that terminal and refuses the lane. Whatever needs the host's disk (worktrees, git, the
diff, hooks, the task store, a resume, a pasted image) is refused on it by name. A host is
asked one small question on every look and has a few seconds to answer it (`PROBE_WAIT`). One
that goes silent is reconnecting, and unreachable once the time a dropped connection takes
to come back has passed (`RECONNECT_GRACE`); one whose machine refuses the connection is
unreachable at once. Its lanes keep the status they last had: only a host that answers can
say a lane ended, and a lane that ends after another machine was accepted at its host's
address says that. `RemoteHosts` is what an interface calls
(list, add, remove, accept a changed identity, open and close a lane); `HostRouter` puts this
machine's host and the others behind the session seams, a pane's address naming its host.
Nothing here turns on Tailscale, pairs a device or opens a listener: the user does that with
`rex`.

The app reaches them through the `Hosts` Surface (`keitora_surfaces::hosts`): list the hosts
rex lists with each one's state, add one, remove one, accept a changed identity, open a lane.
The settings drawer's Hosts section calls it, and adds a host or accepts an identity only
after a confirm that says what it means. In the rail a used host is a group of its own, keyed
`@<label>`, whose "worktrees" are its lanes; a lane's name is its folder's last part and a few
digits of its id. `keitora_live::remote::surface` puts that group over the home's Surfaces:
calls for an `@` key are answered from `RemoteHosts` or refused with the one line
`remote::unavailable` gives (worktrees, git, the diff, hooks, the task store, resuming and
pasted files all need the host's disk), and every other call goes to the home unchanged. The
home's session engine keeps its own rex host; `HostRouter` is only the pane source's stream
port, so a remote lane's pane opens, streams and takes typing like any other, addressed
`<host id>|<block>`. A thread polls the used hosts every two seconds, off the UI thread, and
tells the app when a lane or a host's state changes. A host that stops answering keeps its
group and its lanes, shown stale with the status and time they were last seen.

All of this has been run only against a test server on the same machine (two fake rex servers
in one process, the "remote" one on the loopback over TLS): `tests/remote_lane_fake.rs` and
`tests/remote_surface_fake.rs` in `keitora-live`. It has not been run against another machine.

What differs between systems (folder rules, the pane shell, the run line, how an agent's path
is vetted) is a `PlatformRules` set (`sessions/rules/platform/`), and the sessions take theirs
from their host (`SessionHost::rules`) rather than from the build. The test host, `FakeHost`,
plays the build's own family (Windows rules on Windows, Unix rules elsewhere), and
`FakeHost::with_rules` makes its sessions judge by another set, so the FakeHost session, flow
and task tests and the `launches` contract cases run on Linux CI. Anything that needs a real
server stays an ignored test, run by hand. A home with no session host has no sessions and so
no live flows: a flow there is refused by name.

The terminal is drawn by the app: `keitora-term` reads the Pane's Byte stream and Snapshot
and keeps the terminal model the views render; `keitora-terminal` is the pane crate on top of it
(ADR 0001).

## 7. The harness

`keitora-harness` (`tools/keitora-harness`) is every run that is not the shipping app, over the
`keitora-app` lib:

- `demo` (also the run with no command): the app over the Demo world, persisting nothing;
- `screenshot`: render offscreen to a PNG (feature `screenshot`);
- `perf startup|live|drag|board|diff|typing`: measure a scripted run (feature `perf`);
- `smoke` and `session-smoke`: drive lanes and account for every pane (feature `perf`;
  `session-smoke` runs on the home `--home` names).

The shipping `keitora-app` has none of these subcommands and neither feature. The perf gate is
`tools/keitora-perf`: `pwsh scripts/perf.ps1` builds the harness with `perf`, reruns every
baseline and fails on a regression against `tools/keitora-perf/baselines.json`.

## 8. Release and updates

There is one identity: app id `com.keitora.dispatch`, named "Keitora", installed per user in
`%LOCALAPPDATA%\Keitora` as `keitora-app.exe`, the same exe name the Tauri app had, so pins and
the uninstall key carry over.

- `yarn release` bumps `crates/keitora-app/Cargo.toml`, commits, tags `v<version>` and pushes.
- The tag runs `.github/workflows/release.yml` on Windows and on Mac (Apple silicon). It bundles with
  `keitora-bundle` and signs (`windows-release`, `macos-release`; the Mac app is also notarized).
  It publishes five files: `Keitora_<v>_x64-setup.exe` and its `.sig`, `Keitora_<v>_aarch64.dmg`,
  and `Keitora.app.tar.gz` and its `.sig`. It publishes only when both platforms built.
- Runs that aren't a tag build both platforms unsigned (`windows-build`, `macos-build`) and
  publish nothing.
- The updater (`keitora-updater`) reads GitHub's latest `v*` release of `rudoi/keitora`
  (`LATEST_RELEASE_URL`) and verifies against the committed updater key.
- Installed Tauri copies find and install the same release. That is proved by the frozen oracle
  in `tools/keitora-bundle/tests/tauri_updater.rs` (ADR 0002).
- Linux CI compiles and runs the unit tests; there is no Linux release.

`pwsh scripts/bundle.ps1` builds the installer locally (into `target/keitora-bundle/<version>/`);
[packaging/README.md](../packaging/README.md) has the details.

A bundle carries a marker file, `installed-build` (beside the exe on Windows, in
`Contents/Resources` in the Mac app). A release build with the marker is the **installed build**
(`keitora_core::run::installed_build`), the only one that defaults to the real homes; any other
build refuses to start until it is given a home. The updater refuses a Mac update without the
marker. No bundle ships a terminal server. The Windows installer deals with an install from before
Keitora ran on rex: it asks that install's app to stop its own terminal server
(`--stop-managed-server`, which the current app accepts and ignores) and removes its `herdr`
folder before it replaces any file.

## 9. Decisions

- [0001](adr/0001-keitora-renders-pane-output-over-its-own-herdr-build.md): Keitora renders Pane
  output itself, over its own herdr build (superseded in part: the rendering stays, the server is
  now rex).
- [0002](adr/0002-gpui-preview-identity-and-update-channel.md): identity and update channel
  (amended: one identity, the cutover path is the release path).
- [0003](adr/0003-vendored-patch-sets-for-upstream-deps.md): upstream changes as vendored patch
  sets (amended: paths).
- [0004](adr/0004-isolation-is-run-settings.md): isolation is Run settings; no sandbox mode.
- [0005](adr/0005-gpui-backend-seam-and-slices.md): one backend seam, extracted in slices
  (superseded by the Surfaces above).

## 10. Where to start

- **Add a Surface method.** Add it to the trait in `crates/keitora-surfaces/src/surface/`, a
  contract case in `src/contract/`, then implement it in `crates/keitora-live/src/real/surface/` and
  `crates/keitora-demo/src/mock/surface/`. If it refuses anything, put the rule in
  `keitora_surfaces::rules` (or `keitora_tasks::rules` for the store) and call it from both.
- **Add a view.** Put it under `crates/keitora-app/src/`, subscribe it to the App model, and add
  an Intent for anything that calls a Surface, with its fold tested as plain code. Test the view over
  `Demo::keitora()`. Screenshot it with `keitora-harness screenshot`.
- **Add a Test home scenario.** Extend the `World` the Test home is seeded from
  (`crates/keitora-surfaces/src/world.rs`) or seed more in a test, and run the live side through
  `TestHome::temp`. Check it by hand with `pwsh scripts/test-home.ps1 -Reset -Launch app`.
