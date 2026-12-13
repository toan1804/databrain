import { act, fireEvent, render, screen } from "@testing-library/react";
import { EditorView } from "@codemirror/view";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { api } from "../../lib/api";
import type { ConnectionView, ResultInfo } from "../../lib/types";
import type { TypeHints } from "../../lib/bindings/TypeHints";
import { editorBridge } from "../../editorBridge";
import { clearTipCache } from "../../queryTips";
import { useStore } from "../../store";
import { TipsBar } from "./TipsBar";

const SQL = "select * from app.docs where recid = 7";
const REWRITE = "select RECID, XMLSERIALIZE(CONTENT DOC AS CLOB) AS DOC from app.docs where recid = '7'";
const HINTS: TypeHints = {
  hints: [
    { kind: "slow_type", from: 7, to: 8, column: "DOC", data_type: "XMLTYPE", message: "DOC is XMLTYPE: … Select it as text: XMLSERIALIZE(CONTENT DOC AS CLOB).", fix: "XMLSERIALIZE(CONTENT DOC AS CLOB)" },
    { kind: "conversion", from: 29, to: 34, column: "RECID", data_type: "VARCHAR2(20)", message: "recid is VARCHAR2(20) and 7 is a number, so Oracle compares TO_NUMBER(recid)…", fix: "recid = '7'" },
  ],
  rewrite: REWRITE,
};

const conn = (kind: string) => ({ id: "c1", name: "Db", config: { kind }, connected: true }) as unknown as ConnectionView;
const plan = { index: 0, sql: SQL, start: 0, end: SQL.length, classification: { kind: "read", missing_where: false, keyword: "SELECT" } };

/** A run of SQL on `kind`, its statement just started. */
function start(kind: string) {
  useStore.setState({
    connections: [conn(kind)],
    slowQuerySeconds: 60,
    runs: {
      t1: { jobId: "j1", running: true, startedAt: Date.now(), connectionId: "c1", activeIndex: null, statements: [{ plan, status: "pending", notices: [], written: SQL }] },
    } as never,
  });
  useStore.getState().handleJobEvent({ type: "statement_started", job_id: "j1", tab_id: "t1", index: 0, sql: SQL });
}

function Bar() {
  const run = useStore((s) => s.runs.t1);
  return run ? <TipsBar run={run} tabId="t1" /> : null;
}

let view: EditorView;
beforeEach(() => {
  vi.restoreAllMocks();
  clearTipCache();
  vi.useFakeTimers({ shouldAdvanceTime: true });
  vi.spyOn(api, "hintLayouts").mockResolvedValue([]);
  view = new EditorView({ doc: SQL });
  editorBridge.register("t1", view);
});
afterEach(() => {
  editorBridge.unregister("t1", view);
  view.destroy();
  vi.useRealTimers();
});

describe("type hints for a slow query", () => {
  it("open after the slow-query threshold for a running Oracle query with an XMLTYPE column, and Rewrite edits the SQL", async () => {
    const typeHints = vi.spyOn(api, "typeHints").mockResolvedValue(HINTS);
    start("oracle");
    render(<Bar />);
    // Not before the threshold.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_000);
    });
    expect(typeHints).not.toHaveBeenCalled();
    expect(screen.queryByRole("region", { name: "Query tips" })).toBeNull();
    // Past it, still running (no rows yet): asked with the statement as written and no result columns.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(31_000);
    });
    expect(typeHints).toHaveBeenCalledWith("c1", SQL, null, []);
    const region = await screen.findByRole("region", { name: "Query tips" });
    expect(region).toHaveTextContent("still running");
    expect(region).toHaveTextContent("XMLSERIALIZE(CONTENT DOC AS CLOB)");
    expect(region).toHaveTextContent("TO_NUMBER(recid)");
    fireEvent.click(screen.getByRole("button", { name: /Rewrite/ }));
    expect(view.state.doc.toString()).toBe(REWRITE);
  });

  it("leaves an edited statement alone", async () => {
    vi.spyOn(api, "typeHints").mockResolvedValue(HINTS);
    start("oracle");
    render(<Bar />);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(61_000);
    });
    await screen.findByRole("region", { name: "Query tips" });
    view.dispatch({ changes: { from: 0, to: 6, insert: "SELECT" } });
    fireEvent.click(screen.getByRole("button", { name: /Rewrite/ }));
    expect(view.state.doc.toString()).toBe(SQL.replace("select", "SELECT"));
  });

  it("passes the result's column types once the statement finished slowly", async () => {
    const typeHints = vi.spyOn(api, "typeHints").mockResolvedValue({ hints: [] });
    start("oracle");
    const result = { id: "r", columns: [{ name: "DOC", data_type: "utf8", db_type: "XMLTYPE", family: "text" }, { name: "N", data_type: "utf8", db_type: null, family: "text" }], total_rows: 1, complete: true } as unknown as ResultInfo;
    useStore.getState().handleJobEvent({ type: "statement_finished", job_id: "j1", tab_id: "t1", index: 0, result, output: null, rows_affected: null, duration_ms: 90_000, notices: [] });
    useStore.getState().handleJobEvent({ type: "job_finished", job_id: "j1", tab_id: "t1", status: "success", duration_ms: 90_000, in_transaction: false });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(10);
    });
    expect(typeHints).toHaveBeenCalledWith("c1", SQL, null, [{ name: "DOC", data_type: "XMLTYPE" }]);
  });

  it("are not asked for other databases", async () => {
    const typeHints = vi.spyOn(api, "typeHints").mockResolvedValue(HINTS);
    start("postgres");
    render(<Bar />);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(61_000);
    });
    expect(api.hintLayouts).toHaveBeenCalled();
    expect(typeHints).not.toHaveBeenCalled();
    expect(screen.queryByRole("button", { name: /Rewrite/ })).toBeNull();
  });
});
