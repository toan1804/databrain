import { expect, test, type Page } from "@playwright/test";
import { backend, emit, openApp, SHOP } from "./app";

/** Every button of the toolbar row ends inside the row (nothing cut off on the right). */
async function fits(page: Page, names: string[]) {
  for (const name of names) {
    const button = page.getByRole("button", { name, exact: true }).last();
    await expect(button).toBeVisible();
    const box = await button.boundingBox();
    const view = page.viewportSize();
    expect(box && view && box.x + box.width <= view.width, `${name} is cut off`).toBeTruthy();
  }
}

async function openAiPanel(page: Page) {
  await page.getByRole("button", { name: "AI assistant" }).first().click();
  await expect(page.getByRole("textbox", { name: "Message the assistant" })).toBeVisible();
}

test.describe("toolbars fit when the AI panel is open", () => {

  test("DDL tab: buttons drop their labels", async ({ page }) => {
    await openApp(page, backend({ object_ddl: "CREATE TABLE public.customers (id integer PRIMARY KEY, name text, email text);" }));
    const tree = page.getByRole("treeitem");
    await tree.filter({ hasText: "Shop" }).first().click();
    await tree.filter({ hasText: /^customers/ }).click({ button: "right" });
    await page.getByRole("button", { name: /Show DDL/ }).click();
    await expect(page.getByText("CREATE TABLE").first()).toBeVisible();
    await expect(page.getByRole("button", { name: "Open in editor" })).toContainText("Open in editor");

    await openAiPanel(page);
    await expect(page.getByRole("button", { name: "Open in editor" })).not.toContainText("Open in editor");
    await fits(page, ["Format", "Copy", "Open in editor", "Reload"]);
  });

  test("ER tab: buttons drop their labels", async ({ page }) => {
    await openApp(
      page,
      backend({ schema_tables: { offline: null, stale: false, tables: [{ table: "customers", columns: [{ name: "id", data_type: "integer", nullable: false, is_primary_key: true }], foreign_keys: [] }] } }),
    );
    await page.getByRole("treeitem").filter({ hasText: "Shop" }).first().click();
    await page.getByRole("treeitem").filter({ hasText: "public" }).click({ button: "right" });
    await page.getByRole("button", { name: "Show ER diagram" }).click();
    await expect(page.getByRole("button", { name: "Fit" })).toContainText("Fit");

    await openAiPanel(page);
    await expect(page.getByRole("button", { name: "Fit" })).not.toContainText("Fit");
    await fits(page, ["Fit", "Refresh", "Export"]);
  });
});

const ONE = { index: 0, sql: "select * from orders", start: 0, end: 20, classification: { kind: "read", missing_where: false, keyword: "SELECT" } };
const COLS = [{ name: "id", data_type: "Int32", db_type: "int4", family: "number" }];
const OUTPUT = {
  handle: "r1",
  name: null,
  version_of: null,
  result_id: "res-1",
  connection_id: SHOP.id,
  connection_name: SHOP.name,
  kind: "postgres",
  sql: ONE.sql,
  tab_id: "tab-1",
  statement_index: 0,
  created_at: Date.now(),
  started_at: Date.now(),
  rows: 1,
  columns: COLS,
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

/** A tab with one result that has an output (so Keep and Compare with… show too). */
async function openResult(page: Page) {
  await openApp(
    page,
    backend({
      load_tabs: [{ id: "tab-1", title: "Query 1", sql: `${ONE.sql};`, connection_id: SHOP.id }],
      run_query: { status: "started", job_id: "job-1", statements: [ONE] },
      fetch_page: { view_rows: 1, total_rows: 1, offset: 0, row_ids: [0], rows: [["1"]] },
    }),
  );
  await page.getByRole("button", { name: "Run all" }).click();
  await emit(page, "job-event", {
    type: "statement_finished",
    job_id: "job-1",
    tab_id: "tab-1",
    index: 0,
    result: { id: "res-1", columns: COLS, total_rows: 1, complete: true, truncated: false, bytes: 10 },
    output: OUTPUT,
    rows_affected: null,
    duration_ms: 3,
    notices: [],
  });
  await emit(page, "job-event", { type: "job_finished", job_id: "job-1", tab_id: "tab-1", status: "success", duration_ms: 5, in_transaction: false });
  await expect(page.getByRole("button", { name: "Compare with…" })).toBeVisible();
}

const RESULT_BUTTONS = ["Keep result", "Saved views", "Find in results", "Value panel", "Ask AI", "Edit", "Load into…", "Compare with…", "Export"];
// Hidden labels stay in the text (display: none), so look at the label itself.
const exportLabel = (page: Page) => page.getByRole("button", { name: "Export", exact: true }).getByText("Export", { exact: true });

test.describe("result toolbar", () => {
  test("labels show when the window is wide enough for them", async ({ page }) => {
    await page.setViewportSize({ width: 1800, height: 800 });
    await openResult(page);
    await expect(exportLabel(page)).toBeVisible();
    await fits(page, RESULT_BUTTONS);
  });

  // With every label the toolbar needs about 1010 px. They used to drop only
  // below a 768 px result pane, which the AI panel reached but a 1070-1310 px
  // window on its own didn't: Export was cut in half.
  for (const width of [1100, 1200, 1300]) {
    test(`a ${width} px window without the AI panel: labels drop, nothing is cut off`, async ({ page }) => {
      await page.setViewportSize({ width, height: 800 });
      await openResult(page);
      await expect(exportLabel(page)).toBeHidden();
      await fits(page, RESULT_BUTTONS);
    });
  }

  test("the labels come back when the window grows again", async ({ page }) => {
    await page.setViewportSize({ width: 1200, height: 800 });
    await openResult(page);
    await expect(exportLabel(page)).toBeHidden();
    await page.setViewportSize({ width: 1800, height: 800 });
    await expect(exportLabel(page)).toBeVisible();
    await fits(page, RESULT_BUTTONS);
  });

  test("with the AI panel open: labels drop, nothing is cut off", async ({ page }) => {
    await openResult(page);
    await openAiPanel(page);
    await expect(exportLabel(page)).toBeHidden();
    await fits(page, RESULT_BUTTONS);
  });
});
