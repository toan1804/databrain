import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { api } from "../../lib/api";
import { useStore } from "../../store";
import { ConnectionsPanel } from "./ConnectionsPanel";
import { sampleSql } from "./sampleData";

const sample = {
  id: "sample-1",
  name: "Sample shop",
  config: { kind: "sqlite", file_path: "/data/samples/shop.db", auth: { method: "none" }, options: {} },
  env: "none",
  has_secret: false,
  ai_policy: {},
  created_at: 0,
  updated_at: 0,
};

beforeEach(() => {
  useStore.setState({ connections: [], tabs: [], activeTabId: null } as never);
});
afterEach(() => vi.restoreAllMocks());

describe("Try with sample data", () => {
  it("adds the sample connection and opens a query tab on it", async () => {
    const added = vi.spyOn(api, "addSampleConnection").mockResolvedValue(sample as never);
    vi.spyOn(api, "listConnections").mockResolvedValue([{ ...sample, connected: false }] as never);
    render(<ConnectionsPanel />);
    fireEvent.click(screen.getByRole("button", { name: "Try with sample data" }));
    await waitFor(() => expect(useStore.getState().tabs).toHaveLength(1));
    expect(added).toHaveBeenCalledTimes(1);
    const tab = useStore.getState().tabs[0];
    expect(tab.connection_id).toBe("sample-1");
    expect(tab.title).toBe("Sample shop");
    expect(tab.sql).toBe(sampleSql());
    expect(useStore.getState().activeTabId).toBe(tab.id);
    expect(useStore.getState().connections.map((c) => c.id)).toEqual(["sample-1"]);
  });

  it("says why when the sample can't be added, and opens nothing", async () => {
    vi.spyOn(api, "addSampleConnection").mockRejectedValue({ kind: "io", message: "disk full" });
    const toast = vi.spyOn(useStore.getState(), "toast");
    render(<ConnectionsPanel />);
    fireEvent.click(screen.getByRole("button", { name: "Try with sample data" }));
    await waitFor(() => expect(toast).toHaveBeenCalled());
    expect(toast.mock.calls[0][0]).toContain("disk full");
    expect(toast.mock.calls[0][1]).toBe("error");
    expect(useStore.getState().tabs).toHaveLength(0);
  });

  it("is offered only while there are no connections", () => {
    useStore.setState({ connections: [{ ...sample, connected: false }] } as never);
    render(<ConnectionsPanel />);
    expect(screen.queryByRole("button", { name: "Try with sample data" })).toBeNull();
  });

  it("starts with a query over the shop's tables", () => {
    const sql = sampleSql();
    for (const t of ["orders", "customers"]) expect(sql).toContain(t);
    expect(sql.trim().endsWith(";")).toBe(true);
  });
});
