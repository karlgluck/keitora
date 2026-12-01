// The fork's dispatch workflow switch (user-level `[fork] dispatch_workflow`, on unless
// turned off): the dispatch pool, pending cards that send themselves, one-click
// Dispatch, the review hand-off and the Ready column. Off, dispatch runs as upstream
// Keitora's does (see src-tauri dispatch_upstream.rs) and the board and rail hide the
// workflow's controls.

import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { useEffect, useState } from "react";
import { getSettings } from "./settings";

/** Persist the switch; it applies at once. Emits `dispatch-workflow://changed`. */
export function setDispatchWorkflow(enabled: boolean): Promise<void> {
  return invoke("set_dispatch_workflow", { enabled });
}

/** Subscribe to changes of the switch. */
export function onDispatchWorkflow(cb: (enabled: boolean) => void): Promise<UnlistenFn> {
  return listen<boolean>("dispatch-workflow://changed", (e) => cb(e.payload));
}

/** Whether the fork's dispatch workflow is on: on until the settings say otherwise,
 *  then kept live by the switch's event. */
export function useDispatchWorkflow(): boolean {
  const [on, setOn] = useState(true);
  useEffect(() => {
    void getSettings()
      .then((s) => setOn(s.user.dispatch_workflow))
      .catch(() => {}); // non-fatal: the workflow stays on
  }, []);
  useEffect(() => {
    let cancelled = false;
    let un: UnlistenFn | undefined;
    void onDispatchWorkflow(setOn).then((u) => {
      if (cancelled) u();
      else un = u;
    });
    return () => {
      cancelled = true;
      un?.();
    };
  }, []);
  return on;
}
