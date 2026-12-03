import { expect, test, type Locator, type Page } from "@playwright/test";
import type { CombinedStatementView } from "../src/lib/bindings/CombinedStatementView";
import { backend, OBJECTS, openApp, SHOP } from "./app";

// What the editor draws over its text (a combined query's "Parts on" row, the
// find bar, completion and hover tooltips) stays under every dialog.

const SQL = "WITH o AS (@Shop SELECT id FROM orders)\nSELECT * FROM o";
const COMBINED: CombinedStatementView[] = [
  {
    start: 0,
    end: SQL.length,
    loose: false,
    error: null,
    parts: [
      {
        name: "o",
        reference: "Shop",
        body_start: SQL.indexOf("(") + 1,
        body_end: SQL.indexOf(")"),
        inner_start: SQL.indexOf(" SELECT id"),
        inner_end: SQL.indexOf(")"),
        sql: "SELECT id FROM orders",
        connection: { id: SHOP.id, name: SHOP.name, kind: "postgres", env: "dev", read_only: false, color: SHOP.color },
        unknown: null,
      },
    ],
  },
];

async function openCombined(page: Page) {
  await openApp(page, backend({ load_tabs: [{ id: "tab-1", title: "Query 1", sql: SQL, connection_id: SHOP.id }], combined_parts: COMBINED }));
  const row = page.getByRole("toolbar", { name: "Connections of this combined query" });
  await expect(row).toContainText("Parts on");
  return row;
}

/** What is drawn at `el`'s center belongs to the open dialog (its backdrop or the dialog), not `el`. */
async function coveredByDialog(el: Locator) {
  const box = await el.boundingBox();
  expect(box).not.toBeNull();
  const hit = await el.page().evaluate(
    ([x, y]) => {
      const top = document.elementFromPoint(x, y);
      const backdrop = document.querySelector('[role="dialog"]')?.parentElement;
      return { covered: !!(top && backdrop?.contains(top)), what: top ? `${top.tagName}.${top.className}` : "nothing" };
    },
    [box!.x + box!.width / 2, box!.y + box!.height / 2],
  );
  expect(hit.covered, `drawn over the dialog: ${hit.what}`).toBe(true);
}

test.describe("editor overlays stay under dialogs", () => {
  test("the Parts on row is under Settings", async ({ page }) => {
    const row = await openCombined(page);
    await page.getByRole("button", { name: "Settings", exact: true }).click();
    await expect(page.getByRole("dialog")).toBeVisible();
    await coveredByDialog(row);
  });

  test("the Parts on row and the find bar are under the command palette and the connection dialog", async ({ page }) => {
    const row = await openCombined(page);
    await page.locator(".cm-content").first().click();
    await page.keyboard.press("ControlOrMeta+f");
    const find = page.locator(".cm-panel.cm-search");
    await expect(find).toBeVisible();

    await page.getByRole("button", { name: /Search commands, connections/ }).click();
    await expect(page.getByRole("dialog")).toBeVisible();
    await coveredByDialog(row);
    await coveredByDialog(find);
    await page.keyboard.press("Escape");
    await expect(page.getByRole("dialog")).toHaveCount(0);

    await page.getByRole("button", { name: "New connection", exact: true }).click();
    await expect(page.getByRole("dialog")).toBeVisible();
    await coveredByDialog(row);
    await coveredByDialog(find);
  });

  test("editor tooltips are layered under dialogs", async ({ page }) => {
    await openApp(page, backend({ complete_tables_local: [OBJECTS[0]], complete_tables: [OBJECTS[0]] }));
    await page.locator(".cm-content").first().click();
    await page.keyboard.type("SELECT * FROM cus");
    const tooltip = page.locator(".cm-tooltip-autocomplete");
    await expect(tooltip).toBeVisible();
    // A hover card stays up when a shortcut opens a dialog (the mouse didn't
    // move): tooltips are under the dialogs' layer (z-50), above the editor's.
    const z = await tooltip.evaluate((el) => Number(getComputedStyle(el).zIndex));
    expect(z).toBeLessThan(50);
    expect(z).toBeGreaterThan(10);
  });
});
