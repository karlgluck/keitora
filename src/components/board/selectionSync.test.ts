import { describe, expect, it } from "vitest";
import type { TaskWithDeps } from "../../lib/tasks";
import { cardForWorktree, cardWorktree } from "./selectionSync";

function task(
  id: number,
  status: TaskWithDeps["status"],
  assigned_to: string | null = null,
): TaskWithDeps {
  return {
    id,
    title: `Task ${id}`,
    description: "",
    status,
    priority: "normal",
    assigned_to,
    created_by: null,
    tags: [],
    branch: null,
    pr_url: null,
    created_at: "2026-01-01 00:00:00",
    updated_at: "2026-01-01 00:00:00",
    blocked_by: [],
    blocks: [],
  };
}

const names = ["alpha", "bravo"];

describe("cardWorktree", () => {
  it("is the worktree whose row shows the card", () => {
    expect(cardWorktree(task(1, "open", "alpha"), names)).toBe("alpha");
    expect(cardWorktree(task(2, "active", "bravo"), names)).toBe("bravo");
    expect(cardWorktree(task(3, "review", "alpha"), names)).toBe("alpha");
  });

  it("is null for cards in the Open or Done lane", () => {
    expect(cardWorktree(task(1, "open"), names)).toBeNull();
    expect(cardWorktree(task(2, "open", "charlie"), names)).toBeNull();
    expect(cardWorktree(task(3, "done", "alpha"), names)).toBeNull();
    expect(cardWorktree(task(4, "cancelled", "alpha"), names)).toBeNull();
    expect(cardWorktree(task(5, "backlog", "alpha"), names)).toBeNull();
  });
});

describe("cardForWorktree", () => {
  const tasks = [
    task(1, "open", "alpha"),
    task(2, "active", "alpha"),
    task(3, "open"),
    task(4, "done", "bravo"),
  ];

  it("selects the row's first card, in board order", () => {
    // The active card leads its row.
    expect(cardForWorktree(tasks, names, "alpha", null)).toBe(2);
    expect(cardForWorktree(tasks, names, "alpha", 3)).toBe(2);
  });

  it("keeps the selected card when it is already in that row", () => {
    expect(cardForWorktree(tasks, names, "alpha", 1)).toBe(1);
  });

  it("selects nothing when the row is empty", () => {
    expect(cardForWorktree(tasks, names, "bravo", 1)).toBeNull();
    expect(cardForWorktree(tasks, names, "bravo", 4)).toBeNull();
  });

  it("selects nothing for a worktree the board has no row for", () => {
    expect(cardForWorktree(tasks, names, "charlie", 2)).toBeNull();
  });

  it("falls back to the row's first card when the selected card is gone", () => {
    expect(cardForWorktree(tasks, names, "alpha", 99)).toBe(2);
  });
});
