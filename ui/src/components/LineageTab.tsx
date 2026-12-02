import { traitsOf } from "../lib/sourceTraits";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { LABELS_THEN_NAMES, useEvent, useLabelsFit } from "../lib/hooks";
import { save as saveDialog } from "@tauri-apps/plugin-dialog";
import { AlertCircle, AlertTriangle, ArrowDown, ArrowRight, Minus, Plus, CheckCircle2, Columns3, ExternalLink, Rows3, Workflow, ChevronDown, ClipboardCopy, Download, Loader2, Maximize2, Network, RefreshCw, TextCursorInput, WifiOff, X } from "lucide-react";
import { api, isTauri, toError } from "../lib/api";
import { kbd } from "../lib/platform";
import type { LineageCheck, LineageView, ParamValue } from "../lib/types";
import { chainGraph, layout, normalize, trace, withPositions, type Direction, type Positions } from "../lib/lineageLayout";
import { columnFlow, conditionText, explainColumn, type FlowNode } from "../lib/lineageExplain";
import { EXPORTS, exportText, kindLabel, toMermaid, toSvg, type DiagramColors, type ExportFormat } from "../lib/lineageExport";
import { useStore, type Tab } from "../store";
import { editorBridge } from "../editorBridge";
import { copyText } from "./CatalogMenus";
import { openPartLineage } from "./openTabs";
import { MenuItem, MenuSeparator, Popover } from "./ui";
import { SplitHandle } from "./SplitHandle";

/** Open one column's flow in a tab of its own (from a lineage tab). */
export function openColumnLineage(from: Tab, node: string, column?: string) {
  const st = useStore.getState();
  if (!from.lineage) return;
  const lineage = { ...from.lineage, column: { node, column } };
  // A part's column is not the same column of the main diagram or of another part.
  const same = st.tabs.find(
    (t) =>
      t.lineage?.column &&
      t.lineage.source === from.lineage!.source &&
      (t.lineage.part ?? null) === (from.lineage!.part ?? null) &&
      t.lineage.column.node === node &&
      t.lineage.column.column === column,
  );
  if (same) {
    // The source text, its offset and connection may have moved since.
    st.updateTab(same.id, { sql: from.sql, lineage, connection_id: from.connection_id ?? null });
    return st.setActiveTab(same.id);
  }
  st.newTab({ title: `Lineage · ${column ?? node}`, sql: from.sql, connection_id: from.connection_id ?? null, lineage });
}

const PANEL_KEY = "db.lineage.panel";
const PANEL_DEFAULT = 416;

function cssVar(name: string): string {
  return getComputedStyle(document.documentElement).getPropertyValue(name).trim();
}

export function themeColors(): DiagramColors {
  return {
    bg: cssVar("--bg") || "#0b0f17",
    panel: cssVar("--panel") || "#111827",
    header: cssVar("--panel-2") || "#1f2937",
    border: cssVar("--border") || "#334155",
    text: cssVar("--text") || "#e5e7eb",
    muted: cssVar("--muted") || "#94a3b8",
    accent: cssVar("--accent") || "#60a5fa",
    warning: cssVar("--warning") || "#fbbf24",
    font: cssVar("--font-mono") || "ui-monospace, Menlo, monospace",
  };
}

/** Rasterize an SVG string (2× for sharp images); base64 PNG without the data: prefix. */
export async function svgToPng(svg: string, width: number, height: number): Promise<string> {
  const url = URL.createObjectURL(new Blob([svg], { type: "image/svg+xml" }));
  try {
    const img = new Image();
    await new Promise<void>((ok, fail) => {
      img.onload = () => ok();
      img.onerror = () => fail(new Error("Could not render the diagram"));
      img.src = url;
    });
    const scale = Math.min(2, 16000 / Math.max(width, height));
    const canvas = document.createElement("canvas");
    canvas.width = Math.ceil(width * scale);
    canvas.height = Math.ceil(height * scale);
    const ctx = canvas.getContext("2d")!;
    ctx.scale(scale, scale);
    ctx.drawImage(img, 0, 0);
    return canvas.toDataURL("image/png").split(",")[1];
  } finally {
    URL.revokeObjectURL(url);
  }
}

type Load = { status: "loading" } | { status: "ready"; view: LineageView } | { status: "error"; message: string };

function checkSummary(checks: LineageCheck[], connName: string | undefined): { tone: "ok" | "error" | "muted"; text: string; first?: LineageCheck } {
  const failed = checks.filter((c) => c.status === "error");
  if (failed.length) return { tone: "error", text: `${failed.length} statement${failed.length === 1 ? "" : "s"} fail in the database`, first: failed[0] };
  if (checks.some((c) => c.status === "offline")) return { tone: "muted", text: "Not checked: can't reach the server" };
  if (checks.some((c) => c.status === "timeout")) return { tone: "muted", text: "Not checked: the database took too long" };
  if (checks.some((c) => c.status === "ok")) return { tone: "ok", text: `Checked by ${connName ?? "the database"} (EXPLAIN, not run)` };
  if (checks.some((c) => c.status === "unsupported")) return { tone: "muted", text: "This engine has no EXPLAIN check: lineage from the SQL only" };
  return { tone: "muted", text: "Not checked by the database" };
}

/** Lineage diagram of a script (read-only tab): pan/zoom, click a column to trace it, export. */
export function LineageTab({ tabId, visible }: { tabId: string; visible: boolean }) {
  const tab = useStore((s) => s.tabs.find((t) => t.id === tabId)) as Tab | undefined;
  const conn = useStore((s) => s.connections.find((c) => c.id === tab?.connection_id));
  const theme = useStore((s) => s.theme);
  const [load, setLoad] = useState<Load>({ status: "loading" });
  const [check, setCheck] = useState(true);
  const [focus, setFocus] = useState<{ node: string; column?: string } | null>(null);
  const [view, setView] = useState({ x: 0, y: 0, k: 1 });
  const [menu, setMenu] = useState<{ x: number; y: number } | null>(null);
  // Labels show only while they fit (the AI panel, a wide sidebar); then the title narrows; past that the row scrolls.
  const barRef = useLabelsFit<HTMLDivElement>(LABELS_THEN_NAMES);
  const [showWarnings, setShowWarnings] = useState(false);
  const [dir, setDirState] = useState<Direction>(() => (localStorage.getItem("db.lineage.dir") === "tb" ? "tb" : "lr"));
  /** Nodes the user dragged (view only: the SQL is not changed). */
  const [pos, setPos] = useState<Positions>({});
  /** Tables whose columns are listed; starts with none (table-level lineage). */
  const [expanded, setExpanded] = useState<Set<string> | "all">(new Set<string>());
  const toggleNode = (id: string) =>
    setExpanded((e) => {
      const all = graph?.nodes.map((n) => n.id) ?? [];
      const next = new Set(e === "all" ? all : e);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next.size === all.length && all.length > 0 ? "all" : next;
    });
  /** Tables listing every column, also those the SQL doesn't use (by default only the used ones). */
  const [full, setFull] = useState<Set<string>>(new Set<string>());
  const toggleFull = (id: string) =>
    setFull((f) => {
      const next = new Set(f);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  const setDir = (d: Direction) => {
    localStorage.setItem("db.lineage.dir", d);
    setDirState(d);
    setPos({});
  };
  const box = useRef<HTMLDivElement>(null);
  const area = useRef<HTMLDivElement>(null);
  const [panelW, setPanelW] = useState(() => Number(localStorage.getItem(PANEL_KEY)) || PANEL_DEFAULT);
  const seq = useRef(0);
  const fitted = useRef(false);
  const ref = tab?.lineage;
  /** This tab shows one column's flow (no diagram). */
  const columnTab = !!ref?.column;

  const paramsOf = useCallback((): Record<string, ParamValue> => {
    if (!ref) return {};
    const st = useStore.getState();
    const owner = ref.source.startsWith("nb:") ? st.tabs.find((t) => t.notebook_id && ref.source.startsWith(`nb:${t.notebook_id}:`))?.id : ref.source;
    return (owner && st.params[owner]) || {};
  }, [ref]);

  const run = useEvent(async () => {
    if (!tab) return;
    const my = ++seq.current;
    setLoad({ status: "loading" });
    if (!isTauri()) return setLoad({ status: "error", message: "Lineage needs the DataBrain desktop app" });
    try {
      const v = await api.sqlLineage(conn?.id ?? null, conn?.config.kind ?? "postgres", tab.sql, paramsOf(), check && !!conn);
      if (my === seq.current) {
        setLoad({ status: "ready", view: v });
        // A column tab opens on its column.
        const want = tab.lineage?.column;
        const n = want ? v.graph.nodes.find((x) => x.name === want.node) : undefined;
        setFocus(n ? { node: n.id, column: want!.column } : null);
        setPos({});
        setExpanded(new Set());
        setFull(new Set());
      }
    } catch (e) {
      if (my === seq.current) setLoad({ status: "error", message: toError(e).message });
    }
  });

  // Re-run when the SQL, connection, check or parameters change.
  useEffect(() => {
    void run();
  }, [tab?.sql, conn?.id, conn?.config.kind, check, paramsOf, run]);

  const graph = load.status === "ready" ? load.view.graph : null;
  /** Chain view: tables and results only, one link per table-to-table flow
   *  (`null` = automatic: on for scripts of several statements). */
  const [chain, setChain] = useState<boolean | null>(null);
  const isChain = !columnTab && (chain ?? (graph ? graph.statements.length > 1 : false));
  /** What the diagram draws. */
  const shown = useMemo(() => (graph && isChain ? chainGraph(graph) : graph), [graph, isChain]);
  const traced = useMemo(() => (shown && focus ? trace(shown, focus.node, focus.column) : null), [shown, focus]);
  // Collapsed tables still list the traced column's path.
  // The chain is table level: its boxes don't list columns.
  // A column tab traces one statement's column: tables list what that statement uses.
  const statement = columnTab && focus ? (shown?.nodes.find((n) => n.id === focus.node)?.statement ?? undefined) : undefined;
  const base = useMemo(
    () => (shown ? layout(shown, dir, { expanded: isChain ? new Set<string>() : expanded, show: traced?.cols, usedOnly: true, full, statement }) : null),
    [shown, dir, expanded, traced, isChain, full, statement],
  );
  const lay = useMemo(() => (base ? withPositions(base, pos) : null), [base, pos]);
  const appearance = useStore((s) => s.appearance);
  const colors = useMemo(themeColors, [theme, appearance]);
  const inner = useMemo(() => (shown && lay ? toSvg(shown, lay, { colors, focus: traced, inner: true }) : ""), [shown, lay, colors, traced]);

  /** Zoom by `f` around the middle of the diagram area (+/− buttons, keys). */
  const zoomBy = useCallback((f: number) => {
    const r = box.current?.getBoundingClientRect();
    const px = r ? r.width / 2 : 0;
    const py = r ? r.height / 2 : 0;
    setView((v) => {
      const k = Math.min(3, Math.max(0.15, v.k * f));
      return { k, x: px - ((px - v.x) * k) / v.k, y: py - ((py - v.y) * k) / v.k };
    });
  }, []);

  const fit = useCallback(() => {
    const el = box.current;
    if (!el || !lay) return;
    const r = el.getBoundingClientRect();
    if (!r.width || !r.height) return;
    const n = normalize(lay);
    const shiftX = lay.nodes.length ? Math.min(...lay.nodes.map((x) => x.x)) - Math.min(...n.nodes.map((x) => x.x)) : 0;
    const shiftY = lay.nodes.length ? Math.min(...lay.nodes.map((x) => x.y)) - Math.min(...n.nodes.map((x) => x.y)) : 0;
    const k = Math.min(1, (r.width - 24) / n.width, (r.height - 24) / n.height);
    setView({ k, x: (r.width - n.width * k) / 2 - shiftX * k, y: Math.max(12, (r.height - n.height * k) / 2) - shiftY * k });
  }, [lay]);
  // Refit for a new graph, direction or view (not when tables are expanded or dragged).
  useEffect(() => {
    fitted.current = false;
  }, [graph, dir, isChain]);
  useEffect(() => {
    if (visible && lay && !fitted.current) {
      fitted.current = true;
      requestAnimationFrame(fit);
    }
  }, [visible, lay, fit]);

  // Drag a node to move it, drag the background to pan; trackpad scrolls, ⌘/Ctrl + wheel or pinch zooms.
  const drag = useRef<{ x: number; y: number; vx: number; vy: number; moved: boolean; node?: string } | null>(null);
  useEffect(() => {
    const el = box.current;
    if (!el) return;
    const onWheel = (e: WheelEvent) => {
      e.preventDefault();
      const r = el.getBoundingClientRect();
      if (e.ctrlKey || e.metaKey) {
        const px = e.clientX - r.left;
        const py = e.clientY - r.top;
        setView((v) => {
          const k = Math.min(3, Math.max(0.15, v.k * Math.exp(-e.deltaY * 0.01)));
          return { k, x: px - ((px - v.x) * k) / v.k, y: py - ((py - v.y) * k) / v.k };
        });
      } else setView((v) => ({ ...v, x: v.x - e.deltaX, y: v.y - e.deltaY }));
    };
    el.addEventListener("wheel", onWheel, { passive: false });
    return () => el.removeEventListener("wheel", onWheel);
  }, []);

  const revealSql = (range?: { start: number; end: number }) => {
    if (!ref || !range || !tab) return;
    const st = useStore.getState();
    const v = editorBridge.get(ref.source);
    if (!v) return st.toast("The editor this lineage came from is closed", "info");
    const doc = v.state.doc.toString();
    const from = ref.base + range.start;
    const to = ref.base + range.end;
    if (doc.slice(ref.base, ref.base + tab.sql.length) !== tab.sql) return st.toast("The SQL changed since: press Refresh first", "info");
    const owner = ref.source.startsWith("nb:") ? st.tabs.find((t) => t.notebook_id && ref.source.startsWith(`nb:${t.notebook_id}:`)) : st.tabs.find((t) => t.id === ref.source);
    if (owner) st.setActiveTab(owner.id);
    requestAnimationFrame(() => {
      v.dispatch({ selection: { anchor: from, head: to }, scrollIntoView: true });
      v.focus();
    });
  };

  const refresh = () => {
    if (!tab || !ref) return;
    const v = editorBridge.get(ref.source);
    if (ref.whole && v) {
      const doc = v.state.doc.toString();
      if (doc !== tab.sql) return useStore.getState().updateTab(tab.id, { sql: doc });
    }
    void run();
  };

  const doExport = async (format: ExportFormat) => {
    setMenu(null);
    if (!shown || !lay) return;
    const ext = EXPORTS.find((e) => e.format === format)!.ext;
    const base = (tab?.title ?? "lineage").replace(/^Lineage · /, "").replace(/[^\w.-]+/g, "_") || "lineage";
    try {
      const path = await saveDialog({ defaultPath: `${base}-lineage.${ext}`, filters: [{ name: EXPORTS.find((e) => e.format === format)!.label, extensions: [ext] }] });
      if (!path) return;
      // What's on screen: direction and moved tables.
      const n = normalize(lay);
      if (format === "png") await api.saveBase64File(path, await svgToPng(toSvg(shown, n), n.width, n.height));
      else await api.saveTextFile(path, exportText(format, shown, lay));
      useStore.getState().toast(`Saved ${path.split(/[\\/]/).pop()}`, "success");
    } catch (e) {
      useStore.getState().toast(toError(e).message, "error");
    }
  };

  const flow = useMemo(() => (graph && focus ? columnFlow(graph, focus.node, focus.column) : null), [graph, focus]);
  const formula = useMemo(() => (graph && focus && tab ? explainColumn(graph, tab.sql, focus.node, focus.column)?.formula : undefined), [graph, focus, tab]);
  if (!tab || !ref) return null;
  const checks = load.status === "ready" ? load.view.checks : [];
  const combined = load.status === "ready" ? (load.view.combined ?? []) : [];
  const summary = checkSummary(checks, conn?.name);
  const warnings = graph?.warnings ?? [];
  const focusNode = focus && graph?.nodes.find((n) => n.id === focus.node);
  const focusCol = focusNode && focus?.column !== undefined ? focusNode.columns.find((c) => c.name === focus.column) : undefined;
  return (
    <div className="h-full min-h-0 flex-col" style={{ display: visible ? "flex" : "none" }}>
      <div ref={barRef} className="group no-scrollbar flex h-10 shrink-0 items-center gap-2 overflow-x-auto overflow-y-hidden border-b border-line px-3 text-[12.5px]">
        <Network size={14} className="shrink-0 text-muted" />
        <span className="min-w-16 truncate font-medium group-data-tight:min-w-0">{tab.title}</span>
        {graph && (
          <span className="shrink-0 text-muted group-data-compact:hidden">
            · {graph.statements.length} statement{graph.statements.length === 1 ? "" : "s"} ·{" "}
            {isChain ? `${shown?.nodes.length ?? 0} tables and results` : `${graph.nodes.filter((n) => n.name).length} nodes`}
          </span>
        )}
        {load.status === "ready" && (
          <button
            className={`flex min-w-0 items-center gap-1 truncate rounded px-1.5 py-0.5 text-[11.5px] ${
              summary.tone === "ok" ? "text-success" : summary.tone === "error" ? "bg-danger/10 text-danger hover:bg-danger/20" : "text-muted"
            }`}
            title={summary.first?.message ?? summary.text}
            onClick={() => summary.first?.position !== undefined && revealSql({ start: summary.first.position, end: summary.first.position + 1 })}
          >
            {summary.tone === "ok" ? <CheckCircle2 size={12} /> : summary.tone === "error" ? <AlertCircle size={12} /> : checks.some((c) => c.status === "offline") ? <WifiOff size={12} /> : null}
            <span className="truncate">
              {summary.text}
              {summary.first?.message ? `: ${summary.first.message}` : ""}
            </span>
          </button>
        )}
        <div className="ml-auto flex shrink-0 items-center gap-1">
          <label className="flex items-center gap-1 text-[11.5px] text-muted" title="Describe uncached tables and check each query with EXPLAIN (never runs it)">
            <input type="checkbox" checked={check} disabled={!conn} onChange={(e) => setCheck(e.target.checked)} /> <span className="group-data-compact:hidden">Check with database</span>
            <span className="hidden group-data-compact:inline">Check</span>
          </label>
          {!columnTab && (
            <>
          <div className="flex items-center rounded-md border border-line" role="group" aria-label="Diagram view">
            {(
              [
                [true, <Workflow key="c" size={13} />, "Chain", "The script as a chain of tables: what each statement reads and writes, across statements"],
                [false, <Columns3 key="l" size={13} />, "Columns", "Column-level lineage with the queries, CTEs and subqueries in between"],
              ] as const
            ).map(([c, icon, text, title]) => (
              <button
                key={text}
                className={`flex h-6 items-center gap-1 px-1.5 text-[11.5px] ${isChain === c ? "bg-hover text-fg" : "text-muted hover:text-fg"}`}
                aria-pressed={isChain === c}
                title={title}
                aria-label={text}
                onClick={() => {
                  setChain(c);
                  setFocus(null);
                  setPos({});
                }}
              >
                {icon} <span className="group-data-compact:hidden">{text}</span>
              </button>
            ))}
          </div>
          {!isChain && (
          <button
            className="btn-ghost py-1"
            disabled={!graph}
            onClick={() => setExpanded((e) => (e === "all" ? new Set() : "all"))}
            title={expanded === "all" ? "Show tables only (click a table to list its columns)" : "List the columns the SQL uses in every table"}
            aria-label={expanded === "all" ? "Tables only" : "All columns"}
          >
            {expanded === "all" ? <Rows3 size={13} /> : <Columns3 size={13} />} <span className="group-data-compact:hidden">{expanded === "all" ? "Tables only" : "All columns"}</span>
          </button>
          )}
          {Object.keys(pos).length > 0 && (
            <button className="btn-ghost py-1" onClick={() => setPos({})} title="Put moved tables back where the layout puts them">
              <span className="group-data-compact:hidden">Reset layout</span>
              <span className="hidden group-data-compact:inline">Reset</span>
            </button>
          )}
          <button className="btn-ghost py-1" onClick={fit} disabled={!lay} title="Fit the diagram to the window" aria-label="Fit">
            <Maximize2 size={13} /> <span className="group-data-compact:hidden">Fit</span>
          </button>
            </>
          )}
          <button className="btn-ghost py-1" onClick={refresh} disabled={load.status === "loading"} title="Trace the editor's current SQL again" aria-label="Refresh">
            <RefreshCw size={13} className={load.status === "loading" ? "animate-spin" : ""} /> <span className="group-data-compact:hidden">Refresh</span>
          </button>
          {!columnTab && (
          <button className="btn-ghost py-1" disabled={!graph} onClick={(e) => setMenu({ x: e.clientX, y: e.clientY + 8 })} aria-haspopup="menu" title="Export the diagram" aria-label="Export">
            <Download size={13} /> <span className="group-data-compact:hidden">Export</span> <ChevronDown size={11} />
          </button>
          )}
        </div>
      </div>
      {menu && (
        <Popover x={menu.x - 200} y={menu.y} onClose={() => setMenu(null)} className="w-56">
          {EXPORTS.map((e) => (
            <MenuItem key={e.format} label={e.label} hint={`.${e.ext}`} onClick={() => void doExport(e.format)} />
          ))}
          <MenuSeparator />
          <MenuItem
            icon={<ClipboardCopy size={13} />}
            label="Copy Mermaid"
            onClick={() => {
              setMenu(null);
              if (shown && lay) void copyText(toMermaid(shown, lay), "Mermaid diagram");
            }}
          />
        </Popover>
      )}
      {columnTab && (
        <div className="min-h-0 flex-1 overflow-auto bg-bg p-4 text-[12px]">
          {load.status === "loading" && (
            <div className="flex items-center justify-center gap-2 text-muted">
              <Loader2 size={15} className="animate-spin text-accent" /> Tracing lineage…
            </div>
          )}
          {load.status === "error" && <div className="text-danger">{load.message}</div>}
          {load.status === "ready" && !flow && <div className="text-muted">Column {ref.column?.node}.{ref.column?.column} is no longer in this SQL. Refresh the source lineage tab.</div>}
          {flow && (
            <div className="mx-auto w-max min-w-full space-y-4">
              <Flow f={flow} onShow={revealSql} onTrace={(node, column) => setFocus({ node, column })} top />
              {formula && flow.children.length > 0 && (
                <pre className="mx-auto max-w-3xl whitespace-pre-wrap break-words rounded bg-panel-2 px-2 py-1.5 font-mono text-[11.5px]">
                  {focus?.column} = {formula}
                </pre>
              )}
            </div>
          )}
        </div>
      )}
      <div ref={area} className={`relative min-h-0 flex-1 ${columnTab ? "hidden" : "flex"}`}>
        <div
          ref={box}
          className="relative min-h-0 min-w-0 flex-1 cursor-grab overflow-hidden bg-bg active:cursor-grabbing"
          onMouseDown={(e) => {
            if (e.button !== 0) return;
            const id = (e.target as Element).closest("[data-node]")?.getAttribute("data-node") ?? undefined;
            const n = id ? lay?.byId.get(id) : undefined;
            drag.current = n ? { x: e.clientX, y: e.clientY, vx: n.x, vy: n.y, moved: false, node: id } : { x: e.clientX, y: e.clientY, vx: view.x, vy: view.y, moved: false };
          }}
          onMouseMove={(e) => {
            const d = drag.current;
            if (!d) return;
            if (Math.abs(e.clientX - d.x) + Math.abs(e.clientY - d.y) > 3) d.moved = true;
            if (!d.moved) return;
            const node = d.node;
            if (node) {
              const nx = d.vx + (e.clientX - d.x) / view.k;
              const ny = d.vy + (e.clientY - d.y) / view.k;
              setPos((p) => ({ ...p, [node]: { x: Math.round(nx), y: Math.round(ny) } }));
            } else setView((v) => ({ ...v, x: d.vx + e.clientX - d.x, y: d.vy + e.clientY - d.y }));
          }}
          onMouseUp={(e) => {
            const d = drag.current;
            drag.current = null;
            if (d?.moved) return;
            const target = e.target as Element;
            const hit = target.closest("[data-node]");
            if (!hit) return setFocus(null);
            const node = hit.getAttribute("data-node")!;
            if (isChain) {
              // A table of the chain: its columns, in the column view.
              setChain(false);
              setPos({});
              setExpanded(new Set([node]));
              return setFocus({ node });
            }
            const column = target.closest("[data-col]")?.getAttribute("data-col") ?? undefined;
            // A column: trace it. The header (or "N columns"): show/hide the table's columns.
            if (column !== undefined) return setFocus((f) => (f && f.node === node && f.column === column ? null : { node, column }));
            // "+N unused columns" / "hide unused columns": list a table's other columns, or hide them again.
            if (target.closest("[data-more]")) return toggleFull(node);
            if (target.closest("[data-head]") || !hit.getAttribute("data-col")) toggleNode(node);
          }}
          onMouseLeave={() => (drag.current = null)}
        >
          {load.status === "loading" && (
            <div className="absolute inset-0 flex items-center justify-center gap-2 text-[12.5px] text-muted" role="status">
              <Loader2 size={15} className="animate-spin text-accent" /> Tracing lineage{check && conn ? ` and checking with ${conn.name}` : ""}…
            </div>
          )}
          {load.status === "error" && (
            <div className="absolute inset-0 flex items-center justify-center px-6 text-center text-[12.5px] text-danger" role="alert">
              {load.message}
            </div>
          )}
          {shown && lay && shown.nodes.length === 0 && combined.length === 0 && (
            <div className="absolute inset-0 flex items-center justify-center text-[12.5px] text-muted">No tables or columns found in this SQL.</div>
          )}
          {combined.length > 0 && !columnTab && (
            <div
              className="absolute left-2 top-2 z-10 max-w-[min(30rem,calc(100%-1rem))] rounded-md border border-line bg-panel p-2.5 text-[12px] shadow"
              role="note"
              onMouseDown={(e) => e.stopPropagation()}
              onMouseUp={(e) => e.stopPropagation()}
            >
              <div className="font-medium">{combined.length === 1 ? "A query over several connections isn't traced as a whole yet" : `${combined.length} queries over several connections aren't traced as a whole yet`}</div>
              <div className="mt-0.5 text-muted">Its parts run on their own connections, so each is traced there:</div>
              {combined
                .filter((s) => s.error)
                .map((s) => (
                  // A statement whose parts can't be read (a part not closed …) has no buttons: say why.
                  <div key={`e${s.start}`} className="mt-1 text-danger">
                    {s.error!.message}
                  </div>
                ))}
              <div className="mt-1.5 flex flex-wrap gap-1">
                {combined.flatMap((s) =>
                  s.parts.map((p) => {
                    // A MongoDB part isn't SQL: nothing to trace.
                    const notSql = !!p.connection && traitsOf(p.connection.kind).language !== "sql";
                    return (
                      <button
                        key={`${s.start}:${p.name}`}
                        className="btn-ghost border border-line py-0.5 text-[11.5px]"
                        disabled={!p.connection || notSql}
                        title={
                          !p.connection
                            ? (p.unknown ?? `No connection named ${p.reference}`)
                            : notSql
                              ? `Not traced: lineage traces SQL, and ${p.name} is a ${traitsOf(p.connection.kind).name} command`
                              : `Lineage of part ${p.name} on ${p.connection.name}, in a new tab`
                        }
                        onClick={() => tab && openPartLineage(tab, p)}
                      >
                        <Network size={11} /> {p.name} · {p.connection?.name ?? `${p.reference}?`}
                        {notSql && " (not traced)"}
                      </button>
                    );
                  }),
                )}
              </div>
            </div>
          )}
          {shown && lay && (
            <svg className="absolute inset-0 h-full w-full select-none" role="img" aria-label="Lineage diagram">
              <g transform={`translate(${view.x},${view.y}) scale(${view.k})`} dangerouslySetInnerHTML={{ __html: inner }} />
            </svg>
          )}
          {graph && lay && (
            <div
              className="absolute bottom-2 right-2 flex flex-col overflow-hidden rounded-md border border-line bg-panel shadow"
              role="group"
              aria-label="Diagram view controls"
              onMouseDown={(e) => e.stopPropagation()}
              onMouseUp={(e) => e.stopPropagation()}
            >
              <button className="flex h-7 w-7 items-center justify-center text-muted hover:bg-hover hover:text-fg" aria-label="Zoom in" title="Zoom in" onClick={() => zoomBy(1.25)}>
                <Plus size={14} />
              </button>
              <div className="border-t border-line px-0.5 py-0.5 text-center text-[9.5px] tabular-nums text-muted" aria-live="polite" title="Zoom">
                {Math.round(view.k * 100)}%
              </div>
              <button className="flex h-7 w-7 items-center justify-center border-t border-line text-muted hover:bg-hover hover:text-fg" aria-label="Zoom out" title="Zoom out" onClick={() => zoomBy(0.8)}>
                <Minus size={14} />
              </button>
              <button
                className="flex h-7 w-7 items-center justify-center border-t border-line text-muted hover:bg-hover hover:text-fg"
                aria-label={dir === "lr" ? "Lay out top to bottom" : "Lay out left to right"}
                title={dir === "lr" ? "Left to right now: switch to top to bottom (sources on top)" : "Top to bottom now: switch to left to right (sources on the left)"}
                onClick={() => setDir(dir === "lr" ? "tb" : "lr")}
              >
                {dir === "lr" ? <ArrowDown size={14} /> : <ArrowRight size={14} />}
              </button>
            </div>
          )}
          {graph && (
            <div className="pointer-events-none absolute bottom-2 left-2 flex gap-3 rounded-md border border-line bg-panel/90 px-2 py-1 text-[10.5px] text-muted">
              <Legend color={colors.muted} label="copied" />
              <Legend color={colors.accent} label="computed" />
              <Legend color={colors.accent} label="aggregated" width={2.6} />
              <Legend color={colors.warning} label="filter" dash="5 4" />
              <Legend color={colors.warning} label="join" dash="2 3" />
              <span>
                {isChain ? "· click a table for its column lineage" : "· click a table to list the columns the SQL uses, a column to trace it"} · drag a table to move it · {kbd("⌘")}+scroll to zoom
              </span>
            </div>
          )}
          {warnings.length > 0 && !showWarnings && !columnTab && (
            <button
              className="absolute right-2 top-2 flex items-center gap-1 rounded-md border border-warning/40 bg-panel px-2 py-1 text-[11.5px] text-warning shadow"
              onMouseDown={(e) => e.stopPropagation()}
              onMouseUp={(e) => e.stopPropagation()}
              onClick={() => setShowWarnings(true)}
            >
              <AlertTriangle size={12} /> {warnings.length} not traced{graph?.partial ? " · partial" : ""}
            </button>
          )}
        </div>
        {(focusNode || (showWarnings && warnings.length > 0)) && (
          <SplitHandle
            side="right"
            width={panelW}
            min={260}
            max={() => Math.max(260, (area.current?.getBoundingClientRect().width ?? 1200) - 240)}
            onChange={setPanelW}
            onCommit={(w) => localStorage.setItem(PANEL_KEY, String(w))}
            onReset={() => {
              setPanelW(PANEL_DEFAULT);
              localStorage.removeItem(PANEL_KEY);
            }}
            label="Resize lineage details"
          />
        )}
        {(focusNode || (showWarnings && warnings.length > 0)) && (
          <aside className="shrink-0 overflow-y-auto border-l border-line bg-panel p-3 text-[12px]" style={{ width: panelW }} aria-label="Lineage details">
            {focusNode && (
              <div className="space-y-2">
                <div className="flex items-start justify-between gap-2">
                  <div className="min-w-0">
                    <div className="truncate font-mono font-medium">
                      {focusNode.name}
                      {focus?.column !== undefined ? `.${focus.column}` : ""}
                    </div>
                    <div className="text-[11px] text-muted">{kindLabel(focusNode)}</div>
                  </div>
                  <div className="flex shrink-0 items-center">
                    <button
                      className="icon-btn h-6 w-6"
                      aria-label="Open this column's lineage in a new tab"
                      title="Open in a new tab"
                      onClick={() => tab && openColumnLineage(tab, focusNode.name, focus?.column)}
                    >
                      <ExternalLink size={12} />
                    </button>
                    <button className="icon-btn h-6 w-6" aria-label="Close details" onClick={() => setFocus(null)}>
                      <X size={12} />
                    </button>
                  </div>
                </div>
                {flow && (
                  <div className="overflow-x-auto pb-1">
                    <div className="mx-auto w-max min-w-full">
                      <Flow f={flow} onShow={revealSql} onTrace={(node, column) => setFocus({ node, column })} top />
                    </div>
                  </div>
                )}
                {formula && flow && flow.children.length > 0 && (
                  <div>
                    <div className="mb-1 text-[11px] font-medium uppercase tracking-wide text-muted">In database columns</div>
                    <pre className="whitespace-pre-wrap break-words rounded bg-panel-2 px-2 py-1.5 font-mono text-[11px]">
                      {focus?.column} = {formula}
                    </pre>
                  </div>
                )}
                {(focusCol?.span ?? focusNode.span) && (
                  <button className="btn-ghost border border-line py-1" onClick={() => revealSql(focusCol?.span ?? focusNode.span)}>
                    <TextCursorInput size={12} /> Show in SQL
                  </button>
                )}
              </div>
            )}
            {showWarnings && warnings.length > 0 && (
              <div className={`space-y-1 ${focusNode ? "mt-4 border-t border-line pt-3" : ""}`}>
                <div className="flex items-center justify-between">
                  <span className="text-[11px] font-medium uppercase tracking-wide text-muted">Not traced</span>
                  <button className="icon-btn h-6 w-6" aria-label="Hide warnings" onClick={() => setShowWarnings(false)}>
                    <X size={12} />
                  </button>
                </div>
                {warnings.map((w, i) => (
                  <button key={i} className="block w-full rounded px-1 py-0.5 text-left hover:bg-hover" onClick={() => revealSql(w.span)} disabled={!w.span}>
                    {w.message}
                  </button>
                ))}
              </div>
            )}
          </aside>
        )}
      </div>
    </div>
  );
}

function Legend({ color, label, dash, width = 1.4 }: { color: string; label: string; dash?: string; width?: number }) {
  return (
    <span className="flex items-center gap-1">
      <svg width="18" height="6" aria-hidden>
        <line x1="0" y1="3" x2="18" y2="3" stroke={color} strokeWidth={width} strokeDasharray={dash} />
      </svg>
      {label}
    </span>
  );
}

const VIA_TEXT = { direct: "copied", transform: "computed", aggregate: "aggregated" } as const;

/**
 * A column's lineage as a small top-down flow: the column, an arrow with the
 * expression (and the joins/filters where several inputs meet), then the
 * input columns side by side ("+"), each continuing down to its table.
 */
function Flow({ f, onShow, onTrace, top = false }: { f: FlowNode; onShow: (r?: { start: number; end: number }) => void; onTrace: (node: string, column?: string) => void; top?: boolean }) {
  const n = f.node;
  const kind = n.kind === "table" ? (n.written ? "table (written)" : "table") : n.kind === "cte" ? "CTE" : n.kind === "result" ? "result" : n.kind === "set_op" ? "union" : "subquery";
  const many = f.children.length > 1;
  return (
    <div className="flex flex-col items-center">
      {f.through.length > 0 && <div className="mb-0.5 text-[10px] text-muted">via {f.through.join(" → ")}</div>}
      <div
        className={`group max-w-[15rem] rounded-md border px-2 py-1 text-center ${top ? "border-accent bg-accent/10" : f.repeat ? "border-dashed border-line" : "border-line bg-panel-2"}`}
      >
        <button className="block max-w-full truncate font-mono text-[12px] font-semibold hover:underline" onClick={() => onShow(f.span)} disabled={!f.span} title="Show in SQL">
          {f.column ?? "*"}
        </button>
        <div className="flex items-center justify-center gap-1 text-[10.5px] text-muted">
          <span className="truncate" title={n.name}>
            {kind === "table" ? n.name : `${n.name} · ${kind}`}
          </span>
          {!top && !f.repeat && (
            <button className="opacity-0 hover:text-fg group-hover:opacity-100" title="Trace from this column" onClick={() => onTrace(n.id, f.column)}>
              ⤷
            </button>
          )}
        </div>
        {f.repeat && <div className="text-[10px] italic text-muted">shown above</div>}
      </div>
      {f.children.length > 0 && (
        <>
          <div className="h-2 w-px bg-line" />
          <div className="flex max-w-[22rem] flex-col items-center gap-0.5 rounded border border-line bg-panel px-1.5 py-1 text-center">
            {f.expr ? (
              <span className={`break-words font-mono text-[11px] ${f.via === "aggregate" ? "font-semibold text-accent" : "text-accent"}`}>{f.expr}</span>
            ) : (
              <span className="text-[10.5px] text-muted">{VIA_TEXT[f.via ?? "direct"]}</span>
            )}
            {f.conditions.map((c, i) => (
              <button key={i} className="break-words font-mono text-[10.5px] text-warning hover:underline" onClick={() => onShow(c.span)} disabled={!c.span} title="Show in SQL">
                {conditionText(c)}
              </button>
            ))}
          </div>
          <div className="h-2 w-px bg-line" />
          <div className="text-[9px] leading-none text-muted">▼</div>
          <div className="flex items-start">
            {f.children.map((c, i) => (
              <div key={i} className="flex items-start">
                {i > 0 && (
                  <div className="relative px-1 pt-4 text-[12px] font-semibold text-muted">
                    <span className="absolute inset-x-0 top-0 h-px bg-line" />+
                  </div>
                )}
                <div className="relative flex flex-col items-center pt-2">
                  {/* The bar where the arrows to several inputs meet. */}
                  {many && (
                    <span
                      className="absolute top-0 h-px bg-line"
                      style={i === 0 ? { left: "50%", right: 0 } : i === f.children.length - 1 ? { left: 0, right: "50%" } : { left: 0, right: 0 }}
                    />
                  )}
                  {many && <span className="absolute left-1/2 top-0 h-2 w-px bg-line" />}
                  <Flow f={c} onShow={onShow} onTrace={onTrace} />
                </div>
              </div>
            ))}
          </div>
        </>
      )}
    </div>
  );
}
