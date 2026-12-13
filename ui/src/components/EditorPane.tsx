import { looksCombined } from "../lib/cost";
import { lazy, memo, Suspense, useEffect, useRef, useState } from "react";
import { ChevronsDownUp, FileCode2, FileText, Gauge, GitCompare, GitFork, LayoutDashboard, Network, Share2, Table2, Lightbulb, Loader2, MoreHorizontal, Play, PlayCircle, Plus, Save, Sparkles, Square, X, Workflow } from "lucide-react";
import { isQueryTab, useActiveTab, useStore, type Tab } from "../store";
import { editorBridge } from "../editorBridge";
import { SqlEditor } from "./SqlEditor";
import { ResultsPanel } from "./ResultsPanel";
import { ConnDot, EnvBadge, MenuItem, Popover } from "./ui";
import { NotebookView } from "./Notebook";
import { OutputTab } from "./OutputTab";
import { ParamBar } from "./ParamBar";
import { TabErrorBoundary } from "./TabErrorBoundary";
import { openLineage } from "./openTabs";
import { PlanTab, openPlan } from "./PlanTab";
import { PlanCompareTab } from "./PlanCompareTab";
import { DashboardTab } from "./DashboardTab";
import { useAi } from "../aiStore";
import { AUTO_COST_KINDS, estimateCost } from "../costPreview";
import { traitsOf } from "../lib/sourceTraits";
import type { ConnectionView } from "../lib/types";
import { kbd } from "../lib/platform";
import { useLabelsFit } from "../lib/hooks";

const ROW_LIMITS = [100, 500, 1000, 5000, 10000, 50000, 100000, 0];

/** The query toolbar's steps when it doesn't fit: labels drop, then the right-hand buttons go into More. */
const TOOLBAR_STAGES = ["compact", "overflow"] as const;

/** Databases whose open transactions the app can tell (manual commit works there). */
const TX_KINDS = new Set(["postgres", "mysql", "mssql", "sqlite", "duckdb", "snowflake"]);

/**
 * Auto/manual commit toggle and, while the tab's session has a transaction
 * open (`txOpen`, read by the toolbar so that it measures its fit again when
 * the badge comes or goes), a badge with Commit and Rollback.
 */
function TxControls({ tab, conn, running, txOpen }: { tab: Tab; conn?: ConnectionView; running: boolean; txOpen: boolean }) {
  const endTransaction = useStore((s) => s.endTransaction);
  const setAutoCommit = useStore((s) => s.setAutoCommit);
  const manual = tab.auto_commit === false;
  const supported = !!conn && TX_KINDS.has(conn.config.kind) && !conn.config.read_only;
  return (
    <>
      {(supported || manual) && (
        <button
          className={`btn-ghost shrink-0 border py-0.5 text-[11.5px] ${manual ? "border-warning/60 text-warning" : "border-line text-muted"}`}
          aria-pressed={manual}
          aria-label={manual ? "Manual commit" : "Auto-commit"}
          title={
            manual
              ? "Manual commit: changes stay in a transaction until you Commit or Roll back. Click for auto-commit."
              : "Auto-commit: each statement is saved at once. Click for manual commit (changes wait for Commit)."
          }
          onClick={() => setAutoCommit(tab.id, manual)}
        >
          {manual ? (
            <>
              <span className="group-data-compact:hidden">Manual commit</span>
              <span className="hidden group-data-compact:inline">Manual</span>
            </>
          ) : (
            <>
              <span className="group-data-compact:hidden">Auto-commit</span>
              <span className="hidden group-data-compact:inline">Auto</span>
            </>
          )}
        </button>
      )}
      {txOpen && (
        <span className="flex shrink-0 items-center gap-1 rounded-md bg-warning/15 py-0.5 pl-2 pr-0.5 text-[11.5px] text-warning" role="status">
          <span className="group-data-compact:hidden">Transaction open</span>
          <button className="btn-ghost h-5 px-1.5 py-0 text-[11.5px] text-fg" disabled={running} title="COMMIT the open transaction" onClick={() => void endTransaction(tab.id, true)}>
            Commit
          </button>
          <button className="btn-ghost h-5 px-1.5 py-0 text-[11.5px] text-fg" disabled={running} title="ROLLBACK: undo the uncommitted changes" onClick={() => void endTransaction(tab.id, false)}>
            Rollback
          </button>
        </span>
      )}
    </>
  );
}

export function EditorPane() {
  const tabs = useStore((s) => s.tabs);
  const activeId = useStore((s) => s.activeTabId);
  const connections = useStore((s) => s.connections);
  const [split, setSplit] = useState(() => Number(localStorage.getItem("db.split")) || 0.45);
  const [collapsed, setCollapsed] = useState(false);
  const container = useRef<HTMLDivElement>(null);
  const active = tabs.find((t) => t.id === activeId);

  const startDrag = (e: React.MouseEvent) => {
    e.preventDefault();
    const rect = container.current!.getBoundingClientRect();
    const move = (ev: MouseEvent) => {
      const r = Math.min(0.85, Math.max(0.12, (ev.clientY - rect.top) / rect.height));
      setSplit(r);
    };
    const up = () => {
      window.removeEventListener("mousemove", move);
      window.removeEventListener("mouseup", up);
      document.body.style.cursor = "";
      setSplit((r) => {
        localStorage.setItem("db.split", String(r));
        return r;
      });
    };
    document.body.style.cursor = "row-resize";
    window.addEventListener("mousemove", move);
    window.addEventListener("mouseup", up);
  };

  return (
    <div className="flex h-full min-w-0 flex-col bg-panel">
      <TabBar />
      {tabs
        .filter((t): boolean => !isQueryTab(t))
        .map((t) => (
          <TabSlot key={t.id} tab={t} active={t.id === activeId} />
        ))}
      <div className={active && !isQueryTab(active) ? "hidden" : "contents"}>
      <Toolbar />
      {isQueryTab(active) && <ParamBar tabId={active.id} kind={connections.find((c) => c.id === active.connection_id)?.config.kind} />}
      <div ref={container} className="flex min-h-0 flex-1 flex-col">
        <div className="min-h-0" style={{ flex: collapsed ? "1 1 auto" : `0 0 ${split * 100}%` }}>
          {tabs
            .filter(isQueryTab)
            .map((t) => (
              <SqlEditor key={t.id} tabId={t.id} visible={t.id === activeId} />
            ))}
        </div>
        <div
          role="separator"
          aria-orientation="horizontal"
          aria-label="Resize results"
          onMouseDown={startDrag}
          onDoubleClick={() => setCollapsed(!collapsed)}
          className="group relative h-[5px] shrink-0 cursor-row-resize border-t border-line bg-panel-2 hover:bg-accent/30"
        >
          <button
            className="absolute right-2 top-1/2 hidden -translate-y-1/2 rounded bg-panel px-1 text-muted group-hover:block"
            aria-label={collapsed ? "Show results" : "Hide results"}
            onMouseDown={(e) => e.stopPropagation()}
            onClick={() => setCollapsed(!collapsed)}
          >
            <ChevronsDownUp size={11} />
          </button>
        </div>
        {!collapsed && <div className="min-h-0 flex-1 bg-panel">{activeId && isQueryTab(active) && <ResultsPanel tabId={activeId} />}</div>}
      </div>
      </div>
    </div>
  );
}

// Tabs opened now and then are loaded on first use, keeping them out of the
// bundle read at startup.
const DdlTab = lazy(() => import("./DdlTab").then((m) => ({ default: m.DdlTab })));
const TableTab = lazy(() => import("./TableTab").then((m) => ({ default: m.TableTab })));
const JobTab = lazy(() => import("./JobTab").then((m) => ({ default: m.JobTab })));
const LineageTab = lazy(() => import("./LineageTab").then((m) => ({ default: m.LineageTab })));
const CompareTab = lazy(() => import("./CompareTab").then((m) => ({ default: m.CompareTab })));
const OutputCompareTab = lazy(() => import("./OutputCompareTab").then((m) => ({ default: m.OutputCompareTab })));
const ErTab = lazy(() => import("./ErTab").then((m) => ({ default: m.ErTab })));

/**
 * A tab other than a query editor (notebook, output, DDL, job, lineage,
 * dashboard, compare, plan), shown or hidden. Memoized: hidden tabs don't
 * render again when another tab or the tab list changes.
 */
const TabSlot = memo(function TabSlot({ tab: t, active }: { tab: Tab; active: boolean }) {
  const [label, body] = t.notebook_id
    ? ["notebook", <NotebookView tabId={t.id} notebookId={t.notebook_id} visible={active} />]
    : t.output_ref
      ? ["output", <OutputTab tabId={t.id} reference={t.output_ref} visible={active} />]
      : t.ddl
        ? ["DDL view", <DdlTab tabId={t.id} reference={t.ddl} visible={active} />]
        : t.table
          ? ["table", <TableTab tabId={t.id} reference={t.table} visible={active} />]
        : t.job_id
          ? ["job", <JobTab tabId={t.id} jobId={t.job_id} visible={active} />]
          : t.lineage
            ? ["lineage view", <LineageTab tabId={t.id} visible={active} />]
            : t.dashboard_id
              ? ["dashboard", <DashboardTab tabId={t.id} visible={active} />]
              : t.compare
                ? ["schema compare", <CompareTab tabId={t.id} visible={active} />]
                : t.diff
                  ? ["output compare", <OutputCompareTab tabId={t.id} visible={active} />]
                : t.er
                  ? ["ER diagram", <ErTab tabId={t.id} visible={active} />]
                : t.plan?.compare
                  ? ["plan comparison", <PlanCompareTab tabId={t.id} visible={active} />]
                : t.plan
                  ? ["query plan", <PlanTab tabId={t.id} visible={active} />]
                  : [null, null];
  if (!body) return null;
  return (
    <div className={active ? "min-h-0 flex-1" : "hidden"}>
      <TabErrorBoundary label={label!}>
        <Suspense fallback={<div className="flex h-full items-center justify-center text-muted"><Loader2 size={16} className="animate-spin" /></div>}>{body}</Suspense>
      </TabErrorBoundary>
    </div>
  );
});

function TabBar() {
  const tabs = useStore((s) => s.tabs);
  const activeId = useStore((s) => s.activeTabId);
  const runs = useStore((s) => s.runs);
  const connections = useStore((s) => s.connections);
  const setActive = useStore((s) => s.setActiveTab);
  const requestCloseTab = useStore((s) => s.requestCloseTab);
  const newTab = useStore((s) => s.newTab);
  const moveTab = useStore((s) => s.moveTab);
  const updateTab = useStore((s) => s.updateTab);
  const [editing, setEditing] = useState<string | null>(null);
  const drag = useRef<number | null>(null);
  const bar = useRef<HTMLDivElement>(null);

  // Keep the active tab visible: when it changes, and when the bar gets
  // narrower (AI panel opened or resized, sidebar resized, window resized).
  useEffect(() => {
    const el = bar.current;
    if (!el) return;
    const reveal = () => {
      const tab = el.querySelector<HTMLElement>('[role="tab"][aria-selected="true"]');
      if (!tab) return;
      const b = el.getBoundingClientRect();
      const r = tab.getBoundingClientRect();
      if (r.left < b.left) el.scrollLeft -= b.left - r.left + 8;
      else if (r.right > b.right) el.scrollLeft += r.right - b.right + 8;
    };
    reveal();
    const ro = new ResizeObserver(reveal);
    ro.observe(el);
    return () => ro.disconnect();
  }, [activeId, tabs.length]);

  // A mouse wheel scrolls the tabs sideways (trackpads already do).
  useEffect(() => {
    const el = bar.current;
    if (!el) return;
    const onWheel = (e: WheelEvent) => {
      if (Math.abs(e.deltaY) <= Math.abs(e.deltaX) || el.scrollWidth <= el.clientWidth) return;
      e.preventDefault();
      el.scrollLeft += e.deltaY;
    };
    el.addEventListener("wheel", onWheel, { passive: false });
    return () => el.removeEventListener("wheel", onWheel);
  }, []);

  const close = (t: Tab) => requestCloseTab(t.id);

  return (
    <div
      ref={bar}
      className="flex h-10 shrink-0 items-end gap-0.5 overflow-x-auto border-b border-line bg-bg px-1.5"
      role="tablist"
      data-tauri-drag-region
    >
      {tabs.map((t, i) => {
        const conn = connections.find((c) => c.id === t.connection_id);
        const running = runs[t.id]?.running;
        const active = t.id === activeId;
        return (
          <div
            key={t.id}
            role="tab"
            aria-selected={active}
            tabIndex={0}
            draggable={editing !== t.id}
            onDragStart={() => (drag.current = i)}
            onDragOver={(e) => e.preventDefault()}
            onDrop={() => {
              if (drag.current !== null && drag.current !== i) moveTab(drag.current, i);
              drag.current = null;
            }}
            onClick={() => setActive(t.id)}
            onDoubleClick={() => setEditing(t.id)}
            onAuxClick={(e) => e.button === 1 && close(t)}
            onKeyDown={(e) => e.key === "Enter" && setActive(t.id)}
            className={`group flex h-8 min-w-[84px] max-w-[220px] shrink cursor-pointer items-center gap-1.5 rounded-t-lg border border-b-0 px-2.5 text-[12.5px] ${
              active ? "border-line bg-panel text-fg" : "border-transparent text-muted hover:bg-panel/60 hover:text-fg"
            }`}
          >
            {running ? (
              <Loader2 size={11} className="shrink-0 animate-spin text-accent" />
            ) : t.notebook_id ? (
              <FileText size={12} className="shrink-0 text-muted" />
            ) : t.output_ref ? (
              <Table2 size={12} className="shrink-0 text-muted" />
            ) : t.ddl ? (
              <FileCode2 size={12} className="shrink-0 text-muted" />
            ) : t.table ? (
              <Table2 size={12} className="shrink-0 text-accent" />
            ) : t.lineage ? (
              <Network size={12} className="shrink-0 text-muted" />
            ) : t.plan ? (
              <GitFork size={12} className="shrink-0 rotate-90 text-muted" />
            ) : t.compare || t.diff ? (
              <GitCompare size={12} className="shrink-0 text-muted" />
            ) : t.er ? (
              <Share2 size={12} className="shrink-0 text-muted" />
            ) : t.dashboard_id ? (
              <LayoutDashboard size={12} className="shrink-0 text-muted" />
            ) : t.job_id ? (
              <Workflow size={12} className="shrink-0 text-muted" />
            ) : (
              <ConnDot color={conn?.color} />
            )}
            {editing === t.id ? (
              <input
                autoFocus
                className="w-full min-w-0 bg-transparent outline-none"
                defaultValue={t.title}
                aria-label="Tab name"
                onBlur={(e) => {
                  updateTab(t.id, { title: e.target.value.trim() || t.title });
                  setEditing(null);
                }}
                onKeyDown={(e) => {
                  if (e.key === "Enter") (e.target as HTMLInputElement).blur();
                  if (e.key === "Escape") setEditing(null);
                }}
              />
            ) : (
              <span className="min-w-0 flex-1 truncate">{t.title}</span>
            )}
            {t.dirty && <span className="h-1.5 w-1.5 shrink-0 rounded-full bg-fg/60 group-hover:hidden" />}
            <button
              aria-label={`Close ${t.title}`}
              onClick={(e) => {
                e.stopPropagation();
                close(t);
              }}
              className={`shrink-0 rounded p-0.5 text-muted hover:bg-hover hover:text-fg ${
                active ? "" : "opacity-0 group-hover:opacity-100"
              } ${t.dirty ? "hidden group-hover:block" : ""}`}
            >
              <X size={12} />
            </button>
          </div>
        );
      })}
      <button className="icon-btn mb-0.5 ml-0.5" title={kbd("New tab (⌘T)")} aria-label="New tab" onClick={() => newTab()}>
        <Plus size={15} />
      </button>
      <div className="flex-1 self-stretch" data-tauri-drag-region />
    </div>
  );
}

function Toolbar() {
  const tab = useActiveTab();
  const connections = useStore((s) => s.connections);
  const run = useStore((s) => (tab ? s.runs[tab.id] : undefined));
  // Read here, not only in TxControls: the toolbar measures its fit after
  // its own renders, and the transaction badge changes the row's width.
  const txOpen = useStore((s) => (tab ? !!s.txOpen[tab.id] : false));
  const rowLimit = useStore((s) => s.rowLimit);
  const setRowLimit = useStore((s) => s.setRowLimit);
  const updateTab = useStore((s) => s.updateTab);
  const cancelTab = useStore((s) => s.cancelTab);
  const saveTabQuery = useStore((s) => s.saveTabQuery);
  const openConnectionDialog = useStore((s) => s.openConnectionDialog);
  const conn = connections.find((c) => c.id === tab?.connection_id);

  useEffect(() => {
    // Keep the tab pointing at a real connection.
    if (tab && tab.connection_id && connections.length > 0 && !conn) {
      updateTab(tab.id, { connection_id: null });
    }
  }, [tab, conn, connections.length, updateTab]);

  const send = useAi((s) => s.send);
  const setAiOpen = useAi((s) => s.setOpen);

  // Fit narrow editors (AI panel open, wide sidebar, a long connection
  // name, manual commit): first the buttons lose their labels, then the
  // right-hand ones move into a "More" menu, measured (a fixed width went
  // stale as the row grew); past that the row scrolls.
  const bar = useLabelsFit<HTMLDivElement>(TOOLBAR_STAGES);
  // BigQuery: a dry run (free) of the statement a moment after the editor stops changing.
  const autoCost = !!conn && AUTO_COST_KINDS.has(conn.config.kind) && !run?.running;
  // Asked again when the tab moves to another connection: an estimate is of
  // one connection (costPreview drops the old one as soon as the tab moves).
  const tabId = tab?.id;
  const tabSql = tab?.sql;
  const connId = conn?.id;
  useEffect(() => {
    if (!autoCost || !tabId || !connId || !tabSql?.trim()) return;
    const t = setTimeout(() => void estimateCost(tabId, true), 1500);
    return () => clearTimeout(t);
  }, [autoCost, tabId, connId, tabSql]);

  const [more, setMore] = useState<{ x: number; y: number } | null>(null);

  if (!tab) return null;
  // A combined query's parts are estimated on their own connections.
  const canCost = !!conn && (traitsOf(conn.config.kind).cost_preview || looksCombined(tab.sql ?? ""));
  const costTitle =
    conn && AUTO_COST_KINDS.has(conn.config.kind)
      ? "What the statement would scan (BigQuery dry run: free, nothing runs). Also checked as you type"
      : "What the statement would scan, from EXPLAIN (nothing runs; uses the warehouse)";

  const trigger = (mode: "statement" | "all") => {
    const v = editorBridge.get(tab.id);
    if (!v) return;
    const sel = v.state.selection.main;
    void useStore.getState().runTab(tab.id, mode, {
      doc: v.state.doc.toString(),
      selFrom: sel.from,
      selTo: sel.to,
      cursor: sel.head,
    });
  };

  const explain = () => void send({ message: "Explain what the query in my editor does.", mode: "explain", targetKey: tab.id });
  const editWithAi = () => {
    if (!editorBridge.get(tab.id)) return setAiOpen(true);
    window.dispatchEvent(new CustomEvent("db:inline-ai", { detail: { key: tab.id } }));
  };
  const saveLabel = tab.saved_query_id || tab.file_path ? "Save" : "Save as…";
  const save = () => (tab.file_path ? void useStore.getState().saveTabFile(tab.id) : void saveTabQuery(tab.id));
  const saveTitle = kbd(tab.file_path ? `Save to ${tab.file_path} (⌘S)` : `${saveLabel} (⌘S)`);

  return (
    <div
      ref={bar}
      className={`group no-scrollbar flex h-10 shrink-0 items-center gap-2 overflow-x-auto overflow-y-hidden border-b px-2 ${
        conn?.env === "prod" ? "border-danger/50 bg-danger/5" : "border-line"
      }`}
    >
      <div className="flex shrink-0 items-center gap-1.5 rounded-md border border-line bg-panel-2 pl-2 group-data-overflow:min-w-16 group-data-overflow:shrink">
        <ConnDot color={conn?.color} connected={conn?.connected} />
        <select
          className="h-7 min-w-0 max-w-[220px] bg-transparent pr-1 text-[12.5px] outline-none group-data-overflow:max-w-[140px]"
          aria-label="Connection"
          title={conn?.name}
          value={tab.connection_id ?? ""}
          onChange={(e) => {
            if (e.target.value === "__new__") openConnectionDialog(null);
            // Asks first while a transaction is open on the tab's session.
            else void useStore.getState().setTabConnection(tab.id, e.target.value || null);
          }}
        >
          <option value="">No connection</option>
          {connections.map((c) => (
            <option key={c.id} value={c.id}>
              {c.name}
            </option>
          ))}
          <option value="__new__">+ New connection…</option>
        </select>
      </div>
      {conn && <EnvBadge env={conn.env} />}

      <div className="mx-1 h-5 w-px shrink-0 bg-line" />

      {run?.running ? (
        <button className="btn-danger shrink-0 py-1" onClick={() => cancelTab(tab.id)} title={kbd("Cancel (⌘.)")}>
          <Square size={12} fill="currentColor" /> Stop
        </button>
      ) : (
        <>
          <button className="btn-primary shrink-0 py-1" onClick={() => trigger("statement")} disabled={!conn} title={kbd("Run statement or selection (⌘↵)")}>
            <Play size={13} fill="currentColor" /> Run
          </button>
          <button
            className="btn-ghost shrink-0 py-1"
            onClick={() => trigger("all")}
            disabled={!conn}
            title={kbd("Run all statements (⇧⌘↵)")}
            aria-label="Run all"
          >
            <PlayCircle size={14} /> <span className="group-data-overflow:hidden">Run all</span>
          </button>
        </>
      )}

      <label className="ml-1 flex shrink-0 items-center gap-1.5 text-[12px] text-muted">
        <span className="group-data-compact:hidden">Limit</span>
        <select
          className="h-7 rounded-md border border-line bg-panel-2 px-1.5 text-[12px] text-fg outline-none"
          value={rowLimit}
          aria-label="Row limit"
          title="Row limit"
          onChange={(e) => setRowLimit(Number(e.target.value))}
        >
          {ROW_LIMITS.map((n) => (
            <option key={n} value={n}>
              {n === 0 ? "No limit" : n.toLocaleString()}
            </option>
          ))}
        </select>
      </label>

      <TxControls tab={tab} conn={conn} running={!!run?.running} txOpen={txOpen} />

      <div className="ml-auto flex shrink-0 items-center gap-1">
        {conn?.config.read_only && (
          <span className="rounded bg-panel-2 px-1.5 py-0.5 text-[11px] text-muted group-data-overflow:hidden">
            <span className="group-data-compact:hidden">read-only</span>
            <span className="hidden group-data-compact:inline">RO</span>
          </span>
        )}
        <span className="hidden group-data-overflow:contents">
          <button
            className="btn-ghost py-1"
            title="More: Lineage, Plan, Explain, AI, Save"
            aria-label="More actions"
            aria-haspopup="menu"
            aria-expanded={!!more}
            onClick={(e) => {
              const r = e.currentTarget.getBoundingClientRect();
              setMore({ x: r.right - 200, y: r.bottom + 4 });
            }}
          >
            <MoreHorizontal size={14} />
          </button>
        </span>
        <span className="contents group-data-overflow:hidden">
          <button
            className="btn-ghost py-1"
            title="Column lineage of the statement or selection, in a new tab"
            aria-label="Lineage"
            onClick={() => openLineage(tab.id)}
          >
            <Network size={13} /> <span className="group-data-compact:hidden">Lineage</span>
          </button>
          <button
            className="btn-ghost py-1"
            disabled={!conn}
            title="Query plan of the statement or selection (EXPLAIN), in a new tab"
            aria-label="Plan"
            onClick={() => void openPlan(tab.id)}
          >
            <GitFork size={13} className="rotate-90" /> <span className="group-data-compact:hidden">Plan</span>
          </button>
          {canCost && (
            <button className="btn-ghost py-1" title={costTitle} aria-label="Cost" onClick={() => void estimateCost(tab.id)}>
              <Gauge size={13} /> <span className="group-data-compact:hidden">Cost</span>
            </button>
          )}
          <button className="btn-ghost py-1" disabled={!conn} title="Explain this query with AI" aria-label="Explain" onClick={explain}>
            <Lightbulb size={13} /> <span className="group-data-compact:hidden">Explain</span>
          </button>
          <button className="btn-ghost py-1" title={kbd("Edit with AI (⌘I) · open assistant (⌘L)")} aria-label="AI" onClick={editWithAi}>
            <Sparkles size={13} /> <span className="group-data-compact:hidden">AI</span>
          </button>
          <button className="btn-ghost py-1" onClick={save} title={saveTitle} aria-label={saveLabel}>
            <Save size={13} /> <span className="group-data-compact:hidden">{saveLabel}</span>
          </button>
        </span>
      </div>
      {more && (
        <Popover x={more.x} y={more.y} onClose={() => setMore(null)} className="w-[200px]">
          {conn?.config.read_only && <div className="px-2 pb-1 text-[11px] text-muted">Read-only connection</div>}
          <MenuItem icon={<Network size={13} />} label="Lineage" onClick={() => (setMore(null), openLineage(tab.id))} />
          <MenuItem icon={<GitFork size={13} className="rotate-90" />} label="Query plan" disabled={!conn} onClick={() => (setMore(null), void openPlan(tab.id))} />
          {canCost && <MenuItem icon={<Gauge size={13} />} label="Cost preview" onClick={() => (setMore(null), void estimateCost(tab.id))} />}
          <MenuItem icon={<Lightbulb size={13} />} label="Explain" disabled={!conn} onClick={() => (setMore(null), explain())} />
          <MenuItem icon={<Sparkles size={13} />} label="Edit with AI" hint={kbd("⌘I")} onClick={() => (setMore(null), editWithAi())} />
          <MenuItem icon={<Save size={13} />} label={saveLabel} hint={kbd("⌘S")} onClick={() => (setMore(null), save())} />
          <MenuItem icon={<FileCode2 size={13} />} label="Save to file…" hint={kbd("⇧⌘S")} onClick={() => (setMore(null), void useStore.getState().saveTabFile(tab.id, true))} />
          {tab.file_path && tab.saved_query_id == null && (
            <MenuItem icon={<Save size={13} />} label="Save as saved query…" onClick={() => (setMore(null), void saveTabQuery(tab.id))} />
          )}
        </Popover>
      )}
    </div>
  );
}
