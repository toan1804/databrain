// What the session bot says in a bubble when work out of sight ends
// (SessionBot.tsx): a job run (here or in the background runner), a full
// export, a load, or a query in another tab. It watches their stores, so
// those places don't know about it. Work the user hid from the activity bar
// that ends well is told by its store's toast, not here; work the user
// stopped isn't told.
import { shownTabs, useStore } from "../store";
import { useJobs } from "../jobsStore";
import { useExports, type BackgroundExport } from "../exportsStore";
import { useLoads, type BackgroundLoad } from "../loadsStore";
import { runLine } from "../components/job/shared";
import type { JobRun, JobSummary } from "./types";
import type { Tab, TabRun } from "../store/types";
import { formatCount, formatDuration } from "./util";

export interface BotNotice {
  /** One notice per thing that ended (`job:<run id>`, `export:<id>`…). */
  key: string;
  tone: "success" | "error";
  /** A small line above the text ("While you were away"). */
  kicker?: string;
  text: string;
  /** A second line: how it went, or why it failed. */
  detail?: string;
  /** What the bubble's button does (open the run, show the file). */
  action?: { label: string; run: () => void };
  /** A second button, after the first. */
  more?: { label: string; run: () => void };
}

/** A notice's second line past this is cut (a server's error can be pages long). */
export const DETAIL_MAX = 160;
const clip = (s: string) => {
  const chars = Array.from(s.replace(/\s+/g, " ").trim());
  return chars.length > DETAIL_MAX ? `${chars.slice(0, DETAIL_MAX - 1).join("")}…` : chars.join("");
};

/** The notice for a job run that ended (none for a stopped one). */
function jobNotice(run: JobRun, jobs: JobSummary[], now: number): BotNotice | null {
  if (run.status !== "success" && run.status !== "error") return null;
  const name = jobs.find((j) => j.id === run.job_id)?.name ?? "A job";
  return {
    key: `job:${run.id}`,
    tone: run.status === "success" ? "success" : "error",
    text: `Job "${name}" ${run.status === "success" ? "finished" : "failed"}`,
    detail: clip(runLine(run, now)),
    action: { label: "Open", run: () => void useJobs.getState().openRun(run.job_id, run.id) },
  };
}

/**
 * Job runs seen running here that ended between `prev` and `next` (the
 * latest run per job). `dismissed`: runs whose end the bar leaves out (its
 * job's tab shows it, or the user hid it and a toast tells it).
 */
export function jobNotices(
  prev: Record<string, JobRun>,
  next: Record<string, JobRun>,
  jobs: JobSummary[],
  dismissed: Record<number, true> = {},
  now = Date.now(),
): BotNotice[] {
  return Object.entries(next).flatMap(([jobId, run]) => {
    const was = prev[jobId];
    if (run.status === "running" || was?.status !== "running" || was.id !== run.id || dismissed[run.id]) return [];
    return jobNotice(run, jobs, now) ?? [];
  });
}

/**
 * Runs of the background runner (another process, which sends no events)
 * that ended between two reads of the job list: the job no longer runs
 * elsewhere, and its last run is over.
 */
export function runnerNotices(prev: Record<string, boolean>, next: Record<string, boolean>, jobs: JobSummary[], now = Date.now()): BotNotice[] {
  return Object.keys(prev).flatMap((jobId) => {
    if (!prev[jobId] || next[jobId]) return [];
    const run = jobs.find((j) => j.id === jobId)?.last_run;
    return (run && run.status !== "running" && jobNotice(run, jobs, now)) || [];
  });
}

/** Full exports that ended between `prev` and `next` (one in its dialog is told there). */
export function exportNotices(prev: BackgroundExport[], next: BackgroundExport[], inDialog: string | null): BotNotice[] {
  return next.flatMap((x): BotNotice[] => {
    const was = prev.find((p) => p.id === x.id);
    if (was?.status !== "running" || x.status === "running" || x.id === inDialog) return [];
    if (x.status === "done")
      return [
        {
          key: `export:${x.id}`,
          tone: "success",
          text: `Exported ${formatCount(x.rows)} rows to ${x.fileName}`,
          detail: `From ${x.source}`,
          action: { label: "Show file", run: () => useExports.getState().reveal(x.id) },
        },
      ];
    return [{ key: `export:${x.id}`, tone: "error", text: `The export to ${x.fileName} failed`, detail: x.error ? clip(x.error) : undefined }];
  });
}

/** Loads that ended between `prev` and `next` (one in its dialog is told there). */
export function loadNotices(prev: BackgroundLoad[], next: BackgroundLoad[], inDialog: string | null): BotNotice[] {
  return next.flatMap((l): BotNotice[] => {
    const was = prev.find((p) => p.id === l.id);
    if (was?.status !== "running" || l.status === "running" || l.id === inDialog) return [];
    if (l.status === "done") return [{ key: `load:${l.id}`, tone: "success", text: `Loaded ${formatCount(l.done)} rows into ${l.table}`, detail: l.target }];
    return [{ key: `load:${l.id}`, tone: "error", text: `${l.label ?? `Load into ${l.table}`} failed`, detail: l.error ? clip(l.error) : undefined }];
  });
}

/**
 * Query runs of tabs not on screen (`shown`: in front of a pane) that ended between `prev` and `next`.
 * Query and table tabs only: the run's key is its tab's id. A run the user
 * stopped, and a refresh of one result (it keeps the run's own numbers),
 * aren't told.
 */
export function queryNotices(prev: Record<string, TabRun>, next: Record<string, TabRun>, tabs: Tab[], shown: string[]): BotNotice[] {
  const out: BotNotice[] = [];
  for (const [key, run] of Object.entries(next)) {
    const was = prev[key];
    if (run.running || !was?.running || was.refreshOf !== undefined || shown.includes(key) || run.finishedStatus === "cancelled") continue;
    const tab = tabs.find((t) => t.id === key);
    if (!tab || tab.notebook_id || tab.job_id) continue;
    const open = { label: "Open tab", run: () => useStore.getState().setActiveTab(tab.id) };
    if (run.finishedStatus === "error") {
      const err = run.statements.find((s) => s.error)?.error?.message;
      out.push({ key: `query:${key}:${run.startedAt}`, tone: "error", text: `The query in "${tab.title}" failed`, detail: err ? clip(err) : undefined, action: open });
      continue;
    }
    const rows = Math.max(-1, ...run.statements.map((s) => s.result?.total_rows ?? -1));
    const took = run.durationMs != null ? formatDuration(run.durationMs) : null;
    const detail = [rows >= 0 ? `${formatCount(rows)} rows` : null, took].filter(Boolean).join(" · ") || undefined;
    out.push({ key: `query:${key}:${run.startedAt}`, tone: "success", text: `The query in "${tab.title}" finished`, detail, action: open });
  }
  return out;
}

/** Calls `tell` with each notice from now on, until the returned function is called. */
export function watchBotNotices(tell: (n: BotNotice) => void): () => void {
  const each = (ns: BotNotice[]) => ns.forEach(tell);
  const offs = [
    useJobs.subscribe((s, p) => {
      if (s.runs !== p.runs) each(jobNotices(p.runs, s.runs, s.jobs, s.barDismissed));
      if (s.elsewhere !== p.elsewhere) each(runnerNotices(p.elsewhere, s.elsewhere, s.jobs));
    }),
    useExports.subscribe((s, p) => s.items !== p.items && each(exportNotices(p.items, s.items, s.inDialog))),
    useLoads.subscribe((s, p) => s.items !== p.items && each(loadNotices(p.items, s.items, s.inDialog))),
    useStore.subscribe((s, p) => s.runs !== p.runs && each(queryNotices(p.runs, s.runs, s.tabs, shownTabs(s)))),
  ];
  return () => offs.forEach((off) => off());
}
