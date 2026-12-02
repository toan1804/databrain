// Closing the window: what waits for a typing pause (editor text, the tab
// list, notebooks, jobs) is saved first, and work that closing loses (open
// transactions, unsaved files and grid changes, exports) is asked about, as
// closing a tab asks.
import { flushDrafts } from "./drafts";
import { isTauri } from "./lib/api";
import { gridChanges, useStore } from "./store";
import { flushPersist } from "./store/helpers";
import { tabUses } from "./tabUsers";

/** Longest the window waits for saves before it closes anyway. */
export const QUIT_SAVE_LIMIT_MS = 3000;

const savers = new Set<() => Promise<unknown>>();

/** A view that saves after a pause (a notebook, a job) saves at once when the app quits. Returns the undo. */
export function saveBeforeQuit(save: () => Promise<unknown>): () => void {
  savers.add(save);
  return () => void savers.delete(save);
}

/**
 * Save everything waiting for a pause now. True when all of it finished;
 * false after `limit` ms (a save that hangs must not keep the window open).
 */
export async function flushBeforeQuit(limit = QUIT_SAVE_LIMIT_MS): Promise<boolean> {
  // Typed text to its tab first: that schedules the tab list's save, run next.
  flushDrafts();
  const all = Promise.allSettled([...[...savers].map((s) => s()), flushPersist()]).then(() => true);
  let timer: ReturnType<typeof setTimeout> | undefined;
  const late = new Promise<boolean>((resolve) => (timer = setTimeout(() => resolve(false), limit)));
  const done = await Promise.race([all, late]);
  clearTimeout(timer);
  return done;
}

const plural = (n: number, one: string, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;

/** What quitting now would lose, one line each (none: it closes without asking). */
export function quitReasons(): string[] {
  const s = useStore.getState();
  const unsaved = s.tabs.filter((t) => t.dirty);
  const tx = s.tabs.filter((t) => s.txOpen[t.id]);
  const changes = gridChanges(s, () => true);
  const uses = s.tabs.flatMap((t) => tabUses(t.id));
  return [
    ...(unsaved.length ? [`${plural(unsaved.length, "tab")} with changes not saved to its file or saved query (${unsaved.map((t) => t.title).join(", ")}). The text stays in the tab for next time.`] : []),
    ...(tx.length ? [`${plural(tx.length, "tab")} with an open transaction (${tx.map((t) => t.title).join(", ")}): quitting rolls back the uncommitted changes.`] : []),
    ...(changes ? [`${plural(changes, "change")} in the result grid not saved to the database.`] : []),
    ...(uses.length ? [`Quitting stops what runs on the tabs' sessions: ${uses.join(", ")}.`] : []),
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
  let closing = false;
  const unlisten = await win.onCloseRequested(async (event) => {
    // The window closes here, once saved (or asked), not when this returns.
    event.preventDefault();
    if (closing) return;
    const close = async () => {
      closing = true;
      await flushBeforeQuit();
      try {
        await win.destroy();
      } catch {
        // Never a window that can't close: the next close isn't held.
        closing = false;
        unlisten();
        useStore.getState().toast("Your work is saved: close the window again to quit", "info");
      }
    };
    const reasons = quitReasons();
    if (!reasons.length) return close();
    useStore.getState().askConfirm({ title: "Quit DataBrain?", reasons, confirmLabel: "Quit anyway", onConfirm: () => void close() });
  });
  return unlisten;
}
