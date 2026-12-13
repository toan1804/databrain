import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { SessionBrief } from "../lib/bindings/SessionBrief";

const { api } = await import("../lib/api");
const { useStore } = await import("../store");
const { useAi } = await import("../aiStore");
const { SessionBot } = await import("./SessionBot");

const BRIEF: SessionBrief = {
  connection_name: "Sample shop",
  kind: "sqlite",
  editor: [{ name: "main.orders", known: true, kind: "table", comment: null, row_estimate: 3000, notes: 1, written: false, last_used: null }],
  recent: [{ name: "main.customers", known: true, kind: "table", comment: "People who ordered", row_estimate: null, notes: 0, written: false, last_used: Date.now() }],
  most_used: [{ table: "main.orders", queries: 4, days: 2, last_seen: 0 }],
  last_failure: null,
  indexed: true,
};

const initial = useStore.getState();

beforeEach(() => {
  useStore.setState({
    backendAvailable: true,
    sessionBot: true,
    tabs: [{ id: "t1", title: "Query", sql: "select * from orders", connection_id: "c1" }],
    activeTabId: "t1",
  });
});

afterEach(() => {
  useStore.setState(initial, true);
  vi.restoreAllMocks();
});

describe("SessionBot", () => {
  it("opens with a burst and shows the brief of the tab in front", async () => {
    const read = vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    render(<SessionBot />);
    const bot = screen.getByRole("button", { name: "Session bot" });
    fireEvent.click(bot);
    expect(screen.getByTestId("bot-burst")).toBeTruthy();
    expect(bot.className).toContain("bot-hop");
    const card = await screen.findByRole("dialog", { name: "Session bot" });
    await waitFor(() => expect(card.textContent).toContain("This editor reads orders."));
    expect(read).toHaveBeenCalledWith("c1", "select * from orders");
    expect(card.textContent).toContain("~3,000 rows · 1 note");
    expect(card.textContent).toContain("customers");
    expect(card.textContent).toContain("People who ordered");
    expect(card.textContent).toContain("4 queries");
    fireEvent.keyDown(window, { key: "Escape" });
    expect(screen.queryByRole("dialog", { name: "Session bot" })).toBeNull();
  });

  it("hands a question to the assistant on the tab's connection", async () => {
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    const send = vi.spyOn(useAi.getState(), "send").mockResolvedValue();
    render(<SessionBot />);
    fireEvent.click(screen.getByRole("button", { name: "Session bot" }));
    fireEvent.click(await screen.findByRole("button", { name: /Explain the tables in this editor/ }));
    expect(send).toHaveBeenCalledTimes(1);
    const input = send.mock.calls[0][0];
    expect(input).toMatchObject({ targetKey: "t1", connectionId: "c1" });
    expect(input.message).toContain("main.orders");
    expect(input.context).toBeUndefined();
    expect(screen.queryByRole("dialog", { name: "Session bot" })).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "Session bot" }));
    fireEvent.click(await screen.findByRole("button", { name: /Summarize what I worked on/ }));
    // Not about the editor: its text doesn't go along.
    expect(send.mock.calls[1][0].context).toEqual({ editor_sql: null, selection: null, last_error: null, result_id: null });
  });

  it("marks a failed last run and says why it can't read", async () => {
    vi.spyOn(api, "sessionBrief").mockResolvedValueOnce({ ...BRIEF, last_failure: { sql: "select x", error: "no such column: x", at: Date.now() } });
    render(<SessionBot />);
    fireEvent.click(screen.getByRole("button", { name: "Session bot" }));
    const card = await screen.findByRole("dialog", { name: "Session bot" });
    await waitFor(() => expect(card.textContent).toContain("no such column: x"));
    expect(screen.getByRole("button", { name: /Why did my last run fail/ })).toBeTruthy();

    vi.spyOn(api, "sessionBrief").mockRejectedValue({ kind: "not_found", message: "connection not found" });
    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    await waitFor(() => expect(card.textContent).toContain("connection not found"));
  });

  it("is not shown when turned off, outside the app, or without a connection", () => {
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    const { rerender } = render(<SessionBot />);
    expect(screen.getByRole("button", { name: "Session bot" })).toBeTruthy();
    act(() => useStore.setState({ sessionBot: false }));
    rerender(<SessionBot />);
    expect(screen.queryByRole("button", { name: "Session bot" })).toBeNull();
    act(() => useStore.setState({ sessionBot: true, backendAvailable: false }));
    expect(screen.queryByRole("button", { name: "Session bot" })).toBeNull();
    act(() => useStore.setState({ backendAvailable: true, tabs: [{ id: "t1", title: "Query", sql: "", connection_id: null }] }));
    expect(screen.queryByRole("button", { name: "Session bot" })).toBeNull();
  });

  it("is off by default, and Settings → Editor turns it on and saves the choice", async () => {
    useStore.setState(initial, true);
    expect(useStore.getState().sessionBot).toBe(false);
    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
    const saved = vi.spyOn(api, "setSetting").mockResolvedValue(undefined as never);
    const { EditorSettings } = await import("./EditorSettings");
    try {
      render(<EditorSettings />);
      const box = screen.getByRole("checkbox", { name: "Show the session bot" }) as HTMLInputElement;
      expect(box.checked).toBe(false);
      fireEvent.click(box);
      expect(useStore.getState().sessionBot).toBe(true);
      expect(saved.mock.calls.filter(([k]) => k === "session_bot")).toEqual([["session_bot", true]]);
    } finally {
      delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
    }
  });

  it("Hide the bot turns the setting off", async () => {
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    const toast = vi.spyOn(useStore.getState(), "toast");
    render(<SessionBot />);
    fireEvent.click(screen.getByRole("button", { name: "Session bot" }));
    fireEvent.click(await screen.findByRole("button", { name: "Hide the bot" }));
    expect(useStore.getState().sessionBot).toBe(false);
    expect(toast).toHaveBeenCalledWith(expect.stringContaining("Settings → Editor"), "info");
    expect(screen.queryByRole("button", { name: "Session bot" })).toBeNull();
  });
});
