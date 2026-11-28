import { describe, expect, it } from "vitest";
import type { CombinedStatementView } from "./bindings/CombinedStatementView";
import { aiAllows, ghostScope, statementRefusal, textRefusal } from "./combinedAi";
import { ghostWindow } from "./ghostText";

// with a as (@shop select 1), p as (@payroll select 2) select * from a, p
//           ^10           ^24   ^31              ^48    ^54
const doc = "select 0;\nwith a as (@shop select 1), p as (@payroll select 2) select * from a, p;\nselect 3";
const at = (s: string) => doc.indexOf(s);
function part(name: string, conn: string | null, body: string) {
  const b = at(body);
  return {
    name,
    reference: conn ?? "nobody",
    body_start: b,
    body_end: b + body.length,
    inner_start: b + 2 + (conn ?? "nobody").length,
    inner_end: b + body.length - 1,
    sql: body.slice(2 + (conn ?? "nobody").length, -1).trim(),
    connection: conn ? { id: conn, name: conn, kind: "postgres" as const, env: "dev" as const, read_only: false, color: null } : null,
    unknown: conn ? null : 'no connection named "nobody"',
  };
}
const stmt = (parts: ReturnType<typeof part>[], extra: Partial<CombinedStatementView> = {}): CombinedStatementView => ({
  start: at("with a"),
  end: at(";\nselect 3"),
  parts,
  error: null,
  loose: false,
  ...extra,
});
const both = stmt([part("a", "shop", "(@shop select 1)"), part("p", "payroll", "(@payroll select 2)")]);
const allows = (id: string) => id !== "payroll";

describe("which connections let the AI see a part", () => {
  it("the AI switch, then the allowed providers", () => {
    expect(aiAllows({ ai_policy: { ai_enabled: true, allowed_providers: [] } }, "p1")).toBe(true);
    expect(aiAllows({ ai_policy: { ai_enabled: false } }, "p1")).toBe(false);
    expect(aiAllows({ ai_policy: { ai_enabled: true, allowed_providers: ["local"] } }, "cloud")).toBe(false);
    expect(aiAllows({ ai_policy: { ai_enabled: true, allowed_providers: ["local"] } }, "local")).toBe(true);
    expect(aiAllows(undefined, "p1")).toBe(false);
  });

  it("a statement passes when it reads as one and every part's connection allows it", () => {
    expect(statementRefusal(both, () => true)).toBeNull();
    expect(statementRefusal(both, allows)).toContain("doesn't allow the AI");
    expect(statementRefusal(stmt([part("a", null, "(@shop select 1)")]), () => true)).toContain("can't be read");
    expect(statementRefusal(stmt([], { error: { message: "not closed", position: 0 } }), () => true)).toContain("can't be read");
    expect(statementRefusal(stmt([], { loose: true }), () => true)).toContain("without the statement's start");
  });
});

describe("ghost text in a text with combined statements", () => {
  const scope = (pos: number, ok = allows) => ghostScope([both], pos, doc.length, "tab", ok);

  it("inside a part: the part's own text, on its connection", () => {
    const pos = at("select 1") + 6;
    const s = scope(pos);
    expect(s).toEqual({ from: part("a", "shop", "(@shop select 1)").inner_start, to: at("1)") + 1, connectionId: "shop" });
    if ("off" in s) throw new Error("off");
    expect(ghostWindow(doc, pos, s)).toEqual({ prefix: " select", suffix: " 1" });
  });

  it("inside a part on a closed connection, or in its @name: nothing is sent", () => {
    expect(scope(at("select 2") + 3)).toEqual({ off: expect.stringContaining("this part's connection doesn't allow the AI") });
    expect(scope(at("@shop") + 2)).toEqual({ off: expect.stringContaining("connection name") });
  });

  it("in the outer query: the whole statement, only when every part allows the AI", () => {
    const pos = at("from a, p");
    expect(scope(pos)).toEqual({ off: expect.stringContaining("this combined statement has a part") });
    expect(scope(pos, () => true)).toEqual({ from: both.start, to: both.end, connectionId: "tab" });
  });

  it("outside combined statements: the window stops at them", () => {
    expect(scope(3)).toEqual({ from: 0, to: both.start, connectionId: "tab" });
    expect(scope(doc.length)).toEqual({ from: both.end, to: doc.length, connectionId: "tab" });
    const w = ghostWindow(doc, doc.length, { from: both.end, to: doc.length });
    expect(w.prefix).toBe(";\nselect 3");
  });

  it("a statement that can't be read, or holds a part without its WITH: nothing is sent", () => {
    expect(ghostScope([{ ...both, error: { message: "x", position: 0 } }], at("select 1"), doc.length, "tab", () => true)).toHaveProperty("off");
    expect(ghostScope([{ ...both, parts: [], loose: true }], at("from a"), doc.length, "tab", () => true)).toHaveProperty("off");
  });

  it("an outer query too long before the cursor to hold its WITH: nothing is sent", () => {
    const long = { ...both, end: both.start + 5000 };
    expect(ghostScope([long], both.start + 4500, both.start + 5000, "tab", () => true)).toEqual({ off: expect.stringContaining("too long") });
  });
});

describe("editor text sent to the assistant", () => {
  const partsOf = async (t: string) => (t === doc ? [both] : t.includes("@") ? [{ ...both, start: 0, end: t.length }] : []);

  it("is refused when a combined statement in it has a closed part", async () => {
    expect(await textRefusal(doc, partsOf, allows)).toContain("doesn't allow the AI");
    expect(await textRefusal(doc, partsOf, () => true)).toBeNull();
    expect(await textRefusal("select 1", partsOf, allows)).toBeNull();
  });

  it("a selection is checked where it is in the editor", async () => {
    const sel = (s: string) => ({ doc, from: at(s), to: at(s) + s.length });
    expect(await textRefusal("select 2", partsOf, allows, sel("select 2"))).toContain("doesn't allow the AI");
    expect(await textRefusal("select 1", partsOf, allows, sel("select 1"))).toBeNull();
    expect(await textRefusal("select 0", partsOf, allows, sel("select 0"))).toBeNull();
    expect(await textRefusal("select * from a, p", partsOf, allows, sel("select * from a, p"))).toContain("doesn't allow the AI");
  });
});
