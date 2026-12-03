// Notebook tab: ordered SQL / Markdown cells bound to a connection.
//
// Every SQL cell runs under its own run key (`nb:{notebook}:{cell}`) so it
// keeps its own results, while all cells share one database session
// (`nb:{notebook}`), so temp tables and session settings carry across cells.

import { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useEvent } from "../../lib/hooks";
import {
  Code2,
  FileText,
  Loader2,
  PlayCircle,
  Plus,
  Square,
  Type,
  Workflow,
} from "lucide-react";
import { api, isTauri, toError } from "../../lib/api";
import type {
  CellKind,
  Notebook as NotebookT,
  NotebookCell,
} from "../../lib/types";
import { uid } from "../../lib/util";
import { useStore } from "../../store";
import { useJobs } from "../../jobsStore";
import { editorBridge } from "../../editorBridge";
import { ParamBar } from "../ParamBar";
import { paramNames, textualNames } from "../paramsExt";
import { ConnDot, EnvBadge } from "../ui";
import { OutputQueryTarget } from "../OutputChip";
import { resultsConnection } from "../../outputs";
import { cellDeps, type CellDeps } from "../../lib/dataflow";
import { Cell } from "./Cell";
import { cellKey, readsOutputsOutsideParts, waitForRun } from "./shared";
import { saveBeforeQuit } from "../../quit";

const SAVE_DELAY = 700;

export function NotebookView({
  tabId,
  notebookId,
  visible,
}: {
  tabId: string;
  notebookId: string;
  visible: boolean;
}) {
  const [nb, setNb] = useState<NotebookT | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState<"idle" | "pending" | "saving" | "failed">("idle");
  /** Why the last save failed (shown on "Not saved"). */
  const [saveError, setSaveError] = useState<string | null>(null);
  /** Edits not saved yet (waiting for the pause, being saved, or a save that failed). */
  const unsaved = useRef(false);
  const [focused, setFocused] = useState<string | null>(null);
  const [runningAll, setRunningAll] = useState(false);
  const stopAll = useRef(false);
  const saveTimer = useRef<ReturnType<typeof setTimeout>>();
  const latest = useRef<NotebookT | null>(null);
  const connections = useStore((s) => s.connections);
  const updateTab = useStore((s) => s.updateTab);
  const toast = useStore((s) => s.toast);
  // Subscribed (not read once) so Run all / Stop always reflects the cells' state.
  const anyRunning = useStore((s) =>
    Object.entries(s.runs).some(
      ([k, r]) => r.running && k.startsWith(`nb:${notebookId}:`),
    ),
  );

  useEffect(() => {
    let alive = true;
    api
      .getNotebook(notebookId)
      .then((n) => {
        if (!alive) return;
        setNb(n);
        latest.current = n;
      })
      .catch((e) => alive && setError(toError(e).message));
    return () => {
      alive = false;
    };
  }, [notebookId]);

  /** Save now. False when it failed (shown, and tried again later). */
  const flush = useCallback(async (): Promise<boolean> => {
    clearTimeout(saveTimer.current);
    const cur = latest.current;
    if (!cur) return true;
    unsaved.current = false;
    setSaving("saving");
    try {
      await api.saveNotebook(cur);
      // Edited while it saved: the newer notebook is saved next.
      const newer = latest.current !== cur;
      if (newer) unsaved.current = true;
      setSaving(newer ? "pending" : "idle");
      setSaveError(null);
      useStore.getState().setNotSaved(tabId, null);
      void useStore.getState().refreshNotebooks();
      return true;
    } catch (e) {
      // Not "Saved": the next edit, closing the tab or quitting tries again.
      unsaved.current = true;
      const message = toError(e).message;
      setSaving("failed");
      setSaveError(message);
      // Closing its tab asks (the store knows, not just this view).
      useStore.getState().setNotSaved(tabId, message);
      toast(`Notebook not saved: ${message}`, "error");
      return false;
    }
  }, [toast, tabId]);

  // Quitting the app saves what waits for the pause; one that fails again is
  // reported, and quitting asks before it is lost.
  useEffect(
    () =>
      saveBeforeQuit(async () => {
        if (unsaved.current && !(await flush())) throw new Error(`the notebook "${latest.current?.name ?? "Untitled"}" (${useStore.getState().notSaved[tabId] ?? "its save failed"})`);
      }),
    [flush, tabId],
  );

  // Tab closed: save, then release the shared session and cell results.
  useEffect(
    () => () => {
      if (unsaved.current) void flush();
      void api.closeTab(`nb:${notebookId}`).catch(() => {});
      for (const c of latest.current?.cells ?? [])
        void api.closeTab(cellKey(notebookId, c.id)).catch(() => {});
      // Their results are gone with the sessions: so are the cells' runs.
      useStore.getState().forgetRuns([], `nb:${notebookId}:`);
    },
    [flush, notebookId],
  );

  const update = useCallback(
    (fn: (n: NotebookT) => NotebookT) => {
      setNb((prev) => {
        if (!prev) return prev;
        const next = fn(prev);
        latest.current = next;
        return next;
      });
      unsaved.current = true;
      setSaving("pending");
      clearTimeout(saveTimer.current);
      saveTimer.current = setTimeout(() => void flush(), SAVE_DELAY);
    },
    [flush],
  );

  const updateCell = useCallback(
    (id: string, patch: Partial<NotebookCell>) =>
      update((n) => ({
        ...n,
        cells: n.cells.map((c) => (c.id === id ? { ...c, ...patch } : c)),
      })),
    [update],
  );

  // Record last-run summaries when cell jobs finish (subscribed once the notebook has loaded).
  const loaded = nb !== null;
  useEffect(() => {
    if (!loaded) return;
    return useStore.subscribe((s, prev) => {
      for (const c of latest.current?.cells ?? []) {
        const k = cellKey(notebookId, c.id);
        const r = s.runs[k];
        const p = prev.runs[k];
        if (r && p?.running && !r.running) {
          const failed = r.statements.find((x) => x.status === "error");
          const last = [...r.statements].reverse().find((x) => x.result);
          updateCell(c.id, {
            last_run: {
              finished_at: Date.now(),
              duration_ms: r.durationMs ?? 0,
              rows: last?.result?.total_rows ?? null,
              error: failed?.error?.message ?? null,
            },
          });
        }
      }
    });
  }, [loaded, notebookId, updateCell]);

  const connId = nb?.connection_id ?? null;
  const conn = connections.find((c) => c.id === connId);
  const outputNames = useStore((s) =>
    s.outputs
      .filter((o) => o.state !== "evicted")
      .map((o) => o.name ?? o.handle)
      .join("\u0000"),
  );
  // The cells as they were when typing paused: what reads every cell's
  // text (dependencies, parameters) works from these, not on each keystroke.
  const [settled, setSettled] = useState<NotebookCell[] | null>(null);
  const cells = nb?.cells;
  useEffect(() => {
    const t = setTimeout(() => setSettled(cells ?? null), settled ? 300 : 0);
    return () => clearTimeout(t);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- `settled` only picks the first delay
  }, [cells]);
  const deps = useMemo(() => (settled ? cellDeps(settled, outputNames ? outputNames.split("\u0000") : []) : {}), [settled, outputNames]);
  const runDependents = async (id: string) => {
    const order = latest.current?.cells ?? [];
    // The cells as they are now: one typed a moment ago (`results.x` added
    // before the pause updated `deps`) counts.
    const now = cellDeps(order, outputNames ? outputNames.split("\u0000") : []);
    const seen = new Set<string>();
    const walk = (x: string) => {
      for (const d of now[x]?.dependents ?? [])
        if (!seen.has(d)) {
          seen.add(d);
          walk(d);
        }
    };
    walk(id);
    for (const c of order) {
      if (!seen.has(c.id)) continue;
      const ok = await runCell(c);
      if (
        !ok ||
        useStore.getState().runs[cellKey(notebookId, c.id)]?.finishedStatus !==
          "success"
      )
        break;
    }
  };

  // Cells that read results.<name> default to the local Results (DuckDB)
  // connection: that is where they run, so the editor's completion, the AI
  // and the cell's connection label use it too.
  const readsOutputs = nb?.cells.some((c) => c.kind === "sql" && !c.connection_id && (deps[c.id]?.reads.length ?? 0) > 0) ?? false;
  const [resultsId, setResultsId] = useState<string | null>(null);
  useEffect(() => {
    if (readsOutputs && !resultsId) resultsConnection().then(setResultsId).catch(() => {});
  }, [readsOutputs, resultsId]);
  const cellConn = (c: NotebookCell) => {
    if (c.connection_id) return c.connection_id;
    if (c.kind === "sql" && (deps[c.id]?.reads.length ?? 0) > 0 && conn?.config.kind !== "duckdb" && resultsId) return resultsId;
    return connId;
  };

  const runCell = useCallback(
    async (c: NotebookCell, sqlOverride?: string) => {
      if (c.kind !== "sql") return false;
      const cid = c.connection_id ?? latest.current?.connection_id;
      if (!cid) {
        toast("Choose a connection for this notebook first", "error");
        return false;
      }
      const sql =
        sqlOverride ??
        editorBridge.get(cellKey(notebookId, c.id))?.state.doc.toString() ??
        c.source;
      if (!sql.trim()) return true;
      // Cells that read results.<name> run on the local Results connection
      // unless their connection is DuckDB already. A combined statement is
      // sent as is: it reads its parts and outputs in DuckDB wherever it runs.
      let target = cid;
      const kind = useStore.getState().connections.find((x) => x.id === cid)
        ?.config.kind;
      if (kind !== "duckdb" && (await readsOutputsOutsideParts(sql, kind ?? "postgres"))) {
        try {
          target = await resultsConnection();
        } catch (e) {
          toast(toError(e).message, "error");
          return false;
        }
      }
      const name = c.output_name?.trim() || null;
      // `:name` parameters come from the bar at the top of the notebook.
      const params = await useStore.getState().paramsFor(tabId, kind ?? "postgres", sql);
      if (!params) return false;
      const ok = await useStore
        .getState()
        .runSql(
          cellKey(notebookId, c.id),
          target,
          sql,
          0,
          `nb:${notebookId}`,
          name,
          params,
        );
      if (ok) await waitForRun(cellKey(notebookId, c.id));
      return ok;
    },
    [notebookId, tabId, toast],
  );

  // Parameters of every SQL cell, for the bar at the top (debounced).
  // Each cell is scanned on its own (an unclosed quote in one cell must not hide the next one's).
  const sqlSources = useMemo(
    () => JSON.stringify(settled?.filter((c) => c.kind === "sql" && (c.source.includes(":") || c.source.includes("&"))).map((c) => c.source) ?? []),
    [settled],
  );
  const nbKind = conn?.config.kind;
  useEffect(() => {
    if (!isTauri()) return;
    const t = setTimeout(() => {
      const sources: string[] = JSON.parse(sqlSources);
      Promise.all(sources.map((src) => api.sqlParameters(nbKind ?? "postgres", src)))
        .then((all) => useStore.getState().setParamNames(tabId, paramNames(all.flat()), textualNames(all.flat())))
        .catch(() => {});
    }, 250);
    return () => clearTimeout(t);
  }, [sqlSources, nbKind, tabId]);

  const runAll = async (fromIndex = 0) => {
    if (!latest.current) return;
    setRunningAll(true);
    stopAll.current = false;
    try {
      for (const c of latest.current.cells.slice(fromIndex)) {
        if (stopAll.current) break;
        if (c.kind !== "sql" || !c.source.trim()) continue;
        const ok = await runCell(c);
        const run = useStore.getState().runs[cellKey(notebookId, c.id)];
        if (!ok || run?.finishedStatus !== "success") break; // stop at the first failure
      }
    } finally {
      setRunningAll(false);
    }
  };

  const stop = () => {
    stopAll.current = true;
    for (const c of latest.current?.cells ?? [])
      void useStore.getState().cancelTab(cellKey(notebookId, c.id));
  };

  const addCell = (kind: CellKind, after?: string, source = "") => {
    const cell: NotebookCell = { id: uid(), kind, source };
    update((n) => {
      const i = after
        ? n.cells.findIndex((c) => c.id === after)
        : n.cells.length - 1;
      const cells = n.cells.slice();
      cells.splice(i + 1, 0, cell);
      return { ...n, cells };
    });
    setFocused(cell.id);
    setTimeout(() => editorBridge.focus(cellKey(notebookId, cell.id)), 30);
    return cell;
  };

  const removeCell = (id: string) => {
    void api.closeTab(cellKey(notebookId, id)).catch(() => {});
    // For good: a run of it still starting is stopped when it answers.
    useStore.getState().retireRunKeys([cellKey(notebookId, id)]);
    update((n) => ({ ...n, cells: n.cells.filter((c) => c.id !== id) }));
  };

  const moveCell = (id: string, d: -1 | 1) =>
    update((n) => {
      const i = n.cells.findIndex((c) => c.id === id);
      const j = i + d;
      if (i < 0 || j < 0 || j >= n.cells.length) return n;
      const cells = n.cells.slice();
      [cells[i], cells[j]] = [cells[j], cells[i]];
      return { ...n, cells };
    });

  // One set of handlers for every cell, stable across renders and reading
  // the notebook as it is when called: a cell that didn't change is not
  // rendered again while another one is typed in.
  const cellById = (id: string) => latest.current?.cells.find((x) => x.id === id);
  const indexOf = (id: string) => latest.current?.cells.findIndex((x) => x.id === id) ?? -1;
  const onFocusCell = useEvent((id: string) => setFocused(id));
  const onChangeCell = useEvent((id: string, patch: Partial<NotebookCell>) => updateCell(id, patch));
  const onRunCell = useEvent((id: string) => {
    const c = cellById(id);
    if (c) void runCell(c);
  });
  const onRunAdvanceCell = useEvent((id: string) => {
    const c = cellById(id);
    if (c) void runAndAdvance(c);
  });
  const onRunFrom = useEvent((id: string) => {
    const i = indexOf(id);
    if (i >= 0) void runAll(i);
  });
  const onDeleteCell = useEvent((id: string) => removeCell(id));
  const onMoveCell = useEvent((id: string, d: -1 | 1) => moveCell(id, d));
  const onAddBelow = useEvent((id: string, k: CellKind, sql?: string) => void addCell(k, id, sql));
  const cellIndexOf = useEvent((id: string) => indexOf(id) + 1);
  const onRunDependents = useEvent((id: string) => void runDependents(id));
  const handlers = useMemo<CellHandlers>(
    () => ({ onFocusCell, onChangeCell, onRunCell, onRunAdvanceCell, onRunFrom, onDeleteCell, onMoveCell, onAddBelow, cellIndexOf, onRunDependents }),
    [onFocusCell, onChangeCell, onRunCell, onRunAdvanceCell, onRunFrom, onDeleteCell, onMoveCell, onAddBelow, cellIndexOf, onRunDependents],
  );

  /** ⇧↵: run and move to the next cell (adds one at the end). */
  const runAndAdvance = async (c: NotebookCell) => {
    const cells = latest.current?.cells ?? [];
    const i = cells.findIndex((x) => x.id === c.id);
    const next = cells[i + 1];
    if (next) {
      setFocused(next.id);
      editorBridge.focus(cellKey(notebookId, next.id));
    } else addCell("sql", c.id);
    await runCell(c);
  };

  const setConnection = (id: string | null) => {
    void api.closeTab(`nb:${notebookId}`).catch(() => {}); // new connection → new shared session
    update((n) => ({ ...n, connection_id: id }));
  };

  const rename = (name: string) => {
    if (!name.trim()) return;
    update((n) => ({ ...n, name: name.trim() }));
    updateTab(tabId, { title: name.trim() });
  };

  if (error)
    return (
      <div
        className="p-6 text-[13px] text-danger"
        style={{ display: visible ? "block" : "none" }}
      >
        {error}
      </div>
    );
  if (!nb)
    return (
      <div
        className="flex h-full items-center justify-center text-muted"
        style={{ display: visible ? "flex" : "none" }}
      >
        <Loader2 size={18} className="animate-spin" />
      </div>
    );

  return (
    <div
      className="flex h-full min-h-0 flex-col"
      style={{ display: visible ? "flex" : "none" }}
    >
      <div
        className={`@container flex h-10 shrink-0 items-center gap-2 overflow-x-auto overflow-y-hidden border-b px-2 [&>*]:shrink-0 [&_button]:whitespace-nowrap ${conn?.env === "prod" ? "border-danger/50 bg-danger/5" : "border-line"}`}
      >
        <FileText size={14} className="text-muted" />
        <input
          className="w-44 rounded bg-transparent px-1 text-[13px] font-medium outline-none hover:bg-hover focus:bg-panel-2"
          defaultValue={nb.name}
          key={nb.id}
          aria-label="Notebook name"
          onBlur={(e) => rename(e.target.value)}
          onKeyDown={(e) =>
            e.key === "Enter" && (e.target as HTMLInputElement).blur()
          }
        />
        <div className="flex items-center gap-1.5 rounded-md border border-line bg-panel-2 pl-2">
          <ConnDot color={conn?.color} connected={conn?.connected} />
          <select
            className="h-7 max-w-[200px] bg-transparent pr-1 text-[12.5px] outline-none"
            aria-label="Notebook connection"
            value={connId ?? ""}
            onChange={(e) => setConnection(e.target.value || null)}
          >
            <option value="">No connection</option>
            {connections.map((c) => (
              <option key={c.id} value={c.id}>
                {c.name}
              </option>
            ))}
          </select>
        </div>
        {conn && <EnvBadge env={conn.env} />}
        <div className="mx-1 h-5 w-px bg-line" />
        {runningAll || anyRunning ? (
          <button className="btn-danger py-1" onClick={stop} title="Stop" aria-label="Stop">
            <Square size={12} fill="currentColor" /> <span className="@max-[640px]:hidden">Stop</span>
          </button>
        ) : (
          <button
            className="btn-primary py-1"
            onClick={() => void runAll()}
            disabled={!conn}
            title="Run all cells in order (stops at the first error)"
            aria-label="Run all"
          >
            <PlayCircle size={14} /> <span className="@max-[640px]:hidden">Run all</span>
          </button>
        )}
        <button
          className="btn-ghost py-1"
          onClick={() => addCell("sql", focused ?? undefined)}
          title="Add a SQL cell"
          aria-label="Add a SQL cell"
        >
          <Code2 size={13} /> <span className="@max-[640px]:hidden">SQL</span>
        </button>
        <button
          className="btn-ghost py-1"
          onClick={() => addCell("markdown", focused ?? undefined)}
          title="Add a text cell"
          aria-label="Add a text cell"
        >
          <Type size={13} /> <span className="@max-[640px]:hidden">Text</span>
        </button>
        <button
          className="btn-ghost py-1"
          disabled={!nb.cells.some((c) => c.kind === "sql" && c.source.trim())}
          title="Create a job with one step per SQL cell, each running after the cell above"
          aria-label="Create job"
          onClick={() => latest.current && void useJobs.getState().createFromNotebook(latest.current, tabId)}
        >
          <Workflow size={13} /> <span className="@max-[640px]:hidden">Create job</span>
        </button>
        <span className="ml-auto whitespace-nowrap pl-2 text-[11.5px] text-muted" aria-live="polite">
          {saving === "saving" ? (
            "Saving…"
          ) : saving === "pending" ? (
            "Edited"
          ) : saving === "failed" ? (
            <span className="text-danger" title={saveError ?? undefined}>
              Not saved
            </span>
          ) : (
            "Saved"
          )}
        </span>
      </div>
      <ParamBar tabId={tabId} kind={conn?.config.kind} />

      <div className="min-h-0 flex-1 overflow-auto bg-bg/40 px-4 py-4">
        <div className="mx-auto max-w-[1100px] space-y-3">
          {nb.cells.map((c, i) => (
            <CellSlot
              key={c.id}
              nbId={notebookId}
              cell={c}
              index={i}
              total={nb.cells.length}
              connectionId={cellConn(c)}
              notebookConnection={connId}
              focused={focused === c.id}
              deps={deps[c.id]}
              h={handlers}
            />
          ))}
          <div className="flex justify-center gap-2 pt-1 pb-10">
            <button
              className="btn-ghost border border-dashed border-line py-1"
              onClick={() => addCell("sql")}
            >
              <Plus size={13} /> SQL cell
            </button>
            <button
              className="btn-ghost border border-dashed border-line py-1"
              onClick={() => addCell("markdown")}
            >
              <Plus size={13} /> Text cell
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}

interface CellHandlers {
  onFocusCell: (id: string) => void;
  onChangeCell: (id: string, patch: Partial<NotebookCell>) => void;
  onRunCell: (id: string) => void;
  onRunAdvanceCell: (id: string) => void;
  onRunFrom: (id: string) => void;
  onDeleteCell: (id: string) => void;
  onMoveCell: (id: string, d: -1 | 1) => void;
  onAddBelow: (id: string, k: CellKind, sql?: string) => void;
  cellIndexOf: (id: string) => number;
  onRunDependents: (id: string) => void;
}

interface CellSlotProps {
  nbId: string;
  cell: NotebookCell;
  index: number;
  total: number;
  connectionId: string | null;
  notebookConnection: string | null;
  focused: boolean;
  deps?: CellDeps;
  h: CellHandlers;
}

/** One cell, rendered again only when what it shows changed (its own cell, place, connection, focus, dependencies). */
const CellSlot = memo(
  function CellSlot({ nbId, cell, index, total, connectionId, notebookConnection, focused, deps, h }: CellSlotProps) {
    const id = cell.id;
    // "Query with SQL" on an output in this cell adds a cell below it.
    const queryTarget = useCallback((sql: string) => h.onAddBelow(id, "sql", sql), [h, id]);
    return (
      <OutputQueryTarget.Provider value={queryTarget}>
        <Cell
          nbId={nbId}
          cell={cell}
          index={index}
          total={total}
          connectionId={connectionId}
          notebookConnection={notebookConnection}
          focused={focused}
          onFocus={() => h.onFocusCell(id)}
          onChange={(patch) => h.onChangeCell(id, patch)}
          onRun={() => h.onRunCell(id)}
          onRunAdvance={() => h.onRunAdvanceCell(id)}
          onRunFromHere={() => h.onRunFrom(id)}
          onDelete={() => h.onDeleteCell(id)}
          onMove={(d) => h.onMoveCell(id, d)}
          onAddBelow={(k) => h.onAddBelow(id, k)}
          deps={deps}
          cellIndexOf={h.cellIndexOf}
          onRunDependents={() => h.onRunDependents(id)}
        />
      </OutputQueryTarget.Provider>
    );
  },
  (a, b) =>
    a.cell === b.cell &&
    a.index === b.index &&
    a.total === b.total &&
    a.connectionId === b.connectionId &&
    a.notebookConnection === b.notebookConnection &&
    a.focused === b.focused &&
    a.nbId === b.nbId &&
    a.h === b.h &&
    // Recomputed objects: the same when what they say is.
    JSON.stringify(a.deps ?? null) === JSON.stringify(b.deps ?? null),
);
