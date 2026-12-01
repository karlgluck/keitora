// How the rail orders a project's worktrees: custom order (what a drag sets) or
// alphabetical. Pure, keyed by worktree name.

import { arrayMove } from "@dnd-kit/sortable";
import type { ProjectSummary, RailView, WorktreeSort } from "./ipc";
import { applyOrder, sameOrder } from "./railOrder";

/** What the rail shows before `get_rail_view` answers: the registry defaults. */
export const DEFAULT_RAIL_VIEW: RailView = {
  worktree_sort: "custom",
};

export const SORT_LABEL: Record<WorktreeSort, string> = {
  custom: "Custom order",
  alpha: "Alphabetical",
};

const byName = new Intl.Collator(undefined, { numeric: true, sensitivity: "base" });

/**
 * `items` sorted for the rail. Custom: in `order`, with the rest after in their incoming
 * order. Alphabetical: by name, natural number order.
 */
export function sortWorktrees<T extends { name: string }>(
  items: readonly T[],
  sort: WorktreeSort,
  order: readonly string[],
): T[] {
  if (sort === "alpha") return [...items].sort((a, b) => byName.compare(a.name, b.name));
  return applyOrder(items, order, (it) => it.name);
}

/**
 * The new custom order after dragging `active` onto `over`'s place, both names in
 * `names` (the full list as shown); null when nothing moves.
 */
export function moveWorktree(
  names: readonly string[],
  active: string,
  over: string,
): string[] | null {
  const from = names.indexOf(active);
  const to = names.indexOf(over);
  if (from === -1 || to === -1 || from === to) return null;
  return arrayMove([...names], from, to);
}

/**
 * The dropped orders (by project key) still worth applying once the project list
 * reports `projects`: an entry goes once its project reports that order or is gone.
 * Hands back `overrides` itself when nothing settled.
 */
export function settleWorktreeOrders(
  overrides: Readonly<Record<string, readonly string[]>>,
  projects: readonly ProjectSummary[],
): Readonly<Record<string, readonly string[]>> {
  let out: Record<string, readonly string[]> | null = null;
  for (const [key, order] of Object.entries(overrides)) {
    const p = projects.find((x) => x.name === key);
    if (p === undefined || sameOrder(order, p.worktree_order ?? [])) {
      out ??= { ...overrides };
      delete out[key];
    }
  }
  return out ?? overrides;
}

/**
 * The board's worktree rows: `names` in the rail's `railOrder` (the active group's
 * `order`, sort applied). Worktrees the rail has not listed yet follow in their incoming
 * order; with no rail order, `names` as given.
 */
export function boardWorktreeOrder(
  names: readonly string[],
  railOrder: readonly string[] | undefined,
): string[] {
  return applyOrder(names, railOrder ?? null, (n) => n);
}
