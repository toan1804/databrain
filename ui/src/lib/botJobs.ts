// Scheduled jobs that need the user, for the session bot (SessionBot.tsx):
// days of the last week a job never loaded (the Runs tab's banner, same
// rule: components/job/runDays.ts), the red dot while one is left, and the
// "While you were away" bubble for failures that ended while the window
// wasn't in front (or the app was closed: the background runner ran them).
import type { JobRun, JobSummary } from "./types";
import { dayLabel, lastDays, runDays } from "../components/job/runDays";
import { today } from "../components/job/runDate";
import type { BotNotice } from "./botNotices";

/** The days looked at: the Runs grid's default range. */
export const ATTENTION_DAYS = 7;

/** A day a job didn't load, and when its newest failure ended. */
export interface FailedDay {
  day: string;
  at: number;
}

export interface JobAttention {
  jobId: string;
  name: string;
  /** Oldest first. */
  days: FailedDay[];
  /** The newest failure's message (its run's, else its first failed step's). */
  error: string | null;
}

/** Days the user said they know about, by job: day → when they said it. */
export type Dismissed = Record<string, Record<string, number>>;

/** A job that runs without the user: on a schedule, or after another job. */
export const isScheduled = (j: Pick<JobSummary, "schedule">): boolean => j.schedule.enabled || !!j.schedule.after_jobs?.length;

const endOf = (r: JobRun) => r.finished_at ?? r.started_at;

/**
 * The days of the last {@link ATTENTION_DAYS} that `runs` (newest first or
 * not) left unloaded, or null: those the Runs banner lists (a failed or
 * stopped run to resume), so the dot goes when the banner does.
 */
export function jobAttention(job: { id: string; name: string }, stepIds: string[], runs: JobRun[], now = new Date()): JobAttention | null {
  const days = runDays(runs, stepIds, lastDays(ATTENTION_DAYS, today(now))).filter((d) => d.failed && d.resume);
  if (!days.length) return null;
  let newest: JobRun | null = null;
  const failed = days.map((d) => {
    const bad = d.runs.filter((r) => r.status === "error" || r.status === "cancelled");
    for (const r of bad) if (!newest || endOf(r) > endOf(newest)) newest = r;
    return { day: d.day, at: Math.max(0, ...bad.map(endOf)) };
  });
  const last = newest as JobRun | null;
  const error = last ? (last.error ?? last.nodes.find((n) => n.error)?.error ?? null) : null;
  return { jobId: job.id, name: job.name, days: failed, error };
}

/** `list` without the days the user dismissed (a day that failed again since is back), newest failure first. */
export function shownAttention(list: JobAttention[], dismissed: Dismissed): JobAttention[] {
  return list
    .map((a) => ({ ...a, days: a.days.filter((d) => !(dismissed[a.jobId]?.[d.day] >= d.at)) }))
    .filter((a) => a.days.length)
    .sort((a, b) => lastFailure(b) - lastFailure(a));
}

const lastFailure = (a: JobAttention) => Math.max(0, ...a.days.map((d) => d.at));

/** "Dec 14", "Dec 13 and Dec 14", "Dec 12, Dec 13 and Dec 14". */
export function dayList(days: FailedDay[]): string {
  const names = days.map((d) => dayLabel(d.day));
  return names.length > 1 ? `${names.slice(0, -1).join(", ")} and ${names[names.length - 1]}` : (names[0] ?? "");
}

/** "2 days not loaded" / "Dec 14 not loaded". */
export function attentionLine(a: JobAttention): string {
  return a.days.length === 1 ? `${dayLabel(a.days[0].day)} not loaded` : `${a.days.length} days not loaded`;
}

/** The bot's tooltip while jobs need the user. */
export function attentionTitle(list: JobAttention[]): string | null {
  if (!list.length) return null;
  return list.length === 1 ? `${list[0].name} needs you: ${attentionLine(list[0])}` : `${list.length} jobs need you`;
}

/**
 * The bubble for the days of `list` that failed after `since` and still
 * need the user (null: none). `open` opens a job's tab, `showAll` the bot's card.
 */
export function awayNotice(list: JobAttention[], since: number, open: (a: JobAttention) => void, showAll: () => void): BotNotice | null {
  const failed = list
    .map((a) => ({ ...a, days: a.days.filter((d) => d.at > since) }))
    .filter((a) => a.days.length)
    .sort((a, b) => lastFailure(b) - lastFailure(a));
  if (!failed.length) return null;
  const base = { key: `away:${since}`, tone: "error" as const, kicker: "While you were away" };
  const first = failed[0];
  if (failed.length === 1) {
    const one = first.days.length === 1;
    return {
      ...base,
      text: one ? `${first.name} failed` : `${first.name} failed on ${first.days.length} days`,
      detail: `${dayList(first.days)} ${one ? "isn't" : "aren't"} loaded`,
      action: { label: "Open", run: () => open(first) },
    };
  }
  return {
    ...base,
    text: `${failed.length} jobs failed`,
    detail: failed.map((a) => (a.days.length > 1 ? `${a.name} (${a.days.length} days)` : a.name)).join(", "),
    action: { label: `Open ${first.name}`, run: () => open(first) },
    more: { label: "Show all", run: showAll },
  };
}

/** `dismissed` with `a`'s days added (at `now`), keeping only days still looked at. */
export function dismissDays(dismissed: Dismissed, a: JobAttention, now = Date.now(), date = new Date(now)): Dismissed {
  const keep = new Set(lastDays(ATTENTION_DAYS, today(date)));
  const out: Dismissed = {};
  for (const [job, days] of Object.entries({ ...dismissed, [a.jobId]: { ...dismissed[a.jobId], ...Object.fromEntries(a.days.map((d) => [d.day, now])) } })) {
    const kept = Object.fromEntries(Object.entries(days).filter(([d]) => keep.has(d)));
    if (Object.keys(kept).length) out[job] = kept;
  }
  return out;
}

export const isDismissed = (v: unknown): v is Dismissed =>
  !!v &&
  typeof v === "object" &&
  !Array.isArray(v) &&
  Object.values(v).every((d) => !!d && typeof d === "object" && !Array.isArray(d) && Object.values(d).every((t) => typeof t === "number"));
