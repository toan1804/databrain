import { describe, expect, it } from "vitest";
import type { SessionBrief } from "./bindings/SessionBrief";
import type { BriefTable } from "./bindings/BriefTable";
import type { Tab } from "../store/types";
import { botGreeting, botQuestions, botTarget, shortName, tableFacts } from "./sessionBot";

const table = (name: string, more: Partial<BriefTable> = {}): BriefTable => ({
  name,
  known: true,
  kind: "table",
  comment: null,
  row_estimate: null,
  notes: 0,
  written: false,
  last_used: null,
  ...more,
});

const brief = (more: Partial<SessionBrief> = {}): SessionBrief => ({
  connection_name: "shop",
  kind: "postgres",
  editor: [],
  recent: [],
  most_used: [],
  last_failure: null,
  indexed: true,
  ...more,
});

const NOW = 10_000_000;
const tab = (more: Partial<Tab> = {}): Tab => ({ id: "t1", title: "Query", sql: "select * from orders", connection_id: "c1", ...more });
const editorTarget = { tabId: "t1", connectionId: "c1", sql: "", editor: true };

describe("botTarget", () => {
  const kind = () => "postgres" as const;
  it("reads a query tab's SQL, the live text first", () => {
    expect(botTarget(tab(), kind)).toEqual({ tabId: "t1", connectionId: "c1", sql: "select * from orders", editor: true });
    expect(botTarget(tab(), kind, "select 1 from customers")?.sql).toBe("select 1 from customers");
  });

  it("reads the table a table or DDL tab shows", () => {
    expect(botTarget(tab({ table: { schema: "sales", name: "orders", kind: "table" } }), kind)).toEqual({
      tabId: "t1",
      connectionId: "c1",
      sql: "select * from sales.orders",
      editor: false,
    });
    expect(botTarget(tab({ ddl: { schema: "sales", name: "v", kind: "view" } }), kind)?.editor).toBe(false);
  });

  it("has nothing for tabs without a connection or SQL", () => {
    expect(botTarget(undefined, kind)).toBeNull();
    expect(botTarget(tab({ connection_id: null }), kind)).toBeNull();
    expect(botTarget(tab({ notebook_id: "n1" }), kind)).toBeNull();
    expect(botTarget(tab({ job_id: "j1" }), kind)).toBeNull();
    expect(botTarget(tab({ table: { schema: "s", name: "t", kind: "table" } }), () => undefined)).toBeNull();
  });
});

describe("botGreeting", () => {
  it("names the editor's tables, writes first", () => {
    expect(botGreeting(brief({ editor: [table("sales.orders")] }), NOW)).toBe("This editor reads orders.");
    expect(botGreeting(brief({ editor: [table("public.audit", { written: true }), table("sales.orders"), table("sales.customers")] }), NOW)).toBe(
      "This editor changes audit and reads orders and customers.",
    );
    const many = ["a", "b", "c", "d", "e"].map((n) => table(`s.${n}`));
    expect(botGreeting(brief({ editor: many }), NOW)).toBe("This editor reads a, b, c and 2 more.");
  });

  it("falls back to the last table used, then to a hint", () => {
    expect(botGreeting(brief({ recent: [table("sales.orders", { last_used: NOW - 5 * 60_000 })] }), NOW)).toBe("You last used orders 5m ago on shop.");
    expect(botGreeting(brief(), NOW)).toBe("Nothing run on shop yet. Write a query and I'll tell you about its tables.");
  });

  it("starts with the last failure", () => {
    const b = brief({ editor: [table("sales.orders")], last_failure: { sql: "select x", error: "no column x", at: NOW - 2 * 3_600_000 } });
    expect(botGreeting(b, NOW)).toBe("Your last run on shop failed 2h ago. This editor reads orders.");
  });
});

describe("tableFacts", () => {
  it("lists what is known, nothing made up", () => {
    expect(tableFacts(table("s.t"))).toBe("");
    expect(tableFacts(table("s.v", { kind: "materialized_view", row_estimate: 1234, notes: 2, comment: "Daily totals" }))).toBe(
      "materialized view · ~1,234 rows · 2 notes · Daily totals",
    );
    expect(tableFacts(table("t", { known: false }))).toBe("not in the explorer cache or knowledge index");
    expect(tableFacts(table("s.t", { row_estimate: -1 }))).toBe("");
  });

  it("short names drop the schema", () => {
    expect(shortName(table("db.sales.orders"))).toBe("orders");
    expect(shortName(table("orders"))).toBe("orders");
  });
});

describe("botQuestions", () => {
  it("asks about what the brief has, each question saying what it is about", () => {
    const b = brief({
      editor: [table("sales.orders")],
      recent: [table("sales.orders"), table("sales.customers")],
      last_failure: { sql: "select x from t", error: "column x does not exist", at: 0 },
    });
    const q = botQuestions(b, editorTarget);
    expect(q.map((x) => x.id)).toEqual(["failure", "editor", "recent"]);
    expect(q[0].message).toContain("select x from t");
    expect(q[0].message).toContain("column x does not exist");
    expect(q[1].message).toContain("sales.orders");
    expect(q[2].message).toContain("sales.customers");
    expect(q[2].message).not.toContain("sales.orders");
  });

  it("has none for an empty session, and names a table tab's question", () => {
    expect(botQuestions(brief(), editorTarget)).toEqual([]);
    expect(botQuestions(brief({ editor: [table("sales.orders")] }), { ...editorTarget, editor: false })[0].label).toBe("Explain this table");
  });
});
