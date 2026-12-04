import { useState } from "react";
import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { Copy, Loader2, Server } from "lucide-react";
import { api, toError } from "../../lib/api";
import type { ServerDetails as Details } from "../../lib/bindings/ServerDetails";
import type { ServerDetailsRequest } from "../../lib/bindings/ServerDetailsRequest";
import type { QueryTrace } from "../../lib/bindings/QueryTrace";
import { useStore } from "../../store";

/** Where a run ran and what it was, for Server details. */
export interface DetailsTarget {
  connectionId: string;
  sql: string;
  startedAt: number;
  durationMs: number;
  /** The tab it ran in: its session's id is read on the first click when the trace has none. */
  sessionKey?: string;
}

/** The request for `target`'s run, with its trace's ids. */
export function detailsRequest(target: DetailsTarget, trace: QueryTrace, confirmed = false): ServerDetailsRequest {
  return {
    session_key: target.sessionKey ?? null,
    query_id: trace.server?.query_id ?? null,
    session_id: trace.session_id ?? null,
    sql: target.sql,
    started_at_ms: target.startedAt,
    duration_ms: target.durationMs,
    confirmed,
  };
}

/**
 * "Server details": what the server itself recorded about the run (its
 * statistics), read only when clicked, on the connection's metadata
 * session. A missing privilege says which, with the statement for a DBA.
 */
export function ServerDetails({ target, trace }: { target: DetailsTarget; trace: QueryTrace }) {
  const [busy, setBusy] = useState(false);
  const [answer, setAnswer] = useState<Details | { kind: "error"; message: string } | null>(null);
  const read = async (confirmed: boolean) => {
    setBusy(true);
    try {
      setAnswer(await api.serverDetails(target.connectionId, detailsRequest(target, trace, confirmed)));
    } catch (e) {
      setAnswer({ kind: "error", message: toError(e).message });
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="pt-1">
      <button type="button" className="btn-ghost border border-line px-2 py-0.5 text-[11.5px]" disabled={busy} onClick={() => void read(false)}>
        {busy ? <Loader2 size={11} className="animate-spin" /> : <Server size={11} />} Server details
      </button>
      {answer && (
        <div className="mt-1.5 select-text rounded border border-line p-2 text-[11.5px]" role="region" aria-label="Server details">
          {answer.kind === "found" && (
            <>
              <table className="w-full">
                <tbody>
                  {answer.items.map((i) => (
                    <tr key={i.label}>
                      <td className="pr-3 text-muted">{i.label}</td>
                      <td className="text-right font-mono tabular-nums">{i.value}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
              <p className="mt-1 text-muted">
                From {answer.source}
                {answer.note ? `. ${answer.note}` : ""}
              </p>
            </>
          )}
          {answer.kind === "not_found" && <p className="text-muted">{answer.message}</p>}
          {answer.kind === "unsupported" && <p className="text-muted">{answer.reason}</p>}
          {answer.kind === "error" && <p className="text-danger">{answer.message}</p>}
          {answer.kind === "confirm" && (
            <div className="flex items-center gap-2">
              <p className="flex-1 text-muted">{answer.message}</p>
              <button type="button" className="btn-ghost border border-line px-2 py-0.5" onClick={() => void read(true)}>
                Read anyway
              </button>
            </div>
          )}
          {answer.kind === "missing" && (
            <>
              <p>{answer.message}</p>
              {answer.grant && (
                <div className="mt-1">
                  <div className="flex items-center gap-1 text-muted">
                    For a DBA to run:
                    <button
                      type="button"
                      className="icon-btn h-5 w-5"
                      aria-label="Copy the statement"
                      title="Copy"
                      onClick={() =>
                        void writeText(answer.grant!)
                          .then(() => useStore.getState().toast("Copied", "success"))
                          .catch((e) => useStore.getState().toast(toError(e).message, "error"))
                      }
                    >
                      <Copy size={11} />
                    </button>
                  </div>
                  <pre className="mt-0.5 whitespace-pre-wrap rounded bg-panel-2 p-1.5 font-mono text-[11px]">{answer.grant}</pre>
                </div>
              )}
            </>
          )}
        </div>
      )}
    </div>
  );
}
