import { describe, expect, it } from "vitest";
import { newFailures } from "./Board";
import { stateChip } from "./board/TaskCard";

describe("newFailures", () => {
  it("returns only failures not seen before (by task, lane and time)", () => {
    const f = (task_id: number, at: string) => ({ task_id, worktree: "a", reason: "x", at });
    const seen = new Set(["1:a:t1"]);
    expect(newFailures(seen, [f(1, "t1"), f(1, "t2"), f(2, "t1")])).toEqual([
      f(1, "t2"),
      f(2, "t1"),
    ]);
  });
});

describe("stateChip", () => {
  it("labels pending, failed, sent, active and backlog cards", () => {
    expect(
      stateChip({ kind: "pending", worktree: "a", reason: "pending: @a is busy", failure: null }),
    ).toEqual({ text: "pending", title: "@a is busy" });
    expect(
      stateChip({ kind: "pending", worktree: "a", reason: "pending: x", failure: "herdr down" }),
    ).toEqual({ text: "send failed", title: "herdr down" });
    expect(stateChip({ kind: "sent", worktree: "a" })?.text).toBe("sent ✓");
    expect(stateChip({ kind: "active", worktree: "a" })?.text).toBe("active");
    expect(stateChip({ kind: "backlog" })?.text).toBe("backlog");
    expect(stateChip({ kind: "ready", from: "a", pending: null })).toEqual({
      text: "ready",
      title: "paused; dispatching it resumes on @a when that is in the pool",
    });
    expect(stateChip({ kind: "ready", from: null, pending: "editor_playtest" })).toEqual({
      text: "Editor Playtest",
      title: "paused until its next step is done",
      tone: "blue",
    });
    expect(
      stateChip(
        { kind: "ready", from: null, pending: "merge" },
        { url: "u", merge: "queued", ci: "no_ci_push" },
      ),
    ).toMatchObject({ text: "Queued", tone: "orange" });
    expect(stateChip({ kind: "review", worktree: "a" })).toEqual({
      text: "review",
      title: "@a finished; mark it done once reviewed",
    });
    expect(stateChip({ kind: "open" })).toBeNull();
  });
});
