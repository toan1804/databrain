import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { JobRun, JobSummary } from "./lib/types";

const { api } = await import("./lib/api");
const { useJobs } = await import("./jobsStore");
const { useBotJobs, watchAway, SEEN_KEY } = await import("./botJobsStore");

const day = (offset: number, hour = 6) => {
  const d = new Date();
  return new Date(d.getFullYear(), d.getMonth(), d.getDate() + offset, hour).getTime();
};
const failed = (id: number, at: number): JobRun =>
  ({
    id,
    job_id: "j1",
    trigger: "schedule",
    started_at: at,
    finished_at: at + 1_000,
    status: "error",
    error: "ORA-00942",
    nodes: [{ node_id: "n1", name: "load", status: "error", finished_at: at + 1_000, duration_ms: 1 }],
  }) as JobRun;
const job = (id: string, enabled: boolean, last: JobRun | null): JobSummary =>
  ({ id, name: id === "j1" ? "job_a" : "manual_job", node_count: 1, step_names: [], schedule: { enabled, mode: "daily", minutes: 0, at: "06:00", weekdays: [] }, last_run: last, updated_at: 1 }) as JobSummary;

const jobsAtStart = useJobs.getState();
const botAtStart = useBotJobs.getState();

beforeEach(() => {
  (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
  localStorage.clear();
});

afterEach(() => {
  delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
  useJobs.setState(jobsAtStart, true);
  useBotJobs.setState(botAtStart, true);
  vi.restoreAllMocks();
});

describe("useBotJobs", () => {
  it("reads scheduled jobs only, and a job's runs again only when its last run changed", async () => {
    const run = failed(1, day(-1));
    useJobs.setState({ jobs: [job("j1", true, run), job("j2", false, failed(2, day(-1)))] });
    const getJob = vi.spyOn(api, "getJob").mockResolvedValue({ id: "j1", name: "job_a", nodes: [{ id: "n1" }] } as never);
    const runs = vi.spyOn(api, "jobRuns").mockResolvedValue([run]);
    const list = await useBotJobs.getState().read();
    expect(list.map((a) => a.name)).toEqual(["job_a"]);
    expect(runs).toHaveBeenCalledTimes(1);
    expect(runs.mock.calls[0][0]).toBe("j1");
    await useBotJobs.getState().read();
    expect(runs).toHaveBeenCalledTimes(1);
    // A new run: read again (it loaded the day).
    const ok = { ...run, id: 3, status: "success", nodes: [{ ...run.nodes[0], status: "success" }] } as JobRun;
    runs.mockResolvedValue([ok, run]);
    useJobs.setState({ jobs: [job("j1", true, ok)] });
    expect(await useBotJobs.getState().read()).toEqual([]);
    expect(useBotJobs.getState().attention).toEqual([]);
    expect(getJob).toHaveBeenCalledTimes(2);
  });

  it("keeps a dismissal across restarts", async () => {
    const run = failed(1, day(-1));
    useJobs.setState({ jobs: [job("j1", true, run)] });
    vi.spyOn(api, "getJob").mockResolvedValue({ id: "j1", name: "job_a", nodes: [{ id: "n1" }] } as never);
    vi.spyOn(api, "jobRuns").mockResolvedValue([run]);
    const [a] = await useBotJobs.getState().read(true);
    useBotJobs.getState().dismiss(a);
    const saved = JSON.parse(localStorage.getItem("db.bot.dismissedDays")!);
    expect(Object.keys(saved.j1)).toEqual([a.days[0].day]);
  });
});

describe("watchAway", () => {
  it("tells, on start, the scheduled jobs that failed since the window was last in front", async () => {
    const run = failed(1, day(-1, 3));
    vi.spyOn(api, "listJobs").mockResolvedValue({ jobs: [job("j1", true, run)], running: [], elsewhere: [] } as never);
    vi.spyOn(api, "getJob").mockResolvedValue({ id: "j1", name: "job_a", nodes: [{ id: "n1" }] } as never);
    vi.spyOn(api, "jobRuns").mockResolvedValue([run]);
    vi.spyOn(document, "hasFocus").mockReturnValue(true);
    localStorage.setItem(SEEN_KEY, String(day(-1, 3) - 60_000));
    const tell = vi.fn();
    const off = watchAway(tell, vi.fn());
    await vi.waitFor(() => expect(tell).toHaveBeenCalledTimes(1));
    expect(tell.mock.calls[0][0]).toMatchObject({ kicker: "While you were away", text: "job_a failed" });
    expect(Number(localStorage.getItem(SEEN_KEY))).toBeGreaterThan(day(-1, 3));
    off();
  });

  it("set up again before its first look ended (the bot's settings loaded): the next watch still tells", async () => {
    const run = failed(1, day(-1, 3));
    vi.spyOn(api, "listJobs").mockResolvedValue({ jobs: [job("j1", true, run)], running: [], elsewhere: [] } as never);
    vi.spyOn(api, "getJob").mockResolvedValue({ id: "j1", name: "job_a", nodes: [{ id: "n1" }] } as never);
    vi.spyOn(api, "jobRuns").mockResolvedValue([run]);
    vi.spyOn(document, "hasFocus").mockReturnValue(true);
    localStorage.setItem(SEEN_KEY, String(day(-1, 3) - 60_000));
    const first = vi.fn();
    watchAway(first, vi.fn())();
    const tell = vi.fn();
    const off = watchAway(tell, vi.fn());
    await vi.waitFor(() => expect(tell).toHaveBeenCalledTimes(1));
    expect(first).not.toHaveBeenCalled();
    off();
  });

  it("the user left again while it read: told on the next return, from the first time away", async () => {
    const run = failed(1, day(-1, 3));
    const listed = vi.spyOn(api, "listJobs").mockResolvedValue({ jobs: [job("j1", true, run)], running: [], elsewhere: [] } as never);
    vi.spyOn(api, "getJob").mockResolvedValue({ id: "j1", name: "job_a", nodes: [{ id: "n1" }] } as never);
    vi.spyOn(api, "jobRuns").mockResolvedValue([run]);
    const focused = vi.spyOn(document, "hasFocus").mockReturnValue(true);
    const seen = day(-1, 3) - 60_000;
    localStorage.setItem(SEEN_KEY, String(seen));
    // Away again before the list came back.
    listed.mockImplementationOnce(async () => {
      focused.mockReturnValue(false);
      window.dispatchEvent(new Event("blur"));
      return { jobs: [job("j1", true, run)], running: [], elsewhere: [] } as never;
    });
    const tell = vi.fn();
    const off = watchAway(tell, vi.fn());
    await vi.waitFor(() => expect(listed).toHaveBeenCalledTimes(1));
    await new Promise((r) => setTimeout(r, 20));
    expect(tell).not.toHaveBeenCalled();
    expect(Number(localStorage.getItem(SEEN_KEY))).toBe(seen);
    focused.mockReturnValue(true);
    window.dispatchEvent(new Event("focus"));
    await vi.waitFor(() => expect(tell).toHaveBeenCalledTimes(1));
    expect(tell.mock.calls[0][0].key).toBe(`away:${seen}`);
    off();
  });

  it("says nothing for failures from before, nor on a first start", async () => {
    const run = failed(1, day(-1, 3));
    vi.spyOn(api, "listJobs").mockResolvedValue({ jobs: [job("j1", true, run)], running: [], elsewhere: [] } as never);
    vi.spyOn(api, "getJob").mockResolvedValue({ id: "j1", name: "job_a", nodes: [{ id: "n1" }] } as never);
    vi.spyOn(api, "jobRuns").mockResolvedValue([run]);
    vi.spyOn(document, "hasFocus").mockReturnValue(true);
    const tell = vi.fn();
    // First start: nothing kept.
    let off = watchAway(tell, vi.fn());
    off();
    expect(localStorage.getItem(SEEN_KEY)).not.toBeNull();
    // Seen after the failure.
    localStorage.setItem(SEEN_KEY, String(day(-1, 3) + 60_000));
    off = watchAway(tell, vi.fn());
    await vi.waitFor(() => expect(Number(localStorage.getItem(SEEN_KEY))).toBeGreaterThan(day(-1, 3) + 60_000));
    expect(tell).not.toHaveBeenCalled();
    off();
  });

  it("tells a failure that ended while the window was behind another, when it comes back", async () => {
    const focused = vi.spyOn(document, "hasFocus").mockReturnValue(true);
    vi.spyOn(api, "listJobs").mockResolvedValue({ jobs: [], running: [], elsewhere: [] } as never);
    const tell = vi.fn();
    const off = watchAway(tell, vi.fn());
    focused.mockReturnValue(false);
    window.dispatchEvent(new Event("blur"));
    const left = Number(localStorage.getItem(SEEN_KEY));
    const run = failed(1, Math.max(left + 1, Date.now()));
    vi.spyOn(api, "listJobs").mockResolvedValue({ jobs: [job("j1", true, run)], running: [], elsewhere: [] } as never);
    vi.spyOn(api, "getJob").mockResolvedValue({ id: "j1", name: "job_a", nodes: [{ id: "n1" }] } as never);
    vi.spyOn(api, "jobRuns").mockResolvedValue([run]);
    focused.mockReturnValue(true);
    window.dispatchEvent(new Event("focus"));
    await vi.waitFor(() => expect(tell).toHaveBeenCalledTimes(1));
    expect(tell.mock.calls[0][0].key).toBe(`away:${left}`);
    off();
  });
});
