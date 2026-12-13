import { expect, test, type Page } from "@playwright/test";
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

async function openWithBot(page: Page, character: string) {
  await openApp(
    page,
    backend({
      load_tabs: [{ id: "tab-1", title: "Query 1", sql: "select * from orders", connection_id: "conn-shop" }],
      get_settings: { active_tab: "tab-1", update_check: false, session_bot: true, session_bot_look: { character, effect: "sparkles", tips: true } },
      session_brief: { ...BRIEF, last_failure: null },
    }),
  );
  const bot = page.getByRole("button", { name: "Session bot" });
  await expect(bot.locator(".bot-figure")).toHaveAttribute("data-kind", character);
  return { bot, dock: page.getByTestId("bot-dock"), home: (await bot.boundingBox())! };
}

async function dragBy(page: Page, from: { x: number; y: number; width: number; height: number }, dx: number, dy: number) {
  await page.mouse.move(from.x + from.width / 2, from.y + from.height / 2);
  await page.mouse.down();
  await page.mouse.move(from.x + from.width / 2 + dx, from.y + from.height / 2 + dy, { steps: 8 });
}

test("the session bot can be dragged away and parachutes straight back into its corner", async ({ page }) => {
  const { bot, dock, home } = await openWithBot(page, "brainy");
  await dragBy(page, home, -300, -260);
  await expect(bot.locator(".bot-figure")).toHaveClass(/is-drag/);
  const away = (await bot.boundingBox())!;
  expect(home.x - away.x).toBeGreaterThan(250);
  expect(home.y - away.y).toBeGreaterThan(200);
  await page.mouse.up();

  // Not a click: no card. It glides to the corner under a parachute and lands there, without a run.
  await expect(dock).toHaveAttribute("data-move", "chute");
  const moves = new Set<string>();
  const seen = setInterval(() => void dock.getAttribute("data-move").then((m) => m && moves.add(m)).catch(() => {}), 50);
  await page.waitForTimeout(900);
  const mid = (await bot.boundingBox())!;
  expect(mid.x).toBeGreaterThan(away.x + 20); // drifting toward the corner, not just down
  await page.screenshot({ path: "test-results/session-bot-chute.png" });
  await expect(page.getByRole("dialog", { name: "Session bot" })).toHaveCount(0);
  await expect(dock).not.toHaveAttribute("data-move", /./, { timeout: 6000 });
  clearInterval(seen);
  expect(moves.has("run")).toBe(false);
  const back = (await bot.boundingBox())!;
  expect(Math.abs(back.x - home.x)).toBeLessThan(1);
  expect(Math.abs(back.y - home.y)).toBeLessThan(1);

  // Back home it is an ordinary click target again.
  await bot.click();
  await expect(page.getByRole("dialog", { name: "Session bot" })).toContainText("This editor reads orders.");
});

test("the session bot flies back on the jets under it from far along the floor", async ({ page }) => {
  const { bot, dock, home } = await openWithBot(page, "mochi");
  await dragBy(page, home, -600, -20);
  await page.mouse.up();
  await expect(dock).toHaveAttribute("data-move", "ignite");
  await expect(bot.locator(".bot-jets")).toBeVisible();
  await expect(dock).toHaveAttribute("data-move", "fly");
  await page.waitForTimeout(300);
  await page.screenshot({ path: "test-results/session-bot-fly.png" });
  await expect(dock).not.toHaveAttribute("data-move", /./, { timeout: 5000 });
  const back = (await bot.boundingBox())!;
  expect(Math.abs(back.x - home.x)).toBeLessThan(1);
  expect(Math.abs(back.y - home.y)).toBeLessThan(1);
});

test("a bot pack from the settings is drawn checked: no script runs and it can't paint over the app", async ({ page }) => {
  const pack = {
    format: "databrain-bot",
    version: 1,
    id: "cat",
    name: "Whiskers",
    svg: `<svg viewBox="0 0 100 100" onload="window.__pwned = 1"><script>window.__pwned = 2</script><circle class="head" cx="50" cy="50" r="30" onmouseover="window.__pwned = 3"/><foreignObject width="100" height="100"><img src="x" onerror="window.__pwned = 4"></foreignObject><circle class="huge" cx="50" cy="50" r="2000"/></svg>`,
    css: `.head { fill: rgb(251, 146, 60) } .huge { fill: rgb(0, 128, 0); opacity: .01 } .x { position: fixed }`,
    moves: { down: "chute", floor: "run" },
  };
  await openApp(
    page,
    backend({
      load_tabs: [{ id: "tab-1", title: "Query 1", sql: "select * from orders", connection_id: "conn-shop" }],
      get_settings: { active_tab: "tab-1", update_check: false, session_bot: true, session_bot_look: { character: "custom:cat", effect: "none", tips: false }, session_bot_packs: [pack] },
      session_brief: { ...BRIEF, last_failure: null },
    }),
  );
  const bot = page.getByRole("button", { name: "Session bot" });
  const fig = bot.locator(".bot-figure");
  await expect(fig).toHaveAttribute("data-kind", "custom:cat");
  const head = fig.locator(".bot-custom circle.head");
  await expect(head).toHaveCSS("fill", "rgb(251, 146, 60)");
  await head.hover();
  await page.waitForTimeout(200);
  expect(await page.evaluate(() => (window as unknown as { __pwned?: number }).__pwned)).toBeUndefined();
  expect(await fig.locator("script, foreignObject, img").count()).toBe(0);
  await expect(fig.locator(".bot-custom")).toHaveCSS("contain", "paint");
  // `contain: paint` cuts the huge circle at the pack's box (it would cover the app otherwise).
  const circle = (await fig.locator(".bot-custom circle.huge").boundingBox())!;
  expect(circle.width).toBeGreaterThan(1000);
});
