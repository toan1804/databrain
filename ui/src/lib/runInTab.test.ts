import { describe, expect, it } from "vitest";
import type { CombinedStatementView } from "./bindings/CombinedStatementView";
import type { EnvTag } from "./bindings/EnvTag";
import { runInTabPlan } from "./runInTab";

const conn = (name: string, env: EnvTag = "dev") => ({ id: `id-${name}`, name, kind: "postgres" as const, env, read_only: false, color: null });

/** `code`'s one combined statement from `from` to `to`, its parts on `parts`' connections (null: unknown). */
const stmt = (from: number, to: number, parts: (ReturnType<typeof conn> | null)[], extra: Partial<CombinedStatementView> = {}): CombinedStatementView => ({
  start: from,
  end: to,
  parts: parts.map((c, i) => ({
    name: `p${i}`,
    reference: c?.name ?? "nope",
    body_start: 0,
    body_end: 0,
    inner_start: 0,
    inner_end: 0,
    sql: "select 1",
    connection: c,
    unknown: c ? null : 'no connection named "nope"',
  })),
  error: null,
  loose: false,
  ...extra,
});

const q = 'with a as (@"Sales" select 1), b as (@crm select 2) select * from a, b';

describe("Run in tab", () => {
  it("runs one combined query at once, a final ; and spaces allowed", () => {
    expect(runInTabPlan(q, [stmt(0, q.length, [conn("Sales"), conn("crm")])])).toEqual({ run: true });
    const withSemi = `\n  ${q};\n`;
    expect(runInTabPlan(withSemi, [stmt(3, 3 + q.length, [conn("Sales")])])).toEqual({ run: true });
  });

  it("only opens it when a part is on a production connection, naming it", () => {
    const p = runInTabPlan(q, [stmt(0, q.length, [conn("Sales", "prod"), conn("crm")])]);
    expect(p.run).toBe(false);
    expect(!p.run && p.why).toContain('"Sales", a production connection');
  });

  it("only opens it with other SQL in the block (it would run on the tab's connection)", () => {
    const code = `delete from orders;\n${q}`;
    const p = runInTabPlan(code, [stmt(20, code.length, [conn("Sales")])]);
    expect(p.run).toBe(false);
    expect(!p.run && p.why).toContain("SQL besides the combined query");
  });

  it("only opens it when it isn't one readable combined query", () => {
    expect(runInTabPlan(q, []).run).toBe(false);
    expect(runInTabPlan(`${q}; ${q}`, [stmt(0, q.length, [conn("Sales")]), stmt(q.length + 2, 2 * q.length + 2, [conn("Sales")])]).run).toBe(false);
    const loose = runInTabPlan(q, [stmt(0, q.length, [], { loose: true })]);
    expect(!loose.run && loose.why).toContain("isn't a combined query");
    const broken = runInTabPlan(q, [stmt(0, q.length, [conn("Sales")], { error: { message: "part `a` isn't closed", position: 3 } })]);
    expect(!broken.run && broken.why).toContain("part `a` isn't closed");
    const unknown = runInTabPlan(q, [stmt(0, q.length, [conn("Sales"), null])]);
    expect(!unknown.run && unknown.why).toBe('no connection named "nope"');
  });

  it("lets comments around it be, but not SQL hidden next to one", () => {
    const code = `-- revenue by region\n/* both shops */\n${q};\n-- done`;
    const at = code.indexOf("with");
    expect(runInTabPlan(code, [stmt(at, at + q.length, [conn("Sales")])])).toEqual({ run: true });
    const hidden = `/* x */ drop table t; -- y\n${q}`;
    const h = hidden.indexOf("with");
    expect(runInTabPlan(hidden, [stmt(h, h + q.length, [conn("Sales")])]).run).toBe(false);
  });

  it("reads the statement's place in UTF-16, as the backend gives it", () => {
    // "😀" is two UTF-16 units: read in code points, the statement would
    // start one unit early and its first character would count as outside SQL.
    const code = `select '😀';\n${q}`;
    const at = code.length - q.length;
    expect(runInTabPlan(code, [stmt(at, code.length, [conn("Sales")])]).run).toBe(false);
    const solo = `/* 😀 */ ${q}`;
    expect(runInTabPlan(solo, [stmt(solo.length - q.length, solo.length, [conn("Sales")])])).toEqual({ run: true });
  });
});
