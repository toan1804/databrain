import { useState } from "react";
import { save as saveDialog } from "@tauri-apps/plugin-dialog";
import { Download, Loader2 } from "lucide-react";
import { api, toError } from "../../lib/api";
import type { TraceExportOf } from "../../lib/bindings/TraceExportOf";
import { useStore } from "../../store";

/** The file name an export of `of` is offered under. */
export function traceFileName(of: TraceExportOf, now = new Date()): string {
  const day = now.toISOString().slice(0, 10);
  const what =
    of.kind === "run" ? `run-${of.history_id}` : of.kind === "trace" ? `trace-${of.trace_id.slice(0, 8)}` : `conversation-${of.session_id.slice(0, 8)}`;
  return `databrain-${what}-${day}.trace.json`;
}

/** Ask where, then write the export there. False when the user cancelled. */
export async function exportTrace(of: TraceExportOf, includeText: boolean): Promise<boolean> {
  const path = await saveDialog({ defaultPath: traceFileName(of), filters: [{ name: "DataBrain trace", extensions: ["json"] }] });
  if (!path) return false;
  const st = useStore.getState();
  try {
    await api.exportTrace(of, includeText, path);
    st.toast(includeText ? "Trace exported, with SQL and error text (redacted)" : "Trace exported, without SQL or error text", "success");
    return true;
  } catch (e) {
    st.toast(toError(e).message, "error");
    return false;
  }
}

/**
 * "Export trace…" with its "Include SQL and error text (redacted)"
 * checkbox (off by default: the file then holds timings, kinds, codes and
 * lengths, no SQL or error text). `include` is lifted when a parent also
 * exports parts (a conversation's turns) with the same choice.
 */
export function ExportTrace({ of, include, onInclude }: { of: TraceExportOf; include?: boolean; onInclude?: (v: boolean) => void }) {
  const [own, setOwn] = useState(false);
  const [busy, setBusy] = useState(false);
  const text = include ?? own;
  return (
    <div className="flex w-full items-center gap-3">
      <label className="flex cursor-pointer items-center gap-1.5 text-[11.5px] text-muted">
        <input type="checkbox" checked={text} onChange={(e) => (onInclude ?? setOwn)(e.target.checked)} />
        Include SQL and error text (redacted)
      </label>
      <button
        className="btn-ghost ml-auto"
        disabled={busy}
        onClick={() => {
          setBusy(true);
          void exportTrace(of, text).finally(() => setBusy(false));
        }}
      >
        {busy ? <Loader2 size={13} className="animate-spin" /> : <Download size={13} />} Export trace…
      </button>
    </div>
  );
}
