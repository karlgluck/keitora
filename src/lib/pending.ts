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

/** The PR status a Ready card shows for its pending step: the merge state while it
 *  waits on Merge, the `[ci]` build while it waits on CI Playtest, else nothing. */
export function prStatusLine(
  pending: string | null | undefined,
  status: PrStatus | undefined,
): { text: string; bad: boolean } | null {
  if (!status) return null;
  if (pending === "merge") {
    const m = status.merge;
    return {
      text: MERGE_LABEL[m] ?? m,
      bad: m === "conflicted" || m === "tests_failing" || m === "closed",
    };
  }
  if (pending === "ci_playtest") {
    const c = status.ci;
    return { text: CI_LABEL[c] ?? c, bad: c === "build_failed" };
  }
  return null;
}

/** The PR URLs whose state the board follows: Ready tasks waiting on Merge or CI
 *  Playtest that have a PR, sorted and without repeats. */
export function watchedPrUrls(tasks: TaskWithDeps[]): string[] {
  const urls = new Set<string>();
  for (const t of tasks) {
    if (t.status !== "ready" || !t.pr_url) continue;
    if (t.pending === "merge" || t.pending === "ci_playtest") urls.add(t.pr_url);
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

/** Look up each PR's live state with `gh`; a PR that can't be read is left out. */
export function prStatuses(urls: string[]): Promise<PrStatus[]> {
  return getTransport().invoke<PrStatus[]>("pr_statuses", { urls });
}
