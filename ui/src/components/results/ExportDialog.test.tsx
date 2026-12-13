import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ResultInfo, ViewSpec } from "../../lib/types";

// The save dialog answers with a path at once.
vi.mock("@tauri-apps/plugin-dialog", () => ({ save: vi.fn(async () => "/tmp/out/people.csv") }));

const { api } = await import("../../lib/api");
const { useExports } = await import("../../exportsStore");
const { ExportDialog } = await import("./ExportDialog");

const info: ResultInfo = { id: "res1", columns: [], total_rows: 120, complete: false, truncated: true, bytes: 0, on_disk: false, disk_bytes: 0 };
const view: ViewSpec = { filters: [{ column: 0, op: "contains", value: "a" }], quick_filter: "x", sort: [{ column: 1, descending: true }] } as unknown as ViewSpec;

function open(props: Partial<{ dialect: string; tabId: string }> = {}) {
  const onClose = vi.fn();
  render(<ExportDialog info={info} view={view} viewRows={7} dialect={props.dialect} defaultName="people" tabId={props.tabId} onClose={onClose} />);
  return onClose;
}

describe("export dialog", () => {
  let exportResult: ReturnType<typeof vi.fn>;
  let start: ReturnType<typeof vi.fn>;
  beforeEach(() => {
    exportResult = vi.fn(async () => 7);
    (api as unknown as { exportResult: unknown }).exportResult = exportResult;
    start = vi.fn(async () => "x1");
    useExports.setState({ start } as never);
  });
  afterEach(() => vi.clearAllMocks());

  it("exports the current view with the grid's filters and sort", async () => {
    const onClose = open({ dialect: "postgres" });
    fireEvent.click(screen.getByRole("button", { name: /Export…/ }));
    await waitFor(() => expect(exportResult).toHaveBeenCalledTimes(1));
    const [id, sent, options, path] = exportResult.mock.calls[0];
    expect(id).toBe("res1");
    expect(sent).toEqual(view);
    expect(options).toMatchObject({ format: "csv", header: true, excel_safe: false, dialect: "postgres", table_name: "my_table" });
    expect(path).toBe("/tmp/out/people.csv");
    await waitFor(() => expect(onClose).toHaveBeenCalled());
    expect(start).not.toHaveBeenCalled();
  });

  it("exports every fetched row without the view", async () => {
    open();
    fireEvent.click(screen.getByLabelText(/All fetched rows/));
    fireEvent.click(screen.getByLabelText(/Safe to open in Excel/));
    fireEvent.click(screen.getByRole("button", { name: /Export…/ }));
    await waitFor(() => expect(exportResult).toHaveBeenCalledTimes(1));
    const [, sent, options] = exportResult.mock.calls[0];
    expect(sent).toEqual({ filters: [], quick_filter: null, sort: [] });
    expect(options).toMatchObject({ excel_safe: true, dialect: null });
  });

  it("runs the query again for every row, on the tab's session", async () => {
    open({ dialect: "mysql", tabId: "tab-7" });
    fireEvent.click(screen.getByRole("button", { name: "SQL INSERT statements" }));
    fireEvent.change(screen.getByDisplayValue("my_table"), { target: { value: "people_copy" } });
    fireEvent.click(screen.getByLabelText(/All rows of the query/));
    fireEvent.click(screen.getByRole("button", { name: /Export…/ }));
    await waitFor(() => expect(start).toHaveBeenCalledTimes(1));
    expect(start.mock.calls[0][0]).toEqual({
      resultId: "res1",
      options: { format: "sql_insert", header: true, table_name: "people_copy", dialect: "mysql", excel_safe: false },
      path: "/tmp/out/people.csv",
      source: "people",
      tabId: "tab-7",
    });
    expect(exportResult).not.toHaveBeenCalled();
  });
});
