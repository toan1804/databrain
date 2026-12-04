import { useCallback, useEffect, useRef, useState } from "react";
import { useAi } from "../../aiStore";
import { api, toError } from "../../lib/api";
import type { AiTrace } from "../../lib/bindings/AiTrace";
import type { AiTraceStep } from "../../lib/bindings/AiTraceStep";
import type { QueryTrace } from "../../lib/bindings/QueryTrace";
import { STEP_LABEL, endedText, stepBar, stepLines, turnEnd } from "../../lib/aiTrace";
import { formatDuration } from "../../lib/util";
import { useStore } from "../../store";
import { TraceView } from "../results/TraceView";
import { Modal } from "../ui";
import { ExportTrace, exportTrace } from "./ExportTrace";

/** Tools whose step ran queries: their query traces open from the step. */
const QUERY_TOOLS = new Set(["run_query", "query_outputs", "get_sample_rows"]);

/** How long an MCP server's open trace may go without a step before it reads as ended (its process killed). */
const MCP_QUIET_MS = 60_000;

/**
 * An MCP server's open trace: `active` (a call running, or one in the last
 * minute), `quiet` (open, no call for a minute: the client is idle, or its
 * process was stopped without ending it), or `ended`.
 */
export function mcpState(t: AiTrace, steps: AiTraceStep[], now = Date.now()): "active" | "quiet" | "ended" {
  if (t.ended_at != null) return "ended";
  if (steps.some((s) => s.duration_ms == null && s.kind === "tool")) return "active";
  const last = Math.max(t.started_at, ...steps.map((s) => s.started_at + (s.duration_ms ?? 0)));
  return now - last < MCP_QUIET_MS ? "active" : "quiet";
}

/** A conversation's trace (`sessionId`), or an MCP server process's (`traceId`): each turn's steps on its own time axis. */
export function ConversationTrace({ sessionId, traceId, onClose }: { sessionId?: string; traceId?: string; onClose: () => void }) {
  const [turns, setTurns] = useState<AiTrace[] | null>(null);
  const [steps, setSteps] = useState<Record<string, AiTraceStep[]>>({});
  const tick = useAi((s) => (sessionId ? (s.traceTicks[sessionId] ?? 0) : 0));
  // An MCP server's trace is written by another process: read again every 2 s while it runs.
  const [poll, setPoll] = useState(0);
  const connections = useStore((s) => s.connections);
  const name = (id: string) => connections.find((c) => c.id === id)?.name ?? id;
  // What is loaded of each turn, kept across reloads (earlier pages too).
  const known = useRef<{ turns: AiTrace[]; steps: Record<string, AiTraceStep[]> }>({ turns: [], steps: {} });
  // "Include SQL and error text": one choice for the whole export and each turn's.
  const [withText, setWithText] = useState(false);
  const [exporting, setExporting] = useState(false);
  const exportTurn = (id: string) => {
    setExporting(true);
    void exportTrace({ kind: "trace", trace_id: id }, withText).finally(() => setExporting(false));
  };

  const load = useCallback(async () => {
    try {
      const t = sessionId ? await api.aiTraces(sessionId) : await api.aiTrace(traceId!).then((x) => (x ? [x] : []));
      const before = known.current;
      // Only a turn that is new or changed (a running one) is read again: its newest page, merged.
      // An open MCP trace: always (a step finishes in place, its count unchanged).
      const changed = t.filter((x) => {
        const was = before.turns.find((b) => b.id === x.id);
        return !was || was.steps !== x.steps || was.ended_at !== x.ended_at || (x.caller === "mcp" && x.ended_at == null);
      });
      const pages = await Promise.all(changed.map((x) => api.aiTraceSteps(x.id)));
      const next = { ...before.steps };
      changed.forEach((x, i) => {
        const have = next[x.id] ?? [];
        const fresh = pages[i];
        const firstSeq = fresh[0]?.seq ?? Infinity;
        next[x.id] = [...have.filter((s) => s.seq < firstSeq), ...fresh];
      });
      known.current = { turns: t, steps: next };
      setTurns(t);
      setSteps(next);
    } catch (e) {
      useStore.getState().toast(toError(e).message, "error");
    }
  }, [sessionId, traceId]);
  // Again as the running turn records steps.
  useEffect(() => {
    void load();
  }, [load, tick, poll]);
  const state = traceId && turns?.[0] ? mcpState(turns[0], steps[turns[0].id] ?? []) : null;
  // Every 2 s while active, every 10 s while quiet (it may go on), not once ended.
  useEffect(() => {
    if (!state || state === "ended") return;
    const t = setTimeout(() => setPoll((p) => p + 1), state === "active" ? 2000 : 10_000);
    return () => clearTimeout(t);
  }, [state, poll]);

  const earlier = async (t: AiTrace) => {
    const have = steps[t.id] ?? [];
    const more = await api.aiTraceSteps(t.id, have[0]?.seq);
    const next = { ...known.current.steps, [t.id]: [...more, ...have] };
    known.current = { ...known.current, steps: next };
    setSteps(next);
  };

  return (
    <Modal
      title={traceId ? "MCP client trace" : "Conversation trace"}
      onClose={onClose}
      width={720}
      footer={
        turns?.length ? (
          <ExportTrace of={traceId ? { kind: "trace", trace_id: traceId } : { kind: "conversation", session_id: sessionId! }} include={withText} onInclude={setWithText} />
        ) : undefined
      }
    >
      {turns === null ? (
        <p className="text-[12px] text-muted">Loading…</p>
      ) : turns.length === 0 ? (
        <p className="text-[12px] text-muted">No trace for this conversation: it ran with traces off (Settings → Queries) or before DataBrain kept them.</p>
      ) : (
        <div className="max-h-[70vh] space-y-4 overflow-auto pr-1">
          {turns.map((t, i) => {
            const list = steps[t.id] ?? [];
            const end = turnEnd(t, list);
            return (
              <section key={t.id} aria-label={t.caller === "mcp" ? "MCP client" : `Turn ${i + 1}`}>
                <h3 className="mb-1 flex items-center gap-2 text-[12.5px] font-medium">
                  {t.caller === "mcp" ? (t.client ?? "MCP client") : `Turn ${i + 1}`}
                  <span className="font-normal text-muted">
                    {t.caller === "mcp"
                      ? `${t.ended_at != null ? endedText(t) : state === "active" ? "Running" : "Open, no call in the last minute (idle, or its process stopped)"} · ${formatDuration(end - t.started_at)} · the client's model is not visible to DataBrain`
                      : `${[t.provider_kind, t.model].filter(Boolean).join(" · ")} · ${endedText(t)} · ${formatDuration(end - t.started_at)}`}
                  </span>
                  {t.caller !== "mcp" && turns.length > 1 && (
                    <button className="ml-auto text-[11px] font-normal text-accent hover:underline disabled:opacity-50" disabled={exporting} onClick={() => exportTurn(t.id)}>
                      Export turn…
                    </button>
                  )}
                </h3>
                {list.length > 0 && list[0].seq > 1 && (
                  <button className="btn-ghost mb-1 px-1.5 py-0.5 text-[11px]" onClick={() => void earlier(t)}>
                    {list[0].seq - 1} earlier steps
                  </button>
                )}
                <ol className="space-y-1">
                  {list.map((s) => (
                    <Step key={s.id} step={s} bar={stepBar(t, s, end)} lines={stepLines(s, name)} />
                  ))}
                </ol>
                {t.end_reason && <p className="mt-1 text-[11.5px] text-danger">{t.end_reason}</p>}
              </section>
            );
          })}
        </div>
      )}
    </Modal>
  );
}

function Step({ step, bar, lines }: { step: AiTraceStep; bar: { left: number; width: number }; lines: string[] }) {
  const [query, setQuery] = useState<{ trace: QueryTrace; ms: number } | "none" | null>(null);
  const openQuery = async () => {
    try {
      const ran = await api.aiStepHistory(step.id);
      const h = ran.find((e) => !e.group_id || e.group_join) ?? ran[0];
      const trace = h ? await api.historyTrace(h.id) : null;
      setQuery(trace && h ? { trace, ms: h.duration_ms } : "none");
    } catch (e) {
      useStore.getState().toast(toError(e).message, "error");
    }
  };
  const label =
    step.kind === "summary"
      ? `${step.tool ?? ""} (earlier)`
      : step.kind === "tool" || step.kind === "agent_tool"
        ? (step.tool ?? STEP_LABEL[step.kind])
        : (STEP_LABEL[step.kind] ?? step.kind);
  return (
    <li className="rounded-md px-1.5 py-1 hover:bg-hover/40" aria-label={label}>
      <div className="grid grid-cols-[8rem_1fr_4.5rem] items-center gap-2 text-[11.5px]">
        <span className="truncate font-medium">{label}</span>
        <span className="relative h-2.5 rounded-sm bg-panel-2">
          <span
            className={`absolute top-0 h-full rounded-sm ${step.kind === "model" ? "bg-accent/70" : step.kind === "tool" ? "bg-success/60" : "bg-muted/50"}`}
            style={{ left: `${bar.left}%`, width: `max(2px, ${bar.width}%)` }}
          />
        </span>
        <span className="text-right tabular-nums text-muted">{step.duration_ms != null ? formatDuration(step.duration_ms) : ""}</span>
      </div>
      {lines.map((l, i) => (
        <p key={i} className="select-text pl-[8.5rem] text-[11px] text-muted">
          {l}
        </p>
      ))}
      {step.kind === "tool" && step.tool && QUERY_TOOLS.has(step.tool) && (
        <div className="pl-[8.5rem]">
          {query === null ? (
            <button className="text-[11px] text-accent hover:underline" onClick={() => void openQuery()}>
              Query trace
            </button>
          ) : query === "none" ? (
            <p className="text-[11px] text-muted">No query trace: the query didn't run, or ran with traces off.</p>
          ) : (
            <div className="mt-1 rounded border border-line p-2">
              <TraceView trace={query.trace} durationMs={query.ms} />
            </div>
          )}
        </div>
      )}
    </li>
  );
}
