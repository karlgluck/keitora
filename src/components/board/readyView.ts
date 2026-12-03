// The Ready column's sort and status filter, from the button in its header (like the
// rail's worktree sort and emoji filter beside "Projects"). A card's status is what it
// waits on: its `pending` step, or none.

import { PENDING, pendingLabel } from "../../lib/pending";
import type { TaskWithDeps } from "../../lib/tasks";

export type ReadySort = "priority" | "status";

export interface ReadyView {
  sort: ReadySort;
  /** Statuses whose cards are hidden ([`statusKey`] values). */
  hidden: string[];
}

export const DEFAULT_READY_VIEW: ReadyView = { sort: "priority", hidden: [] };

export const READY_SORTS: readonly ReadySort[] = ["priority", "status"];

export const READY_SORT_LABEL: Record<ReadySort, string> = {
  priority: "Priority",
  status: "By status",
};

/** The status of a card with no `pending` step. */
export const NO_STATUS = "none";

/** A Ready card's status: its `pending` step, or [`NO_STATUS`]. */
export function statusKey(t: TaskWithDeps): string {
  return t.pending || NO_STATUS;
}

export function statusLabel(key: string): string {
  return key === NO_STATUS ? "No status" : (pendingLabel(key) ?? key);
}

/** Known steps in picker order, then unknown ones by name, then no status. */
function statusRank(key: string): [number, string] {
  if (key === NO_STATUS) return [PENDING.length + 1, ""];
  const i = PENDING.findIndex((p) => p.value === key);
  return i === -1 ? [PENDING.length, key] : [i, ""];
}

function compareStatus(a: string, b: string): number {
  const [ra, na] = statusRank(a);
  const [rb, nb] = statusRank(b);
  return ra - rb || na.localeCompare(nb);
}

/**
 * The statuses the filter lists: every one a card has plus every hidden one (so a
 * hidden status can be turned back on after its last card left), in status order.
 */
export function statusChoices(tasks: readonly TaskWithDeps[], hidden: readonly string[]): string[] {
  return [...new Set([...tasks.map(statusKey), ...hidden])].sort(compareStatus);
}

/** The cards shown: hidden statuses left out, then sorted by status when asked
 *  (stable, so priority order holds within a status). */
export function applyReadyView(tasks: readonly TaskWithDeps[], view: ReadyView): TaskWithDeps[] {
  const shown = tasks.filter((t) => !view.hidden.includes(statusKey(t)));
  if (view.sort === "status") shown.sort((a, b) => compareStatus(statusKey(a), statusKey(b)));
  return shown;
}

/** A stored view that still has the right shape. */
export function isReadyView(v: unknown): v is ReadyView {
  if (typeof v !== "object" || v === null) return false;
  const r = v as Record<string, unknown>;
  return (
    READY_SORTS.includes(r.sort as ReadySort) &&
    Array.isArray(r.hidden) &&
    r.hidden.every((h) => typeof h === "string")
  );
}
