import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { Activity, AlertCircle, MessagesSquare, Ban, CheckCircle2, ChevronDown, ChevronRight, Sparkles, History, Loader2, Play, Plug, Square, SquarePen, SquareTerminal, Table2, Trash2, Workflow } from "lucide-react";
import { api, toError } from "../../lib/api";
import type { HistoryClear, HistoryEntry, Origin, RunningQuery, RunStatus } from "../../lib/types";
import type { SlowPart } from "../../lib/bindings/SlowPart";
import { useJobs } from "../../jobsStore";
import { shownRuns, useRunning } from "../../runningStore";
import { formatCount, formatDuration, relativeTime, sqlPreview } from "../../lib/util";
import { foldHistory, groupRunConnection, groupsToFetch, type HistoryRow } from "../../lib/historyGroups";
import { openOutput } from "../../outputs";
import { useStore } from "../../store";
import { MenuItem, MenuSeparator, Modal, Popover } from "../ui";
import { PanelHeader, SearchBox } from "./primitives";
import { TraceView } from "../results/TraceView";
import type { QueryTrace } from "../../lib/bindings/QueryTrace";
import { ExportTrace } from "../ai/ExportTrace";
import { ConversationTrace } from "../ai/ConversationTrace";

// ------------------------------------------------------------------ history

/** Who ran it, when not the user in a tab: a job step, a terminal, the explorer, the assistant, MCP. */
function OriginBadge({ origin }: { origin: Origin }) {
  if (origin === "job")
    return (
      <span className="flex shrink-0 items-center gap-0.5 rounded bg-hover px-1 text-fg" title="Run by a job step">
        <Workflow size={9} /> Job
      </span>
    );
  if (origin === "cli")
    return (
      <span className="flex shrink-0 items-center gap-0.5 rounded bg-hover px-1 text-fg" title="Run from a terminal with dbr">
        <SquareTerminal size={9} /> Terminal
      </span>
    );
  if (origin === "explorer")
    return (
      <span className="flex shrink-0 items-center gap-0.5 rounded bg-hover px-1 text-fg" title="Sample rows read by a table explorer tab">
        <Table2 size={9} /> Explorer
      </span>
    );
  if (origin === "ai" || origin === "mcp")
    return (
      <span className="flex shrink-0 items-center gap-0.5 rounded bg-accent/10 px-1 text-accent" title={origin === "mcp" ? "Run by an MCP client" : "Run by the AI assistant"}>
        <Sparkles size={9} /> {origin === "mcp" ? "MCP" : "AI"}
      </span>
    );
  return null;
}

/** Where a running query runs, in the user's names (an open tab's title, a job's and its step's…). */
export function runPlaceLabel(r: RunningQuery): string {
  const st = useStore.getState();
  const jobs = useJobs.getState();
  const tabTitle = (id: string) => st.tabs.find((t) => t.id === id)?.title;
  const p = r.place;
  switch (p.kind) {
    case "tab":
      return tabTitle(p.tab) ?? "Closed tab";
    case "notebook": {
      const name = st.notebooks.find((n) => n.id === p.notebook)?.name;
      return name ? `Notebook ${name}` : "Notebook";
    }
    case "dashboard": {
      const name = st.dashboards.find((d) => d.id === p.dashboard)?.name;
      return name ? `Dashboard ${name}` : "Dashboard";
    }
    case "explorer": {
      const t = tabTitle(p.tab);
      return t ? `Explorer: ${t}` : "Table explorer";
    }
    case "assistant":
      return "Assistant";
    case "mcp":
      return "MCP client";
    case "terminal":
      return "Terminal (dbr)";
    case "job_step": {
      const job = jobs.jobs.find((j) => j.id === p.job);
      const step = (jobs.runs[p.job]?.nodes ?? job?.last_run?.nodes ?? []).find((n) => n.node_id === p.node)?.name;
      return [job ? `Job ${job.name}` : "Job", step].filter(Boolean).join(" · ");
    }
    default:
      return "DataBrain";
  }
}

/** Where a running statement is (`RunningQuery.phase`). */
export const RUN_PHASE: Record<string, string> = {
  connecting: "connecting",
  on_server: "on the server",
  downloading: "downloading",
  fetching: "fetching rows",
};

/** History → Running now: every query running in DataBrain (this app, the MCP server, dbr, the job runner), with Stop. */
function RunningNow() {
  const list = useRunning((s) => s.list);
  const stopping = useRunning((s) => s.stopping);
  const connections = useStore((s) => s.connections);
  // Labels read the tabs' titles, notebooks and jobs: shown again when those change.
  useStore((s) => s.tabs.map((t) => t.title).join("\n"));
  useStore((s) => s.notebooks);
  useJobs((s) => s.jobs);
  const [now, setNow] = useState(Date.now());
  useEffect(() => {
    if (!list.length) return;
    // From now: a run that came while nothing ran is timed from its start.
    setNow(Date.now());
    const t = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(t);
  }, [list]);
  const shown = shownRuns(list, now);
  if (!shown.length) return null;
  return (
    <section aria-label="Running now" className="mx-1.5 mb-1.5 max-h-[40vh] shrink-0 overflow-auto rounded-md border border-line bg-panel-2/50 px-1 pb-1">
      <div className="flex items-center gap-1.5 px-1.5 pb-0.5 pt-1.5 text-[10.5px] font-medium uppercase tracking-wide text-muted">
        <Loader2 size={11} className="animate-spin text-accent" /> Running now · {shown.length}
      </div>
      {shown.map((r) => {
        const busy = r.stopping || !!stopping[r.id];
        const conn = connections.find((c) => c.id === r.connection_id)?.name ?? "Results";
        return (
          <div key={r.id} className="rounded-md px-1.5 py-1 hover:bg-hover" title={r.sql}>
            <div className="flex items-start gap-1.5">
              <span className="line-clamp-2 min-w-0 flex-1 break-all font-mono text-[11.5px]">{sqlPreview(r.sql, 140)}</span>
              <button
                type="button"
                className="btn-ghost -my-0.5 shrink-0 px-1.5 py-0.5 text-[11px]"
                disabled={busy}
                aria-label={`Stop the query in ${runPlaceLabel(r)}`}
                onClick={() => void useRunning.getState().stop(r.id)}
              >
                {busy ? <Loader2 size={10} className="animate-spin" /> : <Square size={9} />} {busy ? "Stopping…" : "Stop"}
              </button>
            </div>
            <div className="mt-0.5 flex min-w-0 items-center gap-2 text-[10.5px] text-muted">
              <span className="min-w-0 truncate text-fg/80">{runPlaceLabel(r)}</span>
              <span className="flex min-w-0 shrink items-center gap-1 truncate">
                <Plug size={10} />
                {conn}
              </span>
              <span className="shrink-0 tabular-nums">{formatDuration(Math.max(0, now - r.started_at))}</span>
              {r.phase && !busy && <span className="shrink-0">{RUN_PHASE[r.phase] ?? r.phase}</span>}
              {r.statements > 1 && (
                <span className="shrink-0">
                  statement {r.statement} of {r.statements}
                </span>
              )}
              <OriginBadge origin={r.origin} />
            </div>
          </div>
        );
      })}
    </section>
  );
}

/** Output produced by a history entry: opens it if it is still available. */
function HistoryOutput({ handle }: { handle: string }) {
  const o = useStore((s) => s.outputs.find((x) => x.handle === handle));
  const available = !!o && o.state !== "evicted";
  return (
    <button
      className={`ml-auto shrink-0 rounded border px-1 font-mono text-[10px] ${available ? "border-accent/40 text-accent hover:bg-accent/10" : "border-line text-muted"}`}
      title={available ? `Open output ${handle} (no re-run)` : `Output ${handle} is no longer in memory`}
      disabled={!available}
      onClick={(e) => {
        e.stopPropagation();
        if (o) void openOutput(o);
      }}
    >
      {o?.name ?? handle}
    </button>
  );
}

/**
 * History keeps secrets as `***` (a password in `ALTER USER`, a key passed
 * to a function). Such text is not what ran: running it would set the
 * password to three asterisks.
 */
export function hasHiddenSecret(sql: string): boolean {
  return sql.includes("***");
}

/**
 * Open `sql` in a new tab on `connectionId` and run it (all statements).
 * Text with a hidden secret is only opened, for the secret to be put back.
 */
function runAgain(sql: string, connectionId: string | null) {
  const st = useStore.getState();
  const id = st.newTab({ sql, connection_id: connectionId ?? undefined });
  if (hasHiddenSecret(sql)) {
    st.toast("Not run: history hid a secret in this statement (shown as ***). Put it back, then run.", "info");
    return;
  }
  void st.runTab(id, "all", { doc: sql, selFrom: 0, selTo: 0, cursor: 0 });
}

export function HistoryPanel() {
  const version = useStore((s) => s.historyVersion);
  const newTab = useStore((s) => s.newTab);
  const toast = useStore((s) => s.toast);
  const connections = useStore((s) => s.connections);
  const [search, setSearch] = useState("");
  // Filters: one connection, how the run ended. Remembered for the session.
  const [connFilter, setConnFilter] = useState("");
  const [statusFilter, setStatusFilter] = useState<RunStatus | "">("");
  // Origin, the part that took longest (traced runs), slower than N s.
  const [originFilter, setOriginFilter] = useState<Origin | "">("");
  const [slowPart, setSlowPart] = useState<SlowPart | "">("");
  const [slowerThan, setSlowerThan] = useState("");
  const filtered = !!(connFilter || statusFilter || originFilter || slowPart || slowerThan);
  // `runOn`: where "Run again" opens it (a combined statement's: a tab on one of its parts' connections).
  const [menu, setMenu] = useState<{ x: number; y: number; entry: HistoryEntry; runOn: string | null } | null>(null);
  const [items, setItems] = useState<HistoryEntry[]>([]);
  // Every entry of the combined statements on the page (their join and parts), by group.
  const [members, setMembers] = useState<Record<string, HistoryEntry[]>>({});
  const [openGroups, setOpenGroups] = useState<Record<string, boolean>>({});
  const [traced, setTraced] = useState<{ entry: HistoryEntry; trace: QueryTrace } | null>(null);
  const showTrace = (entry: HistoryEntry) =>
    void api
      .historyTrace(entry.id)
      .then((trace) =>
        trace
          ? setTraced({ entry, trace })
          : toast("No trace for this run: it ran with traces off (Settings → Queries) or before DataBrain kept them", "info"),
      )
      .catch((e) => toast(toError(e).message, "error"));
  // "Open in the conversation trace" of an assistant's or MCP client's entry.
  const [aiTrace, setAiTrace] = useState<{ sessionId?: string; traceId?: string } | null>(null);
  const openAiTrace = (entry: HistoryEntry) =>
    void api
      .historyAiTrace(entry.id)
      .then((t) =>
        t
          ? setAiTrace(t.session_id ? { sessionId: t.session_id } : { traceId: t.id })
          : toast(
              "No conversation trace for this query: it ran with traces off, its trace was deleted, or its call is no longer kept on its own (a busy MCP client's older calls are folded into a summary)",
              "info",
            ),
      )
      .catch((e) => toast(toError(e).message, "error"));
  const [loading, setLoading] = useState(false);
  // AI queries (assistant, MCP) are hidden unless asked for; remembered.
  const [showAi, setShowAi] = useState(() => localStorage.getItem("db.history.showAi") === "1");
  const toggleAi = () =>
    setShowAi((v) => {
      localStorage.setItem("db.history.showAi", v ? "0" : "1");
      return !v;
    });

  // 50 at a time; scrolling near the end loads the next 50.
  const [more, setMore] = useState(true);
  const [clearing, setClearing] = useState(false);
  const busy = useRef(false);
  const query = useCallback(
    (before: number | null) =>
      api.listHistory({
        search: search || null,
        limit: HISTORY_PAGE,
        before,
        // An assistant or MCP origin asked for shows them, whatever the AI toggle says.
        exclude_ai: !showAi && originFilter !== "ai" && originFilter !== "mcp",
        connection_id: connFilter || null,
        status: statusFilter || undefined,
        origin: originFilter || undefined,
        took_longest: slowPart || undefined,
        slower_than_ms: slowerThan ? Number(slowerThan) * 1000 : undefined,
      }),
    [search, showAi, connFilter, statusFilter, originFilter, slowPart, slowerThan],
  );

  /** Counts the searches: an answer for an older one (typed over since) is dropped. */
  const seq = useRef(0);
  const load = useCallback(async () => {
    const my = ++seq.current;
    setLoading(true);
    busy.current = true;
    try {
      const page = await query(null);
      if (my !== seq.current) return;
      setMembers({});
      setItems(page);
      setMore(page.length === HISTORY_PAGE);
    } catch (e) {
      if (my === seq.current) toast(toError(e).message, "error");
    } finally {
      if (my === seq.current) {
        busy.current = false;
        setLoading(false);
      }
    }
  }, [query, toast]);

  const loadMore = useCallback(async () => {
    if (busy.current || !more || items.length === 0) return;
    // More of this search only: a new search meanwhile drops the page.
    const my = seq.current;
    busy.current = true;
    setLoading(true);
    try {
      const page = await query(items[items.length - 1].id);
      if (my !== seq.current) return;
      setItems((cur) => [...cur, ...page.filter((p) => !cur.some((c) => c.id === p.id))]);
      setMore(page.length === HISTORY_PAGE);
    } catch (e) {
      if (my === seq.current) toast(toError(e).message, "error");
    } finally {
      if (my === seq.current) {
        busy.current = false;
        setLoading(false);
      }
    }
  }, [items, more, query, toast]);

  useEffect(() => {
    const t = setTimeout(() => void load(), 150);
    return () => clearTimeout(t);
  }, [load, version]);

  // A page with only some of a combined statement's entries: the rest are fetched.
  useEffect(() => {
    const want = groupsToFetch(items, members);
    if (!want.length) return;
    let live = true;
    Promise.all(Array.from({ length: Math.ceil(want.length / 100) }, (_, i) => api.historyGroups(want.slice(i * 100, i * 100 + 100))))
      .then((pages) => pages.flat())
      .then((got) => {
        if (!live) return;
        setMembers((cur) => {
          const next = { ...cur };
          for (const g of want) next[g] = got.filter((h) => h.group_id === g);
          return next;
        });
      })
      .catch(() => {
        // Shown as the page has them.
        if (live) setMembers((cur) => ({ ...cur, ...Object.fromEntries(want.map((g) => [g, cur[g] ?? []])) }));
      });
    return () => {
      live = false;
    };
  }, [items, members]);

  const exists = (id: string) => connections.some((c) => c.id === id);
  const rows = foldHistory(items, members);
  /** Where a row opens and runs again: an entry's connection, a combined statement's first part's. */
  const runOn = (r: HistoryRow) => (r.parts.length ? groupRunConnection(r, exists) : r.entry.connection_id);
  const open = (sql: string, connectionId: string | null) => newTab({ sql, connection_id: connectionId ?? undefined });
  const remove = (r: HistoryRow) => {
    // A combined statement goes with its parts (all of them, also those not fetched).
    const g = r.parts.length || r.entry.group_join ? r.entry.group_id : null;
    void (g ? api.deleteHistoryGroup(g) : api.deleteHistoryEntry(r.entry.id))
      .then(() => {
        setItems((cur) => cur.filter((x) => (g ? x.group_id !== g : x.id !== r.entry.id)));
        if (g) setMembers((cur) => ({ ...cur, [g]: [] }));
        void useStore.getState().refreshOutputs();
      })
      .catch((err) => toast(toError(err).message, "error"));
  };

  return (
    <>
      <PanelHeader title="History">
        {loading && <Loader2 size={13} className="mr-1 animate-spin text-muted" />}
        <button
          className={`icon-btn ${showAi ? "text-accent" : ""}`}
          title={showAi ? "Showing queries run by the AI assistant: click to hide them" : "Show queries run by the AI assistant"}
          aria-label="Include AI queries"
          aria-pressed={showAi}
          onClick={toggleAi}
        >
          <Sparkles size={14} />
        </button>
        <button className="icon-btn" title="Clear history…" aria-label="Clear history" onClick={() => setClearing(true)}>
          <Trash2 size={14} />
        </button>
      </PanelHeader>
      <SearchBox value={search} onChange={setSearch} placeholder="Search SQL, errors, connections" />
      <div className="flex gap-1 px-2 pb-1.5">
        <select className="field h-7 min-w-0 flex-1 py-0 text-[11.5px]" aria-label="Connection" value={connFilter} onChange={(e) => setConnFilter(e.target.value)}>
          <option value="">All connections</option>
          {connections.map((c) => (
            <option key={c.id} value={c.id}>
              {c.name}
            </option>
          ))}
        </select>
        <select className="field h-7 w-[92px] py-0 text-[11.5px]" aria-label="Status" value={statusFilter} onChange={(e) => setStatusFilter(e.target.value as RunStatus | "")}>
          <option value="">Any status</option>
          <option value="success">Succeeded</option>
          <option value="error">Failed</option>
          <option value="cancelled">Stopped</option>
        </select>
      </div>
      <div className="flex gap-1 px-2 pb-1.5">
        <select className="field h-7 min-w-0 flex-1 py-0 text-[11.5px]" aria-label="Run from" value={originFilter} onChange={(e) => setOriginFilter(e.target.value as Origin | "")}>
          <option value="">Run from anywhere</option>
          <option value="user">You (editor)</option>
          <option value="ai">AI assistant</option>
          <option value="mcp">MCP client</option>
          <option value="job">Job</option>
          <option value="explorer">Explorer</option>
          <option value="cli">Terminal</option>
        </select>
        <select
          className="field h-7 min-w-0 flex-1 py-0 text-[11.5px]"
          aria-label="Took longest"
          title="The part of the run that took longest (runs traced with traces on)"
          value={slowPart}
          onChange={(e) => setSlowPart(e.target.value as SlowPart | "")}
        >
          <option value="">Any part</option>
          <option value="session">Slowest: session</option>
          <option value="server">Slowest: server</option>
          <option value="download">Slowest: download</option>
        </select>
        <select className="field h-7 w-[78px] py-0 text-[11.5px]" aria-label="Slower than" value={slowerThan} onChange={(e) => setSlowerThan(e.target.value)}>
          <option value="">Any time</option>
          <option value="1">&gt; 1 s</option>
          <option value="5">&gt; 5 s</option>
          <option value="10">&gt; 10 s</option>
          <option value="30">&gt; 30 s</option>
          <option value="60">&gt; 1 min</option>
          <option value="600">&gt; 10 min</option>
        </select>
      </div>
      {menu && (
        <Popover x={menu.x} y={menu.y} onClose={() => setMenu(null)} className="max-h-[60vh] overflow-auto">
          <MenuItem
            icon={<SquarePen size={13} />}
            label="Open in a new tab"
            onClick={() => {
              setMenu(null);
              open(menu.entry.sql, menu.runOn);
            }}
          />
          <MenuItem
            icon={<Play size={13} />}
            label="Run again"
            disabled={!menu.runOn || !exists(menu.runOn)}
            onClick={() => {
              setMenu(null);
              runAgain(menu.entry.sql, menu.runOn);
            }}
          />
          <MenuItem
            icon={<Activity size={13} />}
            label="Trace"
            onClick={() => {
              setMenu(null);
              showTrace(menu.entry);
            }}
          />
          {(menu.entry.origin === "ai" || menu.entry.origin === "mcp") && (
            <MenuItem
              icon={<MessagesSquare size={13} />}
              label="Open in the conversation trace"
              onClick={() => {
                setMenu(null);
                openAiTrace(menu.entry);
              }}
            />
          )}
          <MenuSeparator />
          <div className="px-2 pb-0.5 pt-1 text-[11px] text-muted">Run on another connection</div>
          {connections
            .filter((c) => c.id !== menu.runOn)
            .map((c) => (
              <MenuItem
                key={c.id}
                icon={<Plug size={12} />}
                label={c.name}
                onClick={() => {
                  setMenu(null);
                  runAgain(menu.entry.sql, c.id);
                }}
              />
            ))}
        </Popover>
      )}
      {traced && (
        <Modal title="Trace" onClose={() => setTraced(null)} width={560} footer={<ExportTrace of={{ kind: "run", history_id: traced.entry.id }} />}>
          <div className="mb-2 truncate font-mono text-[11.5px] text-muted">{sqlPreview(traced.entry.sql, 160)}</div>
          <TraceView
            trace={traced.trace}
            durationMs={traced.entry.duration_ms}
            details={
              traced.entry.connection_id && !traced.entry.group_join
                ? { connectionId: traced.entry.connection_id, sql: traced.entry.sql, startedAt: traced.entry.started_at, durationMs: traced.entry.duration_ms }
                : undefined
            }
          />
        </Modal>
      )}
      {aiTrace && <ConversationTrace {...aiTrace} onClose={() => setAiTrace(null)} />}
      {clearing && (
        <ClearHistoryDialog
          onClose={() => setClearing(false)}
          onDone={(n) => {
            setClearing(false);
            toast(n === 0 ? "Nothing to delete" : `Deleted ${n.toLocaleString()} history entr${n === 1 ? "y" : "ies"} and their results`, "success");
            void load();
            void useStore.getState().refreshOutputs();
          }}
        />
      )}
      <RunningNow />
      <div
        className="min-h-0 flex-1 overflow-auto px-1.5 pb-3"
        onScroll={(e) => {
          const el = e.currentTarget;
          if (el.scrollHeight - el.scrollTop - el.clientHeight < 200) void loadMore();
        }}
      >
        {items.length === 0 && !loading && (
          <div className="px-3 py-8 text-center text-[12.5px] text-muted">
            <History size={26} className="mx-auto mb-3 opacity-50" />
            {search || filtered ? "No matches" : "Queries you run appear here."}
            {!showAi && originFilter !== "ai" && originFilter !== "mcp" && (
              <div className="mt-1 text-[11px]">
                AI queries are hidden ·{" "}
                <button className="text-accent underline" onClick={toggleAi}>
                  show them
                </button>
              </div>
            )}
          </div>
        )}
        {rows.map((r) => {
          const h = r.entry;
          const on = runOn(r);
          const g = h.group_id;
          const shown = !!g && !!openGroups[g];
          return (
            <div key={g && r.entry.group_join ? g : h.id} className="mb-0.5">
              <div
                role="button"
                tabIndex={0}
                title={h.error ?? h.sql}
                onClick={() => open(h.sql, on)}
                onKeyDown={(e) => e.key === "Enter" && open(h.sql, on)}
                onContextMenu={(e) => {
                  e.preventDefault();
                  setMenu({ x: e.clientX, y: e.clientY, entry: h, runOn: on });
                }}
                className="group cursor-pointer rounded-md px-2 py-1.5 hover:bg-hover"
              >
                <div className="flex items-start gap-1.5">
                  <StatusIcon status={h.status} />
                  <span className="line-clamp-2 min-w-0 flex-1 break-all font-mono text-[11.5px]">{sqlPreview(h.sql, 140)}</span>
                  {on && exists(on) && (
                    <button
                      type="button"
                      className="icon-btn -my-0.5 h-5 w-5 shrink-0 opacity-0 hover:text-accent focus:opacity-100 group-hover:opacity-100"
                      aria-label="Run again"
                      title="Run again in a new tab (right-click: run on another connection)"
                      onClick={(e) => {
                        e.stopPropagation();
                        runAgain(h.sql, on);
                      }}
                      onKeyDown={(e) => e.stopPropagation()}
                    >
                      <Play size={11} />
                    </button>
                  )}
                  <button
                    type="button"
                    className="icon-btn -my-0.5 h-5 w-5 shrink-0 opacity-0 hover:text-danger focus:opacity-100 group-hover:opacity-100"
                    aria-label="Delete this query from history"
                    title={r.parts.length ? "Delete from history, with its parts (and their results)" : "Delete from history (and its result)"}
                    onClick={(e) => {
                      e.stopPropagation();
                      remove(r);
                    }}
                    onKeyDown={(e) => e.stopPropagation()}
                  >
                    <Trash2 size={11} />
                  </button>
                </div>
                <div className="mt-1 flex items-center gap-2 pl-[18px] text-[10.5px] text-muted">
                  <span>{relativeTime(h.started_at)}</span>
                  <span>{formatDuration(h.duration_ms)}</span>
                  {h.rows !== null && <span>{formatCount(h.rows)} rows</span>}
                  {r.parts.length > 0 ? (
                    <button
                      type="button"
                      className="flex shrink-0 items-center gap-0.5 rounded px-0.5 hover:bg-panel-2 hover:text-fg"
                      aria-expanded={shown}
                      aria-label={`${r.parts.length} part${r.parts.length === 1 ? "" : "s"}`}
                      title="The parts it read, each on its connection"
                      onClick={(e) => {
                        e.stopPropagation();
                        setOpenGroups((cur) => ({ ...cur, [g as string]: !cur[g as string] }));
                      }}
                      onKeyDown={(e) => e.stopPropagation()}
                    >
                      {shown ? <ChevronDown size={10} /> : <ChevronRight size={10} />}
                      {r.parts.length} part{r.parts.length === 1 ? "" : "s"}
                    </button>
                  ) : (
                    h.connection_name && (
                      <span className="flex min-w-0 items-center gap-1 truncate">
                        <Plug size={10} />
                        {h.connection_name}
                      </span>
                    )
                  )}
                  <OriginBadge origin={h.origin} />
                  {h.output_handle && <HistoryOutput handle={h.output_handle} />}
                </div>
              </div>
              {shown && (
                <div role="group" aria-label="Parts" className="ml-[18px] border-l border-line pl-1.5">
                  {r.parts.map((p) => (
                    <div
                      key={p.id}
                      role="button"
                      tabIndex={0}
                      title={p.error ?? p.sql}
                      onClick={() => open(p.sql, p.connection_id)}
                      onKeyDown={(e) => e.key === "Enter" && open(p.sql, p.connection_id)}
                      onContextMenu={(e) => {
                        e.preventDefault();
                        setMenu({ x: e.clientX, y: e.clientY, entry: p, runOn: p.connection_id });
                      }}
                      className="cursor-pointer rounded-md px-1.5 py-1 hover:bg-hover"
                    >
                      <div className="flex items-start gap-1.5">
                        <StatusIcon status={p.status} />
                        <span className="line-clamp-2 min-w-0 flex-1 break-all font-mono text-[11px]">{sqlPreview(p.sql, 120)}</span>
                      </div>
                      <div className="mt-0.5 flex items-center gap-2 pl-[18px] text-[10.5px] text-muted">
                        <span>{formatDuration(p.duration_ms)}</span>
                        {p.rows !== null && <span>{formatCount(p.rows)} rows</span>}
                        {p.connection_name && (
                          <span className="flex min-w-0 items-center gap-1 truncate">
                            <Plug size={10} />
                            {p.connection_name}
                          </span>
                        )}
                      </div>
                    </div>
                  ))}
                </div>
              )}
            </div>
          );
        })}
        {items.length > 0 && (
          <div className="py-2 text-center text-[11px] text-muted">
            {more ? (loading ? "Loading…" : <button className="text-accent hover:underline" onClick={() => void loadMore()}>Show more</button>) : `${items.length.toLocaleString()} entries`}
          </div>
        )}
      </div>
    </>
  );
}

const HISTORY_PAGE = 50;

function StatusIcon({ status }: { status: RunStatus }) {
  if (status === "success") return <CheckCircle2 size={12} className="mt-0.5 shrink-0 text-success" />;
  if (status === "error") return <AlertCircle size={12} className="mt-0.5 shrink-0 text-danger" />;
  return <Ban size={12} className="mt-0.5 shrink-0 text-muted" />;
}

/** Clear history: AI queries (default), entries older than N days, or all.
 *  The results those entries produced are dropped too. */
function ClearHistoryDialog({ onClose, onDone }: { onClose: () => void; onDone: (deleted: number) => void }) {
  const [kind, setKind] = useState<"ai" | "older_than_days" | "all">("ai");
  const [days, setDays] = useState("7");
  const [forget, setForget] = useState(false);
  const [busy, setBusy] = useState(false);
  const toast = useStore((s) => s.toast);
  const n = Number(days);
  const daysOk = Number.isInteger(n) && n >= 1 && n <= 3650;
  const go = async () => {
    setBusy(true);
    try {
      const what: HistoryClear = kind === "older_than_days" ? { kind, days: n } : { kind };
      onDone(await api.clearHistory(what, forget));
    } catch (e) {
      toast(toError(e).message, "error");
      setBusy(false);
    }
  };
  const opt = (k: typeof kind, label: string, hint: string, extra?: ReactNode) => (
    <label className={`flex cursor-pointer gap-2 rounded-md border px-2.5 py-2 ${kind === k ? "border-accent bg-accent/5" : "border-line"}`}>
      <input type="radio" name="clear-history" className="mt-0.5" checked={kind === k} onChange={() => setKind(k)} />
      <span className="min-w-0 flex-1">
        <span className="block text-[12.5px]">{label}</span>
        <span className="block text-[11px] text-muted">{hint}</span>
        {extra}
      </span>
    </label>
  );
  return (
    <Modal
      title="Clear query history"
      onClose={onClose}
      width={420}
      footer={
        <>
          <button className="btn-ghost" onClick={onClose}>
            Cancel
          </button>
          <button className={kind === "all" ? "btn-danger" : "btn-primary"} disabled={busy || (kind === "older_than_days" && !daysOk)} onClick={() => void go()}>
            {busy ? <Loader2 size={13} className="animate-spin" /> : <Trash2 size={13} />} Delete
          </button>
        </>
      }
    >
      <div className="space-y-2" role="radiogroup" aria-label="What to delete">
        {opt("ai", "Queries run by the AI assistant", "From the AI panel and MCP clients; yours and jobs' stay.")}
        {opt(
          "older_than_days",
          "Keep only recent queries",
          "Delete everything older than:",
          <span className="mt-1 flex items-center gap-1.5 text-[12px]">
            <input
              className={`field h-7 w-20 py-0 ${daysOk ? "" : "border-danger"}`}
              inputMode="numeric"
              aria-label="Days to keep"
              value={days}
              onFocus={() => setKind("older_than_days")}
              onChange={(e) => setDays(e.target.value)}
            />
            days
          </span>,
        )}
        {opt("all", "All queries", "Every history entry.")}
        <p className="pt-1 text-[11px] text-muted">The results these queries produced are deleted too, except pinned outputs and results still shown in a tab.</p>
        <label className="flex cursor-pointer items-start gap-2 pt-1 text-[12px]">
          <input type="checkbox" className="mt-0.5" checked={forget} onChange={(e) => setForget(e.target.checked)} />
          <span>
            Also forget what the AI learned from history
            <span className="block text-[11px] text-muted">Learned joins and table usage on every connection. Otherwise they stay, without the deleted queries as examples.</span>
          </span>
        </label>
      </div>
    </Modal>
  );
}
