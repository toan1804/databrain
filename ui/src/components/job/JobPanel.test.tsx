import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { api } from "../../lib/api";
import { cronProblem, timeZoneProblem } from "../../lib/jobGraph";
import type { Job, ParamSpan } from "../../lib/types";
import { useStore } from "../../store";
import { JobPanel } from "./JobPanel";
import { useJobs } from "../../jobsStore";

const job = (sql: string): Job =>
  ({
    id: "j1",
    name: "Daily sales",
    nodes: [{ id: "n1", name: "sales", kind: "query", sql, x: 0, y: 0, load_mode: "append", connection_id: null }],
    edges: [],
    schedule: { enabled: false, mode: "daily", minutes: 60, at: "06:00", weekdays: [] },
    created_at: 0,
    updated_at: 0,
  }) as Job;
const spans = (...names: string[]) => names.map((name) => ({ name, start: 0, end: 0 })) as unknown as ParamSpan[];

describe("job parameters", () => {
  beforeEach(() => {
    vi.spyOn(api, "jobRuns").mockResolvedValue([]);
    vi.spyOn(api, "checkJobCron").mockImplementation(async (c) => cronProblem(c));
    vi.spyOn(api, "checkJobTimeZone").mockImplementation(async (z) => timeZoneProblem(z));
    vi.spyOn(api, "jobTimeZones").mockResolvedValue(["UTC"]);
    useStore.setState({ paramSets: [], loadParamSets: async () => {} } as never);
  });
  afterEach(() => vi.restoreAllMocks());

  it("fills :run_date itself, and runs for a date picked", async () => {
    vi.spyOn(api, "sqlParameters").mockResolvedValue(spans("run_date", "tenant"));
    const onRunWith = vi.fn();
    render(<JobPanel job={job("select * from sales where day = :run_date - 1 and tenant = :tenant")} canResume={false} onResume={() => {}} onRunWith={onRunWith} onChange={() => {}} onSelect={() => {}} />);
    // :tenant needs a value; :run_date is explained, not asked for.
    await waitFor(() => expect(screen.getByLabelText("Run date")).toHaveTextContent("the date (and time) the run is for"), { timeout: 2000 });
    expect(screen.getByText(":tenant")).toBeInTheDocument();
    expect(screen.queryByText(":run_date", { selector: "label" })).not.toBeInTheDocument();
    fireEvent.change(screen.getByLabelText("Date to run the job for"), { target: { value: "2026-11-16" } });
    fireEvent.click(screen.getByRole("button", { name: /Run for this date/ }));
    expect(onRunWith).toHaveBeenCalledWith({ values: { run_date: { value: "2026-11-16" } } });
  });

  it("shows nothing about it for a job that doesn't use it", async () => {
    vi.spyOn(api, "sqlParameters").mockResolvedValue(spans("tenant"));
    render(<JobPanel job={job("select * from sales where tenant = :tenant")} canResume={false} onResume={() => {}} onRunWith={() => {}} onChange={() => {}} onSelect={() => {}} />);
    await waitFor(() => expect(screen.getByText(":tenant")).toBeInTheDocument(), { timeout: 2000 });
    expect(screen.queryByLabelText("Run date")).not.toBeInTheDocument();
  });
});

describe("a run asked for by its notification", () => {
  const runs = [
    { id: 9, job_id: "j1", trigger: "schedule", started_at: 2_000, finished_at: 3_000, status: "success", nodes: [] },
    { id: 7, job_id: "j1", trigger: "schedule", started_at: 1_000, finished_at: 1_500, status: "error", error: "disk full", nodes: [] },
  ];
  beforeEach(() => {
    vi.spyOn(api, "jobRuns").mockResolvedValue(runs as never);
    vi.spyOn(api, "sqlParameters").mockResolvedValue([]);
    vi.spyOn(api, "checkJobCron").mockImplementation(async (c) => cronProblem(c));
    vi.spyOn(api, "checkJobTimeZone").mockImplementation(async (z) => timeZoneProblem(z));
    vi.spyOn(api, "jobTimeZones").mockResolvedValue(["UTC"]);
    useStore.setState({ paramSets: [], loadParamSets: async () => {} } as never);
  });
  afterEach(() => {
    vi.restoreAllMocks();
    useJobs.setState({ shownRun: {} });
  });

  it("is shown in full instead of the newest, once", async () => {
    useJobs.setState({ shownRun: { j1: 7 } });
    render(<JobPanel job={job("select 1")} canResume={false} onResume={() => {}} onRunWith={() => {}} onChange={() => {}} onSelect={() => {}} />);
    await waitFor(() => expect(screen.getByText("disk full")).toBeInTheDocument(), { timeout: 2000 });
    expect(screen.getByText("Failed")).toBeInTheDocument();
    // Taken: the request doesn't pick it again later.
    expect(useJobs.getState().shownRun).toEqual({});
  });

  it("asked for while shown, a run the list doesn't have yet is read again", async () => {
    // The panel loaded before the background runner's run 11 ended.
    const jobRuns = vi.spyOn(api, "jobRuns").mockResolvedValueOnce(runs as never);
    render(<JobPanel job={job("select 1")} canResume={false} onResume={() => {}} onRunWith={() => {}} onChange={() => {}} onSelect={() => {}} />);
    await waitFor(() => expect(screen.getByText("Succeeded")).toBeInTheDocument(), { timeout: 2000 });
    const newer = { id: 11, job_id: "j1", trigger: "background", started_at: 4_000, finished_at: 5_000, status: "error", error: "lock timeout", nodes: [] };
    jobRuns.mockResolvedValueOnce([newer, ...runs] as never);
    act(() => useJobs.setState({ shownRun: { j1: 11 } }));
    await waitFor(() => expect(screen.getByText("lock timeout")).toBeInTheDocument(), { timeout: 2000 });
    expect(jobRuns).toHaveBeenLastCalledWith("j1", 200);
    expect(useJobs.getState().shownRun).toEqual({});
  });

  it("older than the list, it is kept beside it; one no longer kept says so", async () => {
    const many = Array.from({ length: 40 }, (_, i) => ({ id: 100 - i, job_id: "j1", trigger: "schedule", started_at: 100 - i, finished_at: 101 - i, status: "success", nodes: [] }));
    const old = { id: 3, job_id: "j1", trigger: "schedule", started_at: 1, finished_at: 2, status: "error", error: "old failure", nodes: [] };
    vi.spyOn(api, "jobRuns").mockImplementation(async (_id, limit) => (limit === 200 ? [...many, old] : many.slice(0, 30)) as never);
    const toast = vi.fn();
    useStore.setState({ toast } as never);
    useJobs.setState({ shownRun: { j1: 3 } });
    render(<JobPanel job={job("select 1")} canResume={false} onResume={() => {}} onRunWith={() => {}} onChange={() => {}} onSelect={() => {}} />);
    await waitFor(() => expect(screen.getByText("old failure")).toBeInTheDocument(), { timeout: 2000 });
    // The list stays the newest 30, and the one asked for.
    expect(screen.getByRole("list", { name: "Earlier runs" }).querySelectorAll("li")).toHaveLength(31);

    act(() => useJobs.setState({ shownRun: { j1: 1 } }));
    await waitFor(() => expect(toast).toHaveBeenCalledWith("That run is no longer kept: the job's newest runs are shown", "info"));
    expect(useJobs.getState().shownRun).toEqual({});
  });

  it("without one, the newest run is shown", async () => {
    render(<JobPanel job={job("select 1")} canResume={false} onResume={() => {}} onRunWith={() => {}} onChange={() => {}} onSelect={() => {}} />);
    await waitFor(() => expect(screen.getByText("Succeeded")).toBeInTheDocument(), { timeout: 2000 });
    expect(screen.queryByText("disk full")).not.toBeInTheDocument();
  });
});

describe("resuming an earlier run", () => {
  const day = (d: string) => ({ run_date: { value: d, raw: false } });
  const runs = [
    { id: 9, job_id: "j1", trigger: "schedule", started_at: 2_000, finished_at: 3_000, status: "success", nodes: [{ node_id: "n1", name: "sales", status: "success" }], params: day("2026-12-14") },
    {
      id: 7,
      job_id: "j1",
      trigger: "schedule",
      started_at: 1_000,
      finished_at: 1_500,
      status: "error",
      error: "disk full",
      nodes: [{ node_id: "n1", name: "sales", status: "error", error: "disk full" }],
      params: day("2026-12-09"),
    },
  ];
  beforeEach(() => {
    vi.spyOn(api, "jobRuns").mockResolvedValue(runs as never);
    vi.spyOn(api, "sqlParameters").mockResolvedValue([]);
    vi.spyOn(api, "checkJobCron").mockImplementation(async (c) => cronProblem(c));
    vi.spyOn(api, "checkJobTimeZone").mockImplementation(async (z) => timeZoneProblem(z));
    vi.spyOn(api, "jobTimeZones").mockResolvedValue(["UTC"]);
    useStore.setState({ paramSets: [], loadParamSets: async () => {} } as never);
  });
  afterEach(() => vi.restoreAllMocks());

  it("a failed run for an earlier day is resumed for that day; one that worked has no Resume", async () => {
    const onResume = vi.fn();
    render(<JobPanel job={job("select 1")} canResume={false} onResume={onResume} onRunWith={() => {}} onChange={() => {}} onSelect={() => {}} />);
    await waitFor(() => expect(screen.getByText("Succeeded")).toBeInTheDocument(), { timeout: 2000 });
    expect(screen.queryByRole("button", { name: /Resume/ })).toBeNull();
    fireEvent.click(screen.getByRole("list", { name: "Earlier runs" }).querySelectorAll("button")[1]);
    const resume = await screen.findByRole("button", { name: /Resume/ });
    expect(resume).toHaveAttribute("title", expect.stringContaining("for 2026-12-09"));
    fireEvent.click(resume);
    expect(onResume).toHaveBeenCalledWith(7);
  });

  it("not while the job runs", async () => {
    render(<JobPanel job={job("select 1")} canResume={false} running onResume={() => {}} onRunWith={() => {}} onChange={() => {}} onSelect={() => {}} />);
    await waitFor(() => expect(screen.getByText("Succeeded")).toBeInTheDocument(), { timeout: 2000 });
    fireEvent.click(screen.getByRole("list", { name: "Earlier runs" }).querySelectorAll("button")[1]);
    await screen.findByText("Failed");
    expect(screen.queryByRole("button", { name: /Resume/ })).toBeNull();
  });

  it("the newest run's Resume resumes the newest", async () => {
    vi.spyOn(api, "jobRuns").mockResolvedValue([runs[1]] as never);
    const onResume = vi.fn();
    render(<JobPanel job={job("select 1")} canResume onResume={onResume} onRunWith={() => {}} onChange={() => {}} onSelect={() => {}} />);
    fireEvent.click(await screen.findByRole("button", { name: /Resume/ }, { timeout: 2000 }));
    expect(onResume).toHaveBeenCalledWith(undefined);
  });
});
