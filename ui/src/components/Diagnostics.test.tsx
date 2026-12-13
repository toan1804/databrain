import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

const copied: string[] = [];
vi.mock("@tauri-apps/plugin-clipboard-manager", () => ({
  writeText: async (t: string) => {
    copied.push(t);
  },
}));

const { api } = await import("../lib/api");
const { useStore } = await import("../store");
const { Diagnostics } = await import("./UpdateBanner");

afterEach(() => {
  copied.length = 0;
  vi.restoreAllMocks();
});

describe("Diagnostics", () => {
  it("are read only when asked, shown, then copied as shown", async () => {
    const report = "DataBrain 1.2.3 on macOS 15.3 aarch64\nConnections: 1 (SQLite 1)\n";
    const read = vi.spyOn(api, "diagnostics").mockResolvedValue(report);
    render(<Diagnostics />);
    expect(read).not.toHaveBeenCalled();
    expect(screen.queryByRole("button", { name: "Copy diagnostics" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Show diagnostics" }));
    const box = (await screen.findByLabelText("Diagnostics")) as HTMLTextAreaElement;
    expect(box.value).toBe(report);
    expect(box.readOnly).toBe(true);
    fireEvent.click(screen.getByRole("button", { name: "Copy diagnostics" }));
    await waitFor(() => expect(copied).toEqual([report]));
  });

  it("say why when they can't be read, and copy nothing", async () => {
    vi.spyOn(api, "diagnostics").mockRejectedValue({ kind: "internal", message: "no app data folder" });
    const toast = vi.spyOn(useStore.getState(), "toast");
    render(<Diagnostics />);
    fireEvent.click(screen.getByRole("button", { name: "Show diagnostics" }));
    await waitFor(() => expect(toast).toHaveBeenCalled());
    expect(toast.mock.calls[0][0]).toContain("no app data folder");
    expect(screen.queryByLabelText("Diagnostics")).toBeNull();
    expect(copied).toEqual([]);
  });
});
