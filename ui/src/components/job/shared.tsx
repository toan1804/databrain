// Pieces the job editor's parts share: status icon and text, progress bar,
// step lists, field styles, info tips and folded sections.
import { AlertTriangle, ChevronRight, FileDown, ArrowDownToLine, CheckCircle2, CircleDashed, Database, Hourglass, Info, Loader2, XCircle } from "lucide-react";
import type { JobNode, JobRun, NodeRunSummary, StepProgress } from "../../lib/types";
import { formatCount, formatDuration, relativeTime } from "../../lib/util";
import { useId, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { useStore } from "../../store";
import { flushDrafts } from "../../drafts";

/**
 * Run `commit` (its latest version) when the component unmounts: a field
 * saved on blur loses its text when the panel closes first (a click on a
 * step unmounts it before the blur). A layout effect, so it runs before the
 * job tab's own "save what's pending" on close.
 */
export function useCommitOnUnmount(commit: () => void) {
  const ref = useRef(commit);
  ref.current = commit;
  useLayoutEffect(() => () => ref.current(), []);
}

/**
 * A change to `T`: fields to set, or a function of the latest `T` (as it is
 * when the change is applied) returning them, or null for no change. A
 * field saved when the panel closes uses the function: the job may have
 * changed meanwhile (the assistant's version shown), and spreading the copy
 * it last saw would undo that.
 */
export type Patch<T> = Partial<T> | ((cur: T) => Partial<T> | null);

/** `cur` with `patch` applied (`cur` itself when it changes nothing). */
export function applyPatch<T extends object>(cur: T, patch: Patch<T>): T {
  const p = typeof patch === "function" ? patch(cur) : patch;
  return p ? { ...cur, ...p } : cur;
}

export const EDITOR_KEY = (job: string, node: string) => `job:${job}:${node}`;

export const isResults = (c: { config: { options?: Partial<Record<string, string>> } }) => c.config.options?.databrain_results === "1";

/** `t` with the text just typed in its editor. */
export function latestTab<T extends { id: string }>(t: T): T {
  flushDrafts();
  return (useStore.getState().tabs.find((x) => x.id === t.id) as T | undefined) ?? t;
}

export function StatusIcon({ status }: { status?: NodeRunSummary["status"] }) {
  switch (status) {
    case "running":
      return <Loader2 size={12} className="shrink-0 animate-spin text-accent" />;
    case "success":
      return <CheckCircle2 size={12} className="shrink-0 text-success" />;
    case "error":
      return <XCircle size={12} className="shrink-0 text-danger" />;
    case "waiting":
      return <Hourglass size={12} className="shrink-0 text-muted" />;
    case "skipped":
    case "cancelled":
    case "pending":
      return <CircleDashed size={12} className="shrink-0 text-muted" />;
    default:
      return null;
  }
}

/** "attempt 2 of 3" of a step that may be tried again (none for its first try while running). */
export function attemptText(s: NodeRunSummary, running: boolean): string {
  if (!s.attempt || !s.attempts || s.attempts < 2) return "";
  if (running) return s.attempt > 1 ? `attempt ${s.attempt} of ${s.attempts}` : "";
  return s.attempt > 1 ? `after ${s.attempt} tries` : "";
}

export function statusText(s: NodeRunSummary | null): string {
  if (!s || !s.status) return "Not run yet";
  switch (s.status) {
    case "running": {
      const tries = attemptText(s, true);
      const doing = s.progress ? `${s.progress.phase}: ${progressDetail(s.progress)}` : "Running…";
      return tries ? `${doing} (${tries})` : doing;
    }
    case "pending":
      return "Waiting for upstream steps";
    case "waiting":
      return s.error ? `Waiting: ${s.error}` : "Waiting for a free slot";
    case "skipped":
      return "Skipped: an upstream step failed";
    case "cancelled":
      return "Cancelled";
    case "error": {
      const tries = attemptText(s, false);
      return `${s.error ?? "Failed"}${tries ? ` (${tries})` : ""}`;
    }
    default:
      return `${s.rows != null ? `${formatCount(s.rows)} rows · ` : ""}${s.file ? `${s.file.split(/[/\\]/).pop()} · ` : ""}${formatDuration(s.duration_ms)}${s.finished_at ? ` · ${relativeTime(s.finished_at)}` : ""}`;
  }
}

export const field = "w-full rounded-md border border-line bg-bg px-2 py-1 text-[12px] focus:border-accent focus:outline-none";
export const label = "mb-1 block text-[11px] font-medium uppercase tracking-wide text-muted";

/**
 * What a run is doing, in one line: its running step and how far it got
 * (or how many run at once), or how it ended.
 */
export function runLine(run: JobRun, now: number): string {
  const total = run.nodes.length;
  const done = run.nodes.filter((n) => n.status === "success").length;
  const took = formatDuration(Math.max(0, (run.finished_at ?? now) - run.started_at));
  switch (run.status) {
    case "running": {
      const active = run.nodes.filter((n) => n.status === "running");
      const steps = total > 1 ? `${done} of ${total} steps done · ` : "";
      if (active.length === 1) return `${steps}${active[0].name}: ${statusText(active[0])} · ${took}`;
      if (active.length > 1) return `${steps}${active.length} steps running · ${took}`;
      return `${steps}${took}`;
    }
    case "success":
      return `Finished in ${took} · ${total} step${total === 1 ? "" : "s"}`;
    case "cancelled":
      return `Stopped after ${took}`;
    default: {
      const failed = run.nodes.find((n) => n.status === "error");
      return failed ? `Failed at ${failed.name}: ${failed.error ?? "see its runs"}` : `Failed: ${run.error ?? "see its runs"}`;
    }
  }
}

/**
 * What the user should change about a load (a column of the rows that isn't
 * the table's type, so they went by INSERTs instead of a bulk load).
 */
export function Warnings({ warnings, className = "" }: { warnings?: string[] | null; className?: string }) {
  if (!warnings?.length) return null;
  return (
    <div className={`space-y-1 ${className}`}>
      {warnings.map((w, i) => (
        <div key={i} role="note" className="flex items-start gap-1 rounded-md border border-warning/40 bg-warning/10 px-2 py-1 text-[11.5px]">
          <AlertTriangle size={12} className="mt-0.5 shrink-0 text-warning" /> <span className="min-w-0 break-words">{w}</span>
        </div>
      ))}
    </div>
  );
}

/** A time estimate, to the second: "45s", "3m 05s", "1h 20m". */
export function roughTime(ms: number): string {
  const s = Math.max(1, Math.round(ms / 1000));
  if (s < 60) return `${s}s`;
  if (s < 3600) return `${Math.floor(s / 60)}m ${String(s % 60).padStart(2, "0")}s`;
  return `${Math.floor(s / 3600)}h ${String(Math.floor((s % 3600) / 60)).padStart(2, "0")}m`;
}

/**
 * How far a running step got: rows out of the total with the rate and the
 * time left; rows so far and the time taken when the total isn't known
 * (rows read as the query runs); every row sent while the database still
 * works on them (a commit, a COPY INTO, a load job).
 */
export function progressDetail(p: StepProgress): string {
  const secs = (p.elapsed_ms ?? 0) / 1000;
  const rate = secs >= 1 && p.done > 0 ? p.done / secs : 0;
  const perSec = rate > 0 ? ` · ${formatCount(Math.round(rate))} rows/s` : "";
  if (p.total <= 0) return `${formatCount(p.done)} rows${perSec}${secs >= 1 ? ` · ${roughTime(secs * 1000)}` : ""}`;
  if (p.done >= p.total) return `all ${formatCount(p.total)} rows sent, waiting for the database to finish`;
  const pct = Math.floor((p.done / p.total) * 100);
  const left = rate > 0 ? ` · about ${roughTime(((p.total - p.done) / rate) * 1000)} left` : "";
  return `${formatCount(p.done)} / ${formatCount(p.total)} rows · ${pct}%${perSec}${left}`;
}

/** Rows written (or read) so far by a running step. */
export function ProgressBar({ p, compact = false }: { p: StepProgress; compact?: boolean }) {
  // Unknown total, or every row sent and the database still at work: a
  // full bar that pulses, not one stuck at 100% as if it were done.
  const busy = p.total <= 0 || p.done >= p.total;
  const pct = busy ? 100 : Math.min(100, (p.done / p.total) * 100);
  return (
    <div className={compact ? "" : "space-y-0.5"}>
      <div
        className={`w-full overflow-hidden rounded-full bg-line ${compact ? "h-1" : "h-1.5"}`}
        role="progressbar"
        aria-label={p.phase}
        aria-valuemin={0}
        aria-valuemax={busy ? undefined : p.total}
        aria-valuenow={busy ? undefined : p.done}
        aria-valuetext={`${p.phase}: ${progressDetail(p)}`}
      >
        <div className={`h-full rounded-full bg-accent transition-[width] duration-200 ${busy ? "animate-pulse opacity-60" : ""}`} style={{ width: `${pct}%` }} />
      </div>
      {!compact && (
        <div className="flex justify-between text-[11px] text-muted">
          <span className="shrink-0">{p.phase}</span>
          <span className="min-w-0 truncate pl-2 text-right">{progressDetail(p)}</span>
        </div>
      )}
    </div>
  );
}

export function actionIcon(kind: JobNode["kind"], size = 14) {
  return kind === "load" ? <ArrowDownToLine size={size} className="shrink-0 text-accent" /> : kind === "export" ? <FileDown size={size} className="shrink-0 text-accent" /> : <Database size={size} className="shrink-0 text-accent" />;
}

export function NodeList({ title, nodes, onSelect, empty }: { title: string; nodes: JobNode[]; onSelect: (id: string) => void; empty: string }) {
  return (
    <div>
      <div className={label}>{title}</div>
      {nodes.length === 0 ? (
        <div className="text-muted">{empty}</div>
      ) : (
        nodes.map((n) => (
          <button key={n.id} className="block max-w-full truncate font-mono text-accent hover:underline" onClick={() => onSelect(n.id)}>
            {n.name}
          </button>
        ))
      )}
    </div>
  );
}

/**
 * An ⓘ that shows `text` on hover or focus: help that would otherwise be a
 * paragraph under a field. The text is the button's accessible description;
 * the bubble is placed in the window (a panel that scrolls doesn't cut it).
 */
export function InfoTip({ text, className = "" }: { text: string; className?: string }) {
  const id = useId();
  const [at, setAt] = useState<{ x: number; y: number } | null>(null);
  const show = (el: HTMLElement) => {
    const r = el.getBoundingClientRect();
    const w = 288;
    setAt({ x: Math.max(8, Math.min(r.right + 6, window.innerWidth - w - 8)), y: Math.max(8, Math.min(r.top - 4, window.innerHeight - 120)) });
  };
  return (
    <span className={`inline-flex align-middle ${className}`}>
      <button
        type="button"
        className="inline-flex text-muted hover:text-fg focus:text-fg focus:outline-none"
        aria-label="More about this"
        aria-describedby={id}
        onMouseEnter={(e) => show(e.currentTarget)}
        onFocus={(e) => show(e.currentTarget)}
        onMouseLeave={() => setAt(null)}
        onBlur={() => setAt(null)}
      >
        <Info size={12} />
      </button>
      <span
        id={id}
        role="tooltip"
        hidden={!at}
        style={at ? { left: at.x, top: at.y } : undefined}
        className="pointer-events-none fixed z-50 w-72 whitespace-normal rounded-md border border-line bg-panel-2 px-2.5 py-2 text-[11.5px] font-normal normal-case leading-snug tracking-normal text-fg shadow-lg"
      >
        {text}
      </span>
    </span>
  );
}

/** A section folded under its title, with a one-line summary of what it holds. */
export function Fold({ title, summary, open: initial = false, children, className = "" }: { title: string; summary?: string; open?: boolean; children: ReactNode; className?: string }) {
  const [open, setOpen] = useState(initial);
  return (
    <section className={className} aria-label={title}>
      <button type="button" className="flex w-full items-center gap-1.5 py-1.5 text-left text-[12px]" aria-expanded={open} onClick={() => setOpen((o) => !o)}>
        <ChevronRight size={13} className={`shrink-0 text-muted transition-transform ${open ? "rotate-90" : ""}`} />
        <span className="font-medium">{title}</span>
        {summary && <span className="min-w-0 truncate text-[11.5px] text-muted">{summary}</span>}
      </button>
      {open && <div className="space-y-2 pb-2 pl-5 pt-1">{children}</div>}
    </section>
  );
}
