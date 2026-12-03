// Reusable task form in a Radix dialog — used for "New task" (NewTaskDialog) and "Edit"
// (Inspector). Edit also covers the task's dependencies ("Blocked by"), which only
// exist once the task does. New can also pick the project the task goes to. A button by
// the title asks the user's agent for one, written from the description.

import * as Dialog from "@radix-ui/react-dialog";
import { Sparkles } from "lucide-react";
import { useEffect, useId, useState } from "react";
import { LAYER_MODAL, MODAL_OVERLAY_CLS } from "../lib/layers";
import { errorMessage, type Priority, parseTags, parseTaskIds, suggestTitle } from "../lib/tasks";
import { TagInput } from "./TagInput";

const PRIORITIES: Priority[] = ["low", "normal", "high", "urgent"];

export interface TaskFormValues {
  title: string;
  priority: Priority;
  description: string;
  tags: string[];
  /** The task's pull request ("" for none). */
  prUrl: string;
  /** Ids of the tasks this one depends on (edit mode only). */
  blockedBy: number[];
}

const formatIds = (ids: readonly number[]) => ids.map((id) => `#${id}`).join(", ");

export function TaskFormDialog({
  open,
  onOpenChange,
  mode,
  initial,
  tagOptions = [],
  projects,
  project,
  onProjectChange,
  onSubmit,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  mode: "new" | "edit";
  initial?: Partial<TaskFormValues>;
  /** The project's tags, suggested when the Tags field is focused. */
  tagOptions?: string[];
  /** Registry keys of the projects a new task can go to; shows a Project field. */
  projects?: string[];
  /** The project the task goes to (one of `projects`). */
  project?: string;
  onProjectChange?: (project: string) => void;
  onSubmit: (values: TaskFormValues) => Promise<void>;
}) {
  const [title, setTitle] = useState(initial?.title ?? "");
  const [priority, setPriority] = useState<Priority>(initial?.priority ?? "normal");
  const [description, setDescription] = useState(initial?.description ?? "");
  const [tags, setTags] = useState((initial?.tags ?? []).join(", "));
  const tagsId = useId();
  const [prUrl, setPrUrl] = useState(initial?.prUrl ?? "");
  const [blockedBy, setBlockedBy] = useState(formatIds(initial?.blockedBy ?? []));
  const [busy, setBusy] = useState(false);
  const [titling, setTitling] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const titleId = useId();

  // Re-seed the form from `initial` each time the dialog opens. useState only
  // reads `initial` on first mount, but this dialog is kept mounted and reused
  // across tasks — without this, editing task B would show task A's fields.
  // biome-ignore lint/correctness/useExhaustiveDependencies: re-seed only on open/close transitions; initial object identity changes on every parent re-render intentionally excluded
  useEffect(() => {
    if (!open) return;
    setTitle(initial?.title ?? "");
    setPriority(initial?.priority ?? "normal");
    setDescription(initial?.description ?? "");
    setTags((initial?.tags ?? []).join(", "));
    setPrUrl(initial?.prUrl ?? "");
    setBlockedBy(formatIds(initial?.blockedBy ?? []));
    setErr(null);
    // Re-seed only on open/close transitions, not on every parent re-render
    // (which recreates the inline `initial` object).
  }, [open]);

  const autoTitle = async () => {
    setTitling(true);
    setErr(null);
    try {
      setTitle(await suggestTitle(description));
    } catch (e) {
      setErr(errorMessage(e));
    } finally {
      setTitling(false);
    }
  };

  const submit = async () => {
    if (!title.trim()) {
      setErr("Title is required.");
      return;
    }
    const deps = parseTaskIds(blockedBy);
    if (deps.invalid.length > 0) {
      setErr(`Not a task id: ${deps.invalid.join(", ")}`);
      return;
    }
    setBusy(true);
    setErr(null);
    try {
      await onSubmit({
        title: title.trim(),
        priority,
        description: description.trim(),
        tags: parseTags(tags),
        prUrl: prUrl.trim(),
        blockedBy: deps.ids,
      });
      onOpenChange(false);
    } catch (e) {
      setErr(errorMessage(e));
    } finally {
      setBusy(false);
    }
  };

  const field =
    "w-full bg-bg-3 border border-line rounded-chip px-3 py-2 text-tx-1 outline-none focus:border-accent/60 text-[13px]";
  const labelText = "text-[10.5px] uppercase tracking-wide text-tx-3";

  // Form body, rendered inside the dialog below.
  const fields = (
    <>
      {mode === "new" && projects && project !== undefined && (
        <label className="flex flex-col gap-1.5">
          <span className={labelText}>Project</span>
          <select
            className={field}
            value={project}
            onChange={(e) => onProjectChange?.(e.target.value)}
          >
            {projects.map((p) => (
              <option key={p} value={p}>
                {p}
              </option>
            ))}
          </select>
        </label>
      )}

      <div className="flex flex-col gap-1.5">
        <div className="flex items-center justify-between">
          <label htmlFor={titleId} className={labelText}>
            Title
          </label>
          <button
            type="button"
            onClick={autoTitle}
            disabled={titling || !description.trim()}
            title={
              description.trim()
                ? "Ask your agent for a title from the description"
                : "Write a description first"
            }
            className="flex items-center gap-1 rounded-chip px-1.5 py-0.5 text-[10.5px] text-accent-text hover:bg-bg-3 disabled:cursor-not-allowed disabled:opacity-40"
          >
            <Sparkles size={11} /> {titling ? "Thinking…" : "Auto-title"}
          </button>
        </div>
        <input
          id={titleId}
          className={field}
          value={title}
          onChange={(e) => setTitle(e.target.value)}
          autoFocus
          placeholder="What needs doing?"
        />
      </div>

      <label className="flex flex-col gap-1.5">
        <span className={labelText}>Priority</span>
        <select
          className={field}
          value={priority}
          onChange={(e) => setPriority(e.target.value as Priority)}
        >
          {PRIORITIES.map((p) => (
            <option key={p} value={p}>
              {p}
            </option>
          ))}
        </select>
      </label>

      <label className="flex flex-col gap-1.5" htmlFor={tagsId}>
        <span className={labelText}>
          Tags <span className="normal-case text-tx-3/70">(comma-separated)</span>
        </span>
        <TagInput
          id={tagsId}
          className={field}
          value={tags}
          onChange={setTags}
          tags={tagOptions}
          placeholder="ui, backend"
        />
      </label>

      <label className="flex flex-col gap-1.5">
        <span className={labelText}>PR</span>
        <input
          className={`${field} font-mono`}
          value={prUrl}
          onChange={(e) => setPrUrl(e.target.value)}
          placeholder="https://github.com/owner/repo/pull/1"
        />
      </label>

      {mode === "edit" && (
        <label className="flex flex-col gap-1.5">
          <span className={labelText}>
            Blocked by <span className="normal-case text-tx-3/70">(task ids)</span>
          </span>
          <input
            className={`${field} font-mono`}
            value={blockedBy}
            onChange={(e) => setBlockedBy(e.target.value)}
            placeholder="#12, #15"
          />
        </label>
      )}

      <label className="flex flex-col gap-1.5">
        <span className={labelText}>Description</span>
        <textarea
          className={`${field} min-h-[88px] resize-y`}
          value={description}
          onChange={(e) => setDescription(e.target.value)}
          placeholder="Details, exit criteria…"
        />
      </label>

      {err && <p className="text-[11px] text-urgent">{err}</p>}
    </>
  );

  const title_ = mode === "new" ? "New task" : "Edit task";
  const desc_ =
    mode === "new"
      ? project !== undefined
        ? `Create a task on ${project}'s board.`
        : "Create a task in the shared board."
      : "Update this task's details, tags and dependencies.";

  return (
    <Dialog.Root open={open} onOpenChange={onOpenChange}>
      <Dialog.Portal>
        <Dialog.Overlay className={MODAL_OVERLAY_CLS} />
        <Dialog.Content
          // Escape in the Tags field closes its suggestion list, not the dialog.
          onEscapeKeyDown={(e) => {
            if ((e.target as HTMLElement | null)?.dataset?.suggestOpen === "true") {
              e.preventDefault();
            }
          }}
          className={`fixed left-1/2 top-1/2 ${LAYER_MODAL} w-[460px] max-w-[92vw] -translate-x-1/2 -translate-y-1/2 rounded-card border border-line bg-bg-1 p-5 shadow-[0_8px_30px_rgba(0,0,0,.4)]`}
        >
          <Dialog.Title className="text-[15px] font-semibold text-tx-1">{title_}</Dialog.Title>
          <Dialog.Description className="mt-1 text-[11px] text-tx-3">{desc_}</Dialog.Description>

          <div className="mt-4 flex flex-col gap-3">{fields}</div>

          <div className="mt-5 flex justify-end gap-2">
            <Dialog.Close asChild>
              <button className="rounded-chip border border-line bg-bg-3 px-3.5 py-1.5 text-[11.5px] text-tx-1">
                Cancel
              </button>
            </Dialog.Close>
            <button
              className="rounded-chip border border-accent bg-accent px-3.5 py-1.5 text-[11.5px] font-semibold text-[var(--color-on-accent)] disabled:opacity-60"
              onClick={() => void submit()}
              disabled={busy}
            >
              {mode === "new" ? "Create" : "Save"}
            </button>
          </div>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
