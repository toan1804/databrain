import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { Copy } from "lucide-react";
import type { QueryTrace } from "../../lib/bindings/QueryTrace";
import { toError } from "../../lib/api";
import { formatUs, slowestPhase, traceIds, traceNotes, waterfall } from "../../lib/trace";
import { useStore } from "../../store";
import { ServerDetails, type DetailsTarget } from "./ServerDetails";

/**
 * A statement's trace: its phases on one time axis, then what they say;
 * with `details` (where it ran), the Server details button. A combined
 * statement's join has none (its parts do: DuckDB ran the join).
 */
export function TraceView({ trace, durationMs, details }: { trace: QueryTrace; durationMs?: number; details?: DetailsTarget }) {
  const rows = waterfall(trace, durationMs !== undefined ? durationMs * 1000 : undefined);
  const slowest = slowestPhase(trace);
  return (
    <div className="space-y-1 font-sans text-[11.5px]" aria-label="Trace">
      <ul className="space-y-0.5">
        {rows.map((r, i) => (
          <li key={i} className="grid grid-cols-[7.5rem_1fr_4.5rem] items-center gap-2" aria-label={`${r.label}: ${formatUs(r.us)}`}>
            <span className={r.phase === slowest ? "font-semibold text-text" : "text-muted"}>{r.label}</span>
            <span className="relative h-2.5 rounded-sm bg-panel-2">
              <span
                className={`absolute top-0 h-full rounded-sm ${r.phase === "stop" ? "bg-warning/70" : r.phase === slowest ? "bg-accent" : "bg-accent/45"}`}
                style={{ left: `${r.left}%`, width: `max(2px, ${r.width}%)` }}
              />
            </span>
            <span className="text-right tabular-nums text-muted">{formatUs(r.us)}</span>
          </li>
        ))}
      </ul>
      {traceIds(trace).map((id) => (
        <p key={id.label} className="flex items-center gap-1 text-muted">
          {id.label}: <code className="select-text font-mono text-[11px] text-text">{id.value}</code>
          <button
            type="button"
            className="icon-btn h-5 w-5"
            aria-label={`Copy the ${id.label.toLowerCase()}`}
            title="Copy"
            onClick={() =>
              void writeText(id.value)
                .then(() => useStore.getState().toast("Copied", "success"))
                .catch((e) => useStore.getState().toast(toError(e).message, "error"))
            }
          >
            <Copy size={11} />
          </button>
        </p>
      ))}
      {traceNotes(trace).map((n, i) => (
        <p key={i} className="text-muted">
          {n}
        </p>
      ))}
      {details && !trace.combined && <ServerDetails target={details} trace={trace} />}
    </div>
  );
}
