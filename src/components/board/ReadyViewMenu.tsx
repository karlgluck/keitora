// ReadyViewMenu — the Ready column's sort and status filter, from the sort button in its
// header. Mirrors the rail's worktree menu beside "Projects": a sort radio group, then a
// Show list with a checkbox per status. Purely presentational; the view lives in Lane.tsx
// and the rules in readyView.ts.

import * as DropdownMenu from "@radix-ui/react-dropdown-menu";
import { ArrowDownUp } from "lucide-react";
import {
  READY_SORT_LABEL,
  READY_SORTS,
  type ReadySort,
  type ReadyView,
  statusLabel,
} from "./readyView";

const itemCls =
  "flex cursor-pointer items-center gap-2 rounded-chip px-2 py-1.5 text-[11.5px] text-tx-2 outline-none data-[highlighted]:bg-bg-3";
const labelCls = "px-2 pb-1 pt-1 text-[10px] uppercase tracking-wide text-tx-3";

export function ReadyViewMenu({
  view,
  choices,
  onChange,
}: {
  view: ReadyView;
  /** The statuses the Show list offers (see `statusChoices`). */
  choices: string[];
  onChange: (view: ReadyView) => void;
}) {
  const filtering = view.hidden.length > 0;
  const title = `Sort Ready: ${READY_SORT_LABEL[view.sort]}${
    filtering ? ` · ${view.hidden.length} status${view.hidden.length === 1 ? "" : "es"} hidden` : ""
  }`;
  const toggle = (s: string) =>
    onChange({
      ...view,
      hidden: view.hidden.includes(s) ? view.hidden.filter((x) => x !== s) : [...view.hidden, s],
    });
  return (
    <DropdownMenu.Root>
      <DropdownMenu.Trigger asChild>
        <button
          type="button"
          title={title}
          aria-label={title}
          onClick={(e) => e.stopPropagation()}
          onPointerDown={(e) => e.stopPropagation()}
          className={`flex flex-none items-center rounded outline-none transition-colors ${
            filtering ? "text-accent-text" : "text-tx-3 hover:text-tx-1"
          }`}
        >
          <ArrowDownUp size={13} aria-hidden="true" />
        </button>
      </DropdownMenu.Trigger>
      <DropdownMenu.Portal>
        <DropdownMenu.Content
          align="end"
          sideOffset={4}
          onClick={(e) => e.stopPropagation()}
          className="z-50 min-w-[160px] rounded-card border border-line bg-bg-2 p-1 shadow-[0_8px_24px_rgba(0,0,0,.45)]"
        >
          <DropdownMenu.Label className={labelCls}>Sort Ready</DropdownMenu.Label>
          <DropdownMenu.RadioGroup
            value={view.sort}
            onValueChange={(v) => onChange({ ...view, sort: v as ReadySort })}
          >
            {READY_SORTS.map((s) => (
              <DropdownMenu.RadioItem key={s} value={s} className={itemCls}>
                <span className="w-3">{s === view.sort ? "✓" : ""}</span>
                {READY_SORT_LABEL[s]}
              </DropdownMenu.RadioItem>
            ))}
          </DropdownMenu.RadioGroup>
          <DropdownMenu.Separator className="my-1 h-px bg-line" />
          <DropdownMenu.Label className={labelCls}>Show</DropdownMenu.Label>
          {choices.length === 0 ? (
            <div className="px-2 py-1.5 text-[11.5px] text-tx-3">No cards yet</div>
          ) : (
            choices.map((s) => {
              const on = !view.hidden.includes(s);
              return (
                <DropdownMenu.CheckboxItem
                  key={s}
                  checked={on}
                  // Stay open, so several can be toggled in a row.
                  onSelect={(ev) => {
                    ev.preventDefault();
                    toggle(s);
                  }}
                  className={itemCls}
                >
                  <span className="w-3">{on ? "✓" : ""}</span>
                  <span className={on ? "" : "opacity-45"}>{statusLabel(s)}</span>
                </DropdownMenu.CheckboxItem>
              );
            })
          )}
        </DropdownMenu.Content>
      </DropdownMenu.Portal>
    </DropdownMenu.Root>
  );
}
