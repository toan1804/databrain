import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { useStore, type StatementRun, type TabRun } from "../../store";
import { ErrorView, Messages, RunSummary } from "./RunStatus";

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
