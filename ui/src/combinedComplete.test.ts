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
  // Any other command counts as asking the server (e.g. table_layout, package_members).
  api: new Proxy({} as Record<string, unknown>, {
    get: (t, k: string) =>
      t[k] ??
      (async () => {
        asked.remote.push(String(k));
        return [];
      }),
    set: (t, k: string, v) => ((t[k] = v), true),
  }),
}));
const apiCalls = {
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
};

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

Object.assign((await import("./lib/api")).api, apiCalls);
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
    const o = stmtOf(doc).parts[0];
    const head = doc.slice(0, o.body_start);
    expect(await partColumns(head, o, "tab1")).toEqual(["id", "total", "customer_id"]);
    kept[`pg|${o.sql}`] = ["id", "total"];
    expect(await partColumns(head, o, "tab1")).toEqual(["id", "total"]);
    const out = (handle: string, tab: string, at: number, sql: string, cols: string[]) => ({ handle, tab_id: tab, part: "o", connection_id: "pg", state: "live", created_at: at, sql, columns: cols.map((name) => ({ name })) });
    state.outputs = [
      out("r1", "tab1", 1, o.sql, ["old"]),
      out("r2", "tab1", 2, o.sql, ["id", "x"]),
      out("r3", "other", 3, o.sql, ["not_mine"]),
      // Pushdown's read (only the columns a query used), and an older SQL's: neither stands for it.
      out("r4", "tab1", 4, `SELECT "id" FROM (${o.sql}) databrain_part`, ["id"]),
      out("r5", "tab1", 5, "select id from orders", ["id"]),
    ];
    expect(await partColumns(head, o, "tab1")).toEqual(["id", "x"]);
    // The CTE's own column list comes first, whatever its head says around it.
    expect(await partColumns("with c (a, b) using key (a) as materialized ", { ...o, name: "c" }, "tab1")).toEqual(["a", "b"]);
  });

  it("replaces the closing quote the editor added, and offers no names in strings, comments or generated columns", async () => {
    const sql = 'with o as (@"Sal|")';
    const doc = sql.replace("|", "");
    const s = EditorState.create({ doc, extensions: [combinedField] });
    const r = await completionSource(() => "crm", () => "tab1")(new CompletionContext(s, sql.indexOf("|"), true));
    expect([r?.from, r?.to]).toEqual([doc.indexOf('"'), doc.indexOf('")') + 1]);
    for (const q of ["select 'x as (@cr|", "-- with o as (@cr|", "create table t (a int generated always as (@cr|"]) {
      expect(await complete(q, "pg", null), q).not.toContain("crm");
    }
    // A CTE with a column list, written tight, or named `always`.
    expect(await complete("with c(a, b) as (@cr|", "pg", null)).toContain("crm");
    expect(await complete("with c(a)as (@cr|", "pg", null)).toContain("crm");
    expect(await complete("with always as (@cr|", "pg", null)).toContain("crm");
    // A long comment with an apostrophe before it doesn't hide them.
    expect(await complete(`-- ${"Don't ".repeat(80)}\nwith o as (@cr|`, "pg", null)).toContain("crm");
  });

  it("keeps a part's end before text typed right after it, and completes around it", async () => {
    const doc = 'with o as (@"Sales PG" select * from orders) select * from o';
    let s = EditorState.create({ doc, extensions: [combinedField] });
    s = s.update({ effects: setCombined.of([{ ...stmtOf(doc), parts: stmtOf(doc).parts.filter((p) => p.name === "o") }]) }).state;
    const after = doc.indexOf(") select") + 1;
    s = s.update({ changes: { from: after, insert: ", x as (select o." } }).state;
    const pos = after + ", x as (select o.".length;
    const r = await completionSource(() => "crm", () => "tab1")(new CompletionContext(s, pos, true));
    expect(r?.options.map((o) => o.label)).toEqual(expect.arrayContaining(["id", "total", "customer_id"]));
  });

  it("completes as before in a statement that doesn't read now", async () => {
    const doc = 'with o as (@"Sales PG" select * from ord';
    let s = EditorState.create({ doc, extensions: [combinedField] });
    s = s.update({ effects: setCombined.of([{ start: 0, end: doc.length, parts: [], error: { message: "a part isn't closed", position: doc.length }, loose: false }]) }).state;
    const r = await completionSource(() => "pg", () => "tab1")(new CompletionContext(s, doc.length, true));
    expect(r?.options.length).toBeGreaterThan(0);
  });

  it("reads a part's select list", () => {
    expect(selectListColumns("select id, total as t, o.customer_id, count(*) n, a + b from x", "postgres")).toEqual({ columns: ["id", "t", "customer_id", "n"] });
    expect(selectListColumns("select distinct `a b`, case when x then 1 end from t", "mysql")).toEqual({ columns: ["a b"] });
    expect(selectListColumns("select * from public.orders where x = ', y'", "postgres")).toEqual({ star: ["public", "orders"] });
    expect(selectListColumns("select * from a join b on true", "postgres")).toBeNull();
    expect(selectListColumns("select t.* from t", "postgres")).toBeNull();
    expect(selectListColumns("with x as (select q from z) select q, (select 1) as one from x", "postgres")).toEqual({ columns: ["q", "one"] });
    // `*` with commas after the FROM list; operands that aren't names; quoted keywords; casts.
    expect(selectListColumns("select * from t where id in (1, 2) order by a, b", "postgres")).toEqual({ star: ["t"] });
    expect(selectListColumns('select a and b, not x, ts at time zone \'UTC\', y::int, "order", z as "from" from t', "postgres")).toEqual({ columns: ["y", "order", "from"] });
    expect(selectListColumns("select x::int as y, x::double precision as d, time t, a.zone z from t", "postgres")).toEqual({ columns: ["y", "d", "t", "z"] });
  });

  it("no lookup of the cache-only provider asks the server (every one of them)", async () => {
    // Each of the provider's lookups, with arguments that would make the live one ask.
    const calls: Record<string, () => unknown> = {
      routines: () => off.routines!("public", "fn"),
      packageMembers: () => off.packageMembers!("public", "pkg"),
      schemas: () => off.schemas(),
      objects: () => off.objects("sales", "ord"),
      cachedObjects: () => off.cachedObjects(),
      cachedNamed: () => off.cachedNamed!("orders"),
      searchTables: () => off.searchTables("cust"),
      columns: () => off.columns("public", "customers"),
      columnComments: () => off.columnComments!("public", "customers"),
      columnRoles: () => off.columnRoles!("public", "orders"),
      virtualTables: () => off.virtualTables!(),
      cteColumns: () => off.cteColumns?.("o"),
    };
    const saved = state.schemas;
    state.schemas = {};
    const off = storeProvider("pg", undefined, { live: false })!;
    const keys = Object.keys(off).filter((k) => typeof (off as unknown as Record<string, unknown>)[k] === "function");
    // A lookup added to storeProvider must be added here (and check `live`).
    expect(keys.filter((k) => !(k in calls))).toEqual([]);
    asked.remote.length = 0;
    for (const k of keys) await calls[k]();
    await new Promise((r) => setTimeout(r, 0));
    expect(asked.remote).toEqual([]);

    // The same lookups live do ask (so the check above can see one that does).
    const on = storeProvider("pg")!;
    on.schemas();
    await on.packageMembers!("public", "pkg");
    on.columnRoles!("public", "orders");
    await on.columns("public", "customers");
    await new Promise((r) => setTimeout(r, 0));
    expect(asked.remote).toEqual(expect.arrayContaining(["schemas pg", "packageMembers", "tableLayout", "describe pg customers"]));
    state.schemas = saved;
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
