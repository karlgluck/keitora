import { describe, expect, it } from "vitest";
import type { ProjectSummary } from "./ipc";
import {
  boardWorktreeOrder,
  moveWorktree,
  settleWorktreeOrders,
  sortWorktrees,
} from "./worktreeOrder";

const items = (...names: string[]) => names.map((name) => ({ name }));
const names = (xs: { name: string }[]) => xs.map((x) => x.name);

describe("sortWorktrees", () => {
  it("custom: follows the order, the rest after in incoming order", () => {
    const out = sortWorktrees(items("main", "alpha", "bravo", "charlie"), "custom", [
      "bravo",
      "main",
    ]);
    expect(names(out)).toEqual(["bravo", "main", "alpha", "charlie"]);
  });

  it("custom with no order keeps the incoming order", () => {
    expect(names(sortWorktrees(items("main", "bravo", "alpha"), "custom", []))).toEqual([
      "main",
      "bravo",
      "alpha",
    ]);
  });

  it("alpha: by name, case-insensitive, numbers in natural order", () => {
    const out = sortWorktrees(items("wt10", "Bravo", "wt2", "alpha"), "alpha", ["wt10"]);
    expect(names(out)).toEqual(["alpha", "Bravo", "wt2", "wt10"]);
  });

  it("does not mutate its input", () => {
    const input = items("b", "a");
    sortWorktrees(input, "alpha", []);
    expect(names(input)).toEqual(["b", "a"]);
  });
});

describe("moveWorktree", () => {
  it("moves the dragged name to the target's place, either way", () => {
    expect(moveWorktree(["a", "b", "c", "d"], "a", "c")).toEqual(["b", "c", "a", "d"]);
    expect(moveWorktree(["a", "b", "c", "d"], "d", "b")).toEqual(["a", "d", "b", "c"]);
  });

  it("is null when nothing moves or a name is unknown", () => {
    expect(moveWorktree(["a", "b"], "a", "a")).toBeNull();
    expect(moveWorktree(["a", "b"], "x", "a")).toBeNull();
    expect(moveWorktree(["a", "b"], "a", "x")).toBeNull();
  });
});

describe("settleWorktreeOrders", () => {
  const proj = (name: string, order?: string[]): ProjectSummary => ({
    name,
    resolved_name: name,
    root: `/code/${name}`,
    active: false,
    db_path: `/code/${name}/tasks.db`,
    worktrees: [],
    backend: "sqlite",
    worktree_order: order,
  });

  it("keeps an override until its project reports that order", () => {
    const o = { proj: ["b", "a"] };
    expect(settleWorktreeOrders(o, [proj("proj", ["a", "b"])])).toBe(o);
    expect(settleWorktreeOrders(o, [proj("proj", ["b", "a"])])).toEqual({});
  });

  it("drops an override whose project is gone, keeping the others", () => {
    const o = { gone: ["a"], proj: ["b", "a"] };
    expect(settleWorktreeOrders(o, [proj("proj")])).toEqual({ proj: ["b", "a"] });
  });
});

describe("boardWorktreeOrder", () => {
  it("follows the rail's order, unlisted worktrees after in incoming order", () => {
    expect(boardWorktreeOrder(["main", "alpha", "bravo", "wt"], ["bravo", "main"])).toEqual([
      "bravo",
      "main",
      "alpha",
      "wt",
    ]);
  });

  it("skips rail names the board has no worktree for", () => {
    expect(boardWorktreeOrder(["main", "alpha"], ["gone", "alpha", "main"])).toEqual([
      "alpha",
      "main",
    ]);
  });

  it("keeps the incoming order when the rail has none yet", () => {
    expect(boardWorktreeOrder(["bravo", "alpha"], undefined)).toEqual(["bravo", "alpha"]);
  });
});
