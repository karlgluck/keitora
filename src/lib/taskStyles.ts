// Static class maps for task priority/status → token colors. Enumerated (not
// interpolated) so Tailwind's compiler detects every class name.

import type { StatusTone } from "./pending";
import type { SessionState } from "./sessions";
import type { Priority, TaskStatus } from "./tasks";

// Session-state → dot color. Enumerated so Tailwind detects each class.
export const SESSION_DOT: Record<SessionState, string> = {
  idle: "bg-idle",
  busy: "bg-busy",
  waiting: "bg-waiting",
  offline: "bg-offline",
};

/** Dot classes for a session state (color + a gentle pulse while busy). */
export function sessionDotCls(state: SessionState): string {
  return `${SESSION_DOT[state]} ${state === "busy" ? "animate-pulse" : ""}`;
}

/** Order dispatch targets so the actionable ones lead: idle → busy → waiting →
 *  offline. Used by the DispatchMenu. */
export const STATE_ORDER: Record<SessionState, number> = {
  idle: 0,
  busy: 1,
  waiting: 2,
  offline: 3,
};

export const PRIORITY_BAR: Record<Priority, string> = {
  urgent: "bg-urgent",
  high: "bg-high",
  normal: "bg-normal",
  low: "bg-low",
};

// Ready-card status chip, by the color of what it waits on.
export const TONE_PILL: Record<StatusTone, string> = {
  green: "border-gh-green/40 bg-gh-green/15 text-gh-green",
  purple: "border-gh-purple/40 bg-gh-purple/15 text-gh-purple",
  orange: "border-gh-orange/40 bg-gh-orange/15 text-gh-orange",
  red: "border-gh-red/40 bg-gh-red/15 text-gh-red",
  yellow: "border-gh-yellow/40 bg-gh-yellow/15 text-gh-yellow",
  blue: "border-gh-blue/40 bg-gh-blue/15 text-gh-blue",
  gray: "border-gh-gray/40 bg-gh-gray/15 text-gh-gray",
};

export const PRIORITY_PILL: Record<Priority, string> = {
  urgent: "bg-urgent/15 text-urgent",
  high: "bg-high/15 text-high",
  normal: "bg-normal/15 text-normal",
  low: "bg-low/15 text-low",
};

// Session/worktree status dot. (Live idle/busy/waiting arrives in Phase 3; for
// now active work shows the accent, terminal states are muted.)
export const STATUS_DOT: Record<TaskStatus, string> = {
  open: "bg-tx-3",
  active: "bg-accent",
  review: "bg-waiting",
  ready: "bg-normal",
  backlog: "bg-offline",
  done: "bg-idle",
  cancelled: "bg-offline",
};

/** Compact `MM-DD HH:MM` from a SQLite `YYYY-MM-DD HH:MM:SS` timestamp. */
export function shortTime(ts: string): string {
  // ts is "2026-06-20 14:02:31"; slice without constructing a Date (UTC-safe).
  const m = /^\d{4}-(\d{2}-\d{2}) (\d{2}:\d{2})/.exec(ts);
  return m ? `${m[1]} ${m[2]}` : ts;
}
