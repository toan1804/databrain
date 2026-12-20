import { readFileSync } from "node:fs";
import { inflateSync } from "node:zlib";
import { expect, test, type Page } from "@playwright/test";
import { answer, backend, calls, emit, openApp } from "./app";
import type { SessionBrief } from "../src/lib/bindings/SessionBrief";

const BRIEF: SessionBrief = {
  connection_name: "Shop",
  kind: "postgres",
  editor: [{ name: "public.orders", known: true, missing: false, kind: "table", comment: "One row per order", row_estimate: 3000, notes: 1, written: false, last_used: null }],
  recent: [{ name: "public.customers", known: true, missing: false, kind: "table", comment: null, row_estimate: 250, notes: 0, written: false, last_used: Date.now() - 600_000 }],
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
  await expect(card).toContainText("Your last run on Shop failed 2m ago.");
  // One action, the error under it; the rest folded.
  await expect(card.getByRole("button", { name: /Why did my last run fail/ })).toContainText('column "totl" does not exist');
  await expect(card).not.toContainText("12 queries");
  await page.waitForTimeout(250);
  await page.screenshot({ path: "test-results/session-bot.png" });
  await card.getByRole("button", { name: /More/ }).click();
  await expect(card).toContainText("~3,000 rows · 1 note · One row per order");
  await expect(card).toContainText("12 queries");
  await page.screenshot({ path: "test-results/session-bot-more.png" });
  await card.getByRole("button", { name: /Less/ }).click();
  await expect(page.getByTestId("bot-burst")).toHaveCount(0);

  await answer(page, "ai_send", "run-1");
  await card.getByRole("button", { name: /Why did my last run fail/ }).click();
  await expect(card).toHaveCount(0);
  await expect.poll(async () => (await calls(page, "ai_send")).length).toBe(1);
  const sent = (await calls(page, "ai_send"))[0].args as { message: string; connection_id: string };
  expect(sent.message).toContain('column "totl" does not exist');
  expect(sent.connection_id).toBe("conn-shop");
});

test("the session bot tells which scheduled jobs failed while the app was closed, and keeps a red dot until dismissed", async ({ page }) => {
  const at = new Date(Date.now() - 86_400_000);
  at.setHours(6, 0, 0, 0);
  const t = at.getTime();
  const step = { id: "n1", name: "load_orders", kind: "query", connection_id: "conn-shop", sql: "select 1", x: 80, y: 80, load_mode: "insert" };
  const daily = { enabled: true, mode: "daily", minutes: 60, at: "06:00", weekdays: [] };
  const jobs = [
    { id: "job-a", name: "job_a", nodes: [step], edges: [], schedule: daily, created_at: 1, updated_at: 1 },
    { id: "job-b", name: "daily_sales", nodes: [step], edges: [], schedule: daily, created_at: 1, updated_at: 1 },
    // Run by hand only: never a dot.
    { id: "job-c", name: "manual_job", nodes: [step], edges: [], schedule: { ...daily, enabled: false }, created_at: 1, updated_at: 1 },
  ];
  const failed = (id: number, job_id: string, start: number) => ({
    id,
    job_id,
    trigger: "schedule",
    started_at: start,
    finished_at: start + 5_000,
    status: "error",
    error: 'relation "orders" does not exist',
    nodes: [{ node_id: "n1", name: "load_orders", status: "error", finished_at: start + 5_000, duration_ms: 5_000, error: 'relation "orders" does not exist' }],
  });
  await page.addInitScript((seen) => localStorage.setItem("db.bot.seenAt", String(seen)), t - 3_600_000);
  await openApp(
    page,
    backend({
      load_tabs: [{ id: "tab-1", title: "Query 1", sql: "select * from orders", connection_id: "conn-shop" }],
      get_settings: { active_tab: "tab-1", update_check: false, session_bot: true },
      session_brief: { ...BRIEF, last_failure: null },
      __jobs: jobs,
      job_runs: [failed(3, "job-a", t), failed(2, "job-a", t - 86_400_000)],
    }),
  );
  const bubble = page.getByTestId("bot-notice");
  await expect(bubble).toContainText("While you were away");
  await expect(bubble).toContainText("2 jobs failed");
  await expect(bubble).not.toContainText("manual_job");
  await expect(page.getByTestId("bot-need")).toBeVisible();
  await page.waitForTimeout(300);
  await page.screenshot({ path: "test-results/session-bot-away.png" });

  await bubble.getByRole("button", { name: /Show all/ }).click();
  const card = page.getByRole("dialog", { name: "Session bot" });
  const need = card.getByRole("region", { name: "Jobs that need you" });
  await expect(need).toContainText("job_a: 2 days not loaded");
  await expect(need).toContainText("daily_sales: 2 days not loaded");
  await page.waitForTimeout(300);
  await page.screenshot({ path: "test-results/session-bot-jobs.png" });
  await need.getByRole("button", { name: "Dismiss job_a" }).click();
  await need.getByRole("button", { name: "Dismiss daily_sales" }).click();
  await expect(need).toHaveCount(0);
  await expect(page.getByTestId("bot-need")).toHaveCount(0);
});

/** The bot as `character`, coming home the classic way (or `look.way`), without tricks unless asked. */
async function openWithBot(page: Page, character: string, look: { way?: string; tricks?: boolean } = {}) {
  await openApp(
    page,
    backend({
      load_tabs: [{ id: "tab-1", title: "Query 1", sql: "select * from orders", connection_id: "conn-shop" }],
      get_settings: {
        active_tab: "tab-1",
        update_check: false,
        session_bot: true,
        session_bot_look: { character, effect: "sparkles", tips: true, way: "classic", tricks: false, ...look },
      },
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
  await expect(page.getByRole("dialog", { name: "Session bot" })).toContainText("orders has 1 note in the knowledge index.");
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

test("the session bot can come home as a paper plane, chosen in its settings", async ({ page }) => {
  const { bot, dock, home } = await openWithBot(page, "brainy", { way: "plane" });
  await dragBy(page, home, -400, -280);
  await page.mouse.up();
  await expect(dock).toHaveAttribute("data-way", "plane");
  await expect(dock).toHaveAttribute("data-move", "glide");
  await expect(bot.locator(".bot-plane")).toBeVisible();
  await page.waitForTimeout(400);
  await page.screenshot({ path: "test-results/session-bot-plane.png" });
  await expect(dock).not.toHaveAttribute("data-move", /./, { timeout: 6000 });
  await expect(bot.locator(".bot-plane")).toHaveCount(0);
  const back = (await bot.boundingBox())!;
  expect(Math.abs(back.x - home.x)).toBeLessThan(1);
  expect(Math.abs(back.y - home.y)).toBeLessThan(1);
});

test("the session bot tells in a bubble when a job run ends while the user works in a query tab", async ({ page }) => {
  const step = { id: "n1", name: "load_orders", kind: "query", connection_id: "conn-shop", sql: "select * from orders", x: 80, y: 80, load_mode: "insert" };
  const job = { id: "job-orders", name: "Nightly sales", nodes: [step], edges: [], schedule: { enabled: false, mode: "interval", minutes: 60, at: "08:00", weekdays: [] }, created_at: 1, updated_at: 1 };
  await openApp(
    page,
    backend({
      __jobs: [job],
      load_tabs: [{ id: "tab-1", title: "Query 1", sql: "select * from orders", connection_id: "conn-shop" }],
      get_settings: { active_tab: "tab-1", update_check: false, session_bot: true, session_bot_look: { character: "brainy", effect: "none", tips: false, way: "classic", tricks: true } },
      session_brief: { ...BRIEF, last_failure: null },
    }),
  );
  const bot = page.getByRole("button", { name: "Session bot" });
  await expect(bot).toBeVisible();
  const started = Date.now() - 95_000;
  const run = (id: number, status: string, node: Record<string, unknown>, error: string | null = null) => ({
    id,
    job_id: job.id,
    trigger: "schedule",
    started_at: started,
    finished_at: status === "running" ? null : started + 92_000,
    status,
    nodes: [{ node_id: "n1", name: "load_orders", finished_at: 0, duration_ms: 0, ...node }],
    error,
  });
  const bubble = page.getByTestId("bot-notice");
  await emit(page, "job-run", { job_id: job.id, run: run(7, "running", { status: "running" }) });
  await expect(bubble).toHaveCount(0);
  await emit(page, "job-run", { job_id: job.id, run: run(7, "success", { status: "success", rows: 42_000 }) });
  await expect(bubble).toHaveAttribute("data-tone", "success");
  await expect(bubble).toContainText('Job "Nightly sales" finished');
  await expect(bubble).toContainText("1m 32s");
  await expect(bot.locator(".bot-figure")).toHaveAttribute("data-act", "dance");
  await page.waitForTimeout(500);
  await page.screenshot({ path: "test-results/session-bot-notice.png" });
  await bubble.getByRole("button", { name: "Dismiss" }).click();
  await expect(bubble).toHaveCount(0);

  await emit(page, "job-run", { job_id: job.id, run: run(8, "running", { status: "running" }) });
  await emit(page, "job-run", { job_id: job.id, run: run(8, "error", { status: "error", error: 'relation "orders" does not exist' }, 'relation "orders" does not exist') });
  await expect(bubble).toHaveAttribute("data-tone", "error");
  await expect(bubble).toContainText('Job "Nightly sales" failed');
  await expect(bot.locator(".bot-figure")).toHaveAttribute("data-act", "boom");
  await page.waitForTimeout(500);
  await page.screenshot({ path: "test-results/session-bot-notice-failed.png" });
  // Open goes to the run in its job's tab (the bot isn't shown there).
  await bubble.getByRole("button", { name: /Open/ }).click();
  await expect(page.getByRole("tab", { name: /Nightly sales/ })).toHaveAttribute("aria-selected", "true");
  await expect(bot).toHaveCount(0);
});

test("the grappling hook catches the editor area's top edge, inside the area, from far along the floor", async ({ page }) => {
  const { bot, dock, home } = await openWithBot(page, "brainy", { way: "hook" });
  const area = (await dock.evaluate((d) => d.parentElement!.getBoundingClientRect().toJSON())) as DOMRect;
  // As far across as the area is high, or nearly: the pendulum's own anchor would be far above the window.
  const across = Math.min(area.height - 110, home.x - area.left - 40);
  expect(across).toBeGreaterThan(200);
  await dragBy(page, home, -across, 0);
  await page.mouse.up();
  await expect(dock).toHaveAttribute("data-way", "hook");
  await expect(dock).toHaveAttribute("data-move", "swing");
  const claw = (await bot.page().locator(".bot-claw").boundingBox())!;
  expect(claw.y).toBeGreaterThanOrEqual(area.top);
  expect(claw.y).toBeLessThan(area.top + 40);
  await page.screenshot({ path: "test-results/session-bot-hook.png" });
  await expect(dock).not.toHaveAttribute("data-move", /./, { timeout: 6000 });
});

test("thrown hard, the session bot goes splat against the edge, then comes home", async ({ page }) => {
  const { bot, dock, home } = await openWithBot(page, "mochi", { tricks: true });
  await page.mouse.move(home.x + home.width / 2, home.y + home.height / 2);
  await page.mouse.down();
  // A flick: let go while still moving fast.
  await page.mouse.move(home.x + home.width / 2 - 300, home.y + home.height / 2 - 40, { steps: 5 });
  await page.mouse.up();
  await expect(dock).toHaveAttribute("data-move", "splat");
  await expect(dock).toHaveAttribute("data-wall", "left");
  await page.screenshot({ path: "test-results/session-bot-splat.png" });
  const flat = (await bot.boundingBox())!;
  const area = (await dock.evaluate((d) => d.parentElement!.getBoundingClientRect().left))!;
  expect(flat.x - area).toBeLessThan(20); // against the left edge of the editor area
  await expect(dock).not.toHaveAttribute("data-move", /./, { timeout: 8000 });
  const back = (await bot.boundingBox())!;
  expect(Math.abs(back.x - home.x)).toBeLessThan(1);
});

/** The colors of a screenshot (an 8-bit RGB or RGBA PNG, as Playwright takes them): [r, g, b] per pixel. */
function pixels(png: Buffer): [number, number, number][] {
  let at = 8;
  let width = 0;
  let channels = 4;
  const data: Buffer[] = [];
  while (at < png.length) {
    const len = png.readUInt32BE(at);
    const type = png.toString("ascii", at + 4, at + 8);
    const body = png.subarray(at + 8, at + 8 + len);
    if (type === "IHDR") {
      width = body.readUInt32BE(0);
      // 8-bit RGB or RGBA, not interlaced: what this reads (fail loudly on anything else).
      expect([body[8], body[12]]).toEqual([8, 0]);
      expect([2, 6]).toContain(body[9]);
      channels = body[9] === 6 ? 4 : 3;
    } else if (type === "IDAT") data.push(body);
    at += 12 + len;
  }
  const raw = inflateSync(Buffer.concat(data));
  const stride = width * channels;
  const out: [number, number, number][] = [];
  let prev = Buffer.alloc(stride);
  for (let y = 0; y * (stride + 1) < raw.length; y++) {
    const filter = raw[y * (stride + 1)];
    const line = Buffer.from(raw.subarray(y * (stride + 1) + 1, (y + 1) * (stride + 1)));
    for (let i = 0; i < stride; i++) {
      const left = i >= channels ? line[i - channels] : 0;
      const up = prev[i];
      const upLeft = i >= channels ? prev[i - channels] : 0;
      const p = left + up - upLeft;
      const paeth = Math.abs(p - left) <= Math.abs(p - up) && Math.abs(p - left) <= Math.abs(p - upLeft) ? left : Math.abs(p - up) <= Math.abs(p - upLeft) ? up : upLeft;
      line[i] = (line[i] + [0, left, up, (left + up) >> 1, paeth][filter]) & 255;
    }
    for (let x = 0; x < width; x++) out.push([line[x * channels], line[x * channels + 1], line[x * channels + 2]]);
    prev = line;
  }
  return out;
}

test("toasts keep to the left of the session bot, and go back to the corner when it is off", async ({ page }) => {
  const { bot, home } = await openWithBot(page, "brainy");
  // The app's own store (the dev server hands out the same module).
  const toast = (message: string) =>
    page.evaluate(async (m) => {
      const store = "/src/store.ts";
      const { useStore } = await import(/* @vite-ignore */ store);
      useStore.getState().toast(m, "success");
    }, message);
  await toast("Exported 3 rows to orders.csv");
  const shown = page.getByRole("status").filter({ hasText: "Exported 3 rows" });
  await expect(shown).toBeVisible();
  await page.waitForTimeout(300); // its slide to the left
  const box = (await shown.boundingBox())!;
  expect(box.x + box.width).toBeLessThanOrEqual(home.x);
  // The bot still takes its clicks.
  await bot.click();
  await expect(page.getByRole("dialog", { name: "Session bot" })).toBeVisible();
  await page.screenshot({ path: "test-results/bot-toast.png" });
  await page.getByRole("dialog", { name: "Session bot" }).getByRole("button", { name: /More/ }).click();
  await page.getByRole("dialog", { name: "Session bot" }).getByRole("button", { name: "Hide the bot" }).click();
  await expect(bot).toHaveCount(0);
  await page.waitForTimeout(300);
  const after = (await page.getByRole("status").filter({ hasText: "The session bot is off" }).boundingBox())!;
  expect(page.viewportSize()!.width - (after.x + after.width)).toBeLessThanOrEqual(17);
});

test("a bot pack from the settings is drawn checked: no script runs, it paints and takes clicks only in its box", async ({ page }) => {
  const pack = {
    format: "databrain-bot",
    version: 1,
    id: "cat",
    name: "Whiskers",
    svg: `<svg viewBox="0 0 100 100" onload="window.__pwned = 1"><script>window.__pwned = 2</script><circle class="head" cx="50" cy="50" r="30" onmouseover="window.__pwned = 3"/><foreignObject width="100" height="100"><img src="x" onerror="window.__pwned = 4"></foreignObject><circle class="huge" cx="50" cy="50" r="5000"/><rect mask="image-set('https://evil.example/x' 1x)" width="1" height="1"/></svg>`,
    // Each of these covered the window or took its clicks before the selectors were kept inside the drawing.
    css: `.head { fill: rgb(251, 146, 60) } .huge { fill: rgb(0, 200, 0) } .x { position: fixed } :scope[data-act="grumpy"] .head { fill: rgb(37, 99, 235) }
      :scope { filter: drop-shadow(0 0 3000px rgb(0, 200, 0)) } .bot-rig { scale: 60 } .bot-custom { display: contents }
      *:not(:scope) { visibility: hidden } .a[x="["], body * { opacity: .1 }
      :is(url([)), body * { opacity: .1 } :where(url(()), .bot-rig { scale: 60 } .a:not(url([)), .bot-custom { display: contents }`,
    moves: { down: "chute", floor: "run" },
  };
  const outside: string[] = [];
  page.on("request", (r) => !/^(http:\/\/localhost|data:|blob:)/.test(r.url()) && outside.push(r.url()));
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
  await head.hover({ force: true });
  await page.waitForTimeout(200);
  expect(await page.evaluate(() => (window as unknown as { __pwned?: number }).__pwned)).toBeUndefined();
  expect(await fig.locator("script, foreignObject, img").count()).toBe(0);

  // The huge green circle is painted inside the pack's box only.
  const box = (await fig.locator(".bot-custom").boundingBox())!;
  const inBox = pixels(await page.screenshot({ clip: { x: box.x + box.width / 2 - 2, y: box.y + 4, width: 4, height: 4 } }));
  expect(inBox.some(([r, g, b]) => g > 150 && r < 80 && b < 80)).toBe(true);
  const far = pixels(await page.screenshot({ clip: { x: 20, y: 200, width: 8, height: 8 } }));
  expect(far.some(([r, g, b]) => g > 150 && r < 80 && b < 80)).toBe(false);
  // The app is still there and takes its own clicks.
  await expect(page.getByRole("button", { name: "Run", exact: true })).toBeVisible();
  await expect(page.getByRole("button", { name: "Run", exact: true })).toHaveCSS("opacity", "1");
  expect(await page.evaluate(() => document.elementFromPoint(20, 200)?.closest("[data-testid=bot-dock]") ?? null)).toBeNull();
  // Nothing was fetched from outside.
  expect(outside).toEqual([]);
  // Its own CSS for an act: clicked too often, the cat turns blue.
  for (let i = 0; i < 5; i++) await bot.click();
  await expect(fig).toHaveAttribute("data-act", "grumpy");
  await expect(head).toHaveCSS("fill", "rgb(37, 99, 235)");
});

test("Settings → Editor imports a bot file, previews it and makes it the session bot", async ({ page }) => {
  const text = readFileSync(new URL("../../docs/examples/whiskers.databrain-bot.json", import.meta.url), "utf8");
  await openApp(
    page,
    backend({
      load_tabs: [{ id: "tab-1", title: "Query 1", sql: "select * from orders", connection_id: "conn-shop" }],
      get_settings: { active_tab: "tab-1", update_check: false, session_bot: true, session_bot_look: { character: "brainy", effect: "none", tips: false } },
      session_brief: { ...BRIEF, last_failure: null },
      "plugin:dialog|open": "/Users/me/whiskers.databrain-bot.json",
      read_sql_file: { path: "/Users/me/whiskers.databrain-bot.json", text, mtime_ms: 0 },
    }),
  );
  await page.getByRole("button", { name: "Settings" }).first().click();
  await page.getByRole("button", { name: /^Editor$/ }).or(page.getByRole("tab", { name: /Editor/ })).first().click();
  await page.getByRole("button", { name: /Import a bot/ }).click();
  const add = page.getByRole("dialog", { name: "Add Whiskers" });
  await expect(add).toContainText("An orange cat");
  await add.getByRole("group", { name: "Way home" }).getByRole("button", { name: "Parachute" }).click();
  await expect(add.getByTestId("bot-preview")).toHaveAttribute("data-move", "chute");
  await page.waitForTimeout(300);
  await add.screenshot({ path: "test-results/bot-pack-import.png" });
  await add.getByRole("button", { name: "Add bot" }).click();
  await expect(page.getByRole("list", { name: "Your bots" })).toContainText("Whiskers");
  await expect(page.getByRole("radio", { name: "Whiskers" })).toHaveAttribute("aria-checked", "true");
  expect(await calls(page, "set_setting")).toContainEqual({ key: "session_bot_packs", value: [expect.objectContaining({ id: "whiskers" })] });
  await page.keyboard.press("Escape");
  await expect(page.getByRole("button", { name: "Session bot" }).locator(".bot-figure")).toHaveAttribute("data-kind", "custom:whiskers");
  await page.waitForTimeout(400);
  await page.screenshot({ path: "test-results/bot-pack-corner.png" });
});

test("a bot pack that rolls turns its whole drawing on the way home", async ({ page }) => {
  const pack = { ...JSON.parse(readFileSync(new URL("../../docs/examples/whiskers.databrain-bot.json", import.meta.url), "utf8")), moves: { down: "chute", floor: "roll" } };
  await openApp(
    page,
    backend({
      load_tabs: [{ id: "tab-1", title: "Query 1", sql: "select * from orders", connection_id: "conn-shop" }],
      get_settings: { active_tab: "tab-1", update_check: false, session_bot: true, session_bot_look: { character: "custom:whiskers", effect: "none", tips: false, way: "classic", tricks: false }, session_bot_packs: [pack] },
      session_brief: { ...BRIEF, last_failure: null },
    }),
  );
  const { bot, dock, home } = { bot: page.getByRole("button", { name: "Session bot" }), dock: page.getByTestId("bot-dock"), home: (await page.getByRole("button", { name: "Session bot" }).boundingBox())! };
  await expect(bot.locator(".bot-figure")).toHaveAttribute("data-kind", "custom:whiskers");
  await dragBy(page, home, -240, 0);
  await page.mouse.up();
  await expect(dock).toHaveAttribute("data-move", "roll");
  await page.waitForTimeout(200);
  const turned = await bot.locator(".bot-custom > svg").evaluate((el) => getComputedStyle(el).rotate);
  expect(turned).not.toBe("none");
  expect(turned).not.toBe("0deg");
  await expect(dock).not.toHaveAttribute("data-move", /./, { timeout: 5000 });
});

test("Make one with AI: the provider draws a bot from a description, changes it as asked, and it is shown before it is added", async ({ page }) => {
  const text = readFileSync(new URL("../../docs/examples/whiskers.databrain-bot.json", import.meta.url), "utf8");
  await openApp(
    page,
    backend({
      load_tabs: [{ id: "tab-1", title: "Query 1", sql: "select * from orders", connection_id: "conn-shop" }],
      get_settings: { active_tab: "tab-1", update_check: false, session_bot: true, session_bot_look: { character: "brainy", effect: "none", tips: false } },
      session_brief: { ...BRIEF, last_failure: null },
      ai_make_bot: text,
    }),
  );
  await page.getByRole("button", { name: "Settings" }).first().click();
  await page.getByRole("button", { name: /^Editor$/ }).or(page.getByRole("tab", { name: /Editor/ })).first().click();
  await page.getByRole("button", { name: /Make one with AI/ }).click();
  const maker = page.getByRole("dialog", { name: "Make a bot with AI" });
  await maker.getByRole("textbox", { name: "Describe your bot" }).fill("an orange cat that wags its tail");
  await maker.getByRole("button", { name: /Make it/ }).click();
  await expect(maker.getByTestId("bot-preview")).toBeVisible();
  const sent = (await calls(page, "ai_make_bot"))[0] as { request: { description: string; provider_id: string } };
  expect(sent.request.description).toBe("an orange cat that wags its tail");
  expect(sent.request.provider_id).toBeTruthy();
  await page.waitForTimeout(300);
  await maker.screenshot({ path: "test-results/bot-maker.png" });

  // Not quite it: ask for a change. The bot shown goes along with what to change.
  const scarf = JSON.parse(text);
  scarf.name = "Whiskers in a scarf";
  scarf.svg = scarf.svg.replace(
    '<circle cx="50" cy="48" r="24" fill="url(#fur)"/>',
    '<path d="M32 66q18 10 36 0l2 6q-20 10-40 0z" fill="#2563eb"/><path d="M60 70l6 14-7 1-4-13z" fill="#1d4ed8"/><circle cx="50" cy="48" r="24" fill="url(#fur)"/>',
  );
  await answer(page, "ai_make_bot", JSON.stringify(scarf));
  await maker.getByRole("textbox", { name: "What should change?" }).fill("give it a blue scarf");
  await maker.getByRole("button", { name: /Change it/ }).click();
  await expect(maker.getByRole("button", { name: "Version 2 · Whiskers in a scarf" })).toHaveAttribute("aria-pressed", "true");
  const change = (await calls(page, "ai_make_bot"))[1] as { request: { description: string; base: string; earlier: string[] } };
  expect(change.request.description).toBe("give it a blue scarf");
  expect(change.request.earlier).toEqual(["an orange cat that wags its tail"]);
  expect(JSON.parse(change.request.base).name).toBe("Whiskers");
  await expect(maker.getByTestId("bot-preview").locator('path[fill="#2563eb"]').first()).toBeAttached();
  await page.waitForTimeout(300);
  await maker.screenshot({ path: "test-results/bot-maker-chat.png" });
  await maker.getByRole("button", { name: "Add bot" }).click();
  await expect(page.getByRole("radio", { name: "Whiskers in a scarf" })).toHaveAttribute("aria-checked", "true");

  // Improve it later from the list: Save changes replaces it.
  scarf.name = "Whiskers with a hat";
  await answer(page, "ai_make_bot", JSON.stringify(scarf));
  await page.getByRole("button", { name: "Improve Whiskers in a scarf with AI" }).click();
  const improve = page.getByRole("dialog", { name: "Improve Whiskers in a scarf with AI" });
  await improve.getByRole("textbox", { name: "What should change?" }).fill("add a hat");
  await improve.getByRole("button", { name: /Change it/ }).click();
  await improve.getByRole("button", { name: "Save changes" }).click();
  await expect(page.getByRole("radio", { name: "Whiskers with a hat" })).toHaveAttribute("aria-checked", "true");
  await expect(page.getByRole("list", { name: "Your bots" }).getByRole("listitem")).toHaveCount(1);
});

test("New bot: write the drawing and animations next to a live preview, then add it", async ({ page }) => {
  await openApp(
    page,
    backend({
      load_tabs: [{ id: "tab-1", title: "Query 1", sql: "select * from orders", connection_id: "conn-shop" }],
      get_settings: { active_tab: "tab-1", update_check: false, session_bot: true, session_bot_look: { character: "brainy", effect: "none", tips: false } },
      session_brief: { ...BRIEF, last_failure: null },
    }),
  );
  await page.getByRole("button", { name: "Settings" }).first().click();
  await page.getByRole("button", { name: /^Editor$/ }).or(page.getByRole("tab", { name: /Editor/ })).first().click();
  await page.getByRole("button", { name: /New bot/ }).click();
  const editor = page.getByRole("dialog", { name: "New bot" });
  await editor.getByRole("tab", { name: "Animations (CSS)" }).click();
  const css = editor.getByRole("textbox", { name: "Animations (CSS)" });
  await css.fill((await css.inputValue()).replace("animation: sway 2s", "animation: sway .6s") + "\n.antenna { fill: rgb(244, 63, 94); }");
  const antenna = editor.getByTestId("bot-preview").locator("circle.antenna");
  await expect(antenna).toHaveCSS("fill", "rgb(244, 63, 94)");
  await editor.getByRole("group", { name: "Mood" }).getByRole("button", { name: "Thinking" }).click();
  await page.waitForTimeout(300);
  await editor.screenshot({ path: "test-results/bot-editor.png" });
  await editor.getByRole("tab", { name: "Details" }).click();
  await editor.getByLabel("Name").fill("Zip");
  await editor.getByRole("button", { name: "Add bot" }).click();
  await expect(page.getByRole("list", { name: "Your bots" })).toContainText("Zip");
  // Settings is still open, with the new bot picked.
  await expect(page.getByRole("radio", { name: "Zip" })).toHaveAttribute("aria-checked", "true");
});

test("New bot: change its colours and animations in Simple, without code", async ({ page }) => {
  await openApp(
    page,
    backend({
      load_tabs: [{ id: "tab-1", title: "Query 1", sql: "select * from orders", connection_id: "conn-shop" }],
      get_settings: { active_tab: "tab-1", update_check: false, session_bot: true, session_bot_look: { character: "brainy", effect: "none", tips: false } },
      session_brief: { ...BRIEF, last_failure: null },
    }),
  );
  await page.getByRole("button", { name: "Settings" }).first().click();
  await page.getByRole("button", { name: /^Editor$/ }).or(page.getByRole("tab", { name: /Editor/ })).first().click();
  await page.getByRole("button", { name: /New bot/ }).click();
  const editor = page.getByRole("dialog", { name: "New bot" });
  const simple = editor.getByRole("tabpanel", { name: "Simple" });
  const preview = editor.getByTestId("bot-preview");
  // The antenna's ball is the only yellow: a real colour picker's value goes into the drawing.
  await simple.getByLabel("Colour of antenna", { exact: true }).fill("#f43f5e");
  await expect(preview.locator("circle.antenna")).toHaveAttribute("fill", "#f43f5e");
  // The body's middle colour is the gradient's second stop.
  await simple.getByLabel("Colour of skin gradient stop 2", { exact: true }).fill("#22c55e");
  await expect(preview.locator('stop[stop-color="#22c55e"]')).toHaveCount(1);
  // Off holds the antenna still; the CSS says paused.
  await simple.getByRole("checkbox", { name: "Play sway" }).uncheck();
  await expect(preview.locator("path.antenna")).toHaveCSS("animation-play-state", "paused");
  await expect(simple.getByRole("list", { name: "Mood parts" }).getByLabel("Happy eyes: in the drawing")).toBeVisible();
  await page.waitForTimeout(300);
  await editor.screenshot({ path: "test-results/bot-editor-simple.png" });
  await editor.getByRole("tab", { name: "Animations (CSS)" }).click();
  await expect(editor.getByRole("textbox", { name: "Animations (CSS)" })).toHaveValue(/animation: sway 2s ease-in-out infinite paused/);
  await editor.getByRole("button", { name: "Add bot" }).click();
  await expect(page.getByRole("radio", { name: "My bot" })).toHaveAttribute("aria-checked", "true");
});

test("Build one: a bot from parts, shown in every mood as it is built, added without code", async ({ page }) => {
  await openApp(
    page,
    backend({
      load_tabs: [{ id: "tab-1", title: "Query 1", sql: "select * from orders", connection_id: "conn-shop" }],
      get_settings: { active_tab: "tab-1", update_check: false, session_bot: true, session_bot_look: { character: "brainy", effect: "none", tips: false } },
      session_brief: { ...BRIEF, last_failure: null },
    }),
  );
  await page.getByRole("button", { name: "Settings" }).first().click();
  await page.getByRole("button", { name: /^Editor$/ }).or(page.getByRole("tab", { name: /Editor/ })).first().click();
  await page.getByRole("button", { name: /Build one/ }).click();
  const builder = page.getByRole("dialog", { name: "Build a bot" });
  const choose = (group: string, option: string) => builder.getByRole("radiogroup", { name: group }).getByRole("radio", { name: option }).click();
  await choose("Body", "Egg");
  await choose("Extra", "Cat ears");
  await choose("Colour sets", "Peach");
  await choose("Animation", "Wiggle");
  await builder.getByLabel("Name").fill("Peachy");
  const preview = builder.getByTestId("bot-preview");
  await expect(preview.locator("ellipse.body")).toBeAttached();
  await expect(preview.locator(".whole")).toHaveCSS("animation-duration", "2.4s");
  // Every mood works: the failed run shows the worried mouth.
  await builder.getByRole("group", { name: "Mood" }).getByRole("button", { name: "Run failed" }).click();
  await expect(preview.locator("path.m-worry")).toHaveCSS("opacity", "1");
  await builder.getByRole("group", { name: "Mood" }).getByRole("button", { name: "Idle" }).click();
  await page.waitForTimeout(300);
  await builder.screenshot({ path: "test-results/bot-builder.png" });
  await builder.getByRole("button", { name: "Add bot" }).click();
  await expect(page.getByRole("radio", { name: "Peachy" })).toHaveAttribute("aria-checked", "true");
});
