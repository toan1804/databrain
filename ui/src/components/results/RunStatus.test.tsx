import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import type { StatementRun } from "../../store";
import { ErrorView } from "./RunStatus";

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
