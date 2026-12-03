import { describe, expect, it } from "vitest";
import type { TaskWithDeps } from "../../lib/tasks";
import {
  applyReadyView,
  DEFAULT_READY_VIEW,
  isReadyView,
  NO_STATUS,
  statusChoices,
  statusLabel,
} from "./readyView";

// Only `id` and `pending` matter for these pure helpers.
function task(id: number, pending: string | null): TaskWithDeps {
  return { id, pending } as unknown as TaskWithDeps;
}

const tasks = [
  task(1, "merge"),
  task(2, null),
  task(3, "planning"),
  task(4, "merge"),
  task(5, "someday"),
  task(6, "planning"),
];

describe("applyReadyView", () => {
  it("keeps the priority order by default", () => {
    expect(applyReadyView(tasks, DEFAULT_READY_VIEW).map((t) => t.id)).toEqual([1, 2, 3, 4, 5, 6]);
  });

  it("sorts by status in picker order, unknown after, no status last, stably", () => {
    expect(applyReadyView(tasks, { sort: "status", hidden: [] }).map((t) => t.id)).toEqual([
      3, 6, 1, 4, 5, 2,
    ]);
  });

  it("leaves out hidden statuses", () => {
    expect(
      applyReadyView(tasks, { sort: "priority", hidden: ["merge", NO_STATUS] }).map((t) => t.id),
    ).toEqual([3, 5, 6]);
  });

  it("does not reorder its input", () => {
    const input = [...tasks];
    applyReadyView(input, { sort: "status", hidden: [] });
    expect(input).toEqual(tasks);
  });
});

describe("statusChoices", () => {
  it("lists statuses in use plus hidden ones, in status order", () => {
    expect(statusChoices([task(1, "merge"), task(2, null)], ["unblocking"])).toEqual([
      "merge",
      "unblocking",
      NO_STATUS,
    ]);
  });

  it("is empty with no cards and nothing hidden", () => {
    expect(statusChoices([], [])).toEqual([]);
  });
});

describe("statusLabel", () => {
  it("names known, unknown and missing statuses", () => {
    expect(statusLabel("ci_playtest")).toBe("CI Playtest");
    expect(statusLabel("someday")).toBe("someday");
    expect(statusLabel(NO_STATUS)).toBe("No status");
  });
});

describe("isReadyView", () => {
  it("accepts a well-formed view and rejects anything else", () => {
    expect(isReadyView({ sort: "status", hidden: ["merge"] })).toBe(true);
    expect(isReadyView({ sort: "alpha", hidden: [] })).toBe(false);
    expect(isReadyView({ sort: "priority", hidden: [1] })).toBe(false);
    expect(isReadyView({ sort: "priority" })).toBe(false);
    expect(isReadyView(null)).toBe(false);
  });
});
