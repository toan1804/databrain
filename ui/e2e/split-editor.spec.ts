import { expect, test } from "@playwright/test";
import { backend, openApp, SHOP } from "./app";

const TABS = [
  { id: "tab-1", title: "Query 1", sql: "select 1", connection_id: SHOP.id },
  { id: "tab-2", title: "Orders", sql: "select * from orders", connection_id: SHOP.id },
];

test("drag a tab to the right of the editor to split it, and back", async ({ page }) => {
  await openApp(page, backend({ load_tabs: TABS }));
  const orders = page.getByRole("tab", { name: /Orders/ });
  const editor = page.getByRole("textbox", { name: "SQL editor" }).first();
  const box = (await editor.boundingBox())!;

  // HTML5 drag: the drop zones appear once the drag has started.
  await orders.hover();
  await page.mouse.down();
  await page.mouse.move(box.x + box.width - 60, box.y + 80, { steps: 5 });
  await expect(page.getByText("Split right", { exact: true })).toBeVisible();
  await page.mouse.move(box.x + box.width - 50, box.y + 90, { steps: 2 });
  await page.mouse.up();

  const left = page.getByRole("tablist", { name: "Left pane tabs" });
  const right = page.getByRole("tablist", { name: "Right pane tabs" });
  await expect(left.getByRole("tab")).toHaveText([/Query 1/]);
  await expect(right.getByRole("tab")).toHaveText([/Orders/]);
  // Both editors are on screen, side by side.
  const editors = page.getByRole("textbox", { name: "SQL editor" });
  await expect(editors.nth(0)).toBeVisible();
  await expect(editors.nth(1)).toBeVisible();
  const [a, b] = [(await editors.nth(0).boundingBox())!, (await editors.nth(1).boundingBox())!];
  expect(Math.abs(a.y - b.y)).toBeLessThan(2);
  expect(a.x === b.x).toBeFalsy();
  await expect(page.getByRole("button", { name: "Run", exact: true })).toHaveCount(2);
  await page.screenshot({ path: "test-results/split-editor.png" });

  // A click in the left pane makes its tab the one ⌘W closes.
  await page.getByText("select 1").click();
  await expect(left.getByRole("tab", { name: /Query 1/ })).toHaveAttribute("aria-selected", "true");

  // ⌘\ joins the panes again.
  await page.keyboard.press("ControlOrMeta+Backslash");
  await expect(page.getByRole("tablist", { name: "Tabs" }).getByRole("tab")).toHaveCount(2);
  await expect(right).toHaveCount(0);
});

test("⌘\\ on a lone tab opens a new query tab beside it", async ({ page }) => {
  await openApp(page);
  await page.keyboard.press("ControlOrMeta+Backslash");
  await expect(page.getByRole("tablist", { name: "Right pane tabs" }).getByRole("tab")).toHaveText([/Query 2/]);
  await expect(page.getByRole("tablist", { name: "Left pane tabs" }).getByRole("tab")).toHaveText([/Query 1/]);
});
