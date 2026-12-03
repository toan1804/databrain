import { expect, test, type Locator, type Page } from "@playwright/test";
import { answer, backend, calls, emit, openApp, SHOP } from "./app";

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

/** A label shown or hidden (hidden labels stay in the text, with display: none). */
const label = (page: Page, button: string, text = button) => page.getByRole("button", { name: button, exact: true }).getByText(text, { exact: true });

async function openAiPanel(page: Page) {
  await page.getByRole("button", { name: "AI assistant" }).first().click();
  await expect(page.getByRole("textbox", { name: "Message the assistant" })).toBeVisible();
}

test.describe("toolbars fit when the AI panel is open", () => {

  test("DDL tab: labels stay while they fit, then drop", async ({ page }) => {
    await openApp(page, backend({ object_ddl: "CREATE TABLE public.customers (id integer PRIMARY KEY, name text, email text);" }));
    const tree = page.getByRole("treeitem");
    await tree.filter({ hasText: "Shop" }).first().click();
    await tree.filter({ hasText: /^customers/ }).click({ button: "right" });
    await page.getByRole("button", { name: /Show DDL/ }).click();
    await expect(page.getByText("CREATE TABLE").first()).toBeVisible();
    await expect(label(page, "Open in editor")).toBeVisible();

    // A 700 px tab has room for them (a 760 px breakpoint used to drop them).
    await openAiPanel(page);
    await expect(label(page, "Open in editor")).toBeVisible();
    await fits(page, ["Format", "Copy", "Open in editor", "Reload"]);
    await page.setViewportSize({ width: 1100, height: 800 });
    await expect(label(page, "Open in editor")).toBeHidden();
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
    await expect(label(page, "Fit")).toBeVisible();

    await openAiPanel(page);
    await expect(label(page, "Fit")).toBeHidden();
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

// Every toolbar with its widest content, at the widths where a fixed
// breakpoint went wrong (the sidebar takes 300 px and the AI panel 400 px).

/** A production connection with a long name: its badge shows and its name fills the picker. */
const PROD = { ...SHOP, name: "Production data warehouse (eu-west-1, reporting replica)", env: "prod" };

/**
 * The controls of `bar` that aren't whole on screen: past the window's edge,
 * scrolled or clipped out of the row, or covered (by the AI panel). Hidden
 * ones (display: none) are left out.
 */
async function cutOff(bar: Locator): Promise<string[]> {
  return bar.evaluate((el) => {
    const out: string[] = [];
    for (const c of Array.from(el.querySelectorAll<HTMLElement>("button, select, input"))) {
      const r = c.getBoundingClientRect();
      if (!r.width || !r.height) continue;
      const y = r.top + r.height / 2;
      const whole = [r.left + 2, r.right - 2].every((x) => {
        const hit = document.elementFromPoint(x, y);
        return !!hit && c.contains(hit);
      });
      if (r.right > window.innerWidth || !whole) out.push(c.getAttribute("aria-label") || c.textContent?.trim() || c.tagName);
    }
    return out;
  });
}

/** Resize the window; then nothing of `bar` is cut off (once the toolbar has measured itself again). */
async function fitsAt(page: Page, bar: Locator, width: number) {
  await page.setViewportSize({ width, height: 800 });
  await expect.poll(() => cutOff(bar), { message: `cut off at ${width} px` }).toEqual([]);
}

/** The row a control sits in. */
const rowOf = (control: Locator) => control.locator("xpath=ancestor::div[contains(@class,'h-10')][1]");

type Toolbar = {
  /** Opens the tab with its widest toolbar content; returns the toolbar. */
  open: (page: Page) => Promise<Locator>;
  /** A label that drops when space runs out (at 1000 px): [button, label]. */
  label: [string, string];
  /** The label never needs to drop. */
  keepsLabels?: boolean;
  /**
   * The toolbar's last fit stage (`data-…` on the row; see `useLabelsFit`). With
   * the AI panel open the row may scroll, but only once this stage is set (all
   * it can drop is dropped); how narrow that is depends on the fonts (CI's
   * Linux fonts are wider). None: it never needs to scroll.
   */
  lastStage?: "compact" | "tight" | "overflow";
};

const TOOLBARS: Record<string, Toolbar> = {
  "query editor (manual commit, transaction open)": {
    async open(page) {
      await openApp(
        page,
        backend({
          list_connections: [PROD],
          load_tabs: [{ id: "tab-1", title: "Query 1", sql: `${ONE.sql};`, connection_id: SHOP.id, auto_commit: false }],
          run_query: { status: "started", job_id: "job-1", statements: [ONE] },
        }),
      );
      await page.getByRole("button", { name: "Run all" }).click();
      await emit(page, "job-event", { type: "job_finished", job_id: "job-1", tab_id: "tab-1", status: "success", duration_ms: 5, in_transaction: true });
      await expect(page.getByRole("button", { name: "Rollback" })).toBeVisible();
      await expect(page.getByRole("button", { name: "Manual commit" })).toBeVisible();
      return rowOf(page.getByRole("combobox", { name: "Connection", exact: true }));
    },
    label: ["Lineage", "Lineage"],
    lastStage: "overflow",
    // The picker (64 px at least), the PROD badge, Run, Run all, Limit, Manual, Commit and Rollback need about 590 px with the rest in More.
  },
  "DDL tab": {
    async open(page) {
      await openApp(page, backend({ list_connections: [PROD], object_ddl: "CREATE TABLE public.customers (id integer PRIMARY KEY);" }));
      const tree = page.getByRole("treeitem");
      await tree.filter({ hasText: "Production" }).first().click();
      await tree.filter({ hasText: /^customers/ }).click({ button: "right" });
      await page.getByRole("button", { name: /Show DDL/ }).click();
      await expect(page.getByText("CREATE TABLE").first()).toBeVisible();
      return rowOf(page.getByRole("button", { name: "Reload" }));
    },
    label: ["Open in editor", "Open in editor"],
    lastStage: "tight",
  },
  "ER tab": {
    async open(page) {
      const fk = { columns: ["customer_id"], ref_schema: "public", ref_table: "customers", ref_columns: ["id"] };
      const id = { name: "id", data_type: "integer", nullable: false, is_primary_key: true };
      await openApp(
        page,
        backend({
          list_connections: [PROD],
          schema_tables: {
            offline: null,
            stale: false,
            tables: [
              { table: "customers", columns: [id], foreign_keys: [] },
              { table: "orders", columns: [id, { name: "customer_id", data_type: "integer", nullable: true, is_primary_key: false }], foreign_keys: [fk] },
            ],
          },
        }),
      );
      await page.getByRole("treeitem").filter({ hasText: "Production" }).first().click();
      await page.getByRole("treeitem").filter({ hasText: "public" }).click({ button: "right" });
      await page.getByRole("button", { name: "Show ER diagram" }).click();
      await expect(page.getByText("1 foreign key")).toBeVisible();
      return rowOf(page.getByRole("button", { name: "Fit" }));
    },
    label: ["Export", "Export"],
    lastStage: "tight",
  },
  "lineage tab": {
    async open(page) {
      await openApp(
        page,
        backend({
          list_connections: [PROD],
          load_tabs: [{ id: "tab-1", title: "Query 1", sql: `${ONE.sql};`, connection_id: SHOP.id }],
          sql_lineage: {
            graph: {
              nodes: [{ id: "t:public.orders", kind: "table", name: "public.orders", columns: [{ name: "id" }], columns_known: true, written: false }],
              edges: [],
              statements: [{ index: 0, kind: "select", range: { start: 0, end: 20 } }],
              warnings: [],
              partial: false,
              unknown_tables: [],
            },
            checks: [{ index: 0, status: "ok" }],
            described: [],
            combined: [],
          },
        }),
      );
      await page.getByRole("button", { name: "Lineage", exact: true }).click();
      await expect(page.getByRole("button", { name: "Fit" })).toBeVisible();
      return rowOf(page.getByRole("button", { name: "Fit" }));
    },
    label: ["Refresh", "Refresh"],
    lastStage: "tight",
  },
  notebook: {
    async open(page) {
      await openApp(
        page,
        backend({
          list_connections: [PROD],
          load_tabs: [{ id: "tab-1", title: "Revenue", sql: "", connection_id: SHOP.id, notebook_id: "nb-1" }],
          get_notebook: { id: "nb-1", name: "Monthly revenue by region and product line", connection_id: SHOP.id, cells: [{ id: "c1", kind: "sql", source: "select 1" }], created_at: 1, updated_at: 1 },
        }),
      );
      await expect(page.getByRole("button", { name: "Create job" })).toBeVisible();
      return rowOf(page.getByRole("button", { name: "Create job" }));
    },
    label: ["Create job", "Create job"],
    lastStage: "tight",
    // Its name, connection, badge and five buttons need about 580 px even without labels.
  },
  "job tab (long name, runs after another job)": {
    async open(page) {
      const step = { id: "n1", name: "orders_today", kind: "query", connection_id: SHOP.id, sql: "select 1", x: 80, y: 80, load_mode: "insert" };
      // Runs after another job (a time schedule would start it in the app).
      const schedule = { enabled: false, mode: "daily", minutes: 60, at: "06:00", weekdays: [], after_jobs: ["job-load"] };
      const job = { id: "job-orders", name: "Nightly orders and customers refresh for reporting", nodes: [step], edges: [], schedule, created_at: 1, updated_at: 1 };
      const before = { ...job, id: "job-load", name: "Load the warehouse from the shop database", schedule: { ...schedule, after_jobs: [] } };
      await openApp(page, backend({ list_connections: [PROD], __jobs: [job, before] }));
      await page.getByRole("button", { name: "Jobs", exact: true }).click();
      await page.getByText(job.name, { exact: true }).click();
      await expect(page.getByRole("button", { name: "Run job" })).toBeVisible();
      return rowOf(page.getByRole("button", { name: "Run job" }));
    },
    label: ["Run job", "Run job"],
    keepsLabels: true,
  },
};

test.describe("every toolbar fits with its widest content", () => {
  for (const [name, t] of Object.entries(TOOLBARS)) {
    test(`${name}, without the AI panel: labels drop only when needed, nothing is cut off`, async ({ page }) => {
      await page.setViewportSize({ width: 1800, height: 800 });
      const bar = await t.open(page);
      await fitsAt(page, bar, 1800);
      await expect(label(page, ...t.label)).toBeVisible();
      for (const width of [1300, 1200, 1100, 1000]) await fitsAt(page, bar, width);
      await expect(label(page, ...t.label)).toBeVisible({ visible: !!t.keepsLabels });
      // Wide again: the labels come back.
      await fitsAt(page, bar, 1800);
      await expect(label(page, ...t.label)).toBeVisible();
    });

    test(`${name}, with the AI panel: nothing is cut off`, async ({ page }) => {
      await page.setViewportSize({ width: 1300, height: 800 });
      const bar = await t.open(page);
      await openAiPanel(page);
      for (const width of [1300, 1200, 1100]) {
        await page.setViewportSize({ width, height: 800 });
        // The row scrolls only with its last stage set (everything it can drop dropped).
        const state = (last?: string) =>
          bar.evaluate((el, last) => (el.scrollWidth <= el.clientWidth ? "fits" : last && last in el.dataset ? "scrolls" : "cut off"), last);
        await expect.poll(() => state(t.lastStage), { message: `${name} at ${width} px` }).not.toBe("cut off");
        if ((await state(t.lastStage)) === "fits") {
          await fitsAt(page, bar, width);
          continue;
        }
        // Too narrow for even the icons: the row scrolls, and each control can be brought into view whole.
        for (const control of await bar.locator("button:visible, select:visible").all()) {
          // Scrolled as a trackpad would: the row only (scrollIntoView would scroll the panes around it too),
          // until the control is clear of the row's edges: the AI panel's resize handle reaches 4 px into the pane.
          await control.evaluate((c) => {
            const row = c.closest<HTMLElement>(".h-10")!;
            const r = c.getBoundingClientRect();
            const b = row.getBoundingClientRect();
            const edge = 8;
            if (r.right > b.right - edge) row.scrollLeft += r.right - (b.right - edge);
            else if (r.left < b.left + edge) row.scrollLeft -= b.left + edge - r.left;
          });
          const n = await control.evaluate((c) => c.getAttribute("aria-label") || c.textContent?.trim() || c.tagName);
          await expect.poll(async () => (await cutOff(bar)).includes(n), { message: `${n} at ${width} px` }).toBe(false);
        }
      }
    });
  }

  test("schema compare: the pickers shrink, Compare stays inside the window", async ({ page }) => {
    await openApp(page, backend({ list_connections: [PROD] }));
    await page.getByRole("treeitem").filter({ hasText: "Production" }).first().click();
    await page.getByRole("treeitem").filter({ hasText: "public" }).click({ button: "right" });
    await page.getByRole("button", { name: /Compare with another schema/ }).click();
    const compare = page.getByRole("button", { name: "Compare", exact: true });
    await expect(compare).toBeVisible();
    const bar = compare.locator("xpath=..");
    for (const width of [1300, 1100, 1000]) await fitsAt(page, bar, width);
    await openAiPanel(page);
    for (const width of [1300, 1200, 1100]) await fitsAt(page, bar, width);
  });
});

test.describe("query editor toolbar", () => {
  /** The editor of a manual-commit tab on PROD with a transaction open (its widest row). */
  const openTransaction = (page: Page) => TOOLBARS["query editor (manual commit, transaction open)"].open(page);
  const more = (page: Page) => page.getByRole("button", { name: "More actions" });

  test("after Commit the buttons come back out of More (the row is measured again without the badge)", async ({ page }) => {
    await page.setViewportSize({ width: 1250, height: 800 });
    const bar = await openTransaction(page);
    // With the transaction badge the icons don't fit: Lineage and the rest are in More.
    await expect(more(page)).toBeVisible();
    await expect(bar.getByRole("button", { name: "Lineage", exact: true })).toBeHidden();

    await page.getByRole("button", { name: "Commit", exact: true }).click();
    await expect.poll(async () => (await calls(page, "end_transaction")).map((c) => c.commit)).toEqual([true]);
    await expect(page.getByRole("button", { name: "Rollback" })).toBeHidden();
    // No resize happened: only the toolbar's own render brings them back.
    await expect(more(page)).toBeHidden();
    for (const name of ["Lineage", "Plan", "Explain", "AI", "Save as…"]) await expect(bar.getByRole("button", { name, exact: true })).toBeVisible();
    await expect.poll(() => cutOff(bar)).toEqual([]);
  });

  // The badge is the row's production signal: the buttons go into More, the badge stays.
  for (const width of [1300, 1200, 1100, 1000]) {
    test(`a ${width} px window: the PROD badge stays in the row`, async ({ page }) => {
      await page.setViewportSize({ width, height: 800 });
      const bar = await openTransaction(page);
      // From 1,250 px down the buttons are in More.
      if (width < 1250) await expect(more(page)).toBeVisible();
      const badge = bar.getByText("prod", { exact: true });
      await expect(badge).toBeVisible();
      const [b, r] = [await badge.boundingBox(), await bar.boundingBox()];
      expect(b && r && b.x >= r.x && b.x + b.width <= r.x + r.width, "the badge is inside the row").toBeTruthy();
    });
  }

  test("More actions: Plan and Explain wait for a connection, Save works from there", async ({ page }) => {
    await page.setViewportSize({ width: 1000, height: 800 });
    await openApp(page, backend({ load_tabs: [{ id: "tab-1", title: "Query 1", sql: "select 1;", connection_id: null, auto_commit: false }] }));
    await answer(page, "save_query", { id: "q-1", name: "Daily check", sql: "select 1;", connection_id: null, folder_id: null, description: null, tags: [], created_at: 1, updated_at: 1 });
    await openAiPanel(page);
    await more(page).click();
    await expect(more(page)).toHaveAttribute("aria-expanded", "true");
    await expect(page.getByRole("button", { name: /^Query plan/ })).toBeDisabled();
    await expect(page.getByRole("button", { name: "Explain", exact: true })).toBeDisabled();
    await expect(page.getByRole("button", { name: /^Lineage/ })).toBeEnabled();

    await page.getByRole("button", { name: /^Save as…/ }).click();
    await expect(more(page)).toHaveAttribute("aria-expanded", "false");
    await page.getByLabel("Name", { exact: true }).fill("Daily check");
    await page.getByRole("dialog").getByRole("button", { name: "Save", exact: true }).click();
    await expect.poll(async () => (await calls(page, "save_query")).map((c) => (c.query as { name: string; sql: string }).name)).toEqual(["Daily check"]);
    await expect(page.getByRole("tab", { name: /Daily check/ })).toBeVisible();
  });
});
