import { expect, test, type Page } from "@playwright/test";
import { backend, calls, emit, openApp, SHOP } from "./app";

// Main flows without a spec of their own: run the statement at the cursor,
// run a History entry again, the Outputs panel, the command palette.

type Req = { tab_id: string; connection_id: string; sql: string; base_offset: number };
const reqs = async (page: Page) => (await calls(page, "run_query")).map((c) => c.req as Req);

/** run_query answers "started" with one statement where the request puts it (its base offset). */
async function startsJobs(page: Page) {
  await page.evaluate(() => {
    const mock = (window as unknown as { __DB_MOCK__: { handlers: Record<string, unknown> } }).__DB_MOCK__;
    let n = 0;
    mock.handlers.run_query = (a: { req: { sql: string; base_offset: number } }) => ({
      status: "started",
      job_id: `job-${++n}`,
      statements: [{ index: 0, sql: a.req.sql, start: a.req.base_offset, end: a.req.base_offset + a.req.sql.length, classification: { kind: "read", missing_where: false, keyword: "SELECT" } }],
    });
  });
}

test.describe("run the statement at the cursor", () => {
  const SCRIPT = "select 1;\nselect * from nope;\nselect 3;";

  test("Mod-Enter runs only the statement the cursor is in, and its error is marked there", async ({ page }) => {
    await openApp(page, backend({ load_tabs: [{ id: "tab-1", title: "Query 1", sql: SCRIPT, connection_id: SHOP.id }] }));
    await startsJobs(page);
    // As the backend splits it: the statement around the cursor (right after its `;` too), without the `;`.
    await page.evaluate(() => {
      const mock = (window as unknown as { __DB_MOCK__: { handlers: Record<string, unknown> } }).__DB_MOCK__;
      mock.handlers.statement_at_cursor = (a: { text: string; cursor: number }) => {
        let start = 0;
        for (const part of a.text.split(";")) {
          const end = start + part.length;
          if (a.cursor <= end + 1) {
            const lead = part.length - part.trimStart().length;
            return { start: start + lead, end, sql: part.trim() };
          }
          start = end + 1;
        }
        return null;
      };
    });
    await page.locator(".cm-line").nth(1).click();
    await page.keyboard.press("End");
    await page.keyboard.press("ControlOrMeta+Enter");

    await expect.poll(() => reqs(page)).toEqual([expect.objectContaining({ tab_id: "tab-1", connection_id: SHOP.id, sql: "select * from nope", base_offset: 10 })]);
    const asked = (await calls(page, "statement_at_cursor"))[0];
    expect(asked).toMatchObject({ kind: "postgres", text: SCRIPT });
    expect(asked.cursor).toBe(SCRIPT.indexOf("\nselect 3"));

    // The server points at `nope` (character 15 of the statement).
    await emit(page, "job-event", {
      type: "statement_failed",
      job_id: "job-1",
      tab_id: "tab-1",
      index: 0,
      error: { kind: "query", message: 'relation "nope" does not exist', position: 15 },
      duration_ms: 2,
      statement_start: 10,
    });
    await emit(page, "job-event", { type: "job_finished", job_id: "job-1", tab_id: "tab-1", status: "error", duration_ms: 3, in_transaction: false });
    const mark = page.locator(".cm-error-underline");
    await expect(mark).toHaveText("nope");
    await expect(page.locator(".cm-line").nth(1).locator(".cm-error-underline")).toHaveCount(1);
    await expect(page.getByText('relation "nope" does not exist').first()).toBeVisible();
  });
});

test("History: Run again opens the entry in a new tab on its connection and runs it", async ({ page }) => {
  const entry = {
    id: 7,
    connection_id: SHOP.id,
    connection_name: SHOP.name,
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
  await openApp(page, backend({ list_history: [entry] }));
  await startsJobs(page);
  await page.getByRole("button", { name: "History", exact: true }).click();
  await page.getByRole("button", { name: "Run again", exact: true }).click();

  await expect(page.getByRole("tab")).toHaveCount(2);
  await expect.poll(() => reqs(page)).toEqual([expect.objectContaining({ connection_id: SHOP.id, sql: entry.sql })]);
  const [req] = await reqs(page);
  expect(req.tab_id).not.toBe("tab-1");
  await expect(page.getByRole("tab", { selected: true })).not.toContainText("Query 1");
  await expect(page.getByRole("textbox", { name: "SQL editor" })).toHaveText(entry.sql);
});

test.describe("Outputs panel", () => {
  const output = (handle: string, over: Record<string, unknown> = {}) => ({
    handle,
    name: null,
    version_of: null,
    result_id: `res-${handle}`,
    connection_id: SHOP.id,
    connection_name: SHOP.name,
    kind: "postgres",
    sql: `select * from orders -- ${handle}`,
    tab_id: "tab-gone",
    statement_index: 0,
    created_at: Date.now(),
    started_at: Date.now(),
    rows: 3,
    columns: [],
    truncated: false,
    row_limit: null,
    bytes: 100,
    pinned: false,
    spilled: false,
    state: "live",
    origin: "user",
    last_used: Date.now(),
    active: false,
    kept: false,
    ...over,
  });

  /** The outputs' chips (a row's own name starts with its chip's). */
  const chips = (page: Page) => page.getByRole("button", { name: /^Output (r\d+|revenue)$/ });
  const LIST = [output("r1"), output("r2"), output("r3"), output("r4", { active: true })];

  /** The panel over a backend that keeps its outputs (list, rename, pin, drop). */
  async function openOutputs(page: Page) {
    await openApp(page, backend({ list_outputs: LIST }));
    await page.evaluate((list) => {
      const mock = (window as unknown as { __DB_MOCK__: { handlers: Record<string, unknown> } }).__DB_MOCK__;
      let outs = list as { handle: string; name: string | null; pinned: boolean; active: boolean }[];
      const one = (h: string) => outs.find((o) => o.handle === h)!;
      const set = (h: string, patch: object) => {
        outs = outs.map((o) => (o.handle === h ? { ...o, ...patch } : o));
        return one(h);
      };
      mock.handlers.list_outputs = () => outs;
      mock.handlers.rename_output = (a: { handle: string; name: string | null }) => set(a.handle, { name: a.name });
      mock.handlers.pin_output = (a: { handle: string; pinned: boolean }) => set(a.handle, { pinned: a.pinned });
      mock.handlers.drop_output = (a: { reference: string }) => {
        const o = one(a.reference);
        outs = outs.filter((x) => x !== o);
        return o;
      };
      mock.handlers.drop_unpinned_outputs = () => {
        const n = outs.length;
        outs = outs.filter((o) => o.pinned || o.active);
        return n - outs.length;
      };
    }, LIST);
    await page.getByRole("button", { name: "Outputs", exact: true }).click();
    for (const h of ["r1", "r2", "r3", "r4"]) await expect(page.getByRole("button", { name: `Output ${h}`, exact: true })).toBeVisible();
  }

  test("rename, pin, drop one, then free the unpinned ones", async ({ page }) => {
    await openOutputs(page);

    // Rename: double-click the chip, type, Enter.
    await page.getByRole("button", { name: "Output r1", exact: true }).dblclick();
    await page.getByRole("textbox", { name: "Output name" }).fill("revenue");
    await page.keyboard.press("Enter");
    await expect(page.getByRole("button", { name: "Output revenue", exact: true })).toBeVisible();
    // The first click's menu doesn't stay open over the list.
    await expect(page.locator("[data-popover]")).toHaveCount(0);
    expect(await calls(page, "rename_output")).toEqual([{ handle: "r1", name: "revenue" }]);

    // Pin from the chip's menu: the Pinned filter shows it alone.
    await page.getByRole("button", { name: "Output r2", exact: true }).click();
    await page.getByRole("button", { name: "Pin (keep across runs and restarts)" }).click();
    await expect.poll(() => calls(page, "pin_output")).toEqual([{ handle: "r2", pinned: true }]);
    await page.getByRole("radio", { name: "pinned" }).click();
    await expect(chips(page)).toHaveCount(1);
    await expect(page.getByRole("button", { name: "Output r2", exact: true })).toBeVisible();
    await page.getByRole("radio", { name: "all" }).click();

    // Drop one: asked first, then gone.
    await page.getByRole("button", { name: "Output r3", exact: true }).hover();
    await page.getByRole("button", { name: "Drop output r3", exact: true }).click();
    const dialog = page.getByRole("dialog");
    await expect(dialog).toContainText("Drop output r3?");
    await dialog.getByRole("button", { name: "Drop", exact: true }).click();
    await expect(page.getByRole("button", { name: "Output r3", exact: true })).toHaveCount(0);
    expect(await calls(page, "drop_output")).toEqual([{ reference: "r3" }]);

    // Free the rest: the pinned one and the tab's current result (r4) stay.
    await page.getByRole("button", { name: "Drop unpinned outputs" }).click();
    await expect(dialog).toContainText("Drop 1 unpinned output?");
    await dialog.getByRole("button", { name: "Drop", exact: true }).click();
    await expect(page.getByRole("button", { name: "Output revenue", exact: true })).toHaveCount(0);
    await expect(chips(page)).toHaveCount(2);
    for (const h of ["r2", "r4"]) await expect(page.getByRole("button", { name: `Output ${h}`, exact: true })).toBeVisible();
    // Nothing left to free.
    await expect(page.getByRole("button", { name: "Drop unpinned outputs" })).toBeDisabled();
  });
});

test("command palette: the arrows move the selection and Enter runs the selected entry", async ({ page }) => {
  await openApp(
    page,
    backend({
      load_tabs: [
        { id: "tab-1", title: "Query 1", sql: "", connection_id: SHOP.id },
        { id: "tab-2", title: "Revenue report", sql: "", connection_id: SHOP.id },
        { id: "tab-3", title: "Orders report", sql: "", connection_id: SHOP.id },
      ],
    }),
  );
  await page.getByRole("button", { name: /^Search commands/ }).click();
  const palette = page.getByRole("dialog", { name: "Command palette" });
  await page.keyboard.type("report");
  const options = palette.getByRole("option");
  await expect(options).toHaveText(["Revenue report", "Orders report"]);
  await expect(options.nth(0)).toHaveAttribute("aria-selected", "true");
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("ArrowDown"); // stays on the last
  await expect(options.nth(1)).toHaveAttribute("aria-selected", "true");
  await page.keyboard.press("ArrowUp");
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("Enter");
  await expect(palette).toHaveCount(0);
  await expect(page.getByRole("tab", { selected: true })).toContainText("Orders report");
});
