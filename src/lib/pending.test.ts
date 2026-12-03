import { describe, expect, it } from "vitest";
import {
  followPending,
  mergedDoneToast,
  type PrStatus,
  pendingLabel,
  readyStatus,
  watchedPrUrls,
} from "./pending";
import type { TaskWithDeps } from "./tasks";

const URL = "https://github.com/me/proj/pull/7";

function task(
  id: number,
  status: TaskWithDeps["status"],
  pending: string | null,
  pr_url: string | null,
): TaskWithDeps {
  return {
    id,
    title: `Task ${id}`,
    description: "",
    status,
    priority: "normal",
    assigned_to: null,
    created_by: null,
    tags: [],
    branch: null,
    pr_url,
    pending,
    last_worktree: null,
    created_at: "2026-01-01 00:00:00",
    updated_at: "2026-01-01 00:00:00",
    blocked_by: [],
    blocks: [],
  };
}

const status = (merge: string, ci = "no_ci_push"): PrStatus => ({ url: URL, merge, ci });

describe("pendingLabel", () => {
  it("names known values and passes others through", () => {
    expect(pendingLabel("ci_playtest")).toBe("CI Playtest");
    expect(pendingLabel("later")).toBe("later");
    expect(pendingLabel(null)).toBeNull();
  });
});

describe("readyStatus", () => {
  it("colors the merge state like GitHub while waiting on Merge", () => {
    expect(readyStatus("merge", status("merged"))).toEqual({ text: "Merged", tone: "purple" });
    expect(readyStatus("merge", status("queued"))).toEqual({ text: "Queued", tone: "orange" });
    expect(readyStatus("merge", status("conflicted"))).toEqual({
      text: "Conflicted",
      tone: "red",
    });
    expect(readyStatus("merge", status("tests_failing"))?.tone).toBe("red");
    expect(readyStatus("merge", status("closed"))?.tone).toBe("red");
    expect(readyStatus("merge", status("tests_running"))?.tone).toBe("yellow");
    expect(readyStatus("merge", status("ready_to_merge"))).toEqual({
      text: "Ready to Merge",
      tone: "green",
    });
  });

  it("colors the [ci] build while waiting on CI Playtest", () => {
    expect(readyStatus("ci_playtest", status("tests_running", "building"))).toEqual({
      text: "Building",
      tone: "yellow",
    });
    expect(readyStatus("ci_playtest", status("ready_to_merge", "build_available"))?.tone).toBe(
      "green",
    );
    expect(readyStatus("ci_playtest", status("tests_failing", "build_failed"))?.tone).toBe("red");
  });

  it("colors the step itself for other steps or without a status", () => {
    expect(readyStatus("editor_playtest", status("merged"))).toEqual({
      text: "Editor Playtest",
      tone: "blue",
    });
    expect(readyStatus("unblocking", undefined)).toEqual({ text: "Unblocking", tone: "gray" });
    expect(readyStatus("merge", undefined)).toEqual({ text: "Merge", tone: "green" });
    expect(readyStatus("later", undefined)).toEqual({ text: "later", tone: "gray" });
  });

  it("is null when the card waits on nothing", () => {
    expect(readyStatus(null, status("merged"))).toBeNull();
  });
});

describe("watchedPrUrls", () => {
  it("follows every Ready task that has a PR", () => {
    const other = "https://github.com/me/proj/pull/8";
    const third = "https://github.com/me/proj/pull/9";
    expect(
      watchedPrUrls([
        task(1, "ready", "merge", URL),
        task(2, "ready", "ci_playtest", URL),
        task(3, "ready", "ci_playtest", other),
        task(4, "ready", "editor_playtest", third),
        task(5, "ready", "merge", null),
        task(6, "review", "merge", "https://github.com/me/proj/pull/10"),
      ]),
    ).toEqual([URL, other, third]);
  });
});

describe("mergedDoneToast", () => {
  it("says whether the worktree was parked, and why not", () => {
    expect(mergedDoneToast(7, "alpha", { kind: "parked", branch: "llm/me/alpha-parking" })).toBe(
      "Marked #7 done and parked @alpha",
    );
    expect(mergedDoneToast(7, "alpha", { kind: "skipped", reason: "it is on next" })).toBe(
      "Marked #7 done; left @alpha as it was: it is on next",
    );
    expect(mergedDoneToast(7, null, null)).toBe("Marked #7 done");
  });
});

describe("followPending", () => {
  it("moves a CI Playtest on to Merge once its PR is queued or merged", () => {
    expect(followPending("ci_playtest", status("queued"))).toBe("merge");
    expect(followPending("ci_playtest", status("merged"))).toBe("merge");
  });

  it("leaves everything else", () => {
    expect(followPending("ci_playtest", status("ready_to_merge"))).toBeNull();
    expect(followPending("merge", status("merged"))).toBeNull();
    expect(followPending("ci_playtest", undefined)).toBeNull();
  });
});
