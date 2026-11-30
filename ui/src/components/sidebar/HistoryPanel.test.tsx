import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { HistoryEntry, HistoryQuery, RunningQuery } from "../../lib/types";
import { useJobs } from "../../jobsStore";
import { useRunning } from "../../runningStore";
import { api } from "../../lib/api";
import { useStore } from "../../store";
import { HistoryPanel } from "./HistoryPanel";

const entry: HistoryEntry = {
  id: 7,
  connection_id: "pg",
  connection_name: "Sales",
  sql: "select count(*) from orders",
  started_at: Date.now(),
  duration_ms: 12,
  rows: 1,
  status: "success",
  error: null,
  origin: "user",
  output_handle: null,
  result_id: null,
};
const queries: HistoryQuery[] = [];

beforeEach(() => {
  queries.length = 0;
  vi.spyOn(api, "listHistory").mockImplementation(async (q) => {
    queries.push(q);
    return [entry];
  });
  const conn = (id: string, name: string) => ({ id, name, connected: false, config: { kind: "postgres", auth: { method: "none" }, options: {} } });
  useStore.setState({ connections: [conn("pg", "Sales"), conn("pg2", "Sales copy")] as never, tabs: [] });
});

describe("History panel", () => {
  it("sends the connection and status filters with the search", async () => {
    const user = userEvent.setup();
    render(<HistoryPanel />);
    await screen.findByText(/select count/);
    await user.selectOptions(screen.getByRole("combobox", { name: "Connection" }), "pg");
    await user.selectOptions(screen.getByRole("combobox", { name: "Status" }), "error");
    await waitFor(() => expect(queries.at(-1)).toMatchObject({ connection_id: "pg", status: "error" }));
  });

  it("runs an entry again in a new tab, on its connection or another one", async () => {
    const user = userEvent.setup();
    const runTab = vi.fn(async () => {});
    useStore.setState({ runTab });
    render(<HistoryPanel />);
    await user.click(await screen.findByRole("button", { name: "Run again" }));
    let tab = useStore.getState().tabs.at(-1) as { sql: string; connection_id: string };
    expect([tab.sql, tab.connection_id]).toEqual([entry.sql, "pg"]);
    expect(runTab).toHaveBeenCalledWith(expect.any(String), "all", expect.objectContaining({ doc: entry.sql }));

    await user.pointer({ keys: "[MouseRight]", target: screen.getByText(/select count/) });
    await user.click(screen.getByRole("button", { name: "Sales copy" }));
    tab = useStore.getState().tabs.at(-1) as { sql: string; connection_id: string };
    expect(tab.connection_id).toBe("pg2");
    expect(runTab).toHaveBeenCalledTimes(2);
  });
});

describe("History → Running now", () => {
  const run = (id: string, over: Partial<RunningQuery>): RunningQuery => ({
    id,
    owner: "app:1:abcd",
    origin: "user",
    run_key: "t1",
    place: { kind: "tab", tab: "t1" },
    connection_id: "pg",
    statement: 1,
    statements: 1,
    sql: `select ${id}`,
    sql_cut: false,
    started_at: Date.now() - 5_000,
    stopping: false,
    ...over,
  });

  beforeEach(() => {
    useRunning.setState({ list: [], stopping: {} });
    useJobs.setState({ jobs: [{ id: "j1", name: "Nightly", node_count: 1, step_names: [], schedule: { enabled: false } as never, updated_at: 0, last_run: { nodes: [{ node_id: "n1", name: "load orders" }] } as never }] });
    useStore.setState({ tabs: [{ id: "t1", title: "Sales report", sql: "" }] as never });
  });

  it("lists what runs anywhere, with where it runs, whatever the filters", async () => {
    const user = userEvent.setup();
    useRunning.setState({
      list: [
        run("a", { statements: 3, statement: 2 }),
        run("b", { origin: "mcp", run_key: "ai:mcp", place: { kind: "mcp" }, owner: "mcp:2:beef" }),
        run("c", { origin: "job", run_key: "job:j1:n1", place: { kind: "job_step", job: "j1", node: "n1" } }),
        // Just started: not shown yet (it would flicker).
        run("d", { started_at: Date.now() }),
      ],
    });
    render(<HistoryPanel />);
    const section = await screen.findByRole("region", { name: "Running now" });
    expect(section).toHaveTextContent("Running now · 3");
    expect(section).toHaveTextContent("Sales report");
    expect(section).toHaveTextContent("statement 2 of 3");
    expect(section).toHaveTextContent("MCP client");
    expect(section).toHaveTextContent("Job Nightly · load orders");
    expect(section).not.toHaveTextContent("select d");
    // The history's filters (and "Show AI", off) don't hide it.
    await user.selectOptions(screen.getByRole("combobox", { name: "Connection" }), "pg2");
    expect(screen.getByRole("region", { name: "Running now" })).toHaveTextContent("MCP client");
  });

  it("stops a query and says Stopping… until it leaves", async () => {
    const user = userEvent.setup();
    const stop = vi.spyOn(api, "stopRunningQuery").mockResolvedValue("asked");
    useRunning.setState({ list: [run("a", {})] });
    render(<HistoryPanel />);
    await user.click(await screen.findByRole("button", { name: "Stop the query in Sales report" }));
    expect(stop).toHaveBeenCalledWith("a");
    expect(screen.getByRole("button", { name: "Stop the query in Sales report" })).toHaveTextContent("Stopping…");
    expect(screen.getByRole("button", { name: "Stop the query in Sales report" })).toBeDisabled();
    // It ended: the section goes, and the history list reads again.
    const version = useStore.getState().historyVersion;
    act(() => useRunning.getState().receive([]));
    expect(screen.queryByRole("region", { name: "Running now" })).not.toBeInTheDocument();
    expect(useStore.getState().historyVersion).toBe(version + 1);
    expect(useRunning.getState().stopping).toEqual({});
  });

  it("says so when the query had already ended", async () => {
    const user = userEvent.setup();
    vi.spyOn(api, "stopRunningQuery").mockResolvedValue("not_running");
    const toast = vi.fn();
    useStore.setState({ toast });
    useRunning.setState({ list: [run("a", {})] });
    render(<HistoryPanel />);
    await user.click(await screen.findByRole("button", { name: "Stop the query in Sales report" }));
    await waitFor(() => expect(toast).toHaveBeenCalledWith("That query had already ended", "info"));
    const button = screen.getByRole("button", { name: "Stop the query in Sales report" });
    expect(button.textContent?.trim()).toBe("Stop");
    expect(button).toBeEnabled();
  });

  it("reads history again when a run leaves, unless a tab followed it", () => {
    useRunning.setState({ list: [run("a", {}), run("b", { run_key: "t2", place: { kind: "tab", tab: "t2" } })] });
    // `b` is t2's run: its tab's end already read history again.
    useStore.setState({ runs: { t2: { jobId: "b" } } as never });
    const v = useStore.getState().historyVersion;
    act(() => useRunning.getState().receive([run("a", {})]));
    expect(useStore.getState().historyVersion).toBe(v);
    act(() => useRunning.getState().receive([]));
    expect(useStore.getState().historyVersion).toBe(v + 1);
  });
});
