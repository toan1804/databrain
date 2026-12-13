import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { api } from "../../lib/api";
import type { ConnectionView, Notebook, NotebookCell } from "../../lib/types";
import { useStore, type TabRun } from "../../store";
import { editorBridge } from "../../editorBridge";
import { flushBeforeQuit } from "../../quit";
import { NotebookView } from "./NotebookView";
import { cellKey } from "./shared";

// jsdom has no layout; CodeMirror measures text ranges.
Range.prototype.getClientRects = () => Object.assign([], { item: () => null }) as unknown as DOMRectList;
Range.prototype.getBoundingClientRect = () => new DOMRect();

const conn = (id: string, kind: string, options: Record<string, string> = {}) =>
  ({
    id,
    name: id,
    env: "dev",
    connected: true,
    has_secret: false,
    created_at: 0,
    updated_at: 0,
    config: { kind, auth: { kind: "none" }, ssl_mode: "prefer", read_only: false, options },
    ai_policy: { ai_enabled: true, share_metadata: true, allowed_providers: [] },
  }) as unknown as ConnectionView;

const sql = (id: string, source: string, output_name: string | null = null): NotebookCell => ({ id, kind: "sql", source, output_name });
const notebook = (cells: NotebookCell[]): Notebook => ({ id: "n1", name: "Sales", connection_id: "pg", folder_id: null, cells, created_at: 1, updated_at: 1 });

/** How each cell's run ends (by cell id); `hang` runs until stopped. */
let outcome: Record<string, "success" | "error" | "hang">;
/** Cells run, in order, with the connection they ran on. */
let ran: { cell: string; conn: string; sql: string }[];
let cancelled: string[];
let saved: Notebook[];
let saveFails: boolean;

const finished = (status: "success" | "error" | "cancelled"): TabRun => ({ jobId: "j", running: false, startedAt: 0, finishedStatus: status, statements: [], activeIndex: null });

beforeEach(() => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  outcome = {};
  ran = [];
  cancelled = [];
  saved = [];
  saveFails = false;
  useStore.setState({
    connections: [conn("pg", "postgres"), conn("res", "duckdb", { databrain_results: "1" })],
    tabs: [{ id: "t", title: "Sales", sql: "", connection_id: null, notebook_id: "n1" }],
    activeTabId: "t",
    runs: {},
    outputs: [],
    params: {},
    toasts: [],
    toast: vi.fn() as never,
    refreshNotebooks: async () => {},
    // A cell's run: done at once (or running until stopped), as `outcome` says.
    runSql: (async (key: string, connectionId: string, text: string) => {
      const cell = key.split(":")[2];
      ran.push({ cell, conn: connectionId, sql: text });
      const how = outcome[cell] ?? "success";
      useStore.setState((s) => ({ runs: { ...s.runs, [key]: how === "hang" ? { ...finished("success"), running: true, finishedStatus: undefined } : finished(how) } }));
      return true;
    }) as never,
    cancelTab: (async (key: string) => {
      cancelled.push(key);
      const r = useStore.getState().runs[key];
      if (r?.running) useStore.setState((s) => ({ runs: { ...s.runs, [key]: finished("cancelled") } }));
    }) as never,
  });
  vi.spyOn(api, "closeTab").mockResolvedValue();
  vi.spyOn(api, "resultsConnection").mockResolvedValue("res");
  vi.spyOn(api, "combinedParts").mockResolvedValue([]);
  vi.spyOn(api, "saveNotebook").mockImplementation(async (nb) => {
    saved.push(nb);
    if (saveFails) throw { kind: "internal", message: "disk full" };
    return nb;
  });
});
afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

async function open(cells: NotebookCell[]) {
  vi.spyOn(api, "getNotebook").mockResolvedValue(notebook(cells));
  const view = render(<NotebookView tabId="t" notebookId="n1" visible />);
  await screen.findByLabelText("Notebook name");
  // The first scan of the cells (dependencies) is right after loading.
  await act(async () => void vi.advanceTimersByTime(10));
  return view;
}

const rename = (name: string) => {
  const input = screen.getByLabelText("Notebook name");
  fireEvent.change(input, { target: { value: name } });
  fireEvent.blur(input);
};

describe("notebook saving", () => {
  it("a failed save doesn't say Saved: it says why, and the next edit tries again", async () => {
    await open([sql("a", "select 1")]);
    expect(screen.getByText("Saved")).toBeInTheDocument();
    saveFails = true;
    rename("Sales 2");
    expect(screen.getByText("Edited")).toBeInTheDocument();
    await act(async () => void vi.advanceTimersByTime(700));
    await waitFor(() => expect(saved).toHaveLength(1));
    await waitFor(() => expect(screen.getByText("Not saved")).toBeInTheDocument());
    expect(screen.queryByText("Saved")).toBeNull();
    expect(useStore.getState().toast).toHaveBeenCalledWith("Notebook not saved: disk full", "error");

    // The next edit saves again (and everything not saved yet).
    saveFails = false;
    rename("Sales 3");
    await act(async () => void vi.advanceTimersByTime(700));
    await waitFor(() => expect(screen.getByText("Saved")).toBeInTheDocument());
    expect(saved.map((n) => n.name)).toEqual(["Sales 2", "Sales 3"]);
  });

  it("an edit made while it saves is saved next, not shown as saved", async () => {
    await open([sql("a", "select 1")]);
    let release!: () => void;
    vi.mocked(api.saveNotebook).mockImplementationOnce(async (nb) => {
      saved.push(nb);
      await new Promise<void>((r) => (release = r));
      return nb;
    });
    rename("Sales 2");
    await act(async () => void vi.advanceTimersByTime(700));
    expect(screen.getByText("Saving…")).toBeInTheDocument();
    rename("Sales 3");
    await act(async () => release());
    expect(screen.getByText("Edited")).toBeInTheDocument();
    await act(async () => void vi.advanceTimersByTime(700));
    await waitFor(() => expect(screen.getByText("Saved")).toBeInTheDocument());
    expect(saved.map((n) => n.name)).toEqual(["Sales 2", "Sales 3"]);
  });

  it("an edit is saved when the tab closes before the save delay", async () => {
    const view = await open([sql("a", "select 1")]);
    rename("Closed quickly");
    await act(async () => void vi.advanceTimersByTime(100));
    expect(saved).toHaveLength(0);
    view.unmount();
    await waitFor(() => expect(saved.map((n) => n.name)).toEqual(["Closed quickly"]));
  });

  it("an edit is saved when the app quits before the save delay", async () => {
    await open([sql("a", "select 1")]);
    rename("Quit quickly");
    expect(saved).toHaveLength(0);
    await flushBeforeQuit();
    expect(saved.map((n) => n.name)).toEqual(["Quit quickly"]);
    // Nothing left to save: quitting again writes nothing.
    await flushBeforeQuit();
    expect(saved).toHaveLength(1);
  });

  it("a save that fails again on quit is reported to quitting, and closing its tab asks", async () => {
    useStore.setState({ notSaved: {}, confirm: null });
    await open([sql("a", "select 1")]);
    saveFails = true;
    rename("Sales 2");
    await act(async () => void vi.advanceTimersByTime(700));
    await waitFor(() => expect(screen.getByText("Not saved")).toBeInTheDocument());
    expect(useStore.getState().notSaved).toEqual({ t: "disk full" });
    // Closing the tab asks first.
    useStore.getState().requestCloseTab("t");
    expect(useStore.getState().confirm?.reasons.join(" ")).toMatch(/could not be saved \(disk full\)/);
    useStore.setState({ confirm: null });

    // Quitting tries again; failing again, it says so (quitting asks).
    let result!: Awaited<ReturnType<typeof flushBeforeQuit>>;
    await act(async () => void (result = await flushBeforeQuit()));
    expect(saved).toHaveLength(2);
    expect(result.failed).toEqual(['the notebook "Sales 2" (disk full)']);

    // Saved after all: nothing to report, nothing to ask.
    saveFails = false;
    await act(async () => void (result = await flushBeforeQuit()));
    expect(result).toEqual({ done: true, failed: [] });
    expect(useStore.getState().notSaved).toEqual({});
  });
});

describe("notebook runs", () => {
  const cells = () => [sql("a", "select 1"), sql("b", "select 2"), sql("c", "select 3")];

  it("Run all runs the cells in order and stops at the first failed one", async () => {
    outcome = { b: "error" };
    await open(cells());
    fireEvent.click(screen.getByRole("button", { name: "Run all" }));
    await waitFor(() => expect(screen.getByRole("button", { name: "Run all" })).toBeInTheDocument());
    expect(ran.map((r) => r.cell)).toEqual(["a", "b"]);
  });

  it("Stop stops every cell and ends Run all", async () => {
    outcome = { a: "hang" };
    await open(cells());
    fireEvent.click(screen.getByRole("button", { name: "Run all" }));
    await waitFor(() => expect(ran.map((r) => r.cell)).toEqual(["a"]));
    fireEvent.click(await screen.findByRole("button", { name: "Stop" }));
    expect(cancelled).toEqual(["a", "b", "c"].map((c) => cellKey("n1", c)));
    await waitFor(() => expect(screen.getByRole("button", { name: "Run all" })).toBeInTheDocument());
    await act(async () => void vi.advanceTimersByTime(50));
    expect(ran.map((r) => r.cell)).toEqual(["a"]);
  });

  it("Run dependents runs the cells that read the output as typed, not as the last pause saw them", async () => {
    await open([sql("a", "select 1", "x"), sql("b", "select * from results.x"), sql("c", "select 3")]);
    // Typed into cell 3 and clicked at once (before the 300 ms pause).
    const editor = editorBridge.get(cellKey("n1", "c"))!;
    act(() => editor.dispatch({ changes: { from: 0, to: editor.state.doc.length, insert: "select * from results.x" } }));
    fireEvent.click(screen.getByTitle(/read this cell's output/));
    await waitFor(() => expect(ran.map((r) => r.cell)).toEqual(["b", "c"]));
    expect(ran[1].sql).toBe("select * from results.x");
  });

  it("a cell reading results.<name> on a connection other than DuckDB runs on the Results connection", async () => {
    await open([sql("a", "select 1", "x"), sql("b", "select * from results.x")]);
    fireEvent.click(screen.getByRole("button", { name: "Run all" }));
    await waitFor(() => expect(ran.map((r) => [r.cell, r.conn])).toEqual([["a", "pg"], ["b", "res"]]));
  });
});
