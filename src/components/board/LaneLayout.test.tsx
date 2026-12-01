import { DndContext } from "@dnd-kit/core";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { LaneLayout } from "./LaneLayout";
import type { Lane } from "./useBoardLanes";

function mkLane(key: string): Lane {
  return { key, kind: "worktree", label: key, tasks: [], count: 0, isEmptyOffline: false };
}

const noop = () => {};

/** Names of the worktree rows marked current, in render order. */
function currentRows(currentWorktree: string | null): string[] {
  const html = renderToStaticMarkup(
    <DndContext>
      <LaneLayout
        lanes={["alpha", "bravo", "charlie"].map(mkLane)}
        decisions={new Map()}
        dragging={false}
        currentWorktree={currentWorktree}
        onSelectWorktree={noop}
        flyIn={null}
        sessions={new Map()}
        actor={null}
        selectedId={null}
        worktreeNames={["alpha", "bravo", "charlie"]}
        dispatchedSet={new Set()}
        frontReserved={new Map()}
        menuTaskId={null}
        onMenuOpenChange={noop}
        onSelect={noop}
        onAction={noop}
        onDispatch={noop}
        onRelease={noop}
        showDone={false}
      />
    </DndContext>,
  );
  // Each row opens with its own div, so the first name after a marker is that row's.
  return html
    .split('aria-current="true"')
    .slice(1)
    .map((rest) => /font-semibold[^"]*">([^<]*)</.exec(rest)?.[1] ?? "");
}

describe("LaneLayout current worktree", () => {
  it("marks only the current worktree's row", () => {
    expect(currentRows("bravo")).toEqual(["bravo"]);
  });

  it("marks no row when there is no current worktree or it has no lane", () => {
    expect(currentRows(null)).toEqual([]);
    expect(currentRows("other")).toEqual([]);
  });
});
