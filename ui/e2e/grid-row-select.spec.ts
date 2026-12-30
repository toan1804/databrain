import { expect, test, type Page } from "@playwright/test";
import { backend, calls, emit, openApp, SHOP } from "./app";

// A click on a row number selects the whole row (every column), ⇧ the rows
// between, ⌘/Ctrl adds a row. The grid is a canvas: what it selected is read
// from the block the footer's selection summary asks for (summarize_selection).

const COLUMNS = ["name", "city"];
const ROWS = [
  ["Carol", "Oslo"],
  ["alice", "Lyon"],
  ["Bob", "Pune"],
  ["Dan", "Kyiv"],
];

async function showResult(page: Page) {
  await openApp(
    page,
    backend({
      load_tabs: [{ id: "tab-1", title: "Query 1", sql: "select name, city from customers", connection_id: SHOP.id }],
      run_query: {
        status: "started",
        job_id: "job-1",
        statements: [{ index: 0, sql: "select name, city from customers", start: 0, end: 32, classification: { kind: "read", missing_where: false, keyword: "SELECT" } }],
      },
      fetch_page: { view_rows: ROWS.length, total_rows: ROWS.length, offset: 0, row_ids: ROWS.map((_, i) => i), rows: ROWS },
      summarize_selection: { non_null: 2, distinct: 2, distinct_capped: false, sum: null, avg: null, min: null, max: null },
    }),
  );
  await page.getByRole("button", { name: "Run all" }).click();
  await emit(page, "job-event", {
    type: "statement_finished",
    job_id: "job-1",
    tab_id: "tab-1",
    index: 0,
    result: { id: "res-1", columns: COLUMNS.map((name) => ({ name, data_type: "Utf8", db_type: "text", family: "text" })), total_rows: ROWS.length, complete: true, truncated: false, bytes: 40 },
    output: null,
    rows_affected: null,
    duration_ms: 3,
    notices: [],
  });
  await emit(page, "job-event", { type: "job_finished", job_id: "job-1", tab_id: "tab-1", status: "success", duration_ms: 5, in_transaction: false });
  await expect(page.getByTestId("data-grid-canvas")).toBeVisible();
  await expect(page.getByText("4 rows", { exact: true })).toBeVisible();
}

/** The block the footer summarized last: [] columns means whole rows. */
async function lastSummary(page: Page, after: number) {
  await expect.poll(async () => (await calls(page, "summarize_selection")).length).toBeGreaterThan(after);
  const c = (await calls(page, "summarize_selection")).at(-1) as { columns: number[]; offset: number; limit: number };
  return { cols: c.columns, offset: c.offset, limit: c.limit };
}

test("a click on a row number selects the whole row; ⇧ the rows between, ⌘ adds one", async ({ page }) => {
  await showResult(page);
  const grid = (await page.getByTestId("data-grid-canvas").boundingBox())!;
  // Header 32 px, rows 28 px; the row number is in the first 44 px (ResultGrid.tsx).
  const rowNumber = (row: number) => ({ x: grid.x + 20, y: grid.y + 32 + row * 28 + 14 });

  let n = (await calls(page, "summarize_selection")).length;
  await page.mouse.click(rowNumber(1).x, rowNumber(1).y);
  expect(await lastSummary(page, n)).toEqual({ cols: [], offset: 1, limit: 1 });
  await expect(page.getByLabel("Selection summary")).toBeVisible();
  await page.screenshot({ path: "test-results/row-select.png" });

  n = (await calls(page, "summarize_selection")).length;
  await page.keyboard.down("Shift");
  await page.mouse.click(rowNumber(3).x, rowNumber(3).y);
  await page.keyboard.up("Shift");
  expect(await lastSummary(page, n)).toEqual({ cols: [], offset: 1, limit: 3 });

  // ⌘/Ctrl-click on a row number outside: added (rows 0..3 then).
  n = (await calls(page, "summarize_selection")).length;
  await page.keyboard.down("ControlOrMeta");
  await page.mouse.click(rowNumber(0).x, rowNumber(0).y);
  await page.keyboard.up("ControlOrMeta");
  expect(await lastSummary(page, n)).toEqual({ cols: [], offset: 0, limit: 4 });

  // ⌘/Ctrl-click on a selected row removes it. Rows 0, 1 and 3 are apart: no
  // summary, which would count row 2 too.
  n = (await calls(page, "summarize_selection")).length;
  await page.keyboard.down("ControlOrMeta");
  await page.mouse.click(rowNumber(2).x, rowNumber(2).y);
  await page.keyboard.up("ControlOrMeta");
  await expect(page.getByLabel("Selection summary")).toHaveCount(0);
  await page.waitForTimeout(300); // past the summary's 150 ms debounce: nothing was asked
  expect((await calls(page, "summarize_selection")).length).toBe(n);

  // A click in a cell goes back to one cell.
  n = (await calls(page, "summarize_selection")).length;
  await page.mouse.click(grid.x + 44 + 30, rowNumber(2).y);
  await page.keyboard.down("Shift");
  await page.mouse.click(grid.x + 44 + 30, rowNumber(3).y);
  await page.keyboard.up("Shift");
  expect(await lastSummary(page, n)).toEqual({ cols: [0], offset: 2, limit: 2 });
});
