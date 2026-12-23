import { afterEach, describe, expect, it, vi } from "vitest";
import type { JobRun, JobSummary } from "./types";
import type { TabRun } from "../store/types";
import type { BackgroundExport } from "../exportsStore";
import type { BackgroundLoad } from "../loadsStore";

const { useStore } = await import("../store");
const { useJobs } = await import("../jobsStore");
const { useExports } = await import("../exportsStore");
const { useLoads } = await import("../loadsStore");
const { DETAIL_MAX, exportNotices, jobNotices, loadNotices, queryNotices, runnerNotices, watchBotNotices } = await import("./botNotices");

const initial = { store: useStore.getState(), jobs: useJobs.getState(), exports: useExports.getState(), loads: useLoads.getState() };
afterEach(() => {
  useStore.setState(initial.store, true);
  useJobs.setState(initial.jobs, true);
  useExports.setState(initial.exports, true);
  useLoads.setState(initial.loads, true);
  vi.restoreAllMocks();
});

const jobRun = (over: Partial<JobRun> = {}): JobRun =>
  ({
    id: 7,
    job_id: "j1",
    status: "running",
    trigger: "manual",
    started_at: 1_000,
    finished_at: null,
    nodes: [{ node_id: "n1", name: "load_sales", status: "running", rows: null, error: null, started_at: 1_000, finished_at: null, notices: [] }],
    ...over,
  }) as unknown as JobRun;
const JOBS = [{ id: "j1", name: "Nightly sales" }] as JobSummary[];
const done = (status: JobRun["status"], error: string | null = null) =>
  jobRun({ status, finished_at: 63_000, error, nodes: [{ ...jobRun().nodes[0], status: status === "success" ? "success" : "error", error, finished_at: 63_000 }] } as Partial<JobRun>);

describe("jobNotices", () => {
  it("tells a run seen running that ended, how, and opens it", () => {
    const [n] = jobNotices({ j1: jobRun() }, { j1: done("success") }, JOBS, {}, 70_000);
    expect(n).toMatchObject({ key: "job:7", tone: "success", text: 'Job "Nightly sales" finished' });
    expect(n.detail).toContain("1m 2s");
    const open = vi.spyOn(useJobs.getState(), "openRun").mockResolvedValue();
    n.action!.run();
    expect(open).toHaveBeenCalledWith("j1", 7);
    expect(jobNotices({ j1: jobRun() }, { j1: done("error", "relation \"sales\" does not exist") }, JOBS)[0]).toMatchObject({ tone: "error", text: 'Job "Nightly sales" failed' });
    expect(jobNotices({ j1: jobRun() }, { j1: done("error") }, [])[0]).toMatchObject({ text: 'Job "A job" failed' });
  });

  it("tells nothing for a stopped run, or one whose end the bar leaves out (its tab shows it, or it was hidden and a toast tells it)", () => {
    expect(jobNotices({ j1: jobRun() }, { j1: done("cancelled") }, JOBS)).toEqual([]);
    expect(jobNotices({ j1: jobRun() }, { j1: done("success") }, JOBS, { 7: true })).toEqual([]);
  });

  it("tells a background runner's run once the job no longer runs there, from its last run", () => {
    const jobs = [{ ...JOBS[0], last_run: done("error", "timeout") }] as JobSummary[];
    expect(runnerNotices({ j1: true }, {}, jobs)).toMatchObject([{ key: "job:7", tone: "error", text: 'Job "Nightly sales" failed' }]);
    expect(runnerNotices({ j1: true }, { j1: true }, jobs)).toEqual([]);
    expect(runnerNotices({}, {}, jobs)).toEqual([]);
    // Its last run not read as over yet, or stopped: nothing.
    expect(runnerNotices({ j1: true }, {}, [{ ...JOBS[0], last_run: jobRun() }] as JobSummary[])).toEqual([]);
    expect(runnerNotices({ j1: true }, {}, [{ ...JOBS[0], last_run: done("cancelled") }] as JobSummary[])).toEqual([]);
    expect(runnerNotices({ j1: true }, {}, [JOBS[0]])).toEqual([]);
  });

  it("tells nothing for a run still going, one not seen running, or another run", () => {
    expect(jobNotices({ j1: jobRun() }, { j1: jobRun({ nodes: [] }) }, JOBS)).toEqual([]);
    expect(jobNotices({}, { j1: done("success") }, JOBS)).toEqual([]);
    expect(jobNotices({ j1: done("error") }, { j1: done("error") }, JOBS)).toEqual([]);
    expect(jobNotices({ j1: jobRun({ id: 6 }) }, { j1: done("success") }, JOBS)).toEqual([]);
  });
});

const exp = (over: Partial<BackgroundExport> = {}): BackgroundExport => ({
  id: "e1",
  fileName: "all.csv",
  path: "/tmp/all.csv",
  source: "Revenue",
  phase: "writing",
  rows: 50_000,
  bytes: 1,
  started: 0,
  status: "running",
  ...over,
});

describe("exportNotices", () => {
  it("tells an export that wrote its file, with Show file, or failed, with why (cut)", () => {
    const [n] = exportNotices([exp()], [exp({ status: "done" })], null);
    expect(n).toMatchObject({ key: "export:e1", tone: "success", text: "Exported 50,000 rows to all.csv", detail: "From Revenue", action: { label: "Show file" } });
    const reveal = vi.spyOn(useExports.getState(), "reveal").mockImplementation(() => {});
    n.action!.run();
    expect(reveal).toHaveBeenCalledWith("e1");
    const [f] = exportNotices([exp()], [exp({ status: "failed", error: "x".repeat(500) })], null);
    expect(f).toMatchObject({ tone: "error", text: "The export to all.csv failed" });
    expect(Array.from(f.detail!)).toHaveLength(DETAIL_MAX);
    expect(f.detail!.endsWith("…")).toBe(true);
  });

  it("leaves out one its dialog shows, and one not seen running", () => {
    expect(exportNotices([exp()], [exp({ status: "done" })], "e1")).toEqual([]);
    expect(exportNotices([], [exp({ status: "done" })], null)).toEqual([]);
    expect(exportNotices([exp({ status: "done" })], [exp({ status: "done" })], null)).toEqual([]);
  });
});

const load = (over: Partial<BackgroundLoad> = {}): BackgroundLoad => ({ id: "l1", table: "orders", target: "Shop (Postgres)", done: 0, total: 1000, started: 0, status: "running", ...over });

describe("loadNotices", () => {
  it("tells a load that ended, unless its dialog shows it", () => {
    expect(loadNotices([load()], [load({ status: "done", done: 1000 })], null)).toEqual([
      { key: "load:l1", tone: "success", text: "Loaded 1,000 rows into orders", detail: "Shop (Postgres)" },
    ]);
    expect(loadNotices([load({ label: "Test data into orders" })], [load({ label: "Test data into orders", status: "failed", error: "permission denied" })], null)).toEqual([
      { key: "load:l1", tone: "error", text: "Test data into orders failed", detail: "permission denied" },
    ]);
    expect(loadNotices([load()], [load({ status: "done" })], "l1")).toEqual([]);
  });
});

const tabRun = (over: Partial<TabRun> = {}): TabRun => ({ jobId: "q", running: true, startedAt: 5, statements: [], activeIndex: null, ...over });
const TABS = [
  { id: "t1", title: "Query 1", sql: "", connection_id: "c1" },
  { id: "t2", title: "Big report", sql: "", connection_id: "c1" },
  { id: "nb", title: "Notebook", sql: "", connection_id: "c1", notebook_id: "n1" },
];

describe("queryNotices", () => {
  it("tells a query that ended in a tab not in front, with its rows and time, and opens the tab", () => {
    const result = { total_rows: 1234 } as never;
    const [n] = queryNotices(
      { t2: tabRun() },
      { t2: tabRun({ running: false, finishedStatus: "success", durationMs: 83_000, statements: [{ status: "success", result } as never] }) },
      TABS as never,
      ["t1"],
    );
    expect(n).toMatchObject({ key: "query:t2:5", tone: "success", text: 'The query in "Big report" finished', detail: "1,234 rows · 1m 23s", action: { label: "Open tab" } });
    useStore.setState({ tabs: TABS as never, activeTabId: "t1" });
    n.action!.run();
    expect(useStore.getState().activeTabId).toBe("t2");
    const [f] = queryNotices(
      { t2: tabRun() },
      { t2: tabRun({ running: false, finishedStatus: "error", statements: [{ status: "error", error: { message: "syntax error at or near \"selec\"" } } as never] }) },
      TABS as never,
      ["t1"],
    );
    expect(f).toMatchObject({ tone: "error", text: 'The query in "Big report" failed', detail: 'syntax error at or near "selec"' });
  });

  it("tells nothing for a tab on screen, a stopped run, a notebook cell or a closed tab", () => {
    const end = tabRun({ running: false, finishedStatus: "success" });
    expect(queryNotices({ t1: tabRun() }, { t1: end }, TABS as never, ["t1"])).toEqual([]);
    // In front of the other pane of a split.
    expect(queryNotices({ t2: tabRun() }, { t2: end }, TABS as never, ["t1", "t2"])).toEqual([]);
    expect(queryNotices({ t2: tabRun() }, { t2: { ...end, finishedStatus: "cancelled" } }, TABS as never, ["t1"])).toEqual([]);
    expect(queryNotices({ nb: tabRun() }, { nb: end }, TABS as never, ["t1"])).toEqual([]);
    expect(queryNotices({ "nb:cell": tabRun() }, { "nb:cell": end }, TABS as never, ["t1"])).toEqual([]);
    expect(queryNotices({ t2: end }, { t2: end }, TABS as never, ["t1"])).toEqual([]);
    // A refresh of one result keeps the run's own numbers.
    expect(queryNotices({ t2: tabRun({ refreshOf: 0 }) }, { t2: end }, TABS as never, ["t1"])).toEqual([]);
    // Ended without a result to count: its time only, or nothing.
    expect(queryNotices({ t2: tabRun() }, { t2: { ...end, durationMs: 4_000 } }, TABS as never, ["t1"])[0].detail).toBe("4.00 s");
    expect(queryNotices({ t2: tabRun() }, { t2: end }, TABS as never, ["t1"])[0].detail).toBeUndefined();
  });
});

describe("watchBotNotices", () => {
  it("tells what ends in each store until stopped", () => {
    const tell = vi.fn();
    const stop = watchBotNotices(tell);
    useJobs.setState({ jobs: JOBS, runs: { j1: jobRun() } });
    useJobs.setState({ runs: { j1: done("success") } });
    useJobs.setState({ elsewhere: { j2: true } });
    useJobs.setState({ jobs: [...JOBS, { id: "j2", name: "Runner job", last_run: { ...done("success"), id: 9, job_id: "j2" } } as never], elsewhere: {} });
    useExports.setState({ items: [exp()] });
    useExports.setState({ items: [exp({ status: "failed", error: "disk full" })] });
    useLoads.setState({ items: [load()] });
    useLoads.setState({ items: [load({ status: "done", done: 3 })] });
    useStore.setState({ tabs: TABS as never, activeTabId: "t1", runs: { t2: tabRun() } });
    useStore.setState({ runs: { t2: tabRun({ running: false, finishedStatus: "success" }) } });
    expect(tell.mock.calls.map(([n]) => n.key)).toEqual(["job:7", "job:9", "export:e1", "load:l1", "query:t2:5"]);
    stop();
    useJobs.setState({ runs: { j1: jobRun({ id: 8 }) } });
    useJobs.setState({ runs: { j1: done("success") } });
    expect(tell).toHaveBeenCalledTimes(5);
  });
});
