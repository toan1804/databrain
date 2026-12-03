import { expect, test, type Page } from "@playwright/test";
import { backend, calls, emit, openApp, SHOP } from "./app";

// The grid reads its rows a page at a time (fetch_page). An answer for an
// older view (before a sort) must never land in the newer view, and a page
// that fails shows the error with Retry.

const COLUMNS = ["name"];
const UNSORTED = [["Carol"], ["alice"], ["Bob"]];
const SORTED = [["alice"], ["Bob"], ["Carol"]];
const page0 = (rows: string[][]) => ({ view_rows: rows.length, total_rows: rows.length, offset: 0, row_ids: rows.map((_, i) => i), rows });

/** Run a one-column result in tab-1; fetch_page is answered by the handler set before. */
async function showResult(page: Page) {
  await page.getByRole("button", { name: "Run all" }).click();
  await emit(page, "job-event", {
    type: "statement_finished",
    job_id: "job-1",
    tab_id: "tab-1",
    index: 0,
    result: { id: "res-1", columns: COLUMNS.map((name) => ({ name, data_type: "Utf8", db_type: "text", family: "text" })), total_rows: 3, complete: true, truncated: false, bytes: 30 },
    output: null,
    rows_affected: null,
    duration_ms: 3,
    notices: [],
  });
  await emit(page, "job-event", { type: "job_finished", job_id: "job-1", tab_id: "tab-1", status: "success", duration_ms: 5, in_transaction: false });
  await expect(page.getByTestId("data-grid-canvas")).toBeVisible();
}

async function open(page: Page) {
  await openApp(
    page,
    backend({
      load_tabs: [{ id: "tab-1", title: "Query 1", sql: "select name from customers", connection_id: SHOP.id }],
      run_query: {
        status: "started",
        job_id: "job-1",
        statements: [{ index: 0, sql: "select name from customers", start: 0, end: 26, classification: { kind: "read", missing_where: false, keyword: "SELECT" } }],
      },
    }),
  );
}

/** The grid is a canvas: the first row's value is read in the value panel (which follows the grid's pages). */
async function firstRowValue(page: Page) {
  await page.getByRole("button", { name: "Value panel" }).click();
  const grid = (await page.getByTestId("data-grid-canvas").boundingBox())!;
  // Header 32 px, rows 28 px, the row-number column 32 px (ResultGrid.tsx).
  await page.mouse.click(grid.x + 32 + 30, grid.y + 32 + 14);
  return page.getByLabel("Cell value").locator("pre");
}

/** Two frames: whatever React was handed has been drawn. */
const settle = (page: Page) => page.evaluate(() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))));

test("a page of the view before a sort arriving last doesn't replace the sorted rows", async ({ page }) => {
  await open(page);
  // Unsorted pages wait until released; sorted ones come at once.
  await page.evaluate(
    ([unsorted, sorted]) => {
      const w = window as unknown as { __DB_MOCK__: { handlers: Record<string, unknown> }; __release: () => number };
      const held: (() => void)[] = [];
      w.__release = () => held.splice(0).map((r) => r()).length;
      w.__DB_MOCK__.handlers.fetch_page = (a: { view: { sort: unknown[] } }) =>
        a.view.sort.length ? sorted : new Promise((r) => held.push(() => r(unsorted)));
    },
    [page0(UNSORTED), page0(SORTED)] as const,
  );
  await showResult(page);
  await expect.poll(async () => (await calls(page, "fetch_page")).length).toBeGreaterThan(0);

  // Sort by name (double-click on its header) while the first page is still on its way.
  const grid = (await page.getByTestId("data-grid-canvas").boundingBox())!;
  await page.mouse.dblclick(grid.x + 32 + 30, grid.y + 16);
  await expect.poll(async () => (await calls(page, "fetch_page")).some((c) => (c.view as { sort: unknown[] }).sort.length > 0)).toBe(true);
  const value = await firstRowValue(page);
  await expect(value).toHaveText("alice");

  // The old view's answers come last: dropped.
  expect(await page.evaluate(() => (window as unknown as { __release: () => number }).__release())).toBeGreaterThan(0);
  await settle(page);
  await expect(value).toHaveText("alice");
  await expect(page.getByRole("alert").filter({ hasText: "Rows could not be read" })).toHaveCount(0);
});

test("a page that can't be read shows the error with Retry, which reads it again", async ({ page }) => {
  await open(page);
  await page.evaluate(
    ([rows]) => {
      const w = window as unknown as { __DB_MOCK__: { handlers: Record<string, unknown> }; __fail: boolean };
      w.__fail = true;
      w.__DB_MOCK__.handlers.fetch_page = () => (w.__fail ? { __error: { kind: "internal", message: "result res-1 is gone" } } : rows);
    },
    [page0(UNSORTED)] as const,
  );
  await showResult(page);
  const alert = page.getByRole("alert").filter({ hasText: "Rows could not be read" });
  await expect(alert).toContainText("result res-1 is gone");
  const before = (await calls(page, "fetch_page")).length;

  await page.evaluate(() => ((window as unknown as { __fail: boolean }).__fail = false));
  await alert.getByRole("button", { name: "Retry" }).click();
  // Retry itself reads the first page again (nothing else would: with no rows, nothing scrolls).
  await expect.poll(async () => (await calls(page, "fetch_page")).length).toBeGreaterThan(before);
  expect((await calls(page, "fetch_page")).at(-1)).toMatchObject({ resultId: "res-1", offset: 0 });
  await expect(alert).toHaveCount(0);
  await expect(page.getByText("3 rows", { exact: true })).toBeVisible();
  await expect(await firstRowValue(page)).toHaveText("Carol");
});

test("a large value shows in the grid, and whole in the value panel", async ({ page }) => {
  await open(page);
  // About 1 MB over many lines (a CLOB): the grid draws the start of it on one line.
  const big = Array.from({ length: 20_000 }, (_, i) => `line ${i} ${"x".repeat(40)}`).join("\n");
  await page.evaluate((rows) => {
    (window as unknown as { __DB_MOCK__: { handlers: Record<string, unknown> } }).__DB_MOCK__.handlers.fetch_page = rows;
  }, page0([[big], ["small"], ["Bob"]]));
  await showResult(page);
  const value = await firstRowValue(page);
  await expect(value).toContainText("line 19999");
  expect(await value.evaluate((el) => el.textContent?.length)).toBe(big.length);
});
