import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { useStore, type StatementRun, type TabRun } from "../../store";
import { ErrorView, Messages, RunningView, RunSummary } from "./RunStatus";

const stmt = (error: { kind: string; message: string; code?: string }): StatementRun =>
  ({ status: "cancelled", error, plan: { index: 0, sql: "select 1", start: 0, end: 8 } }) as unknown as StatementRun;

describe("a stopped statement", () => {
  it("says why when it was stopped for a reason", () => {
    render(<ErrorView stmt={stmt({ kind: "cancelled", code: "stopped", message: "Stopped by the user in DataBrain (History)" })} tabId="t" count={1} />);
    expect(screen.getByRole("alert")).toHaveTextContent("Stopped by the user in DataBrain (History)");
    expect(screen.getByRole("alert")).not.toHaveTextContent("Query cancelled");
  });

  it("is just cancelled after a plain Stop", () => {
    render(<ErrorView stmt={stmt({ kind: "cancelled", message: "cancelled" })} tabId="t" count={1} />);
    expect(screen.getByRole("alert")).toHaveTextContent("Query cancelled");
  });
});

describe("the tab's status line after a stop", () => {
  it("says why it was stopped, or just Cancelled", () => {
    const run = (stopReason?: string) => ({ jobId: "j", running: false, startedAt: 0, finishedStatus: "cancelled", stopReason, durationMs: 1200, statements: [] }) as unknown as TabRun;
    const { rerender } = render(<RunSummary run={run("Stopped by the assistant")} />);
    expect(screen.getByText(/Stopped by the assistant ·/)).toBeInTheDocument();
    rerender(<RunSummary run={run()} />);
    expect(screen.getByText(/Cancelled ·/)).toBeInTheDocument();
  });
});

describe("a statement's trace in Messages", () => {
  const traced = (durationMs: number) =>
    ({
      status: "done",
      notices: [],
      durationMs,
      rowsAffected: null,
      plan: { index: 0, sql: "select 1", start: 0, end: 8 },
      trace: { phases: [{ phase: "server", start_us: 0, us: durationMs * 1000 }], session: { cached: true } },
    }) as unknown as StatementRun;
  const run = (s: StatementRun) => ({ jobId: "j", running: false, startedAt: 0, statements: [s] }) as unknown as TabRun;

  it("is folded for a quick statement and open for a slow one", () => {
    useStore.setState({ slowQuerySeconds: 5 });
    const { rerender, container } = render(<Messages run={run(traced(20))} />);
    const details = () => container.querySelector("details")!;
    expect(details().open).toBe(false);
    expect(screen.getByText("Trace")).toBeInTheDocument();
    rerender(<Messages run={run(traced(6000))} />);
    expect(details().open).toBe(true);
    expect(screen.getByLabelText("On the server: 6.00 s")).toBeInTheDocument();
    // No trace (traces off): nothing to open.
    rerender(<Messages run={run({ ...traced(20), trace: undefined })} />);
    expect(container.querySelector("details")).toBeNull();
  });
});

describe("a running statement", () => {
  const SQL = "select pg_sleep(60)";
  const start = () => {
    useStore.getState().handleJobEvent({ type: "statement_started", job_id: "j1", tab_id: "t1", index: 0, sql: SQL });
  };
  const run = () => useStore.getState().runs.t1;

  it("shows the phase it is in, as said, then the trace when it ends", () => {
    useStore.setState({
      runs: {
        t1: { jobId: "j1", running: true, startedAt: Date.now(), statements: [{ status: "pending", notices: [], plan: { index: 0, sql: SQL, start: 0, end: SQL.length } }] } as unknown as TabRun,
      },
    });
    start();
    const ev = (phase: "session" | "submit" | "server", at_us: number, step?: "connect") =>
      useStore.getState().handleJobEvent({ type: "phase_started", job_id: "j1", tab_id: "t1", index: 0, phase, step, at_us });
    ev("session", 0);
    ev("session", 50, "connect");
    const { rerender } = render(<RunningView run={run()} tabId="t1" />);
    expect(screen.getByRole("status")).toHaveTextContent("Getting a session: connecting and signing in");
    ev("submit", 1_000);
    ev("server", 2_000);
    rerender(<RunningView run={run()} tabId="t1" />);
    expect(screen.getByRole("status")).toHaveTextContent(/^Running on the server · /);
    expect(screen.getByLabelText(/^On the server: /)).toBeInTheDocument();
    // A notebook cell's output: the line only.
    const cell = render(<RunningView run={run()} tabId="t1" compact />);
    expect(cell.getAllByRole("status").pop()).toHaveTextContent(/^Running on the server · /);
    expect(cell.container.querySelector('[aria-label^="On the server: "]')).toBeNull();
    cell.unmount();
    // Messages shows it too while it runs.
    const m = render(<Messages run={run()} />);
    expect(m.getByText("Trace so far")).toBeInTheDocument();
    m.unmount();
    useStore.getState().handleJobEvent({
      type: "statement_finished",
      job_id: "j1",
      tab_id: "t1",
      index: 0,
      result: null,
      output: null,
      rows_affected: null,
      duration_ms: 5,
      notices: [],
      trace: { phases: [{ phase: "server", start_us: 0, us: 5000 }] },
    });
    expect(run().statements[0].live).toBeUndefined();
    expect(run().statements[0].trace).toBeDefined();
  });

  it("ignores a phase of a statement that isn't running", () => {
    useStore.setState({
      runs: {
        t1: { jobId: "j1", running: true, startedAt: Date.now(), statements: [{ status: "done", notices: [], plan: { index: 0, sql: SQL, start: 0, end: SQL.length } }] } as unknown as TabRun,
      },
    });
    useStore.getState().handleJobEvent({ type: "phase_started", job_id: "j1", tab_id: "t1", index: 0, phase: "server", at_us: 1 });
    expect(run().statements[0].live).toBeUndefined();
  });
});
