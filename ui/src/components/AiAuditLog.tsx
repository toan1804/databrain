import { Fragment, useEffect, useState } from "react";
import { ChevronDown, ChevronRight } from "lucide-react";
import { api } from "../lib/api";
import type { AuditEntry } from "../lib/types";
import { relativeTime } from "../lib/util";
import { useStore } from "../store";

/** Settings → AI audit log: one line per AI tool call; click a line for its whole summary and arguments. */
export function AiAuditLog() {
  const [items, setItems] = useState<AuditEntry[]>([]);
  const [open, setOpen] = useState<ReadonlySet<number>>(new Set());
  const connections = useStore((s) => s.connections);
  useEffect(() => {
    api.aiAudit().then(setItems).catch(() => {});
  }, []);
  const toggle = (id: number) =>
    setOpen((o) => {
      const next = new Set(o);
      if (!next.delete(id)) next.add(id);
      return next;
    });
  return (
    <div className="max-h-[460px] overflow-auto text-[12px]">
      {items.length === 0 && <div className="py-8 text-center text-muted">No AI tool calls yet</div>}
      <table className="w-full">
        <tbody>
          {items.map((a) => {
            const shown = open.has(a.id);
            const args = JSON.stringify(a.args);
            return (
              <Fragment key={a.id}>
                <tr className={`align-top ${shown ? "" : "border-b border-line/60"}`}>
                  <td className="whitespace-nowrap py-1 pr-2 text-muted">{relativeTime(a.created_at)}</td>
                  <td className="py-1 pr-2 font-mono">{a.tool}</td>
                  <td className="py-1 pr-2">
                    <span
                      className={`rounded px-1 text-[10.5px] ${
                        a.decision === "denied" || a.decision === "blocked" ? "bg-danger/15 text-danger" : a.decision === "approved" ? "bg-success/15 text-success" : "bg-panel-2 text-muted"
                      }`}
                    >
                      {a.decision}
                    </span>
                  </td>
                  <td className="py-1 pr-2 text-muted">{connections.find((c) => c.id === a.connection_id)?.name ?? ""}</td>
                  <td className="max-w-[260px] py-1">
                    <button
                      type="button"
                      className="flex w-full min-w-0 items-start gap-1 text-left font-mono text-[11px] text-muted hover:text-text"
                      aria-expanded={shown}
                      title={shown ? "Hide the details" : "Show all of it"}
                      onClick={() => toggle(a.id)}
                    >
                      {shown ? <ChevronDown size={12} className="mt-px shrink-0" /> : <ChevronRight size={12} className="mt-px shrink-0" />}
                      <span className="truncate">{a.summary ?? args}</span>
                    </button>
                  </td>
                </tr>
                {shown && (
                  <tr className="border-b border-line/60">
                    <td colSpan={5} className="pb-2 pl-4 pr-1">
                      {a.summary != null && <div className="whitespace-pre-wrap break-words font-mono text-[11px]">{a.summary}</div>}
                      <pre className="mt-1 whitespace-pre-wrap break-all rounded bg-panel-2 p-1.5 font-mono text-[11px] text-muted select-text" aria-label="Arguments">
                        {JSON.stringify(a.args, null, 2)}
                      </pre>
                    </td>
                  </tr>
                )}
              </Fragment>
            );
          })}
        </tbody>
      </table>
    </div>
  );
}
