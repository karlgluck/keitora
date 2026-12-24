# Remove herdr

## Goal

Make rex the only terminal backend and delete everything that exists to bundle, start, own, stop,
update and talk to Keitora's own herdr build.

After this change Keitora is a client of the rex server the user runs. It ships no terminal
server, patches none, and starts none. The session seams stay as they are
(`SessionHost`, `PaneIo`, `StreamPort`); what goes is one of their two implementations and the
machinery around it.

This is stage 6 of `plans/rex-backend.md`. Its inventory (section A) is the starting point; the
map below is re-derived from the code as it stands on `llm/karl/keitora/rex-only`, after drive's
removal and the rex host.

## Scope

In:

- The herdr server module in `keitora-live` and the host built on it.
- Finding, version-gating, downloading, installing and upgrading herdr, and every screen for it.
- Bundling: the fork's build script and pin, the sidecar jobs in the release workflows, the
  bundle tool's sidecar handling, the installer's herdr block, the updater's herdr directory.
- The herdr byte-stream transport in `keitora-term`.
- The move from the old desktop app's terminal server, and herdr re-homing on first run.
- The harness's private server, the fake herdr, and the tests that run against either.
- The backend setting: with one backend there is nothing to choose.

Out:

- The session seams, recovery, the status engine, hooks, dispatch, transfer, the terminal model
  and renderer. They run on rex today through the same seams.
- The agent launch rules that came to live in the server module but are not about herdr: vetting
  an agent's path and arguments, the typed launch line per shell, the resume-id limit, the
  one-session-per-worktree guard. They move, they do not go.
- The dependency rows for git, the agent CLIs and rex.
- The import of the old app's UI preferences on first run (`first_run/` other than `herdr.rs`).
- Remote hosts. That is stage 7.
- Stored names that contain "herdr" (see Naming). Nothing stored is renamed here.

## What changes for the user

- Keitora needs rex installed and running. There is no bundled terminal server and no
  "install herdr" step; the installer gets smaller.
- If rex is not running, each pane says so and how to start it, and the rex row in Settings shows
  "not running". Nothing else in the app is blocked.
- The first start after the upgrade finds no sessions: the old server's sessions are not carried
  over. Keitora's recovery starts each lane's agent again on rex and resumes its conversation, as
  it does after any server loss.
- These go: the herdr rows, the upgrade and replace dialogs, "Restart to finish", the "herdr
  path" setting, "Restart daemon" and "Stop daemon", the update banner about restarting
  terminals, the `--herdr-bin`, `--herdr-patched-bin`, `--herdr-home` and
  `--stop-managed-server` flags.
- `KEITORA_TERMINAL` is no longer needed. See Naming for what it still accepts.
- macOS and Linux: see Platforms. Those users lose the only backend that has ever run there
  unless rex is verified on them first.

## Design

### The cut, by crate

Line counts are `wc -l` on the current tree, tests included, and approximate where a file is
trimmed. The total is about 52,000 to 56,000 lines of Rust, plus the build script, the workflow
jobs and the installer block.

| Where | Delete whole | Trim |
|---|---|---|
| `keitora-live/src/server/` (23,700) | `lifecycle.rs` and its tests (10,300), `herdr.rs` (1,350), `scratch.rs`, `scratch_source.rs` and tests (2,350), `isolation/` (1,950), `mac/` (2,300), `gate.rs` and tests (1,090), `owned.rs`, `launch_record.rs`, `start_record.rs`, `installed.rs`, `paths.rs`, `job.rs`, `live_fakes.rs`, `live_shell.rs`, `settings.rs` | `agent.rs` (970), `platform/` (780), `ops.rs`, `winproc.rs`: see "What moves" |
| `keitora-live`, rest | `host.rs`, `host_tests.rs` (1,130), `migrate/` (4,850), `first_run/herdr.rs`, `sessions/{moved,hold}.rs` and tests (1,080), `deps_net.rs`, `home_dispatch_gated.rs`, `tests/{home_dispatch,live_canary,mac_home_shell,mac_move}.rs` and `tests/common/` (700) | `lib.rs`, `settings.rs` (herdr discovery, the stripped-variable rule), `real/mod.rs`, `flows/guard.rs` (`herdr::lookup`), `sessions/{mod,pane_io,host,launcher,fake}.rs` (imports), `rex_host.rs` (imports) |
| `keitora-core` | `herdr_bundle.rs`, `herdr_build.rs` (560); in `deps/` (7,500): `tier1.rs`, `tier2.rs`, `service.rs`, `service_host_tests.rs`, `manifest.rs`, `floor.rs`, `upgrade.rs`, `releases.rs`, `manual.rs`, `preflight.rs`, `host_fakes.rs` (about 6,500) | `deps/mod.rs`, `deps/doctor.rs` (keep the git and agent CLI rows), `herdr_agents.rs` (renamed, see Naming), `run/{mod,resolve,server}.rs` (the backend setting, `--herdr-home`), `health/` (wording), `Cargo.toml` (the download and unpack dependencies) |
| `keitora-app` | `managed_stop.rs` (460), `deps_intents.rs` and tests, `dialog/deps_upgrade.rs` (500), `shell/migrate.rs` and tests (400), `terminal.rs` (110) | `boot.rs` (the `HomeHost` enum becomes the rex host), `focus/home_run.rs` (`HomeRun` goes, `RexRun` stays), `deps_ctl.rs` (540), `settings/deps.rs`, `settings/deps_copy.rs` (1,470, most of it herdr copy), `focus/tests/deps.rs`, `updates.rs` (the stop before an update, the staged-build compare), `cli.rs`, `config.rs`, `main.rs`, `banners/recovery.rs`, `settings/daemon.rs`, `shell/first_run.rs`, `perf_overlay/view.rs` |
| `keitora-term` | `stream/pipe.rs`, `pipe/` (1,700), `stream/wire.rs`, `wire/codec.rs` (690) | `stream/mod.rs`, `Cargo.toml` (the `herdr` feature and `bincode`, `tokio`, `windows-sys`), `README.md` |
| `keitora-terminal` | `herdr.rs` | `attach_errors.rs`, `pane_status.rs`, `source/mod.rs` (wording) |
| `keitora-surfaces`, `keitora-demo` | none | The deps surface's herdr methods and status fields (`deps_install`, `deps_set_herdr_bin`, `deps_restart_to_finish`, `herdr_installed`), `daemon_restart`, their contract cases, the mock's herdr rows and fixtures |
| `keitora-tasks` | none | `config.rs`: `CliSpec`'s `herdr_kind`, `herdr_integration`, `herdr_agent_names`, `from_herdr_agent`; `pty.herdr_bin` and `set_herdr_bin_at` (see Naming) |
| `keitora-updater` | none | `bundle.rs` and the stop step: the `herdr` directory of a bundle |
| `tools/keitora-harness` (20,100) | `src/isolated/` (4,630), `patched.rs`, `tests/separation.rs` | `cli.rs` (the `--herdr-*` flags, 85 mentions), `session_smoke.rs`, `session_start.rs`, `live_perf.rs`, `resume_perf.rs`, `drive.rs` (Scratch panes) |
| `tools/keitora-fake-agents` | `src/bin/keitora-fake-herdr.rs`, `tests/{real_server,mac_real_server,mac_server,server_env}.rs` (1,960) | `Cargo.toml`, `src/main.rs`, `src/hooks.rs` |
| `tools/keitora-bundle` (6,500) | `fingerprint.rs` | `plan.rs`, `plan/tests.rs`, `plan/installer_tests.rs`, `run.rs`, `summary.rs`, `mac.rs`: the sidecar in a bundle |
| `tools/keitora-test-home`, `tools/keitora-perf` | none | The Test home's herdr home (`rails.rs`, `home.rs`, `launch.rs`); `scale_home.rs`, `suites.rs`, `cli.rs`, `README.md` and the baselines for suites that start a server |
| `scripts/`, `packaging/`, `.github/` | `herdr-fork-build.py`, `herdr-fork.json`, `live-snapshot.ps1`; the `sidecar` and `sidecar-macos` jobs in `release.yml`; the fork build in `release-check.yml` | `test-home.ps1`, `test-home.sh`, `bundle.ps1`, `perf.ps1`, `ci-local.ps1`, `release-dry-run.ps1`, `release-version.lib.test.ts`, `packaging/nsis/installer.nsi` (the herdr block), `ci.yml` (the `keitora-term` feature job) |
| Docs | `docs/adr/0001-…-own-herdr-build.md` gets a "superseded" note, not deletion | `README.md` (install), `docs/architecture.md`, `docs/windows-backend.md`, `docs/dialogs.md`, `packaging/README.md`, `CONTRIBUTING.md`, `GLOSSARY.md`, a note in `docs/build-plan.md` |

`patches/` and `vendor/` hold only the UI toolkit and stay.

### What moves before its file is deleted

These live under `server/` and are used by the rex host, the launch path or the guards today.

- From `server/agent.rs`: `Flavor`, `vet_live_agent`, `check_live_agent_path`,
  `live_agent_forbidden`, `LiveAgents`, `CliDir`, `LIVE_AGENT_STEMS`, `live_tail_ok`, `resume_id`,
  `RESUME_ID_MAX`, `AgentShell`, `unix_run_line`, `agent_pane_path`, `pane_path_front`,
  `says_utf8`, `has_relative_part`. Users: `rex_host.rs`, `sessions/{mod,launcher,pane_io,host}.rs`,
  `flows/guard.rs`, `real/mod.rs`. They move to a module under `sessions/`.
- From `server/platform/`: the part of `PlatformRules` that is about shells and paths (`flavor`,
  `shell`, `agent_shell`, `run_line`, `is_run_line`, `same_path`, `same_image`, `is_lane`,
  `profile_vars`). The part about sockets, endpoints, the server's config and its stop deadlines
  goes. The trait shrinks and moves with the agent rules.
- From `server/lifecycle.rs`: `READ_LINES_MAX`, `SEND_TEXT_MAX`, `AGENT_MARKER`,
  `check_pane_env_against`, and the process-image read behind `RealServerOps` that
  `rex_host.rs` uses for `image_of` (with `winproc.rs` on Windows).
- From `server/herdr.rs`: `lookup` (a program on `PATH`; used by `flows/guard.rs` and
  `real/mod.rs`) and `is_stripped_var` (used by `settings.rs`).
- From `server/scratch_source.rs`: `SCRATCH_CAP`, which `keitora-app/src/focus/mod.rs` asserts its
  pane limit against. The limit becomes the app's own.
- `keitora-core/src/server.rs` (`Generation`, `DeathEvent`, `ServerStatus`) is not herdr-specific
  and stays; recovery and the status engine use it.
- The one-session-per-worktree guard is `flows/guard.rs` and stays where it is.

### Rex as the only backend

- **When rex is not installed or not running.** As today under the rex backend: the session
  host's start fails with "the rex server is not running; start it with `rex server start`", each
  pane shows that, the rex row shows "not running", and the link-down health finding names rex.
  The rail, the board, tasks, diff and settings all work. Decision (proposed): no modal and no
  blocked start.
- **First run.** The first-run flow loses its herdr step. Decision (proposed): it gains one line
  that says Keitora runs its sessions on rex, with the address of rex's install page, shown only
  when no rex answers.
- **Autostart.** `Endpoint::local()` asks `rex server status` with autostart off, so Keitora never
  starts the server. Starting it on demand would make the first run smoother, but it would make
  Keitora the thing that started a service the user owns and may have stopped on purpose, and a
  server Keitora starts inherits Keitora's environment. Decision (proposed): keep autostart off;
  offer a "Start rex" button on the rex row that runs `rex server start` when the user presses
  it. Open (user).
- **The backend setting.** `TerminalBackend` and `terminal.rs` go; the backend's display name
  becomes a constant.

### Naming

Kept as they are, because they are stored or scripted against:

- Finding ids `hooks_vs_herdr`, `herdr_link`, `herdr_unknown`; reason code `herdr_not_found`.
- `status.db`'s `herdr_status` column and the JSON keys `herdr_link` and `herdr_status` in
  `keitora status --json`.
- The `herdr_spawns` counter in perf reports (it will read 0; the baselines keep the key).
- Settings keys in the registry: `[pty.herdr.recovery]` (recovery's tuning, still read),
  `herdr_scrollback_limit_bytes` and `pty.herdr_bin` (parsed and ignored, so an existing file
  still loads; never written again).
- Leftover folders: the home's `live-herdr` data folder, the bundled `herdr` directory of an old
  install, the old server's sockets. They are not read and not deleted.

Renamed, because they are internal:

- `keitora-core/src/herdr_agents.rs` becomes an agent-list module with the same `AgentInfo` type,
  minus the herdr JSON parser. `RexHost::agents()` is its only producer.
- `CliSpec`'s `herdr_kind`, `herdr_integration`, `herdr_agent_names` and `from_herdr_agent` become
  the names an agent reports itself under.
- `DepsStatus.herdr_installed`, `deps_set_herdr_bin` and the rest of the deps surface's herdr
  methods go, not rename.

Environment:

- `KEITORA_TERMINAL`: Decision (proposed): `rex` and unset are accepted; `herdr` is a start-up
  error that says herdr was removed, so a script that still sets it fails loudly instead of
  silently running on rex.
- `KEITORA_REX_ENDPOINT` stays: a Test home launch has a sealed environment with no `rex` on
  `PATH`.
- `KEITORA_SERVER_LIFE` stays: it decides whether Keitora's sessions end with the app.

### Existing users

- **A running bundled server with live sessions.** After the upgrade nothing talks to it. Its
  agents keep running unseen and hold their conversations open, while recovery starts the same
  conversations again on rex. That is two agents on one conversation.
  - Decision (proposed): the old server is stopped once, by the old app, before its files are
    replaced. On Windows the installer already runs the installed `keitora-app
    --stop-managed-server` when the bundled build changes; it runs it unconditionally for this
    upgrade. On macOS the updater's stop step does the same before the swap. The new app then
    needs no stop code at all, and `managed_stop.rs`, `server/installed.rs` and the launch record
    go with everything else.
  - To verify first: that the installed exe is still the old one when the installer runs the
    stop, on a silent self-update as well as a manual install.
  - The alternative is to keep the stop path (`installed.rs`, `launch_record.rs`,
    `start_record.rs`, parts of `isolation/` and `herdr.rs`, about 2,500 lines) for one release.
    Open (user).
- **Sessions are not carried over.** The upgrade ends every running agent. Recovery resumes each
  conversation on the first start. The release note says so.
- **Stale data.** See Naming. A later release can offer to delete the leftovers; this one
  leaves them.
- **The status file.** `status.db` keeps its schema and version. `herdr_status` carries the rex
  host's reading, as it does today under the rex backend.

### Platforms

- Everything on rex has been run on Windows only. The Unix paths (the socket connect in
  `keitora-rex/src/endpoint.rs`, `/dev/tty` in `keitora-cli/src/terminal_device.rs`, the
  non-Windows arms of `rex_host.rs`) have never been compiled on the development machine.
- `ci.yml` runs clippy and the test suite on `ubuntu-latest`, so pushing the rex branch compiles
  and unit-tests the Unix paths. It does not compile `target_os = "macos"` code and runs nothing
  against a rex server.
- What deletion removes there: on macOS, the only backend the app has run on, with its login
  shell handling (`server/mac/`, `platform/mac_rules.rs`), the move from the old app's server, and
  the signed sidecar. On Linux, nothing that ever shipped.
- Decision (proposed): the deletion does not land until (a) the rex branch is green in `ci.yml`,
  (b) a macOS job compiles the workspace, added in the first stage, and (c) someone has run the
  session smoke on a Mac with rex. Without (c), the Mac build is either withheld from the release
  or shipped as untested, and that is Open (user).
- What needs replacing on macOS regardless: panes get the rex server's `PATH`. The login-shell
  `PATH` that `server/mac/` computed for agent discovery is not passed today.

### Tests

| Suite | Depends on | Replacement |
|---|---|---|
| `server/lifecycle/tests.rs`, `mac_tests.rs`, `gate_tests.rs`, `isolation/tests.rs`, `scratch_source/tests.rs`, `host_tests.rs` | The server module itself | None needed; the code is gone |
| `home_dispatch_gated.rs`, `tests/home_dispatch.rs`, `tests/live_canary.rs` | `FakeLive` and a `LiveHost` | The dispatch cases are ported to `FakeHost` (the sessions fake) where they test dispatch, not herdr |
| `tools/keitora-fake-agents/tests/{real_server,mac_real_server,mac_server,server_env}.rs` | A real or fake `keitora-herdr` | `rex_host_live.rs` and `rex_agents_live.rs` (ignored; need a running rex) |
| Harness `session-smoke`, `perf resume`, `perf` suites that start a server | The private server in `isolated/` | The same runs on rex, which `session-smoke` and `perf resume` already support |
| `keitora-term` pipe and codec tests | The herdr transport | `keitora-rex`'s fake-server tests |
| `migrate/*_tests.rs`, `moved_tests.rs`, `hold_tests.rs` | The move itself | None needed |

Coverage that is lost and matters: CI today can run a whole launch-to-terminate flow against the
fake herdr without any server installed. The rex live tests are ignored and need a running rex,
which CI does not have. Decision (proposed): the in-process fake rex server in
`keitora-rex/src/tests.rs` is exported behind a test-support feature, with enough of
`session.create`, `terminal.write`, `terminal.process` and `terminal.program_status` to run the
harness session smoke in CI. This lands before the fake herdr is deleted.

## Stages

Each stage leaves the workspace building and green. Consumers go before providers. Sizes are
lines removed, approximate.

0. **Gates (no deletion).** Push the rex branch and get `ci.yml` green; add a macOS compile job;
   export the fake rex server for tests and run the session smoke on it in CI; make rex the
   default backend while herdr still builds. About +800 lines.
1. **The app stops knowing herdr.** `boot.rs` builds only the rex host; `managed_stop.rs`,
   `shell/migrate.rs`, the deps controller's herdr half, the upgrade dialog, the herdr settings
   copy, `terminal.rs`, the app's `--herdr-*` and `--stop-managed-server` flags; the deps
   surface's herdr methods with their contract cases and the demo's rows. About 6,000.
   Riskiest edits: `boot.rs` and `updates.rs`.
2. **The tools stop knowing herdr.** The harness's `isolated/`, `patched.rs` and flags; the fake
   herdr and its server tests; the Test home's herdr home; the perf suites and baselines that
   start a server. About 9,000. Riskiest: `tools/keitora-harness/src/cli.rs` and the perf
   baselines, where a missing metric fails a run.
3. **The live crate's herdr host and the move.** First the moves listed above, as their own
   commit with no behaviour change. Then `host.rs`, `migrate/`, `first_run/herdr.rs`,
   `sessions/{moved,hold}.rs`, `deps_net.rs`, the dispatch tests ported to `FakeHost`. About
   8,500. Riskiest: `sessions/mod.rs` (the held-sessions path) and `flows/guard.rs`.
4. **The server module.** What is left of `server/` has no caller and goes whole. About 21,500,
   deletion only. It can be two commits (`lifecycle` with its tests and `mac/`; then the rest).
5. **Core.** The herdr tiers of `deps/`, `herdr_bundle.rs`, `herdr_build.rs`, the agent-list
   rename, the `CliSpec` renames, the backend setting and `--herdr-home`, health wording. About
   8,000. Riskiest: `deps/mod.rs`, which the surviving rows share.
6. **The transport.** `keitora-term`'s pipe client and wire codec, its `herdr` feature and
   dependencies, `keitora-terminal/src/herdr.rs`, the `ci.yml` feature job. About 2,500.
7. **Bundling, release and docs.** `keitora-bundle`'s sidecar handling, `keitora-updater`'s herdr
   directory, the installer block, the sidecar workflow jobs, `scripts/herdr-fork*`,
   `live-snapshot.ps1`, the release scripts and their Vitest tests, the documentation. About
   3,000 of Rust plus the scripts and workflows. Riskiest: `release.yml`, which cannot be run
   locally.

## Verification

- After each stage: `cargo test --workspace`, `cargo clippy --workspace --all-targets`,
  `yarn test`, and the harness session smoke on a Test home with rex.
- After stage 1: the app on a Test home with no rex running starts, shows the rex row as "not
  running", and every pane names the fix. Then with rex started, a lane launches without a
  restart of the app.
- After stage 3: `perf resume` in its seed, hold and adopt phases on rex (adoption, a session
  destroyed while the app was down, a killed app).
- After stage 7: `release-dry-run.ps1` and a bundle built with no sidecar; the installer run over
  an install that has a live bundled server, to confirm the old server is stopped.
- Real agents: `rex_agents_live.rs` in its launch and continue modes.
- `git grep -i herdr -- crates tools scripts .github packaging` at the end: every hit is one of
  the kept names in Naming.

## Risks

- **Two agents on one conversation after an upgrade,** if the old server is not stopped. See
  Existing users.
- **macOS.** The deletion removes the only backend that has run there, and the replacement is
  unverified there.
- **rex is not ours.** Its API revision is 31 and has no stated stability promise; no licence
  was found; a rex update the user installs can break Keitora with no pinned version to fall back
  to. Keitora has no bundled fallback once herdr is gone.
- **rex's own resume.** It has no per-terminal switch. It recorded nothing for Claude Code and
  Codex in a live check, but what it does after its server restarts is untested.
- **Test depth.** Without the fake rex server in CI, the end-to-end flow is checked only on a
  developer's machine.
- **The release workflow.** Its sidecar jobs feed the build and release jobs; the edit can only
  be proven by a run on the hosting service.
- **Size.** About 55,000 lines across most crates. The whole-file deletions are safe; the risk is
  in the shared files named per stage.

## Decisions and open questions

Proposed, for the user to confirm:

1. Sessions are not carried over on upgrade; recovery resumes the conversations on rex.
2. The old server is stopped by the old app during the upgrade, so the new app carries no stop
   code. (Alternative: keep about 2,500 lines for one release.)
3. `KEITORA_TERMINAL=herdr` becomes a start-up error.
4. A fake rex server runs the session smoke in CI before the fake herdr goes.
5. Stored names that contain "herdr" stay.

Open (user):

1. Delete now, or make rex the default first (stage 0) and delete after a period of real use.
   `plans/rex-backend.md` records the second.
2. Autostart: never, or a "Start rex" button on the rex row.
3. macOS: gate the deletion on a verified Mac run, withhold the Mac build, or ship it untested.
4. Whether a later release offers to delete the leftover herdr folders.

## Status

Built on `llm/karl/keitora/rex-only`, pushed. Every stage above is committed, with the
proposed decisions taken as decided. What differs from the plan, and what is still open:

- **Gates.** The fake rex server exists and the host-level flow runs in the ordinary test suite;
  the windowed session smoke cannot run on Linux CI. CI's Linux suite and Windows build pass on the pushed
  branch. macOS is deferred (decided): no macOS job gates a PR, and the Mac paths get fixed when
  a Mac client is built. Known there: the app compiled on a macOS runner up to one unused
  function, since removed, and that fix has not been compiled on macOS.
- **Installed builds.** A bundle now carries an `installed-build` marker file; the old `herdr`
  folder no longer marks an install.
- **Windows upgrade.** The installer keeps one block for an older install: when `herdr\` exists
  it runs the old exe's `--stop-managed-server` before files are replaced, then removes the
  folder. Read from the script, not run. A real upgrade from a herdr build needs doing once.
- **macOS upgrade is a reinstall.** The old app's updater requires a `herdr` folder in the new
  bundle, so an old Mac install cannot update itself onto this release. Decided: no bridging
  release. Mac users quit the old app, stop its server by hand and install the new build. The
  release notes must say so.
- **The older Tauri app.** An install of it ran a stock herdr under the Keitora home and has no
  `herdr\` folder beside the exe. Nothing stops that server on upgrade. Not examined further.
- **Perf baselines.** The scale-home suites run on the fake rex server and have no baselines
  until someone captures them.
- **Kept on purpose.** Stored names with "herdr" in them, the `HERDR_*` stripping rules and the
  `.herdr` guard entries (they still protect against a real herdr on the machine),
  `KEITORA_SERVER_LIFE`, and the app's `--stop-managed-server` as a no-op.
- **Still open (user).** A "Start rex" button; whether a later release offers to delete leftover
  herdr folders.

