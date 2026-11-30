// Live PR states for the board's Ready cards that wait on Merge or CI Playtest: fetched
// whenever the task list refreshes (and on a slow tick), but no more often than
// MIN_GAP_MS for the same set of PRs, since each lookup runs `gh`.

import { useEffect, useRef, useState } from "react";
import { type PrStatus, prStatuses } from "./pending";

const MIN_GAP_MS = 30_000;
const TICK_MS = 60_000;

/** PR states by URL for `urls`, refetched when `refreshKey` changes or a minute
 *  passes. */
export function usePrStatuses(urls: string[], refreshKey: unknown): Map<string, PrStatus> {
  const key = urls.join("\n");
  const [statuses, setStatuses] = useState<Map<string, PrStatus>>(() => new Map());
  const [tick, setTick] = useState(0);
  const last = useRef<{ key: string; at: number } | null>(null);
  const current = useRef(key);
  current.current = key;

  useEffect(() => {
    if (!key) return;
    const timer = setInterval(() => setTick((n) => n + 1), TICK_MS);
    return () => clearInterval(timer);
  }, [key]);

  // biome-ignore lint/correctness/useExhaustiveDependencies: refreshKey and tick only trigger a refetch; their values are not read
  useEffect(() => {
    if (!key) {
      setStatuses(new Map());
      return;
    }
    const now = Date.now();
    if (last.current?.key === key && now - last.current.at < MIN_GAP_MS) return;
    last.current = { key, at: now };
    prStatuses(key.split("\n"))
      .then((list) => {
        if (current.current === key) setStatuses(new Map(list.map((s) => [s.url, s])));
      })
      .catch(() => {});
  }, [key, refreshKey, tick]);

  return statuses;
}
