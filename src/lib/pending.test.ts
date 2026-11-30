import { describe, expect, it } from "vitest";
import { followPending, type PrStatus, pendingLabel, prStatusLine, watchedPrUrls } from "./pending";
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

describe("prStatusLine", () => {
  it("shows the merge state while waiting on Merge", () => {
    expect(prStatusLine("merge", status("ready_to_merge"))).toEqual({
      text: "Ready to Merge",
      bad: false,
    });
    expect(prStatusLine("merge", status("conflicted"))).toEqual({ text: "Conflicted", bad: true });
    expect(prStatusLine("merge", status("tests_failing"))?.bad).toBe(true);
    expect(prStatusLine("merge", status("queued"))?.text).toBe("Queued");
    expect(prStatusLine("merge", status("merged"))?.text).toBe("Merged");
  });

  it("shows the [ci] build while waiting on CI Playtest", () => {
    expect(prStatusLine("ci_playtest", status("tests_running", "building"))).toEqual({
      text: "Building",
      bad: false,
    });
    expect(prStatusLine("ci_playtest", status("ready_to_merge", "build_available"))?.text).toBe(
      "Build Available",
    );
    expect(prStatusLine("ci_playtest", status("tests_failing", "build_failed"))?.bad).toBe(true);
  });

  it("shows nothing for other steps or without a status", () => {
    expect(prStatusLine("editor_playtest", status("merged"))).toBeNull();
    expect(prStatusLine("merge", undefined)).toBeNull();
  });
});

describe("watchedPrUrls", () => {
  it("follows Ready tasks waiting on Merge or CI Playtest that have a PR", () => {
    const other = "https://github.com/me/proj/pull/8";
    expect(
      watchedPrUrls([
        task(1, "ready", "merge", URL),
        task(2, "ready", "ci_playtest", URL),
        task(3, "ready", "ci_playtest", other),
        task(4, "ready", "editor_playtest", "https://github.com/me/proj/pull/9"),
        task(5, "ready", "merge", null),
        task(6, "review", "merge", "https://github.com/me/proj/pull/10"),
      ]),
    ).toEqual([URL, other]);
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
