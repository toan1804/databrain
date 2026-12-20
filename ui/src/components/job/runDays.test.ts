import { describe, expect, it } from "vitest";
import type { JobRun, NodeRunRecord } from "../../lib/types";
import { lastDays, runDay, runDays } from "./runDays";

const rec = (node_id: string, status: NodeRunRecord["status"]): NodeRunRecord => ({ node_id, name: node_id, status, finished_at: 1, duration_ms: 1 });
const run = (id: number, day: string | null, status: JobRun["status"], nodes: NodeRunRecord[], started_at = 0): JobRun =>
  ({ id, job_id: "j", trigger: "schedule", started_at, status, nodes, params: day ? { run_date: { value: day, raw: false } } : {} }) as JobRun;

describe("runs by day", () => {
  it("lists the days up to the last one, across a month's end", () => {
    expect(lastDays(3, "2026-12-01")).toEqual(["2026-11-29", "2026-11-30", "2026-12-01"]);
    expect(lastDays(1, "2026-12-17")).toEqual(["2026-12-17"]);
  });

  it("a run is for its :run_date, else the day it started", () => {
    expect(runDay(run(1, "2026-12-13", "success", []))).toBe("2026-12-13");
    expect(runDay(run(1, null, "success", [], new Date(2026, 11, 14, 9).getTime()))).toBe("2026-12-14");
  });

  it("each step's cell is its newest outcome that day; a resume that fixed it makes the day done", () => {
    const failed = run(1, "2026-12-13", "error", [rec("a", "success"), rec("b", "error"), rec("c", "skipped")]);
    const [day] = runDays([failed], ["a", "b", "c"], ["2026-12-13"]);
    expect([day.failed, day.resume?.id]).toEqual([true, 1]);
    // The resume ran only b and c: a keeps its first outcome.
    const resumed = run(2, "2026-12-13", "success", [rec("b", "success"), rec("c", "success")]);
    const [after] = runDays([resumed, failed], ["a", "b", "c"], ["2026-12-13"]);
    expect([...after.cells].map(([id, c]) => [id, c.run.id, c.record.status])).toEqual([
      ["a", 1, "success"],
      ["b", 2, "success"],
      ["c", 2, "success"],
    ]);
    expect([after.failed, after.resume]).toEqual([false, undefined]);
  });

  it("a resume that failed again is the one to resume; a running day isn't failed", () => {
    const first = run(1, "2026-12-13", "error", [rec("a", "error")]);
    const again = run(2, "2026-12-13", "error", [rec("a", "error")]);
    expect(runDays([first, again], ["a"], ["2026-12-13"])[0].resume?.id).toBe(2);
    const now = run(3, "2026-12-13", "running", [rec("a", "running")]);
    const [day] = runDays([first, again, now], ["a"], ["2026-12-13"]);
    expect([day.running, day.failed, day.resume]).toEqual([true, false, undefined]);
  });

  it("days without runs are empty, runs for other days are left out, a stopped run counts as not loaded", () => {
    const days = runDays([run(1, "2026-11-01", "error", [rec("a", "error")]), run(2, "2026-12-14", "cancelled", [rec("a", "cancelled")])], ["a"], ["2026-12-13", "2026-12-14"]);
    expect(days.map((d) => [d.day, d.runs.length, d.cells.size, d.failed])).toEqual([
      ["2026-12-13", 0, 0, false],
      ["2026-12-14", 1, 1, true],
    ]);
  });
});
