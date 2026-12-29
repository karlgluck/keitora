# Packaging the app

There is one identity. `pwsh scripts/bundle.ps1` bundles the app (`keitora-app`) for release
on the machine it runs on, under the **Tauri Keitora's own identity**, so its installer replaces a
Tauri install in place and an installed Tauri Keitora updates itself into it. That the Tauri
updater finds and accepts these files is proved by the frozen oracle,
`tools/keitora-bundle/tests/tauri_updater.rs` (ADR 0002).

## How a release is built


| | |
|---|---|
| Product name | `Keitora` |
| Identifier / AppUserModelID | `com.keitora.dispatch` (= `shell::identity::APP_ID`) |
| Install folder (per user) | `%LOCALAPPDATA%\Keitora` |
| Uninstall key | `HKCU\…\Uninstall\Keitora` |
| Data | `%LOCALAPPDATA%\com.keitora.dispatch` |
| Log | `%LOCALAPPDATA%\com.keitora.dispatch\logs\keitora-app-live.log` |
| Version | the app crate's (`crates/keitora-app/Cargo.toml`), above the last Tauri release, 0.5.2 |
| Exe | `keitora-app.exe`, the Tauri app's own name |
| Published names | `Keitora_<v>_x64-setup.exe` with its `.sig`; on Mac, `Keitora_<v>_aarch64.dmg`, and `Keitora.app.tar.gz` with its `.sig` |

The installer stops the old `keitora-app.exe`, replaces it in place, and drops Tauri's top-level
Start-menu shortcut. Its uninstaller removes only named files (and an older install's `herdr\` folder), and never
`bin\` (the managed CLI). User-facing text names the app "Keitora" (`keitora_surfaces::brand`).

**Taskbar pins keep working.** The new exe has the Tauri app's name and install folder, so a
pin, a Start-menu or desktop shortcut and the uninstall key made for the Tauri app all point at
it after the update.

The script runs `keitora-bundle` (crate `tools/keitora-bundle`), which uses
[cargo-packager](https://github.com/crabnebula-dev/cargo-packager) **as a library**, pinned in
`Cargo.lock` (0.11.8): there is nothing to install first. It:

1. builds `keitora-app` in release (default features; Windows release builds need `fxc.exe`, found
   through the Windows SDK or `GPUI_FXC_PATH`),
2. on Windows, refuses an exe without the app icon at resource 1 or the app's version
   information (`crates/keitora-app/build.rs`),
3. packages it: **NSIS** on Windows (per-user install, no MSI), the **app and DMG** on macOS,
4. on macOS, notarizes and staples the DMG and verifies the app (`codesign --verify --deep
   --strict`, the signer checks below, `spctl --assess`, `stapler validate`) when it was signed and
   notarized,
5. publishes the set to `target/keitora-bundle/<version>/` under the published names and, when the
   updater key is set, signs the published installer and `Keitora.app.tar.gz` there (the
   packager's own `.sig` files are dropped) and checks each signature against the app's embedded
   key (`--updater-pubkey` swaps in another, for the dry run),
6. writes `bundle-summary.json` beside them (each file's size and SHA-256, the signing steps that
   ran, and what's missing).

The first Windows bundle downloads NSIS 3.09 and its plugins into the user cache folder; later ones
reuse them. The DMG is made by `hdiutil` (`tools/keitora-bundle/src/dmg.rs`).

```powershell
pwsh scripts/bundle.ps1              # build, package, publish
pwsh scripts/bundle.ps1 -SkipBuild   # package the release build already there
pwsh scripts/bundle.ps1 -Jobs 8
```

On a Mac:

```sh
cargo run --locked -p keitora-bundle
```

The bundle checks that the app, its DMG and its update archive hold every part, that the programs
can run and that they target macOS 12.0. The `mac-bundle` job in
`.github/workflows/release-check.yml` shows the exact commands for an unsigned bundle with a
throwaway updater key.

## Signing

Every step is opt-in: with nothing set, the bundle is unsigned and the summary says so. The
release workflow sets them on a tag (see `CONTRIBUTING.md`). Secret values are never printed, and
never written to the summary.

| Step | Set | Notes |
|---|---|---|
| Windows Authenticode | `KEITORA_WINDOWS_CERT_THUMBPRINT` (a certificate in the user's store; its 40 hex digits, spaces and pasted marks ignored), or `KEITORA_WINDOWS_SIGN_COMMAND` | signs the exe, the installer and the uninstaller with SHA-256 and an RFC 3161 timestamp (`KEITORA_WINDOWS_TIMESTAMP_URL`, default DigiCert's). The Tauri app has no Authenticode today, so these are new. |
| macOS codesign | `APPLE_SIGNING_IDENTITY` | the identity must already be in a keychain. |
| Notarization | `APPLE_API_KEY`, `APPLE_API_ISSUER`, `APPLE_API_KEY_PATH` | the same App Store Connect key as the Tauri release; all three, or none, and only with `APPLE_SIGNING_IDENTITY` (an unsigned app can't be notarized: the bundle refuses). Other Apple variables cargo-packager would read (`APPLE_ID`, `APPLE_CERTIFICATE`, …) are cleared, so only this flow runs. |
| Signer check | `KEITORA_MAC_TEAM_ID` | needed when notarizing: the 10-character Apple Team ID (`A-Z`, `0-9`) the app must be signed by. Not `APPLE_TEAM_ID`, which the packager reads on its own and the bundle clears. |
| Updater signatures | `TAURI_SIGNING_PRIVATE_KEY` (+ `_PASSWORD`) | the Tauri channel's minisign key (ADR 0002), as its text or the path of its file: signs the published installer and `Keitora.app.tar.gz` (exactly one `.sig` beside each), with the trusted comment the updater requires (see Updates). |

`KEITORA_WINDOWS_SIGN_COMMAND` is split on single spaces, its first token run as the program, and
written into the generated installer script, so: a program path without spaces, a standalone `%1`
after it for the file, and **no secret in it** (have a wrapper script read secrets from its own
environment). The bundle refuses a command without one.

On macOS, once the app is signed, the bundle verifies three copies of it: the packaged app, the one inside the mounted DMG, and the one inside
`Keitora.app.tar.gz`. Each must pass `codesign --verify --deep --strict` and have a
designated requirement naming `com.keitora.dispatch` (macOS keys privacy grants on it), and,
when notarized, `spctl --assess` and `stapler validate`. A notarization Apple rejects fails the
bundle with Apple's log.

When notarizing, each copy also gets a signer check, on the app and its CLI
(`Contents/MacOS/keitora-cli`).
`codesign -dvv` must show a `Developer ID Application: … (<team>)` certificate first, then Apple's
chain (`Developer ID Certification Authority`, `Apple Root CA`), `TeamIdentifier=<team>` and the
hardened runtime (`runtime` in the flags). The designated requirement must ask for
`anchor apple generic` and `certificate leaf[subject.OU] = <team>`. A local build signed with its own
certificate and not notarized skips this check.

## No console window

On Windows a release build is a GUI-subsystem exe, so launching it opens no console. The bundle
reads the exe's PE header and refuses a console exe. Debug builds stay console exes.

The same exe still runs from a terminal. When its stdout or stderr isn't already a pipe or a
file, it attaches to the parent's console and writes there. A plain interactive run then
detaches, so closing that terminal doesn't close the app. Scripts that capture the output
(a pipe, a file, `Command::output`, NSIS's `nsExec`) get it as before. One difference: PowerShell neither
waits for a GUI exe it runs bare nor captures it with `$x = & keitora-app.exe …`. Pipe it into
a cmdlet (`& keitora-harness.exe smoke … 2>&1 | Out-String`, for the harness, which is built the
same way), or use `Start-Process -Wait` with `-RedirectStandardOutput`, and prefer the harness's
`--perf-out` for anything you parse.

## The terminal server is not bundled

Keitora runs its sessions on the user's own [rex](https://www.superlogical.com/rex/docs/what-is-rex)
server and ships no terminal server. A bundle is the app, the `keitora` CLI beside it
(`keitora-cli`), on Windows the lock tool (`syslockrun`), and one marker file.

- **The lock tool.** A Windows bundle ships [syslockrun](https://github.com/karlgluck/syslockrun),
  another project's program, beside the app. The bundle builds it from source with
  `cargo install --git … --tag <tag> --locked` at `plan::LOCK_TOOL_TAG`, into
  `target/keitora-bundle/tools`, so bundling needs the network once per tag. Raise the tag to
  ship a newer release. It is signed like the CLI. The app asks the shipped copy for the
  machine's locks, and copies it beside `keitora.exe` in the folder that goes first on a
  pane's `PATH`. The Mac bundle ships none.
- **The sign-in entry.** The installer writes none. The app's own Settings switch writes the
  per-user `Run` value named `Keitora` (`shell::login_item`); the uninstaller deletes it, and the
  user's on/off choice for it under Startup apps, so no sign-in runs a program that is gone.
- **The installed-build marker.** Every bundle carries `installed-build` (one line, the product and
  version): in the install folder on Windows, in `Contents/Resources` in the Mac app. A release
  build with the marker beside it is the installed build (`keitora_core::run::installed_build`);
  the bundle writes it (`plan::INSTALLED_MARKER`), and the updater refuses a Mac update without
  it.
- **Installer.** cargo-packager's template plus marked blocks (`packaging/nsis/`), compiled as it
  is. A pristine copy of the template is kept and checked against the packager's own on every
  Windows bundle.
- **An install from before rex.** Earlier releases shipped a terminal server in the install's
  `herdr\` folder. When that folder is there, the installer runs the installed app's
  `--stop-managed-server` after the running-app check and before it replaces any file. The app in
  the folder is still the old one at that point, and it stops its own server; an install that
  can't stop it aborts there. Then `herdr\` is removed, so this happens once. The agents that
  server ran end with it; the app resumes their conversations on rex at its next start. The
  current app accepts `--stop-managed-server` and does nothing. On macOS nothing stops an older
  install's server: see "Updates".
- **Signed with the app.** cargo-packager Authenticode-signs only the app, the installer and the
  uninstaller, so the bundle signs the staged CLI with the same settings first.

## Using your real projects

A run of the app is on a home or on the demo data, and the Run settings it resolves once at start
decide which (`keitora_core::run`). There are no sign-offs and no switches in Settings.

- **The installed app uses your home.** A release build with the bundle's marker opens your
  own Keitora home: your registry, your projects and their task databases.
- **Any other build is given its home.** A development or harness build never defaults to your
  home. Give it one with `--home <dir>` or the other Run-settings flags (`--keitora-home`,
  `--config-home`, `--data-dir`, `--agents`, `--pane-env`; the
  app's `--help` lists them), or start it on a throwaway Test home with
  `pwsh scripts/test-home.ps1 -Reset -Launch app`. Given no home, it shows the demo data.
- **One rex server, labelled sessions.** A lane's shell runs on your rex server, in a session
  labelled `keitora/<home tag>/<worktree>`. The server outlives the app, so lanes keep running
  across a restart and the next start takes back the sessions carrying its home's tag. The app
  never starts or stops the server. A home named with `--home` uses the address in
  `KEITORA_REX_ENDPOINT` and never looks up your server by itself.
- **What the app does on a home.** Everything the app offers works the same on any home: agents
  launch on lanes, projects, worktrees and settings can be edited, tasks change, and dispatch
  requests are served. Requests are served only while no other Keitora app holds the home's
  `status.db`; while one does, they stay pending for it.
- **If it can't start** (a data folder that overlaps a project, no worktree on disk), the app opens
  on the demo data instead, so Settings stays reachable. With no rex server answering, each pane
  says so in the terminal area. A rex server that goes away while the app is open is waited
  for: the panes stay, and once it answers again the lanes that were running resume in them.

## Updates

The installed app updates itself the way the Tauri Keitora did, from the same channel: crate
`crates/keitora-updater`, wired in `crates/keitora-app/src/updates.rs`.

- **Where it looks.** GitHub's latest release,
  `https://api.github.com/repos/rudoi/keitora/releases/latest`: a `v<version>` tag newer than the
  running app offers this platform's file (`Keitora_<v>_x64-setup.exe`, or `Keitora.app.tar.gz`)
  and its `.sig`, both assets of that release. Files are fetched over https from `github.com`,
  `api.github.com` and the release-download hosts only, following at most 5 redirects, each one
  checked.
- **What must be signed, and how.** The `.sig` is the minisign signature made with the release
  key (the public key is embedded). Its **trusted comment must name the published file and the
  version**: `timestamp:<unix>\tfile:Keitora_0.6.0_x64-setup.exe\tversion:0.6.0` (tab-separated;
  macOS: `file:Keitora.app.tar.gz`). The updater refuses any other file or version.
  cargo-packager's own `.sig` names the file it built and no version, so the bundle signs
  **after** renaming each file to its published name.
- **One unit.** An update replaces everything shipped together: the NSIS installer rewrites the
  install folder, and the macOS update swaps the whole `.app` (which must hold the app, the
  installed-build marker and every executable the installed bundle has). One version names the
  whole unit. The rex server is not part of it and is never touched, so sessions run on through
  an update.
- **Updating from a release that bundled a terminal server.** On Windows the installer stops that
  server and removes its folder (above), whether the update was started by the app or by hand. On
  macOS the older app's own updater refuses a bundle without its terminal helper, so it cannot
  update itself onto this release: install the DMG by hand, after quitting Keitora and ending its
  `keitora-herdr` process. Neither path has been run end to end.
- **What that stop reaches, read from the older app's code.** The installer calls the old app
  with no other flag, so it stops the server of the default home: the one a plain start of the
  installed app uses. Two cases it does not reach:
  - a server started on another home (`--home`) or from a development build. An update started
    inside the older app stops such a server itself before it hands over to the installer; an
    installer run by hand does not, and removing `herdr\` then fails on the running file;
  - a server left by the first, pre-`herdr\` desktop app, which kept no folder beside the app.
    Nothing stops it. End it by hand before the first start.

### Checking a Windows upgrade from a release with a terminal server, by hand

Not automated, and not yet done. On a machine or account whose Keitora home can be thrown away:

1. Install the last release that bundled a terminal server. Start it, launch two lanes and leave
   their agents at a prompt. Note the `keitora-herdr.exe` process id and that
   `<install folder>\herdr\` exists.
2. With the app still running, run the new installer. Expect: it asks to close the app, then
   finishes with no error.
3. Before starting the new app, check: no `keitora-herdr.exe` process is left, the agents it ran
   are gone, `<install folder>\herdr\` is gone, and `<install folder>\installed-build` exists.
4. Start the new app with rex running. Expect: each lane resumes its conversation once, in a rex
   session labelled for this home (`rex ls`), and no lane shows two agents.
5. Repeat from step 1 through the older app's own "update" action instead of running the
   installer by hand.
6. Repeat step 2 with the older app closed first but its server still running (it outlives the
   app).
7. Run the new installer a second time over the new install. Expect: nothing is stopped and
   nothing fails (`--stop-managed-server` is not run, since `herdr\` is gone).
8. Uninstall. Expect: the install folder is removed and the rex server and its sessions are
   untouched.

If step 3 finds the old server still running, do not start the new app: its recovery would
start a second agent on each conversation.
- **How it installs.** Applying only stages the verified installer; the app quits (its windows
  close through their close path) and starts it once its loop has ended:
  `Keitora_<v>_x64-setup.exe /P /R /NS` (passive, relaunch, shortcuts left as they are),
  detached. On macOS the bundle is swapped in place and reopened with `open -n`. A development
  build never installs, and on Windows the running exe must sit in the app's install folder
  (next to its `uninstall.exe`).
- **When.** 30 s after launch, then every 6 h, unless `"updates.auto_check": false` is in the
  app's `state.json`; the banner's Install does the rest. Downloads land in
  `<data folder>\updates`, emptied at every start.
- **Trying it in development.** `keitora-app --updater release --update-dry-run --update-url
  http://127.0.0.1:<port>/releases/latest` runs the whole flow against a local server (loopback
  is reachable only through `--update-url` or `KEITORA_UPDATE_URL`) without the install
  guards, and prints the install command instead of running it. Run it on a Test home
  (`--home`), or point `KEITORA_DATA_DIR` at a throwaway folder. The signatures must still verify against the embedded key; the updater's
  own tests use throwaway keys over an in-process mock release server instead.

## Releasing

One workflow, `.github/workflows/release.yml`, publishes. `yarn release` bumps, commits, tags
`v<version>` and pushes; the tag push bundles and signs the
Windows installer and the Mac DMG and update archive (the Mac ones signed and notarized), checks
each `.sig` against the committed updater key, checks all five files together, and creates the
GitHub release. It publishes only when both platforms built. The tag must name the app crate's
version. A pull request touching the release's files, a manual run or the weekly schedule builds
both platforms unsigned, as artifacts, and publishes nothing. A manual run with `signed-trial`
ticked signs and notarizes the Mac app without publishing. The workflow's header comment has the
details.

**Dry run** (Windows): `pwsh scripts/release-dry-run.ps1` runs the same steps locally (bundle, then `keitora-bundle check-release`,
which verifies the installer and its signature as the updater would, then the publish job's
checks) with a throwaway minisign key made in a temp folder and deleted afterwards. Authenticode
is skipped and nothing is installed or published.

**Dry run** (Mac): the `macos-build` job's steps in `release.yml`, run by hand.

`keitora-bundle` also has `keygen --out <dir>` (a throwaway key pair, password `dry-run`) and
`check-release <dir> <version> [--platform windows|macos|all] [--updater-pubkey <key or file>]`.
The Mac check also unpacks `Keitora.app.tar.gz` the way an update does and needs the whole app,
with the terminal helper, able to run.

## What isn't automated here

- The release itself (`yarn release`), installing, and the hands-on checklist: a person does
  those.
- Linux packages.
