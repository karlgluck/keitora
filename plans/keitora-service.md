# Keitora as a service on its machine

Status: proposal. Nothing here is built.

## Goal

A workflow can assign work to an agent that is able to do it, on whichever machines are
available right now. For that, agents on this machine, and on other machines the user's rex
servers connect, can ask a machine's Keitora three things: what the machine can do
(capabilities), what it is busy with (lanes and locks), and where a piece of work could run.
A staged workflow (a coordinator with lanes, a concierge that asks the user) uses that without
depending on it.

The first version treats every machine as equally capable. The shapes below are chosen so
that differences can be added without changing them.

## The rule that shapes it

The workflow stays generic. It names what it needs as a requirement with a shape: a
placeholder a project fills in, and a contract the filler must meet. Keitora is one filler.
A project without Keitora fills the same placeholder with its own helper and loses nothing.

So this spec adds no Keitora words to a workflow document. It lists the shapes a workflow asks
for and says how Keitora meets each one:

| The workflow asks for | Its contract | Keitora's filler |
|---|---|---|
| A machine lock: a name and a helper | One lock per machine. The job's process holds it, not the session. It has a timeout, can be cancelled, and says who holds it. Never held while waiting for the user. | `keitora lock run <name> -- <command>` |
| Who is running, and where | Per lane: is an agent there, is it working or waiting | `keitora status --json`, and the same over rex |
| A way to put a question to the user | Questions and answers are files; one agent asks | Keitora shows the pending files and writes the answer file (later stage) |
| What can do this work | The work states what it needs; the answer is the places that have it and are free | `keitora place --needs <requirements>` |
| An idle worktree for a small task | No worker in it, a clean tree, nothing unmerged | Keitora's dispatch pool, which is per checkout |
| A pool of checkouts any coordinator may use | A record of who claimed each, changed only under a lock | `keitora pool claim`, writing the project's own record |
| A way to send a recorded task to a lane | The record is the project's file; the lane reads it | `keitora task dispatch --file <path>` |
| Word that a file changed, or that a worker reported | A message that names the file and commit; never the content | A message to the lane's or coordinator's rex session |
| A place to run a worker | A lane (a worktree) and a session found by its folder | The lane's rex session |

A workflow document keeps saying "the machine lock helper". The project's agent entry file
says which helper that is.

## What rex gives us

Read from the running server's own API description (server 1.0.1), not yet exercised:

- A connected client can offer **actions**. Another client asks for one with `client.perform`
  and waits for the answer; the offering client answers with `client.reply`. From a shell:
  `rex -S <host> -C <client label> do <action> key=value`.
- `client.inspect` lists the actions a client offers, with a JSON Schema of each one's arguments.
- A client can carry a label (`client.set_label`), and `target.resolve` finds a client by label.
- `-S` names another machine's server, so the same call works across machines once the
  servers are connected.
- The server tells the offering client who is asking (its principal).

Limits that shape the design:

- `client.perform` waits at most 30 seconds. An action cannot block until a lock is free.
- An action exists only while its client is connected. Keitora closed means no service.
- Keitora holds several connections to rex today. One of them must be the labelled one.

To verify before stage 2: how a client declares its actions, what a caller sees when the
label matches no client or two, and what principal a caller from another machine carries.

## Design

### Built on what Keitora already does

Keitora already assigns work to lanes by itself: a task store shared by a project's
worktrees, a dispatch pool, and a dispatch that puts a task on a lane and sends it when that
lane's session is idle. A coordinator and a concierge automate the same thing by hand, in
files. So they drive Keitora's mechanisms; this proposal does not build a second set.

| What a coordinator does | The Keitora mechanism it uses | Missing today |
|---|---|---|
| Records a worker before dispatching it, and updates it after | none: the record is its ledger and the committed dispatch file | nothing; Keitora must not keep a second record |
| Sends a stage to a lane | `keitora task dispatch --worktree <lane>`: sent when the lane is idle, pending until then | a dispatch that points at the project's file; another machine's lane |
| Gives a small task to an idle worktree | `keitora task dispatch <id>`: the app picks from the pool, idle first, else the shortest queue | a pick that knows what the work needs and whose lanes these are |
| Checks who is running, quiet or reported | `keitora task watch`, `keitora status` | nothing on one machine |
| Learns a worker has finished | The worker ends with `keitora task review`; the watch shows it | nothing |
| Orders work that depends on other work | `keitora task block` | nothing |
| Claims and releases a pool checkout | none | `keitora pool claim/release`, on the project's own record |
| Serialises timed and GPU runs | none | `keitora lock run` |

Keitora sends work to the agent session that lives in a lane, and never starts one. A
workflow allows exactly that worker: an interactive session in the lane's folder, found by
its folder, under the same rules as a background worker. So no workflow rule changes. A
coordinator that dispatches through Keitora gets workers that are visible, outlive it, and
that the user can type into; one that starts its own background workers still uses the
locks, the placement and the pool.

So the new work in this proposal is additions to dispatch, not a new system: a dispatch that
points at the project's own task file, what the work needs (capabilities), lanes on other
machines (the service), a pool of checkouts, and locks.

### Where tasks live

A project keeps its tasks its own way. Keitora's task store is one way, good for a person
dispatching by hand on one machine. A staged workflow has another: a committed ledger with
one writer, a committed dispatch file per worker, notes and a progress log, all on the work
branch and pushed to a backup ref at every pause. Its rule is that files are the only state,
so that any session on any machine can continue from them.

Keitora follows the project's way and never becomes a second record:

- **The record is the project's files.** Keitora writes none of them. It already reads a
  worktree's workflow state file to show the stage, and stays read-only there.
- **A dispatch names a file.** `keitora task dispatch --file <path> [--id <dispatch id>]
  [--worktree <lane>]` queues a short message for the lane: the dispatch id, the file, and
  the commit to read it at. The lane's session reads the file from its own checkout. What
  Keitora keeps is a delivery note (queued, sent, the lane went idle), local and disposable.
  Losing it loses nothing the ledger does not have.
- **Git carries the files.** On one machine the lanes share a repository, so a commit is
  visible at once. Between machines the branch travels by the pushes the workflow already
  makes. Nothing new is needed for the content.
- **Rex carries the notice.** What files cannot do alone is tell the other side that
  something changed, or show who is alive. A message through rex does the first ("dispatch
  `<id>` is committed at `<sha>`", "report `<id>` is committed at `<sha>`"); the service does
  the second. A lost message costs a delay, never state: the reader finds the file on its
  next status check, as it does today.
- **Live state is asked, not stored.** Who holds a lock, which lanes are idle, the order of
  a queue: each machine's Keitora answers for itself when asked. None of it is copied to
  another machine, so there is nothing to keep in step.

Two alternatives were weighed and set aside:

| Alternative | Why not |
|---|---|
| A shared live database | A second record beside the files, which the workflow forbids. It needs a server that is always up, and a project without Keitora cannot read it. The only data that must be live is the kind each machine already answers for itself. |
| A folder synchroniser between machines | It copies files with no order and no single writer: two machines writing one file leave a conflict copy, and a repository's own folder must never be synchronised this way. It would be a second transport beside git with weaker guarantees, and it still gives no notice and no liveness. |

What this leaves open is raw evidence. A workflow keeps it outside git, on the machine that
produced it. A coordinator that uses a lane on another machine needs a way to read that
lane's evidence (open question 10).

### The service

Each running Keitora labels one rex connection `keitora` (a Test home or a second home adds
its tag: `keitora-<tag>`) and offers actions under the `keitora.` prefix. Every action takes
and returns JSON, and each has a `keitora` CLI form that works the same with `--host <label>`.

First actions, all read-only:

| Action | Answer |
|---|---|
| `keitora.status` | What `keitora status --json` prints: the rex link, each lane's session and its state |
| `keitora.lanes` | Projects and worktrees with a lane, each lane's agent and state |
| `keitora.locks` | Each lock: its holder (lane, command, since), and who waits, in order |
| `keitora.load` | How busy the machine is now: working lanes, lock holders, processor and GPU use |
| `keitora.capabilities` | What this machine offers: see "Capabilities" |

A caller on the same machine never needs the service for these: the CLI reads the same store.
The service is how another machine asks.

### Locks

> **Superseded.** Locks were built as a separate tool, `syslockrun`, which Keitora ships and
> shows in its dock. The `keitora lock …` commands below were never built; read them as the
> thinking that led there.

A lock belongs to one machine and has a name (`machine` by default; a project may name more,
such as `gpu`).

- **Holding.** `keitora lock run <name> [--timeout <d>] -- <command>` waits its turn, takes the
  lock, runs the command, and releases the lock when the command's process ends, whatever the
  way it ends. The exit code is the command's.
- **What holds it.** An operating-system lock (a named mutex on Windows, a locked file
  elsewhere), so a killed job frees it and no heartbeat is trusted. Keitora does not need to be
  running for a job to take or free the lock.
- **Existing helpers.** A project that already has a lock helper gives its mutex name in the
  registry, and Keitora takes that same mutex. Jobs started the old way and the new way then
  exclude each other. There is never a second lock.
- **The record.** Beside the lock, Keitora's store keeps who holds it (lane, command, process,
  since) and who waits. The record is for people and for ordering. It is never the proof that
  a lock is held: the operating-system lock is.
- **Order.** An operating-system lock has no order, so `lock run` keeps one: a waiter joins
  the line in Keitora's record and tries for the lock only when it is first. Waiters go in
  arrival order. `keitora lock next <name> <waiter>` moves one to the front: this is how a
  concierge decides who goes next. A job that takes the lock the old way, without
  `lock run`, skips the line but still excludes everyone, so order is best effort and
  exclusion is certain.
- **Several locks.** A job that needs two of Keitora's locks names both in one `lock run`,
  and Keitora always takes them in name order. A tool's own lock stays the tool's and is
  taken inside, after Keitora's: that is the one acquisition order.
- **Asking.** `keitora lock status [<name>]` says who holds it and who waits.
  `keitora lock cancel <waiter>` takes a waiter out of the line. Nothing kills a holder's job:
  only the session that started a process ends it.
- **Waiting for the user.** Keitora knows from a lane's hooks when its session waits for
  input. A lock held by a lane in that state is flagged in `lock status` and on the rail.
  Keitora never releases it: the job may be running correctly while the session asks
  something else. Acting on the flag stays the coordinator's or concierge's duty.

#### Checked against a workflow's machine rules

| The workflow's rule | Met by |
|---|---|
| Exactly one machine-wide lock; a second one is retired | Keitora takes the project's existing mutex by name, so it is the same lock |
| Every timed or GPU job takes it | The dispatch file gives the command as `keitora lock run ... -- <command>`; Keitora cannot make a job use it |
| The job holds it, not the session | The operating-system lock is held by `lock run`'s process and freed when it ends |
| A timeout, cancellable, says who holds it | `--timeout`, `lock cancel`, `lock status` |
| A run waiting for the lock records since when | `lock run` prints when it started to wait and when it got the lock; `lock status` shows both |
| A tool's own lock is never bypassed; one acquisition order | See "Several locks" |
| One build or heavy run per checkout | A lock scoped to the lane (`--lane`), same mechanism; not in the first stage |
| Check for foreign load before trusting a timing | `keitora.load`: working lanes, lock holders, and processor and GPU use at that moment |
| Release before waiting for the user | The flag above; the rule stays the workflow's |
| Never kill a process you did not start | `lock cancel` removes a waiter only |
| The concierge orders the lock queue | `lock next` |
| The concierge sets priority, pauses a coordinator, asks for a release | These stay directive files. Keitora only delivers the notice that one is committed |

### Capabilities

A machine's Keitora answers what the machine offers as a flat list of labels, each with an
optional value:

```json
{
  "host": "host-a",
  "capabilities": { "os": "windows", "agent.claude": "2.1", "gpu": true, "lock.machine": true },
  "lanes": [ { "project": "proj", "worktree": "alpha", "agent": "claude", "state": "idle" } ]
}
```

- **Where they come from.** Some Keitora finds itself (the operating system, which agent CLIs
  are installed and their versions, which locks exist, which projects are checked out). The
  rest the user states in the registry, per machine: `gpu`, a tool that is installed, a label
  that means something only to their workflow.
- **No fixed vocabulary.** A label is a name the workflow and the machine agree on. Keitora
  matches labels; it does not know what `gpu` means. This is what lets the list grow without
  a change to Keitora.
- **First version.** Every machine answers the labels Keitora finds itself and nothing else,
  so machines differ only in which projects they have and how busy they are.

### Requirements and placement

Work states what it needs in the same labels: `--needs gpu --needs agent.claude`, with a
value where one matters (`os=windows`). A workflow document says "this stage needs: ...";
it does not say how the place is found.

`keitora task dispatch` takes the same `--needs`, and its pick honours them. `keitora place`
is that pick without the dispatch, to look before assigning:

`keitora place --project <p> [--needs <label>[=<value>]]... [--host <label>]...` answers the
candidate places, best first:

```json
[ { "host": "host-a", "worktree": "bravo", "agent": "claude", "state": "idle",
    "locks": { "machine": { "held": false, "waiting": 0 } } } ]
```

- A candidate is a lane the asker may use, on a machine that has every needed label. Which
  lanes those are follows from who owns them: see "Whose lanes".
- Order: an idle lane before a busy one; then the machine whose needed locks are free; then
  the machine with fewer working lanes. The order is advice. The caller, a coordinator or a
  concierge, decides.
- `place` asks this machine and every host Keitora knows (its Hosts settings), each through
  that host's service, and leaves out a host that does not answer, naming it.
- `place` itself assigns nothing. A lane changes hands only by a claim.

### Whose lanes

A workflow's lanes are not a common pool. They come in two kinds, and Keitora has to tell
them apart:

- **A coordinator's own lanes.** The linked worktrees of its checkout, made for its task.
  They are reserved by how they are made: no other coordinator can use them, and nothing
  needs claiming. For these, `place` only answers which of the asker's own lanes is idle and
  has what the work needs. They are all on the coordinator's machine.
- **Pool checkouts.** Generic checkouts any coordinator of the project may use, one clone
  each, with a record of who has claimed each one, changed only under a lock. A coordinator
  claims one, uses it, and releases it. This is the only kind that can be on another
  machine, since a clone needs nothing from the coordinator's checkout but a fetch.

So reaching another machine means claiming a pool checkout there, and the claim is the
reservation. Nothing more is needed.

How these map onto Keitora:

- **The dispatch pool is the first kind.** A Keitora project is one checkout with its
  worktrees, and its dispatch pool picks among those worktrees. That is a coordinator
  choosing an idle worktree of its own, which is what a workflow does with a small task.
  No owner is needed: the checkout is the owner. The pick should use the workflow's meaning
  of idle (no worker or session at work, a clean tree, nothing the main line lacks), where
  today it looks only at the session and the queue.
- **Pool checkouts are new to Keitora.** Each is a separate clone, so Keitora sees each as
  its own project. A project names its pool checkouts as a group in the registry. They are
  not in any dispatch pool until claimed.
- The asker says which checkout it coordinates (`--as <project>`, by default the project
  the command runs in). Its candidates are that checkout's worktrees, then free pool
  checkouts of the group on any host.

Claims:

- `keitora pool claim <checkout> --for <coordinator> --task <name> --branch <branch>` and
  `keitora pool release <checkout>`. `keitora pool status` lists each pool checkout with its
  claimant, task, branch and since when. Bringing the branch in and out stays the
  coordinator's git work.
- The record is the project's own. A project that keeps a registry file under a mutex names
  both in Keitora's registry, and Keitora reads and writes that file in its shape, under
  that mutex. A coordinator that claims the old way and one that claims through Keitora
  then see one record. Only a project with no such file gets Keitora's own.
- A claim from another machine is the one place this proposal changes state over the
  network. It is an action (`keitora.pool.claim`) that the lane's own Keitora carries out
  under its lock, so two askers cannot both get the lane.
- Releasing follows the workflow's own rule (the worker has stopped, the work is fetched back
  and backed up, the tree is clean). Keitora checks what it can see (no session at work, a
  clean tree) and refuses otherwise; the rest stays the coordinator's duty.
- Who gets a free checkout, and who must give one up, stays the concierge's decision, sent
  as a directive file. `pool status` is what it reads to decide.

### Across machines

A lock guards a machine's own resource, and only a job on that machine uses the resource. So
the holder is always a local process, and no lock is ever taken over the network. What crosses
machines:

- **Reading.** `keitora status`, `keitora lock status` and `keitora capabilities` take
  `--host <label>` and ask that machine's service. `keitora place` asks them all.
- **Running there.** Work on another machine runs in a claimed pool checkout's session on
  that host, under `keitora lock run` there when it needs a lock. The dispatch request
  carries the dispatch id, the branch, the commit and the file's path, never the content;
  the checkout fetches the branch and reads the file. The report comes back the same way: a
  commit on the lane's branch, and a notice.

Locks shared by several machines (a licence seat, a deploy target) are not wanted yet and
are left out.

### In the app

The rail shows, per machine, each lock's holder lane and the number waiting. A lane that holds
or waits says so on its row. No new window.

### Who may ask

- Read-only actions answer any caller the rex server already accepted.
- `lock next` and `lock cancel` are local CLI commands in this proposal, not actions.
- A pool claim or release is the only action that changes state over the network (see
  "Whose lanes").

### When things fail

| Case | What happens |
|---|---|
| Keitora is closed | Local `lock run` still works. `--host` callers get "no Keitora answers on that host". |
| The job is killed | The operating system frees the lock; the next waiter takes it; the record is corrected on the next read. |
| A waiter's process is gone | Its place in the line is dropped on the next read. |
| The timeout passes while waiting | `lock run` exits with its own error code and never ran the command. |
| Two Keitoras on one machine | Each has its own label; the locks are the machine's, shared. |

## Stages

1. **Local locks.** Done, as the separate tool `syslockrun` (see the note under Locks).
   Originally: `keitora lock run/status/next/cancel`, the store record, the registry's
   mutex name. No rex. Useful alone: it replaces a per-project helper.
2. **Dispatch by file.** Built: a file dispatch rides the lane as a delivery note that
   closes when the lane's agent ends its turn, and the asking lane is told in one typed
   line. Not built: a board card that cannot be edited, and dispatch to another machine.
   Originally: `keitora task dispatch --file`, the delivery note, and the notice
   back to the coordinator's session when the lane goes idle. No rex service needed. With
   stage 1 this is enough for a coordinator on one machine to run through Keitora.
3. **The service.** The labelled connection and the read-only actions; `--host` on the read
   commands. Starts with the verifications listed under "What rex gives us".
4. **Capabilities and placement.** The labels Keitora finds itself, `keitora capabilities`
   and `keitora place` over a coordinator's own lanes, with the workflow's meaning of idle.
5. **Pool checkouts.** The group in the registry, `keitora pool claim/release/status` on the
   project's own record, and pool checkouts as `place` candidates, on this machine and then
   on other hosts. This is the stage that makes placement answer "which machine".
6. **The rail.** Locks shown per machine and per lane.
7. **Stated capabilities.** Labels the user adds per machine in the registry.
8. **Dispatch to another machine.** Dispatch by file to a claimed pool checkout on another
   host, served by that host's Keitora.
9. **Questions.** Keitora reads a workflow's pending question files and writes answer files.
   Needs its own proposal: the file shapes belong to the workflow.

Stages 1 to 7 can be built and tried on one machine. Stages 5 and 8 need a second machine
connected to be proven across machines.

## Open questions

1. Lock names: one `machine` lock only, or named locks from the start? Proposed: named, with
   `machine` as the default.
2. Where the lock's configuration lives: the registry (per machine) or the project's
   `keitora.toml` (shared)? Proposed: the registry, since a mutex name is a machine's.
3. May a caller on another machine reorder or cancel waiters? Proposed: no, until there is a
   reason.
4. A pool claim arrives over the network. Who may claim on a machine: any caller its rex
   server accepts, or only named ones? Proposed: any accepted caller at first, since the
   machines are all the user's.
5. A pool checkout exists only where the project is cloned. Should a machine without one count
   as a candidate (it would need a clone first)? Proposed: no at first; list such machines
   separately as "capable, no pool checkout".
6. Does a dispatch by file need any entry in Keitora's task store, so that it shows on the
   board, or only a delivery note on the lane? Proposed: a card that is a view of the file,
   never edited from the board. To settle by reading the dispatch code.
7. Does a requirement ever need more than "has this label" or "label equals value" (a
   minimum version, free memory)? Proposed: start with those two; add comparisons when a
   workflow needs one.
8. Should Keitora's dispatch pool adopt the workflow's meaning of idle for every project, or
   only for a project that asks? Proposed: only on request, since a clean tree is not what a
   person dispatching by hand expects.
9. Should the service also answer when Keitora's window is closed (a background process)?
   Proposed: no; local locks work without it.
10. How does a coordinator read raw evidence that a lane on another machine keeps outside
    git? Candidates: the lane's session copies what the report cites into a committed
    record; or a read-only file action on the service. Not needed on one machine.
11. Between machines the branch travels through the shared remote. Should a pool checkout
    instead fetch straight from the coordinator's machine over a rex port forward? Faster,
    and untried. Proposed: the remote first.
