import { expect, test } from "@playwright/test";
import { answer, backend, calls, openApp } from "./app";
import type { SessionBrief } from "../src/lib/bindings/SessionBrief";

const BRIEF: SessionBrief = {
  connection_name: "Shop",
  kind: "postgres",
  editor: [{ name: "public.orders", known: true, kind: "table", comment: "One row per order", row_estimate: 3000, notes: 1, written: false, last_used: null }],
  recent: [{ name: "public.customers", known: true, kind: "table", comment: null, row_estimate: 250, notes: 0, written: false, last_used: Date.now() - 600_000 }],
  most_used: [{ table: "public.orders", queries: 12, days: 3, last_seen: 0 }],
  last_failure: { sql: "select totl from orders", error: 'column "totl" does not exist', at: Date.now() - 120_000 },
  indexed: true,
};

test("the session bot is off until turned on", async ({ page }) => {
  await openApp(page, backend({ session_brief: BRIEF }));
  await expect(page.getByRole("button", { name: "Run", exact: true })).toBeVisible();
  await expect(page.getByRole("button", { name: "Session bot" })).toHaveCount(0);
  expect(await calls(page, "session_brief")).toEqual([]);
});

test("the session bot shows the tab's brief after a burst, and hands a question to the assistant", async ({ page }) => {
  page.on("console", (m) => m.type() === "error" && console.log("[console]", m.text().slice(0, 300)));
  await openApp(
    page,
    backend({
      load_tabs: [{ id: "tab-1", title: "Query 1", sql: "select * from orders", connection_id: "conn-shop" }],
      get_settings: { active_tab: "tab-1", update_check: false, session_bot: true },
      session_brief: BRIEF,
    }),
  );
  const bot = page.getByRole("button", { name: "Session bot" });
  await expect(bot).toBeVisible();
  await expect.poll(async () => (await calls(page, "session_brief")).at(-1)).toEqual({ connectionId: "conn-shop", sql: "select * from orders" });

  await bot.click();
  await expect(page.getByTestId("bot-burst")).toBeAttached();
  const card = page.getByRole("dialog", { name: "Session bot" });
  await expect(card).toContainText("Your last run on Shop failed 2m ago. This editor reads orders.");
  await expect(card).toContainText("~3,000 rows · 1 note · One row per order");
  await expect(card).toContainText('column "totl" does not exist');
  await expect(card).toContainText("12 queries");
  await page.waitForTimeout(250);
  await page.screenshot({ path: "test-results/session-bot.png" });
  await expect(page.getByTestId("bot-burst")).toHaveCount(0);

  await answer(page, "ai_send", "run-1");
  await card.getByRole("button", { name: /Why did my last run fail/ }).click();
  await expect(card).toHaveCount(0);
  await expect.poll(async () => (await calls(page, "ai_send")).length).toBe(1);
  const sent = (await calls(page, "ai_send"))[0].args as { message: string; connection_id: string };
  expect(sent.message).toContain('column "totl" does not exist');
  expect(sent.connection_id).toBe("conn-shop");
});
