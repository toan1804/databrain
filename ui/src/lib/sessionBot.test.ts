import { describe, expect, it } from "vitest";
import type { SessionBrief } from "./bindings/SessionBrief";
import type { BriefTable } from "./bindings/BriefTable";
import type { Tab } from "../store/types";
import { BIG_READ_ROWS, botGreeting, botQuestions, botTarget, narrowsRead, shortName, tableFacts } from "./sessionBot";

const table = (name: string, more: Partial<BriefTable> = {}): BriefTable => ({
  name,
  known: true,
  missing: false,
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
  const q = (sql: string) => ({ sql, editor: true });
  const failed = { sql: "select x", error: "no column x", at: NOW - 2 * 3_600_000 };

  it("says nothing when there is nothing worth saying: the card lists the tables", () => {
    expect(botGreeting(brief({ editor: [table("sales.orders", { row_estimate: 3000 })] }), q("select * from sales.orders"), NOW)).toBeNull();
    expect(botGreeting(brief({ recent: [table("sales.orders", { last_used: NOW - 5 * 60_000 })] }), q(""), NOW)).toBeNull();
    expect(botGreeting(brief({ most_used: [{ table: "sales.orders", queries: 3, days: 1, last_seen: 0 }] }), q(""), NOW)).toBeNull();
  });

  it("gives a hint when the card would be empty", () => {
    expect(botGreeting(brief(), q(""), NOW)).toBe("Nothing run on shop yet. Write a query and I'll tell you about its tables.");
  });

  it("starts with the last failure, before anything else", () => {
    const b = brief({ editor: [table("sales.orders", { written: true }), table("sales.custmers", { known: false, missing: true })], last_failure: failed });
    expect(botGreeting(b, q("insert into sales.orders select * from sales.custmers"), NOW)).toBe(
      "Your last run on shop failed 2h ago: the error is below, and Ask AI can explain it.",
    );
  });

  it("warns when the query changes a table, naming it and its size only when it is the one", () => {
    const writes = brief({ editor: [table("public.audit", { written: true, row_estimate: 3000 }), table("sales.orders", { row_estimate: 5_000_000 })] });
    expect(botGreeting(writes, q("insert into audit select * from orders"), NOW)).toBe("Careful: this query changes audit on shop (the table has ~3,000 rows).");
    expect(botGreeting(brief({ editor: [table("s.a", { written: true, row_estimate: -1 })] }), q("delete from a"), NOW)).toBe("Careful: this query changes a on shop.");
    // UPDATE … FROM and MERGE … USING: the brief marks the joined table written too, so no names.
    const joined = brief({ editor: [table("s.orders", { written: true, row_estimate: 10 }), table("s.customers", { written: true })] });
    expect(botGreeting(joined, q("update orders set x = 1 from customers where customers.id = orders.cid"), NOW)).toBe("Careful: this query changes data on shop.");
  });

  it("names a table its listed schema doesn't have, and nothing the brief can't tell", () => {
    const typo = [table("sales.orders"), table("sales.custmers", { known: false, missing: true })];
    expect(botGreeting(brief({ editor: typo }), q("select * from sales.orders join sales.custmers using (id)"), NOW)).toBe(
      "I can't find sales.custmers on shop. A typo, or a new table? Refresh the explorer to check.",
    );
    const two = [table("s.a", { known: false, missing: true }), table("s.b", { known: false, missing: true })];
    expect(botGreeting(brief({ editor: two }), q("select * from s.a, s.b"), NOW)).toBe("I can't find s.a and s.b on shop. Typos, or new tables? Refresh the explorer to check.");
    // Unknown but not missing (a table function, a schema never listed, no schema): quiet.
    const unsure = [table("generate_series", { known: false }), table("crm.leads", { known: false }), table("pg_stat_activity", { known: false })];
    expect(botGreeting(brief({ editor: unsure }), q("select * from generate_series(1, 3), crm.leads, pg_stat_activity"), NOW)).toBeNull();
  });

  it("warns about a big table read whole, not when the query narrows it or in a table tab", () => {
    const b = brief({ editor: [table("sales.orders", { row_estimate: 12_000_000 })] });
    const whole = "orders has ~12,000,000 rows, and this query has no WHERE or LIMIT: it may read every row.";
    expect(botGreeting(b, q("select * from sales.orders"), NOW)).toBe(whole);
    expect(botGreeting(b, q("select * from sales.orders -- where id = 1\n"), NOW)).toBe(whole);
    expect(botGreeting(b, q("select 'where' as w from sales.orders"), NOW)).toBe(whole);
    expect(botGreeting(b, q('select "limit" from sales.orders'), NOW)).toBe(whole);
    for (const sql of ["select * from sales.orders where id = 1", "select * from sales.orders limit 10", "select top 10 * from sales.orders", "select * from sales.orders fetch first 5 rows only", "select * from sales.orders tablesample system (1)", "select * from sales.orders prewhere day = today()", "explain select * from sales.orders", "EXPLAIN ANALYZE select * from sales.orders"])
      expect(botGreeting(b, q(sql), NOW), sql).toBeNull();
    expect(botGreeting(brief({ editor: [table("sales.orders", { row_estimate: BIG_READ_ROWS - 1 })] }), q("select * from sales.orders"), NOW)).toBeNull();
    expect(botGreeting(b, { sql: "select * from sales.orders", editor: false }, NOW)).toBeNull();
    // Not SQL: its filters aren't words to look for.
    const mongo = brief({ kind: "mongodb", editor: [table("shop.orders", { row_estimate: 12_000_000 })] });
    expect(botGreeting(mongo, q('db.orders.find({ status: "paid" })'), NOW)).toBeNull();
  });

  it("points to a table's notes", () => {
    expect(botGreeting(brief({ editor: [table("sales.orders", { notes: 1 })] }), q("select * from orders limit 5"), NOW)).toBe(
      "orders has 1 note in the knowledge index. Worth a read: AI panel → Knowledge.",
    );
    expect(botGreeting(brief({ editor: [table("s.a", { notes: 2 }), table("s.b", { notes: 3 })] }), q("select * from a, b where 1=1"), NOW)).toBe(
      "a and b have notes in the knowledge index. Worth a read: AI panel → Knowledge.",
    );
  });
});

describe("narrowsRead", () => {
  it("reads the SQL as code: not in strings, comments or quoted names", () => {
    expect(narrowsRead("select * from t WHERE x = 1")).toBe(true);
    expect(narrowsRead("select * from t\nlimit 5")).toBe(true);
    expect(narrowsRead("select * from t /* where */")).toBe(false);
    expect(narrowsRead("select `limit` from t", "mysql")).toBe(false);
    expect(narrowsRead("select [top] from t", "sqlserver")).toBe(false);
    expect(narrowsRead("select $$ where $$ from t", "postgres")).toBe(false);
    expect(narrowsRead("select wherever from t")).toBe(false);
    expect(narrowsRead(`select "where", "it's" from t`, "postgres")).toBe(false);
    expect(narrowsRead("select 'it''s' from t where x", "postgres")).toBe(true);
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
