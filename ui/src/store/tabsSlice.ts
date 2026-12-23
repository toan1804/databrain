import type { StateCreator, StoreApi } from "zustand";
import { draftOf, flushDraft, flushDrafts } from "../drafts";
import { api, isTauri, toError } from "../lib/api";
import type { ParamValue } from "../lib/types";
import { takeExploreKeys } from "../lib/explore";
import { uid } from "../lib/util";
import { editorBridge } from "../editorBridge";
import { baseName, persistParams, persistTabs } from "./helpers";
import { tabClosing, tabUses } from "../tabUsers";
import { gridChanges } from "./runsSlice";
import { isQueryTab, type State, type Tab } from "./types";
import { nearTab, paneOf, type SplitState } from "./split";

const RECENT_FILES = 12;

/** Whether a tab's editor changed since `saved` was read from it (typed while it saved). */
export function typedSince(tab: Tab | undefined, saved: string): boolean {
  return !!tab && currentText(tab) !== saved;
}
/** Put `path` first in the recent files (`recent_sql_files` setting). */
function rememberFile(store: StoreApi<State>, path: string) {
  const s = store.getState();
  const recentFiles = [path, ...s.recentFiles.filter((p) => p !== path)].slice(0, RECENT_FILES);
  store.setState({ recentFiles });
  if (isTauri()) void api.setSetting("recent_sql_files", recentFiles).catch(() => {});
}

/** What a query tab's editor holds now: typed text not yet in the tab counts. */
export function currentText(tab: Tab): string {
  return editorBridge.get(tab.id)?.state.doc.toString() ?? draftOf(tab.id) ?? tab.sql;
}

function nextTabTitle(tabs: Tab[]): string {
  let n = 1;
  const titles = new Set(tabs.map((t) => t.title));
  while (titles.has(`Query ${n}`)) n++;
  return `Query ${n}`;
}

export interface TabsSlice {
  tabs: Tab[];
  activeTabId: string | null;
  /** Recently opened or saved .sql files, newest first. */
  recentFiles: string[];
  /** Open a .sql file in a tab (asks for one without `path`); focuses its tab when open. Its tab's id, `undefined` when none opened. */
  openSqlFile: (path?: string) => Promise<string | undefined>;
  /** Save a tab to its file (asks for a path for other tabs, or with `saveAs`). */
  saveTabFile: (tabId: string, saveAs?: boolean) => Promise<void>;
  /** Re-read files changed by other programs (on window focus). */
  checkFiles: () => Promise<void>;
  newTab: (init?: Partial<Tab>) => string;
  closeTab: (id: string) => void;
  /** Close a tab as the user asked to (close button, ⌘W): asks first when it has unsaved edits, grid changes or an open transaction. */
  requestCloseTab: (id: string) => void;
  /**
   * Move a tab to another connection; with a transaction open on its
   * session, asks to Commit or Roll back first (refused while the tab runs).
   * True once the tab is on `connectionId`; false when it stays (Cancel, a
   * refusal, a failed Commit or Roll back).
   */
  setTabConnection: (id: string, connectionId: string | null) => Promise<boolean>;
  /** Tabs whose content failed to save (a notebook: "Not saved") → why; closing such a tab asks. */
  notSaved: Record<string, string>;
  setNotSaved: (tabId: string, why: string | null) => void;
  /** Tabs whose next result opens "Load into…" (importing a file). */
  loadIntoOnResult: Record<string, boolean>;
  setLoadIntoOnResult: (tabId: string, on: boolean) => void;
  /** Recently closed tabs, newest last (⌘⇧T reopens them). */
  closedTabs: { tab: Tab; index: number; params?: Record<string, ParamValue> }[];
  /** Reopen the most recently closed tab where it was. False when none. */
  reopenClosedTab: () => boolean;
  setActiveTab: (id: string) => void;
  updateTab: (id: string, patch: Partial<Tab>) => void;
  /** The editor split in two panes side by side; null: one pane (`split.ts`, which keeps it fitted to the tabs). */
  split: SplitState | null;
  /**
   * Move a tab into `pane` (0 left, 1 right), before the tab `before` (at
   * the end of the pane without it), and focus it. Without a split, pane 1
   * starts one (as `splitTab`).
   */
  placeTab: (id: string, pane: 0 | 1, before?: string) => void;
  /** Start a split with the tab alone on `side` (the other tabs on the other side); with one, move it there. Needs another tab. */
  splitTab: (id: string, side: "left" | "right") => void;
  /**
   * ⌘\: split, the tab in front moving to the right (a lone tab gets a new
   * query tab beside it); with a split, back to one tab bar, the focused tab in front.
   */
  toggleSplit: () => void;
}

export const createTabsSlice: StateCreator<State, [], [], TabsSlice> = (set, get, store) => ({
  tabs: [],
  closedTabs: [],
  loadIntoOnResult: {},
  setLoadIntoOnResult: (tabId, on) =>
    set((s) => {
      const next = { ...s.loadIntoOnResult };
      if (on) next[tabId] = true;
      else delete next[tabId];
      return { loadIntoOnResult: next };
    }),
  activeTabId: null,
  recentFiles: [],
  openSqlFile: async (path) => {
    const s = get();
    if (!path) {
      const { open } = await import("@tauri-apps/plugin-dialog");
      const picked = await open({ multiple: false, directory: false, filters: [{ name: "SQL", extensions: ["sql", "ddl", "pgsql", "psql", "plsql", "pks", "pkb", "txt"] }, { name: "All files", extensions: ["*"] }] });
      if (typeof picked !== "string") return;
      path = picked;
    }
    const open = s.tabs.find((t) => t.file_path === path);
    if (open) {
      s.setActiveTab(open.id);
      return open.id;
    }
    try {
      const f = await api.readSqlFile(path);
      flushDrafts();
      const active = get().tabs.find((t) => t.id === get().activeTabId);
      // Replace the lone empty scratch tab.
      const lone = s.tabs.length === 1 && isQueryTab(active) && !active.sql.trim() && !active.file_path && !active.saved_query_id && !s.txOpen[active.id];
      const id = s.newTab({ title: baseName(f.path), sql: f.text, file_path: f.path, file_text: f.text, file_mtime: f.mtime_ms });
      if (lone && active) get().closeTab(active.id);
      get().setActiveTab(id);
      rememberFile(store, f.path);
      return id;
    } catch (e) {
      s.toast(toError(e).message, "error");
    }
  },
  saveTabFile: async (tabId, saveAs) => {
    const s = get();
    const tab = s.tabs.find((t) => t.id === tabId);
    if (!isQueryTab(tab)) return;
    let path = saveAs ? null : (tab.file_path ?? null);
    const fresh = !path;
    if (!path) {
      const { save } = await import("@tauri-apps/plugin-dialog");
      const name = tab.file_path ? baseName(tab.file_path) : `${tab.title.replace(/[\\/:*?"<>|]/g, "_") || "query"}.sql`;
      const picked = await save({ defaultPath: name, filters: [{ name: "SQL", extensions: ["sql"] }] });
      if (!picked) return;
      path = picked;
    }
    const text = currentText(tab);
    try {
      // Saving over the file the tab was read from: refuse if another program changed it.
      const expected = !fresh && tab.file_mtime !== undefined ? tab.file_mtime : null;
      const mtime = await api.writeSqlFile(path, text, expected);
      get().updateTab(tabId, { file_path: path, file_text: text, file_mtime: mtime, dirty: typedSince(get().tabs.find((t) => t.id === tabId), text), title: fresh ? baseName(path) : tab.title });
      rememberFile(store, path);
      get().toast(`Saved ${baseName(path)}`, "success");
    } catch (e) {
      const err = toError(e);
      if (err.kind === "conflict") {
        get().askConfirm({
          title: `${baseName(path)} changed on disk`,
          reasons: [err.message, "Overwrite it with the editor's text, or cancel and reload it from the tab's menu."],
          confirmLabel: "Overwrite",
          onConfirm: () => {
            void api.writeSqlFile(path!, text, null).then(
              (mtime) => {
                get().updateTab(tabId, { file_text: text, file_mtime: mtime, dirty: typedSince(get().tabs.find((t) => t.id === tabId), text) });
                get().toast(`Saved ${baseName(path!)}`, "success");
              },
              (e2) => get().toast(toError(e2).message, "error"),
            );
          },
        });
      } else get().toast(err.message, "error");
    }
  },
  checkFiles: async () => {
    const tabs = get().tabs.filter((t) => t.file_path && t.file_mtime !== undefined);
    if (!tabs.length || !isTauri()) return;
    const times = await api.sqlFileMtimes(tabs.map((t) => t.file_path!)).catch(() => null);
    if (!times) return;
    for (const [i, t] of tabs.entries()) {
      const m = times[i];
      if (m === null || m === t.file_mtime) continue;
      const cur = get().tabs.find((x) => x.id === t.id);
      if (!cur) continue;
      const f = await api.readSqlFile(t.file_path!).catch(() => null);
      if (!f) continue;
      if (f.text === cur.file_text) {
        get().updateTab(t.id, { file_mtime: f.mtime_ms });
      } else if (!cur.dirty) {
        get().updateTab(t.id, { sql: f.text, file_text: f.text, file_mtime: f.mtime_ms, dirty: false });
        get().toast(`Reloaded ${baseName(f.path)} (changed on disk)`, "info");
      } else {
        // Ask once per outside change.
        get().updateTab(t.id, { file_mtime: f.mtime_ms, file_text: f.text });
        get().askConfirm({
          title: `${baseName(f.path)} changed on disk`,
          reasons: ["Another program changed the file, and this tab has unsaved edits."],
          confirmLabel: "Reload from disk",
          onConfirm: () => get().updateTab(t.id, { sql: f.text, dirty: false }),
        });
      }
    }
  },
  newTab: (init) => {
    const s = get();
    const active = s.tabs.find((t) => t.id === s.activeTabId);
    const tab: Tab = {
      id: uid(),
      title: init?.title ?? nextTabTitle(s.tabs),
      sql: init?.sql ?? "",
      connection_id:
        init?.connection_id !== undefined
          ? init.connection_id
          : (active?.connection_id ?? s.connections[0]?.id ?? null),
      saved_query_id: init?.saved_query_id ?? null,
      output_ref: init?.output_ref ?? null,
      ddl: init?.ddl ?? null,
      table: init?.table ?? null,
      lineage: init?.lineage ?? null,
      job_id: init?.job_id ?? null,
      plan: init?.plan ?? null,
      compare: init?.compare ?? null,
      diff: init?.diff ?? null,
      er: init?.er ?? null,
      dashboard_id: init?.dashboard_id ?? null,
    };
    const tabs = [...s.tabs, tab];
    set({ tabs, activeTabId: tab.id });
    persistTabs(tabs);
    if (isTauri()) api.setSetting("active_tab", tab.id).catch(() => {});
    return tab.id;
  },
  closeTab: (id) => {
    flushDraft(id);
    const s = get();
    const idx = s.tabs.findIndex((t) => t.id === id);
    if (idx === -1) return;
    // What runs on its session stops with it, and says why.
    tabClosing(id);
    // A table explorer runs its sample on its own session too: stopped and closed with it.
    if (isTauri() && (s.tabs[idx].table || isQueryTab(s.tabs[idx]))) api.closeTab(id).catch(() => {});
    // Its profile, statistics, top values and counts each run on a session of their own.
    if (isTauri()) for (const key of takeExploreKeys(id)) api.closeTab(key).catch(() => {});
    // Dashboards: their charts' sessions and results.
    const dash = s.tabs[idx].dashboard_id;
    if (isTauri() && dash) {
      for (const c of s.dashboards.find((d) => d.id === dash)?.charts ?? []) api.closeTab(`dash:${dash}:${c.id}`).catch(() => {});
    }
    let tabs = s.tabs.filter((t) => t.id !== id);
    let activeTabId = s.activeTabId;
    if (tabs.length === 0) {
      tabs = [
        { id: uid(), title: "Query 1", sql: "", connection_id: s.tabs[idx].connection_id ?? null },
      ];
    }
    if (activeTabId === id) activeTabId = tabs[Math.min(idx, tabs.length - 1)].id;
    // Results added to it from other tabs go (unpinned when adding pinned them).
    s.dropAddedResults(id);
    const runs = { ...s.runs };
    delete runs[id];
    // A notebook's cells run under keys of their own (`nb:{notebook}:{cell}`).
    const nb = s.tabs[idx].notebook_id;
    if (nb) for (const k of Object.keys(runs)) if (k.startsWith(`nb:${nb}:`)) delete runs[k];
    const txOpen = { ...s.txOpen };
    delete txOpen[id];
    const notSaved = { ...s.notSaved };
    delete notSaved[id];
    // Grid changes not saved go with their results.
    const gridEdits = { ...s.gridEdits };
    for (const k of Object.keys(gridEdits)) if (k === id || (nb && k.startsWith(`nb:${nb}:`))) delete gridEdits[k];
    const params = { ...s.params };
    delete params[id];
    // Remembered to reopen (not empty scratch tabs); the editor text and
    // parameters come back, the result doesn't (its session was closed).
    const closed = s.tabs[idx];
    const keep = !!(closed.sql.trim() || closed.notebook_id || closed.output_ref || closed.ddl || closed.table || closed.job_id || closed.saved_query_id);
    const closedTabs = keep ? [...s.closedTabs, { tab: closed, index: idx, params: s.params[id] }].slice(-20) : s.closedTabs;
    set({ tabs, activeTabId, runs, params, closedTabs, txOpen, gridEdits, notSaved });
    persistParams(params);
    persistTabs(tabs);
  },
  requestCloseTab: (id) => {
    const s = get();
    const t = s.tabs.find((x) => x.id === id);
    if (!t) return;
    // A full export or an "every row" load runs the query again on this
    // tab's session: closing the tab stops it.
    const uses = tabUses(id);
    // Result grids of the tab (a notebook's: of its cells) with changes not saved to the database.
    const cells = t.notebook_id ? `nb:${t.notebook_id}:` : null;
    const changes = gridChanges(s, (k) => k === id || (!!cells && k.startsWith(cells)));
    const tx = !!s.txOpen[id];
    // A notebook whose last save failed: closing tries once more, without a word if that fails too.
    const failed = s.notSaved[id];
    if (!t.dirty && !uses.length && !changes && !tx && !failed) return get().closeTab(id);
    get().askConfirm({
      title: `Close "${t.title}"?`,
      reasons: [
        ...(t.dirty ? [t.file_path ? `This tab has changes not saved to ${t.file_path}.` : "This tab has unsaved changes to its saved query."] : []),
        ...(failed ? [`Its last changes could not be saved (${failed}): closing it tries once more, and they are lost if that fails too.`] : []),
        ...(changes ? [`${changes} change${changes === 1 ? "" : "s"} in the result grid not saved to the database.`] : []),
        ...(tx ? ["This tab has an open transaction: closing it rolls back the uncommitted changes."] : []),
        ...(uses.length ? [`Closing it stops what runs on its connection session: ${uses.join(", ")}.`] : []),
      ],
      confirmLabel: uses.length ? "Close and stop" : tx ? "Close and roll back" : "Close without saving",
      onConfirm: () => get().closeTab(id),
    });
  },
  setTabConnection: async (id, connectionId) => {
    const s = get();
    const t = s.tabs.find((x) => x.id === id);
    if (!t) return false;
    if (t.connection_id === connectionId) return true;
    const txConn = s.txOpen[id];
    if (!txConn) {
      get().updateTab(id, { connection_id: connectionId });
      return true;
    }
    // As the toolbar's Commit and Rollback (disabled while it runs): what
    // runs is part of the transaction, and a commit now would end it unseen.
    const refuseRunning = () => {
      if (!get().runs[id]?.running) return false;
      get().toast("Stop the query (or wait for it to finish), then switch connections: the tab's open transaction must be committed or rolled back first", "info");
      return true;
    };
    if (refuseRunning()) return false;
    // The transaction is on the session of the connection the tab is on: it
    // ends there first, or its badge and Commit would act on another one.
    const commit = await new Promise<boolean | null>((resolve) => {
      const name = s.connections.find((c) => c.id === txConn)?.name ?? "the tab's connection";
      get().askConfirm({
        title: "Switch connections with an open transaction?",
        reasons: [`This tab has an open transaction on ${name}. Commit or roll it back before the tab moves to ${s.connections.find((c) => c.id === connectionId)?.name ?? "no connection"}.`],
        confirmLabel: "Commit and switch",
        onConfirm: () => resolve(true),
        onCancel: () => resolve(null),
        alt: { label: "Roll back and switch", onConfirm: () => resolve(false) },
      });
    });
    // Cancel; or a run started while the dialog was up.
    if (commit === null || refuseRunning()) return false;
    await get().endTransaction(id, commit);
    // Not ended (it failed), or a run started meanwhile (it may open one again on this session): it stays.
    if (get().txOpen[id] || get().runs[id]?.running || !get().tabs.some((x) => x.id === id)) return false;
    get().updateTab(id, { connection_id: connectionId });
    return true;
  },
  notSaved: {},
  setNotSaved: (tabId, why) =>
    set((s) => {
      if ((s.notSaved[tabId] ?? null) === why) return {};
      const notSaved = { ...s.notSaved };
      if (why === null) delete notSaved[tabId];
      else notSaved[tabId] = why;
      return { notSaved };
    }),
  reopenClosedTab: () => {
    flushDrafts();
    const s = get();
    const last = s.closedTabs[s.closedTabs.length - 1];
    if (!last) return false;
    // One tab per table: a table explorer opened again since it closed is shown, not doubled.
    const ref = last.tab.table;
    const same = ref && s.tabs.find((t) => t.table && t.connection_id === last.tab.connection_id && t.table.schema === ref.schema && t.table.name === ref.name);
    if (same) {
      set({ closedTabs: s.closedTabs.slice(0, -1) });
      get().setActiveTab(same.id);
      return true;
    }
    // A new id: the old one's session and outputs are gone.
    const tab: Tab = { ...last.tab, id: uid() };
    const savedParams = last.params;
    const tabs = s.tabs.slice();
    // Replace the lone empty tab left after closing the last one.
    const lone = tabs.length === 1 && !tabs[0].sql.trim() && isQueryTab(tabs[0]);
    if (lone) tabs.splice(0, 1);
    tabs.splice(Math.min(last.index, tabs.length), 0, tab);
    const params = savedParams ? { ...s.params, [tab.id]: savedParams } : s.params;
    set({ tabs, activeTabId: tab.id, closedTabs: s.closedTabs.slice(0, -1), params });
    persistParams(params);
    persistTabs(tabs);
    if (isTauri()) api.setSetting("active_tab", tab.id).catch(() => {});
    return true;
  },
  setActiveTab: (id) => {
    set({ activeTabId: id });
    if (isTauri()) api.setSetting("active_tab", id).catch(() => {});
  },
  updateTab: (id, patch) => {
    // Text set from outside the editor (a reload, a saved query) follows what was typed.
    if (patch.sql !== undefined) flushDraft(id);
    const tabs = get().tabs.map((t) => (t.id === id ? { ...t, ...patch } : t));
    set({ tabs });
    persistTabs(tabs);
  },
  split: null,
  placeTab: (id, pane, before) => {
    const s = get();
    const tab = s.tabs.find((t) => t.id === id);
    if (!tab) return;
    if (!s.split && pane === 1) return s.splitTab(id, "right");
    const tabs = s.tabs.filter((t) => t.id !== id);
    const at = before ? tabs.findIndex((t) => t.id === before) : -1;
    // Without a place: after the last tab of the pane.
    const end = at >= 0 ? at : tabs.reduce((n, t, i) => (paneOf(s.split, t.id) === pane ? i + 1 : n), pane ? tabs.length : 0);
    tabs.splice(end, 0, tab);
    let split = s.split;
    if (split) {
      const was = split;
      const right = tabs.filter((t) => (t.id === id ? pane : paneOf(was, t.id))).map((t) => t.id);
      // In front of the other pane: what was in front there, else the moved tab's neighbour it left.
      const there = (x: string | null) => !!x && x !== id && right.includes(x) !== !!pane;
      const other = [s.activeTabId, split.other].find(there) ?? nearTab(s.tabs, id, there) ?? split.other;
      split = { right, other };
    }
    set({ tabs, split, activeTabId: id });
    persistTabs(tabs);
    if (isTauri()) api.setSetting("active_tab", id).catch(() => {});
  },
  splitTab: (id, side) => {
    const s = get();
    if (s.split) return s.placeTab(id, side === "right" ? 1 : 0);
    const other = s.activeTabId && s.activeTabId !== id ? s.activeTabId : nearTab(s.tabs, id, (x) => x !== id);
    if (!other) return;
    const right = side === "right" ? [id] : s.tabs.filter((t) => t.id !== id).map((t) => t.id);
    set({ split: { right, other }, activeTabId: id });
    if (isTauri()) api.setSetting("active_tab", id).catch(() => {});
  },
  toggleSplit: () => {
    const s = get();
    if (s.split) return set({ split: null });
    const front = s.activeTabId;
    if (!front) return;
    if (s.tabs.length > 1) return s.splitTab(front, "right");
    const id = s.newTab();
    set({ split: { right: [id], other: front } });
  },
});
