import { expect, test, type Page } from "@playwright/test";
import { backend, calls, openApp, SHOP } from "./app";

// A notebook against the mocked backend: each run_query starts a job that
// finishes at once with one row (`row of res-<n>`), named as the cell asks.

/** The Results connection (DuckDB) that cells reading results.<name> run on. */
const RESULTS = { ...SHOP, id: "conn-results", name: "Results", env: "none", config: { ...SHOP.config, kind: "duckdb", options: { databrain_results: "1" } } };

const cell = (id: string, source: string, output_name: string | null = null) => ({ id, kind: "sql", source, output_name });
const NOTEBOOK = {
  id: "nb-1",
  name: "Orders",
  connection_id: SHOP.id,
  cells: [cell("c1", "select 1 as first_cell", "first"), cell("c2", "select * from results.first")],
  created_at: 1,
  updated_at: 1,
};

type Req = { tab_id: string; connection_id: string; sql: string; output_name: string | null };

async function openNotebook(page: Page) {
  await openApp(
    page,
    backend({
      list_connections: [SHOP, RESULTS],
      load_tabs: [{ id: "tab-1", title: "Orders", sql: "", connection_id: SHOP.id, notebook_id: NOTEBOOK.id }],
      get_notebook: NOTEBOOK,
      results_connection: RESULTS.id,
    }),
  );
  await page.evaluate(() => {
    type Mock = { handlers: Record<string, unknown>; emit: (e: string, p: unknown) => void };
    const mock = (window as unknown as { __DB_MOCK__: Mock }).__DB_MOCK__;
    let n = 0;
    const rows = new Map<string, number>();
    mock.handlers.save_notebook = (a: { notebook: { updated_at: number } }) => ({ ...a.notebook, updated_at: a.notebook.updated_at + 1 });
    mock.handlers.run_query = (a: { req: { tab_id: string; sql: string; output_name: string | null; connection_id: string } }) => {
      const job = `job-${++n}`;
      const id = `res-${n}`;
      const { tab_id, sql } = a.req;
      const cols = [{ name: "value", data_type: "Utf8", db_type: "text", family: "text" }];
      rows.set(id, 1);
      setTimeout(() => {
        const output = {
          handle: `r${n}`,
          name: a.req.output_name,
          version_of: null,
          result_id: id,
          connection_id: a.req.connection_id,
          connection_name: "Shop",
          kind: "postgres",
          sql,
          tab_id,
          statement_index: 0,
          created_at: Date.now(),
          started_at: Date.now(),
          rows: 1,
          columns: cols,
          truncated: false,
          row_limit: null,
          bytes: 10,
          pinned: false,
          spilled: false,
          state: "live",
          origin: "user",
          last_used: Date.now(),
          active: true,
          kept: false,
        };
        const result = { id, columns: cols, total_rows: 1, complete: true, truncated: false, bytes: 10 };
        mock.emit("job-event", { type: "statement_finished", job_id: job, tab_id, index: 0, result, output, rows_affected: null, duration_ms: 2, notices: [] });
        mock.emit("job-event", { type: "job_finished", job_id: job, tab_id, status: "success", duration_ms: 3, in_transaction: false });
      }, 10);
      return { status: "started", job_id: job, statements: [{ index: 0, sql, start: 0, end: sql.length, classification: { kind: "read", missing_where: false, keyword: "SELECT" } }] };
    };
    mock.handlers.fetch_page = (a: { resultId: string }) => ({ view_rows: 1, total_rows: 1, offset: 0, row_ids: [0], rows: [[`row of ${a.resultId}`]] });
  });
  await expect(cells(page)).toHaveCount(2);
}

/** The notebook's cells, in order. */
const cells = (page: Page) => page.locator("div.group.rounded-xl");
/** The SQL of each cell, in order. */
const sources = (page: Page) =>
  cells(page)
    .locator(".cm-content")
    .evaluateAll((els) => els.map((el) => Array.from(el.querySelectorAll(".cm-line")).map((l) => Array.from(l.childNodes).filter((n) => !(n as Element).classList?.contains("cm-placeholder")).map((n) => n.textContent).join("")).join("\n")));
const runs = async (page: Page) => (await calls(page, "run_query")).map((c) => c.req as Req);

test.describe("notebook", () => {
  test("Mod-Enter runs the cell and shows its output", async ({ page }) => {
    await openNotebook(page);
    await cells(page).nth(0).locator(".cm-content").click();
    await page.keyboard.press("ControlOrMeta+Enter");
    await expect.poll(async () => (await runs(page)).map((r) => [r.tab_id, r.connection_id, r.sql, r.output_name])).toEqual([["nb:nb-1:c1", SHOP.id, "select 1 as first_cell", "first"]]);
    await expect(cells(page).nth(0).getByRole("button", { name: /Output · Shop/ })).toBeVisible();
    await expect(cells(page).nth(0).getByText("1 rows", { exact: true })).toBeVisible();
    // Nothing added, and the next cell didn't run.
    await expect(cells(page)).toHaveCount(2);
    await expect(cells(page).nth(1).getByRole("button", { name: /^Output/ })).toHaveCount(0);
  });

  test("Shift-Enter runs the last cell and adds one at the end; a cell reading results.<name> runs on Results", async ({ page }) => {
    await openNotebook(page);
    await cells(page).nth(1).locator(".cm-content").click();
    await page.keyboard.press("Shift+Enter");
    await expect(cells(page)).toHaveCount(3);
    await expect.poll(() => sources(page)).toEqual(["select 1 as first_cell", "select * from results.first", ""]);
    // results.first is the first cell's output: the cell is sent to the Results connection.
    await expect.poll(async () => (await runs(page)).map((r) => [r.tab_id, r.connection_id, r.sql])).toEqual([["nb:nb-1:c2", RESULTS.id, "select * from results.first"]]);
    await expect(cells(page).nth(1).getByText("1 rows", { exact: true })).toBeVisible();
    // The new cell has the focus: typing goes there.
    await page.keyboard.type("select 3");
    await expect.poll(() => sources(page)).toEqual(["select 1 as first_cell", "select * from results.first", "select 3"]);
  });

  test("Run all runs each cell in order and shows each one's result", async ({ page }) => {
    await openNotebook(page);
    await page.getByRole("button", { name: "Run all" }).click();
    await expect.poll(async () => (await runs(page)).map((r) => [r.tab_id, r.connection_id])).toEqual([
      ["nb:nb-1:c1", SHOP.id],
      ["nb:nb-1:c2", RESULTS.id],
    ]);
    await expect(cells(page).nth(0).getByRole("button", { name: /Output · Shop/ })).toBeVisible();
    await expect(cells(page).nth(1).getByRole("button", { name: /Output · Results/ })).toBeVisible();
    for (const i of [0, 1]) await expect(cells(page).nth(i).getByText("1 rows", { exact: true })).toBeVisible();
    await expect(page.getByRole("button", { name: "Run all" })).toBeEnabled();
  });

  test("cells move and are deleted, and the notebook is saved that way", async ({ page }) => {
    await openNotebook(page);
    const saved = async () => ((await calls(page, "save_notebook")).at(-1)?.notebook as { cells: { id: string }[] } | undefined)?.cells.map((c) => c.id);

    await cells(page).nth(0).getByRole("button", { name: "Move down" }).click();
    await expect.poll(() => sources(page)).toEqual(["select * from results.first", "select 1 as first_cell"]);
    await expect.poll(saved).toEqual(["c2", "c1"]);
    // The first can't move up, the last can't move down.
    await expect(cells(page).nth(0).getByRole("button", { name: "Move up" })).toBeDisabled();
    await expect(cells(page).nth(1).getByRole("button", { name: "Move down" })).toBeDisabled();

    await cells(page).nth(1).getByRole("button", { name: "Move up" }).click();
    await expect.poll(() => sources(page)).toEqual(["select 1 as first_cell", "select * from results.first"]);

    await cells(page).nth(0).getByRole("button", { name: "Delete cell" }).click();
    await expect(cells(page)).toHaveCount(1);
    await expect.poll(() => sources(page)).toEqual(["select * from results.first"]);
    await expect.poll(saved).toEqual(["c2"]);
    // Its session and results are let go.
    expect((await calls(page, "close_tab")).map((c) => c.tabId)).toContain("nb:nb-1:c1");
  });

  test("typing in a cell doesn't measure the toolbar again while the toolbar stays the same", async ({ page }) => {
    // Narrow, with a long production name: the toolbar has dropped its labels and narrowed the name.
    await page.setViewportSize({ width: 1000, height: 800 });
    const prod = { ...SHOP, name: "Production data warehouse (eu-west-1, reporting replica)", env: "prod" };
    await openApp(
      page,
      backend({
        list_connections: [prod],
        load_tabs: [{ id: "tab-1", title: "Orders", sql: "", connection_id: SHOP.id, notebook_id: NOTEBOOK.id }],
        get_notebook: { ...NOTEBOOK, name: "Monthly revenue by region and product line" },
      }),
    );
    const bar = page.getByRole("textbox", { name: "Notebook name" }).locator("xpath=..");
    await expect(bar).toHaveAttribute("data-compact", "");
    // Every width the toolbar reads to check its fit (each read after a stage changed is a layout).
    await bar.evaluate((row) => {
      const w = window as unknown as { __reads: number };
      w.__reads = 0;
      for (const prop of ["clientWidth", "scrollWidth"] as const) {
        const own = Object.getOwnPropertyDescriptor(Element.prototype, prop)!;
        Object.defineProperty(row, prop, {
          configurable: true,
          get() {
            w.__reads++;
            return own.get!.call(this);
          },
        });
      }
    });
    const reads = () => page.evaluate(() => (window as unknown as { __reads: number }).__reads);
    await cells(page).nth(0).locator(".cm-content").click();
    await page.keyboard.press("End");
    // The first key changes the toolbar ("Saved" becomes "Edited"): that one is measured.
    await page.keyboard.type(" ");
    await expect(bar.getByText("Edited", { exact: true })).toBeVisible();
    const before = await reads();
    await page.keyboard.type("as typed_after_the_first_key");
    await expect.poll(() => sources(page)).toEqual(["select 1 as first_cell as typed_after_the_first_key", "select * from results.first"]);
    // The last key's render and layout effects are done by the next frame.
    await page.evaluate(() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))));
    expect(await reads()).toBe(before);
    await expect(bar).toHaveAttribute("data-compact", "");
  });
});
