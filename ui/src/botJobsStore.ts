// Scheduled jobs with days left unloaded (lib/botJobs.ts), read for the
// session bot, and the days the user dismissed. Each job's runs are read
// again only when its last run or the job itself changed (or the day did).
import { create } from "zustand";
import { api, isTauri } from "./lib/api";
import { useJobs } from "./jobsStore";
import { RUNS_KEPT } from "./components/job/RunsView";
import { today } from "./components/job/runDate";
import { readStored } from "./lib/storage";
import { awayNotice, dismissDays, isDismissed, isScheduled, jobAttention, type Dismissed, type JobAttention } from "./lib/botJobs";
import type { BotNotice } from "./lib/botNotices";
import type { JobSummary } from "./lib/types";

const DISMISSED_KEY = "db.bot.dismissedDays";
/** When the window was last in front (ms), kept while the app is closed. */
export const SEEN_KEY = "db.bot.seenAt";
/** How often the time in front is saved while it is (a crash loses at most this). */
const SEEN_EVERY_MS = 30_000;

interface BotJobsState {
  /** Scheduled jobs with unloaded days, as last read. */
  attention: JobAttention[];
  dismissed: Dismissed;
  /** Read the jobs' runs again (`fresh`: even those that didn't change). */
  read: (fresh?: boolean) => Promise<JobAttention[]>;
  /** The red dot leaves out these days of the job until one fails again. */
  dismiss: (a: JobAttention) => void;
}

const cache = new Map<string, { key: string; att: JobAttention | null }>();
const keyOf = (j: JobSummary) => `${j.last_run?.id ?? 0}:${j.last_run?.status ?? ""}:${j.last_run?.finished_at ?? 0}:${j.updated_at}:${today()}`;
let reads = 0;

export const useBotJobs = create<BotJobsState>((set, get) => ({
  attention: [],
  dismissed: readStored(DISMISSED_KEY, {}, isDismissed),
  read: async (fresh = false) => {
    if (!isTauri()) return [];
    const n = ++reads;
    const jobs = useJobs.getState().jobs.filter(isScheduled);
    const found = await Promise.all(
      jobs.map(async (j) => {
        const key = keyOf(j);
        const had = cache.get(j.id);
        if (!fresh && had?.key === key) return had.att;
        try {
          const [job, runs] = await Promise.all([api.getJob(j.id), api.jobRuns(j.id, RUNS_KEPT)]);
          const att = jobAttention(j, job.nodes.map((s) => s.id), runs);
          cache.set(j.id, { key, att });
          return att;
        } catch {
          return had?.att ?? null;
        }
      }),
    );
    const list = found.filter((a): a is JobAttention => !!a);
    if (n === reads) set({ attention: list });
    return list;
  },
  dismiss: (a) => {
    const dismissed = dismissDays(get().dismissed, a);
    try {
      localStorage.setItem(DISMISSED_KEY, JSON.stringify(dismissed));
    } catch {
      /* storage unavailable: kept for this session */
    }
    set({ dismissed });
  },
}));

/** Reads the jobs again whenever their list changes, until the returned function is called. */
export function watchJobAttention(): () => void {
  let t: ReturnType<typeof setTimeout> | undefined;
  const later = () => {
    clearTimeout(t);
    t = setTimeout(() => void useBotJobs.getState().read().catch(() => {}), 300);
  };
  later();
  const off = useJobs.subscribe((s, p) => s.jobs !== p.jobs && later());
  return () => {
    clearTimeout(t);
    off();
  };
}

const saveSeen = (at = Date.now()) => {
  try {
    localStorage.setItem(SEEN_KEY, String(at));
  } catch {
    /* storage unavailable */
  }
};

/**
 * Calls `tell` with the "While you were away" bubble when the window comes
 * to the front (or the app starts) and a scheduled job failed since it was
 * last there. `showAll` opens the bot's card. Until the returned function
 * is called.
 */
export function watchAway(tell: (n: BotNotice) => void, showAll: () => void): () => void {
  const stored = Number(localStorage.getItem(SEEN_KEY));
  let since: number | null = Number.isFinite(stored) && stored > 0 ? stored : null;
  let alive = true;
  const open = (a: JobAttention) => useJobs.getState().open(a.jobId, a.name);
  const check = async () => {
    const from = since;
    if (from == null) return saveSeen();
    // The list read again: a job whose last run changed has its runs read again too.
    await useJobs
      .getState()
      .refresh()
      .catch(() => {});
    const list = await useBotJobs
      .getState()
      .read()
      .catch(() => []);
    // Stopped meanwhile (the bot turned off, or set up again), or the user
    // left again before it was read: the time stays as it was, to be told
    // from on the next return.
    if (!alive || !document.hasFocus()) return;
    if (since === from) since = null;
    saveSeen();
    const n = awayNotice(list, from, open, showAll);
    if (n) tell(n);
  };
  const away = () => {
    since ??= Date.now();
    saveSeen(since);
  };
  const shown = () => (document.visibilityState === "hidden" ? away() : document.hasFocus() && void check());
  const every = setInterval(() => document.hasFocus() && saveSeen(), SEEN_EVERY_MS);
  const focus = () => void check();
  window.addEventListener("focus", focus);
  window.addEventListener("blur", away);
  window.addEventListener("pagehide", away);
  window.addEventListener("beforeunload", away);
  document.addEventListener("visibilitychange", shown);
  if (document.hasFocus()) void check();
  return () => {
    alive = false;
    clearInterval(every);
    window.removeEventListener("focus", focus);
    window.removeEventListener("blur", away);
    window.removeEventListener("pagehide", away);
    window.removeEventListener("beforeunload", away);
    document.removeEventListener("visibilitychange", shown);
    if (since == null && document.hasFocus()) saveSeen();
  };
}
