import { describe, expect, it, vi } from "vitest";
import type { JobRun } from "./lib/types";

vi.stubGlobal("localStorage", { getItem: () => null, setItem: () => {}, removeItem: () => {} });

let onRun: ((e: { job_id: string; run: JobRun }) => void) | null = null;
const run = (status: string, nodes: JobRun["nodes"] = []): JobRun => ({ id: 7, job_id: "j", trigger: "manual", started_at: 0, status, nodes }) as JobRun;

vi.mock("./lib/api", () => ({
  isTauri: () => true,
  toError: (e: unknown) => ({ kind: "internal", message: String(e) }),
  onJobRun: async (h: typeof onRun) => {
    onRun = h;
    return () => {};
  },
  onJobRunLog: async () => () => {},
  onJobEvent: async () => () => {},
  onAuthEvent: async () => () => {},
  api: {
    listJobs: async () => ({ jobs: [], running: [] }),
    runJob: async () => {
      // A step that fails at once: the run ends before runJob replies.
      onRun?.({ job_id: "j", run: run("error", [{ node_id: "n1", name: "a", status: "error", finished_at: 1, duration_ms: 1, error: "can't connect" } as never]) });
      return run("running");
    },
  },
}));

describe("job runs", () => {
  it("keeps the finished run when its events beat runJob's reply", async () => {
    const { useJobs } = await import("./jobsStore");
    await useJobs.getState().init();
    await useJobs.getState().run("j", ["n1"]);
    expect(useJobs.getState().runs.j.status).toBe("error");
    expect(useJobs.getState().running.j).toBe(false);
  });
});

describe("job Stop button", () => {
  it("stays while a run runs, even if an older job list arrives after it started", async () => {
    const { useJobs } = await import("./jobsStore");
    useJobs.setState({ runs: {}, running: {} });
    onRun?.({ job_id: "k", run: { ...run("running"), job_id: "k" } });
    expect(useJobs.getState().running.k).toBe(true);
    // listJobs (mocked) says nothing is running: read before the run started.
    await useJobs.getState().refresh();
    expect(useJobs.getState().running.k).toBe(true);
    onRun?.({ job_id: "k", run: { ...run("cancelled"), job_id: "k" } });
    expect(useJobs.getState().running.k).toBe(false);
    await useJobs.getState().refresh();
    expect(useJobs.getState().running.k).toBeFalsy();
  });
});

describe("job list refresh", () => {
  it("ends a run the app saved as finished when its event never came", async () => {
    const { useJobs } = await import("./jobsStore");
    const mocked = (await import("./lib/api")).api as unknown as { listJobs: () => Promise<unknown> };
    const before = mocked.listJobs;
    const saved = { ...run("error"), id: 5, job_id: "j5" };
    try {
      useJobs.setState({ runs: { j5: { ...run("running"), id: 5, job_id: "j5" } }, running: { j5: true } });
      // Still live in the app (or elsewhere): stays running whatever was saved.
      mocked.listJobs = async () => ({ jobs: [{ id: "j5", last_run: saved }], running: ["j5"], elsewhere: [] });
      await useJobs.getState().refresh();
      expect(useJobs.getState().runs.j5.status).toBe("running");
      expect(useJobs.getState().running.j5).toBe(true);
      mocked.listJobs = async () => ({ jobs: [{ id: "j5", last_run: saved }], running: [], elsewhere: ["j5"] });
      await useJobs.getState().refresh();
      expect(useJobs.getState().runs.j5.status).toBe("running");
      // Not live anywhere: the saved end stands, the run no longer shows as running.
      mocked.listJobs = async () => ({ jobs: [{ id: "j5", last_run: saved }], running: [], elsewhere: [] });
      await useJobs.getState().refresh();
      expect(useJobs.getState().runs.j5.status).toBe("error");
      expect(useJobs.getState().runs.j5.id).toBe(5);
      expect(useJobs.getState().running.j5).toBeFalsy();
      // An older saved run doesn't end a newer one.
      useJobs.setState({ runs: { j5: { ...run("running"), id: 6, job_id: "j5" } }, running: { j5: true } });
      await useJobs.getState().refresh();
      expect(useJobs.getState().runs.j5.status).toBe("running");
    } finally {
      mocked.listJobs = before;
    }
  });
});
