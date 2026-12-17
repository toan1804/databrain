import { expect, test } from "@playwright/test";
import { PROVIDER, backend, calls, openApp } from "./app";

test("Settings → MCP is for any agent that supports MCP, not one product", async ({ page }) => {
  await openApp(page, backend({ mcp_config: { mcpServers: { databrain: { command: "/Applications/DataBrain.app/Contents/MacOS/databrain-mcp", args: [] } } } }));
  await page.getByRole("button", { name: "Settings", exact: true }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog.getByRole("button", { name: "MCP / Kiro" })).toHaveCount(0);
  await dialog.getByRole("button", { name: "MCP", exact: true }).click();
  await expect(dialog.getByText(/any AI agent that supports the Model Context Protocol/)).toBeVisible();
  await expect(dialog.locator("pre")).toContainText('"mcpServers"');
  // Agents with another config format get the command to run.
  await expect(dialog.getByText("/Applications/DataBrain.app/Contents/MacOS/databrain-mcp", { exact: true })).toBeVisible();
  await page.screenshot({ path: "test-results/settings-mcp.png" });
});

test("Settings → AI providers: a Snowflake Cortex provider asks for the account and a programmatic access token", async ({ page }) => {
  await openApp(
    page,
    backend({
      ai_list_providers: [],
      ai_save_provider: { ...PROVIDER, id: "prov-sf", kind: "snowflake_cortex", name: "Snowflake Cortex" },
      ai_list_models: [{ id: "claude-sonnet-4-5" }, { id: "openai-gpt-4.1" }, { id: "llama3.1-70b" }],
    }),
  );
  await page.getByRole("button", { name: "Settings", exact: true }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("button", { name: "Snowflake Cortex" }).click();
  await expect(dialog.getByText(/SNOWFLAKE\.CORTEX_USER/)).toBeVisible();
  await dialog.getByLabel("Account (required)").fill("myorg-myaccount");
  await dialog.getByLabel("Programmatic access token").fill("pat-secret");
  await page.screenshot({ path: "test-results/settings-snowflake-provider.png" });
  await dialog.getByRole("button", { name: "Add provider", exact: true }).last().click();
  await expect.poll(async () => (await calls(page, "ai_save_provider")).length).toBe(1);
  const [{ args }] = (await calls(page, "ai_save_provider")) as { args: { record: { kind: string; config: { base_url: string } }; api_key: string } }[];
  expect(args.record.kind).toBe("snowflake_cortex");
  expect(args.record.config.base_url).toBe("myorg-myaccount");
  expect(args.api_key).toBe("pat-secret");
});
