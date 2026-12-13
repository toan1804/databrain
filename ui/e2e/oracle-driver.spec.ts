import { expect, test } from "@playwright/test";
import { readFileSync } from "node:fs";
import { CONNECTORS, backend, openApp } from "./app";

const traits: Record<string, unknown> = JSON.parse(readFileSync(new URL("../src/lib/sourceTraits.json", import.meta.url), "utf8"));

const ORACLE = {
  kind: "oracle",
  display_name: "Oracle",
  default_port: 1521,
  uses_file: false,
  auth_methods: ["password"],
  capabilities: { ssh: true },
  traits: traits.oracle,
  fields: [
    { key: "host", label: "Host", required: true },
    { key: "port", label: "Port", required: false },
    { key: "service_name", label: "Service name", required: true },
    { key: "driver", label: "Driver", required: false },
    { key: "driver_options", label: "Driver options", required: false },
    { key: "client_lib_dir", label: "Instant Client directory", required: false },
  ],
};

const AGENT = { installed: null, file_name: "databrain-oracle-agent-darwin-arm64", url: "https://example.invalid/agent.gz", sha256: null, release: "0.1.10" };

// The thin driver is built in: nothing to download unless the go-ora helper
// is chosen or given go-ora's options, or the server requires native network
// encryption (the panel says so, with its "Download blocked?" help); Instant
// Client has its own settings.
test("Oracle: the built-in thin driver needs no download; the go-ora helper says it downloads", async ({ page }) => {
  await openApp(page, backend({ list_connectors: [...CONNECTORS, ORACLE], oracle_agent_info: AGENT, oracle_client_status: { found: false } }));
  await page.getByRole("button", { name: "New connection" }).first().click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("button", { name: "Oracle", exact: true }).click();
  const driver = dialog.getByLabel("Driver", { exact: true });
  await expect(driver).toHaveValue("");
  await expect(driver.locator("option:checked")).toHaveText("Thin (built in, no Oracle software)");
  const download = dialog.getByText(/go-ora helper 0\.1\.10 is downloaded on the first connection/);
  const ifEncrypted = dialog.getByText(/requires native network encryption is connected by the go-ora helper 0\.1\.10/);
  await expect(download).toHaveCount(0);
  await expect(ifEncrypted).toBeVisible();
  await expect(dialog.getByRole("button", { name: "Download blocked?" })).toBeVisible();

  await driver.selectOption("thin_helper");
  await expect(download).toBeVisible();
  await expect(ifEncrypted).toHaveCount(0);
  await expect(dialog.getByLabel("Driver options")).toBeVisible();

  // go-ora's options with the built-in choice: the helper connects it.
  await driver.selectOption("");
  await expect(download).toHaveCount(0);
  await dialog.getByLabel("Driver options").fill("SSL=true");
  await expect(download).toBeVisible();

  // Instant Client reads neither.
  await driver.selectOption("instant_client");
  await expect(download).toHaveCount(0);
  await expect(ifEncrypted).toHaveCount(0);
  await expect(dialog.getByLabel("Driver options")).toHaveCount(0);
  await expect(dialog.getByLabel("Instant Client directory")).toBeVisible();
});
