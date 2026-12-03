// The notebook's toolbar: name, connection, Run all / Stop, add cells, Create job.
//
// Memoized, with stable handlers: the notebook renders on every keystroke in
// a cell, and the toolbar measures its fit after each of its own renders.
// Rendered only when what it shows changes, typing doesn't lay it out again.

import { memo } from "react";
import { Code2, FileText, PlayCircle, Square, Type, Workflow } from "lucide-react";
import { LABELS_THEN_NAMES, useLabelsFit } from "../../lib/hooks";
import type { CellKind, ConnectionView } from "../../lib/types";
import { ConnDot, EnvBadge } from "../ui";

export type NotebookToolbarProps = {
  notebookId: string;
  name: string;
  connections: ConnectionView[];
  connId: string | null;
  conn?: ConnectionView;
  running: boolean;
  /** Some SQL cell has text (a job needs a step). */
  canCreateJob: boolean;
  saving: "idle" | "pending" | "saving" | "failed";
  /** Why the last save failed (shown on "Not saved"). */
  saveError?: string | null;
  /** These must keep their identity across renders (`useEvent`), or the toolbar renders with the notebook. */
  onRename: (name: string) => void;
  onConnection: (id: string | null) => void;
  onRunAll: () => void;
  onStop: () => void;
  onAddCell: (kind: CellKind) => void;
  onCreateJob: () => void;
};

export const NotebookToolbar = memo(function NotebookToolbar({
  notebookId,
  name,
  connections,
  connId,
  conn,
  running,
  canCreateJob,
  saving,
  saveError,
  onRename,
  onConnection,
  onRunAll,
  onStop,
  onAddCell,
  onCreateJob,
}: NotebookToolbarProps) {
  // Labels show only while they fit; then the name and connection narrow; past that the row scrolls.
  const bar = useLabelsFit<HTMLDivElement>(LABELS_THEN_NAMES);
  return (
    <div
      ref={bar}
      className={`group no-scrollbar flex h-10 shrink-0 items-center gap-2 overflow-x-auto overflow-y-hidden border-b px-2 [&>*]:shrink-0 [&_button]:whitespace-nowrap ${conn?.env === "prod" ? "border-danger/50 bg-danger/5" : "border-line"}`}
    >
      <FileText size={14} className="text-muted" />
      <input
        className="w-44 rounded bg-transparent px-1 text-[13px] font-medium outline-none hover:bg-hover focus:bg-panel-2 group-data-tight:w-24"
        defaultValue={name}
        key={notebookId}
        aria-label="Notebook name"
        onBlur={(e) => onRename(e.target.value)}
        onKeyDown={(e) => e.key === "Enter" && (e.target as HTMLInputElement).blur()}
      />
      <div className="flex items-center gap-1.5 rounded-md border border-line bg-panel-2 pl-2">
        <ConnDot color={conn?.color} connected={conn?.connected} />
        <select
          className="h-7 max-w-[200px] bg-transparent pr-1 text-[12.5px] outline-none group-data-tight:max-w-[110px]"
          aria-label="Notebook connection"
          value={connId ?? ""}
          onChange={(e) => onConnection(e.target.value || null)}
        >
          <option value="">No connection</option>
          {connections.map((c) => (
            <option key={c.id} value={c.id}>
              {c.name}
            </option>
          ))}
        </select>
      </div>
      {conn && <EnvBadge env={conn.env} />}
      <div className="mx-1 h-5 w-px bg-line" />
      {running ? (
        <button className="btn-danger py-1" onClick={onStop} title="Stop" aria-label="Stop">
          <Square size={12} fill="currentColor" /> <span className="group-data-compact:hidden">Stop</span>
        </button>
      ) : (
        <button
          className="btn-primary py-1"
          onClick={onRunAll}
          disabled={!conn}
          title="Run all cells in order (stops at the first error)"
          aria-label="Run all"
        >
          <PlayCircle size={14} /> <span className="group-data-compact:hidden">Run all</span>
        </button>
      )}
      <button className="btn-ghost py-1" onClick={() => onAddCell("sql")} title="Add a SQL cell" aria-label="Add a SQL cell">
        <Code2 size={13} /> <span className="group-data-compact:hidden">SQL</span>
      </button>
      <button className="btn-ghost py-1" onClick={() => onAddCell("markdown")} title="Add a text cell" aria-label="Add a text cell">
        <Type size={13} /> <span className="group-data-compact:hidden">Text</span>
      </button>
      <button
        className="btn-ghost py-1"
        disabled={!canCreateJob}
        title="Create a job with one step per SQL cell, each running after the cell above"
        aria-label="Create job"
        onClick={onCreateJob}
      >
        <Workflow size={13} /> <span className="group-data-compact:hidden">Create job</span>
      </button>
      <span className="ml-auto whitespace-nowrap pl-2 text-[11.5px] text-muted" aria-live="polite">
        {saving === "saving" ? (
          "Saving…"
        ) : saving === "pending" ? (
          "Edited"
        ) : saving === "failed" ? (
          <span className="text-danger" title={saveError ?? undefined}>
            Not saved
          </span>
        ) : (
          "Saved"
        )}
      </span>
    </div>
  );
});
