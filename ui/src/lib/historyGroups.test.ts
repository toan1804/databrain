import { describe, expect, it } from "vitest";
import type { HistoryEntry } from "./types";
import { foldHistory, groupRunConnection, groupsToFetch } from "./historyGroups";

const e = (id: number, sql: string, connection_id: string | null, group_id: string | null = null, group_join = false): HistoryEntry => ({
  id,
  origin: "user",
  connection_id,
  connection_name: connection_id,
  sql,
  started_at: id,
  duration_ms: 1,
  rows: 1,
  status: "success",
  error: null,
  output_handle: null,
  result_id: null,
  group_id,
  group_join,
});

// Written in order: part o, part c, then the join (the latest).
const o = e(10, "select * from orders", "sales", "j:0");
const c = e(11, "select * from customers", "crm", "j:0");
const join = e(12, "with o as (@sales …), c as (@crm …) select …", "results", "j:0", true);
const plain = e(13, "select 1", "sales");
const older = e(9, "select 2", "crm");

describe("History groups", () => {
  it("folds a combined statement's parts under its join, in run order, where the group first shows", () => {
    const rows = foldHistory([plain, join, c, o, older], {});
    expect(rows.map((r) => [r.entry.id, r.parts.map((p) => p.id)])).toEqual([
      [13, []],
      [12, [10, 11]],
      [9, []],
    ]);
  });

  it("completes a group whose join is on the page (a search matched the join only)", () => {
    const rows = foldHistory([plain, join, older], { "j:0": [o, c, join] });
    expect(rows.map((r) => [r.entry.id, r.parts.map((p) => p.id)])).toEqual([
      [13, []],
      [12, [10, 11]],
      [9, []],
    ]);
    expect(groupsToFetch([plain, join, older], {})).toEqual(["j:0"]);
    expect(groupsToFetch([plain, join, older], { "j:0": [o, c, join] })).toEqual([]);
    expect(groupsToFetch([plain, older], {})).toEqual([]);
  });

  it("parts without their join on the page are each on their own: still running, the join deleted, or filtered out", () => {
    const rows = foldHistory([plain, c, o, older], { "j:0": [o, c, join] });
    expect(rows.map((r) => [r.entry.id, r.parts.length])).toEqual([
      [13, 0],
      [11, 0],
      [10, 0],
      [9, 0],
    ]);
    // Nothing to fold them under: nothing fetched.
    expect(groupsToFetch([plain, c, o], {})).toEqual([]);
  });

  it("a group split across pages is one row", () => {
    const rows = foldHistory([join, c, o], { "j:0": [o, c, join] });
    expect(rows).toHaveLength(1);
    expect(rows[0].parts).toHaveLength(2);
  });

  it("Run again opens the combined statement on its first part's connection that exists, else the join's", () => {
    const [row] = foldHistory([join, c, o], {});
    expect(groupRunConnection(row, () => true)).toBe("sales");
    expect(groupRunConnection(row, (id) => id === "crm")).toBe("crm");
    expect(groupRunConnection(row, (id) => id === "results")).toBe("results");
    expect(groupRunConnection(row, () => false)).toBeNull();
  });
});
