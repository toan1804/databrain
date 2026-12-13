import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { EditTarget, TabState } from "./lib/types";

// The window: its close-requested listener, and whether it was destroyed.
type CloseHandler = (e: { preventDefault: () => void }) => Promise<void>;
const win = vi.hoisted(() => ({ handler: null as CloseHandler | null, destroyed: 0, destroyFails: false, shown: 0 }));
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
    unminimize: async () => {},
    show: async () => void win.shown++,
    setFocus: async () => {},
  }),
}));

// Inside the desktop app: the tab list and settings are saved.
(window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};

const { api } = await import("./lib/api");
const { useStore } = await import("./store");
const { setDraft } = await import("./drafts");
const { installQuitGuard, saveBeforeQuit } = await import("./quit");
const { useExports } = await import("./exportsStore");
const { useLoads } = await import("./loadsStore");
const { registerTabUser } = await import("./tabUsers");
const { emptyEdits, setCell } = await import("./lib/gridEdits");

/** Reading what runs throws while set (a bug somewhere in what quitting reads). */
const broken = { on: false };
const readWork = () => {
  if (broken.on) throw new Error("bug");
  return [];
};
registerTabUser({
  uses: readWork,
  running: readWork,
  closing: () => {},
});

const target: EditTarget = { connection_id: "c1", schema: "public", table: "customers", key_columns: [0], columns: ["id", "name"], apply: "transaction" };
/** Tab t1 shows result res-1, with one unsaved change in its grid. */
function gridChanged() {
  useStore.setState({
    runs: { t1: { jobId: "j", running: false, startedAt: 0, activeIndex: 0, statements: [{ plan: { index: 0, sql: "select 1", start: 0, end: 8, classification: { kind: "read", missing_where: false, keyword: "SELECT" } }, status: "done", notices: [], result: { id: "res-1", columns: [], total_rows: 1, complete: true, truncated: false, bytes: 1, on_disk: false, disk_bytes: 0 } }] } },
    gridEdits: { t1: { "res-1": { target, edits: setCell(emptyEdits(), 0, ["1"], 1, "Alice", "Alicia") } } },
  });
}

/** Close the window (the red button, Alt+F4) and let it finish. */
async function requestClose() {
  const prevented = vi.fn();
  await win.handler!({ preventDefault: prevented });
  return prevented;
}

let savedTabs: TabState[][];
let unlisten: () => void;
let toasts: string[];
let undoSavers: (() => void)[];
beforeEach(async () => {
  win.destroyed = 0;
  win.destroyFails = false;
  win.shown = 0;
  broken.on = false;
  toasts = [];
  undoSavers = [];
  useExports.setState({ items: [] });
  useLoads.setState({ items: [] });
  savedTabs = [];
  vi.spyOn(api, "saveTabs").mockImplementation(async (tabs) => void savedTabs.push(tabs));
  vi.spyOn(api, "setSetting").mockResolvedValue();
  vi.spyOn(api, "quitHeard").mockResolvedValue();
  useStore.setState({
    tabs: [{ id: "t1", title: "Query 1", sql: "select 1", connection_id: "c1" }],
    activeTabId: "t1",
    txOpen: {},
    gridEdits: {},
    runs: {},
    confirm: null,
    toast: ((m: string) => void toasts.push(m)) as never,
  });
  unlisten = await installQuitGuard();
});
afterEach(() => {
  unlisten();
  for (const u of undoSavers) u();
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

  it("asks after the time limit when a save hangs, and quits on yes", async () => {
    vi.useFakeTimers();
    vi.mocked(api.saveTabs).mockImplementation(() => new Promise(() => {}));
    setDraft("t1", "select 13");
    const closing = requestClose();
    await vi.advanceTimersByTimeAsync(3000);
    await closing;
    expect(win.destroyed).toBe(0);
    const confirm = useStore.getState().confirm!;
    expect(confirm.title).toBe("Quit anyway?");
    expect(confirm.reasons.join(" ")).toMatch(/didn't finish within 3 seconds/);
    confirm.onConfirm();
    await vi.waitFor(() => expect(win.destroyed).toBe(1));
  });

  it("a second close while it saves waits for the first, which closes once", async () => {
    let release!: () => void;
    vi.mocked(api.saveTabs).mockImplementation(() => new Promise<void>((r) => (release = r)));
    setDraft("t1", "select 14");
    const first = requestClose();
    await vi.waitFor(() => expect(release).toBeDefined());
    // Clicked again: held (not closed unsaved, not saved twice).
    await requestClose();
    expect(win.destroyed).toBe(0);
    expect(api.saveTabs).toHaveBeenCalledTimes(1);
    release();
    await first;
    expect(win.destroyed).toBe(1);
    expect(useStore.getState().confirm).toBeNull();
  });

  it("a notebook that fails to save on quit is asked about, not lost", async () => {
    let fails = true;
    undoSavers.push(
      saveBeforeQuit(async () => {
        if (fails) throw new Error('the notebook "Sales" (disk full)');
      }),
    );
    await requestClose();
    expect(win.destroyed).toBe(0);
    const confirm = useStore.getState().confirm!;
    expect(confirm.title).toBe("Quit anyway?");
    expect(confirm.reasons).toEqual(['Not saved: the notebook "Sales" (disk full)']);
    // Cancel: the window stays, and the next close tries again.
    useStore.getState().askConfirm(null);
    fails = false;
    await requestClose();
    expect(win.destroyed).toBe(1);
  });

  it("asks first with unsaved grid changes", async () => {
    gridChanged();
    await requestClose();
    expect(win.destroyed).toBe(0);
    expect(useStore.getState().confirm?.reasons).toEqual(["1 change in the result grid not saved to the database."]);
    useStore.getState().confirm!.onConfirm();
    await vi.waitFor(() => expect(win.destroyed).toBe(1));
  });

  it("a quit that asks brings the window forward (hidden or minimized when quit from the Dock); one that doesn't ask leaves it", async () => {
    await requestClose();
    expect(win.destroyed).toBe(1);
    expect(win.shown).toBe(0);
    gridChanged();
    await requestClose();
    await vi.waitFor(() => expect(win.shown).toBe(1));
    expect(useStore.getState().confirm).not.toBeNull();
  });

  it("tells the app it heard the close request, so a quit from the menu or the Dock waits for it", async () => {
    gridChanged();
    await requestClose();
    expect(api.quitHeard).toHaveBeenCalledTimes(1);
    // A second request while the question is open is heard too.
    await requestClose();
    expect(api.quitHeard).toHaveBeenCalledTimes(2);
  });

  it("the main window may make every window call the quit guard makes", async () => {
    const { readFileSync } = await import("node:fs");
    const { join } = await import("node:path");
    // vitest runs in ui/.
    const { permissions } = JSON.parse(readFileSync(join(process.cwd(), "../crates/app/capabilities/main.json"), "utf8")) as { permissions: string[] };
    const source = readFileSync(join(process.cwd(), "src/quit.ts"), "utf8");
    const calls = [...new Set([...source.matchAll(/\bwin\.(\w+)\(/g)].map((m) => m[1]))].filter((c) => c !== "onCloseRequested");
    expect(calls.sort()).toEqual(["destroy", "setFocus", "show", "unminimize"]);
    for (const c of calls) expect(permissions).toContain(`core:window:allow-${c.replace(/[A-Z]/g, (l) => `-${l.toLowerCase()}`)}`);
  });

  it("grid changes of a result no longer shown don't ask", async () => {
    gridChanged();
    useStore.setState({ runs: {} });
    await requestClose();
    expect(useStore.getState().confirm).toBeNull();
    expect(win.destroyed).toBe(1);
  });

  it("asking replaces an open dialog as its Cancel: a run waiting on it goes on", async () => {
    gridChanged();
    // Run again: it asks about the grid change, and waits.
    const run = useStore.getState().runSql("t1", "c1", "select 2");
    await vi.waitFor(() => expect(useStore.getState().confirm?.confirmLabel).toBe("Discard and run"));
    await requestClose();
    expect(useStore.getState().confirm?.title).toBe("Quit DataBrain?");
    // The run's dialog was answered no: nothing ran, the change is kept.
    expect(await run).toBe(false);
    expect(useStore.getState().gridEdits.t1?.["res-1"]).toBeDefined();
  });

  it("asks about every export and load running, whichever tab started it", async () => {
    const exp = (id: string, tabId?: string) => ({ id, fileName: `${id}.csv`, path: `/x/${id}.csv`, source: "s", phase: "writing" as const, rows: 0, bytes: 0, started: 0, status: "running" as const, tabId });
    useExports.setState({
      items: [
        // A notebook cell's, and an output tab's whose tab is closed.
        exp("cell", "nb:n1:c1"),
        exp("gone", "closed-tab"),
        { ...exp("old"), status: "done" },
      ],
    });
    // A load reading the result already fetched has no tab.
    useLoads.setState({ items: [{ id: "l1", table: "orders", target: "Shop", done: 0, total: 10, started: 0, status: "running" }] });
    await requestClose();
    expect(win.destroyed).toBe(0);
    expect(useStore.getState().confirm?.reasons).toEqual(["Quitting stops the export to cell.csv, the export to gone.csv, the load into orders."]);
  });

  it("closes even when reading what would be lost fails", async () => {
    broken.on = true;
    await requestClose();
    expect(win.destroyed).toBe(1);
  });

  it("a save that throws at once is reported, and the next close is heard", async () => {
    undoSavers.push(
      saveBeforeQuit(() => {
        throw new Error("the job \"Nightly\"");
      }),
    );
    await requestClose();
    expect(useStore.getState().confirm?.reasons).toEqual(['Not saved: the job "Nightly"']);
    useStore.getState().askConfirm(null);
    await requestClose();
    expect(useStore.getState().confirm?.title).toBe("Quit anyway?");
    useStore.getState().confirm!.onConfirm();
    await vi.waitFor(() => expect(win.destroyed).toBe(1));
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

  it("a window that refuses to close says so and lets the next close through", async () => {
    win.destroyFails = true;
    await requestClose();
    expect(toasts).toEqual(["Your work is saved: close the window again to quit"]);
    // No listener left: Tauri closes the window by itself next time.
    expect(win.handler).toBeNull();
  });
});
