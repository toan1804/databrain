// Queries running now in DataBrain: this app's and its other processes'
// (the MCP server, `dbr -i`, the background job runner), as the backend
// sends them when the list changes ("running-queries"). History → Running
// now shows them with Stop; the History icon pulses while any runs.
import { create } from "zustand";
import { api, isTauri, onRunningQueries, toError } from "./lib/api";
import type { RunningQuery } from "./lib/types";
import { useStore } from "./store";

interface RunningState {
  list: RunningQuery[];
  /** Stop pressed here, until the run leaves the list (by id). */
  stopping: Record<string, true>;
  /** Load the list and follow it (once). */
  init: () => Promise<void>;
  /** The backend's new list. */
  receive: (list: RunningQuery[]) => void;
  stop: (id: string) => Promise<void>;
}

let started = false;
/** A list came by event: the first snapshot, older, must not replace it. */
let heard = false;

export const useRunning = create<RunningState>((set, get) => ({
  list: [],
  stopping: {},
  init: async () => {
    if (started || !isTauri()) return;
    started = true;
    await onRunningQueries((list) => {
      heard = true;
      get().receive(list);
    });
    const first = await api.listRunningQueries();
    if (!heard) get().receive(first);
  },
  receive: (list) => {
    const ids = new Set(list.map((r) => r.id));
    // A run that ended has its history row now: the history list reads
    // again, unless a tab followed it (its end already did that).
    const runs = useStore.getState().runs;
    if (get().list.some((r) => !ids.has(r.id) && runs[r.run_key]?.jobId !== r.id)) useStore.getState().bumpHistory();
    set((s) => ({ list, stopping: Object.fromEntries(Object.keys(s.stopping).filter((id) => ids.has(id)).map((id) => [id, true as const])) }));
  },
  stop: async (id) => {
    set((s) => ({ stopping: { ...s.stopping, [id]: true } }));
    const unmark = () =>
      set((s) => {
        const { [id]: _, ...rest } = s.stopping;
        return { stopping: rest };
      });
    try {
      const outcome = await api.stopRunningQuery(id);
      if (outcome === "not_running") {
        unmark();
        useStore.getState().toast("That query had already ended", "info");
      }
    } catch (e) {
      unmark();
      useStore.getState().toast(`Could not stop the query: ${toError(e).message}`, "error");
    }
  },
}));

/** Runs shown once they have run this long (shorter ones would flicker). */
export const SHOWN_AFTER_MS = 1_000;

/** What Running now shows at `now`: runs over [`SHOWN_AFTER_MS`], oldest first. */
export function shownRuns(list: RunningQuery[], now: number): RunningQuery[] {
  return list.filter((r) => now - r.started_at >= SHOWN_AFTER_MS).sort((a, b) => a.started_at - b.started_at || a.id.localeCompare(b.id));
}
