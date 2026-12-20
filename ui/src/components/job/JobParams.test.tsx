import { render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { Job } from "../../lib/types";
import { useStore } from "../../store";
import { JobParams, paramsSummary } from "./JobParams";

const job = { id: "j1", name: "Daily", nodes: [], edges: [], schedule: { enabled: false }, created_at: 0, updated_at: 0 } as unknown as Job;

describe("job parameters", () => {
  beforeEach(() => useStore.setState({ paramSets: [], loadParamSets: async () => {} } as never));
  afterEach(() => vi.restoreAllMocks());

  it("asks for :tenant; :run_date is the runner's, explained, not asked for", () => {
    render(<JobParams job={job} names={["run_date", "tenant"]} onChange={() => {}} onRunWith={() => {}} />);
    expect(screen.getByLabelText(":tenant")).toHaveAttribute("placeholder", "needs a value");
    expect(screen.queryByLabelText(":run_date")).toBeNull();
    expect(screen.getByLabelText("Run date")).toHaveTextContent("set by each run");
  });

  it("a job without parameters says so", () => {
    render(<JobParams job={job} names={[]} onChange={() => {}} onRunWith={() => {}} />);
    expect(screen.getByText("The job's SQL has no :name parameters.")).toBeInTheDocument();
  });

  it("sums up: its own values and set, else what still needs a value", () => {
    expect(paramsSummary({ ...job, params: { region: { value: "APAC", raw: false } } }, ["region"], "Prod")).toBe(':region = APAC · set "Prod"');
    expect(paramsSummary(job, ["run_date", "tenant"])).toBe("1 without a value");
    expect(paramsSummary(job, ["run_date"])).toBe("None");
  });
});
