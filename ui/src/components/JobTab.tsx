// Job editor tab, in three tabs. Runs: the last days as a grid of steps by
// day, failed days to resume. Steps: what the job does, as a diagram you can
// pan, zoom and drag (link steps by dragging a step's bottom handle onto
// another) with the selected step's settings beside it, or as a list.
// Schedule & Settings: when it runs, and the options most jobs never change.
import { useCallback, useEffect, useMemo, useRef, useState, type PointerEvent as ReactPointerEvent } from "react";
import { AlertTriangle, FileDown, ArrowDownToLine, CalendarClock, Copy, Database, Eye, List, Loader2, Maximize2, Play, PlayCircle, Plus, Square, Trash2, Workflow } from "lucide-react";
import { api, toError } from "../lib/api";
import { kbd, modalOpen } from "../lib/platform";
import type { RunParams, Job, JobEdge, JobNode } from "../lib/types";
import { NODE_H, NODE_W, actionSettings, addDownstream, addEdge, ancestors, cappedReads, descendants, edgeProblem, missingLinks, newNode, nodeStatus, readSql, rebaseClashes, rebaseDeleted, rebaseJob, removeEdge, removeNode, stepOrder, updateStep, upstreamOf } from "../lib/jobGraph";
import { isQueryTab, useStore } from "../store";
import { useJobs } from "../jobsStore";
import { openOutput, resultsConnection } from "../outputs";
import { SplitHandle } from "./SplitHandle";
import { MenuItem, MenuSeparator, Popover } from "./ui";
import { NodeCard } from "./job/NodeCard";
import { NodePanel } from "./job/NodePanel";
import { RunsView, DAY_RANGES, useJobRuns, useRunDays } from "./job/RunsView";
import { SettingsView } from "./job/SettingsView";
import { useJobParamNames, usesRunDate } from "./job/JobParams";
import { EDITOR_KEY, InfoTip, applyPatch, isResults, latestTab, type Patch } from "./job/shared";
import { saveBeforeQuit } from "../quit";

const SAVE_DELAY = 600;
const PANEL_KEY = "db.job.panel";
const PANEL_DEFAULT = 440;
const STEPS_VIEW_KEY = "db.job.stepsView";
const DAYS_KEY = "db.job.days";
type View = "runs" | "steps" | "settings";
/** Stands for the job while it loads (hooks run before it is there). */
const NO_JOB: Job = { id: "", name: "", nodes: [], edges: [], schedule: { enabled: false, mode: "daily", minutes: 60, at: "08:00", weekdays: [] }, created_at: 0, updated_at: 0 };
type Selection = { node: string } | { edge: JobEdge } | null;
type Menu = { x: number; y: number; node?: string; at?: { x: number; y: number } } | null;

export function JobTab({ tabId, jobId, visible }: { tabId: string; jobId: string; visible: boolean }) {
  const toast = useStore((s) => s.toast);
  const connections = useStore((s) => s.connections);
  const run = useJobs((s) => s.runs[jobId]);
  const taken = useTakenNames(jobId);
  // Running per the run's own events too (the job list can lag behind).
  // Running here, or in the background runner (Stop asks it to stop).
  const running = useJobs((s) => !!s.running[jobId] || s.runs[jobId]?.status === "running" || !!s.elsewhere[jobId]);
  const nextRunAt = useJobs((s) => s.jobs.find((j) => j.id === jobId)?.next_run_at ?? null);
  const [job, setJob] = useState<Job | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [save, setSave] = useState<{ state: "saved" | "pending" | "saving" | "error"; message?: string }>({ state: "saved" });
  const [sel, setSel] = useState<Selection>(null);
  // A run to show (its notification was clicked): the side panel shows the
  // job's runs, so no step stays selected.
  const runToShow = useJobs((s) => s.shownRun[jobId]);
  // Runs, Steps or Schedule & Settings: chosen once the runs are read (a
  // job that has run opens on Runs, one that never ran on Steps).
  const [view, setView] = useState<View | null>(null);
  const [stepsView, setStepsView] = useState<"diagram" | "list">(() => (localStorage.getItem(STEPS_VIEW_KEY) === "list" ? "list" : "diagram"));
  const [range, setRange] = useState(() => {
    const n = Number(localStorage.getItem(DAYS_KEY));
    return (DAY_RANGES as readonly number[]).includes(n) ? n : DAY_RANGES[0];
  });
  // A run asked for: Runs shows it.
  useEffect(() => {
    if (runToShow != null) setView("runs");
  }, [runToShow]);
  /** A step's run to show in Runs ("See in Runs"). */
  const [focus, setFocus] = useState<{ run: number; node: string } | null>(null);
  const [menu, setMenu] = useState<Menu>(null);
  const [cam, setCam] = useState({ x: 40, y: 30, k: 1 });
  const [link, setLink] = useState<{ from: string; x: number; y: number } | null>(null);
  const [panelW, setPanelW] = useState(() => Number(localStorage.getItem(PANEL_KEY)) || PANEL_DEFAULT);
  const box = useRef<HTMLDivElement>(null);
  const area = useRef<HTMLDivElement>(null);
  const latest = useRef<Job | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  /** Edits not saved yet (saved when the tab closes). */
  const dirty = useRef(false);
  /** The job as last loaded or saved: the version the edits here are based on. */
  const basis = useRef<Job | null>(null);
  /** The save under way: the next one waits for it (it is based on what it saves). */
  const saving = useRef<Promise<unknown>>(Promise.resolve());
  /** Ask whether to keep the edits here over a change made elsewhere. */
  const conflict = useRef<() => void>(() => {});
  /** The save sent and not answered yet: its edits aren't saved until it is. */
  const inFlight = useRef(false);
  /** The "changed elsewhere" dialog is open, or its "Keep my changes" is under way: one handles both signals (the change event and the refused save). */
  const asking = useRef(false);
  /** Bumped when the saved version is shown in place of the edits here: a save sent before doesn't come back to ask about edits already given up. */
  const shown = useRef(0);

  useEffect(() => {
    void useJobs.getState().init();
    // DuckDB steps run on the Results connection: make sure it exists (and is listed).
    void resultsConnection().catch(() => {});
    api
      .getJob(jobId)
      .then((j) => {
        latest.current = j;
        basis.current = j;
        setJob(j);
      })
      .catch((e) => setLoadError(toError(e).message));
    // Changed elsewhere (the assistant's update_job): show the saved version.
    const showSaved = () => {
      clearTimeout(timer.current);
      dirty.current = false;
      shown.current += 1;
      void api
        .getJob(jobId)
        .then((j) => {
          latest.current = j;
          basis.current = j;
          setJob(j);
          setSave({ state: "saved" });
        })
        .catch(() => {});
    };
    // Keep the edits made here: put on top of the version saved since
    // (never the older version of the job, which would undo the change made
    // elsewhere and turn SQL the assistant wrote before into the user's).
    const keepMine = async () => {
      try {
        // The save sent before the change elsewhere: its answer first (the
        // edits it carried are kept in `latest` either way).
        await saving.current;
        const theirs = await api.getJob(jobId);
        const base = basis.current;
        const mine = latest.current;
        if (!base || !mine) {
          asking.current = false;
          return showSaved();
        }
        const merged = rebaseJob(base, mine, theirs);
        const clashes = rebaseClashes(base, mine, theirs);
        const deleted = rebaseDeleted(base, mine, theirs);
        basis.current = theirs;
        latest.current = merged;
        dirty.current = true;
        setJob(merged);
        if (clashes.length)
          useStore
            .getState()
            .toast(`Changed elsewhere too, so its new version is kept: ${clashes.join(", ")}. Make your change to ${clashes.length > 1 ? "them" : "it"} again.`, "info");
        // Deleted elsewhere while edited here: said either way, never silently gone.
        const say = (list: JobNode[], text: (names: string, many: boolean) => string) =>
          list.length && useStore.getState().toast(text(list.map((n) => n.name).join(", "), list.length > 1), "info");
        say(deleted.kept, (names, many) => `Deleted elsewhere, kept here because you changed ${many ? "their" : "its"} SQL: ${names}. Delete ${many ? "them" : "it"} again if ${many ? "they" : "it"} should go.`);
        say(deleted.replaced, (names, many) => `Deleted elsewhere, and a step of ${many ? "their names" : "that name"} exists there now, so it is kept instead: ${names}. Make your change to ${many ? "them" : "it"} again.`);
        say(deleted.dropped, (names, many) => `Deleted elsewhere, so your changes to ${names} are gone. Add ${many ? "them" : "it"} again if needed.`);
        asking.current = false;
        await persistRef.current();
      } catch (e) {
        asking.current = false;
        setSave({ state: "error", message: toError(e).message });
      }
    };
    const ask = () => {
      // One dialog for both signals of the same change (the event and the
      // refused save): a second one would answer the first "no".
      if (asking.current) return;
      asking.current = true;
      // Saving over the change made elsewhere needs the click: closing the
      // dialog (Escape, or another dialog taking its place) shows its version.
      useStore.getState().askConfirm({
        title: "This job was changed elsewhere",
        reasons: [
          "The assistant (or another window) changed it, and you have changes to it that are not saved yet.",
          "Keep my changes: yours are saved on top of the new version. Cancel: the new version is shown, and your unsaved changes are lost.",
        ],
        confirmLabel: "Keep my changes",
        onConfirm: () => void keepMine(),
        onCancel: () => {
          asking.current = false;
          showSaved();
        },
      });
    };
    conflict.current = ask;
    const onChanged = (ev: Event) => {
      if ((ev as CustomEvent<{ id: string }>).detail?.id !== jobId) return;
      // A save under way carries edits that aren't saved yet: they count.
      if (!dirty.current && !inFlight.current) return showSaved();
      // Edits here not saved yet (the last moment's, or a save that failed):
      // the user chooses, rather than losing them without a word.
      clearTimeout(timer.current);
      ask();
    };
    window.addEventListener("db:job-changed", onChanged);
    return () => window.removeEventListener("db:job-changed", onChanged);
  }, [jobId]);

  const persist = useCallback(async () => {
    clearTimeout(timer.current);
    // One save at a time, each based on the version the one before saved.
    // The slot is taken before waiting: two calls waiting on the same save
    // would otherwise both send the same version, and the second would be
    // refused as "changed elsewhere".
    // Read before waiting: a Cancel meanwhile gave up the edits this save
    // would carry (`latest` may still hold them until the saved version loads).
    const gen = shown.current;
    const prev = saving.current;
    let done!: () => void;
    saving.current = new Promise<void>((r) => (done = r));
    try {
      await prev;
      if (gen !== shown.current) return false;
      const j = latest.current;
      if (!j) return true;
      // Nothing changed since the save before this one: already saved.
      if (!dirty.current && j === basis.current) return true;
      dirty.current = false;
      setSave({ state: "saving" });
      inFlight.current = true;
      const call = api.saveJob(j);
      try {
        // The job as saved: the app's version (which steps are the
        // assistant's, when it was saved), the base of the next save.
        const saved = await call;
        basis.current = saved;
        const next = latest.current === j ? saved : rebaseJob(j, latest.current ?? j, saved);
        latest.current = next;
        setJob(next);
        setSave({ state: dirty.current ? "pending" : "saved" });
        void useJobs.getState().refresh().catch(() => {});
        return true;
      } catch (e) {
        // The edits it carried were given up meanwhile (Cancel showed the saved version).
        if (gen !== shown.current) return false;
        // Still not saved: a change from elsewhere must not drop it, and closing the tab tries again.
        if (latest.current === j) dirty.current = true;
        const err = toError(e);
        // Saved elsewhere since this version was loaded: the user chooses.
        if (err.kind === "conflict") {
          dirty.current = true;
          setSave({ state: "error", message: err.message });
          conflict.current();
          return false;
        }
        setSave({ state: "error", message: err.message });
        return false;
      }
    } finally {
      inFlight.current = false;
      done();
    }
  }, []);
  const persistRef = useRef(persist);
  persistRef.current = persist;

  /** Change the job locally and save it shortly after. */
  const update = useCallback(
    (fn: (j: Job) => Job) => {
      const cur = latest.current;
      if (!cur) return;
      const next = fn(cur);
      if (next === cur) return;
      latest.current = next;
      dirty.current = true;
      setJob(next);
      setSave({ state: "pending" });
      clearTimeout(timer.current);
      timer.current = setTimeout(() => void persist(), SAVE_DELAY);
    },
    [persist],
  );
  // Save what's pending when the tab closes, and when the app quits.
  useEffect(() => () => void (dirty.current && persist()), [persist]);
  // A save that fails on quit is reported (quitting asks), unless its edits were given up meanwhile.
  useEffect(
    () =>
      saveBeforeQuit(async () => {
        if (dirty.current && !(await persist()) && dirty.current) throw new Error(`the job "${latest.current?.name ?? "Untitled"}"`);
      }),
    [persist],
  );

  const updateNode = useCallback(
    (id: string, patch: Patch<JobNode>) =>
      update((j) => {
        const n = j.nodes.find((x) => x.id === id);
        if (!n) return j;
        const p = typeof patch === "function" ? patch(n) : patch;
        return p ? updateStep(j, id, p) : j;
      }),
    [update],
  );

  // The tab title follows the job's name.
  const name = job?.name;
  useEffect(() => {
    if (name !== undefined) useStore.getState().updateTab(tabId, { title: name });
  }, [name, tabId]);

  // A finished run's results become the steps' last run (already saved by the app).
  useEffect(() => {
    if (!run || run.status === "running" || !latest.current) return;
    const done = new Map(run.nodes.map((r) => [r.node_id, r]));
    const next = { ...latest.current, nodes: latest.current.nodes.map((n) => (done.has(n.id) ? { ...n, last_run: done.get(n.id)! } : n)) };
    latest.current = next;
    setJob(next);
  }, [run]);

  const start = async (nodes?: string[], params?: RunParams) => {
    if (!(await persist())) return toast("Fix the job first: " + (save.message ?? "it could not be saved"), "error");
    await useJobs.getState().run(jobId, nodes, params);
  };

  // ---------------------------------------------------------------- canvas

  const toCanvas = (cx: number, cy: number) => {
    const r = box.current!.getBoundingClientRect();
    return { x: (cx - r.left - cam.x) / cam.k, y: (cy - r.top - cam.y) / cam.k };
  };

  const fit = useCallback(() => {
    const j = latest.current;
    const r = box.current?.getBoundingClientRect();
    if (!j || !r || !j.nodes.length) return;
    const minX = Math.min(...j.nodes.map((n) => n.x));
    const minY = Math.min(...j.nodes.map((n) => n.y));
    const maxX = Math.max(...j.nodes.map((n) => n.x + NODE_W));
    const maxY = Math.max(...j.nodes.map((n) => n.y + NODE_H));
    const k = Math.min(1.2, Math.max(0.3, Math.min((r.width - 80) / (maxX - minX), (r.height - 80) / (maxY - minY))));
    setCam({ k, x: (r.width - (maxX - minX) * k) / 2 - minX * k, y: (r.height - (maxY - minY) * k) / 2 - minY * k });
  }, []);
  const fitted = useRef(false);
  const diagramShown = visible && view === "steps" && stepsView === "diagram";
  useEffect(() => {
    if (job && diagramShown && !fitted.current) {
      fitted.current = true;
      requestAnimationFrame(fit);
    }
  }, [job, diagramShown, fit]);

  const onBackgroundDown = (e: ReactPointerEvent) => {
    if (e.button !== 0 || (e.target as HTMLElement).closest("[data-node],[data-edge]")) return;
    setSel(null);
    const start = { cx: e.clientX, cy: e.clientY, ...cam };
    const move = (ev: PointerEvent) => setCam((v) => ({ ...v, x: start.x + ev.clientX - start.cx, y: start.y + ev.clientY - start.cy }));
    const up = () => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
  };

  // The canvas (and `box`) exists once the job has loaded.
  const loaded = job !== null;
  useEffect(() => {
    const el = box.current;
    if (!el || !diagramShown) return;
    const wheel = (e: WheelEvent) => {
      e.preventDefault();
      const r = el.getBoundingClientRect();
      if (e.ctrlKey || e.metaKey) {
        setCam((v) => {
          const k = Math.min(2, Math.max(0.25, v.k * Math.exp(-e.deltaY / 300)));
          const px = e.clientX - r.left;
          const py = e.clientY - r.top;
          return { k, x: px - ((px - v.x) * k) / v.k, y: py - ((py - v.y) * k) / v.k };
        });
      } else setCam((v) => ({ ...v, x: v.x - e.deltaX, y: v.y - e.deltaY }));
    };
    el.addEventListener("wheel", wheel, { passive: false });
    return () => el.removeEventListener("wheel", wheel);
  }, [loaded, diagramShown]);

  const onNodeDown = (e: ReactPointerEvent, n: JobNode) => {
    if (e.button !== 0 || (e.target as HTMLElement).closest("[data-port],button,input,select")) return;
    e.stopPropagation();
    setSel({ node: n.id });
    const start = { cx: e.clientX, cy: e.clientY, x: n.x, y: n.y };
    let moved = false;
    const move = (ev: PointerEvent) => {
      const dx = (ev.clientX - start.cx) / cam.k;
      const dy = (ev.clientY - start.cy) / cam.k;
      if (!moved && Math.hypot(dx, dy) < 3) return;
      moved = true;
      const x = Math.round(start.x + dx);
      const y = Math.round(start.y + dy);
      const cur = latest.current;
      if (!cur) return;
      // Live position without saving on every move.
      latest.current = { ...cur, nodes: cur.nodes.map((m) => (m.id === n.id ? { ...m, x, y } : m)) };
      setJob(latest.current);
    };
    const up = () => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
      if (moved) update((j) => ({ ...j }));
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
  };

  /** Drag from a step's bottom handle onto another step: the second runs after the first. */
  const onPortDown = (e: ReactPointerEvent, n: JobNode) => {
    if (e.button !== 0) return;
    e.stopPropagation();
    e.preventDefault();
    const p = toCanvas(e.clientX, e.clientY);
    setLink({ from: n.id, ...p });
    const move = (ev: PointerEvent) => setLink({ from: n.id, ...toCanvas(ev.clientX, ev.clientY) });
    const up = (ev: PointerEvent) => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
      setLink(null);
      const target = (document.elementFromPoint(ev.clientX, ev.clientY) as HTMLElement | null)?.closest("[data-node]")?.getAttribute("data-node");
      const cur = latest.current;
      if (!cur) return;
      if (!target) {
        // Dropped on empty canvas: a new DuckDB step there, reading this one.
        const at = toCanvas(ev.clientX, ev.clientY);
        const from = cur.nodes.find((x) => x.id === n.id)!;
        if (Math.hypot(at.x - p.x, at.y - p.y) < 30) return;
        const node = newNode(cur, { name: `${from.name}_next`, sql: readSql([from.name]), x: Math.round(at.x - NODE_W / 2), y: Math.round(at.y) }, taken.keys());
        update((j) => ({ ...j, nodes: [...j.nodes, node], edges: [...j.edges, { from: n.id, to: node.id }] }));
        setSel({ node: node.id });
        return;
      }
      if (target === n.id) return;
      const problem = edgeProblem(cur, n.id, target);
      if (problem) return toast(problem, "info");
      update((j) => addEdge(j, n.id, target));
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
  };

  const deleteNode = useCallback(
    (id: string) => {
      const n = latest.current?.nodes.find((x) => x.id === id);
      if (!n) return;
      const go = () => {
        update((j) => removeNode(j, id));
        setSel(null);
      };
      // What the step holds, by its kind: a load or export step has no SQL of
      // its own, and still a target, a mode and before/after SQL to lose.
      const lost = actionSettings(n);
      if (n.kind !== "query" && n.sql.trim()) lost.push("its SQL");
      if (lost.length === 0) return go();
      useStore.getState().askConfirm({ title: `Delete step "${n.name}"?`, reasons: [`Removed from the job with its links: ${lost.join(", ")}.`], confirmLabel: "Delete", onConfirm: go });
    },
    [update],
  );

  // Delete / Backspace removes the selected step or link (not while typing).
  useEffect(() => {
    if (!visible) return;
    const key = (e: KeyboardEvent) => {
      if (e.key !== "Delete" && e.key !== "Backspace") return;
      if (modalOpen()) return;
      const t = e.target as HTMLElement;
      if (t.closest("input,textarea,select,.cm-editor,[contenteditable]")) return;
      if (!box.current?.contains(document.activeElement) && document.activeElement !== document.body) return;
      if (sel && "edge" in sel) {
        update((j) => removeEdge(j, sel.edge));
        setSel(null);
      } else if (sel && "node" in sel) deleteNode(sel.node);
    };
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  }, [visible, sel, update, deleteNode]);

  const addAt = (at: { x: number; y: number }, init: Partial<JobNode> = {}) => {
    const cur = latest.current;
    if (!cur) return;
    const node = newNode(cur, { connection_id: connections.find((c) => !isResults(c))?.id ?? null, ...init, x: Math.round(at.x), y: Math.round(at.y) }, taken.keys());
    update((j) => ({ ...j, nodes: [...j.nodes, node] }));
    setSel({ node: node.id });
  };

  const downstream = (id: string, kind: "query" | "load" | "export") => {
    const cur = latest.current;
    if (!cur) return;
    const r = addDownstream(cur, id, kind, {}, taken.keys());
    update(() => r.job);
    setSel({ node: r.id });
  };

  const duplicate = (id: string) => {
    const cur = latest.current;
    const n = cur?.nodes.find((x) => x.id === id);
    if (!cur || !n) return;
    const { id: _id, ...rest } = n;
    const copy = newNode(cur, { ...rest, name: n.name, x: n.x + 30, y: n.y + 30, last_run: null }, taken.keys());
    update((j) => ({ ...j, nodes: [...j.nodes, copy], edges: [...j.edges, ...upstreamOf(j, id).map((from) => ({ from, to: copy.id }))] }));
    setSel({ node: copy.id });
  };

  const selected = sel && "node" in sel ? job?.nodes.find((n) => n.id === sel.node) : undefined;
  const related = useMemo(() => {
    if (!job || !selected) return null;
    return { up: ancestors(job, selected.id), down: descendants(job, selected.id) };
  }, [job, selected]);
  const warnings = useMemo(() => (job ? missingLinks(job) : []), [job]);
  // Steps reading a query tab's output that stopped at its row limit or memory: they'd fail.
  const outputs = useStore((s) => s.outputs);
  const capped = useMemo(() => {
    const resultsId = connections.find((c) => c.config.kind === "duckdb" && c.config.options?.databrain_results === "1")?.id;
    return job ? cappedReads(job, outputs, resultsId) : [];
  }, [job, outputs, connections]);

  // Runs by day, and the job's `:name` parameters.
  const { runs, reload } = useJobRuns(jobId, run);
  const nodes = job?.nodes;
  const edges = job?.edges;
  const steps = useMemo(() => (nodes && edges ? stepOrder({ nodes, edges }) : []), [nodes, edges]);
  const days = useRunDays(runs, steps, range);
  const failedDays = days.filter((d) => d.failed && d.resume).length;
  const paramNames = useJobParamNames(job ?? NO_JOB);
  // The tab it opens on, once the runs are read.
  useEffect(() => {
    if (view === null && runs !== null) setView(runs.length ? "runs" : "steps");
  }, [view, runs]);

  if (loadError) return <div className="p-6 text-[13px] text-danger">{loadError}</div>;
  if (!job) {
    return (
      <div className="flex h-full items-center justify-center gap-2 text-muted">
        <Loader2 size={15} className="animate-spin text-accent" /> Opening job…
      </div>
    );
  }

  const byId = new Map(job.nodes.map((n) => [n.id, n]));
  const tab: View = view ?? "steps";
  // The step whose settings are shown: the one picked, else the first.
  const shownStep = selected ?? (sel && "edge" in sel ? undefined : steps[0]);
  /** Resume these runs (the days' failed runs), the oldest day first. */
  const resumeDays = async (ids: number[]) => {
    if (!(await persist())) return toast("Fix the job first: " + (save.message ?? "it could not be saved"), "error");
    if (ids.length === 1) await useJobs.getState().resume(jobId, ids[0]);
    else await useJobs.getState().resumeAll(jobId, ids);
  };
  /** The step's newest run, in Runs. */
  const showStepRun = (id: string) => {
    const r = (runs ?? []).find((x) => x.nodes.some((n) => n.node_id === id));
    if (r) setFocus({ run: r.id, node: id });
    setView("runs");
  };
  const openStep = (id: string) => {
    setSel({ node: id });
    setView("steps");
  };
  const edgePath = (a: JobNode, b: JobNode) => {
    const x1 = a.x + NODE_W / 2;
    const y1 = a.y + NODE_H;
    const x2 = b.x + NODE_W / 2;
    const y2 = b.y;
    const dy = Math.max(40, Math.abs(y2 - y1) / 2);
    return `M ${x1} ${y1} C ${x1} ${y1 + dy}, ${x2} ${y2 - dy}, ${x2} ${y2 - 6}`;
  };

  const tabButton = (v: View, text: string, badge?: number) => (
    <button
      role="tab"
      aria-selected={tab === v}
      className={`flex items-center gap-1.5 border-b-2 px-2.5 pb-2 pt-2.5 text-[12.5px] ${tab === v ? "border-accent font-medium text-fg" : "border-transparent text-muted hover:text-fg"}`}
      onClick={() => setView(v)}
    >
      {text}
      {!!badge && (
        <span className="rounded-full bg-danger px-1.5 text-[10.5px] font-semibold leading-4 text-white" aria-label={`${badge} days never loaded`}>
          {badge}
        </span>
      )}
    </button>
  );

  return (
    <div className="flex h-full min-h-0 flex-col bg-bg">
      <div className="flex h-10 shrink-0 items-center gap-2 border-b border-line bg-panel px-3 text-[12.5px]">
        <input
          className="w-56 min-w-0 rounded border border-transparent bg-transparent px-1.5 py-0.5 text-[13.5px] font-semibold hover:border-line focus:border-accent focus:outline-none"
          value={job.name}
          aria-label="Job name"
          onChange={(e) => update((j) => ({ ...j, name: e.target.value }))}
        />
        <SaveState save={save} />
        <div className="ml-auto flex items-center gap-2">
          {job.schedule.enabled && nextRunAt && (
            <span className="flex items-center gap-1 text-[11.5px] text-muted">
              <CalendarClock size={12} /> Next run {new Date(nextRunAt).toLocaleString(undefined, { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" })}
            </span>
          )}
          {running ? (
            <button className="btn-ghost py-1 text-danger" onClick={() => void useJobs.getState().cancel(jobId)}>
              <Square size={12} /> Stop
            </button>
          ) : (
            <button className="btn-primary py-1" onClick={() => void start()} disabled={!job.nodes.length}>
              <Play size={13} /> Run now
            </button>
          )}
        </div>
      </div>
      <div className="flex shrink-0 gap-1 border-b border-line bg-panel px-3" role="tablist" aria-label="Job">
        {tabButton("runs", "Runs", failedDays)}
        {tabButton("steps", "Steps")}
        {tabButton("settings", "Schedule & Settings")}
      </div>
      {tab === "runs" && (
        <div className="min-h-0 flex-1 overflow-y-auto" role="tabpanel" aria-label="Runs">
          <RunsView
            job={job}
            steps={steps}
            runs={runs}
            days={days}
            range={range}
            onRange={(n) => {
              setRange(n);
              localStorage.setItem(DAYS_KEY, String(n));
            }}
            running={running}
            runDateUsed={usesRunDate(paramNames)}
            onResume={(ids) => void resumeDays(ids)}
            onRunWith={(params) => void start(undefined, params)}
            onRunNow={() => void start()}
            onOpenStep={openStep}
            reload={reload}
            focus={focus}
          />
        </div>
      )}
      {tab === "settings" && (
        <div className="min-h-0 flex-1 overflow-y-auto" role="tabpanel" aria-label="Schedule & Settings">
          <SettingsView job={job} nextRunAt={nextRunAt} paramNames={paramNames} onChange={(patch) => update((j) => applyPatch(j, patch))} onRunWith={(params) => void start(undefined, params)} />
        </div>
      )}
      {tab === "steps" && (
        <div className="flex h-10 shrink-0 items-center gap-1 border-b border-line bg-panel px-3 text-[12.5px]">
          <button
            className="btn-ghost py-1"
            onClick={() =>
              stepsView === "diagram" && box.current
                ? addAt(toCanvas(box.current.getBoundingClientRect().left + 60, box.current.getBoundingClientRect().top + 40))
                : addAt({ x: 40, y: Math.max(0, ...job.nodes.map((n) => n.y + NODE_H + 60)) })
            }
          >
            <Plus size={13} /> Add step
          </button>
          {stepsView === "diagram" && (
            <button className="btn-ghost py-1" onClick={fit} title="Fit to window">
              <Maximize2 size={13} /> Fit
            </button>
          )}
          <div className="ml-auto flex overflow-hidden rounded-md border border-line" role="group" aria-label="Show the steps as">
            {(
              [
                ["diagram", "Diagram", <Workflow key="d" size={12} />],
                ["list", "List", <List key="l" size={12} />],
              ] as const
            ).map(([v, text, icon]) => (
              <button
                key={v}
                aria-pressed={stepsView === v}
                className={`flex items-center gap-1 px-2.5 py-1 text-[12px] ${stepsView === v ? "bg-hover text-fg" : "bg-panel-2 text-muted hover:text-fg"}`}
                onClick={() => {
                  setStepsView(v);
                  localStorage.setItem(STEPS_VIEW_KEY, v);
                }}
              >
                {icon} {text}
              </button>
            ))}
          </div>
        </div>
      )}
      {tab === "steps" && stepsView === "list" && (
        <div className="min-h-0 flex-1 overflow-y-auto" role="tabpanel" aria-label="Steps">
          <ol className="mx-auto max-w-3xl space-y-3 p-4" aria-label="Steps in order">
            {steps.map((n, i) => (
              <li key={n.id} id={`step-card-${n.id}`} className={`rounded-lg border bg-panel text-[12px] ${nodeStatus(n, run)?.status === "error" ? "border-danger/60" : "border-line"}`} aria-label={`Step ${i + 1}: ${n.name}`}>
                <NodePanel
                  job={job}
                  taken={taken}
                  node={n}
                  status={nodeStatus(n, run)}
                  running={running}
                  onChange={(patch) => updateNode(n.id, patch)}
                  onRun={() => void start([n.id])}
                  onSelect={(id) => document.getElementById(`step-card-${id}`)?.scrollIntoView?.({ block: "start" })}
                  onDelete={() => deleteNode(n.id)}
                  onShowRun={() => showStepRun(n.id)}
                />
              </li>
            ))}
          </ol>
          {job.nodes.length === 0 && <div className="py-16 text-center text-muted">No steps yet: Add step.</div>}
        </div>
      )}
      {tab === "steps" && stepsView === "diagram" && (
      <div ref={area} className="relative flex min-h-0 flex-1" role="tabpanel" aria-label="Steps">
        <div
          ref={box}
          tabIndex={0}
          className="relative min-w-0 flex-1 cursor-grab overflow-hidden outline-none active:cursor-grabbing"
          style={{ backgroundImage: "radial-gradient(var(--border) 1px, transparent 1px)", backgroundSize: `${20 * cam.k}px ${20 * cam.k}px`, backgroundPosition: `${cam.x}px ${cam.y}px` }}
          onPointerDown={onBackgroundDown}
          onContextMenu={(e) => {
            if ((e.target as HTMLElement).closest("[data-node]")) return;
            e.preventDefault();
            setMenu({ x: e.clientX, y: e.clientY, at: toCanvas(e.clientX, e.clientY) });
          }}
          aria-label="Job steps"
        >
          <div className="absolute left-0 top-0 origin-top-left" style={{ transform: `translate(${cam.x}px, ${cam.y}px) scale(${cam.k})` }}>
            <svg className="pointer-events-none absolute left-0 top-0 overflow-visible" width={1} height={1}>
              <defs>
                <marker id={`arrow-${tabId}`} viewBox="0 0 10 10" refX="8" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse">
                  <path d="M 0 0 L 10 5 L 0 10 z" fill="var(--muted)" />
                </marker>
                <marker id={`arrow-on-${tabId}`} viewBox="0 0 10 10" refX="8" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse">
                  <path d="M 0 0 L 10 5 L 0 10 z" fill="var(--accent)" />
                </marker>
              </defs>
              {job.edges.map((e) => {
                const a = byId.get(e.from);
                const b = byId.get(e.to);
                if (!a || !b) return null;
                const isSel = !!sel && "edge" in sel && sel.edge.from === e.from && sel.edge.to === e.to;
                const on = isSel || (selected && (e.to === selected.id || e.from === selected.id || (related?.up.has(e.to) ?? false) || (related?.down.has(e.from) ?? false)));
                const d = edgePath(a, b);
                return (
                  <g key={`${e.from}>${e.to}`}>
                    <path
                      data-edge
                      d={d}
                      fill="none"
                      stroke="transparent"
                      strokeWidth={14}
                      className="pointer-events-auto cursor-pointer"
                      onPointerDown={(ev) => {
                        ev.stopPropagation();
                        setSel({ edge: e });
                        box.current?.focus();
                      }}
                      onContextMenu={(ev) => {
                        ev.preventDefault();
                        ev.stopPropagation();
                        update((j) => removeEdge(j, e));
                      }}
                    >
                      <title>{`${a.name} → ${b.name} · click, then Delete to remove (or right-click)`}</title>
                    </path>
                    <path d={d} fill="none" stroke={on ? "var(--accent)" : "var(--muted)"} strokeWidth={isSel ? 2.6 : on ? 2 : 1.4} markerEnd={`url(#${on ? `arrow-on-${tabId}` : `arrow-${tabId}`})`} opacity={on || !selected ? 1 : 0.45} />
                  </g>
                );
              })}
              {link && byId.get(link.from) && (
                <path d={`M ${byId.get(link.from)!.x + NODE_W / 2} ${byId.get(link.from)!.y + NODE_H} L ${link.x} ${link.y}`} stroke="var(--accent)" strokeWidth={1.6} strokeDasharray="5 4" fill="none" />
              )}
            </svg>
            {job.nodes.map((n) => (
              <NodeCard
                key={n.id}
                node={n}
                status={nodeStatus(n, run)}
                selected={selected?.id === n.id}
                dim={!!selected && selected.id !== n.id && !related?.up.has(n.id) && !related?.down.has(n.id)}
                role={selected && related?.up.has(n.id) ? "upstream" : selected && related?.down.has(n.id) ? "downstream" : undefined}
                linking={!!link && link.from !== n.id}
                onPointerDown={(e) => onNodeDown(e, n)}
                onPortDown={(e) => onPortDown(e, n)}
                onStop={() => void useJobs.getState().cancelStep(jobId, n.id)}
                onContextMenu={(e) => {
                  e.preventDefault();
                  e.stopPropagation();
                  setSel({ node: n.id });
                  setMenu({ x: e.clientX, y: e.clientY, node: n.id });
                }}
              />
            ))}
          </div>
          {job.nodes.length === 0 && (
            <div className="pointer-events-none absolute inset-0 flex items-center justify-center text-[12.5px] text-muted">Right-click to add a step</div>
          )}
          <div className="absolute bottom-2 left-2 flex items-center gap-1 rounded-md border border-line bg-panel/90 px-2 py-1 text-[10.5px] text-muted" onPointerDown={(e) => e.stopPropagation()}>
            How to edit <InfoTip text={`Drag a step's ● handle onto another step to run it after. Right-click a step to add steps after it, or the diagram to add one there. Drag steps to move them; ${kbd("⌘")}+scroll zooms.`} />
          </div>
          {warnings.length + capped.length > 0 && (
            <div className="absolute right-2 top-2 max-w-sm space-y-1">
              {capped.map((w) => (
                <div
                  key={`capped:${w.node}:${w.reads}`}
                  role="alert"
                  className="flex w-full items-start gap-1.5 rounded-md border border-warning/40 bg-panel px-2 py-1 text-[11.5px] text-warning shadow"
                >
                  <AlertTriangle size={12} className="mt-0.5 shrink-0" />
                  <span>
                    {byId.get(w.node)?.name} reads results.{w.reads}, which holds only its first {w.rows.toLocaleString()} rows (a row limit or the memory a
                    result may keep): the step fails before it runs. Run that query without a row limit first.
                  </span>
                </div>
              ))}
              {warnings.map((w) => (
                <button
                  key={`${w.node}:${w.reads}`}
                  className="flex w-full items-center gap-1.5 rounded-md border border-warning/40 bg-panel px-2 py-1 text-left text-[11.5px] text-warning shadow"
                  onPointerDown={(e) => e.stopPropagation()}
                  onClick={() => update((j) => addEdge(j, w.reads, w.node))}
                  title="Link them so it runs after the step it reads"
                >
                  <AlertTriangle size={12} className="shrink-0" />
                  <span className="truncate">
                    {byId.get(w.node)?.name} reads results.{byId.get(w.reads)?.name} but doesn't run after it · Link
                  </span>
                </button>
              ))}
            </div>
          )}
        </div>
        <SplitHandle
          side="right"
          width={panelW}
          min={300}
          max={() => Math.max(300, (area.current?.getBoundingClientRect().width ?? 1200) - 260)}
          onChange={setPanelW}
          onCommit={(w) => localStorage.setItem(PANEL_KEY, String(w))}
          onReset={() => {
            setPanelW(PANEL_DEFAULT);
            localStorage.removeItem(PANEL_KEY);
          }}
          label="Resize step panel"
        />
        <aside className="shrink-0 overflow-y-auto border-l border-line bg-panel text-[12px]" style={{ width: panelW }} aria-label="Step details">
          {shownStep ? (
            <NodePanel
              key={shownStep.id}
              job={job}
              taken={taken}
              node={shownStep}
              status={nodeStatus(shownStep, run)}
              running={running}
              onChange={(patch) => updateNode(shownStep.id, patch)}
              onRun={() => void start([shownStep.id])}
              onSelect={(id) => setSel({ node: id })}
              onDelete={() => deleteNode(shownStep.id)}
              onShowRun={() => showStepRun(shownStep.id)}
            />
          ) : (
            <div className="p-4 text-muted">{job.nodes.length ? "Click a step to change it." : "No steps yet: Add step, or right-click the diagram."}</div>
          )}
        </aside>
      </div>
      )}
      {menu && (
        <Popover x={menu.x} y={menu.y} onClose={() => setMenu(null)} className="w-max max-w-[calc(100vw-16px)]">
          {menu.node ? (
            <>
              {["running", "waiting"].includes(nodeStatus(byId.get(menu.node)!, run)?.status ?? "") ? (
                <MenuItem icon={<Square size={12} />} label="Stop this step" danger onClick={() => (setMenu(null), void useJobs.getState().cancelStep(jobId, menu.node!))} />
              ) : (
                <MenuItem icon={<Play size={13} />} label="Run this step" disabled={running} onClick={() => (setMenu(null), void start([menu.node!]))} />
              )}
              <MenuItem
                icon={<PlayCircle size={13} />}
                label="Run from here"
                hint="this step and everything downstream"
                disabled={running}
                onClick={() => (setMenu(null), void start([menu.node!, ...descendants(job, menu.node!)]))}
              />
              <MenuSeparator />
              <div className="px-2.5 pb-0.5 pt-1 text-[10.5px] uppercase tracking-wide text-muted">Add a step after this one that…</div>
              <MenuItem icon={<Database size={13} />} label="Queries this output" hint="DuckDB" onClick={() => (setMenu(null), downstream(menu.node!, "query"))} />
              <MenuItem icon={<ArrowDownToLine size={13} />} label="Loads it into a connection" onClick={() => (setMenu(null), downstream(menu.node!, "load"))} />
              <MenuItem icon={<FileDown size={13} />} label="Saves it to a file" hint="CSV, Parquet, JSON" onClick={() => (setMenu(null), downstream(menu.node!, "export"))} />
              <OutputMenuItem jobId={jobId} node={byId.get(menu.node)!} onDone={() => setMenu(null)} />
              <MenuSeparator />
              <MenuItem icon={<Copy size={13} />} label="Duplicate" onClick={() => (setMenu(null), duplicate(menu.node!))} />
              <MenuItem icon={<Trash2 size={13} />} label="Delete step" danger onClick={() => (setMenu(null), deleteNode(menu.node!))} />
            </>
          ) : (
            <>
              <MenuItem icon={<Plus size={13} />} label="Add step here" onClick={() => (setMenu(null), addAt(menu.at!))} />
              <MenuItem icon={<Database size={13} />} label="Add DuckDB step here" hint="reads outputs of other steps" onClick={() => (setMenu(null), addAt(menu.at!, { connection_id: null }))} />
              <QueryTabItems
                onPick={(t) => {
                  setMenu(null);
                  addAt(menu.at!, { name: t.title.toLowerCase(), sql: t.sql, connection_id: t.connection_id ?? null });
                }}
              />
            </>
          )}
        </Popover>
      )}
    </div>
  );
}

/**
 * Output names used outside this job (lowercase → who uses it): other jobs'
 * steps and named outputs of query tabs and notebooks.
 */
function useTakenNames(jobId: string): Map<string, string> {
  const jobs = useJobs((s) => s.jobs);
  const outputs = useStore((s) => s.outputs);
  const tabs = useStore((s) => s.tabs);
  return useMemo(() => {
    const m = new Map<string, string>();
    for (const o of outputs) {
      if (!o.name || o.tab_id.startsWith("job:")) continue;
      const tab = tabs.find((t) => t.id === o.tab_id);
      m.set(o.name.toLowerCase(), o.tab_id.startsWith("nb:") ? `output ${o.handle} of a notebook cell` : `output ${o.handle}${tab ? ` of "${tab.title}"` : ""}`);
    }
    for (const j of jobs) if (j.id !== jobId) for (const n of j.step_names ?? []) m.set(n.toLowerCase(), `step "${n}" of job "${j.name}"`);
    return m;
  }, [jobs, outputs, tabs, jobId]);
}

function SaveState({ save }: { save: { state: string; message?: string } }) {
  if (save.state === "error")
    return (
      <span className="flex min-w-0 items-center gap-1 truncate text-[11.5px] text-danger" title={save.message}>
        <AlertTriangle size={12} className="shrink-0" /> Not saved: {save.message}
      </span>
    );
  return <span className="text-[11px] text-muted">{save.state === "saved" ? "Saved" : "Saving…"}</span>;
}

/** Open query tabs, to start a step from one (its connection and SQL). */
function QueryTabItems({ onPick }: { onPick: (t: { title: string; sql: string; connection_id?: string | null }) => void }) {
  // Select the stable array and filter outside the selector (a new array per call loops in zustand 5).
  const all = useStore((s) => s.tabs);
  const tabs = useMemo(() => all.filter(isQueryTab).filter((t) => t.sql.trim()), [all]);
  if (!tabs.length) return null;
  return (
    <>
      <MenuSeparator />
      <div className="px-3 pb-0.5 pt-1 text-[10.5px] uppercase tracking-wide text-muted">From a query tab</div>
      {tabs.slice(0, 12).map((t) => (
        <MenuItem key={t.id} label={t.title} hint={t.sql.trim().split("\n")[0].slice(0, 40)} onClick={() => onPick(latestTab(t))} />
      ))}
    </>
  );
}

function OutputMenuItem({ jobId, node, onDone }: { jobId: string; node: JobNode; onDone: () => void }) {
  const o = useStore((s) => s.outputs.find((x) => x.tab_id === EDITOR_KEY(jobId, node.id) && x.active && x.state !== "evicted"));
  return <MenuItem icon={<Eye size={13} />} label="View output" hint={o ? `results.${node.name}` : "run the step first"} disabled={!o} onClick={() => (onDone(), o && void openOutput(o))} />;
}
