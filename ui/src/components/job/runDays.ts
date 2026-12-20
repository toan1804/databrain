// A job's runs by the day they are for (Runs: one column per day, one row
// per step): which steps succeeded that day, which days were never loaded,
// and which run a day's Resume resumes.
import type { JobRun, NodeRunRecord } from "../../lib/types";
import { RUN_DATE, today } from "./runDate";

/** A step on a day: its record in the newest run of that day that ran it. */
export type DayCell = { record: NodeRunRecord; run: JobRun };

export type RunDay = {
  /** `2026-12-13`. */
  day: string;
  /** That day's runs, newest first. */
  runs: JobRun[];
  /** By step id; a step no run of that day ran has none. */
  cells: Map<string, DayCell>;
  /** A run for that day is running now. */
  running: boolean;
  /** Some step's newest outcome that day isn't a success (and nothing runs). */
  failed: boolean;
  /** The run Resume resumes for that day: its newest that failed or was stopped. */
  resume?: JobRun;
};

/** The day a run is for: its `:run_date`, else the day it started (here). */
export function runDay(r: JobRun): string {
  const d = r.params?.[RUN_DATE]?.value;
  return d && /^\d{4}-\d{2}-\d{2}$/.test(d) ? d : today(new Date(r.started_at));
}

/** The `n` days up to `last` (`2026-12-17`), oldest first. */
export function lastDays(n: number, last: string): string[] {
  const [y, m, d] = last.split("-").map(Number);
  return Array.from({ length: n }, (_, i) => today(new Date(y, m - 1, d - (n - 1 - i))));
}

/** A step outcome that leaves the day unfinished. */
const unfinished = (s: NodeRunRecord["status"]) => s !== "success" && s !== "running" && s !== "waiting" && s !== "pending";

/** `days` (oldest first) with the runs for each and their steps' outcomes. */
export function runDays(runs: JobRun[], stepIds: string[], days: string[]): RunDay[] {
  const byDay = new Map<string, JobRun[]>(days.map((d) => [d, []]));
  for (const r of runs) byDay.get(runDay(r))?.push(r);
  return days.map((day) => {
    const list = byDay.get(day)!.sort((a, b) => b.id - a.id);
    const cells = new Map<string, DayCell>();
    for (const id of stepIds) {
      for (const run of list) {
        const record = run.nodes.find((n) => n.node_id === id);
        if (record) {
          cells.set(id, { record, run });
          break;
        }
      }
    }
    const running = list.some((r) => r.status === "running");
    const failed = !running && [...cells.values()].some((c) => unfinished(c.record.status));
    const resume = failed ? list.find((r) => (r.status === "error" || r.status === "cancelled") && r.nodes.some((n) => n.status !== "success")) : undefined;
    return { day, runs: list, cells, running, failed, resume };
  });
}

/** "Dec 13" for `2026-12-13`. */
export function dayLabel(day: string): string {
  const [y, m, d] = day.split("-").map(Number);
  return new Date(y, m - 1, d).toLocaleDateString(undefined, { month: "short", day: "numeric" });
}

/** "Sat" for `2026-12-13`. */
export function weekdayLabel(day: string): string {
  const [y, m, d] = day.split("-").map(Number);
  return new Date(y, m - 1, d).toLocaleDateString(undefined, { weekday: "short" });
}
