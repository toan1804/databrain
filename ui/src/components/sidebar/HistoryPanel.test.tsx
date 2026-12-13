import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { HistoryEntry, HistoryQuery, RunningQuery } from "../../lib/types";
import { useJobs } from "../../jobsStore";
import { useRunning } from "../../runningStore";
import { api } from "../../lib/api";
import { useStore } from "../../store";
import { HistoryPanel } from "./HistoryPanel";

const savePath = vi.hoisted(() => ({ value: "/tmp/run.trace.json" as string | null }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ save: vi.fn(async () => savePath.value) }));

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
  group_id: null,
  group_join: false,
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

  it("sends the origin, the slowest part and the slower-than filters", async () => {
    const user = userEvent.setup();
    render(<HistoryPanel />);
    await screen.findByText(/select count/);
    expect(queries.at(-1)).toMatchObject({ exclude_ai: true, origin: undefined, took_longest: undefined, slower_than_ms: undefined });
    await user.selectOptions(screen.getByRole("combobox", { name: "Run from" }), "mcp");
    await user.selectOptions(screen.getByRole("combobox", { name: "Took longest" }), "server");
    await user.selectOptions(screen.getByRole("combobox", { name: "Slower than" }), "10");
    // Asking for MCP's runs shows them though AI queries are hidden.
    await waitFor(() => expect(queries.at(-1)).toMatchObject({ origin: "mcp", exclude_ai: false, took_longest: "server", slower_than_ms: 10_000 }));
    await user.selectOptions(screen.getByRole("combobox", { name: "Run from" }), "job");
    await waitFor(() => expect(queries.at(-1)).toMatchObject({ origin: "job", exclude_ai: true }));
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

describe("History traces", () => {
  it("shows an entry's trace from its menu, or says why it has none", async () => {
    const user = userEvent.setup();
    const toast = vi.fn();
    useStore.setState({ toast });
    const asked: number[] = [];
    let trace: unknown = { phases: [{ phase: "server", start_us: 0, us: 9000 }], session: { cached: true } };
    vi.spyOn(api, "historyTrace").mockImplementation(async (id) => {
      asked.push(id);
      return trace as never;
    });
    render(<HistoryPanel />);
    await user.pointer({ keys: "[MouseRight]", target: await screen.findByText(/select count/) });
    await user.click(screen.getByRole("button", { name: "Trace" }));
    const dialog = await screen.findByRole("dialog");
    expect(asked).toEqual([7]);
    expect(dialog.textContent).toContain("On the server");
    expect(dialog.textContent).toContain("The session was open already.");
    await user.keyboard("{Escape}");
    // Traces off when it ran: no dialog, a note.
    trace = null;
    await user.pointer({ keys: "[MouseRight]", target: screen.getByText(/select count/) });
    await user.click(screen.getByRole("button", { name: "Trace" }));
    await waitFor(() => expect(toast).toHaveBeenCalledWith(expect.stringContaining("traces off"), "info"));
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("exports a run's trace without its SQL unless the box is ticked", async () => {
    const user = userEvent.setup();
    vi.spyOn(api, "historyTrace").mockResolvedValue({ phases: [{ phase: "server", start_us: 0, us: 9000 }] } as never);
    const exported = vi.spyOn(api, "exportTrace").mockResolvedValue();
    render(<HistoryPanel />);
    await user.pointer({ keys: "[MouseRight]", target: await screen.findByText(/select count/) });
    await user.click(screen.getByRole("button", { name: "Trace" }));
    await screen.findByRole("dialog");
    const box = screen.getByRole("checkbox", { name: "Include SQL and error text (redacted)" }) as HTMLInputElement;
    expect(box.checked).toBe(false);
    await user.click(screen.getByRole("button", { name: /Export trace/ }));
    await waitFor(() => expect(exported).toHaveBeenLastCalledWith({ kind: "run", history_id: 7 }, false, "/tmp/run.trace.json"));
    await user.click(box);
    await user.click(screen.getByRole("button", { name: /Export trace/ }));
    await waitFor(() => expect(exported).toHaveBeenLastCalledWith({ kind: "run", history_id: 7 }, true, "/tmp/run.trace.json"));
    // Cancelled where to save: nothing written.
    savePath.value = null;
    await user.click(screen.getByRole("button", { name: /Export trace/ }));
    await new Promise((r) => setTimeout(r, 20));
    expect(exported).toHaveBeenCalledTimes(2);
    savePath.value = "/tmp/run.trace.json";
  });

  it("opens an assistant's entry in its conversation trace, and only an assistant's", async () => {
    const user = userEvent.setup();
    const toast = vi.fn();
    useStore.setState({ toast });
    vi.spyOn(api, "listHistory").mockResolvedValue([{ ...entry, origin: "ai" }]);
    const which = vi.spyOn(api, "historyAiTrace").mockResolvedValue({ id: "turn-1", session_id: "s1", caller: "app" } as never);
    const traces = vi.spyOn(api, "aiTraces").mockResolvedValue([]);
    render(<HistoryPanel />);
    await user.pointer({ keys: "[MouseRight]", target: await screen.findByText(/select count/) });
    await user.click(screen.getByRole("button", { name: "Open in the conversation trace" }));
    await waitFor(() => expect(traces).toHaveBeenCalledWith("s1"));
    expect(which).toHaveBeenCalledWith(7);
    expect((await screen.findByRole("dialog")).textContent).toContain("Conversation trace");
  });

  it("has no conversation trace for the user's own entry", async () => {
    const user = userEvent.setup();
    render(<HistoryPanel />);
    await user.pointer({ keys: "[MouseRight]", target: await screen.findByText(/select count/) });
    expect(screen.getByRole("button", { name: "Trace" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Open in the conversation trace" })).toBeNull();
  });
});

describe("History search", () => {
  it("drops an older search's answer that arrives after the newer one's", async () => {
    const user = userEvent.setup();
    const held = new Map<string, (rows: HistoryEntry[]) => void>();
    vi.spyOn(api, "listHistory").mockImplementation((q) => {
      queries.push(q);
      return q.search ? new Promise((r) => held.set(q.search!, r)) : Promise.resolve([entry]);
    });
    render(<HistoryPanel />);
    await screen.findByText(/select count/);
    const box = screen.getByRole("textbox", { name: "Search SQL, errors, connections" });

    await user.type(box, "orders");
    await waitFor(() => expect(held.has("orders")).toBe(true));
    await user.clear(box);
    await user.type(box, "customers");
    await waitFor(() => expect(held.has("customers")).toBe(true));

    await act(async () => held.get("customers")!([{ ...entry, id: 2, sql: "select * from customers" }]));
    expect(await screen.findByText(/from customers/)).toBeTruthy();
    // The search for "orders" answers last: its rows don't replace the newer ones.
    await act(async () => held.get("orders")!([{ ...entry, id: 1, sql: "select * from orders" }]));
    expect(screen.queryByText(/from orders/)).toBeNull();
    expect(screen.getByText(/from customers/)).toBeTruthy();
  });
});

describe("History → a combined statement", () => {
  const at = Date.now();
  const h = (id: number, sql: string, connection_id: string, connection_name: string, group_id: string | null, group_join = false): HistoryEntry => ({
    ...entry,
    id,
    sql,
    connection_id,
    connection_name,
    group_id,
    group_join,
    started_at: at,
  });
  const join = h(12, "with o as (@Sales select * from orders) select count(*) from o", "results", "Results", "job:0", true);
  const part = h(11, "select * from orders", "pg", "Sales", "job:0");
  const other = h(13, "select 1", "pg2", "Sales copy", null);

  it("folds its part under the join (fetched when the page lacks it); runs the join on a part's connection, opens a part on its own", async () => {
    const user = userEvent.setup();
    const runTab = vi.fn(async () => {});
    useStore.setState({ runTab });
    // A search that matched only the join: its part is fetched by group.
    vi.spyOn(api, "listHistory").mockImplementation(async () => [other, join]);
    const groups = vi.spyOn(api, "historyGroups").mockImplementation(async () => [part, join]);
    render(<HistoryPanel />);
    const toggle = await screen.findByRole("button", { name: "1 part" });
    expect(groups).toHaveBeenCalledWith(["job:0"]);
    expect(screen.queryByText("select * from orders")).toBeNull();
    await user.click(toggle);
    const parts = screen.getByRole("group", { name: "Parts" });
    expect(parts.textContent).toContain("select * from orders");
    expect(parts.textContent).toContain("Sales");

    // Run again on the join: the combined statement, in a tab on its part's connection.
    const runs = screen.getAllByRole("button", { name: "Run again" });
    expect(runs).toHaveLength(2);
    await user.click(runs[1]);
    let tab = useStore.getState().tabs.at(-1) as { sql: string; connection_id: string };
    expect([tab.sql, tab.connection_id]).toEqual([join.sql, "pg"]);

    // A part opens on its own connection.
    await user.click(screen.getByText("select * from orders"));
    tab = useStore.getState().tabs.at(-1) as { sql: string; connection_id: string };
    expect([tab.sql, tab.connection_id]).toEqual([part.sql, "pg"]);
  });

  it("deleting the join deletes the whole group, also parts not on the page", async () => {
    const user = userEvent.setup();
    vi.spyOn(api, "listHistory").mockImplementation(async () => [join, part]);
    const groups = vi.spyOn(api, "historyGroups").mockImplementation(async () => [part, join]);
    const delGroup = vi.spyOn(api, "deleteHistoryGroup").mockImplementation(async () => {});
    const delOne = vi.spyOn(api, "deleteHistoryEntry").mockImplementation(async () => {});
    vi.spyOn(useStore.getState(), "refreshOutputs").mockImplementation(async () => {});
    render(<HistoryPanel />);
    await screen.findByRole("button", { name: "1 part" });
    // Fetched once: the page can't tell the group is whole.
    await waitFor(() => expect(groups).toHaveBeenCalledTimes(1));
    await user.click(screen.getByRole("button", { name: "Delete this query from history" }));
    await waitFor(() => expect(delGroup).toHaveBeenCalledWith("job:0"));
    expect(delOne).not.toHaveBeenCalled();
    await waitFor(() => expect(screen.queryByText(/count\(\*\) from o/)).toBeNull());
    expect(screen.queryByText("select * from orders")).toBeNull();
  });

  it("parts whose join isn't written yet (still running) are each on their own, opened and run on their own connection", async () => {
    const user = userEvent.setup();
    const runTab = vi.fn(async () => {});
    useStore.setState({ runTab });
    const other = h(10, "select * from customers", "pg2", "Sales copy", "job:0");
    vi.spyOn(api, "listHistory").mockImplementation(async () => [part, other]);
    const groups = vi.spyOn(api, "historyGroups").mockImplementation(async () => []);
    render(<HistoryPanel />);
    await screen.findByText("select * from orders");
    expect(screen.queryByRole("button", { name: /part/ })).toBeNull();
    expect(groups).not.toHaveBeenCalled();
    const runs = screen.getAllByRole("button", { name: "Run again" });
    await user.click(runs[1]);
    const tab = useStore.getState().tabs.at(-1) as { sql: string; connection_id: string };
    expect([tab.sql, tab.connection_id]).toEqual(["select * from customers", "pg2"]);
  });

  it("when its parts can't be fetched, the join is shown with the parts on the page", async () => {
    vi.spyOn(api, "listHistory").mockImplementation(async () => [join]);
    const groups = vi.spyOn(api, "historyGroups").mockImplementation(async () => {
      throw new Error("offline");
    });
    render(<HistoryPanel />);
    await screen.findByText(/count\(\*\) from o/);
    await waitFor(() => expect(groups).toHaveBeenCalledTimes(1));
    expect(screen.queryByRole("button", { name: /part/ })).toBeNull();
    // Deleting it still deletes the whole group (its parts weren't fetched).
    const delGroup = vi.spyOn(api, "deleteHistoryGroup").mockImplementation(async () => {});
    vi.spyOn(useStore.getState(), "refreshOutputs").mockImplementation(async () => {});
    await userEvent.setup().click(screen.getByRole("button", { name: "Delete this query from history" }));
    await waitFor(() => expect(delGroup).toHaveBeenCalledWith("job:0"));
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
        run("a", { statements: 3, statement: 2, phase: "downloading" }),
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
    expect(section).toHaveTextContent("downloading");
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
