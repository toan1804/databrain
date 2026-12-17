import { expect, test, type Page } from "@playwright/test";
import { answer, backend, calls, emit, openApp } from "./app";

const RUN = "run-1";
const SESSION = "sess-1";

async function ask(page: Page, question: string) {
  await answer(page, "ai_send", RUN);
  await page.getByRole("button", { name: "AI assistant" }).first().click();
  const box = page.getByRole("textbox", { name: "Message the assistant" });
  await box.fill(question);
  await page.getByRole("button", { name: "Send", exact: true }).click();
  await expect.poll(async () => (await calls(page, "ai_send")).length).toBe(1);
  await emit(page, "ai-event", { type: "started", session_id: SESSION, run_id: RUN });
}

test.describe("AI panel", () => {
  test("sends the question with the connection and streams the answer", async ({ page }) => {
    await openApp(page);
    await ask(page, "Which customers ordered most last month?");
    const sent = (await calls(page, "ai_send"))[0].args as Record<string, unknown>;
    expect(sent).toMatchObject({ connection_id: "conn-shop", provider_id: "prov-1", message: "Which customers ordered most last month?" });

    await expect(page.getByText("Which customers ordered most last month?").first()).toBeVisible();
    await emit(page, "ai-event", { type: "text_delta", session_id: SESSION, run_id: RUN, text: "The top customer is " });
    await emit(page, "ai-event", { type: "text_delta", session_id: SESSION, run_id: RUN, text: "**Binh**." });
    await expect(page.getByText(/The top customer is/).first()).toBeVisible();
    await emit(page, "ai-event", { type: "finished", session_id: SESSION, run_id: RUN, text: "The top customer is **Binh**." });
    await expect(page.locator("strong", { hasText: "Binh" }).first()).toBeVisible();
  });

  test("Stop says Stopping at once, and the panel is free again when the run ends", async ({ page }) => {
    await openApp(page);
    await answer(page, "ai_cancel", true);
    await ask(page, "Count the orders");
    const bar = page.getByRole("status").filter({ has: page.getByRole("button", { name: "Stop the assistant" }) });
    await bar.getByRole("button", { name: "Stop the assistant" }).click();
    await expect.poll(async () => (await calls(page, "ai_cancel")).map((c) => c.runId)).toEqual([RUN]);
    // Before the backend's last event: said, and Stop can't be pressed twice.
    await expect(bar).toContainText("Stopping…");
    await expect(bar.getByRole("button", { name: "Stop the assistant" })).toBeDisabled();
    await emit(page, "ai-event", { type: "failed", session_id: SESSION, run_id: RUN, error: { kind: "cancelled", message: "stopped" } });
    await expect(page.getByRole("button", { name: "Stop the assistant" })).toHaveCount(0);
  });

  test("a query the assistant wants to run waits for approval", async ({ page }) => {
    await openApp(page);
    await ask(page, "Count the orders");
    await emit(page, "ai-event", {
      type: "approval_request",
      request_id: "req-1",
      run_id: RUN,
      tool: "run_query",
      summary: "Count orders",
      detail: { sql: "select count(*) from orders", connection: "Shop" },
    });
    await expect(page.getByText("select count(*) from orders").first()).toBeVisible();
    await page.getByRole("button", { name: "Run", exact: true }).last().click();
    await expect.poll(async () => (await calls(page, "ai_respond")).map((c) => c.requestId)).toContain("req-1");
    const reply = (await calls(page, "ai_respond")).find((c) => c.requestId === "req-1")!;
    expect(reply.response).toMatchObject({ approved: true });
  });

  test("part of a connection error and of the assistant's answer about it can be selected", async ({ page }) => {
    await openApp(page, backend({ test_connection: { __error: { kind: "connection", message: "password authentication failed for user shop_app" } } }));
    await page.getByRole("button", { name: "New connection", exact: true }).click();
    const dialog = page.getByRole("dialog");
    await dialog.locator("#c-f-host").fill("db.example.com");
    await dialog.getByRole("tab", { name: "Authentication" }).click();
    await dialog.locator("#c-user").fill("shop_app");
    await dialog.getByRole("button", { name: "Test", exact: true }).click();
    const error = dialog.getByText("password authentication failed for user shop_app");
    await expect(error).toBeVisible();

    await answer(page, "ai_send", RUN);
    await dialog.getByRole("button", { name: "Ask AI", exact: true }).click();
    await expect.poll(async () => (await calls(page, "ai_send")).length).toBe(1);
    await emit(page, "ai-event", { type: "started", session_id: SESSION, run_id: RUN });
    const text = "Check the password saved for shop_app, then test again.";
    await emit(page, "ai-event", { type: "text_delta", session_id: SESSION, run_id: RUN, text });
    await emit(page, "ai-event", { type: "finished", session_id: SESSION, run_id: RUN, text });
    const reply = dialog.getByLabel("The assistant's answer").getByText(text);
    await expect(reply).toBeVisible();

    // Drag across the middle of each: only that part is selected (the body is
    // user-select: none, so without select-text nothing would be).
    for (const el of [error, reply]) {
      const box = (await el.boundingBox())!;
      const y = box.y + Math.min(box.height / 2, 8);
      await page.mouse.move(box.x + box.width * 0.25, y);
      await page.mouse.down();
      await page.mouse.move(box.x + box.width * 0.6, y, { steps: 5 });
      await page.mouse.up();
      const selected = await page.evaluate(() => window.getSelection()?.toString() ?? "");
      expect(selected.length).toBeGreaterThan(3);
      expect((await el.textContent())!).toContain(selected);
      expect(selected.length).toBeLessThan((await el.textContent())!.length);
    }
  });

  test("a failed turn shows the provider's error", async ({ page }) => {
    await openApp(page);
    await ask(page, "Hello");
    await emit(page, "ai-event", { type: "failed", session_id: SESSION, run_id: RUN, error: { kind: "provider", message: "rate limit reached for gpt-test" } });
    await expect(page.getByText(/rate limit reached for gpt-test/).first()).toBeVisible();
  });

  test("at its narrowest the header keeps every button whole, with one New chat", async ({ page }) => {
    await page.addInitScript(() => localStorage.setItem("db.aiw", "300"));
    await openApp(page);
    await ask(page, "Hello");
    const header = page.getByRole("tablist").filter({ has: page.getByRole("tab", { name: "Knowledge" }) });
    // The tabs are icons now; each button lies inside the header.
    await expect(header.getByText("Knowledge", { exact: true })).toBeHidden();
    const bar = (await header.boundingBox())!;
    for (const name of ["Assistant", "History", "Knowledge", "Conversation trace", "New chat", "AI settings", "Close assistant"]) {
      const b = (await header
        .getByRole(name.startsWith("Assistant") || name === "History" || name === "Knowledge" ? "tab" : "button", { name, exact: true })
        .boundingBox())!;
      expect(b.x, name).toBeGreaterThanOrEqual(bar.x);
      expect(b.x + b.width, name).toBeLessThanOrEqual(bar.x + bar.width + 0.5);
    }
    await expect(page.getByRole("button", { name: "New chat" })).toHaveCount(1);
  });

  test("the message box shows focus with its frame only", async ({ page }) => {
    await openApp(page);
    await page.getByRole("button", { name: "AI assistant" }).first().click();
    const box = page.getByRole("textbox", { name: "Message the assistant" });
    await box.click();
    await expect(box).toBeFocused();
    expect(await box.evaluate((el) => getComputedStyle(el).outlineStyle)).toBe("none");
    // A button reached by keyboard still gets the focus ring.
    await page.keyboard.press("Tab");
    const ring = await page.evaluate(() =>
      document.activeElement && document.activeElement !== document.body ? getComputedStyle(document.activeElement).outlineStyle : "none",
    );
    expect(ring).toBe("solid");
  });
});

test.describe("AI panel width", () => {
  test("a saved width too wide for the window leaves the editor its room, and comes back in a wider window", async ({ page }) => {
    await page.setViewportSize({ width: 1100, height: 800 });
    await page.addInitScript(() => localStorage.setItem("db.aiw", "1000"));
    await openApp(page);
    await page.getByRole("button", { name: "AI assistant" }).first().click();
    const editor = async () => {
      const left = (await page.getByRole("separator", { name: "Resize sidebar" }).boundingBox())!;
      const right = (await page.getByRole("separator", { name: "Resize assistant" }).boundingBox())!;
      return { editor: right.x - left.x, ai: page.viewportSize()!.width - right.x };
    };
    // 1100 - 300 (sidebar) - 360 (editor) = 440 for the panel.
    await expect.poll(async () => Math.round((await editor()).editor)).toBeGreaterThanOrEqual(360);
    expect(Math.round((await editor()).ai)).toBe(440);
    // The saved width is kept.
    expect(await page.evaluate(() => localStorage.getItem("db.aiw"))).toBe("1000");

    await page.setViewportSize({ width: 1800, height: 800 });
    await expect.poll(async () => Math.round((await editor()).ai)).toBe(1000);
  });

  test("beside a narrowed panel the dividers move both ways, and a click saves nothing", async ({ page }) => {
    await page.setViewportSize({ width: 1200, height: 800 });
    await page.addInitScript(() => localStorage.setItem("db.aiw", "1000"));
    await openApp(page);
    await page.getByRole("button", { name: "AI assistant" }).first().click();
    const sidebar = page.getByRole("separator", { name: "Resize sidebar" });
    const assistant = page.getByRole("separator", { name: "Resize assistant" });
    const x = async (s: typeof sidebar) => Math.round((await s.boundingBox())!.x);
    const drag = async (s: typeof sidebar, dx: number) => {
      const b = (await s.boundingBox())!;
      await page.mouse.move(b.x, b.y + b.height / 2);
      await page.mouse.down();
      await page.mouse.move(b.x + dx, b.y + b.height / 2, { steps: 5 });
      await page.mouse.up();
    };
    // 1200 - 300 - 360: the panel shows 540 of its saved 1000.
    await expect.poll(() => x(assistant)).toBe(1200 - 540);

    // A click on either divider keeps the saved widths.
    for (const s of [sidebar, assistant]) {
      const b = (await s.boundingBox())!;
      await page.mouse.click(b.x, b.y + b.height / 2);
    }
    expect(await page.evaluate(() => [localStorage.getItem("db.aiw"), localStorage.getItem("db.sidebar")])).toEqual(["1000", null]);

    // The sidebar narrower: the panel gets the room; wider again: it gives it back.
    await drag(sidebar, -80);
    await expect.poll(() => x(sidebar)).toBe(220);
    expect(await x(assistant)).toBe(1200 - 620);
    await drag(sidebar, 160);
    await expect.poll(() => x(sidebar)).toBe(380);
    expect(await x(assistant)).toBe(1200 - 460);
    // The editor kept its 360 px throughout.
    expect((await x(assistant)) - (await x(sidebar))).toBe(360);

    // The panel's divider: narrower, then wider up to what fits.
    await drag(assistant, 100);
    await expect.poll(() => x(assistant)).toBe(1200 - 360);
    await drag(assistant, -400);
    await expect.poll(() => x(assistant)).toBe(380 + 360);
  });
});
