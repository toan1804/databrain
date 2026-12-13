import { memo, useMemo, useState } from "react";
import { AlertCircle, Check, ChevronDown, ChevronRight, Copy, FileCode2, GitFork, Loader2, Play, RefreshCw, Settings2, ShieldAlert } from "lucide-react";
import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import type { ResultInfo } from "../../lib/types";
import { emptyView, lineDiff, sqlPreview } from "../../lib/util";
import { api, isTauri, toError } from "../../lib/api";
import { looksCombined } from "../../lib/cost";
import { runInTabPlan, type RunInTab } from "../../lib/runInTab";
import { useStore } from "../../store";
import { canComparePlans, openPlanCompare } from "../PlanCompareTab";
import { useAi, type ChatItem } from "../../aiStore";
import { editorBridge } from "../../editorBridge";
import { Markdown, type CodeRenderer } from "../Markdown";
import { ResultGrid } from "../ResultGrid";

/**
 * "Run in tab" on a combined query: opened in a new query tab on the chat's
 * connection, its parts marked; run at once only when it is that one
 * combined statement and no part is on a production connection (else the
 * user checks it and presses Run).
 */
export async function runCombinedInTab(code: string): Promise<void> {
  const st = useStore.getState();
  const connectionId = useAi.getState().connectionId ?? undefined;
  const kind = st.connections.find((c) => c.id === connectionId)?.config.kind ?? "duckdb";
  const id = st.newTab({ title: "AI combined query", sql: code, connection_id: connectionId });
  let plan: RunInTab;
  if (!isTauri()) plan = { run: false, why: "Queries run in the DataBrain app." };
  else if (!connectionId) plan = { run: false, why: "Choose the tab's connection, then press Run." };
  else {
    try {
      plan = runInTabPlan(code, await api.combinedParts(kind, code));
    } catch (e) {
      plan = { run: false, why: `Its parts couldn't be read: ${toError(e).message}` };
    }
  }
  if (!plan.run) {
    st.toast(`Not run yet. ${plan.why}`, "info");
    return;
  }
  void useStore.getState().runTab(id, "all", { doc: code, selFrom: 0, selTo: 0, cursor: 0 });
}

/** SQL code block with copy / insert / run actions. */
export function SqlBlock({ code, lang }: { code: string; lang: string }) {
  // No store subscription: a chat has many blocks, and they read the store only when clicked.
  const st = useStore.getState;
  const isSql = !lang || lang === "sql";
  const combined = isSql && looksCombined(code);
  return (
    <div className="overflow-hidden rounded-md border border-line bg-panel-2">
      {/* Long lines wrap: the panel is narrow, and a line cut at its edge
          (its scrollbar hidden until scrolled) looked like the whole statement. */}
      <pre className="max-h-72 overflow-auto whitespace-pre-wrap wrap-anywhere p-2 font-mono text-[12px] leading-snug select-text">{code}</pre>
      <div className="flex gap-1 border-t border-line px-1.5 py-1">
        <button className="btn-ghost h-6 px-1.5 py-0 text-[11px]" onClick={() => void writeText(code).then(() => st().toast("Copied", "success"))}>
          <Copy size={11} /> Copy
        </button>
        {isSql && (
          <>
            <button className="btn-ghost h-6 px-1.5 py-0 text-[11px]" onClick={() => editorBridge.insert(editorBridge.focused() ?? st().activeTabId, code)}>
              <FileCode2 size={11} /> Insert
            </button>
            <button
              className="btn-ghost h-6 px-1.5 py-0 text-[11px]"
              onClick={() => st().newTab({ title: "AI query", sql: code, connection_id: useAi.getState().connectionId })}
            >
              {combined ? <FileCode2 size={11} /> : <Play size={11} />} Open in tab
            </button>
            {combined && (
              <button
                className="btn-ghost h-6 px-1.5 py-0 text-[11px]"
                title="Run it in a new query tab, where each part is read whole on its connection (at once unless a part is on a production connection)"
                onClick={() => void runCombinedInTab(code)}
              >
                <Play size={11} /> Run in tab
              </button>
            )}
          </>
        )}
      </div>
    </div>
  );
}

/** A part of a query over several connections, as the approval lists it. */
interface ApprovalPart {
  name: string;
  connection: string;
  connection_id: string;
  env: string;
  sql: string;
}

/** SQL blocks in answers (module-level, so Markdown's memo holds). */
const sqlCode: CodeRenderer = (c, l, k) => <SqlBlock key={k} code={c} lang={l} />;

/** Memoized: a streamed token replaces only the last item, the others keep their identity. */
export const ChatItemView = memo(function ChatItemView({ item }: { item: ChatItem }) {
  const respondApproval = useAi((s) => s.respondApproval);
  const respondEdit = useAi((s) => s.respondEdit);
  switch (item.kind) {
    case "user":
      return (
        <div className="ml-6 rounded-lg bg-accent/12 px-3 py-2 text-[13px] whitespace-pre-wrap select-text">
          {item.text.split(/((?:^|(?<=[\s(,]))@[A-Za-z_]\w*)/).map((part, i) =>
            part.startsWith("@") ? (
              <span key={i} className="rounded bg-accent/20 px-0.5 font-mono text-[12px] text-accent">
                {part}
              </span>
            ) : (
              part
            ),
          )}
        </div>
      );
    case "assistant":
      return (
        <div className="select-text">
          <Markdown text={item.text} code={sqlCode} />
          {item.streaming && <span className="ml-0.5 inline-block h-3 w-1.5 animate-pulse bg-accent align-middle" />}
        </div>
      );
    case "error":
      return (
        <div className="rounded-lg border border-danger/40 bg-danger/10 p-2 text-[12.5px]" role="alert">
          <div className="flex items-start gap-2">
            <AlertCircle size={14} className="mt-px shrink-0 text-danger" />
            <span className="break-words">{item.text}</span>
          </div>
          {item.reauthed && <div className="mt-1.5 text-[11.5px] text-success">Signed in again. Send the question again?</div>}
          {(item.providerId !== undefined || item.retry) && (
            <div className="mt-1.5 flex flex-wrap gap-1.5">
              {item.retry && (
                <button
                  className={`${item.reauthed ? "btn-primary" : "btn-ghost border border-line"} py-1 text-[12px]`}
                  onClick={() => useAi.getState().resend(item.id)}
                  title={item.retry.message}
                >
                  <RefreshCw size={12} /> Resend question
                </button>
              )}
              {item.providerId !== undefined && !item.reauthed && (
                <button className="btn-ghost border border-line py-1 text-[12px]" onClick={() => useAi.getState().openProviderSettings(item.providerId)}>
                  <Settings2 size={12} /> Open provider settings to sign in again
                </button>
              )}
            </div>
          )}
        </div>
      );
    case "tool":
      return <ToolCard item={item} />;
    case "approval":
      return <ApprovalCard item={item} onRespond={respondApproval} />;
    case "edit":
      return <EditCard item={item} onRespond={respondEdit} />;
  }
});

const TOOL_LABELS: Record<string, string> = {
  search_schema: "Searched schema",
  describe_table: "Described table",
  index_tables: "Indexed tables",
  list_tables: "Listed tables",
  get_sample_rows: "Sampled rows",
  run_query: "Ran query",
  query_result: "Queried result",
  result_summary: "Summarized result",
  add_knowledge_note: "Added knowledge note",
  update_knowledge_note: "Updated knowledge note",
  list_knowledge_notes: "Read notes & glossary",
  save_query: "Saved query",
  get_editor: "Read editor",
  write_editor: "Proposed editor change",
  list_outputs: "Listed outputs",
  query_outputs: "Queried outputs (DuckDB)",
  list_connections: "Listed connections",
  list_jobs: "Listed jobs",
  get_job: "Read job",
  create_job: "Created job",
  update_job: "Updated job",
  run_job: "Ran job",
};

function ToolCard({ item }: { item: Extract<ChatItem, { kind: "tool" }> }) {
  const [open, setOpen] = useState(false);
  const arg = (k: string) => (typeof item.args[k] === "string" ? (item.args[k] as string) : undefined);
  const subject = arg("sql") ?? arg("table") ?? arg("query") ?? arg("note") ?? arg("name") ?? "";
  const results = useMemo(() => {
    const d = item.display as { statements?: { result?: ResultInfo }[] } | undefined;
    return (d?.statements ?? []).map((s) => s.result).filter((r): r is ResultInfo => !!r);
  }, [item.display]);
  return (
    <div className="rounded-lg border border-line text-[12px]">
      <button className="flex w-full items-center gap-1.5 px-2 py-1.5 text-left" onClick={() => setOpen(!open)} aria-expanded={open}>
        {item.done ? <Check size={12} className="shrink-0 text-success" /> : <Loader2 size={12} className="shrink-0 animate-spin text-accent" />}
        <span className="shrink-0 font-medium">{TOOL_LABELS[item.tool] ?? item.tool}</span>
        <span className="min-w-0 flex-1 truncate font-mono text-[11px] text-muted">{sqlPreview(subject, 80)}</span>
        {open ? <ChevronDown size={12} /> : <ChevronRight size={12} />}
      </button>
      {results[0] && <MiniGrid info={results[0]} />}
      {open && (
        <div className="space-y-1.5 border-t border-line p-2">
          {arg("sql") && <pre className="overflow-x-auto whitespace-pre-wrap wrap-anywhere font-mono text-[11.5px] select-text">{arg("sql")}</pre>}
          {item.content && (
            <pre className="max-h-48 overflow-auto whitespace-pre-wrap font-mono text-[11px] text-muted select-text">{item.content}</pre>
          )}
        </div>
      )}
    </div>
  );
}

function MiniGrid({ info }: { info: ResultInfo }) {
  const [view, setView] = useState(emptyView);
  return (
    <div className="border-t border-line" style={{ height: Math.min(240, 36 + Math.max(1, info.total_rows) * 30) }}>
      <ResultGrid
        info={info}
        view={view}
        onViewChange={setView}
        onViewRows={() => {}}
        onHeaderMenu={() => {}}
        findMatches={[]}
        findCurrent={0}
        dialect={undefined}
      />
    </div>
  );
}

function ApprovalCard({
  item,
  onRespond,
}: {
  item: Extract<ChatItem, { kind: "approval" }>;
  onRespond: (id: string, approved: boolean, sql?: string) => void;
}) {
  const initialSql = typeof item.detail.sql === "string" ? item.detail.sql : undefined;
  // Kept on the item, not here: it survives leaving the chat view, and an
  // automatic approval sends it too.
  const setApprovalSql = useAi((s) => s.setApprovalSql);
  const sql = item.editedSql ?? initialSql ?? "";
  const pending = item.state === "pending";
  // Where it runs: named on the card (the picker beside the chat follows the tab in front).
  const connName = typeof item.detail.connection === "string" ? item.detail.connection : undefined;
  // By id (names aren't unique: another connection of the same name could show the wrong badge).
  const connId = typeof item.detail.connection_id === "string" ? item.detail.connection_id : undefined;
  const conn = useStore((s) => (connId ? s.connections.find((c) => c.id === connId) : connName ? s.connections.find((c) => c.name === connName) : undefined));
  const kind = typeof item.detail.kind === "string" ? item.detail.kind : undefined;
  const lines = sql.split("\n").length;
  // A query over several connections: each part on its connection (shown by
  // name, environment and SQL), the query around them in DuckDB.
  const parts = item.detail.combined === true && Array.isArray(item.detail.parts) ? (item.detail.parts as ApprovalPart[]) : null;
  return (
    <div className={`rounded-lg border p-2 text-[12.5px] ${pending ? "border-warning/50 bg-warning/5" : "border-line"}`}>
      <div className="mb-1 flex items-center gap-1.5 font-medium">
        <ShieldAlert size={13} className="text-warning" />
        {item.tool === "run_query" ? "Run this query?" : item.tool === "create_job" ? "Create this job?" : item.tool === "update_job" ? "Change this job?" : item.tool === "run_job" ? "Run this job?" : item.tool === "index_tables" ? "Index these tables?" : `Allow ${item.tool}?`}
        {!pending && (
          <span className={`ml-auto text-[11px] ${item.state === "approved" ? "text-success" : "text-muted"}`}>
            {item.state === "approved" ? (item.auto ? "Auto-approved" : "Approved") : item.state === "expired" ? "No longer waiting (stopped or timed out)" : "Declined"}
          </span>
        )}
      </div>
      {(connName || kind) && (
        <div className="mb-1 flex flex-wrap items-center gap-1 text-[11px]">
          {connName && <span className="rounded border border-line px-1 py-px">on “{connName}”</span>}
          {conn?.env === "prod" && <span className="rounded border border-danger/60 bg-danger/10 px-1 py-px font-medium text-danger">PRODUCTION</span>}
          {conn?.config.read_only && <span className="rounded border border-line px-1 py-px text-muted">read-only</span>}
          {item.detail.only_user === true && <span className="rounded border border-warning/60 px-1 py-px text-warning">only you can approve this</span>}
          {kind && kind !== "read" && <span className="rounded border border-warning/60 bg-warning/10 px-1 py-px text-warning">{kind === "dml" ? "changes data" : kind === "ddl" ? "changes the schema" : `not a plain read (${kind})`}</span>}
        </div>
      )}
      <div className="mb-1.5 text-[11.5px] text-muted">{item.summary}</div>
      {parts && (
        <div className="mb-1.5 space-y-1" role="list" aria-label="Parts">
          {parts.map((p) => (
            <div key={p.name} role="listitem" className="rounded border border-line px-1.5 py-1">
              <div className="flex flex-wrap items-center gap-1 text-[11px]">
                <span className="font-mono font-medium">{p.name}</span>
                <span>on “{p.connection}”</span>
                {p.env === "prod" && <span className="rounded border border-danger/60 bg-danger/10 px-1 py-px font-medium text-danger">PRODUCTION</span>}
                {p.env === "staging" && <span className="rounded border border-line px-1 py-px text-muted">staging</span>}
              </div>
              <pre className="mt-0.5 whitespace-pre-wrap wrap-anywhere font-mono text-[11px] text-muted select-text">{p.sql}</pre>
            </div>
          ))}
          <div className="text-[11px] text-muted">Each part is read whole on its connection; the query around them runs in DuckDB. Auto-approve doesn't answer this.</div>
        </div>
      )}
      {initialSql !== undefined &&
        (pending ? (
          <>
            <textarea
              className="field font-mono text-[11.5px]"
              // The whole statement in view (up to 24 lines), not a four-line window onto it.
              rows={Math.min(Math.max(lines, 3), 24)}
              value={sql}
              aria-label="SQL to run (editable)"
              spellCheck={false}
              onChange={(e) => setApprovalSql(item.id, e.target.value)}
            />
            {lines > 24 && <div className="mt-0.5 text-[11px] text-warning">{lines} lines: scroll the box to read all of it before allowing.</div>}
          </>
        ) : (
          <pre className="whitespace-pre-wrap wrap-anywhere font-mono text-[11.5px] select-text">{sql}</pre>
        ))}
      {initialSql === undefined && typeof item.detail.preview === "string" && (
        <pre className="max-h-64 overflow-auto whitespace-pre-wrap rounded border border-line bg-panel-2 p-1.5 font-mono text-[11px] select-text">{item.detail.preview}</pre>
      )}
      {initialSql === undefined && typeof item.detail.preview !== "string" && (
        <pre className="max-h-32 overflow-auto whitespace-pre-wrap font-mono text-[11px] text-muted">{JSON.stringify(item.detail, null, 2)}</pre>
      )}
      {pending && (
        <div className="mt-2 flex justify-end gap-1.5">
          <button className="btn-ghost py-1" onClick={() => onRespond(item.id, false)} disabled={item.sending}>
            Deny
          </button>
          <button className="btn-primary py-1" onClick={() => onRespond(item.id, true, initialSql !== undefined ? sql : undefined)} disabled={item.sending}>
            <Play size={12} /> {item.sending ? "Sending…" : item.tool === "run_query" ? "Run" : "Allow"}
          </button>
        </div>
      )}
    </div>
  );
}

function EditCard({ item, onRespond }: { item: Extract<ChatItem, { kind: "edit" }>; onRespond: (id: string, ok: boolean) => void }) {
  const diff = useMemo(() => lineDiff(item.before, item.proposal.sql), [item.before, item.proposal.sql]);
  // A rewrite of SQL in a query tab whose database has plans (or a cost estimate): compare them.
  const kind = useStore((s) => s.connections.find((c) => c.id === s.tabs.find((t) => t.id === item.targetKey)?.connection_id)?.config.kind);
  const comparable = !!item.targetKey && !!item.before.trim() && item.proposal.mode !== "insert_at_cursor" && item.before.trim() !== item.proposal.sql.trim() && canComparePlans(kind);
  const pending = item.state === "pending";
  const target =
    item.proposal.mode === "new_tab" || !item.targetKey
      ? "a new tab"
      : item.proposal.mode === "replace_all"
        ? "the whole editor"
        : item.proposal.mode === "insert_at_cursor"
          ? "the cursor position"
          : "the selection";
  return (
    <div className={`overflow-hidden rounded-lg border text-[12px] ${pending ? "border-accent/60" : "border-line"}`}>
      <div className="flex items-center gap-1.5 px-2 py-1.5 font-medium">
        <FileCode2 size={13} className="text-accent" />
        {item.proposal.title || "Proposed SQL"}
        <span className="text-[11px] font-normal text-muted">→ {target}</span>
        {!pending && (
          <span className={`ml-auto text-[11px] ${item.state === "accepted" ? "text-success" : "text-muted"}`}>
            {item.state === "accepted" ? (item.auto ? "Auto-applied" : "Applied") : item.state === "expired" ? "No longer waiting" : "Rejected"}
          </span>
        )}
      </div>
      <div className="max-h-72 overflow-auto border-t border-line font-mono text-[11.5px] leading-snug select-text">
        {(item.before && item.proposal.mode !== "insert_at_cursor" ? diff : diff.filter((d) => d.op !== "del")).map((d, i) => (
          <div
            key={i}
            className={`whitespace-pre-wrap px-2 ${d.op === "add" ? "bg-success/12" : d.op === "del" ? "bg-danger/12 text-muted line-through" : ""}`}
          >
            <span className="mr-1.5 inline-block w-2 select-none text-muted">{d.op === "add" ? "+" : d.op === "del" ? "−" : " "}</span>
            {d.text || " "}
          </div>
        ))}
      </div>
      {(pending || comparable) && (
        <div className="flex justify-end gap-1.5 border-t border-line p-1.5">
          {comparable && (
            <button
              className={`btn-ghost py-1 ${pending ? "mr-auto" : ""}`}
              title="Query plans (and on BigQuery, Snowflake and Databricks the bytes scanned) of the original and the rewrite, side by side. Nothing runs unless you choose Analyze"
              onClick={() => item.targetKey && void openPlanCompare(item.targetKey, item.before, item.proposal.sql)}
            >
              <GitFork size={12} className="rotate-90" /> Compare plans
            </button>
          )}
          {pending && (
            <>
              <button className="btn-ghost py-1" onClick={() => onRespond(item.id, false)} disabled={item.sending}>
                Reject
              </button>
              <button className="btn-primary py-1" onClick={() => onRespond(item.id, true)} disabled={item.sending}>
                <Check size={12} /> Accept
              </button>
            </>
          )}
        </div>
      )}
    </div>
  );
}
