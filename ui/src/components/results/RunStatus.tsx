import { useEffect, useState } from "react";
import { AlertCircle, Ban, CheckCircle2, Loader2, Play, Wrench, X } from "lucide-react";
import { lineOf, locateStatement, useAi } from "../../aiStore";
import { editorBridge } from "../../editorBridge";
import { formatCount, formatDuration, sqlPreview } from "../../lib/util";
import { useStore, type StatementRun, type TabRun } from "../../store";
import { kbd } from "../../lib/platform";
import { LiveTraceView, TraceView } from "./TraceView";

export function StatusIcon({ s }: { s: StatementRun }) {
  if (s.status === "running" || s.status === "pending") return <Loader2 size={12} className="animate-spin text-accent" />;
  if (s.status === "error") return <AlertCircle size={12} className="text-danger" />;
  if (s.status === "cancelled") return <Ban size={12} className="text-muted" />;
  return <CheckCircle2 size={12} className="text-success" />;
}

export function RunSummary({ run }: { run: TabRun }) {
  const [now, setNow] = useState(Date.now());
  useEffect(() => {
    if (!run.running) return;
    const t = setInterval(() => setNow(Date.now()), 100);
    return () => clearInterval(t);
  }, [run.running]);
  if (run.running) {
    const done = run.statements.filter((s) => s.status === "done").length;
    return (
      <span className="flex items-center gap-1.5">
        <Loader2 size={12} className="animate-spin text-accent" />
        {run.statements.length > 1 && `${done}/${run.statements.length} · `}
        {formatDuration(now - run.startedAt)}
      </span>
    );
  }
  return (
    <span>
      {run.finishedStatus === "cancelled" ? `${run.stopReason ?? "Cancelled"} · ` : run.finishedStatus === "error" ? "Failed · " : ""}
      {run.durationMs !== undefined && formatDuration(run.durationMs)}
    </span>
  );
}

/** `compact`: a notebook cell's output, which may be short: what it does now, without its phases. */
export function RunningView({ run, tabId, compact = false }: { run: TabRun; tabId: string; compact?: boolean }) {
  const cancel = useStore((s) => s.cancelTab);
  const cur = run.statements.find((s) => s.status === "running");
  return (
    <div className="flex h-full flex-col items-center justify-center gap-3 text-[12.5px] text-muted">
      <Loader2 size={22} className="animate-spin text-accent" />
      <div className="max-w-[70%] truncate font-mono text-[11.5px]">{cur ? sqlPreview(cur.plan.sql, 120) : "Connecting…"}</div>
      {cur?.live &&
        (compact ? (
          <LiveTraceView live={cur.live} brief />
        ) : (
          <div className="w-[min(36rem,85%)] rounded-md border border-line bg-panel-2/40 px-3 py-2">
            <LiveTraceView live={cur.live} />
          </div>
        ))}
      {cur?.downloading && cur.serverMs !== undefined && <div>Finished on the server in {formatDuration(cur.serverMs)} · downloading the result</div>}
      {cur?.progressRows ? <div>{formatCount(cur.progressRows)} rows fetched</div> : null}
      {cur?.notices.map((n, i) => (
        <div key={i} className="max-w-[70%] select-text rounded-md border border-warning/40 bg-warning/5 px-2 py-1 text-center text-[11.5px] text-warning">
          {n}
        </div>
      ))}
      <button className="btn-ghost border border-line" onClick={() => cancel(tabId)}>
        <X size={14} /> Cancel <span className="kbd ml-1">{kbd("⌘.")}</span>
      </button>
    </div>
  );
}

export function ErrorView({ stmt, tabId, connectionId, count, noEditor = false }: { stmt: StatementRun; tabId: string; connectionId?: string | null; count: number; noEditor?: boolean }) {
  const e = stmt.error!;
  const cancelled = stmt.status === "cancelled";
  // Stopped from elsewhere (History, the assistant): the reason is its message.
  const stoppedFor = cancelled && e.code === "stopped";
  const send = useAi((s) => s.send);
  // Line in the editor, so "statement 1" isn't read as the editor's first one
  // when only a later statement was run.
  const doc = editorBridge.snapshot(tabId)?.sql;
  const at = doc !== undefined ? locateStatement(doc, stmt.plan) : null;
  const line = doc !== undefined && at ? lineOf(doc, at.from) : null;
  const fix = () =>
    void send({
      message: `Fix this error in the statement that failed${line ? ` (line ${line})` : ""}:\n${e.message}`,
      mode: "fix_error",
      targetKey: tabId,
      connectionId: connectionId ?? undefined,
      context: { last_error: e.message },
    });
  return (
    <div className="h-full overflow-auto p-4">
      <div
        className={`rounded-lg border p-3 ${cancelled ? "border-line bg-panel-2" : "border-danger/40 bg-danger/10"}`}
        role="alert"
      >
        <div className="mb-1 flex items-center gap-2 text-[13px] font-semibold">
          {cancelled ? <Ban size={15} className="text-muted" /> : <AlertCircle size={15} className="text-danger" />}
          {stoppedFor
            ? e.message
            : cancelled
              ? "Query cancelled"
              : `${count > 1 ? `Statement ${stmt.plan.index + 1} of ${count}` : "Statement"} failed${line ? ` · line ${line}` : ""}`}
          {e.code && !stoppedFor && <span className="rounded bg-panel px-1.5 font-mono text-[11px] text-muted">{e.code}</span>}
        </div>
        {!cancelled && <pre className="whitespace-pre-wrap break-words font-mono text-[12px] select-text">{e.message}</pre>}
        <div className="mt-2 font-mono text-[11px] text-muted">{sqlPreview(stmt.plan.sql, 200)}</div>
        {!cancelled && e.code === "part_too_large" && !noEditor && (
          <button
            className="btn-ghost mt-2 mr-2 border border-line py-1"
            title="Read every row of each part, this run only"
            onClick={() => void useStore.getState().runWithoutPartLimit(tabId, stmt.plan.sql, at?.from ?? 0)}
          >
            <Play size={12} /> Run again without the limit
          </button>
        )}
        {!cancelled && !noEditor && (
          <button className="btn-ghost mt-2 border border-line py-1" onClick={fix}>
            <Wrench size={12} /> Fix with AI
          </button>
        )}
      </div>
    </div>
  );
}

export function DoneView({ stmt }: { stmt: StatementRun }) {
  return (
    <div className="flex h-full flex-col items-center justify-center gap-2 text-[13px]">
      <CheckCircle2 size={22} className="text-success" />
      <div>
        {stmt.rowsAffected !== null && stmt.rowsAffected !== undefined
          ? `${formatCount(stmt.rowsAffected)} row${stmt.rowsAffected === 1 ? "" : "s"} affected`
          : "Statement executed"}
        {stmt.durationMs !== undefined && <span className="text-muted"> · {formatDuration(stmt.durationMs)}</span>}
      </div>
      <div className="max-w-[70%] truncate font-mono text-[11.5px] text-muted">{sqlPreview(stmt.plan.sql, 120)}</div>
    </div>
  );
}

/** Where statement `s` of `run` ran, for Server details (a part: its own connection). */
function detailsOf(run: TabRun, s: StatementRun, tabConnection?: string | null) {
  const connectionId = s.part ? s.output?.connection_id : (run.connectionId ?? tabConnection ?? undefined);
  if (!connectionId || s.startedAt === undefined || s.durationMs === undefined || (s.status !== "done" && s.status !== "error")) return undefined;
  return { connectionId, sql: s.plan.sql, startedAt: s.startedAt, durationMs: s.durationMs };
}

export function Messages({ run, connectionId }: { run: TabRun; connectionId?: string | null }) {
  const slowMs = useStore((s) => s.slowQuerySeconds) * 1000;
  return (
    <div className="h-full overflow-auto p-3 font-mono text-[12px] select-text">
      {run.statements.map((s) => (
        <div key={s.plan.index} className="mb-2 border-b border-line pb-2 last:border-0">
          <div className="flex items-center gap-2">
            <StatusIcon s={s} />
            <span className="text-muted">#{s.plan.index + 1}</span>
            <span className="truncate">{sqlPreview(s.plan.sql, 140)}</span>
          </div>
          <div className="mt-1 pl-6 text-[11.5px] text-muted">
            {s.status === "done" &&
              (s.result
                ? `${formatCount(s.result.total_rows)} rows${s.result.truncated ? " (limited)" : ""}`
                : s.rowsAffected !== null && s.rowsAffected !== undefined
                  ? `${formatCount(s.rowsAffected)} rows affected`
                  : "OK")}
            {s.durationMs !== undefined && ` · ${formatDuration(s.durationMs)}`}
            {s.serverMs !== undefined && s.durationMs !== undefined && s.durationMs - s.serverMs > 1000 && ` (${formatDuration(s.serverMs)} on the server, the rest downloading)`}
            {s.status === "pending" && "Not executed"}
          </div>
          {s.error && s.status === "error" && <div className="mt-1 whitespace-pre-wrap pl-6 text-danger">{s.error.message}</div>}
          {s.notices.map((n, i) => (
            <div key={i} className="mt-1 pl-6 text-warning">
              {n}
            </div>
          ))}
          {s.status === "running" && s.live && (
            <details className="mt-1 pl-6" open>
              <summary className="cursor-pointer font-sans text-[11.5px] text-muted select-none">Trace so far</summary>
              <div className="mt-1 max-w-xl">
                <LiveTraceView live={s.live} />
              </div>
            </details>
          )}
          {s.trace && (
            // Open on its own for a slow statement.
            <details className="mt-1 pl-6" open={slowMs > 0 && (s.durationMs ?? 0) >= slowMs}>
              <summary className="cursor-pointer font-sans text-[11.5px] text-muted select-none">Trace</summary>
              <div className="mt-1 max-w-xl">
                <TraceView trace={s.trace} durationMs={s.durationMs} details={detailsOf(run, s, connectionId)} />
              </div>
            </details>
          )}
        </div>
      ))}
    </div>
  );
}
