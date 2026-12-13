import { expect, test } from "@playwright/test";
import { backend, emit, openApp, SHOP } from "./app";

// A slow statement shows where it is while it runs: the phase it is in and
// its phases so far, before its trace comes with the result.

const SQL = "select count(*) from orders o join customers c on c.id = o.customer_id";

test("a running statement shows the phase it is in", async ({ page }) => {
  await openApp(
    page,
    backend({
      load_tabs: [{ id: "tab-1", title: "Query 1", sql: SQL, connection_id: SHOP.id }],
      run_query: {
        status: "started",
        job_id: "job-1",
        statements: [{ index: 0, sql: SQL, start: 0, end: SQL.length, classification: { kind: "read", missing_where: false, keyword: "SELECT" } }],
      },
    }),
  );
  await page.getByRole("button", { name: "Run all" }).click();
  const ev = (o: Record<string, unknown>) => emit(page, "job-event", { job_id: "job-1", tab_id: "tab-1", index: 0, ...o });
  await ev({ type: "statement_started", sql: SQL });
  await ev({ type: "phase_started", phase: "session", at_us: 0 });
  await ev({ type: "phase_started", phase: "session", step: "connect", at_us: 2_000 });
  const status = page.getByRole("status").filter({ hasText: "Getting a session" });
  await expect(status).toHaveText(/Getting a session: connecting and signing in · /);
  await ev({ type: "phase_started", phase: "submit", at_us: 900_000 });
  await ev({ type: "phase_started", phase: "server", at_us: 950_000 });
  await expect(page.getByRole("status").filter({ hasText: "Running on the server" })).toBeVisible();
  const trace = page.getByLabel("Trace so far");
  await expect(trace.getByLabel(/^Session: /)).toBeVisible();
  await expect(trace.getByLabel(/^On the server: /)).toBeVisible();
  // The time in the phase goes on.
  const shown = async () => (await page.getByRole("status").filter({ hasText: "Running on the server" }).textContent()) ?? "";
  const before = await shown();
  await expect.poll(shown, { timeout: 3000 }).not.toBe(before);
});
