import { beforeEach, describe, expect, it, vi } from "vitest";
import { CompletionContext } from "@codemirror/autocomplete";
import { EditorState } from "@codemirror/state";
import type { CombinedStatementView } from "./lib/bindings/CombinedStatementView";
import type { DbObject } from "./lib/types";

vi.stubGlobal("localStorage", { getItem: () => null, setItem: () => {}, removeItem: () => {} });

/** What the backend was asked: a server (`remote`), or only local (`local`). */
const asked = { remote: [] as string[], local: [] as string[] };
let kept: Record<string, string[]> = {};

vi.mock("./lib/api", () => ({
  isTauri: () => true,
  api: {
    completeTablesLocal: async (id: string, _s: string | null, q: string) => {
      asked.local.push(`tables ${id} ${q}`);
      return [] as DbObject[];
    },
    completeTables: async (id: string, _s: string | null, q: string) => {
      asked.remote.push(`tables ${id} ${q}`);
      return [{ schema: "public", name: "orders_remote", kind: "table" }];
    },
    completeColumnsLocal: async (id: string, _s: string, t: string) => {
      asked.local.push(`columns ${id} ${t}`);
      return id === "pg" && t === "orders" ? ["id", "total", "customer_id"] : null;
    },
    completeRoutinesLocal: async () => [],
    completeRoutines: async (id: string) => {
      asked.remote.push(`routines ${id}`);
      return [];
    },
    keptPartColumns: async (id: string, sql: string) => kept[`${id}|${sql}`] ?? [],
  },
}));

const state = {
  connections: [
    { id: "pg", name: "Sales PG", env: "prod", connected: true, config: { kind: "postgres", read_only: true, auth: { method: "password" } } },
    { id: "crm", name: "crm", env: "none", connected: false, config: { kind: "mysql", auth: { method: "password" } } },
    { id: "res", name: "Results", env: "none", connected: true, config: { kind: "duckdb", options: { databrain_results: "1" }, auth: { method: "none" } } },
  ],
  schemas: { pg: [{ name: "public", is_default: true }] } as Record<string, unknown>,
  objects: { "pg|public": [{ schema: "public", name: "orders", kind: "table" }] } as Record<string, DbObject[]>,
  columns: {} as Record<string, { name: string }[]>,
  outputs: [] as unknown[],
  sqlSnippets: [],
  loadSchemas: async (id: string) => {
    asked.remote.push(`schemas ${id}`);
    return [];
  },
  loadColumns: async (id: string, _s: string, t: string) => {
    asked.remote.push(`describe ${id} ${t}`);
    return [];
  },
};
vi.mock("./store", () => ({ useStore: Object.assign((f: (s: unknown) => unknown) => f(state), { getState: () => state, subscribe: () => () => {} }) }));

const { completionSource, partColumns, storeProvider } = await import("./components/sqlAssist");
const { combinedField, setCombined } = await import("./components/combinedExt");
const { selectListColumns } = await import("./lib/sqlComplete");

const DOC = 'with o as (@"Sales PG" select * from orders where total > 1), c(cid, nm) as (@crm select id, name from customers) select o.| from o join c on c.cid = o.customer_id';

/** The statement `combined_parts` gives for `doc` (parts `o` on pg, `c` on crm). */
function stmtOf(doc: string): CombinedStatementView {
  const part = (name: string, open: string, ref: string, conn: string, kind: string) => {
    const b = doc.indexOf(open);
    if (b < 0) return null;
    const e = doc.indexOf(")", doc.indexOf(" from ", b)) + 1;
    const inner = b + 1 + ref.length + 1;
    return {
      name,
      reference: ref,
      body_start: b,
      body_end: e,
      inner_start: inner - 1,
      inner_end: e - 1,
      sql: doc.slice(inner, e - 1).trim(),
      connection: { id: conn, name: conn, kind, env: "none", read_only: false, color: null },
      unknown: null,
    } as CombinedStatementView["parts"][number];
  };
  const parts = [part("o", '(@"Sales PG"', '@"Sales PG"', "pg", "postgres"), part("c", "(@crm", "@crm", "crm", "mysql")].filter((p) => p !== null);
  return { start: 0, end: doc.length, parts, error: null, loose: false };
}

/** The options at `|` in `sql` (in a tab on `tabConn`), as the editor asks. */
async function complete(sql: string, tabConn = "crm", stmt?: CombinedStatementView | null) {
  const pos = sql.indexOf("|");
  const doc = sql.replace("|", "");
  let s = EditorState.create({ doc, extensions: [combinedField] });
  if (stmt !== null) s = s.update({ effects: setCombined.of([stmt ?? stmtOf(doc)]) }).state;
  const r = await completionSource(() => tabConn, () => "tab1")(new CompletionContext(s, pos, true));
  return r?.options.map((o) => (typeof o.apply === "string" ? o.apply : o.label)) ?? [];
}

beforeEach(() => {
  asked.remote = [];
  asked.local = [];
  kept = {};
  state.outputs = [];
});

describe("completion in a combined query (docs/design/combined-phase3.md §4)", () => {
  it("offers the connections' names after AS (@, quoted when they need it", async () => {
    expect(await complete("with o as (@Sal|")).toEqual(['"Sales PG"']);
    expect(await complete('with o as (@"Sales P|')).toEqual(['"Sales PG"']);
    expect(await complete("with o as (@cr|")).toEqual(["crm"]);
    // SQL Server's variables aren't parts.
    expect(await complete("select @cr|", "crm", null)).not.toContain("crm");
  });

  it("inside a part: its own connection's tables, from the cache only", async () => {
    const opts = await complete('with o as (@"Sales PG" select * from ord|) select * from o');
    expect(opts.some((o) => o.startsWith("public.orders"))).toBe(true);
    expect(opts.some((o) => o.includes("orders_remote"))).toBe(false);
    expect(asked.remote).toEqual([]);
    // Its columns from the local index, never a describe.
    const cols = await complete('with o as (@"Sales PG" select * from orders where tot|) select * from o');
    expect(cols).toContain("total");
    expect(asked.remote).toEqual([]);
    // The same connection outside a combined query asks its server (it may).
    await complete("select * from ord|", "pg", null);
    expect(asked.remote).toContain("tables pg ord");
  });

  it("around the parts: each part's columns, and none of the parts' own tables", async () => {
    const opts = await complete(DOC);
    // `o` is `select * from orders`: the cached columns of orders.
    expect(opts).toEqual(expect.arrayContaining(["id", "total", "customer_id"]));
    // `c` names its columns.
    const c = await complete(DOC.replace("select o.|", "select c.|"));
    expect(c).toEqual(["cid", "nm"]);
    // Only the local Results connection, where this query runs, is asked; no part's server.
    expect(asked.remote.filter((a) => !a.endsWith(" res"))).toEqual([]);
  });

  it("takes a part's columns from its last output first, then the kept types, then its text", async () => {
    const doc = DOC.replace("|", "");
    const stmt = stmtOf(doc);
    const o = stmt.parts[0];
    expect(await partColumns(doc, stmt, o, "tab1")).toEqual(["id", "total", "customer_id"]);
    kept[`pg|${o.sql}`] = ["id", "total"];
    expect(await partColumns(doc, stmt, o, "tab1")).toEqual(["id", "total"]);
    state.outputs = [
      { handle: "r1", tab_id: "tab1", part: "o", connection_id: "pg", state: "live", created_at: 1, columns: [{ name: "old" }] },
      { handle: "r2", tab_id: "tab1", part: "o", connection_id: "pg", state: "live", created_at: 2, columns: [{ name: "id" }, { name: "x" }] },
      { handle: "r3", tab_id: "other", part: "o", connection_id: "pg", state: "live", created_at: 3, columns: [{ name: "not_mine" }] },
    ];
    expect(await partColumns(doc, stmt, o, "tab1")).toEqual(["id", "x"]);
  });

  it("reads a part's select list", () => {
    expect(selectListColumns("select id, total as t, o.customer_id, count(*) n, a + b from x", "postgres")).toEqual({ columns: ["id", "t", "customer_id", "n"] });
    expect(selectListColumns("select distinct `a b`, case when x then 1 end from t", "mysql")).toEqual({ columns: ["a b"] });
    expect(selectListColumns("select * from public.orders where x = ', y'", "postgres")).toEqual({ star: ["public", "orders"] });
    expect(selectListColumns("select * from a join b on true", "postgres")).toBeNull();
    expect(selectListColumns("select t.* from t", "postgres")).toBeNull();
    expect(selectListColumns("with x as (select q from z) select q, (select 1) as one from x", "postgres")).toEqual({ columns: ["q", "one"] });
  });

  it("asks a part's server nothing in the cache-only mode, and the connection's when live", async () => {
    const off = storeProvider("pg", undefined, { live: false })!;
    off.schemas();
    await off.searchTables("ord");
    await off.columns("public", "customers");
    await off.routines!(null, "fn");
    expect(asked.remote).toEqual([]);
    state.schemas = {};
    const on = storeProvider("pg")!;
    on.schemas();
    await on.searchTables("cust");
    expect(asked.remote).toEqual(expect.arrayContaining(["schemas pg", "tables pg cust"]));
    state.schemas = { pg: [{ name: "public", is_default: true }] };
  });
});
