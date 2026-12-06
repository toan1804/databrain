import { expect, test, type Page } from "@playwright/test";
import { backend, emit, openApp, SHOP } from "./app";

// The result toolbar, narrowed by the AI panel, drops its labels and then
// moves its buttons on the right into More: nothing is cut off.

const rows = [["alice"], ["Bob"]];

async function showResult(page: Page, aiWidth: number) {
  await page.addInitScript((w) => localStorage.setItem("db.aiw", String(w)), aiWidth);
  await openApp(
    page,
    backend({
      load_tabs: [{ id: "tab-1", title: "Query 1", sql: "select name from customers", connection_id: SHOP.id }],
      run_query: {
        status: "started",
        job_id: "job-1",
        statements: [
          { index: 0, sql: "select name from customers", start: 0, end: 26, classification: { kind: "read", missing_where: false, keyword: "SELECT" } },
        ],
      },
      fetch_page: { view_rows: 2, total_rows: 2, offset: 0, row_ids: [0, 1], rows },
    }),
  );
  await page.getByRole("button", { name: "Run all" }).click();
  await emit(page, "job-event", {
    type: "statement_finished",
    job_id: "job-1",
    tab_id: "tab-1",
    index: 0,
    result: {
      id: "res-1",
      columns: [{ name: "name", data_type: "Utf8", db_type: "text", family: "text" }],
      total_rows: 2,
      complete: true,
      truncated: false,
      bytes: 20,
    },
    output: null,
    rows_affected: null,
    duration_ms: 3,
    notices: [],
  });
  await emit(page, "job-event", { type: "job_finished", job_id: "job-1", tab_id: "tab-1", status: "success", duration_ms: 5, in_transaction: false });
  await expect(page.getByTestId("data-grid-canvas")).toBeVisible();
  await page.getByRole("button", { name: "AI assistant" }).first().click();
  await expect(page.getByRole("textbox", { name: "Message the assistant" })).toBeVisible();
}

/** The toolbar holding Export (shown, or in More). */
const toolbar = (page: Page) => page.locator("div.group.h-10").filter({ has: page.getByLabel("Filter rows") });

test("with the AI panel taking most of the width, the buttons on the right go into More", async ({ page }) => {
  // The editor and its results get about 450 px of the 1400.
  await showResult(page, 600);
  const bar = toolbar(page);
  await expect(bar.getByRole("button", { name: "More actions" })).toBeVisible();
  await expect(bar.getByRole("button", { name: "Export", exact: true })).toBeHidden();
  // What is shown lies inside the toolbar.
  const box = (await bar.boundingBox())!;
  for (const b of await bar.getByRole("button").all()) {
    if (!(await b.isVisible())) continue;
    const r = (await b.boundingBox())!;
    expect(r.x + r.width, (await b.getAttribute("aria-label")) ?? "").toBeLessThanOrEqual(box.x + box.width + 0.5);
  }
  await bar.getByRole("button", { name: "More actions" }).click();
  await expect(page.getByRole("button", { name: "Export", exact: true })).toBeVisible();
  await expect(page.getByRole("button", { name: "Load into…", exact: true })).toBeVisible();
});

test("with room, the buttons stay in the toolbar and there is no More", async ({ page }) => {
  await showResult(page, 300);
  const bar = toolbar(page);
  await expect(bar.getByRole("button", { name: "Export", exact: true })).toBeVisible();
  await expect(bar.getByRole("button", { name: "More actions" })).toBeHidden();
});
