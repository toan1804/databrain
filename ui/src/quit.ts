// Closing the window (also ⌘Q, the Dock's Quit and logging out on macOS,
// which the app turns into a close request: quit_mac.rs): what waits for a typing pause (editor text, the tab
// list, notebooks, jobs) is saved first, and work that closing loses (open
// transactions, unsaved files and grid changes, exports and loads, a save
// that failed) is asked about, as closing a tab asks.
import { flushDrafts } from "./drafts";
import { api, isTauri, toError } from "./lib/api";
import { gridChanges, useStore } from "./store";
import { flushPersist } from "./store/helpers";
import { runningWork } from "./tabUsers";

/** Longest the window waits for saves before it asks whether to quit anyway. */
export const QUIT_SAVE_LIMIT_MS = 3000;

/** Saves on quit. One that rejects was not saved: its message says what ("the notebook "Sales": disk full"). */
const savers = new Set<() => Promise<unknown>>();

/** A view that saves after a pause (a notebook, a job) saves at once when the app quits. Returns the undo. */
export function saveBeforeQuit(save: () => Promise<unknown>): () => void {
  savers.add(save);
  return () => void savers.delete(save);
}

export interface QuitSave {
  /** Every save finished (false: the time limit came first). */
  done: boolean;
  /** What could not be saved, one line each. */
  failed: string[];
}

/**
 * Save everything waiting for a pause now. A save that hangs doesn't keep
 * the window open: after `limit` ms it is reported as not finished.
 */
export async function flushBeforeQuit(limit = QUIT_SAVE_LIMIT_MS): Promise<QuitSave> {
  const failed: string[] = [];
  const failure = (e: unknown) => void failed.push(toError(e).message);
  // Typed text to its tab first: that schedules the tab list's save, run next.
  try {
    flushDrafts();
  } catch (e) {
    failure(e);
  }
  // Each started inside a promise: one that throws at once is a failure too, not the end of quitting.
  const saves = [...savers].map((s) => Promise.resolve().then(s).catch(failure));
  const all = Promise.all([...saves, Promise.resolve().then(flushPersist).catch(failure)]).then(() => true);
  let timer: ReturnType<typeof setTimeout> | undefined;
  const late = new Promise<boolean>((resolve) => (timer = setTimeout(() => resolve(false), limit)));
  const done = await Promise.race([all, late]);
  clearTimeout(timer);
  return { done, failed: [...failed] };
}

const plural = (n: number, one: string, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;

/** What quitting now would lose, one line each (none: it closes without asking). */
export function quitReasons(): string[] {
  const s = useStore.getState();
  const unsaved = s.tabs.filter((t) => t.dirty);
  const tx = s.tabs.filter((t) => s.txOpen[t.id]);
  // Only grids still shown (gridChanges skips results that left their tab).
  const changes = gridChanges(s, () => true);
  // Every export and load: a notebook cell's, an output tab's, one with no tab at all.
  const work = runningWork();
  return [
    ...(unsaved.length ? [`${plural(unsaved.length, "tab")} with changes not saved to its file or saved query (${unsaved.map((t) => t.title).join(", ")}). The text stays in the tab for next time.`] : []),
    ...(tx.length ? [`${plural(tx.length, "tab")} with an open transaction (${tx.map((t) => t.title).join(", ")}): quitting rolls back the uncommitted changes.`] : []),
    ...(changes ? [`${plural(changes, "change")} in the result grid not saved to the database.`] : []),
    ...(work.length ? [`Quitting stops ${work.join(", ")}.`] : []),
  ];
}

/** Why the saves before quitting didn't all succeed, one line each (none: all saved). */
function notSavedReasons({ done, failed }: QuitSave): string[] {
  return [
    ...failed.map((f) => `Not saved: ${f}`),
    ...(done ? [] : [`Saving didn't finish within ${QUIT_SAVE_LIMIT_MS / 1000} seconds: what it was saving may be lost.`]),
  ];
}

/**
 * Listen for the window's close: save, ask when something would be lost,
 * then close. Outside the desktop app it does nothing. Returns the undo.
 */
export async function installQuitGuard(): Promise<() => void> {
  if (!isTauri()) return () => {};
  const { getCurrentWindow } = await import("@tauri-apps/api/window");
  const win = getCurrentWindow();
  /** Saving before closing: another close request waits for it. */
  let closing = false;
  const destroy = async () => {
    try {
      await win.destroy();
    } catch {
      // Never a window that can't close: the next close isn't held.
      unlisten();
      useStore.getState().toast("Your work is saved: close the window again to quit", "info");
    }
  };
  const ask = (title: string, reasons: string[], onConfirm: () => void) => {
    // Quit from the Dock or by logging out may find the window hidden (⌘H) or minimized: shown to be answered.
    // Each on its own: one refused doesn't keep the others from running; the question is asked anyway.
    void win.unminimize().catch(() => {});
    void win.show().catch(() => {});
    void win.setFocus().catch(() => {});
    useStore.getState().askConfirm({ title, reasons, confirmLabel: "Quit anyway", onConfirm });
  };
  const close = async () => {
    closing = true;
    try {
      let lost: string[];
      try {
        lost = notSavedReasons(await flushBeforeQuit());
      } catch (e) {
        lost = [`Not saved: ${toError(e).message}`];
      }
      // A notebook that failed to save again, a save that hangs: asked, not lost without a word.
      if (lost.length) return ask("Quit anyway?", lost, () => void destroy());
      await destroy();
    } finally {
      // Whatever happened, the next close request is heard.
      closing = false;
    }
  };
  const unlisten = await win.onCloseRequested(async (event) => {
    // The window closes here, once saved (or asked), not when this returns.
    event.preventDefault();
    // Heard: a quit from the menu or the Dock waits for this guard instead of ending the app.
    void api.quitHeard().catch(() => {});
    if (closing) return;
    let reasons: string[] = [];
    try {
      reasons = quitReasons();
    } catch {
      // Reading what would be lost failed: closing must still work (saving still runs).
    }
    if (!reasons.length) return close();
    ask("Quit DataBrain?", reasons, () => void close());
  });
  return unlisten;
}
