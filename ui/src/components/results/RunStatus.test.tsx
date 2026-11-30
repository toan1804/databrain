import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import type { StatementRun, TabRun } from "../../store";
import { ErrorView, RunSummary } from "./RunStatus";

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
