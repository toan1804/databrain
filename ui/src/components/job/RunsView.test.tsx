import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { api } from "../../lib/api";
import type { Job, JobRun, NodeRunRecord } from "../../lib/types";
import { useStore } from "../../store";
import { useJobs } from "../../jobsStore";
import { RunsView, useRunDays } from "./RunsView";
import { dayLabel, lastDays } from "./runDays";
import { today } from "./runDate";

const job: Job = {
  id: "j1",
  name: "Daily sales",
  nodes: [
    { id: "a", name: "orders", kind: "query", sql: "select 1", x: 0, y: 0, load_mode: "append", connection_id: null },
    { id: "b", name: "load_sales", kind: "load", sql: "", x: 0, y: 200, load_mode: "replace", connection_id: null },
  ],
  edges: [{ from: "a", to: "b" }],
  schedule: { enabled: true, mode: "daily", minutes: 60, at: "10:00", weekdays: [] },
  created_at: 0,
  updated_at: 0,
} as Job;
const days = lastDays(7, today());
const rec = (node_id: string, status: NodeRunRecord["status"], error?: string): NodeRunRecord => ({ node_id, name: node_id === "a" ? "orders" : "load_sales", status, finished_at: 1, duration_ms: 1200, rows: 10, error });
let nextId = 1;
const run = (day: string, status: JobRun["status"], nodes: NodeRunRecord[], extra: Partial<JobRun> = {}): JobRun =>
  ({ id: nextId++, job_id: "j1", trigger: "schedule", started_at: new Date(`${day}T10:00`).getTime(), finished_at: 1, status, nodes, params: { run_date: { value: day, raw: false } }, ...extra }) as JobRun;
const ok = (day: string) => run(day, "success", [rec("a", "success"), rec("b", "success")]);
const bad = (day: string, why = "connection refused") => run(day, "error", [rec("a", "success"), rec("b", "error", why)], { error: why });

function Runs({ runs, running = false, runDateUsed = false, on = {} }: { runs: JobRun[] | null; running?: boolean; runDateUsed?: boolean; on?: Record<string, (...a: never[]) => unknown> }) {
  const d = useRunDays(runs, job.nodes, 7);
  return (
    <RunsView
      job={job}
      steps={job.nodes}
      runs={runs}
      days={d}
      range={7}
      onRange={() => {}}
      running={running}
      runDateUsed={runDateUsed}
      onResume={(on.onResume as never) ?? (() => {})}
      onRunWith={(on.onRunWith as never) ?? (() => {})}
      onRunNow={() => {}}
      onOpenStep={(on.onOpenStep as never) ?? (() => {})}
      reload={(on.reload as never) ?? (async () => runs ?? [])}
    />
  );
}

describe("job runs by day", () => {
  beforeEach(() => vi.spyOn(api, "jobRunLog").mockResolvedValue([]));
  afterEach(() => {
    vi.restoreAllMocks();
    useJobs.setState({ shownRun: {} });
  });

  it("a job that never ran says so, with Run now", () => {
    render(<Runs runs={[]} />);
    expect(screen.getByText("No runs yet")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /Run now/ })).toBeInTheDocument();
  });

  it("names the days never loaded; Resume all resumes their runs, the oldest day first", () => {
    const d13 = bad(days[2]);
    const d14 = bad(days[3]);
    const d16 = bad(days[5]);
    const runs = [ok(days[6]), d16, ok(days[4]), d14, d13, ok(days[1]), ok(days[0])];
    const onResume = vi.fn();
    render(<Runs runs={runs} on={{ onResume }} />);
    const banner = screen.getByRole("alert");
    expect(banner).toHaveTextContent(`3 days were never loaded: ${[days[2], days[3], days[5]].map(dayLabel).join(", ")}`);
    fireEvent.click(within(banner).getByRole("button", { name: /Resume all/ }));
    expect(onResume).toHaveBeenCalledWith([d13.id, d14.id, d16.id]);
    // Each failed day has its own, named for it.
    fireEvent.click(screen.getAllByRole("button", { name: `Resume ${dayLabel(days[3])}` })[0]);
    expect(onResume).toHaveBeenLastCalledWith([d14.id]);
    // The header has no Resume of its own: only days do.
    expect(screen.queryByRole("button", { name: /^Resume$/ })).toBeNull();
  });

  it("one failed day: the banner resumes that day; a day fixed by a resume is no longer listed", () => {
    const failed = bad(days[5]);
    render(<Runs runs={[ok(days[6]), failed]} />);
    expect(screen.getByRole("alert")).toHaveTextContent(`${dayLabel(days[5])} was never loaded`);
    expect(within(screen.getByRole("alert")).getByRole("button", { name: `Resume ${dayLabel(days[5])}` })).toBeInTheDocument();
    document.body.innerHTML = "";
    const resumed = run(days[5], "success", [rec("b", "success")], { trigger: "resume" });
    render(<Runs runs={[resumed, ok(days[6]), failed]} />);
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("no warning when nothing failed; no Resume while the job runs", () => {
    render(<Runs runs={[ok(days[6]), ok(days[5])]} />);
    expect(screen.queryByRole("alert")).toBeNull();
    document.body.innerHTML = "";
    render(<Runs runs={[ok(days[6]), bad(days[5])]} running />);
    expect(within(screen.getByRole("alert")).getByRole("button", { name: /Resume/ })).toBeDisabled();
  });

  it("a cell shows that step on that day: its error, numbers and a way to the step", () => {
    const onOpenStep = vi.fn();
    render(<Runs runs={[ok(days[6]), bad(days[5], "disk full")]} on={{ onOpenStep }} />);
    // The newest failure is shown at first.
    const details = screen.getByRole("region", { name: "Step run" });
    expect(details).toHaveTextContent("disk full");
    expect(details).toHaveTextContent("Failed");
    fireEvent.click(screen.getByRole("button", { name: `orders on ${dayLabel(days[6])}: Succeeded` }));
    expect(screen.getByRole("region", { name: "Step run" })).toHaveTextContent("Rows 10");
    fireEvent.click(within(screen.getByRole("region", { name: "Step run" })).getByRole("button", { name: "Open step" }));
    expect(onOpenStep).toHaveBeenCalledWith("a");
  });

  it("runs for a date picked, only when the SQL uses :run_date", () => {
    const onRunWith = vi.fn();
    render(<Runs runs={[ok(days[6])]} on={{ onRunWith }} />);
    expect(screen.queryByRole("button", { name: /Run for a date/ })).toBeNull();
    document.body.innerHTML = "";
    render(<Runs runs={[ok(days[6])]} runDateUsed on={{ onRunWith }} />);
    fireEvent.click(screen.getByRole("button", { name: /Run for a date/ }));
    fireEvent.change(screen.getByLabelText("Date to run the job for"), { target: { value: "2026-11-16" } });
    fireEvent.click(screen.getByRole("button", { name: /^Run$/ }));
    expect(onRunWith).toHaveBeenCalledWith({ values: { run_date: { value: "2026-11-16" } } });
  });
});

describe("a run asked for by its notification", () => {
  beforeEach(() => vi.spyOn(api, "jobRunLog").mockResolvedValue([]));
  afterEach(() => {
    vi.restoreAllMocks();
    useJobs.setState({ shownRun: {} });
  });

  it("is shown, once, even when older than the days shown", () => {
    const old = run("2026-01-05", "error", [rec("a", "error", "old failure")]);
    useJobs.setState({ shownRun: { j1: old.id } });
    render(<Runs runs={[ok(days[6]), old]} />);
    expect(screen.getByRole("region", { name: "Step run" })).toHaveTextContent("old failure");
    expect(useJobs.getState().shownRun).toEqual({});
  });

  it("one the list doesn't have yet is read again; one no longer kept says so", async () => {
    const newer = bad(days[6], "lock timeout");
    const reload = vi.fn(async () => [newer]);
    render(<Runs runs={[ok(days[5])]} on={{ reload }} />);
    act(() => useJobs.setState({ shownRun: { j1: newer.id } }));
    // The effect runs on a new request once the list is there.
    await waitFor(() => expect(reload).toHaveBeenCalled());
    const toast = vi.fn();
    useStore.setState({ toast } as never);
    document.body.innerHTML = "";
    useJobs.setState({ shownRun: { j1: 999 } });
    render(<Runs runs={[ok(days[5])]} on={{ reload: async () => [ok(days[5])] }} />);
    await waitFor(() => expect(toast).toHaveBeenCalledWith("That run is no longer kept: the job's newest runs are shown", "info"));
    expect(useJobs.getState().shownRun).toEqual({});
  });
});
