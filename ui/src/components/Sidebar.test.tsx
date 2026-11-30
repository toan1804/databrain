import { act, render, screen } from "@testing-library/react";
import { beforeEach, describe, expect, it } from "vitest";
import type { RunningQuery } from "../lib/types";
import { useRunning } from "../runningStore";
import { ActivityRail } from "./Sidebar";

const run = (id: string, startedAgo: number): RunningQuery => ({
  id,
  owner: "mcp:1:abcd",
  origin: "mcp",
  run_key: "ai:mcp",
  place: { kind: "mcp" },
  connection_id: "pg",
  statement: 1,
  statements: 1,
  sql: "select 1",
  sql_cut: false,
  started_at: Date.now() - startedAgo,
  stopping: false,
});

beforeEach(() => useRunning.setState({ list: [], stopping: {} }));

describe("History in the side bar", () => {
  it("says how many queries run, once they have run a second", () => {
    render(<ActivityRail />);
    expect(screen.getByRole("button", { name: "History" })).toBeInTheDocument();
    act(() => useRunning.setState({ list: [run("a", 5_000), run("b", 3_000), run("c", 0)] }));
    expect(screen.getByRole("button", { name: "History · 2 running" })).toBeInTheDocument();
    act(() => useRunning.setState({ list: [] }));
    expect(screen.getByRole("button", { name: "History" })).toBeInTheDocument();
  });
});
