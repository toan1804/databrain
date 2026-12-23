import { looksCombined } from "../lib/cost";
import { lazy, memo, Suspense, useEffect, useLayoutEffect, useRef, useState } from "react";
import { ChevronsDownUp, Columns2, FileCode2, FileText, Gauge, GitCompare, GitFork, LayoutDashboard, Network, Share2, Table2, Lightbulb, Loader2, MoreHorizontal, Play, PlayCircle, Plus, Save, Sparkles, Square, X, Workflow } from "lucide-react";
import { isQueryTab, paneOf, useStore, type Tab } from "../store";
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
import { SplitHandle } from "./SplitHandle";

/** The least width of each pane of a split editor (its toolbar scrolls below that). */
const PANE_MIN = 280;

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

/** Where a dragged tab would go: beside the editor (no split yet) or into a pane. */
type DropZone = { split: "left" | "right" } | { pane: 0 | 1 };

/**
 * The tabs, in one pane or two side by side (`split` in the store). Every
 * tab's view stays mounted under this one grid whatever pane it is in (a
 * remount would lose an editor's undo history and close a notebook's
 * sessions); the pane only sets its column. Drag a tab to the side of the
 * editor, or into the other pane, to split; ⌘\ and a tab's context menu too.
 */
export function EditorPane() {
  const tabs = useStore((s) => s.tabs);
  const activeId = useStore((s) => s.activeTabId);
  const split = useStore((s) => s.split);
  const [rows, setRows] = useState(() => Number(localStorage.getItem("db.split")) || 0.45);
  const [collapsed, setCollapsed] = useState(false);
  // The left pane's share of the width.
  const [left, setLeft] = useState(() => Number(localStorage.getItem("db.panes")) || 0.5);
  const [dragTab, setDragTab] = useState<string | null>(null);
  const [zone, setZone] = useState<DropZone | null>(null);
  const grid = useRef<HTMLDivElement>(null);
  const [width, setWidth] = useState(0);
  useLayoutEffect(() => {
    const el = grid.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(() => setWidth(el.clientWidth));
    ro.observe(el);
    return () => ro.disconnect();
  }, []);
  const room = Math.max(0, width - 1);

  const front = (pane: 0 | 1) => (!split || paneOf(split, activeId) === pane ? activeId : split.other);
  const shown = new Set([front(0), front(1)]);
  const dragPane = paneOf(split, dragTab);
  const drop = (z: DropZone) => {
    const id = dragTab;
    setDragTab(null);
    setZone(null);
    if (!id) return;
    const st = useStore.getState();
    if ("split" in z) st.splitTab(id, z.split);
    else st.placeTab(id, z.pane);
  };
  const dropZone = (z: DropZone, cls: string, label: string) => {
    const on = !!zone && JSON.stringify(zone) === JSON.stringify(z);
    return (
      <div
        key={label}
        className={`relative z-[1000] flex items-center justify-center border-2 border-dashed text-[12.5px] ${on ? "border-accent bg-accent/15 text-fg" : "border-transparent bg-transparent text-transparent"} ${cls}`}
        style={"pane" in z ? { gridColumn: z.pane ? 3 : 1, gridRow: 2 } : undefined}
        onDragOver={(e) => {
          e.preventDefault();
          if (!on) setZone(z);
        }}
        onDragLeave={() => setZone(null)}
        onDrop={(e) => {
          e.preventDefault();
          drop(z);
        }}
      >
        {label}
      </div>
    );
  };

  return (
    <div
      ref={grid}
      className="grid h-full min-w-0 bg-panel"
      style={{
        gridTemplateColumns: split ? `minmax(0, ${left * 100}fr) 1px minmax(0, ${(1 - left) * 100}fr)` : "minmax(0, 1fr)",
        gridTemplateRows: "auto minmax(0, 1fr)",
      }}
    >
      <TabBar pane={0} front={front(0)} dragTab={dragTab} setDragTab={setDragTab} />
      {split && (
        <>
          <div className="flex bg-line" style={{ gridColumn: 2, gridRow: "1 / 3" }}>
            <SplitHandle
              side="left"
              label="Resize editor panes"
              width={Math.round(left * room)}
              min={PANE_MIN}
              max={() => room - PANE_MIN}
              onChange={(w) => room && setLeft(w / room)}
              onCommit={(w) => room && localStorage.setItem("db.panes", String(w / room))}
              onReset={() => (setLeft(0.5), localStorage.setItem("db.panes", "0.5"))}
            />
          </div>
          <TabBar pane={1} front={front(1)} dragTab={dragTab} setDragTab={setDragTab} />
        </>
      )}
      {tabs.map((t) => {
        const pane = paneOf(split, t.id);
        const on = shown.has(t.id);
        const place = { gridColumn: pane ? 3 : 1, gridRow: 2 };
        const query: boolean = isQueryTab(t);
        return query ? (
          <QuerySlot key={t.id} tab={t} shown={on} place={place} rows={rows} setRows={setRows} collapsed={collapsed} setCollapsed={setCollapsed} />
        ) : (
          <div key={t.id} className={on ? "flex min-h-0 min-w-0 flex-col" : "hidden"} style={place} {...focusOnUse(t.id)}>
            <TabSlot tab={t} active={on} />
          </div>
        );
      })}
      {dragTab &&
        (split ? (
          dropZone({ pane: dragPane ? 0 : 1 }, "m-2 rounded-lg", dragPane ? "Move to the left pane" : "Move to the right pane")
        ) : tabs.length > 1 ? (
          <div className="pointer-events-none relative z-[1000] grid grid-cols-2" style={{ gridColumn: 1, gridRow: 2 }}>
            {dropZone({ split: "left" }, "pointer-events-auto m-2 rounded-lg", "Split left")}
            {dropZone({ split: "right" }, "pointer-events-auto m-2 rounded-lg", "Split right")}
          </div>
        ) : null)}
    </div>
  );
}

/** A click in a pane gives it the focus: its tab becomes the active one (⌘↵, ⌘W, the assistant act on it). */
function focusOnUse(id: string) {
  return {
    onPointerDownCapture: () => {
      const st = useStore.getState();
      if (st.split && st.activeTabId !== id) st.setActiveTab(id);
    },
  };
}

/**
 * A query tab: its toolbar, parameters, editor and results. The editor stays
 * mounted while the tab is hidden; the rest is drawn only while it is shown.
 */
function QuerySlot({
  tab,
  shown,
  place,
  rows,
  setRows,
  collapsed,
  setCollapsed,
}: {
  tab: Tab;
  shown: boolean;
  place: React.CSSProperties;
  rows: number;
  setRows: (r: number) => void;
  collapsed: boolean;
  setCollapsed: (c: boolean) => void;
}) {
  const kind = useStore((s) => s.connections.find((c) => c.id === tab.connection_id)?.config.kind);
  const box = useRef<HTMLDivElement>(null);

  const startDrag = (e: React.MouseEvent) => {
    e.preventDefault();
    const rect = box.current!.getBoundingClientRect();
    let last = rows;
    const move = (ev: MouseEvent) => {
      last = Math.min(0.85, Math.max(0.12, (ev.clientY - rect.top) / rect.height));
      setRows(last);
    };
    const up = () => {
      window.removeEventListener("mousemove", move);
      window.removeEventListener("mouseup", up);
      document.body.style.cursor = "";
      localStorage.setItem("db.split", String(last));
    };
    document.body.style.cursor = "row-resize";
    window.addEventListener("mousemove", move);
    window.addEventListener("mouseup", up);
  };

  return (
    <div className={shown ? "flex min-h-0 min-w-0 flex-col" : "hidden"} style={place} {...focusOnUse(tab.id)}>
      {shown && <Toolbar tabId={tab.id} />}
      {shown && <ParamBar tabId={tab.id} kind={kind} />}
      <div ref={box} className="flex min-h-0 flex-1 flex-col">
        <div className="min-h-0" style={{ flex: collapsed ? "1 1 auto" : `0 0 ${rows * 100}%` }}>
          <SqlEditor tabId={tab.id} visible={shown} />
        </div>
        {shown && (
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
        )}
        {shown && !collapsed && (
          <div className="min-h-0 flex-1 bg-panel">
            <ResultsPanel tabId={tab.id} />
          </div>
        )}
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
    <div className={active ? "min-h-0 min-w-0 flex-1" : "hidden"}>
      <TabErrorBoundary label={label!}>
        <Suspense fallback={<div className="flex h-full items-center justify-center text-muted"><Loader2 size={16} className="animate-spin" /></div>}>{body}</Suspense>
      </TabErrorBoundary>
    </div>
  );
});

/**
 * The tab bar of one pane (`pane` 0 is the only one without a split).
 * `front`: the tab shown in the pane. Drag a tab to reorder it, onto the
 * other pane's bar to move it there.
 */
function TabBar({ pane, front, dragTab, setDragTab }: { pane: 0 | 1; front: string | null; dragTab: string | null; setDragTab: (id: string | null) => void }) {
  const split = useStore((s) => s.split);
  const allTabs = useStore((s) => s.tabs);
  const activeId = useStore((s) => s.activeTabId);
  const tabs = split ? allTabs.filter((t) => paneOf(split, t.id) === pane) : allTabs;
  const runs = useStore((s) => s.runs);
  const connections = useStore((s) => s.connections);
  const setActive = useStore((s) => s.setActiveTab);
  const requestCloseTab = useStore((s) => s.requestCloseTab);
  const newTab = useStore((s) => s.newTab);
  const placeTab = useStore((s) => s.placeTab);
  const updateTab = useStore((s) => s.updateTab);
  const [editing, setEditing] = useState<string | null>(null);
  const [menu, setMenu] = useState<{ x: number; y: number; tab: Tab } | null>(null);
  const bar = useRef<HTMLDivElement>(null);
  const focusedPane = !!split && front === activeId;

  // Dropped on `target` (a tab of this bar; none: the bar's end). Moved rightwards it goes after the tab, as it was dragged past it.
  const dropOn = (target: string | null) => {
    const id = dragTab;
    setDragTab(null);
    if (!id || id === target) return;
    const from = tabs.findIndex((t) => t.id === id);
    const to = target ? tabs.findIndex((t) => t.id === target) : -1;
    placeTab(id, pane, to < 0 ? undefined : from >= 0 && from < to ? tabs[to + 1]?.id : target!);
  };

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
  }, [front, tabs.length]);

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
      className="flex h-10 min-w-0 shrink-0 items-end gap-0.5 overflow-x-auto border-b border-line bg-bg px-1.5"
      style={{ gridColumn: pane ? 3 : 1, gridRow: 1 }}
      role="tablist"
      aria-label={split ? (pane ? "Right pane tabs" : "Left pane tabs") : "Tabs"}
      data-tauri-drag-region
    >
      {tabs.map((t) => {
        const conn = connections.find((c) => c.id === t.connection_id);
        const running = runs[t.id]?.running;
        const active = t.id === front;
        return (
          <div
            key={t.id}
            role="tab"
            aria-selected={active}
            tabIndex={0}
            draggable={editing !== t.id}
            onDragStart={(e) => {
              e.dataTransfer.effectAllowed = "move";
              e.dataTransfer.setData("text/plain", t.title);
              // After the drag started: Chrome ends a drag whose page changes in dragstart.
              setTimeout(() => setDragTab(t.id), 0);
            }}
            onDragEnd={() => setDragTab(null)}
            onDragOver={(e) => e.preventDefault()}
            onDrop={(e) => {
              e.preventDefault();
              dropOn(t.id);
            }}
            onClick={() => setActive(t.id)}
            onDoubleClick={() => setEditing(t.id)}
            onAuxClick={(e) => e.button === 1 && close(t)}
            onContextMenu={(e) => {
              e.preventDefault();
              setMenu({ x: e.clientX, y: e.clientY, tab: t });
            }}
            onKeyDown={(e) => e.key === "Enter" && setActive(t.id)}
            className={`group flex h-8 min-w-[84px] max-w-[220px] shrink cursor-pointer items-center gap-1.5 rounded-t-lg border border-b-0 px-2.5 text-[12.5px] ${
              active ? "border-line bg-panel text-fg" : "border-transparent text-muted hover:bg-panel/60 hover:text-fg"
            } ${active && focusedPane ? "shadow-[inset_0_2px_0_var(--color-accent)]" : ""}`}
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
      <button
        className="icon-btn mb-0.5 ml-0.5"
        title={kbd("New tab (⌘T)")}
        aria-label="New tab"
        onClick={() => {
          const id = newTab();
          if (split) placeTab(id, pane);
        }}
      >
        <Plus size={15} />
      </button>
      <div
        className="min-w-4 flex-1 self-stretch"
        data-tauri-drag-region
        onDragOver={(e) => e.preventDefault()}
        onDrop={(e) => {
          e.preventDefault();
          dropOn(null);
        }}
      />
      {(!split || pane === 1) && (
        <button
          className="icon-btn mb-0.5 shrink-0"
          title={kbd(split ? "Close split: one tab bar again (⌘\\)" : "Split the editor: this tab on the right (⌘\\)")}
          aria-label={split ? "Close split" : "Split editor"}
          aria-pressed={!!split}
          onClick={() => useStore.getState().toggleSplit()}
        >
          <Columns2 size={14} />
        </button>
      )}
      {menu && (
        <Popover x={menu.x} y={menu.y} onClose={() => setMenu(null)} className="w-[200px]">
          {split ? (
            <>
              <MenuItem label={pane ? "Move to the left pane" : "Move to the right pane"} onClick={() => (setMenu(null), placeTab(menu.tab.id, pane ? 0 : 1))} />
              <MenuItem label="Close split" hint={kbd("⌘\\")} onClick={() => (setMenu(null), useStore.getState().toggleSplit())} />
            </>
          ) : allTabs.length > 1 ? (
            <>
              <MenuItem label="Split right" onClick={() => (setMenu(null), useStore.getState().splitTab(menu.tab.id, "right"))} />
              <MenuItem label="Split left" onClick={() => (setMenu(null), useStore.getState().splitTab(menu.tab.id, "left"))} />
            </>
          ) : (
            <MenuItem label="Split right" hint={kbd("⌘\\")} onClick={() => (setMenu(null), useStore.getState().toggleSplit())} />
          )}
          <MenuItem label="Close tab" hint={kbd("⌘W")} onClick={() => (setMenu(null), close(menu.tab))} />
        </Popover>
      )}
    </div>
  );
}

function Toolbar({ tabId }: { tabId: string }) {
  const tab = useStore((s) => s.tabs.find((t) => t.id === tabId));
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
