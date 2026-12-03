import { beforeEach, describe, expect, it, vi } from "vitest";
import type { EditTarget, JobEvent, OutputInfo, RunRequest, SavedQuery } from "./lib/types";
import { emptyEdits, setCell } from "./lib/gridEdits";

// Fake backend: run_query emits the job's events *before* resolving, like a
// warm session finishing a fast statement before the IPC response arrives.
let jobSeq = 0;
let emitBeforeResolve = true;
const cancelResult = { value: false };
let handler: ((e: JobEvent) => void) | null = null;
const out = (handle: string, tab: string, index: number, extra: Record<string, unknown> = {}) =>
  ({ handle, tab_id: tab, statement_index: index, active: true, state: "on_disk", result_id: `res-${handle}`, sql: `select ${index}`, columns: [], rows: 3, truncated: false, bytes: 10, created_at: 1, ...extra }) as unknown as OutputInfo;
let outputs: OutputInfo[] = [];
const deleted: string[] = [];
const savedNotebooks: Record<string, unknown>[] = [];
/** While set, run_query waits for it (a slow connect). */
let gate: Promise<void> | null = null;
const cancelled: string[] = [];
const closedTabs: string[] = [];
const reran: string[] = [];
/** pin_output calls (adding a result must make none). */
const pins: [string, boolean][] = [];
/** loadOutput fails while set. */
let loadFails = false;
/** What run_query was asked. */
const ran: RunRequest[] = [];
/** run_query asks for the production confirmation first while set. */
let needsConfirm = false;
/** How the next refresh of one result (rerun_output) ends. */
let rerunStatus: "success" | "error" = "success";
/** Inside the desktop app (`isTauri`): file checks, settings and transaction re-reads run. */
const tauri = { on: false };
/** Whether a run ends with a transaction open (`job_finished.in_transaction`). */
let inTx = false;
/** COMMIT / ROLLBACK fails while set; what the server says after it. */
let txFail = false;
let txState = false;
const txEnds: [string, string, boolean][] = [];
/** Saved queries (`save_query` stores, `list_saved_queries` lists); a save waits for `saveGate`. */
let savedList: Record<string, unknown>[] = [];
let saveGate: Promise<void> | null = null;
/** Files on disk by path; a write waits for `writeGate`, and is refused as changed on disk while `writeConflict`. */
let disk: Record<string, { path: string; text: string; mtime_ms: number }> = {};
let writeGate: Promise<void> | null = null;
let writeConflict = false;
const writes: { path: string; text: string; expected: number | null }[] = [];

vi.mock("./lib/api", () => ({
  isTauri: () => tauri.on,
  announceSshHostKey: () => {},
  toError: (e: unknown) => (e && typeof e === "object" && "message" in e ? { kind: "internal", ...e } : { kind: "internal", message: String(e) }),
  onJobEvent: async () => () => {},
  onAuthEvent: async () => () => {},
  api: {
    // One combined statement after `select 1;\n`: parts `a` (on pg) and `b`.
    combinedParts: async (_kind: string, text: string) => {
      const start = text.indexOf("with");
      if (start < 0) return [];
      const body = (s: string, name: string) => {
        const b = text.indexOf(s);
        return { name, reference: "pg", body_start: b, body_end: b + s.length, inner_start: b + 4, inner_end: b + s.length - 1, sql: s.slice(4, -1).trim(), connection: { id: "pg", name: "Sales PG" }, unknown: null };
      };
      return [{ start, end: text.length, parts: [body("(@pg select 1)", "a"), body("(@pg select 2)", "b")], error: null, loose: false }];
    },
    runQuery: async (req: RunRequest) => {
      ran.push(req);
      if (gate) await gate;
      if (needsConfirm && !req.confirmed) return { status: "needs_confirmation", reasons: ["Production connection"], statements: [] };
      // A refusal before the run, of the script's second statement (after "select 1;\n").
      if (req.sql.includes("delete")) {
        const start = req.base_offset + 10;
        throw { kind: "invalid", message: "Part `a` must only read", position: 16, statement: { index: 1, start, end: req.base_offset + req.sql.length } };
      }
      const job_id = `job-${++jobSeq}`;
      // What ran: `:v` bound to a longer value.
      const sql = req.sql.replace(":v", "'a long value'");
      const plan = { index: 0, sql, start: req.base_offset, end: req.base_offset + req.sql.length, classification: { kind: "read", missing_where: false, keyword: "SELECT" } };
      if (emitBeforeResolve) {
        const t = req.tab_id;
        handler?.({ type: "statement_started", job_id, tab_id: t, index: 0, sql: req.sql });
        handler?.({ type: "statement_finished", job_id, tab_id: t, index: 0, result: null, output: null, rows_affected: 0, duration_ms: 1, notices: [] });
        handler?.({ type: "job_finished", job_id, tab_id: t, status: "success", duration_ms: 1, in_transaction: inTx });
      }
      return { status: "started", job_id, statements: [plan] };
    },
    endTransaction: async (conn: string, tab: string, commit: boolean) => {
      txEnds.push([conn, tab, commit]);
      if (txFail) throw { kind: "connection", message: "connection lost" };
      return false;
    },
    transactionState: async () => txState,
    setAutoCommit: async () => {},
    setSetting: async () => {},
    saveTabs: async () => {},
    saveQuery: async (q: Record<string, unknown>) => {
      if (saveGate) await saveGate;
      savedList = [...savedList.filter((x) => x.id !== q.id), q];
      return q;
    },
    listSavedQueries: async () => savedList,
    readSqlFile: async (path: string) => {
      if (!disk[path]) throw new Error(`no ${path}`);
      return disk[path];
    },
    sqlFileMtimes: async (paths: string[]) => paths.map((p) => disk[p]?.mtime_ms ?? null),
    writeSqlFile: async (path: string, text: string, expected: number | null) => {
      writes.push({ path, text, expected });
      if (writeGate) await writeGate;
      if (writeConflict && expected !== null) throw { kind: "conflict", message: `${path} was changed by another program` };
      const mtime_ms = (disk[path]?.mtime_ms ?? 0) + 1;
      disk[path] = { path, text, mtime_ms };
      return mtime_ms;
    },
    cancelQuery: async (id: string) => {
      cancelled.push(id);
      return cancelResult.value;
    },
    closeTab: async (id: string) => {
      closedTabs.push(id);
    },
    // Statement 1 of the tab's run, again: a new output in its place.
    rerunOutput: async (req: RunRequest, handle: string) => {
      reran.push(handle);
      const job_id = `job-${++jobSeq}`;
      const t = req.tab_id;
      const plan = { index: 1, sql: req.sql, start: 0, end: req.sql.length, classification: { kind: "read", missing_where: false, keyword: "SELECT" } };
      const output = { ...out("r9", t, 1), state: "live" };
      handler?.({ type: "statement_started", job_id, tab_id: t, index: 1, sql: req.sql });
      handler?.({ type: "statement_finished", job_id, tab_id: t, index: 1, result: null, output, rows_affected: 0, duration_ms: 3, notices: [] } as never);
      handler?.({ type: "job_finished", job_id, tab_id: t, status: rerunStatus, duration_ms: 7, in_transaction: false });
      return { status: "started", job_id, statements: [plan] };
    },
    deleteConnection: async (id: string) => {
      deleted.push(id);
    },
    listConnections: async () => [],
    saveNotebook: async (nb: Record<string, unknown>) => {
      savedNotebooks.push(nb);
      return { ...nb, id: "nb-new" };
    },
    listNotebooks: async () => [],
    loadOutput: async (handle: string) => {
      if (loadFails) throw new Error("snapshot unreadable");
      return { ...outputs.find((o) => o.handle === handle)!, state: "live" };
    },
    keepOutput: async (handle: string, kept: boolean) => ({ ...outputs.find((o) => o.handle === handle)!, kept }),
    pinOutput: async (handle: string, pinned: boolean) => {
      pins.push([handle, pinned]);
      return { ...outputs.find((o) => o.handle === handle)!, pinned };
    },
  },
}));

const { useStore, _earlyEventCount, gridChanges, restoredRun, shownStatement, RESTORED_NOTICE } = await import("./store");
const { setDraft, useDrafts } = await import("./drafts");

beforeEach(() => {
  handler = (e) => useStore.getState().handleJobEvent(e);
  emitBeforeResolve = true;
  tauri.on = false;
  inTx = false;
  useStore.setState({ runs: {}, connections: [], backendAvailable: true });
});

describe("job event ordering", () => {
  it("does not get stuck when the job finishes before run_query resolves", async () => {
    const key = "nb:n1:c1";
    for (let i = 0; i < 3; i++) {
      // Repeated runs (the "Run all twice" case).
      expect(await useStore.getState().runSql(key, "conn", "select 1", 0, "nb:n1")).toBe(true);
      const run = useStore.getState().runs[key];
      expect(run.running).toBe(false);
      expect(run.finishedStatus).toBe("success");
      expect(run.statements[0].status).toBe("done");
    }
    expect(_earlyEventCount()).toBe(0);
  });

  it("Stop clears a run whose job the backend no longer knows", async () => {
    emitBeforeResolve = false; // events lost entirely
    const key = "tab-1";
    await useStore.getState().runSql(key, "conn", "select 1");
    expect(useStore.getState().runs[key].running).toBe(true);
    cancelResult.value = false;
    await useStore.getState().cancelTab(key);
    const run = useStore.getState().runs[key];
    expect(run.running).toBe(false);
    expect(run.finishedStatus).toBe("cancelled");
  });

  it("Stop leaves a live job to the backend's cancel event", async () => {
    emitBeforeResolve = false;
    const key = "tab-2";
    await useStore.getState().runSql(key, "conn", "select 1");
    cancelResult.value = true;
    await useStore.getState().cancelTab(key);
    expect(useStore.getState().runs[key].running).toBe(true);
  });
});

describe("errors where they are written", () => {
  it("marks a refusal before the run in its statement, over the last run's mark", async () => {
    emitBeforeResolve = false;
    const key = "tab-refused";
    const sql = "select 1;\nwith a as (@pg delete from t returning id) select * from a";
    expect(await useStore.getState().runSql(key, "conn", sql, 5)).toBe(false);
    // Position 16 of the second statement (`delete`), in the editor (the run started at offset 5).
    const from = 5 + 10 + 15;
    expect(useStore.getState().preRunErrors[key]).toEqual({ from, to: from + "delete".length });
    // The next run clears it.
    await useStore.getState().runSql(key, "conn", "select 2");
    expect(useStore.getState().preRunErrors[key]).toBeUndefined();
    // A refusal also takes the last run's mark away (it isn't shown again once cleared).
    useStore.setState((st) => ({ runs: { ...st.runs, [key]: { ...st.runs[key], errorRange: { from: 1, to: 2 } } } }));
    await useStore.getState().runSql(key, "conn", sql, 5);
    expect(useStore.getState().runs[key].errorRange).toBeUndefined();
    // A closed tab's mark goes with its run.
    useStore.getState().forgetRuns([key]);
    expect(useStore.getState().preRunErrors[key]).toBeUndefined();
  });

  it("counts a server's position in the text as written, not as bound", async () => {
    emitBeforeResolve = false;
    const key = "tab-bound";
    const sql = "select :v, nope from t";
    await useStore.getState().runSql(key, "conn", sql, 100);
    const run = useStore.getState().runs[key];
    expect(run.statements[0].written).toBe(sql);
    expect(run.statements[0].plan.sql).toContain("'a long value'");
    // The engine maps the server's position back to the written text.
    const position = sql.indexOf("nope") + 1;
    handler?.({ type: "statement_failed", job_id: run.jobId!, tab_id: key, index: 0, error: { kind: "query", message: "no such column", position }, duration_ms: 1, statement_start: 100 } as never);
    expect(useStore.getState().runs[key].errorRange).toEqual({ from: 100 + sql.indexOf("nope"), to: 100 + sql.indexOf("nope") + 4 });
  });
});

describe("combined queries", () => {
  it("shows each part's rows as a result after the statement's", async () => {
    emitBeforeResolve = false;
    const key = "tab-combined";
    await useStore.getState().runSql(key, "conn", "with a as (@pg select 1) select * from a");
    const job_id = useStore.getState().runs[key].jobId!;
    const part = { ...out("r7", key, 0), connection_id: "pg", connection_name: "Sales PG" };
    handler?.({ type: "part_finished", job_id, tab_id: key, index: 0, part: "a", connection_name: "Sales PG", pushed: ["id > 1"], output: part } as never);
    handler?.({ type: "statement_finished", job_id, tab_id: key, index: 0, result: null, output: out("r8", key, 0), rows_affected: null, duration_ms: 2, notices: [] } as never);
    handler?.({ type: "job_finished", job_id, tab_id: key, status: "success", duration_ms: 2, in_transaction: false });
    const run = useStore.getState().runs[key];
    expect(run.parts?.map((p) => [p.part, p.output?.handle])).toEqual([[{ name: "a", connection: "Sales PG", pushed: ["id > 1"] }, "r7"]]);
    expect(run.parts![0].plan.index).toBeLessThan(0);
    // Shown when chosen; a new run starts without the last one's parts.
    useStore.getState().setActiveStatement(key, run.parts![0].plan.index);
    expect(shownStatement(useStore.getState().runs[key])?.part?.name).toBe("a");
    await useStore.getState().runSql(key, "conn", "select 1");
    expect(useStore.getState().runs[key].parts).toBeUndefined();
  });

  it("runs the part at the cursor alone, the statement checked as a whole", async () => {
    emitBeforeResolve = false;
    const doc = "select 1;\nwith a as (@pg select 1), b as (@pg select 2) select * from a, b";
    useStore.setState({ tabs: [{ id: "tp", title: "T", sql: doc, connection_id: "conn" }], connections: [{ id: "conn", name: "c", config: { kind: "postgres" } }] as never });
    await useStore.getState().runPart("tp", { doc, selFrom: 0, selTo: 0, cursor: doc.indexOf("select 2") + 3 });
    const req = ran.at(-1)!;
    expect([req.only_part, req.sql, req.base_offset, req.tab_id]).toEqual(["b", doc.slice(10), 10, "tp"]);
    // Not in a part: nothing runs, the user is told.
    const before = ran.length;
    const toasts: string[] = [];
    useStore.setState({ toast: (m: string) => void toasts.push(m) } as never);
    await useStore.getState().runPart("tp", { doc, selFrom: 0, selTo: 0, cursor: doc.indexOf("from a, b") });
    await useStore.getState().runPart("tp", { doc, selFrom: 0, selTo: 0, cursor: 3 });
    expect(ran.length).toBe(before);
    expect(toasts.every((t) => t.includes("Put the cursor in"))).toBe(true);
  });

  it("runs the join again reusing the parts this tab read, and marks reused parts", async () => {
    emitBeforeResolve = false;
    const doc = "select 1;\nwith a as (@pg select 1), b as (@pg select 2) select * from a, b";
    useStore.setState({ tabs: [{ id: "tj", title: "T", sql: doc, connection_id: "conn" }], connections: [{ id: "conn", name: "c", config: { kind: "postgres" } }] as never });
    await useStore.getState().runJoin("tj", { doc, selFrom: 0, selTo: 0, cursor: doc.indexOf("from a, b") });
    const req = ran.at(-1)!;
    expect([req.reuse_parts, req.only_part, req.sql, req.base_offset]).toEqual([true, undefined, doc.slice(10), 10]);
    const job_id = useStore.getState().runs.tj.jobId!;
    handler?.({ type: "part_finished", job_id, tab_id: "tj", index: 0, part: "a", connection_name: "Sales PG", pushed: [], output: out("r9", "tj", 0), reused: true } as never);
    expect(useStore.getState().runs.tj.parts?.[0].part).toEqual({ name: "a", connection: "Sales PG", pushed: [], reused: true });
  });

  it("runs a part alone again without the limit, not the whole statement", async () => {
    emitBeforeResolve = false;
    const doc = "select 1;\nwith a as (@pg select 1), b as (@pg select 2) select * from a, b";
    useStore.setState({ tabs: [{ id: "tl", title: "T", sql: doc, connection_id: "conn" }], connections: [{ id: "conn", name: "c", config: { kind: "postgres" } }] as never });
    await useStore.getState().runPart("tl", { doc, selFrom: 0, selTo: 0, cursor: doc.indexOf("select 2") + 3 });
    const job_id = useStore.getState().runs.tl.jobId!;
    handler?.({ type: "job_finished", job_id, tab_id: "tl", status: "error", duration_ms: 1, in_transaction: false });
    await useStore.getState().runWithoutPartLimit("tl", doc.slice(10), 10);
    expect([ran.at(-1)!.only_part, ran.at(-1)!.part_rows]).toEqual(["b", 0]);
    // A run of the whole statement isn't a part's: again, it is the whole statement.
    await useStore.getState().runSql("tl", "conn", doc.slice(10), 10);
    handler?.({ type: "job_finished", job_id: useStore.getState().runs.tl.jobId!, tab_id: "tl", status: "error", duration_ms: 1, in_transaction: false });
    await useStore.getState().runWithoutPartLimit("tl", doc.slice(10), 10);
    expect([ran.at(-1)!.only_part, ran.at(-1)!.part_rows]).toEqual([undefined, 0]);
  });

  it("runs a notebook cell again without the limit, as the cell ran", async () => {
    emitBeforeResolve = false;
    const sql = "with a as (@pg select 1), b as (@pg select 2) select * from a, b";
    useStore.setState({
      tabs: [{ id: "nbtab", title: "N", sql: "", connection_id: null, notebook_id: "n7" }],
      connections: [{ id: "conn", name: "c", config: { kind: "postgres" } }] as never,
    });
    await useStore.getState().runSql("nb:n7:c1", "conn", sql, 0, "nb:n7", "joined");
    handler?.({ type: "job_finished", job_id: useStore.getState().runs["nb:n7:c1"].jobId!, tab_id: "nb:n7:c1", status: "error", duration_ms: 1, in_transaction: false });
    await useStore.getState().runWithoutPartLimit("nb:n7:c1", sql, 0);
    const req = ran.at(-1)!;
    expect([req.tab_id, req.connection_id, req.session_key, req.output_name, req.part_rows]).toEqual(["nb:n7:c1", "conn", "nb:n7", "joined", 0]);
    // A cell of a notebook that isn't open: nothing runs.
    const n = ran.length;
    useStore.setState({ tabs: [] });
    handler?.({ type: "job_finished", job_id: useStore.getState().runs["nb:n7:c1"].jobId!, tab_id: "nb:n7:c1", status: "error", duration_ms: 1, in_transaction: false });
    await useStore.getState().runWithoutPartLimit("nb:n7:c1", sql, 0);
    expect(ran.length).toBe(n);
  });

  it("says why when the statement's parts can't be read", async () => {
    const doc = "with a as (@pg select 1";
    useStore.setState({ tabs: [{ id: "te", title: "T", sql: doc, connection_id: "conn" }], connections: [{ id: "conn", name: "c", config: { kind: "postgres" } }] as never });
    const api = (await import("./lib/api")).api as unknown as { combinedParts: (k: string, t: string) => Promise<unknown> };
    const real = api.combinedParts;
    api.combinedParts = async () => [{ start: 0, end: doc.length, parts: [], error: { message: "Part `a` isn't closed", position: 10 }, loose: false }];
    const toasts: string[] = [];
    useStore.setState({ toast: (m: string) => void toasts.push(m) } as never);
    const before = ran.length;
    try {
      await useStore.getState().runPart("te", { doc, selFrom: 0, selTo: 0, cursor: 15 });
    } finally {
      api.combinedParts = real;
    }
    expect(ran.length).toBe(before);
    expect(toasts).toEqual(["Part `a` isn't closed"]);
  });
});

describe("restoring tab results after a restart", () => {
  it("builds a finished run from the tab's saved outputs", () => {
    const run = restoredRun("t1", [out("r3", "t1", 1), out("r2", "t1", 0), out("r9", "t2", 0), out("r1", "t1", 0, { active: false })])!;
    expect(run.statements.map((s) => s.output?.handle)).toEqual(["r2", "r3"]);
    expect(run.statements[1].result).toMatchObject({ id: "res-r3", total_rows: 3, complete: true });
    expect(run.statements[0].notices).toEqual([RESTORED_NOTICE]);
    expect(run.running).toBe(false);
    expect(run.activeIndex).toBe(1);
    expect(restoredRun("t3", [out("r1", "t1", 0)])).toBeNull();
  });

  it("loads saved outputs and does not overwrite a newer run", async () => {
    outputs = [out("r1", "a", 0), out("r2", "b", 0)];
    useStore.setState({
      tabs: [{ id: "a", title: "A", sql: "" }, { id: "b", title: "B", sql: "" }],
      activeTabId: "b",
      outputs,
      runs: { a: { jobId: "j", running: true, startedAt: 0, statements: [], activeIndex: null } },
    });
    await useStore.getState().restoreTabOutputs();
    const runs = useStore.getState().runs;
    expect(runs.a.jobId).toBe("j"); // kept
    expect(runs.b.statements[0].output?.state).toBe("live"); // loaded from disk
  });
});

describe("deleting a connection", () => {
  const conn = { id: "c1", name: "Prod PG", env: "prod", connected: true } as never;
  it("asks first and does nothing when cancelled", async () => {
    useStore.setState({ connections: [conn], tabs: [{ id: "t", title: "T", sql: "", connection_id: "c1" }] });
    const p = useStore.getState().deleteConnection("c1");
    // Asked once the job steps using it are known.
    await vi.waitFor(() => expect(useStore.getState().confirm).toBeTruthy());
    const ask = useStore.getState().confirm!;
    expect(ask.reasons.join(" ")).toMatch(/production/);
    expect(ask.reasons.join(" ")).toMatch(/1 open tab/);
    useStore.getState().askConfirm(null);
    ask.onCancel?.();
    expect(await p).toBe(false);
    expect(deleted).toEqual([]);
  });

  it("deletes, clears caches and detaches tabs on confirm", async () => {
    useStore.setState({
      connections: [conn],
      tabs: [{ id: "t", title: "T", sql: "", connection_id: "c1" }],
      schemas: { c1: [], c2: [] },
      objects: { "c1|main": [], "c2|main": [] },
    });
    const p = useStore.getState().deleteConnection("c1");
    await vi.waitFor(() => expect(useStore.getState().confirm).toBeTruthy());
    useStore.getState().confirm!.onConfirm();
    expect(await p).toBe(true);
    expect(deleted).toEqual(["c1"]);
    const st = useStore.getState();
    expect(st.tabs[0].connection_id).toBeNull();
    expect(Object.keys(st.schemas)).toEqual(["c2"]);
    expect(Object.keys(st.objects)).toEqual(["c2|main"]);
  });
});

describe("keeping a result across runs", () => {
  it("shows a kept result next to the next run's, until let go", async () => {
    const o1 = out("r1", "t", 0, { state: "live" });
    outputs = [o1];
    useStore.setState({ outputs, runs: { t: restoredRun("t", [o1])! } });
    await useStore.getState().keepResult("t", o1, true);
    expect(useStore.getState().runs.t.statements[0].output?.kept).toBe(true);
    // The next run: r1 moves to the kept results, under a negative index.
    await useStore.getState().runSql("t", "c", "select 2");
    let run = useStore.getState().runs.t;
    expect(run.kept?.map((s) => s.output?.handle)).toEqual(["r1"]);
    const k = run.kept![0].plan.index;
    expect(k).toBeLessThan(0);
    expect(run.statements.map((s) => s.plan.sql)).toEqual(["select 2"]);
    // Shown when picked; still there after another run.
    useStore.getState().setActiveStatement("t", k);
    expect(shownStatement(useStore.getState().runs.t)?.output?.handle).toBe("r1");
    await useStore.getState().runSql("t", "c", "select 3");
    expect(useStore.getState().runs.t.kept?.map((s) => s.plan.index)).toEqual([k]);
    // Let go while shown: it leaves the tab and the latest result is shown.
    useStore.getState().setActiveStatement("t", k);
    await useStore.getState().keepResult("t", o1, false);
    run = useStore.getState().runs.t;
    expect(run.kept).toEqual([]);
    expect(run.activeIndex).toBe(0);
  });

  it("a result that isn't kept is replaced as before", async () => {
    const o1 = out("r1", "t", 0, { state: "live" });
    useStore.setState({ runs: { t: restoredRun("t", [o1])! } });
    await useStore.getState().runSql("t", "c", "select 2");
    expect(useStore.getState().runs.t.kept).toBeUndefined();
  });

  it("restores kept results apart from the tab's last results", () => {
    const run = restoredRun("t", [out("r1", "t", 0, { kept: true, created_at: 1 }), out("r2", "t", 0, { created_at: 2 })])!;
    expect(run.kept?.map((s) => s.output?.handle)).toEqual(["r1"]);
    expect(run.statements.map((s) => s.output?.handle)).toEqual(["r2"]);
    expect(run.activeIndex).toBe(0);
  });

  it("dropping a kept output removes it from the tab", () => {
    const o1 = out("r1", "t", 0, { state: "live", kept: true });
    const run = restoredRun("t", [o1])!;
    useStore.setState({ outputs: [o1], runs: { t: { ...run, activeIndex: run.kept![0].plan.index } } });
    useStore.getState().forgetOutputs(["r1"]);
    expect(useStore.getState().runs.t.kept).toEqual([]);
    expect(useStore.getState().runs.t.activeIndex).toBeNull();
  });
});

describe("dropping outputs", () => {
  it("forgets dropped outputs in runs, output tabs and the list", () => {
    const o1 = out("r1", "t", 0, { state: "live" });
    useStore.setState({
      outputs: [o1, out("r2", "t", 1)],
      tabs: [{ id: "t", title: "T", sql: "" }, { id: "v", title: "r1", sql: "", output_ref: "r1" }],
      activeTabId: "v",
      runs: { t: restoredRun("t", [o1])! },
    });
    useStore.getState().forgetOutputs(["r1"]);
    const st = useStore.getState();
    expect(st.outputs.map((o) => o.handle)).toEqual(["r2"]);
    expect(st.tabs.map((t) => t.id)).toEqual(["t"]);
    expect(st.activeTabId).toBe("t");
    expect(st.runs.t.statements[0].result).toBeUndefined();
    expect(st.runs.t.statements[0].notices.at(-1)).toMatch(/dropped/);
  });
});

describe("sign-in dialog", () => {
  it("closes on its own when the backend signed in by itself, stays for an explicit sign-in", async () => {
    const { nextSignIn } = await import("./store");
    const opened = nextSignIn(null, { type: "browser_opened", url: "https://x" });
    expect(opened?.implicit).toBe(true);
    expect(nextSignIn(opened, { type: "finished" })).toBeNull();
    const explicit = { connectionId: "c", label: "Sign in to dbx", event: null };
    const waiting = nextSignIn(explicit, { type: "browser_opened", url: "https://x" });
    expect(waiting?.label).toBe("Sign in to dbx");
    expect(waiting?.implicit).toBeFalsy();
    expect(nextSignIn(waiting, { type: "finished" })?.event).toEqual({ type: "finished" });
    expect(nextSignIn(null, { type: "finished" })).toBeNull();
  });
});

describe("new notebook", () => {
  it("starts without a connection, in the folder it was created from", async () => {
    useStore.setState({ connections: [{ id: "c1" } as never], tabs: [{ id: "t", title: "q", sql: "", connection_id: "c1" }], activeTabId: "t" });
    await useStore.getState().newNotebook(null, "f1");
    expect(savedNotebooks.at(-1)).toMatchObject({ connection_id: null, folder_id: "f1" });
    await useStore.getState().newNotebook();
    expect(savedNotebooks.at(-1)).toMatchObject({ connection_id: null, folder_id: null });
  });
});

describe("reopen closed tabs", () => {
  it("brings back the last closed tab with its SQL and parameters, in place", () => {
    useStore.setState({
      tabs: [
        { id: "a", title: "A", sql: "select 1", connection_id: "c1" },
        { id: "b", title: "B", sql: "select :d", connection_id: "c1" },
        { id: "c", title: "C", sql: "", connection_id: "c1" },
      ],
      activeTabId: "b",
      closedTabs: [],
      params: { b: { d: { value: "2026-01-01" } } },
    });
    const st = () => useStore.getState();
    st().closeTab("c"); // empty: not remembered
    st().closeTab("b");
    expect(st().closedTabs.map((c) => c.tab.title)).toEqual(["B"]);
    expect(st().reopenClosedTab()).toBe(true);
    const t = st().tabs[1];
    expect([t.title, t.sql, t.id !== "b"]).toEqual(["B", "select :d", true]);
    expect(st().activeTabId).toBe(t.id);
    expect(st().params[t.id]).toEqual({ d: { value: "2026-01-01" } });
    expect(st().reopenClosedTab()).toBe(false);
  });

  it("shows a table explorer opened again since it closed instead of doubling it", () => {
    const orders = { schema: "public", name: "orders", kind: "table" as const };
    useStore.setState({
      tabs: [
        { id: "a", title: "A", sql: "select 1", connection_id: "c1" },
        { id: "t1", title: "orders", sql: "", connection_id: "c1", table: orders },
      ],
      activeTabId: "t1",
      closedTabs: [],
      params: {},
    });
    const st = () => useStore.getState();
    st().closeTab("t1");
    expect(st().closedTabs.map((c) => c.tab.table?.name)).toEqual(["orders"]);
    // Opened again (double-click) before ⇧⌘T.
    st().newTab({ title: "orders", sql: "", connection_id: "c1", table: orders });
    const open = st().activeTabId;
    st().setActiveTab("a");
    expect(st().reopenClosedTab()).toBe(true);
    expect(st().tabs.filter((t) => t.table?.name === "orders").map((t) => t.id)).toEqual([open]);
    expect([st().activeTabId, st().closedTabs.length]).toEqual([open, 0]);
  });
});

describe("closing a tab with unsaved edits", () => {
  it("asks first (close button and Cmd/Ctrl+W), and closes a clean tab at once", () => {
    useStore.setState({
      tabs: [
        { id: "a", title: "A", sql: "select 1", connection_id: "c1", dirty: true, file_path: "/q/a.sql" },
        { id: "b", title: "B", sql: "select 2", connection_id: "c1" },
      ],
      activeTabId: "a",
      closedTabs: [],
      confirm: null,
    });
    const st = () => useStore.getState();
    st().requestCloseTab("a");
    expect(st().tabs.map((t) => t.id)).toEqual(["a", "b"]);
    expect(st().confirm?.reasons[0]).toMatch(/not saved to \/q\/a\.sql/);
    st().confirm!.onConfirm();
    expect(st().tabs.map((t) => t.id)).toEqual(["b"]);
    useStore.setState({ confirm: null });
    st().requestCloseTab("b");
    expect(st().confirm).toBeNull();
    expect(st().tabs.map((t) => t.id)).not.toContain("b");
  });
});

describe("notebook cell runs", () => {
  const run = { jobId: "j", running: false, startedAt: 0, statements: [], activeIndex: null };
  it("are dropped with their cell and with their notebook's tab", () => {
    useStore.setState({
      tabs: [
        { id: "t", title: "Q", sql: "", connection_id: "c1" },
        { id: "nbtab", title: "NB", sql: "", connection_id: "c1", notebook_id: "n1" },
      ],
      activeTabId: "t",
      closedTabs: [],
      runs: { t: run, "nb:n1:c1": run, "nb:n1:c2": run, "nb:n10:c1": run, "nb:n2:c1": run },
    });
    const st = () => useStore.getState();
    st().forgetRuns(["nb:n2:c1"]);
    expect(Object.keys(st().runs).sort()).toEqual(["nb:n10:c1", "nb:n1:c1", "nb:n1:c2", "t"]);
    st().closeTab("nbtab");
    expect(Object.keys(st().runs).sort()).toEqual(["nb:n10:c1", "t"]);
    st().forgetRuns([], "nb:n10:");
    expect(Object.keys(st().runs)).toEqual(["t"]);
  });
});

describe("Run all", () => {
  it("runs the whole script, whatever is selected", async () => {
    const sent: string[] = [];
    const { api } = await import("./lib/api");
    const real = api.runQuery;
    (api as { runQuery: typeof api.runQuery }).runQuery = async (req) => {
      sent.push(req.sql);
      return real(req);
    };
    try {
      const conn = { id: "conn", name: "c", env: "none", config: { kind: "postgres", read_only: false } };
      useStore.setState({ connections: [conn as never], tabs: [{ id: "t1", title: "q", sql: "", connection_id: "conn" } as never], activeTabId: "t1", runs: {} });
      const doc = "delete from t\nwhere id = 1";
      // `delete from t` is selected; Run all must not run it without its WHERE.
      await useStore.getState().runTab("t1", "all", { doc, selFrom: 0, selTo: 13, cursor: 13 });
      expect(sent).toEqual([doc]);
      // Run (the statement or the selection) still runs the selection.
      await useStore.getState().runTab("t1", "statement", { doc, selFrom: 0, selTo: 13, cursor: 13 });
      expect(sent[1]).toBe("delete from t");
    } finally {
      (api as { runQuery: typeof api.runQuery }).runQuery = real;
    }
  });
});

describe("refreshing one result after saving edits", () => {
  it("runs that statement only; the run's other results, status and time stay", async () => {
    const plan = (i: number) => ({ index: i, sql: `select ${i}`, start: i * 10, end: i * 10 + 8, classification: { kind: "read" as const, missing_where: false, keyword: "SELECT" } });
    const done = (i: number) => ({ plan: plan(i), status: "done" as const, notices: [], output: out(`r${i + 1}`, "t", i) });
    useStore.setState({
      tabs: [{ id: "t", title: "q", sql: "", connection_id: "conn" } as never],
      runs: { t: { jobId: "old", running: false, startedAt: 0, finishedStatus: "success", durationMs: 500, statements: [done(0), done(1), done(2)], activeIndex: 2, connectionId: "conn" } },
    });
    expect(await useStore.getState().refreshResult("t", 1)).toBe(true);
    expect(reran).toEqual(["r2"]);
    const run = useStore.getState().runs.t;
    expect(run.statements.map((x) => x.output?.handle)).toEqual(["r1", "r9", "r3"]);
    // Its place in the editor is the statement's own, not offset 0 of the re-run text.
    expect(run.statements[1].plan.start).toBe(10);
    expect(run.activeIndex).toBe(1);
    expect(run.running).toBe(false);
    expect(run.durationMs).toBe(500);
    expect(run.finishedStatus).toBe("success");
    expect(run.refreshOf).toBeUndefined();
  });

  it("keeps the run's stop reason; a failed refresh says it failed", async () => {
    const plan = (i: number) => ({ index: i, sql: `select ${i}`, start: i * 10, end: i * 10 + 8, classification: { kind: "read" as const, missing_where: false, keyword: "SELECT" } });
    const done = (i: number) => ({ plan: plan(i), status: "done" as const, notices: [], output: out(`r${i + 1}`, "t", i) });
    const stopped = () =>
      useStore.setState({
        tabs: [{ id: "t", title: "q", sql: "", connection_id: "conn" } as never],
        runs: { t: { jobId: "old", running: false, startedAt: 0, finishedStatus: "cancelled", stopReason: "Stopped by the assistant", durationMs: 500, statements: [done(0), done(1)], activeIndex: 1, connectionId: "conn" } },
      });
    stopped();
    expect(await useStore.getState().refreshResult("t", 1)).toBe(true);
    expect([useStore.getState().runs.t.finishedStatus, useStore.getState().runs.t.stopReason]).toEqual(["cancelled", "Stopped by the assistant"]);
    stopped();
    rerunStatus = "error";
    try {
      expect(await useStore.getState().refreshResult("t", 1)).toBe(true);
      expect([useStore.getState().runs.t.finishedStatus, useStore.getState().runs.t.stopReason]).toEqual(["error", undefined]);
    } finally {
      rerunStatus = "success";
    }
  });

  it("does nothing for a statement without a result, or while the tab runs", async () => {
    reran.length = 0;
    useStore.setState({ runs: { t: { jobId: "j", running: true, startedAt: 0, statements: [{ plan: { index: 0 } as never, status: "running", notices: [], output: out("r1", "t", 0) }], activeIndex: 0 } } });
    expect(await useStore.getState().refreshResult("t", 0)).toBe(false);
    expect(await useStore.getState().refreshResult("t", 5)).toBe(false);
    expect(reran).toEqual([]);
  });
});

describe("a tab closed while its run starts", () => {
  it("stops what started and shows nothing for it", async () => {
    emitBeforeResolve = false;
    cancelled.length = 0;
    closedTabs.length = 0;
    let open!: () => void;
    gate = new Promise<void>((r) => (open = r));
    useStore.setState({ tabs: [{ id: "slow", title: "q", sql: "", connection_id: "conn" } as never], runs: {} });
    const p = useStore.getState().runSql("slow", "conn", "update t set a = 1 where id = 1");
    // Cmd+W before run_query answers.
    useStore.setState({ tabs: [] });
    open();
    gate = null;
    expect(await p).toBe(false);
    expect(useStore.getState().runs.slow).toBeUndefined();
    expect(cancelled).toEqual([`job-${jobSeq}`]);
    expect(closedTabs).toContain("slow");
  });

  it("runs as before while the tab stays open", async () => {
    emitBeforeResolve = false;
    cancelled.length = 0;
    useStore.setState({ tabs: [{ id: "open", title: "q", sql: "", connection_id: "conn" } as never], runs: {} });
    expect(await useStore.getState().runSql("open", "conn", "select 1")).toBe(true);
    expect(useStore.getState().runs.open?.running).toBe(true);
    expect(cancelled).toEqual([]);
  });
});

describe("dropping an output", () => {
  it("never leaves no tab open", async () => {
    const o = out("r7", "t", 0, { state: "live" });
    useStore.setState({ outputs: [o], tabs: [{ id: "view", title: "r7", sql: "", connection_id: "conn", output_ref: "r7" } as never], activeTabId: "view", runs: {} });
    useStore.getState().forgetOutputs(["r7"]);
    const { tabs, activeTabId } = useStore.getState();
    expect(tabs).toHaveLength(1);
    expect(tabs[0].output_ref).toBeFalsy();
    expect(activeTabId).toBe(tabs[0].id);
  });
});

describe("refreshing a result of a run restored after a restart", () => {
  it("updates that statement, by its index, not the position", async () => {
    reran.length = 0;
    // Restored: only statements 1 and 3 had results; the refresh is of statement 1 (at position 0).
    const plan = (i: number) => ({ index: i, sql: `select ${i}`, start: i * 10, end: i * 10 + 8, classification: { kind: "read" as const, missing_where: false, keyword: "SELECT" } });
    const done = (i: number) => ({ plan: plan(i), status: "done" as const, notices: [], output: out(`r${i}`, "t", i) });
    useStore.setState({
      tabs: [{ id: "t", title: "q", sql: "", connection_id: "conn" } as never],
      runs: { t: { jobId: null, running: false, startedAt: 0, finishedStatus: "success", statements: [done(1), done(3)], activeIndex: 3, connectionId: "conn" } },
    });
    expect(await useStore.getState().refreshResult("t", 0)).toBe(true);
    const run = useStore.getState().runs.t;
    expect(run.statements.map((x) => x.output?.handle)).toEqual(["r9", "r3"]);
    expect(run.statements.map((x) => x.status)).toEqual(["done", "done"]);
    expect(run.running).toBe(false);
  });
});

describe("a notebook cell deleted while its run starts", () => {
  it("stops what started and shows nothing for it; other cells run as before", async () => {
    emitBeforeResolve = false;
    cancelled.length = 0;
    closedTabs.length = 0;
    useStore.setState({ tabs: [{ id: "nbtab", title: "n", sql: "", connection_id: "conn", notebook_id: "nb1" } as never], runs: {} });
    let open!: () => void;
    gate = new Promise<void>((r) => (open = r));
    const p = useStore.getState().runSql("nb:nb1:cellA", "conn", "update t set a = 1 where id = 1", 0, "nb:nb1");
    // The cell is deleted (its notebook stays open) before run_query answers.
    useStore.getState().retireRunKeys(["nb:nb1:cellA"]);
    open();
    gate = null;
    expect(await p).toBe(false);
    expect(useStore.getState().runs["nb:nb1:cellA"]).toBeUndefined();
    expect(cancelled).toEqual([`job-${jobSeq}`]);
    // The cell's own results; not the notebook's shared session, which the other cells use.
    expect(closedTabs).toEqual(["nb:nb1:cellA"]);
    // Another cell of the same notebook is not affected.
    cancelled.length = 0;
    expect(await useStore.getState().runSql("nb:nb1:cellB", "conn", "select 1", 0, "nb:nb1")).toBe(true);
    expect(useStore.getState().runs["nb:nb1:cellB"]?.running).toBe(true);
    expect(cancelled).toEqual([]);
  });
});

describe("results added from another tab", () => {
  const other = (h: string, extra: Record<string, unknown> = {}) => out(h, "other", 0, { state: "live", connection_id: "c2", connection_name: "Warehouse", last_used: 1, ...extra });
  beforeEach(() => {
    pins.length = 0;
    loadFails = false;
    useStore.setState({ addedResults: {}, tabs: [{ id: "t", title: "Q", sql: "", connection_id: "c" }, { id: "u", title: "Q2", sql: "", connection_id: "c" }] });
  });

  it("shows it read-only without pinning it, and carries it across the tab's runs", async () => {
    const o = other("w1");
    outputs = [o];
    useStore.setState({ outputs });
    await useStore.getState().addResult("t", o);
    let run = useStore.getState().runs.t;
    expect(run.kept?.map((s) => [s.output?.handle, s.added])).toEqual([["w1", true]]);
    expect(shownStatement(run)?.output?.handle).toBe("w1");
    expect(useStore.getState().addedResults.t).toEqual([{ handle: "w1" }]);
    // Nothing pinned or saved for it.
    expect(pins).toEqual([]);
    // Added twice: shown, not added again.
    await useStore.getState().addResult("t", o);
    expect(useStore.getState().runs.t.kept).toHaveLength(1);
    // The tab runs: the added result stays next to the new results.
    await useStore.getState().runSql("t", "c", "select 2");
    run = useStore.getState().runs.t;
    expect(run.kept?.map((s) => s.output?.handle)).toEqual(["w1"]);
    expect(run.statements.map((s) => s.plan.sql)).toEqual(["select 2"]);
  });

  it("leaves when its own tab lets the output go (dropped, freed, or the tab closed)", async () => {
    const [a, b] = [other("w2"), other("w3")];
    outputs = [a, b];
    useStore.setState({ outputs });
    await useStore.getState().addResult("t", a);
    await useStore.getState().addResult("u", b);
    // w2 dropped: gone from the tab that showed it.
    useStore.getState().forgetOutputs(["w2"]);
    expect(useStore.getState().runs.t).toBeUndefined();
    expect(useStore.getState().addedResults.t).toBeUndefined();
    // w3 freed (evicted) or gone from the list: it leaves at the next refresh.
    const { api } = await import("./lib/api");
    const listed = vi.fn(async () => [{ ...b, state: "evicted" }]);
    (api as unknown as Record<string, unknown>).listOutputs = listed;
    const real = await import("./lib/api");
    const tauri = vi.spyOn(real, "isTauri").mockReturnValue(true);
    await useStore.getState().refreshOutputs();
    tauri.mockRestore();
    expect(listed).toHaveBeenCalled();
    expect(useStore.getState().runs.u).toBeUndefined();
    expect(useStore.getState().addedResults).toEqual({});
  });

  it("a tab closed while its result loads gets nothing back; one that can't be loaded isn't added", async () => {
    const o = other("w6", { state: "on_disk" });
    outputs = [o];
    useStore.setState({ outputs });
    const adding = useStore.getState().addResult("t", o);
    useStore.getState().closeTab("t");
    await adding;
    expect(useStore.getState().runs.t).toBeUndefined();
    expect(useStore.getState().addedResults.t).toBeUndefined();
    loadFails = true;
    await useStore.getState().addResult("u", o);
    expect(useStore.getState().runs.u).toBeUndefined();
    expect(useStore.getState().addedResults.u).toBeUndefined();
  });

  it("one freed or dropped since the list opened isn't added, with one message", async () => {
    const o = other("w8", { state: "evicted" });
    outputs = [o];
    const toasts: string[] = [];
    const toast = useStore.getState().toast;
    useStore.setState({ outputs, toast: (m: string) => void toasts.push(m) });
    let loads = 0;
    const { api } = await import("./lib/api");
    const load = api.loadOutput;
    (api as unknown as Record<string, unknown>).loadOutput = async (h: string) => (loads++, load(h));
    await useStore.getState().addResult("t", { ...o, state: "live" });
    useStore.setState({ outputs: [] });
    await useStore.getState().addResult("t", o);
    (api as unknown as Record<string, unknown>).loadOutput = load;
    useStore.setState({ toast });
    expect(useStore.getState().runs.t).toBeUndefined();
    expect(loads).toBe(0);
    // Freed, then gone from the list: one message each time, nothing loaded.
    expect(toasts).toHaveLength(2);
    for (const t of toasts) expect(t).toMatch(/^w8 is no longer kept by its tab: run its query again to see it\.$/);
  });

  it("comes back after a restart only while its output exists", async () => {
    const o = other("w5");
    outputs = [o];
    useStore.setState({ outputs, runs: {}, addedResults: { t: [{ handle: "w5" }], u: [{ handle: "gone" }] } });
    await useStore.getState().restoreTabOutputs();
    const run = useStore.getState().runs.t;
    expect(run.kept?.map((s) => [s.output?.handle, s.added])).toEqual([["w5", true]]);
    expect(run.activeIndex).toBe(run.kept![0].plan.index);
    expect(useStore.getState().runs.u).toBeUndefined();
  });

  it("is read from the setting for tabs that still exist", async () => {
    const { parseAdded } = await import("./store/helpers");
    expect(parseAdded({ t: [{ handle: "a", pinned: true }, { nope: 1 }], gone: [{ handle: "b" }] }, ["t"])).toEqual({ t: [{ handle: "a" }] });
    expect(parseAdded(null, ["t"])).toEqual({});
  });
});

const tick = () => new Promise((r) => setTimeout(r, 0));
/** Toasts shown since `recordToasts` (earlier tests stub `toast`). */
let toasts: { message: string; kind: string }[] = [];
const recordToasts = () => {
  toasts = [];
  useStore.setState({ toast: (message: string, kind = "info") => void toasts.push({ message, kind }) });
};

describe("unsaved grid edits", () => {
  const target: EditTarget = { connection_id: "c1", schema: "public", table: "customers", key_columns: [0], columns: ["id", "name"], apply: "transaction" };
  const pending = () => ({ target, edits: setCell(emptyEdits(), 0, ["1"], 1, "Alice", "Alicia") });
  const shown = (id: string) => ({ ...out(`o-${id}`, "ge", 0), result_id: id });
  const st = () => useStore.getState();
  beforeEach(() => {
    useStore.setState({
      tabs: [
        { id: "ge", title: "Edits", sql: "select * from customers", connection_id: "c1" },
        { id: "other", title: "Other", sql: "", connection_id: "c1" },
      ],
      activeTabId: "ge",
      confirm: null,
      gridEdits: {},
      runs: { ge: { jobId: "j0", running: false, startedAt: 0, statements: [{ ...restoredRun("ge", [shown("res-a")])!.statements[0] }], activeIndex: 0 } },
    });
  });

  it("are kept in the store by tab and result, so they outlive the grid", () => {
    st().setGridEdit("ge", "res-a", pending());
    // Another tab shown and this one again: the grid reads them back.
    st().setActiveTab("other");
    st().setActiveTab("ge");
    expect(st().gridEdits.ge?.["res-a"]?.edits.updates.get(0)?.values.get(1)).toBe("Alicia");
    st().setGridEdit("ge", "res-a", null);
    expect(st().gridEdits.ge).toBeUndefined();
  });

  it("closing the tab asks first; closing drops them", () => {
    st().setGridEdit("ge", "res-a", pending());
    st().requestCloseTab("ge");
    expect(st().tabs.map((t) => t.id)).toContain("ge");
    expect(st().confirm?.reasons.join(" ")).toMatch(/1 change in the result grid not saved/);
    st().confirm!.onConfirm();
    expect(st().tabs.map((t) => t.id)).not.toContain("ge");
    expect(st().gridEdits.ge).toBeUndefined();
  });

  it("running the tab again asks before its results go: Cancel runs nothing, Discard runs", async () => {
    st().setGridEdit("ge", "res-a", pending());
    const before = ran.length;
    const first = st().runSql("ge", "c1", "select 2");
    await tick();
    expect(st().confirm?.title).toMatch(/Discard 1 unsaved change/);
    expect(ran.length).toBe(before);
    st().confirm!.onCancel!();
    expect(await first).toBe(false);
    expect(ran.length).toBe(before);
    expect(st().gridEdits.ge?.["res-a"]).toBeDefined();

    useStore.setState({ confirm: null });
    const second = st().runSql("ge", "c1", "select 2");
    await tick();
    st().confirm!.onConfirm();
    expect(await second).toBe(true);
    expect(ran.length).toBe(before + 1);
    expect(st().gridEdits.ge).toBeUndefined();
  });

  it("a run doesn't ask for edits of a result it keeps, nor without edits", async () => {
    // Edit mode on with no change yet: nothing to lose.
    st().setGridEdit("ge", "res-a", { target, edits: emptyEdits() });
    expect(await st().runSql("ge", "c1", "select 2")).toBe(true);
    expect(st().confirm).toBeNull();
    // Its result was replaced: edit mode goes with it (no entry left behind).
    expect(st().gridEdits.ge).toBeUndefined();
  });

  it("edits of a kept result stay through a run that replaces the others", async () => {
    const kept = { ...shown("res-k"), handle: "o-k", kept: true };
    useStore.setState({ runs: { ge: restoredRun("ge", [shown("res-a"), kept])! } });
    st().setGridEdit("ge", "res-a", pending());
    st().setGridEdit("ge", "res-k", pending());
    const run = st().runSql("ge", "c1", "select 2");
    await tick();
    // Only the replaced result's change is asked about.
    expect(st().confirm?.title).toBe("Discard 1 unsaved change in the result?");
    st().confirm!.onConfirm();
    expect(await run).toBe(true);
    expect(Object.keys(st().gridEdits.ge ?? {})).toEqual(["res-k"]);
  });

  it("Discard and run keeps the changes when the production confirmation is cancelled", async () => {
    needsConfirm = true;
    try {
      st().setGridEdit("ge", "res-a", pending());
      const run = st().runSql("ge", "c1", "select 2");
      await tick();
      st().confirm!.onConfirm();
      await tick();
      expect(st().confirm?.title).toBe("Confirm execution");
      // Not run: the result and its change are still there.
      expect(st().gridEdits.ge?.["res-a"]).toBeDefined();
      st().confirm!.onCancel!();
      expect(await run).toBe(false);
      expect(st().gridEdits.ge?.["res-a"]?.edits.updates.size).toBe(1);
      expect(st().runs.ge.statements[0].result?.id).toBe("res-a");
    } finally {
      needsConfirm = false;
    }
  });

  it("Discard and run keeps the changes when the run is refused before it starts", async () => {
    recordToasts();
    st().setGridEdit("ge", "res-a", pending());
    const run = st().runSql("ge", "c1", "select 1;\ndelete from customers");
    await tick();
    st().confirm!.onConfirm();
    expect(await run).toBe(false);
    expect(st().gridEdits.ge?.["res-a"]).toBeDefined();
  });

  it("go with their result when its output is dropped, and quitting or closing doesn't count them", () => {
    st().setGridEdit("ge", "res-a", pending());
    st().forgetOutputs(["o-res-a"]);
    expect(st().gridEdits.ge).toBeUndefined();
    st().requestCloseTab("ge");
    expect(st().confirm).toBeNull();
  });

  it("of an output tab go when its output is dropped", () => {
    useStore.setState({ tabs: [...st().tabs, { id: "ot", title: "o-x", sql: "", output_ref: "o-x" }] });
    st().setGridEdit("ot", "res-x", pending());
    // Shown in the output tab (not a run): counted.
    expect(gridChanges(st(), () => true)).toBe(1);
    st().forgetOutputs(["o-x"]);
    expect(st().tabs.map((t) => t.id)).not.toContain("ot");
    expect(st().gridEdits.ot).toBeUndefined();
    expect(gridChanges(st(), () => true)).toBe(0);
  });

  it("of a kept result go when it is let go", async () => {
    const kept = { ...shown("res-k"), handle: "o-k", kept: true, state: "live" } as OutputInfo;
    outputs = [kept];
    useStore.setState({ outputs, runs: { ge: restoredRun("ge", [kept])! } });
    st().setGridEdit("ge", "res-k", pending());
    await st().keepResult("ge", kept, false);
    expect(st().runs.ge.kept).toEqual([]);
    expect(st().gridEdits.ge).toBeUndefined();
  });

  it("left behind by a result no longer shown are not asked about", () => {
    // An entry whose result left the tab some other way.
    useStore.setState({ gridEdits: { ge: { "res-gone": pending() } } });
    expect(gridChanges(st(), () => true)).toBe(0);
    st().requestCloseTab("ge");
    expect(st().confirm).toBeNull();
  });
});

describe("closing a notebook that failed to save", () => {
  const st = () => useStore.getState();
  beforeEach(() => useStore.setState({ tabs: [{ id: "nb", title: "Sales", sql: "", connection_id: null, notebook_id: "n1" }], confirm: null, notSaved: {} }));

  it("asks first, and closes once confirmed", () => {
    st().setNotSaved("nb", "disk full");
    st().requestCloseTab("nb");
    expect(st().tabs.map((t) => t.id)).toEqual(["nb"]);
    expect(st().confirm?.reasons.join(" ")).toMatch(/could not be saved \(disk full\)/);
    st().confirm!.onConfirm();
    expect(st().tabs.map((t) => t.id)).not.toContain("nb");
    expect(st().notSaved).toEqual({});
  });

  it("closes without asking once a save went through", () => {
    st().setNotSaved("nb", "disk full");
    st().setNotSaved("nb", null);
    st().requestCloseTab("nb");
    expect(st().confirm).toBeNull();
    expect(st().tabs.map((t) => t.id)).not.toContain("nb");
  });
});

describe("saving while typing", () => {
  const st = () => useStore.getState();
  beforeEach(() => useDrafts.setState({ text: {} }));
  const query = { id: "q1", name: "Q1", sql: "select 1", connection_id: "c1", tags: [], created_at: 1, updated_at: 1 } as SavedQuery;

  it("a saved query typed in while it saves stays unsaved, and closing asks", async () => {
    savedList = [query];
    useStore.setState({ tabs: [{ id: "sq", title: "Q1", sql: "select 1", connection_id: "c1", saved_query_id: "q1", dirty: true }], activeTabId: "sq", savedQueries: [query], confirm: null });
    let release!: () => void;
    saveGate = new Promise((r) => (release = r));
    const saving = st().saveTabQuery("sq");
    // Typed while the save is on its way (the editor marks the tab unsaved).
    setDraft("sq", "select 12");
    release();
    await saving;
    saveGate = null;
    expect(savedList[0].sql).toBe("select 1");
    expect(st().tabs[0].dirty).toBe(true);
    st().requestCloseTab("sq");
    expect(st().confirm?.reasons[0]).toMatch(/unsaved changes to its saved query/);
  });

  it("a saved query saved as it is becomes clean", async () => {
    savedList = [query];
    useStore.setState({ tabs: [{ id: "sq", title: "Q1", sql: "select 2", connection_id: "c1", saved_query_id: "q1", dirty: true }], savedQueries: [query], confirm: null });
    await st().saveTabQuery("sq");
    expect(savedList[0].sql).toBe("select 2");
    expect(st().tabs[0].dirty).toBe(false);
  });

  it("a file typed in while it saves stays unsaved", async () => {
    disk = { "/q/a.sql": { path: "/q/a.sql", text: "select 1", mtime_ms: 5 } };
    useStore.setState({ tabs: [{ id: "f", title: "a.sql", sql: "select 1;", connection_id: "c1", file_path: "/q/a.sql", file_text: "select 1", file_mtime: 5, dirty: true }], activeTabId: "f", confirm: null });
    let release!: () => void;
    writeGate = new Promise((r) => (release = r));
    const saving = st().saveTabFile("f");
    setDraft("f", "select 1; select 2");
    release();
    await saving;
    writeGate = null;
    expect(disk["/q/a.sql"].text).toBe("select 1;");
    expect(st().tabs[0]).toMatchObject({ file_text: "select 1;", file_mtime: 6, dirty: true });
    // Saved again without typing: clean.
    await st().saveTabFile("f");
    expect(st().tabs[0]).toMatchObject({ file_text: "select 1; select 2", dirty: false });
  });

  it("a file changed on disk since it was read offers Overwrite", async () => {
    disk = { "/q/a.sql": { path: "/q/a.sql", text: "from elsewhere", mtime_ms: 9 } };
    writeConflict = true;
    writes.length = 0;
    useStore.setState({ tabs: [{ id: "f", title: "a.sql", sql: "mine", connection_id: "c1", file_path: "/q/a.sql", file_text: "select 1", file_mtime: 5, dirty: true }], confirm: null });
    await st().saveTabFile("f");
    expect(writes).toEqual([{ path: "/q/a.sql", text: "mine", expected: 5 }]);
    expect(st().confirm?.confirmLabel).toBe("Overwrite");
    st().confirm!.onConfirm();
    await tick();
    writeConflict = false;
    expect(writes[1]).toEqual({ path: "/q/a.sql", text: "mine", expected: null });
    expect(disk["/q/a.sql"].text).toBe("mine");
    expect(st().tabs[0]).toMatchObject({ file_text: "mine", dirty: false });
  });
});

describe("files changed by another program", () => {
  const st = () => useStore.getState();
  beforeEach(() => {
    tauri.on = true;
    useStore.setState({ confirm: null });
    recordToasts();
  });

  it("a clean tab reloads from disk", async () => {
    disk = { "/q/a.sql": { path: "/q/a.sql", text: "select 2", mtime_ms: 8 } };
    useStore.setState({ tabs: [{ id: "f", title: "a.sql", sql: "select 1", connection_id: "c1", file_path: "/q/a.sql", file_text: "select 1", file_mtime: 5 }] });
    await st().checkFiles();
    expect(st().tabs[0]).toMatchObject({ sql: "select 2", file_text: "select 2", file_mtime: 8, dirty: false });
    expect(st().confirm).toBeNull();
    expect(toasts.at(-1)?.message).toMatch(/Reloaded a\.sql/);
  });

  it("a tab with unsaved edits asks once per change, and reloads only on yes", async () => {
    disk = { "/q/a.sql": { path: "/q/a.sql", text: "select 2", mtime_ms: 8 } };
    useStore.setState({ tabs: [{ id: "f", title: "a.sql", sql: "mine", connection_id: "c1", file_path: "/q/a.sql", file_text: "select 1", file_mtime: 5, dirty: true }] });
    await st().checkFiles();
    expect(st().tabs[0].sql).toBe("mine");
    expect(st().confirm?.confirmLabel).toBe("Reload from disk");
    useStore.setState({ confirm: null });
    // The window gets focus again, the file unchanged since: not asked again.
    await st().checkFiles();
    expect(st().confirm).toBeNull();
    // A new change asks again; yes reloads.
    disk["/q/a.sql"] = { path: "/q/a.sql", text: "select 3", mtime_ms: 9 };
    await st().checkFiles();
    st().confirm!.onConfirm();
    expect(st().tabs[0]).toMatchObject({ sql: "select 3", dirty: false });
  });
});

describe("transactions", () => {
  const st = () => useStore.getState();
  beforeEach(() => {
    txEnds.length = 0;
    txFail = false;
    useStore.setState({
      tabs: [{ id: "tx", title: "Tx", sql: "update t set a = 1", connection_id: "c1", auto_commit: false }],
      activeTabId: "tx",
      txOpen: {},
      confirm: null,
    });
    recordToasts();
  });

  it("a run that ends inside a transaction shows it; Commit ends it", async () => {
    inTx = true;
    await st().runSql("tx", "c1", "update t set a = 1");
    expect(st().txOpen).toEqual({ tx: "c1" });
    await st().endTransaction("tx", true);
    expect(txEnds).toEqual([["c1", "tx", true]]);
    expect(st().txOpen).toEqual({});
    expect(toasts.at(-1)?.message).toBe("Committed");
  });

  it("a failed Commit says why and reads the state again", async () => {
    tauri.on = true;
    txFail = true;
    useStore.setState({ txOpen: { tx: "c1" } });
    txState = true;
    await st().endTransaction("tx", true);
    expect(toasts.at(-1)).toMatchObject({ kind: "error", message: "connection lost" });
    expect(st().txOpen).toEqual({ tx: "c1" });
    // The server ended it anyway (the connection dropped): the badge goes.
    txState = false;
    await st().endTransaction("tx", true);
    expect(st().txOpen).toEqual({});
  });

  it("closing the tab asks before rolling back", () => {
    useStore.setState({ txOpen: { tx: "c1" } });
    st().requestCloseTab("tx");
    expect(st().tabs.map((t) => t.id)).toEqual(["tx"]);
    expect(st().confirm?.reasons.join(" ")).toMatch(/open transaction/);
    st().confirm!.onConfirm();
    expect(st().tabs.map((t) => t.id)).not.toContain("tx");
    expect(st().txOpen).toEqual({});
  });

  it("moving the tab to another connection asks first: Cancel stays, Commit ends it there and moves", async () => {
    useStore.setState({ txOpen: { tx: "c1" } });
    st().setTabConnection("tx", "c2");
    expect(st().tabs[0].connection_id).toBe("c1");
    expect(st().confirm?.title).toMatch(/open transaction/);
    // Cancel: the dialog closes, nothing else.
    st().askConfirm(null);
    expect(st().tabs[0].connection_id).toBe("c1");
    expect(txEnds).toEqual([]);

    st().setTabConnection("tx", "c2");
    expect(st().confirm?.confirmLabel).toBe("Commit and switch");
    expect(st().confirm?.alt?.label).toBe("Roll back and switch");
    st().confirm!.onConfirm();
    await tick();
    expect(txEnds).toEqual([["c1", "tx", true]]);
    expect(st().txOpen).toEqual({});
    expect(st().tabs[0].connection_id).toBe("c2");
  });

  it("a failed Rollback leaves the tab where its transaction is", async () => {
    tauri.on = true;
    txFail = true;
    txState = true;
    useStore.setState({ txOpen: { tx: "c1" } });
    st().setTabConnection("tx", "c2");
    st().confirm!.alt!.onConfirm();
    await tick();
    await tick();
    expect(txEnds).toEqual([["c1", "tx", false]]);
    expect(st().tabs[0].connection_id).toBe("c1");
    expect(st().txOpen).toEqual({ tx: "c1" });
  });

  it("moves at once without an open transaction", async () => {
    expect(await st().setTabConnection("tx", "c2")).toBe(true);
    expect(st().confirm).toBeNull();
    expect(st().tabs[0].connection_id).toBe("c2");
  });

  it("refuses while the tab runs, as the toolbar's Commit does", async () => {
    useStore.setState({ txOpen: { tx: "c1" }, runs: { tx: { jobId: "j", running: true, startedAt: 0, statements: [], activeIndex: null } } });
    expect(await st().setTabConnection("tx", "c2")).toBe(false);
    expect(st().confirm).toBeNull();
    expect(toasts.at(-1)?.message).toMatch(/Stop the query/);
    expect(txEnds).toEqual([]);
    expect(st().tabs[0].connection_id).toBe("c1");
  });

  it("refuses a Commit and switch when a run started while it asked", async () => {
    useStore.setState({ txOpen: { tx: "c1" } });
    const moving = st().setTabConnection("tx", "c2");
    expect(st().confirm?.confirmLabel).toBe("Commit and switch");
    useStore.setState({ runs: { tx: { jobId: "j", running: true, startedAt: 0, statements: [], activeIndex: null } } });
    st().confirm!.onConfirm();
    expect(await moving).toBe(false);
    expect(txEnds).toEqual([]);
    expect(st().tabs[0].connection_id).toBe("c1");
    expect(st().txOpen).toEqual({ tx: "c1" });
  });

  it("Cancel answers false", async () => {
    useStore.setState({ txOpen: { tx: "c1" } });
    const moving = st().setTabConnection("tx", "c2");
    // As the dialog's Cancel: closed, then told.
    const c = st().confirm!;
    st().askConfirm(null);
    c.onCancel!();
    expect(await moving).toBe(false);
  });
});

describe("opening a saved query", () => {
  const st = () => useStore.getState();
  const q = (id: string, connection_id: string | null) => ({ id, name: id, sql: "delete from t", connection_id, tags: [], created_at: 1, updated_at: 1 }) as SavedQuery;
  beforeEach(() => useStore.setState({ tabs: [{ id: "p", title: "Prod", sql: "", connection_id: "prod" }], activeTabId: "p" }));

  it("saved without a connection: opens with none chosen, not on the active tab's", () => {
    st().openSavedQuery(q("loose", null));
    const t = st().tabs.find((x) => x.saved_query_id === "loose")!;
    expect(t.connection_id).toBeNull();
  });

  it("saved with one: opens on it", () => {
    st().openSavedQuery(q("bound", "c1"));
    expect(st().tabs.find((x) => x.saved_query_id === "bound")!.connection_id).toBe("c1");
  });
});
