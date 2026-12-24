# Lanes on other machines through rex

Status: proposal. Nothing here is built, and nothing here was tested against a second
machine: no remote connection of any kind has been made from this repo's work so far.

This is the design for the "remote hosts" stage of `plans/rex-backend.md`. It answers one
question: what does it take for a Keitora lane to run on `host-b` while the desktop app
runs on `host-a`?

## Short answer

- rex already carries a terminal, its status and file copies between machines. Keitora
  does not: almost everything outside the terminal reads the local disk.
- Decision (proposed): the target is a small `keitora` helper CLI on each host that owns
  that host's worktrees, hooks, task store and git. The desktop app talks to it only
  through rex. The helper is a command that runs and exits, not a service with a port.
- Decision (proposed): the first milestone is a remote lane that is a terminal only. It
  needs no helper, and it is useful on its own.

## Sources

Every rex fact below names one of these.

| Tag | Source |
|---|---|
| [API] | The server's own API reference, served at `/llms.txt` on the local endpoint. Server 1.0.1, API revision 31, read on 2026-12-23. |
| [CLI] | `rex --help` and `rex <command> --help`, same version. |
| [SKILL] | The agent guide that `rex skill show` prints, same version. |
| [SPIKE] | What this repo's earlier work measured on one machine (`plans/rex-backend.md`, `plans/rex-backend/010-rex-client.md`). |

Not consulted: the public documentation site and the video the user linked. This document
was written without web access, so anything those pages say beyond the sources above is
missing here.

## What rex offers for remote use

### Documented

**How a client reaches another machine**

- A host is "a machine running a Rex server" [SKILL]. Every `rex` command takes
  `-S SERVER`: a host's label or a server address [CLI].
- The server answers HTTP on the same address clients connect to. Locally that is a Unix
  socket, or a named pipe on Windows [API, "Endpoints"]. The control and data connections
  are WebSockets at `/api/control` and `/api/data` on that address [API].
- A server can listen on more than the local endpoint. `rex server run` accepts
  `--extra-listen` with a unix, http, tailnet, tailnet-serve or login-server endpoint
  (the last two not on Windows), and `--tailscale` to "serve the API over the tailnet as
  an embedded tsnet node" [CLI].
- Built-in Tailscale is "a copy of Tailscale inside Rex. It makes the server join your
  tailnet as a device of its own, so the machine doesn't need Tailscale installed". The
  server is reachable only once its HTTPS listener is `available`, at an address of the
  form `https://<device>.<tailnet>.ts.net` [API, `server.tailscale.enable`,
  `server.status`].
- ssh: `rex -S ssh://host-b ...` runs the user's own `ssh`, asks rex on that machine where
  its server listens, and starts the login user's server there if none is running [SKILL].
  A socket path in a host's endpoints "works only on a device where the path exists, such
  as the local end of an ssh -L forward" [API, `hosts.list`].
- The welcome message can list `carriers`: "other ways to reach the same server", such as
  `quic`, each with a port and TLS protocol names [API, "Opening the Connection"].

**The host list**

- Every server keeps a host list: "the other Rex servers you connect to by label". Each
  host has an `id`, a `label` (unique, at most 64 characters), `endpoints` in the order to
  try them, and optionally the `host_id` its server reported when it was added [API,
  `hosts.list`].
- Each device reads its hosts from the one server it uses as its home, so all of a user's
  devices see the same list [API, `hosts.list`; CLI, `rex hosts`].
- `hosts.put` and `hosts.remove` change the list, and `hosts_changed` tells every client.
  A stored endpoint may not be a Unix socket or named pipe [API].
- `rex hosts check` reports which hosts answer from here [CLI].

**Who the server lets in**

- The server decides once, when a connection opens. `server.whoami` returns the
  `principal`: how the server identified the caller. Kinds: `peer` (Unix socket
  credentials), `windows_peer` (named pipe credentials), `tailscale` (a Tailscale login),
  `paired_device`, `anonymous` [API, `server.whoami`].
- "`principal` describes a decision the server already made when it let the client in.
  Use it to show who is connected, not to decide what a client may do" [API].
- Each listener has an admission rule: `peer_credentials`, `anonymous`,
  `tailscale_owner`, `tailscale_identified` or `login_server` [API, `server.status`,
  `listeners`].
- With built-in Tailscale, `allow_tailnet_members` false "lets in only the Tailscale user
  who signed the device in"; true lets in anyone the tailnet's access rules allow [API].
- A caller the server does not let in gets status 403 on every request [API, "Endpoints"].
- `--allow-anonymous` admits anonymous callers on plain TCP listeners, and "every
  connection gets full access" [CLI]. Keitora never uses or suggests this.
- Pairing adds one device at a time: `server.pairing.open` returns a one-time link, good
  for five minutes; the device shows a six-digit code; the owner confirms it. The device's
  self-chosen name "proves nothing" [API, `server.pairing.*`].
- A login server (Unix only, runs as root) maps each caller to an operating system account
  through an accounts file and proxies the connection to that account's rex server [CLI,
  `rex login-server`].

**What a remote caller may and may not call**

- These methods work only over the local socket or pipe, and fail with 403 over anything
  else: `server.pairing.*`, `server.tailscale.*`, `server.stop`, `server.config_reload`,
  and the two `server.apple.*` methods [API, each method's notes].
- `server.status` leaves out `pairing` for a caller that is not local [API].
- No other method is documented as limited by transport. See "Inferred".

**Local or remote: how a client tells**

- `server.status` returns `host_id`, which "identifies the machine and account the server
  runs as. Servers that see the same files report the same value" [API].
- Blocks and block creators carry a `host_id` too: "If it equals your local server's
  host_id, the block sees the same files you do. Otherwise treat the block as remote"
  [API, `block_creator.list` and the session views].

**Running programs on a host**

- A terminal block runs a command on the host. `rex -S host-b run --wait -- CMD` returns
  the command's exit status. The command runs through the login shell's environment unless
  `--shell=none` [CLI, `rex run`].
- "A terminal on another host starts in the home directory. So does `-c` with a directory
  that doesn't exist, without an error" [SKILL].
- "Nothing about your machine carries over": `$REX_BLOCK` is ignored with `-S`, paths and
  programs may differ, and `localhost` means the host [SKILL].
- Programs keep running on the host when the client's machine disconnects [SKILL].
- There is no method that runs a program and returns its output as bytes. Output is read
  from the terminal (`terminal.format`, `rex capture`).

**Files**

- `rex cp` copies files and directories between this machine and a server, through an
  `fs` block it creates on the server. Nothing appears at the destination until the whole
  copy has arrived. A server started with `--no-fs` does not offer it [CLI].
- The API behind it is `com.superlogical.fs.download_begin` and `upload_begin`: a tar over
  a `rex.data.bytes.v1` stream, opened with a single-use ticket [API].
- A terminal also offers `download_begin` (one regular file, with a `version` for
  caching), `upload_begin` (for a file "the user dropped on the terminal"), `list_dir`,
  `pwd`, `process` and `ports` [API].

**Forwarding**

- `rex forward` forwards TCP ports and Unix sockets through a server in either direction,
  "like ssh -L and ssh -R", as tunnel blocks. `rex forward ssh-agent` forwards this
  machine's SSH agent to a session's terminals [CLI; API, `com.superlogical.tunnel.info`].

**Opening things on the client's machine**

- `rex open URL|FILE` run on a host opens a URL or file on the computer where the client
  app runs. Rex terminals set `BROWSER` to `rex-open` unless it is already set [CLI].
  It works by asking a connected client to perform an action (`client.perform`) [API].

**Staying connected**

- The server pings every 120 s and closes after 3 unanswered pings [API].
- If a connection drops without a close frame, the server keeps the client for 60 s. A new
  connection that sends the last `reconnect_token` continues it. Events in between are
  lost, so the client reads the state again. Replies to requests in flight are lost, "but
  the server may have run those requests anyway" [API, "Reconnecting"].
- A dropped data stream is held for 60 s and can be resumed with an exact count of bytes
  received. Later than that, or with a wrong count, the client starts a new stream with a
  new ticket [API, "Resuming a Data Connection"].
- A data ticket works "only on a connection from the same user as the control connection,
  such as the same local account or the same Tailscale login" [API].
- `idempotency_key` on some calls makes a repeat by the same principal safe [API].

### Inferred

These follow from the sources but are not stated in them.

- A remote caller that is let in can do everything a local caller can, apart from the
  server-management methods listed above. That includes starting any program as the
  server's account, typing into any terminal, reading any screen, and, unless `--no-fs`,
  reading and writing any file that account can. Basis: no per-method limits are
  documented, "full access" is the wording for anonymous callers, and `principal` is
  explicitly not a permission.
- Servers do not relay for each other. The host list is an address book: the client
  connects to each host itself. The only relaying is the login server (one machine, many
  accounts), tunnels, and the relay that pairing links seem to use.
- The Tailscale endpoint is ordinary HTTPS with WebSockets, so a client outside rex's own
  code can use it with a normal TLS stack, provided the client's machine is on the tailnet
  and resolves the name.
- A terminal's status records (OSC 7501) and `program_status_changed` events behave the
  same for a remote client, since they belong to the terminal, not the connection.

### Could not find

- How a client that is not rex's own proves a `paired_device` identity. The link format,
  the device key and the relay are not in the API reference.
- The wire protocol behind `ssh://`. It appears to live in the `rex` CLI, not the API.
- Any way to give one caller fewer rights than another (read-only, one session only).
- Whether the embedded Tailscale device on a server lets the *same* machine's programs
  reach other tailnet devices, or whether the client's machine needs its own Tailscale.
- What `carriers`/`quic` are for in practice, and whether a client should prefer them.
- Whether sessions restored after a server restart keep their labels and status records.
  (Unverified locally as well [SPIKE].)

## What Keitora assumes is local

Each row is a place that reads or writes the desktop machine and would be wrong for a lane
on `host-b`.

| Area | What it does today | Where |
|---|---|---|
| Reaching rex | The endpoint is a named pipe or Unix socket and nothing else; `KEITORA_REX_ENDPOINT` accepts only those. | `crates/keitora-rex/src/endpoint.rs` |
| One server | One `RexHost` with one client, one status cache and one event stream. A pane id is `"<session> <block>"` with no host in it. | `crates/keitora-live/src/rex_host.rs` |
| Launch checks | The pane's working directory is compared with the lane's worktree using local path rules. | `crates/keitora-live/src/rex_host.rs`, `crates/keitora-live/src/server/agent.rs` |
| Agent programs | Which agent CLI may run and what `PATH` its pane gets are decided from local files; the managed `keitora` CLI's local folder is put first. | `crates/keitora-live/src/server/agent.rs`, `crates/keitora-core/src/hooks/cli_install.rs` |
| Hooks | Written into each worktree's `.claude/settings.local.json` (and the Codex and Antigravity equivalents) with absolute paths to this machine's `keitora` binary. | `crates/keitora-core/src/hooks/claude.rs`, `codex.rs`, `antigravity.rs`, `fill.rs`; `crates/keitora-live/src/hooks.rs` |
| Workspace trust | Edits a settings file in the local home directory. | `crates/keitora-core/src/hooks/trust.rs` |
| Task store | Hooks and the app share a `tasks.db` file on the local disk. | `crates/keitora-tasks/src/local_store.rs`, `sqlite_backend.rs`, `status_store.rs`; `crates/keitora-cli/src/gate.rs`, `main.rs` |
| Projects and worktrees | The registry is a local file; discovery and worktree changes run local `git`. | `crates/keitora-core/src/projects/registry.rs`, `worktrees.rs`; `crates/keitora-tasks/src/discovery.rs`, `config.rs` |
| Branch | Read from the worktree's `.git` files directly. | `crates/keitora-core/src/activity/branch.rs` |
| Diff | Runs local `git` and watches the worktree with a filesystem watcher. | `crates/keitora-core/src/diff/mod.rs`, `watch.rs`, `snapshot.rs` |
| Build progress | Tails one build log under the local user's app data and reads the local process table. | `crates/keitora-core/src/activity/progress/` |
| Resume | Decides which conversation to bring back from transcript folders in the local home. | `crates/keitora-core/src/resume.rs`, `crates/keitora-live/src/sessions/resume.rs` |
| Transfers between agents | Read and import transcripts under the local home (`~/.claude/projects` and the Codex equivalent). | `crates/keitora-core/src/transfer/transcript.rs`, `import.rs`, `codex_env.rs` |
| Process identity | Asks the local process table what a pane's process is. | `crates/keitora-live/src/sessions/pane_io.rs` (`image_of`), `crates/keitora-core/src/procs.rs` |
| Pasted images and dropped files | Handed to the agent as local paths. | `crates/keitora-live/src/sessions/pane_io.rs`, `crates/keitora-term/src/paste.rs` |
| Ownership label | `keitora/<home tag>/<worktree folder>`, where the home tag is a hash of the local data folder's path. | `crates/keitora-live/src/rex_host.rs` |

One thing already travels: the hook status report. The hook writes an OSC 7501 record to
its own terminal, so the state belongs to the terminal and every client of it sees the
same (`crates/keitora-cli/src/program_status.rs`). It needs the `keitora` CLI on the
host, not a connection back to the desktop. Claude Code and Codex also report to rex
themselves [SPIKE], so a remote lane has a status even with no Keitora hooks at all.

## The model

**Host.** A host is a rex endpoint plus the identity that server reports.

- The endpoint is what the user's rex host list holds: a label and addresses.
- The identity is the server's `host_id`. Keitora stores it the first time the user adds
  the host, and compares it on every connect.
- Decision (proposed): Keitora reads rex's host list (`hosts.list`) and does not keep its
  own. The user adds and removes hosts with `rex hosts`. Keitora stores only which hosts
  it uses and each one's `host_id`.
- Decision (proposed): a `host_id` that differs from the stored one stops the connection
  and asks the user. It is never accepted silently.
- The local machine is a host too, the one whose `host_id` equals the local server's.
  This keeps one code path.

**Where things live.** A project belongs to one host. Its repository, worktrees, agent
transcripts, hooks and task store are on that host's disk.

- Decision (proposed): no project spans hosts. The same repository cloned on `host-a` and
  `host-b` is two projects. Moving work between them goes through git, as it would by
  hand.
- A path is only meaningful together with its host. Anywhere Keitora keeps a worktree
  path, a remote lane keeps (host, path), with the path in the host's own form.

**How a lane names its host.** A lane's project names the host by its stored `host_id`,
with the rex label kept for display. Labels can be renamed; `host_id` is what is compared.

**How the rail shows it.** Projects are grouped under their host. Each host heading shows
one of: connected, reconnecting, unreachable, identity changed. A lane on an unreachable
host stays in the rail, greyed, with its last known status and the time it was last seen.
It is never shown as ended, because the agent is still running on the host.

## Three architectures

### (a) Remote terminal only

The app connects to `host-b`'s rex server and opens a terminal there in a folder the user
names. Nothing else changes.

- Works: typing, reading, scrollback, the lane's status in the rail, attention prompts,
  adopting the session after an app restart, and the lane surviving when `host-a` sleeps.
- Breaks: diff view, branch name, worktree list and creation, the task board and
  dispatch, resume to a chosen conversation, transfers between agents, build progress,
  pasted images and dropped files, hook installation.
- To build: a network endpoint in the rex client, one rex connection per host, a host in
  the pane's address, and an honest "not available on a remote lane" for each feature
  above.
- Security: adds only what rex already grants. Keitora runs no program on the host
  except the one the user asked for, and stores nothing there.
- Fit with small CLI tools: neutral. It adds none, and blocks none.

### (b) A `keitora` helper on each host

Each host has the `keitora` CLI installed. It owns that host's worktrees, hooks, task
store and git. The desktop app is a client of several helpers and renders what they
report.

- Works: everything, in time. Each feature moves by gaining a helper command that returns
  structured output, and the app calling it instead of the local function.
- Breaks: nothing by design. The costs are the version match between app and helper, and
  that every moved feature becomes a slower round trip that can fail.
- To build: a stable command surface on the existing CLI (worktrees, branch, diff, task
  store reads and writes, hook install, resume choice), a version check, a way to install
  and update the helper on a host, and a transport (below).
- Security: depends on the transport. A helper that listens on a port is a second door
  into the host with its own authentication to get wrong. A helper that is run through
  rex adds no door: whoever can run it could already run anything.
- Fit with small CLI tools: this is the direction itself. Each capability becomes a
  command that a person or an agent can also run by hand on the host, and the app becomes
  a view over them.

### (c) Remote execution through rex

No helper. For each local-only operation the app runs the raw command on the host through
rex (`git diff`, `git worktree list`, reading a transcript folder) and fetches files with
rex's file transfer.

- Works: operations that are one command with small output, and file reads through the
  `fs` block or a terminal's `download_begin`.
- Breaks: a terminal is not a pipe. Output comes back wrapped, with escape sequences, and
  mixed with whatever the login shell prints, so large or binary-ish output such as a
  diff is unreliable to read from a screen. The filesystem watcher has no equivalent, so
  the diff view would poll. The task store is a SQLite file and must not be copied back
  and forth while hooks write to it. Every operation needs the logic for each operating
  system and shell written on the desktop side.
- To build: a "run and collect" layer over terminal blocks, quoting for each shell,
  temporary files plus downloads for anything large, and polling.
- Security: the app composes shell command lines from paths and branch names that come
  from the remote machine. That is the classic place for an injection mistake.
- Fit with small CLI tools: poor. The logic stays in the app, which is the mega-app the
  user wants to avoid.

### Comparison

| | (a) terminal only | (b) helper per host | (c) remote exec |
|---|---|---|---|
| Useful features on a remote lane | terminal and status | all, feature by feature | most reads, few writes |
| New code on the host | none | the `keitora` CLI | none |
| New listening port | none | none, if run through rex | none |
| Fragile parts | few | version match | screen scraping, quoting, polling |
| Grows small CLI tools | no | yes | no |

## Recommendation

Decision (proposed): build (b), reach the helper through rex, and ship (a) first.

- The helper is a command, not a daemon. The app runs `keitora <verb>` on the host as a
  rex terminal block and reads a structured result. This borrows the one sound idea in
  (c), rex as the transport, without putting git and shell logic in the app.
- No new listener and no new credentials. rex's admission is the only gate. This matters
  because rex has no per-caller limits (see "Inferred"): a second service would not make
  anything safer, only add a place to be wrong.
- Open: how the helper's result comes back. Candidates, to be settled by experiment:
  1. the helper writes its result to a file and the app downloads it through rex;
  2. the helper prints one framed, encoded line and the app reads it from the terminal;
  3. a long-lived `keitora` process on the host's loopback, reached through a rex tunnel.
  Candidate 1 is the proposed default: slower per call, but no parsing of a screen and no
  listener of any kind. Candidate 3 is the only one that can push changes (a diff view
  that updates itself), and is deferred until something needs it.

### First milestone: a remote terminal lane

Small, and useful without anything after it.

- The user picks a host from rex's host list and a folder on it. Keitora opens the lane's
  terminal there and starts the agent.
- The rail shows the lane under its host, with live status from the terminal's status
  records and the host's connection state.
- The lane survives the desktop sleeping, the network dropping and the app restarting.
- Everything in the "Breaks" list of (a) is visibly unavailable on that lane, with one
  line saying why.
- Scope limit: Tailscale HTTPS endpoints only. No ssh, no pairing, no plain TCP.

What this milestone deliberately leaves out: any helper, any file transfer, any change to
hooks or the task store on the host.

### After that, in order of value for the effort

1. Helper `status` and version handshake, plus hook installation on the host, so status
   comes from Keitora's hooks there as it does locally.
2. Worktree list and branch, so a remote project looks like a project.
3. Task store reads and dispatch, run on the host against the host's store.
4. Diff, fetched on demand rather than watched.
5. Resume and transfers, which are host-local once the helper runs them.
6. Pasted images and dropped files, through the terminal's upload.

## What `keitora-rex` and `RexHost` need

**A network endpoint.** `Endpoint` gains a TLS WebSocket form for an
`https://<device>.<tailnet>.ts.net` address. Name resolution and routing are left to the
desktop machine's own Tailscale.

- Decision (proposed): Keitora does not embed Tailscale and does not speak ssh. If a host
  is only reachable by ssh, the user runs an ssh forward themselves and Keitora connects
  to the local end.
- Open: whether the `quic` carrier is worth using.

**Authentication.** Over Tailscale the server identifies the caller from the tailnet;
the client sends no secret. Keitora's part is checking the other direction:

- the TLS certificate must be valid for the host name, with no option to skip it;
- the `host_id` from `server.status` must match the stored one;
- `server.whoami` is shown in the host's details so the user can see how the server
  identified them.

Pairing as a custom client is not possible to design yet (see "Could not find").

**Several servers.** One client, event stream and status cache per host. A pane's address
gains the host. `SessionHost`, `PaneIo` and `StreamPort` keep their shape; an
implementation per host sits behind a router keyed by host.

**Reconnect across network loss.** The local client reconnects but does not use rex's
resume features: a search of `crates/keitora-rex/src` finds no use of the control
`reconnect_token` or the data RESUME message. Locally that is fine, because a drop means
the server went away. Over a network, drops are routine. Needed:

- continue the control client with `reconnect_token` inside the 60 s window, then read
  state again, since events in between are lost;
- resume each data stream with an exact byte count inside its 60 s window;
- after the window, fall back to what exists today: a new ticket and a fresh snapshot;
- answer and send pings, so a dead link is noticed in seconds rather than minutes;
- treat a request whose reply was lost as "maybe done". A launch must look for the
  session by its label before creating another. Use `idempotency_key` where rex offers it.

**Latency.** Three places have timing tuned on one machine:

- Typing has no local echo. Every key waits for the round trip. Acceptable on a tailnet's
  direct path; unknown through a relay.
- Enter is held 300 ms after typed text so the agent's input box has the text first. The
  hold is measured on the desktop, but the gap that matters is on the host. If the two
  writes arrive closer together than they were sent, the hold fails. Safer over a network:
  send text and Enter as writes the server orders, and wait for the first write's reply
  before starting the hold.
- The seed and re-seed logic waits for quiet (100 ms), gives up after bounded waits (1 s,
  5 s, 10 s for the first size) and uses a 500 ms resize wait. Each constant needs
  checking against a slow link, where a snapshot arrives in pieces with gaps.

**The hook status report.** No change to the mechanism. It needs the `keitora` CLI on the
host and hooks pointing at the host's copy, which is the first helper step. Before that,
the agents' own reports to rex carry the status.

**The ownership label.** See the next section.

## Trust and safety

**What the desktop can do to a host.** Everything the server's account can do there. This
is rex's model, not Keitora's choice. Consequences:

- Adding a host to Keitora is a decision to let Keitora run programs on it. The UI says
  so in those words.
- Keitora only acts on sessions carrying its own label, as it does locally. It never
  lists, adopts, types into or destroys another session on a host.

**What a host can do to the desktop.** It is not symmetric, but it is not nothing:

- Terminal output is untrusted input to the app's terminal model. This is already true
  locally; a remote host just makes it more likely to be someone else's machine.
- Paths, branch names, task text and helper results come from the host. They are data.
  They never become part of a command line run on the desktop, and never choose a local
  file to write.
- `rex open` lets a program on the host ask a connected client to open a URL or file.
  Decision (proposed): Keitora does not offer that client action at first. If it is added,
  each open asks the user.
- A download writes host-chosen bytes to the desktop. Downloads go only to a folder
  Keitora owns, under names Keitora chooses.
- A host that was replaced or impersonated shows a different `host_id`. That is why the
  mismatch stops the connection.

**Never automatic.** Each of these needs the user to do it or confirm it, every time:

- adding a host, or accepting a changed `host_id`;
- enabling Tailscale, pairing, or any listener on any server. Keitora never calls
  `server.tailscale.*` or `server.pairing.*`, and never suggests `--allow-anonymous`;
- starting or stopping a host's rex server;
- installing or updating the helper on a host;
- writing hooks or settings files on a host;
- copying anything from the desktop to a host, including a pasted image;
- forwarding a port or the SSH agent;
- destroying a session that does not carry this home's label.

**Extending the ownership label.** Today a session is labelled
`keitora/<home tag>/<worktree folder>`, and the home tag hashes the local data folder's
path. Two desktops with the same folder layout would produce the same tag and adopt each
other's sessions on a shared host.

- Decision (proposed): the home tag becomes a random id created once per Keitora home and
  stored in it. On a host, the label names the home that owns the lane, not the host.
- A session with another home's tag is shown as "owned by another Keitora" and left
  alone. Taking it over is an explicit action.
- Test and spike sessions keep their own prefixes on every host, and tests that touch a
  real remote host never run by default.

## Open questions

**For the user**

1. Which machines, and which operating systems? A Windows host and a Unix host differ in
   paths, shells and which rex listeners exist.
2. Is the desktop machine on the same tailnet with its own Tailscale, or would it reach
   hosts only through rex?
3. Is "one project lives on one host" acceptable, or is the wish to move a running lane
   between machines?
4. Should the task board be one board across hosts, or one per host? The proposal gives
   each host its own store, shown together.
5. Is installing the `keitora` CLI on each host by hand acceptable for now?
6. Should Keitora own the host list after all, for hosts the user does not want in rex's?

**For rex's authors**

1. Is there, or will there be, a way to limit what a caller may do?
2. How should a third-party client pair as a device? Is the `ssh://` transport usable
   outside the `rex` CLI?
3. Is there a supported way to run a program and receive its output as a byte stream
   rather than a terminal screen?
4. Is `host_id` stable across server upgrades and reinstalls, and is it safe to treat as
   an identity?
5. Do labels and status records survive a server restart with `--restore`?
6. Is there a way to be told a file or folder changed on the host?

## Experiments for when a second machine is available

All of these need the user to set up the connection first. None is run without that.

| # | Experiment | Settles |
|---|---|---|
| 1 | Connect the Rust client to `host-b` over its Tailscale HTTPS address; call `server.status` and `server.whoami`. | Whether a normal TLS WebSocket client is enough; what the principal looks like; whether the named-pipe classification problem has a network twin. |
| 2 | Open a terminal block on `host-b` in a named folder, attach its data stream, type, resize. | Whether the seed and re-seed timings hold; the real typing latency; whether the folder is honoured. |
| 3 | Run a real agent on `host-b` and watch `program_status_changed` from `host-a`. | That status reaches a remote client unchanged, with and without Keitora's hooks on the host. |
| 4 | Drop the network for 10 s, then for 2 minutes, during output. | That token reconnect and stream resume work inside 60 s, and what the fallback costs outside it. |
| 5 | Send typed text and Enter over a slow or relayed link, many times. | Whether the 300 ms hold survives a network, or needs the reply-ordered form. |
| 6 | Sleep `host-a` for an hour with a turn running on `host-b`, then reopen. | That the lane is adopted by label and its status is current. |
| 7 | Run a helper-style command on `host-b` three ways: result by file download, by framed line on the terminal, through a tunnel. | Which result channel the helper uses; the per-call cost of each. |
| 8 | Download a large diff and a transcript through the `fs` block. | Whether on-demand diff is fast enough to feel usable. |
| 9 | Connect two Keitora homes to one host. | That the ownership label keeps them apart. |
| 10 | Restart the rex server on `host-b` with sessions open. | What survives: labels, status records, the agent itself. |
| 11 | Compare `host_id` before and after a rex upgrade on `host-b`. | Whether `host_id` can be the stored identity. |

## Status

Built on `llm/karl/keitora/rex-only`: the "Reconnect across network loss" list above, against
the local server and the fake one. Nothing here has run over a network.

- The control client continues with `reconnect_token`; a data stream resumes with its byte
  count; each connection pings every 5 s and counts as down after 15 s of silence;
  `session.create` carries an `idempotency_key` and is sent once more after a lost reply.
- The local policy makes one resume attempt, since a local server that cannot be reached is
  gone. A network endpoint would use a policy that retries inside the server's window.
- Enter already waited for the text write's reply before its hold; a test now proves it.
- The label search before re-creating a session was not built: the idempotency key does that
  job and returns the block id.

Corrections to this document, from the real server (1.0.1, API revision 31):

- A RESUME count that is too high or too low is refused with reason `0x03` and close 1008. The
  API reference says `0x05` for too high.
- Too few bytes is refused, not re-sent. The count must equal what the server believes it sent,
  so bytes lost in flight make a resume fail and fall back to a fresh stream. How often that
  happens over a real network is unknown.
- A repeated `idempotency_key` returns the earlier response even after that session was
  destroyed. Keys must be unique per create.
- A reconnect token and a RESUME both take over from a connection that is still open.

Not built, and waiting on the questions above or a second machine: the TLS endpoint, several
servers behind a router, any interface for hosts, the helper.

### The first milestone, as built

A remote terminal lane exists end to end on `llm/karl/keitora/rex-only`, run only against a
second test server on the same machine over loopback TLS.

- `keitora-rex` reaches `https://` addresses with certificate checks that a release build cannot
  turn off, and loopback `http://`.
- `keitora_live::remote` holds the hosts a home uses and its remote lanes
  (`remote-hosts.json`), checks each host's `host_id` on connect, and routes panes by host.
  New session labels carry a random id stored in the home (`home-id`); the earlier path-based
  tag is still read on the local machine.
- The app shows a used host as a group in the rail, has a Hosts section in Settings (add,
  remove, accept a changed identity, new lane) and refuses everything that needs the host's
  disk with one line saying why.

Since then: a harness run (`remote-lane-smoke`) drives the app window against the two test
servers through add host, create lane, typing, the refusals, restart and adoption, unreachable
and a changed identity. A remote lane no longer draws the folder, shell and diff buttons; an
unreachable host's lane is greyed; a lane in a folder the host does not have is refused, by
asking the host's terminal (`list_dir`).

Known gaps:

- Nothing has run against a second machine, a real Tailscale certificate or another machine's
  shell. The host list's item fields come from the API schema; this machine's list is empty.
- A refused connection now reads as unreachable at once (about 6 s in the window run on
  Windows) and a silent link as reconnecting within 4 s; that 4 s wait is untested on a slow
  real link, where it could make a host flap.
- Sessions under a lost random home tag belong to no home; nothing ends them.
- The agent is started by its bare command name, with no arguments, so it must be on the
  host's `PATH`.

### Facts found later, on an isolated private rex server (1.0.1)

- After a server restart (a stop or a kill) every session and block returns under the same
  ids as a new bare shell with a cleared screen: no program, no status records, no resume
  records. Rex resumes nothing itself. Keitora now remembers the server's `instance_id`; on a
  new run the local home ends the restored shells and resumes each lane once, and a lane on
  another machine ends with a line saying the host's server restarted.
- Rex refuses a plain TCP listener (`--extra-listen http://127.0.0.1:...`) unless
  `--allow-anonymous` is given. The loopback `http://` endpoint in `keitora-rex` therefore has
  no supported use yet, and the network transport has still only run against the test server.

