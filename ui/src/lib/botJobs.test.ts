import { describe, expect, it, vi } from "vitest";
import type { JobRun } from "./types";
import type { JobSchedule } from "./bindings/JobSchedule";
import { ATTENTION_DAYS, attentionTitle, awayNotice, dayList, dismissDays, isDismissed, isScheduled, jobAttention, shownAttention, type JobAttention } from "./botJobs";

/** Noon, local time, on `day` of December 2026. */
const on = (day: number, hour = 12) => new Date(2026, 11, day, hour).getTime();
const NOW = new Date(2026, 11, 17, 15);
const JOB = { id: "j1", name: "job_a" };

let ids = 0;
function run(day: number, status: JobRun["status"], steps: Record<string, string>, error: string | null = null, hour = 12): JobRun {
  return {
    id: ++ids,
    job_id: "j1",
    trigger: "schedule",
    started_at: on(day, hour),
    finished_at: on(day, hour) + 60_000,
    status,
    error,
    nodes: Object.entries(steps).map(([node_id, s]) => ({
      node_id,
      name: node_id,
      status: s as JobRun["nodes"][number]["status"],
      finished_at: on(day, hour) + 60_000,
      duration_ms: 1,
      error: s === "error" ? `${node_id} broke` : null,
    })),
  };
}

describe("jobAttention", () => {
  it("lists the days of the last week a scheduled job didn't load, with the newest error", () => {
    const runs = [run(10, "error", { a: "error" }), run(13, "error", { a: "error" }), run(14, "error", { a: "success", b: "error" }, "b broke on Dec 14"), run(15, "success", { a: "success", b: "success" })];
    const a = jobAttention(JOB, ["a", "b"], runs, NOW)!;
    // Dec 10 is out of the 7 days (Dec 11 to 17).
    expect(a.days.map((d) => d.day)).toEqual(["2026-12-13", "2026-12-14"]);
    expect(a.days[1].at).toBe(on(14) + 60_000);
    expect(a.error).toBe("b broke on Dec 14");
    expect(a.name).toBe("job_a");
  });

  it("has nothing once each day is loaded again (a resume that worked)", () => {
    const runs = [run(13, "error", { a: "error" }, null, 6), run(13, "success", { a: "success" }, null, 9)];
    expect(jobAttention(JOB, ["a"], runs, NOW)).toBeNull();
    expect(jobAttention(JOB, ["a"], [], NOW)).toBeNull();
  });

  it("leaves out a day the Runs banner leaves out: no failed or stopped run to resume", () => {
    // The run ended well, but a step was skipped: the banner has no Resume for it, nor the dot.
    const runs = [run(15, "success", { a: "success", b: "skipped" })];
    expect(jobAttention(JOB, ["a", "b"], runs, NOW)).toBeNull();
  });

  it("takes a step's error when the run has none, and leaves out a day still running", () => {
    const runs = [run(16, "error", { a: "error" }), { ...run(17, "running", { a: "running" }), finished_at: null }];
    const a = jobAttention(JOB, ["a"], runs, NOW)!;
    expect(a.days.map((d) => d.day)).toEqual(["2026-12-16"]);
    expect(a.error).toBe("a broke");
  });
});

const att = (jobId: string, name: string, days: [string, number][]): JobAttention => ({ jobId, name, days: days.map(([day, at]) => ({ day, at })), error: null });

describe("shownAttention", () => {
  it("leaves out dismissed days until one fails again, newest failure first", () => {
    const list = [att("j1", "job_a", [["2026-12-13", 100], ["2026-12-14", 200]]), att("j2", "job_b", [["2026-12-15", 300]])];
    expect(shownAttention(list, {}).map((a) => a.name)).toEqual(["job_b", "job_a"]);
    const dismissed = { j1: { "2026-12-13": 150, "2026-12-14": 250 } };
    expect(shownAttention(list, dismissed).map((a) => a.name)).toEqual(["job_b"]);
    // Dec 14 failed again after it was dismissed: back, alone.
    const again = [att("j1", "job_a", [["2026-12-13", 100], ["2026-12-14", 400]])];
    expect(shownAttention(again, dismissed)[0].days.map((d) => d.day)).toEqual(["2026-12-14"]);
  });
});

describe("dismissDays", () => {
  it("adds the job's days and drops days out of the week", () => {
    const old = { j9: { "2026-12-01": 5 }, j1: { "2026-12-12": 6 } };
    const out = dismissDays(old, att("j1", "job_a", [["2026-12-13", 100]]), 1_000, NOW);
    expect(out).toEqual({ j1: { "2026-12-12": 6, "2026-12-13": 1_000 } });
    expect(isDismissed(out)).toBe(true);
    expect(isDismissed({ j1: { d: "x" } })).toBe(false);
    expect(isDismissed([])).toBe(false);
    expect(ATTENTION_DAYS).toBe(7);
  });
});

describe("awayNotice", () => {
  const list = [att("j1", "job_a", [["2026-12-13", 100], ["2026-12-14", 200]]), att("j2", "daily_sales", [["2026-12-14", 300]]), att("j3", "sync_crm", [["2026-12-12", 50]])];

  it("tells one job's failure since the user left, and Open opens it", () => {
    const open = vi.fn();
    const n = awayNotice(list.slice(0, 1), 50, open, vi.fn())!;
    expect(n).toMatchObject({ key: "away:50", tone: "error", kicker: "While you were away", text: "job_a failed on 2 days" });
    expect(n.detail).toBe(`${dayList(list[0].days)} aren't loaded`);
    expect(n.more).toBeUndefined();
    n.action!.run();
    expect(open).toHaveBeenCalledWith(expect.objectContaining({ jobId: "j1", name: "job_a" }));
    // Only the days that failed while the user was away: Dec 13 failed before (100 < 150).
    const later = awayNotice(list.slice(0, 1), 150, open, vi.fn())!;
    expect(later.text).toBe("job_a failed");
    expect(later.detail).toBe(`${dayList(list[0].days.slice(1))} isn't loaded`);
    const one = awayNotice([att("j2", "daily_sales", [["2026-12-14", 300]])], 150, open, vi.fn())!;
    expect(one.text).toBe("daily_sales failed");
    expect(one.detail).toMatch(/isn't loaded$/);
  });

  it("tells several jobs in one bubble: the newest opens directly, Show all opens the card", () => {
    const open = vi.fn();
    const all = vi.fn();
    const n = awayNotice(list, 80, open, all)!;
    // sync_crm failed before the user left (50 < 80): not told.
    expect(n.text).toBe("2 jobs failed");
    expect(n.detail).toBe("daily_sales, job_a (2 days)");
    expect(n.action!.label).toBe("Open daily_sales");
    n.action!.run();
    expect(open).toHaveBeenCalledWith(expect.objectContaining({ jobId: "j2" }));
    expect(n.more!.label).toBe("Show all");
    n.more!.run();
    expect(all).toHaveBeenCalled();
  });

  it("says nothing when nothing failed since", () => {
    expect(awayNotice(list, 1_000, vi.fn(), vi.fn())).toBeNull();
    expect(awayNotice([], 0, vi.fn(), vi.fn())).toBeNull();
  });
});

describe("isScheduled and attentionTitle", () => {
  it("counts jobs that run without the user", () => {
    const sched = (x: Partial<JobSchedule>) => ({ schedule: { enabled: false, mode: "daily", minutes: 0, at: "10:00", weekdays: [], ...x } as JobSchedule });
    expect(isScheduled(sched({ enabled: true }))).toBe(true);
    expect(isScheduled(sched({ after_jobs: ["j2"] }))).toBe(true);
    expect(isScheduled(sched({}))).toBe(false);
    expect(isScheduled(sched({ after_jobs: [] }))).toBe(false);
  });

  it("names the job, or counts them", () => {
    expect(attentionTitle([])).toBeNull();
    expect(attentionTitle([att("j1", "job_a", [["2026-12-13", 1], ["2026-12-14", 2]])])).toBe("job_a needs you: 2 days not loaded");
    expect(attentionTitle([att("j1", "a", [["2026-12-13", 1]]), att("j2", "b", [["2026-12-13", 1]])])).toBe("2 jobs need you");
  });
});
