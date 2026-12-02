import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { TabState } from "./lib/types";

// The window: its close-requested listener, and whether it was destroyed.
type CloseHandler = (e: { preventDefault: () => void }) => Promise<void>;
const win = vi.hoisted(() => ({ handler: null as CloseHandler | null, destroyed: 0, destroyFails: false }));
vi.mock("@tauri-apps/api/window", () => ({
  getCurrentWindow: () => ({
    onCloseRequested: async (h: CloseHandler) => {
      win.handler = h;
      return () => (win.handler = null);
    },
    destroy: async () => {
      if (win.destroyFails) throw new Error("not allowed");
      win.destroyed++;
    },
  }),
}));

// Inside the desktop app: the tab list and settings are saved.
(window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};

const { api } = await import("./lib/api");
const { useStore } = await import("./store");
const { setDraft } = await import("./drafts");
const { installQuitGuard } = await import("./quit");

/** Close the window (the red button, Alt+F4) and let it finish. */
async function requestClose() {
  const prevented = vi.fn();
  await win.handler!({ preventDefault: prevented });
  return prevented;
}

let savedTabs: TabState[][];
let unlisten: () => void;
beforeEach(async () => {
  win.destroyed = 0;
  win.destroyFails = false;
  savedTabs = [];
  vi.spyOn(api, "saveTabs").mockImplementation(async (tabs) => void savedTabs.push(tabs));
  vi.spyOn(api, "setSetting").mockResolvedValue();
  useStore.setState({
    tabs: [{ id: "t1", title: "Query 1", sql: "select 1", connection_id: "c1" }],
    activeTabId: "t1",
    txOpen: {},
    gridEdits: {},
    confirm: null,
  });
  unlisten = await installQuitGuard();
});
afterEach(() => {
  unlisten();
  vi.restoreAllMocks();
  vi.useRealTimers();
});

describe("closing the window", () => {
  it("saves the text typed a moment ago before it closes", async () => {
    // Typed, and the window closed within the typing pause and the tab list's save delay.
    setDraft("t1", "select 12");
    await requestClose();
    expect(savedTabs.at(-1)?.[0].sql).toBe("select 12");
    expect(win.destroyed).toBe(1);
  });

  it("closes after the time limit when a save hangs", async () => {
    vi.useFakeTimers();
    vi.mocked(api.saveTabs).mockImplementation(() => new Promise(() => {}));
    setDraft("t1", "select 13");
    const closing = requestClose();
    await vi.advanceTimersByTimeAsync(3000);
    await closing;
    expect(win.destroyed).toBe(1);
  });

  it("asks first with an open transaction: Cancel keeps the window, Quit saves and closes", async () => {
    useStore.setState({ txOpen: { t1: "c1" } });
    setDraft("t1", "update t set a = 2");
    await requestClose();
    expect(win.destroyed).toBe(0);
    const confirm = useStore.getState().confirm!;
    expect(confirm.title).toBe("Quit DataBrain?");
    expect(confirm.reasons.join(" ")).toMatch(/1 tab with an open transaction \(Query 1\): quitting rolls back/);
    // Cancel: nothing happens.
    useStore.getState().askConfirm(null);
    expect(win.destroyed).toBe(0);

    await requestClose();
    useStore.getState().confirm!.onConfirm();
    await vi.waitFor(() => expect(win.destroyed).toBe(1));
    expect(savedTabs.at(-1)?.[0].sql).toBe("update t set a = 2");
  });

  it("asks first with a tab not saved to its file", async () => {
    useStore.setState({ tabs: [{ id: "t1", title: "a.sql", sql: "select 1", connection_id: "c1", file_path: "/q/a.sql", dirty: true }] });
    await requestClose();
    expect(win.destroyed).toBe(0);
    expect(useStore.getState().confirm?.reasons[0]).toMatch(/1 tab with changes not saved to its file or saved query \(a\.sql\)/);
  });

  it("a window that refuses to close lets the next close through", async () => {
    win.destroyFails = true;
    await requestClose();
    expect(win.handler).toBeNull();
  });
});
