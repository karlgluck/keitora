// Keeps the board's selected card and the current worktree in step: selecting a card
// in a worktree's row makes that worktree current, and moving to a worktree selects
// the first card in its row. Pure helpers; App wires them to its state.

import type { TaskWithDeps } from "../../lib/tasks";
import { buildLanes } from "./useBoardLanes";

/** The worktree whose row shows `task`, or null when it sits in the Open or Done lane. */
export function cardWorktree(task: TaskWithDeps, worktreeNames: string[]): string | null {
  const s = task.status;
  if (s === "done" || s === "cancelled" || s === "backlog") return null;
  const a = task.assigned_to;
  return a && worktreeNames.includes(a) ? a : null;
}

/** The card to select once `worktree` becomes current: the selected card when it is
 *  already in that worktree's row, else the row's first card, else none. */
export function cardForWorktree(
  tasks: TaskWithDeps[],
  worktreeNames: string[],
  worktree: string,
  selectedId: number | null,
): number | null {
  const current = selectedId === null ? undefined : tasks.find((t) => t.id === selectedId);
  if (current && cardWorktree(current, worktreeNames) === worktree) return selectedId;
  if (!worktreeNames.includes(worktree)) return null;
  const row = buildLanes(tasks, [worktree], new Map()).find((l) => l.kind === "worktree");
  return row?.tasks[0]?.id ?? null;
}
