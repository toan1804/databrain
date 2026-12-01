import { describe, expect, it, vi } from "vitest";
import { render, screen } from "@testing-library/react";
import type { OracleClientStatus } from "../lib/types";

vi.stubGlobal("localStorage", { getItem: () => null, setItem: () => {}, removeItem: () => {} });
const status = vi.fn<(dir: string | null | undefined) => Promise<OracleClientStatus>>();
vi.mock("../lib/api", () => ({
  isTauri: () => true,
  toError: (e: unknown) => ({ kind: "internal", message: String(e) }),
  onOracleInstall: vi.fn(async () => () => {}),
  api: { oracleClientStatus: (d: string | null | undefined) => status(d), oracleInstallClient: vi.fn(), oracleCancelInstall: vi.fn() },
}));
vi.mock("@tauri-apps/plugin-clipboard-manager", () => ({ writeText: vi.fn() }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn() }));

const { OracleClientPanel, OracleClientDialog, checkOracleClientAtStartup } = await import("./OracleClient");
const { useStore } = await import("../store");

const platform = { os: "linux", arch: "x86_64", download_page: "https://www.oracle.com/", download_url: "https://download.oracle.com/x.zip", auto_install: true, note: "Also install libaio." };
const base: OracleClientStatus = { installed: false, version: null, lib_dir: "/opt/oracle/instantclient_23_26", found: null, message: null, broken: false, platform };

describe("Oracle Instant Client panel", () => {
  it("a folder whose library doesn't load says why and offers no reinstall", async () => {
    status.mockResolvedValue({ ...base, broken: true, message: "Oracle Instant Client in /opt/oracle/instantclient_23_26 could not be loaded. Also install libaio." });
    render(<OracleClientPanel libDir="/opt/oracle/instantclient_23_26" />);
    expect(await screen.findByText("Oracle Instant Client doesn't load")).toBeTruthy();
    expect(screen.getByText(/could not be loaded\. Also install libaio\./)).toBeTruthy();
    expect(screen.queryByText(/not found on this computer/)).toBeNull();
    expect(screen.queryByText("Install Instant Client")).toBeNull();
    expect(screen.queryByText(/By installing you accept/)).toBeNull();
  });

  it("a missing one is told as missing, with the install offered", async () => {
    status.mockResolvedValue({ ...base, message: "Oracle Instant Client was not found on this computer." });
    render(<OracleClientPanel />);
    expect(await screen.findByText("Oracle Instant Client is required")).toBeTruthy();
    expect(screen.getByText(/It was not found on this computer \(checked \/opt\/oracle\/instantclient_23_26\)/)).toBeTruthy();
    expect(screen.getByText("Install Instant Client")).toBeTruthy();
  });

  it("the startup prompt checks the folder that failed, the connection's own", async () => {
    const dir = "/home/me/instantclient_23_26";
    useStore.setState({ connections: [{ id: "c", name: "Ora", config: { kind: "oracle", options: { driver: "instant_client", client_lib_dir: dir } } } as never] });
    status.mockReset();
    status.mockResolvedValue({ ...base, lib_dir: dir, broken: true, message: `Oracle Instant Client in ${dir} could not be loaded.` });
    await checkOracleClientAtStartup();
    expect(useStore.getState().oracleClientPrompt).toBe(true);
    render(<OracleClientDialog />);
    expect(await screen.findByText("Oracle Instant Client doesn't load")).toBeTruthy();
    expect(status.mock.calls.every(([d]) => d === dir)).toBe(true);
    expect(screen.queryByText("Install Instant Client")).toBeNull();
  });

  it("the prompt after a connect error checks the default folder", async () => {
    useStore.setState({ oracleClientPrompt: true, oracleClientPromptDir: null });
    status.mockReset();
    status.mockResolvedValue({ ...base, lib_dir: null });
    render(<OracleClientDialog />);
    expect(await screen.findByText("Install Instant Client")).toBeTruthy();
    expect(status.mock.calls.every(([d]) => d == null)).toBe(true);
  });
});
