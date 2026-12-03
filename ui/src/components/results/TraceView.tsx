import type { QueryTrace } from "../../lib/bindings/QueryTrace";
import { formatUs, slowestPhase, traceNotes, waterfall } from "../../lib/trace";

/** A statement's trace: its phases on one time axis, then what they say. */
export function TraceView({ trace, durationMs }: { trace: QueryTrace; durationMs?: number }) {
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
      {traceNotes(trace).map((n, i) => (
        <p key={i} className="text-muted">
          {n}
        </p>
      ))}
    </div>
  );
}
