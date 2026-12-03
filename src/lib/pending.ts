// What a Ready task waits on (its `pending` field), and the live pull-request state
// shown for the two that Keitora can follow itself: Merge and CI Playtest.

import type { TaskWithDeps } from "./tasks";
import { getTransport } from "./transport";

/** Every `pending` value with its label, in the order the picker lists them. */
export const PENDING: { value: string; label: string; hint: string }[] = [
  { value: "planning", label: "Planning", hint: "not started yet (no WORKFLOW_STATUS.json)" },
  { value: "implementation", label: "Implementation", hint: "the /workflow loop" },
  { value: "merge", label: "Merge", hint: "waiting for the GitHub merge queue" },
  {
    value: "ci_playtest",
    label: "CI Playtest",
    hint: "waiting for the tests on a [ci] push to its PR",
  },
  { value: "editor_playtest", label: "Editor Playtest", hint: "build and play it locally" },
  {
    value: "quiet_machine",
    label: "Quiet Machine",
    hint: "a local run that needs the machine to itself",
  },
  { value: "unblocking", label: "Unblocking", hint: "can't make progress yet; kept for later" },
];

export function pendingLabel(pending: string | null | undefined): string | null {
  if (!pending) return null;
  return PENDING.find((p) => p.value === pending)?.label ?? pending;
}

/** A pull request's live state, as the `pr_statuses` command reports it. */
export interface PrStatus {
  url: string;
  merge: string;
  ci: string;
}

export const MERGE_LABEL: Record<string, string> = {
  merged: "Merged",
  closed: "Closed",
  queued: "Queued",
  conflicted: "Conflicted",
  tests_failing: "Tests Failing",
  tests_running: "Tests Running",
  ready_to_merge: "Ready to Merge",
};

export const CI_LABEL: Record<string, string> = {
  building: "Building",
  build_available: "Build Available",
  build_failed: "Build Failed",
  no_ci_push: "No [ci] push",
};

/** A Ready card's status color. The names follow GitHub's status pills (open green,
 *  merged purple, queued orange, failing red, running yellow, draft gray). */
export type StatusTone = "green" | "purple" | "orange" | "red" | "yellow" | "blue" | "gray";

/** Each pending step's color before any PR state refines it: not moving is gray, in
 *  progress is yellow, an open PR awaiting merge is green, a local playtest is blue, and
 *  a run queued for a quiet machine is orange like a merge queue. */
export const PENDING_TONE: Record<string, StatusTone> = {
  planning: "gray",
  implementation: "yellow",
  merge: "green",
  ci_playtest: "yellow",
  editor_playtest: "blue",
  quiet_machine: "orange",
  unblocking: "gray",
};

export const MERGE_TONE: Record<string, StatusTone> = {
  merged: "purple",
  closed: "red",
  queued: "orange",
  conflicted: "red",
  tests_failing: "red",
  tests_running: "yellow",
  ready_to_merge: "green",
};

export const CI_TONE: Record<string, StatusTone> = {
  building: "yellow",
  build_available: "green",
  build_failed: "red",
  no_ci_push: "gray",
};

/** What a Ready card's status chip says and its color: the PR's merge state while it
 *  waits on Merge, the `[ci]` build while it waits on CI Playtest, else the step itself.
 *  Null when it waits on nothing. */
export function readyStatus(
  pending: string | null | undefined,
  status: PrStatus | undefined,
): { text: string; tone: StatusTone } | null {
  if (!pending) return null;
  if (pending === "merge" && status) {
    const m = status.merge;
    return { text: MERGE_LABEL[m] ?? m, tone: MERGE_TONE[m] ?? "gray" };
  }
  if (pending === "ci_playtest" && status) {
    const c = status.ci;
    return { text: CI_LABEL[c] ?? c, tone: CI_TONE[c] ?? "gray" };
  }
  return { text: pendingLabel(pending) ?? pending, tone: PENDING_TONE[pending] ?? "gray" };
}

/** The PR URLs whose state the board follows: every Ready task's PR (so a merged one
 *  offers Mark Done, whatever it waits on), sorted and without repeats. */
export function watchedPrUrls(tasks: TaskWithDeps[]): string[] {
  const urls = new Set<string>();
  for (const t of tasks) {
    if (t.status === "ready" && t.pr_url) urls.add(t.pr_url);
  }
  return [...urls].sort();
}

/** The `pending` a task should move to given its PR's state, or `null` to leave it:
 *  once the PR is queued or merged, a CI Playtest has given way to the Merge. */
export function followPending(
  pending: string | null | undefined,
  status: PrStatus | undefined,
): string | null {
  if (pending === "ci_playtest" && (status?.merge === "queued" || status?.merge === "merged")) {
    return "merge";
  }
  return null;
}

/** What Mark Done did to the worktree a merged task came from, as `task_mark_merged_done`
 *  reports it. */
export type ParkOutcome = { kind: "parked"; branch: string } | { kind: "skipped"; reason: string };

/** The toast for a merged task marked done: whether its worktree was parked, and if
 *  not, why. */
export function mergedDoneToast(
  id: number,
  worktree: string | null,
  park: ParkOutcome | null,
): string {
  if (!worktree || !park) return `Marked #${id} done`;
  if (park.kind === "parked") return `Marked #${id} done and parked @${worktree}`;
  return `Marked #${id} done; left @${worktree} as it was: ${park.reason}`;
}

/** Look up each PR's live state with `gh`; a PR that can't be read is left out. */
export function prStatuses(urls: string[]): Promise<PrStatus[]> {
  return getTransport().invoke<PrStatus[]>("pr_statuses", { urls });
}
