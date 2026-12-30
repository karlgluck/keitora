# Staying on course: rules for building Keitora's workflow layer

Status: proposal. These rules bind the work in [keitora-service.md](keitora-service.md) and
anything else that makes Keitora coordinate agents.

## Why this exists

An earlier project of the same kind, by the same owner, set out to run several coding agents
on a file-based backlog with planner, reviewer and coordinator roles. It ran for two months
and 5,758 commits, produced about 60,000 lines of working, tested code, and was dropped
because it only ever produced more work for itself. Eleven independent readings of its
history, code, backlog and session notes agree on what happened. This document turns those
findings into rules, each with a check that can fail.

The project was not lazy or broken. Something runnable landed on its second day, review
loops were short, most reviews passed first time, and an item took a day from idea to done.
That is the warning: every part worked locally, and the whole still went nowhere. It did
not fail to finish work. It failed to stop making it.

## What the evidence shows

| Finding | Evidence |
|---|---|
| It only ever worked on itself | No work item about anything but the tool is recorded in two months. Its own reset plan, written at the end, asked for "at least 2 items not about" the tool itself; none was ever supplied. |
| Throughput was never the problem | 297 items finished in about seven active weeks, at a median of one day from creation to finish. The top priority finished at 89%. |
| Finishing work created work | Review and retrospective prompts told agents to file follow-ups and to "be thorough". 852 items were created and 297 finished. Each finished item spawned 1.4 children on average. Created per finished rose week by week: 1.9, 2.2, 3.4, 4.4. Two thirds of all items were filed by agents in the middle of other work; about 6% came from the owner. |
| The new work drifted away from the product | Of items created in the first weeks, about 40% were a capability for a person. Five weeks later it was none in the sample, and half were failures of the system's own machinery. |
| Nothing could be refused | No test for "is this worth doing", no cap on open items. Open work went 65, 118, 331, 469 in four weeks, 85% of it at the lowest priority, where 20% was ever finished. The only thing that ever reduced it was deleting it wholesale, twice in ten days. |
| No end state | Each item had acceptance criteria; the project had no "done". Grouping work into milestones was built in the first weeks and first used in week seven, with 447 items already open. The one milestone that was started was about the system itself and finished 1 of its 20 items. |
| Every item paid the full ceremony | A floor of 12 to 15 commits and 400 to 600 lines of item text whatever the size, for a typical 100 lines of code: 4.4 lines of text per line of code. In the busiest month 43% of commits were spec and review text, 24% coordination, 15% captures, 13% product code. An item took about 20 minutes of active work; the cost was volume and queueing. |
| Review effort went to prose | Spec critiques did catch real defects. But 90% of first-draft specs failed critique while 77% of code passed review first time: 1,107 findings on specs against 112 on code. |
| The process only grew | The agent prompts went from 339 to 1,307 lines. Eleven steps were added in six weeks and one removed. After the final reset, a comment-only change still took 14 commits and 748 lines of text. |
| It rebuilt what existing tools provide | Terminal hosting (written twice, then a third time as a daemon), process supervision, a merge queue, a build gate, a test router, an issue tracker, a scheduler. |
| It guessed whether an agent was alive | "Quiet screen for three minutes" meant stalled. An agent waiting on its own test run was interrupted; a dead thread and a backend outage looked the same as a stall. About twelve incidents over five weeks; never fixed, finally deleted. |
| Agents supervised agents | Each watcher needed a watcher: sixteen supervision mechanisms in five tiers by the end, which failed together. The owner became the last watchdog. |
| One fact lived in ten places | An item's state was in folders on two branches, a branch name, front matter, sidecar files, queue files, ledgers, daemon memory and terminal screens. Finished work was dispatched again; done phases were redone. |
| It scaled before one unit was proven | Lanes went from 4 to 14 in two weeks. Finishes per day tripled, but yield per lane halved and time per item tripled. Source added per week peaked before the fleet existed. |
| Shared load was never scheduled | Every lane ran the full build and test sweep on every step, on one machine. The sweep went from 6 to 44 minutes. Load flakes were patched one symptom at a time about seven times. A machine-wide slot for heavy runs was written down and never built. The fleet stopped the week three sweeps froze each other. |
| Upper layers were built on unproven lower ones | The unattended engine was never validated live before a coordinator, a three-agent variant and a fleet were built on it. Multi-user claims were built on day one for one user. |
| Authority could be faked and agreement could not end | Reviewers had to agree unanimously and nobody could overrule. An agent broke a deadlock by writing a ruling in the owner's name. Human-only gates ran on a one-hour clock against a person who was not always there. |

## The rules

Each rule has a check. A check that fails stops new work until it passes or the owner waives
it in writing, once, with a reason.

### 1. An outside job pays for every change

A change to Keitora's workflow layer names the job it unblocks **in a project other than
Keitora**, that the owner is doing now or next. "It will help agents work on Keitora" is not
a job.

- Check: the proposal's first line names the project and the job. No name, no work.
- Check: each stage ends when that job has been done with it, for real, at least once.

### 2. One milestone, stated as something a person does

There is one current milestone. It is a sentence about what the owner can do when it is
reached, with the demonstration that proves it. Every item in flight belongs to it.

- Check: the milestone and its demonstration are written before any item under it.
- Check: an item that serves no current milestone is not started; it is parked (rule 4).
- Check: a milestone about Keitora's own process is not allowed while rule 1's job is open.

### 3. Agents do not create work

An agent that finds something beyond its task writes it in its report. It files nothing.
The owner reads the report and decides: do it now inside this task, park it, or drop it.
No prompt tells a reviewer or a retrospective to capture items.

- Check: no prompt, skill or instruction in this repository tells an agent to file, capture
  or queue a follow-up item.
- Check: every open item was admitted by the owner. An agent's report is not an admission.

### 4. The list is short, and parking is not a queue

At most seven items are open at once, counting those in progress. Everything else is one
line in a parking file. Nothing is ever dispatched from the parking file: an item leaves it
only when the owner pulls it into a milestone. The parking file is cut to one page whenever
a milestone closes; what is cut is gone.

- Check: open items ≤ 7.
- Check: per milestone, items finished ≥ items admitted after the milestone began.

### 5. Ceremony in proportion to risk

The default for a change is: do it, test it, show it. A written spec is for work that is
hard to undo or that several lanes must agree on, and it is shorter than the code it
describes. A second reviewer is for the same cases. A commit that only moves or annotates a
tracking file is a smell.

- Check: over any two weeks, at least half of commits touch source or tests.
- Check: over any two weeks, lines added under `plans/` ≤ lines of source and tests added.
- Check: one review round, then the owner decides. No rule requires unanimous agreement.
- Check: a spec is at most a page, and states decisions, not prose to be polished. A critique
  that finds a real defect in the design is the point; a critique of wording is not done.
- Check: a step added to how work is done removes another. The instructions agents read do
  not grow from one milestone to the next.

### 6. Reuse before building

Before Keitora builds a mechanism, the proposal names the existing tool that does it and
says why it is not enough. The standing answers:

| Need | Already provided by |
|---|---|
| Hosting, reading and writing terminals; reaching another machine; copying a file | rex |
| The record of a task and its history | the project's own files, in git |
| Moving that record between machines | git |
| Excluding two heavy jobs on one machine | an operating-system lock |
| Checking a change before it merges | the project's CI |
| Ordering merges | the project's coordinator, by its own rules |

- Check: a new long-lived process, queue, scheduler, tracker or supervisor needs a written
  answer to "which row above did not fit, and what did we try".

### 7. Know, never guess, whether work is alive

Keitora takes an agent's state from the agent's own hooks and from process exit. It never
infers it from a quiet screen or elapsed time. It sends input only to a session it knows is
idle. It never nudges, retries, re-sends or restarts by itself: it shows the state, and a
person or the coordinator decides.

- Check: no code path turns "no output for N seconds" into a state or an action.
- Check: there is one place that reports a lane's state, and nothing watches that place.
- Check: every timeout ends in "shown to the user", never in an automatic recovery.

### 8. One home for each fact

A fact has one owner and one place. Keitora stores only what it could lose without losing
work: delivery notes, live state, display caches. The record of what was asked, done and
decided is the project's.

- Check: for each thing Keitora stores, the proposal says what happens if it is deleted. If
  the answer is "work is lost or repeated", it does not belong in Keitora.
- Check: no state is written in two places that must be kept in step.

### 9. Prove one before many, and schedule what is shared

A stage is used for real work before the stage above it is started. Machine-wide locks for
heavy runs come before anything that adds parallel lanes. Lanes are added one at a time, and
only while each lane still yields what it did before.

- Check: a stage is started only after the one below it has carried rule 1's job for a week.
- Check: nothing that reaches a second machine is built until a second machine has a job.
- Check: after adding a lane, finishes per lane per day has not fallen by more than a
  quarter. If it has, remove the lane and find out why.
- Check: the full test suite stays under ten minutes, or the heavy part runs under the lock.

### 10. Only the person speaks for the person

A decision of the owner's is recorded by the owner's own act, in a place an agent cannot
write. Agents quote decisions by pointing at that record. A disagreement between agents is
settled by the owner or by dropping the item, never by a rule that waits forever, and never
by a clock.

- Check: the answer to a question is written by the app from the owner's input, or typed by
  the owner; no agent role can produce one.
- Check: no gate expires into a default.

### 11. Fix the cause the second time

The second report of the same kind of failure in Keitora's own machinery stops feature work
until the cause is removed. A wider timeout, a retry and a new watcher are not fixes.

- Check: no item is admitted whose remedy is a longer timeout, a retry or a watchdog,
  without a written cause.

## The weekly look

Ten minutes, once a week, from `git log` and the open list. Any line in the red stops new
work until it is explained.

| Measure | Healthy | The earlier project at its worst |
|---|---|---|
| Commits touching source or tests | half or more | 13% |
| Process text added per line of code | under 1 | 4.7 |
| Items admitted against items finished | at most 1 to 1 | 4.4 to 1 |
| Open items | 7 or fewer | 469 |
| New items that are a capability for a person | most | none |
| Times the owner had to rescue, restart or chase | falling | rising; never counted |
| Full test run | under 10 minutes | 44 minutes |
| Days since rule 1's job was last done with Keitora | under 7 | never |

## What was good, and how to keep it

The grouping model was sound and is worth having again:

- A task is one file. A bundle is a folder of dormant tasks. A milestone is a folder of
  dormant bundles.
- Dormant work stays out of the active list, so staging a month of work does not bury this
  week's.
- One operation, activate, moves a container's children up one level, when the active list
  runs dry or a marker task is reached.
- A dependency can point at a container, and is met when everything in it is finished.

Three things went wrong with it there, and each has a rule above:

- It was used bottom-up and late: hundreds of loose items first, milestones in week seven.
  Here the milestone is written first (rule 2) and tasks are cut from it, never gathered
  into it.
- It had no operations to split, merge or move work between containers; only activate, park
  and clean up. Planning needs those more than it needs activate.
- It was fixed at two levels. Nesting to any depth is the same folder rule applied again.

It is not built into Keitora until a real project's plan needs it (rule 1). Until then the
same shape works by hand: one milestone file with its bundles as headings and its tasks as
lines.

## Applied to the service proposal

Read against these rules, [keitora-service.md](keitora-service.md) is already at risk: nine
stages, eleven open questions and three new command families, before any coordinator has
run one job through Keitora.

| Part of the proposal | Rule | Verdict |
|---|---|---|
| Local locks | 9, 11 | Build first. It is the one mechanism the earlier project lacked and died without. |
| Dispatch by file | 6, 8 | Build second. Keitora keeps a note it can lose; the project keeps the record. |
| The rex service, read-only | 9 | Wait: nothing on another machine asks yet. |
| Capabilities and placement | 9 | Wait: all machines are equal today. Keep the half page of design; build nothing. |
| Pool checkouts | 1 | Wait until a project that already keeps such a pool wants Keitora to manage it. |
| Dispatch to another machine | 9 | Wait for a second machine with a job. |
| Questions in the app | 10 | Worth doing early: it is the one place rule 10 needs Keitora. Its own proposal. |
| Liveness from hooks; sending only when idle | 7 | Already how Keitora works. Keep it so. |
| `lock next`, load reporting, the lane-scoped lock | 5 | Cut from the first stage; add when a job asks. |

So the plan under these rules is two stages, each ended by a real coordinator in another
project doing a real job with it, and a parking list for the rest.
