// CodeMirror adapter for lib/sqlComplete: SQL highlighting per dialect plus
// completion from the connection's metadata (store caches + server search).
import { traitsOf } from "../lib/sourceTraits";
import { autocompletion, snippetCompletion, startCompletion, type Completion, type CompletionContext, type CompletionResult } from "@codemirror/autocomplete";
import { MSSQL, MySQL, PLSQL, PostgreSQL, SQLite, StandardSQL, type SQLDialect } from "@codemirror/lang-sql";
import { LanguageSupport } from "@codemirror/language";
import type { Extension } from "@codemirror/state";
import type { EditorView } from "@codemirror/view";
import { api } from "../lib/api";
import { completeSql, resolveTable, selectListColumns, unquote, type MetaProvider, type SqlOption } from "../lib/sqlComplete";
import type { CombinedPartView } from "../lib/bindings/CombinedPartView";
import type { CombinedStatementView } from "../lib/bindings/CombinedStatementView";
import { partAt } from "./combinedExt";
import { inStringOrComment, lexOptionsFor } from "../lib/sqlText";
import { allSnippets, matchSnippets, snippetPreview } from "../lib/snippets";
import type { ConnectorKind, DbObject } from "../lib/types";
import { columnRoles } from "../lib/queryHints";
import { useStore } from "../store";
import { cachedLayout, loadLayout } from "./queryHintsExt";

const DIALECTS: Partial<Record<ConnectorKind, SQLDialect>> = {
  postgres: PostgreSQL,
  mysql: MySQL,
  sqlite: SQLite,
  mssql: MSSQL,
  oracle: PLSQL,
  snowflake: StandardSQL,
  databricks: MySQL, // backtick identifiers
  bigquery: MySQL, // backtick identifiers
  duckdb: PostgreSQL,
  clickhouse: MySQL, // backtick identifiers, # comments
};

/** Highlighting only: lang-sql's own completion (every keyword of the dialect) is left out. */
export function sqlLanguage(kind: ConnectorKind | undefined): Extension {
  // Kinds without a SQL dialect here (new or non-SQL sources): standard SQL highlighting.
  return new LanguageSupport(((kind && DIALECTS[kind]) || StandardSQL).language);
}

// Completion metadata is fetched on demand, filtered by what was typed (like
// DBeaver / dbx): never a whole schema or catalog. Each lookup answers from
// memory or the local knowledge index at once; the server is asked too, and
// if it is slower than BUDGET_MS the list shows what is known and refreshes
// itself when the server answers.
const BUDGET_MS = 150;
const SEARCH_LIMIT = 200;
const SEARCH_TTL = 60_000;

interface Search {
  at: number;
  p: Promise<DbObject[]>;
  /** Set once resolved. */
  value?: DbObject[];
}
const searches = new Map<string, Search>();
const loading = new Set<string>();
/** Column loads in flight (one describe per table, however fast the typing). */
const columnLoads = new Map<string, Promise<string[] | undefined>>();

function remember(key: string, p: Promise<DbObject[]>): Search {
  const e: Search = { at: Date.now(), p };
  p.then((v) => (e.value = v)).catch(() => {});
  searches.set(key, e);
  if (searches.size > 400) searches.delete(searches.keys().next().value!);
  return e;
}

/**
 * A finished search for a shorter prefix that returned fewer than the limit
 * already contains every match for the longer one: filter it locally.
 */
function narrowed(scope: string, prefix: string): DbObject[] | undefined {
  const q = prefix.toLowerCase();
  for (let n = q.length - 1; n >= 1; n--) {
    const e = searches.get(`${scope}|${q.slice(0, n)}`);
    if (e?.value && Date.now() - e.at < SEARCH_TTL && e.value.length < SEARCH_LIMIT) {
      return e.value.filter((o) => o.name.toLowerCase().includes(q));
    }
  }
  return undefined;
}

function cached(key: string, f: () => Promise<DbObject[]>): Search {
  const hit = searches.get(key);
  if (hit && Date.now() - hit.at < SEARCH_TTL) return hit;
  return remember(key, f());
}

/** `p` if it settles within the budget, else `fallback` (and `onLate` once it settles). */
function withBudget<T>(p: Promise<T>, fallback: T, onLate?: () => void): Promise<T> {
  let late = false;
  p.then(
    () => late && onLate?.(),
    () => {},
  );
  return Promise.race([p, new Promise<T>((r) => setTimeout(() => ((late = true), r(fallback)), BUDGET_MS))]);
}

function merge(...lists: DbObject[][]): DbObject[] {
  const seen = new Set<string>();
  const out: DbObject[] = [];
  for (const l of lists)
    for (const o of l) {
      const k = `${o.schema}\u0000${o.name}`.toLowerCase();
      if (!seen.has(k)) {
        seen.add(k);
        out.push(o);
      }
    }
  return out;
}

const INTERACTIVE = ["oauth_browser", "device_code", "external_browser"];

// Loaded objects of a connection, flattened and indexed by name. Rebuilt only
// when the store's `objects` map changes (not per keystroke).
const indexCache = new WeakMap<object, Map<string, { all: DbObject[]; byName: Map<string, DbObject[]> }>>();
function cachedIndex(connId: string) {
  const objects = useStore.getState().objects;
  let perMap = indexCache.get(objects);
  if (!perMap) {
    perMap = new Map();
    indexCache.set(objects, perMap);
  }
  let idx = perMap.get(connId);
  if (!idx) {
    const all: DbObject[] = [];
    const byName = new Map<string, DbObject[]>();
    const prefix = `${connId}|`;
    for (const [k, v] of Object.entries(objects)) {
      if (!k.startsWith(prefix)) continue;
      for (const o of v) {
        all.push(o);
        const n = o.name.toLowerCase();
        const list = byName.get(n);
        if (list) list.push(o);
        else byName.set(n, [o]);
      }
    }
    idx = { all, byName };
    perMap.set(connId, idx);
  }
  return idx;
}

/**
 * May completion connect on its own? Yes when already connected or when no
 * interactive sign-in (browser/device code) would pop up while typing.
 */
export function canFetchMetadata(conn: { connected: boolean; config: { auth: { method: string } } }): boolean {
  return conn.connected || !INTERACTIVE.includes(conn.config.auth.method);
}

/**
 * Metadata for completion (loads on demand, filtered by the typed text).
 * `onLate` runs when a server answer arrives after the list was shown.
 * `live: false`: only what is known without asking the server (the
 * explorer's cache, the local index), never a connection opened: a
 * combined query's part, while typing in another connection's tab, must
 * not wake its warehouse (docs/design/combined-phase3.md §4).
 */
export function storeProvider(connId: string, onLate?: () => void, opts: { live?: boolean } = {}): MetaProvider | null {
  const st = useStore.getState();
  const conn = st.connections.find((c) => c.id === connId);
  if (!conn) return null;
  const live = opts.live !== false && canFetchMetadata(conn);
  const once = (key: string, f: () => Promise<unknown>) => {
    if (loading.has(key)) return;
    loading.add(key);
    f()
      .catch(() => {})
      .finally(() => loading.delete(key));
  };
  /** Local index + server, for one schema (or all when null). */
  const search = async (schema: string | null, prefix: string): Promise<DbObject[]> => {
    const scope = `${connId}|${schema ?? "*"}`;
    const q = prefix.toLowerCase();
    const near = narrowed(scope, q);
    if (near) return near;
    const local = cached(`l|${scope}|${q}`, () => api.completeTablesLocal(connId, schema, prefix, SEARCH_LIMIT).catch(() => [] as DbObject[]));
    const localHits = await local.p;
    if (!live) return localHits;
    const remote = cached(`${scope}|${q}`, () => api.completeTables(connId, schema, prefix, SEARCH_LIMIT).catch(() => [] as DbObject[]));
    if (remote.value) return merge(localHits, remote.value);
    return merge(localHits, await withBudget(remote.p, [] as DbObject[], onLate));
  };
  /** Routines: explorer-loaded, local cache, then the server (same budget as tables). */
  const routines = async (schema: string | null, prefix: string): Promise<DbObject[]> => {
    const q = prefix.toLowerCase();
    const scope = `r|${connId}|${schema ?? "*"}`;
    const loaded = cachedIndex(connId).all.filter(
      (o) => (o.kind === "function" || o.kind === "procedure" || o.kind === "package") && (!schema || o.schema === schema) && o.name.toLowerCase().includes(q),
    );
    const local = await cached(`l|${scope}|${q}`, () => api.completeRoutinesLocal(connId, schema, prefix, SEARCH_LIMIT).catch(() => [] as DbObject[])).p;
    if (!live) return merge(loaded, local);
    const remote = cached(`${scope}|${q}`, () => api.completeRoutines(connId, schema, prefix, SEARCH_LIMIT).catch(() => [] as DbObject[]));
    if (remote.value) return merge(loaded, local, remote.value);
    return merge(loaded, local, await withBudget(remote.p, [] as DbObject[], onLate));
  };
  return {
    kind: conn.config.kind,
    routines,
    packageMembers: (schema, pkg) => {
      if (!live) return Promise.resolve([]);
      const key = `pkg|${connId}|${schema}|${pkg}`;
      const e = cached(key, () => api.packageMembers(connId, schema, pkg).catch(() => [] as DbObject[]));
      return e.value ? Promise.resolve(e.value) : withBudget(e.p, [] as DbObject[], onLate);
    },
    schemas: () => {
      const s = useStore.getState().schemas[connId];
      if (!s && live) once(`s|${connId}`, () => useStore.getState().loadSchemas(connId).then(() => onLate?.()));
      return s;
    },
    objects: async (schema, typed) => {
      // Loaded by the explorer: use it. Otherwise search (big schemas are never loaded whole).
      const loaded = useStore.getState().objects[`${connId}|${schema}`];
      if (loaded) return loaded;
      return search(schema, typed);
    },
    cachedObjects: () => cachedIndex(connId).all,
    cachedNamed: (name) => cachedIndex(connId).byName.get(name.toLowerCase()) ?? [],
    searchTables: (prefix) => (prefix ? search(null, prefix) : Promise.resolve([])),
    columns: async (schema, table) => {
      const key = `${connId}|${schema}|${table}`;
      const have = useStore.getState().columns[key];
      if (have) return have.map((c) => c.name);
      const local = await api.completeColumnsLocal(connId, schema, table).catch(() => null);
      if (!live) return local ?? undefined;
      let remote = columnLoads.get(key);
      if (!remote) {
        remote = useStore
          .getState()
          .loadColumns(connId, schema, table)
          .then((c) => c.map((x) => x.name))
          .catch(() => undefined)
          .finally(() => setTimeout(() => columnLoads.delete(key), 5_000));
        columnLoads.set(key, remote);
      }
      // The index answers at once; the live columns refresh the cache.
      if (local?.length) return local;
      return withBudget(remote, undefined, onLate);
    },
    columnComments: (schema, table) => {
      const have = useStore.getState().columns[`${connId}|${schema}|${table}`];
      if (!have) return undefined;
      const out: Record<string, string> = {};
      for (const c of have) if (c.comment) out[c.name.toLowerCase()] = c.comment;
      return out;
    },
    columnRoles: (schema, table) => {
      const l = cachedLayout(connId, schema, table);
      if (l === undefined && live) void loadLayout(connId, schema, table);
      return l ? columnRoles(l) : undefined;
    },
    virtualTables: () => (conn.config.kind !== "duckdb" ? [] : outputTables()),
  };
}

/** The outputs as DuckDB reads them (`results.<handle>`, `results.<name>`). */
function outputTables(): { schema: string; name: string; columns: string[] }[] {
  return useStore
    .getState()
    .outputs.filter((o) => o.state !== "evicted")
    .flatMap((o) => {
      const cols = o.columns.map((c) => c.name);
      const names = [o.handle, ...(o.name ? [o.name] : []), ...(o.version_of ? [`${o.version_of[0]}__${o.version_of[1]}`] : [])];
      return names.map((name) => ({ schema: "results", name, columns: cols }));
    });
}

/**
 * Kept part columns found lately, by connection and SQL (asked again after
 * a while: a run may read them anew). None found is asked again next time
 * (a run may keep them any moment; the question is a local lookup).
 */
const keptColumns = new Map<string, { at: number; cols: string[] }>();
const KEPT_TTL = 10_000;

async function keptPartColumns(connId: string, sql: string): Promise<string[]> {
  const key = `${connId}\u0000${sql}`;
  const hit = keptColumns.get(key);
  if (hit && Date.now() - hit.at < KEPT_TTL) return hit.cols;
  const cols = await api.keptPartColumns(connId, sql).catch(() => [] as string[]);
  if (cols.length) {
    keptColumns.set(key, { at: Date.now(), cols });
    if (keptColumns.size > 200) keptColumns.delete(keptColumns.keys().next().value!);
  }
  return cols;
}

const IDENT_RE = String.raw`(?:[A-Za-z_][\w$]*|"(?:[^"]|"")*"|\x60[^\x60]*\x60|\[[^\]]*\])`;

/**
 * Part `p`'s columns, for the query around the parts, from what is known
 * without asking a server (docs/design/combined-phase3.md §4), in order: the
 * CTE's own column list (`c(cid, name) AS (@crm …)`); the part's last output
 * in this tab (`key`, the run key); the kept part types; the part's own
 * select list, or for `SELECT * FROM t` the cached columns of `t`.
 */
export async function partColumns(head: string, p: CombinedPartView, key: string | undefined): Promise<string[] | undefined> {
  // `name (a, b) [USING KEY (…)] AS [NOT] [MATERIALIZED] (`: the text before the body.
  const list = new RegExp(`(${IDENT_RE})\\s*\\(([^()]*)\\)\\s*(?:using\\s+key\\s*\\([^()]*\\)\\s*)?\\bas\\s*(?:not\\s+)?(?:materialized\\s*)?$`, "i").exec(head);
  if (list && unquote(list[1]).toLowerCase() === p.name.toLowerCase()) {
    const names = list[2].split(",").map((x) => unquote(x.trim())).filter(Boolean);
    if (names.length) return names;
  }
  const conn = p.connection;
  if (!conn) return undefined;
  const name = p.name.toLowerCase();
  const out = useStore
    .getState()
    // Read as written now: not one pushdown cut to the columns a query used, nor an older SQL's.
    .outputs.filter(
      (o) => key && o.tab_id === key && o.state !== "evicted" && o.connection_id === conn.id && (o.part ?? o.part_of)?.toLowerCase() === name && o.sql.trim() === p.sql.trim(),
    )
    .sort((a, b) => b.created_at - a.created_at)[0];
  if (out?.columns.length) return out.columns.map((c) => c.name);
  const kept = await keptPartColumns(conn.id, p.sql);
  if (kept.length) return kept;
  const read = selectListColumns(p.sql, conn.kind);
  if (!read) return undefined;
  if ("columns" in read) return read.columns;
  const cache = storeProvider(conn.id, undefined, { live: false });
  if (!cache) return undefined;
  const t = await resolveTable(cache, read.star);
  return t ? cache.columns(t.schema, t.name) : undefined;
}

/** A provider of nothing, in `kind`'s dialect. */
const emptyProvider = (kind: ConnectorKind): MetaProvider => ({
  kind,
  schemas: () => undefined,
  objects: async () => undefined,
  cachedObjects: () => [],
  searchTables: async () => [],
  columns: async () => undefined,
});

/**
 * The query around a combined statement's parts runs in DuckDB on the
 * Results connection: its tables are the parts (their columns from
 * [`partColumns`]) and the outputs, never the tab's connection's.
 */
function outerProvider(slice: (from: number, to: number) => string, stmt: CombinedStatementView, key: string | undefined, onLate: () => void): MetaProvider {
  const results = useStore.getState().connections.find((c) => c.config.kind === "duckdb" && c.config.options?.databrain_results === "1");
  const base = (results && storeProvider(results.id, onLate)) || { ...emptyProvider("duckdb"), virtualTables: outputTables };
  return {
    ...base,
    kind: "duckdb",
    cteColumns: (name) => {
      const p = stmt.parts.find((x) => x.name.toLowerCase() === name.toLowerCase());
      // The text before its body: a column list is in the CTE's head.
      return p ? partColumns(slice(Math.max(stmt.start, p.body_start - 2000), p.body_start), p, key) : undefined;
    },
  };
}

/** After `AS (@` (a part's connection being written): the connections, by name. */
function connectionNames(ctx: CompletionContext, kind: ConnectorKind | undefined): CompletionResult | null {
  const before = ctx.state.sliceDoc(Math.max(0, ctx.pos - 300), ctx.pos);
  const m = /\bas\s*(?:(?:not\s+)?materialized\s*)?\(\s*@(?:"([^"\n]*)|([\w$.-]*))$/i.exec(before);
  if (!m) return null;
  // Not a generated column (`GENERATED ALWAYS AS (@x)`: PostgreSQL's `@` is abs).
  if (/\bgenerated\s+always\s*$/i.test(before.slice(0, m.index))) return null;
  // Not in a string or a comment, read from where completion reads.
  const line = ctx.state.doc.lineAt(Math.max(0, ctx.pos - WINDOW_BEFORE)).from;
  if (inStringOrComment(ctx.state.sliceDoc(line, ctx.pos), ctx.pos - line, lexOptionsFor(kind))) return null;
  const quoted = m[1] !== undefined;
  const typed = (m[1] ?? m[2] ?? "").toLowerCase();
  const from = ctx.pos - typed.length - (quoted ? 1 : 0);
  const options: Completion[] = [];
  for (const c of useStore.getState().connections) {
    const n = c.name.toLowerCase();
    const rank = n.startsWith(typed) ? 0 : n.includes(typed) ? 1 : -1;
    if (rank < 0) continue;
    const bare = /^[A-Za-z_][\w$]*$/.test(c.name);
    options.push({
      label: c.name,
      type: "namespace",
      detail: [traitsOf(c.config.kind).name, c.env !== "none" ? c.env : "", c.config.read_only ? "read-only" : ""].filter(Boolean).join(" · "),
      apply: bare && !quoted ? c.name : `"${c.name.replace(/"/g, '""')}"`,
      boost: rank === 0 ? 10 : 0,
    });
  }
  // A closing quote the editor added after the cursor is replaced too.
  const to = quoted && ctx.state.sliceDoc(ctx.pos, ctx.pos + 1) === '"' ? ctx.pos + 1 : ctx.pos;
  return options.length ? { from, to, options, filter: false } : null;
}

const CM_TYPE: Record<SqlOption["type"], string> = {
  keyword: "keyword",
  function: "function",
  procedure: "method",
  package: "namespace",
  table: "class",
  view: "interface",
  column: "property",
  schema: "namespace",
  catalog: "namespace",
  alias: "variable",
};

function toCompletion(o: SqlOption): Completion {
  const text = o.apply ?? o.label;
  return {
    label: o.label,
    type: CM_TYPE[o.type],
    detail: o.detail,
    apply: o.reopen
      ? (view: EditorView, _c: Completion, from: number, to: number) => {
          view.dispatch({ changes: { from, to, insert: text }, selection: { anchor: from + text.length } });
          setTimeout(() => startCompletion(view), 0);
        }
      : text,
  };
}

// Only the text around the cursor is analysed (a statement rarely spans more).
const WINDOW_BEFORE = 20_000;
const WINDOW_AFTER = 5_000;

/**
 * Completion for the connection returned by `getConnId` (read on each
 * request). In a combined query (docs/design/combined-phase3.md §4): after
 * `AS (@` the connections' names; inside a part its own connection's
 * tables and columns, cache-only and in its dialect; in the query around
 * the parts DuckDB's, with each part's columns. `getKey`: the run key, whose
 * outputs hold the parts' last rows.
 */
export function sqlAssist(getConnId: () => string | null | undefined, getKey?: () => string | undefined): Extension {
  return autocompletion({ override: [completionSource(getConnId, getKey)], activateOnTyping: true, icons: true, maxRenderedOptions: 80, defaultKeymap: true });
}

/** [`sqlAssist`]'s completion source. */
export function completionSource(getConnId: () => string | null | undefined, getKey?: () => string | undefined) {
  return async (ctx: CompletionContext): Promise<CompletionResult | null> => {
    const id = getConnId();
    const view = ctx.view;
    const doc0 = ctx.state.doc;
    // A late server answer re-opens the list if the user has not typed since.
    const onLate = () => {
      if (view && view.state.doc === doc0) startCompletion(view);
    };
    const tabKind = useStore.getState().connections.find((c) => c.id === id)?.config.kind;
    const named = connectionNames(ctx, tabKind);
    if (named) return named;
    const lineFrom = (pos: number) => ctx.state.doc.lineAt(pos).from;
    let base = ctx.pos > WINDOW_BEFORE ? lineFrom(ctx.pos - WINDOW_BEFORE) : 0;
    let end = Math.min(ctx.state.doc.length, ctx.pos + WINDOW_AFTER);
    let p: MetaProvider | null;
    let doc: string;
    // A statement that doesn't read now (a part being written) has no parts
    // to go by: completed as any SQL of the tab.
    const found = partAt(ctx.state, ctx.pos);
    const at = found && !found.stmt.error && found.stmt.parts.length ? found : null;
    if (at?.part) {
      // Inside a part: its SQL only, on its connection, from what is known (never asks its server).
      if (ctx.pos < at.part.inner_start || !at.part.connection) return null;
      base = Math.max(at.part.inner_start, base);
      end = Math.min(at.part.inner_end, end);
      p = storeProvider(at.part.connection.id, onLate, { live: false }) ?? emptyProvider(at.part.connection.kind);
      doc = ctx.state.doc.sliceString(base, end);
    } else if (at) {
      // Around the parts: their bodies left out (their tables aren't this query's).
      p = outerProvider((from, to) => ctx.state.sliceDoc(from, to), at.stmt, getKey?.(), onLate);
      let text = ctx.state.doc.sliceString(base, end);
      for (const x of at.stmt.parts) {
        const from = Math.max(x.body_start + 1, base);
        const to = Math.min(x.body_end - 1, end);
        if (from < to) text = text.slice(0, from - base) + text.slice(from - base, to - base).replace(/[^\n]/g, " ") + text.slice(to - base);
      }
      doc = text;
    } else {
      p = id ? storeProvider(id, onLate) : null;
      doc = ctx.state.doc.sliceString(base, end);
    }
    // SQL completion only for SQL sources (other languages: none yet).
    if (p && traitsOf(p.kind).language !== "sql") return null;
    const provider: MetaProvider = p ?? emptyProvider("postgres");
    const r = await completeSql(doc, ctx.pos - base, provider, ctx.explicit);
    if (ctx.aborted) return null;
    // Snippets for the word being typed (not after a dot: that's a path).
    const word = ctx.matchBefore(/[\w$#@-]+$/);
    const afterDot = word && word.from > 0 && ctx.state.sliceDoc(word.from - 1, word.from) === ".";
    const snips = word && !afterDot && (word.to - word.from >= 2 || ctx.explicit) ? matchSnippets(ctx.state.sliceDoc(word.from, word.to), allSnippets(useStore.getState().sqlSnippets)) : [];
    const snipOptions = snips.map((s) =>
      snippetCompletion(s.body, { label: s.prefix, type: "text", detail: s.description ?? "snippet", info: snippetPreview(s.body), boost: -1 }),
    );
    if (!r) return snipOptions.length && word ? { from: word.from, options: snipOptions, filter: false } : null;
    const options = r.options.map(toCompletion);
    if (snipOptions.length && word && base + r.from === word.from) options.splice(Math.min(1, options.length), 0, ...snipOptions);
    return { from: base + r.from, options, filter: false };
  };
}
