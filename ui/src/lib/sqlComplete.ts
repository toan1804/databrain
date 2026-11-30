// Context-aware SQL completion: keywords for where the cursor is, tables of
// the connection after FROM/JOIN, columns of the tables in the statement,
// and `schema.` / `alias.` paths. Pure logic over a metadata provider (tested
// without CodeMirror); see components/sqlAssist.ts for the editor adapter.
import type { ConnectorKind, DbObject, SchemaInfo } from "./types";
import { duckFilesPrefix, mayHaveCatalog, schemaLabel } from "./catalog";
import { traitsOf } from "./sourceTraits";
import { blankLiterals, lexOptionsFor } from "./sqlText";
import { quoteIdent } from "./util";

export interface MetaProvider {
  kind: ConnectorKind;
  /** Known schemas (undefined while not loaded). */
  schemas(): SchemaInfo[] | undefined;
  /** Tables/views of a schema matching `typed` (may search the server; never loads a whole big schema). */
  objects(schema: string, typed: string): Promise<DbObject[] | undefined>;
  /** Already-loaded objects of every schema (no I/O). */
  cachedObjects(): DbObject[];
  /** Already-loaded objects named `name` (any case); faster than scanning cachedObjects on big catalogs. */
  cachedNamed?(name: string): DbObject[];
  /** Table search by name: local index + server (may be empty when offline). */
  searchTables(prefix: string): Promise<DbObject[]>;
  /** Column names of a table (may load). */
  columns(schema: string, table: string): Promise<string[] | undefined>;
  /** Column comments by lower-case name, when known (no I/O). */
  columnComments?(schema: string, table: string): Record<string, string> | undefined;
  /** Key roles of a table's columns (`partition key`, `indexed`…), when known (no I/O). */
  columnRoles?(schema: string, table: string): Record<string, string> | undefined;
  /** Functions/procedures/packages matching `typed`, in `schema` or anywhere useful (local + server). */
  routines?(schema: string | null, typed: string): Promise<DbObject[]>;
  /** Functions/procedures of a package (Oracle `pkg.`). */
  packageMembers?(schema: string, pkg: string): Promise<DbObject[]>;
  /** Extra virtual tables, e.g. DuckDB `results.<output>`. */
  virtualTables?(): { schema: string; name: string; columns: string[] }[];
  /** The columns of a CTE of the statement, when known (a combined query's part); asks no server. */
  cteColumns?(name: string): Promise<string[] | undefined> | string[] | undefined;
}

export type OptionType = "keyword" | "function" | "procedure" | "package" | "table" | "view" | "column" | "schema" | "catalog" | "alias";

export interface SqlOption {
  label: string;
  type: OptionType;
  detail?: string;
  /** Text to insert (defaults to `label`). */
  apply?: string;
  /** Re-open completion after inserting (namespaces ending in "."). */
  reopen?: boolean;
  boost?: number;
  /** Also matched by this text (a table or column comment). */
  match?: string;
}

export interface SqlCompletion {
  from: number;
  options: SqlOption[];
}

// ------------------------------------------------------------------ vocabulary

const STATEMENT_START = ["SELECT", "WITH", "INSERT INTO", "UPDATE", "DELETE FROM", "CREATE TABLE", "CREATE VIEW", "ALTER TABLE", "DROP TABLE", "EXPLAIN", "SHOW", "DESCRIBE", "USE"];
const AFTER_TABLE = ["WHERE", "JOIN", "LEFT JOIN", "INNER JOIN", "RIGHT JOIN", "FULL JOIN", "CROSS JOIN", "ON", "AS", "GROUP BY", "ORDER BY", "LIMIT", "UNION", "UNION ALL", "HAVING", "USING", "SET", "VALUES"];
const IN_EXPRESSION = [
  "FROM", "AS", "AND", "OR", "NOT", "NULL", "IS NULL", "IS NOT NULL", "IN", "LIKE", "ILIKE", "BETWEEN", "CASE", "WHEN", "THEN", "ELSE", "END",
  "DISTINCT", "TRUE", "FALSE", "GROUP BY", "ORDER BY", "HAVING", "LIMIT", "ASC", "DESC", "OVER", "PARTITION BY", "EXISTS", "WHERE", "JOIN",
];
const FUNCTIONS = [
  "COUNT", "SUM", "AVG", "MIN", "MAX", "COALESCE", "NULLIF", "CAST", "ROUND", "ABS", "LOWER", "UPPER", "TRIM", "LENGTH", "SUBSTRING", "CONCAT",
  "REPLACE", "DATE_TRUNC", "EXTRACT", "CURRENT_DATE", "CURRENT_TIMESTAMP", "NOW", "ROW_NUMBER", "RANK", "DENSE_RANK", "LAG", "LEAD",
  "FIRST_VALUE", "LAST_VALUE", "STRING_AGG", "ARRAY_AGG", "GREATEST", "LEAST", "IFNULL",
];
const DIALECT_FUNCTIONS: Partial<Record<ConnectorKind, string[]>> = {
  mssql: ["ISNULL", "GETDATE", "DATEADD", "DATEDIFF", "FORMAT", "TOP", "STRING_AGG"],
  mysql: ["IFNULL", "DATE_FORMAT", "STR_TO_DATE", "GROUP_CONCAT", "DATEDIFF"],
  oracle: ["NVL", "TO_CHAR", "TO_DATE", "SYSDATE", "LISTAGG", "DECODE"],
  snowflake: ["IFF", "NVL", "TO_DATE", "TO_CHAR", "DATEADD", "DATEDIFF", "LISTAGG", "TRY_CAST", "QUALIFY"],
  databricks: ["IFF", "NVL", "TO_DATE", "DATE_FORMAT", "DATEDIFF", "COLLECT_LIST", "TRY_CAST", "QUALIFY"],
  bigquery: ["SAFE_CAST", "FORMAT_DATE", "DATE_DIFF", "TIMESTAMP_TRUNC", "IFNULL", "QUALIFY"],
  duckdb: ["READ_CSV", "READ_PARQUET", "READ_JSON", "LIST", "STRFTIME", "DATEDIFF", "TRY_CAST", "QUALIFY"],
  postgres: ["TO_CHAR", "TO_DATE", "AGE", "GENERATE_SERIES", "JSONB_EXTRACT_PATH_TEXT"],
  clickhouse: ["toDate", "toDateTime", "toStartOfDay", "toStartOfMonth", "formatDateTime", "countIf", "sumIf", "uniq", "uniqExact", "groupArray", "arrayJoin", "argMax", "quantile", "ifNull"],
};

const TABLE_KEYWORDS = new Set(["from", "join", "into", "update", "table"]);
const EXPR_KEYWORDS = new Set(["select", "where", "on", "and", "or", "by", "having", "set", "when", "then", "else", "case", "distinct", "not", "in", "like", "ilike", "between", "is", "over", "using", "returning", "values", "qualify"]);

// ------------------------------------------------------------------ lexing

/** Whether this database reads `\` as an escape inside `'…'` (MySQL, BigQuery, ClickHouse…). */
export function backslashEscapes(kind: ConnectorKind): boolean {
  return (traitsOf(kind) as unknown as { syntax?: { backslash_escapes?: boolean } }).syntax?.backslash_escapes === true;
}

// The lexer is shared with the rest of the UI (lib/sqlText.ts).
export { blankLiterals } from "./sqlText";

/** [start, end) of the statement around `pos` (split on `;`). */
export function statementBounds(clean: string, pos: number): [number, number] {
  const start = clean.lastIndexOf(";", pos - 1) + 1;
  const e = clean.indexOf(";", pos);
  return [start, e < 0 ? clean.length : e];
}

const IDENT = String.raw`(?:[A-Za-z_][\w$]*|"(?:[^"]|"")*"|\x60[^\x60]*\x60|\[[^\]]*\])`;
const PATH_RE = new RegExp(`^(?:${IDENT}\\.)*(?:[A-Za-z_][\\w$]*|"[^"]*|\\x60[^\\x60]*|\\[[^\\]]*)?$`);

export function unquote(part: string): string {
  if (part.length >= 2 && ((part[0] === '"' && part.endsWith('"')) || (part[0] === "`" && part.endsWith("`")) || (part[0] === "[" && part.endsWith("]")))) {
    return part.slice(1, -1).replace(/""/g, '"');
  }
  return part.replace(/^["`[]/, "");
}

/** Split a dotted path into parts, respecting quotes. */
export function splitPath(path: string): string[] {
  const parts: string[] = [];
  let cur = "";
  let q: string | null = null;
  for (const ch of path) {
    if (q) {
      cur += ch;
      if (ch === q) q = null;
    } else if (ch === '"' || ch === "`") {
      q = ch;
      cur += ch;
    } else if (ch === "[") {
      q = "]";
      cur += ch;
    } else if (ch === ".") {
      parts.push(cur);
      cur = "";
    } else cur += ch;
  }
  parts.push(cur);
  return parts;
}

export interface TableRef {
  /** Dotted reference as written, unquoted parts. */
  parts: string[];
  alias?: string;
}

const NOT_ALIAS = new Set([
  "where", "join", "left", "right", "inner", "outer", "full", "cross", "on", "group", "order", "limit", "union", "having", "using", "set", "values",
  "natural", "lateral", "window", "qualify", "as", "select", "from", "returning", "pivot", "unpivot", "tablesample", "with", "into",
]);

/** Tables referenced in a statement (`FROM a x, b AS y JOIN c ON …`). */
export function tableRefs(stmt: string): TableRef[] {
  const out: TableRef[] = [];
  const re = new RegExp(String.raw`\b(from|join|update|into)\s+((?:${IDENT}\s*\.\s*)*${IDENT})(?:\s+(?:as\s+)?(${IDENT}))?`, "gi");
  let m: RegExpExecArray | null;
  while ((m = re.exec(stmt))) {
    const push = (path: string, alias?: string) => {
      const parts = splitPath(path.replace(/\s*\.\s*/g, ".").trim()).map(unquote);
      if (!parts.length || !parts[parts.length - 1] || parts[0].startsWith("(")) return;
      const a = alias && !NOT_ALIAS.has(alias.toLowerCase()) ? unquote(alias) : undefined;
      out.push({ parts, alias: a });
    };
    push(m[2], m[3]);
    // Comma-separated FROM lists: FROM a x, b y
    if (m[1].toLowerCase() === "from") {
      const rest = stmt.slice(m.index + m[0].length);
      const more = new RegExp(String.raw`^\s*,\s*((?:${IDENT}\s*\.\s*)*${IDENT})(?:\s+(?:as\s+)?(${IDENT}))?`, "i");
      let r = rest;
      let mm: RegExpExecArray | null;
      while ((mm = more.exec(r))) {
        push(mm[1], mm[2]);
        r = r.slice(mm[0].length);
      }
    }
  }
  return out;
}

/** Words that end an expression but never name it (`CASE … END`, `x IS NULL`). */
const NOT_A_NAME = new Set(["end", "null", "true", "false", "asc", "desc", "and", "or", "not", "distinct", "all"]);
/** Words after which the next one is an operand, not a name (`a AND b`; `AT TIME ZONE x` apart). */
const OPERAND_AFTER = new Set(["and", "or", "not", "is", "in", "like", "ilike", "between", "when", "then", "else", "case", "interval", "distinct"]);

/** Clause words that end a select list or a FROM list at the top level. */
const CLAUSE = /\b(select|from|where|group|order|limit|union|intersect|except|having|qualify|window|into|fetch|offset)\b/gi;

/**
 * The columns a query gives, read from its text (a combined query's part):
 * the names in its top-level select list (an alias, else a column's last
 * name; an expression without a name is left out), or, for `SELECT * FROM
 * t`, the table it reads (`star`). `null` when neither can be told.
 */
export function selectListColumns(sql: string, kind: ConnectorKind): { columns: string[] } | { star: string[] } | null {
  const clean = blankLiterals(sql, lexOptionsFor(kind));
  // Quoted names hidden too, for finding the structure (`"order"` is no ORDER BY).
  const bare = clean.replace(/"(?:[^"]|"")*"|`[^`]*`|\[[^\]]*\]/g, (m) => "x".repeat(m.length));
  // Top-level clause words, in order.
  const words: { at: number; end: number; word: string }[] = [];
  let depth = 0;
  for (const m of bare.matchAll(new RegExp(`[()]|${CLAUSE.source}`, "gi"))) {
    if (m[0] === "(") depth++;
    else if (m[0] === ")") depth--;
    else if (depth === 0) words.push({ at: m.index, end: m.index + m[0].length, word: m[0].toLowerCase() });
  }
  const sel = words.findIndex((w) => w.word === "select");
  if (sel < 0) return null;
  const from = words[sel].end;
  const next = words[sel + 1];
  const to = next?.at ?? clean.length;
  const fromList = next?.word === "from" ? [next.end, words[sel + 2]?.at ?? clean.length] : null;
  // The list's items, split at its top-level commas.
  const items: [number, number][] = [];
  let d = 0;
  let at = from;
  for (let i = from; i < to; i++) {
    const c = bare[i];
    if (c === "(") d++;
    else if (c === ")") d--;
    else if (c === "," && d === 0) {
      items.push([at, i]);
      at = i + 1;
    }
  }
  items.push([at, to]);
  const path = new RegExp(`^${IDENT}(?:\\s*\\.\\s*${IDENT})*(?:\\s*::\\s*[\\w ]+(?:\\([\\d,\\s]*\\))?)?$`);
  const named = new RegExp(`(?:\\bas\\s+|[\\w)\\]"\`]\\s+)(${IDENT})$`, "i");
  const columns: string[] = [];
  for (const [a, b] of items) {
    let t = clean.slice(a, b).trim();
    if (a === from) t = t.replace(/^(?:distinct\s+on\s*\([^)]*\)|distinct|all)\s+/i, "").replace(/^top\s+\d+(?:\s+percent)?\s+/i, "");
    if (!t) continue;
    if (t === "*") {
      if (items.length > 1 || !fromList) return null;
      const list = clean.slice(fromList[0], fromList[1]);
      const refs = tableRefs(`from ${list}`);
      return refs.length === 1 && !/\bjoin\b|,/i.test(bare.slice(fromList[0], fromList[1])) ? { star: refs[0].parts } : null;
    }
    if (/\.\s*\*$/.test(t)) return null;
    // `… AS name`: always its name (a cast before it too: `x::int AS y`).
    const as = new RegExp(`\\bas\\s+(${IDENT})$`, "i").exec(t);
    if (as) {
      columns.push(unquote(as[1]));
      continue;
    }
    if (path.test(t)) {
      // `t.col` or `col::type`: the column's own name.
      const ps = splitPath(t.replace(/\s*::.*$/, "").replace(/\s*\.\s*/g, "."));
      columns.push(unquote(ps[ps.length - 1]));
      continue;
    }
    const m = named.exec(t);
    if (!m || NOT_A_NAME.has(m[1].toLowerCase())) continue;
    // `a AND b`, `x AT TIME ZONE z`: an operand, not a name (`AS b` always is one).
    const before = t.slice(0, m.index + m[0].length - m[1].length).trimEnd();
    const word = /(\w+)$/.exec(before)?.[1]?.toLowerCase();
    if ((word && OPERAND_AFTER.has(word)) || /\bat\s+time$/i.test(before)) continue;
    columns.push(unquote(m[1]));
  }
  return columns.length ? { columns } : null;
}

/** Names defined as CTEs (`WITH name AS (`). */
export function cteNames(stmt: string): string[] {
  const out: string[] = [];
  const re = /(?:\bwith\s+(?:recursive\s+)?|,\s*)([A-Za-z_][\w$]*)\s+as\s*\(/gi;
  let m: RegExpExecArray | null;
  while ((m = re.exec(stmt))) out.push(m[1]);
  return out;
}

type Context = "start" | "table" | "after_table" | "expr";

/** Clause context from the text of the statement before the current word. */
export function clauseContext(before: string): Context {
  const toks = before.match(new RegExp(`${IDENT}|[(),;*=<>!+\\-/]|\\S`, "g")) ?? [];
  if (toks.length === 0) return "start";
  // Walk back over the current FROM list: ident(.ident)* [alias] ,
  const i = toks.length - 1;
  const last = toks[i].toLowerCase();
  if (TABLE_KEYWORDS.has(last)) return "table";
  if (last === ",") {
    // Comma inside a FROM list → table; otherwise expression list.
    for (let j = i - 1; j >= 0; j--) {
      const t = toks[j].toLowerCase();
      if (TABLE_KEYWORDS.has(t)) return "table";
      if (EXPR_KEYWORDS.has(t) || t === "(" || t === ")") return "expr";
    }
    return "expr";
  }
  if (EXPR_KEYWORDS.has(last) || /^[(=<>!+\-/*]$/.test(last)) return "expr";
  // After an identifier: in a FROM list it's a table name → next come
  // WHERE/JOIN/aliases; in an expression → operators/keywords.
  for (let j = i; j >= 0; j--) {
    const t = toks[j].toLowerCase();
    if (TABLE_KEYWORDS.has(t)) return "after_table";
    if (EXPR_KEYWORDS.has(t)) return "expr";
  }
  return "start";
}

// ------------------------------------------------------------------ matching

/** Shortest typed text that also searches comments. */
const COMMENT_MATCH_MIN = 3;

/** `typed` appears in `comment` (comment search: 3+ characters). */
export function commentMatches(comment: string | undefined, typed: string): boolean {
  return !!comment && typed.length >= COMMENT_MATCH_MIN && comment.toLowerCase().includes(typed.toLowerCase());
}

/** A comment shortened for the completion list. */
function commentDetail(c: string): string {
  const one = c.replace(/\s+/g, " ").trim();
  return `“${one.length > 48 ? `${one.slice(0, 47)}…` : one}”`;
}

/** 0 = exact, 1 = prefix, 2 = word-part prefix (`id` → `customer_id`), -1 = no match. */
export function matchRank(label: string, typed: string): number {
  if (!typed) return 1;
  const l = label.toLowerCase();
  const t = typed.toLowerCase();
  if (l === t) return 0;
  if (l.startsWith(t)) return 1;
  if (t.length >= 2 && l.split(/[_\s]/).some((p, i) => i > 0 && p.startsWith(t))) return 2;
  return -1;
}

function filterRank(opts: SqlOption[], typed: string, limit = 200): SqlOption[] {
  const seen = new Map<string, { o: SqlOption; r: number; i: number }>();
  const scored: { o: SqlOption; r: number; i: number }[] = [];
  opts.forEach((o, i) => {
    // Same column in several tables: one entry listing the tables.
    const key = o.type === "column" ? `column\u0000${o.label.toLowerCase()}` : `${o.type}\u0000${o.label.toLowerCase()}\u0000${o.detail ?? ""}`;
    const prev = seen.get(key);
    if (prev) {
      if (o.type === "column" && o.detail && prev.o.detail && !prev.o.detail.split(", ").includes(o.detail)) prev.o = { ...prev.o, detail: `${prev.o.detail}, ${o.detail}` };
      return;
    }
    let r = matchRank(o.label, typed);
    if (r < 0 && commentMatches(o.match, typed)) {
      // Found by its comment: after name matches, with the comment shown.
      r = 3;
      o = { ...o, detail: [o.detail, commentDetail(o.match!)].filter(Boolean).join(" · ") };
    }
    if (r < 0) return;
    const entry = { o, r, i };
    seen.set(key, entry);
    scored.push(entry);
  });
  scored.sort((a, b) => a.r - b.r || (b.o.boost ?? 0) - (a.o.boost ?? 0) || a.i - b.i);
  return scored.slice(0, limit).map((s, k) => ({ ...s.o, boost: 1000 - k }));
}

/** Keywords in the case the user types (`sel` → select, `SEL` → SELECT). */
function kw(words: string[], typed: string, boost = 0, type: OptionType = "keyword"): SqlOption[] {
  const upper = typed.length > 0 && typed === typed.toUpperCase() && /[A-Z]/.test(typed);
  const lower = typed.length > 0 && !upper;
  return words.map((w) => ({ label: lower ? w.toLowerCase() : w, type, boost }));
}

// ------------------------------------------------------------------ resolution

/** Schemas of this kind may carry a catalog; callers also check the schema's own `catalog`. */
function threeLevel(kind: ConnectorKind) {
  return mayHaveCatalog(kind);
}

function defaultSchema(schemas: SchemaInfo[] | undefined): SchemaInfo | undefined {
  return schemas?.find((s) => s.is_default) ?? (schemas?.length === 1 ? schemas[0] : undefined);
}

/** Schema id for a written schema reference (label or `catalog.schema`). */
function findSchema(p: MetaProvider, written: string[]): SchemaInfo | undefined {
  const schemas = p.schemas() ?? [];
  const eq = (a: string, b: string) => a.toLowerCase() === b.toLowerCase();
  if (written.length === 2) return schemas.find((s) => eq(s.name, `${written[0]}.${written[1]}`));
  if (written.length !== 1) return undefined;
  const def = defaultSchema(schemas);
  const byLabel = schemas.filter((s) => eq(schemaLabel(s), written[0]) || eq(s.name, written[0]));
  const found = byLabel.find((s) => s.catalog && def?.catalog && s.catalog === def.catalog) ?? byLabel[0];
  // DuckDB reads `catalog.table` as the catalog's `main` (attached files: `files.sales`).
  return found ?? (p.kind === "duckdb" ? schemas.find((s) => eq(s.name, `${written[0]}.main`)) : undefined);
}

/** Resolve a table reference to (schema id, table) using known metadata. */
export async function resolveTable(p: MetaProvider, parts: string[]): Promise<{ schema: string; name: string } | undefined> {
  const name = parts[parts.length - 1];
  if (parts.length > 1) {
    const sc = findSchema(p, parts.slice(0, -1));
    if (sc) return { schema: sc.name, name };
    if (p.kind === "duckdb" && parts.length === 2) return { schema: parts[0], name }; // results.x, files.x
    return { schema: parts.slice(0, -1).join("."), name };
  }
  const cached = p.cachedNamed ? p.cachedNamed(name) : p.cachedObjects().filter((o) => o.name.toLowerCase() === name.toLowerCase());
  const def = defaultSchema(p.schemas());
  const inDef = cached.find((o) => o.schema === def?.name);
  if (inDef || cached[0]) return { schema: (inDef ?? cached[0]).schema, name: (inDef ?? cached[0]).name };
  if (def) return { schema: def.name, name };
  return undefined;
}

async function columnsFor(
  p: MetaProvider,
  parts: string[],
): Promise<{ table: string; columns: string[]; roles?: Record<string, string>; comments?: Record<string, string> } | undefined> {
  if (parts.length === 1 && p.cteColumns) {
    const cte = await p.cteColumns(parts[0]);
    if (cte) return { table: parts[0], columns: cte };
  }
  const virt = p.virtualTables?.() ?? [];
  const last = parts[parts.length - 1].toLowerCase();
  const v = virt.find((t) => t.name.toLowerCase() === last && (parts.length === 1 || parts[parts.length - 2].toLowerCase() === t.schema.toLowerCase()));
  if (v) return { table: v.name, columns: v.columns };
  const r = await resolveTable(p, parts);
  if (!r) return undefined;
  const cols = await p.columns(r.schema, r.name);
  return cols ? { table: r.name, columns: cols, roles: p.columnRoles?.(r.schema, r.name), comments: p.columnComments?.(r.schema, r.name) } : undefined;
}

/**
 * Reference text for a table, always schema-qualified so it runs as
 * inserted (`public.orders`, `files.order_items`, `crm.customers`). The
 * catalog is added when the table is outside the session's catalog.
 */
export function tableApply(p: MetaProvider, o: DbObject): string {
  const k = p.kind;
  const def = defaultSchema(p.schemas());
  const known = (p.schemas() ?? []).find((s) => s.name === o.schema);
  const files = k === "duckdb" ? duckFilesPrefix(o.schema) : null;
  if (files) return `${files}.${quoteIdent(k, o.name)}`;
  if (k === "duckdb" && o.schema === "results.main") return `results.${quoteIdent(k, o.name)}`;
  let parts: string[];
  if (threeLevel(k) && (known?.catalog || o.schema.includes("."))) {
    const cat = known?.catalog ?? o.schema.slice(0, o.schema.indexOf("."));
    const sch = known ? schemaLabel(known) : o.schema.slice(cat.length + 1);
    // Same catalog as the session: schema.table resolves (BigQuery needs the project).
    parts = cat === def?.catalog && !traitsOf(k).always_qualify_catalog ? [sch] : [cat, sch];
  } else {
    parts = [o.schema];
  }
  if (traitsOf(k).whole_path_quotes) return "`" + [...parts, o.name].join(".") + "`";
  return [...parts, o.name].map((x) => quoteIdent(k, x)).join(".");
}

const MAX_TABLE_OPTIONS = 300;

/** Tables/views whose name matches `typed` (see matchRank), best first, at most `limit`. */
export function matchingRelations(objects: DbObject[], typed: string, limit: number): DbObject[] {
  const buckets: DbObject[][] = [[], [], [], []];
  for (const o of objects) {
    if (o.kind === "function" || o.kind === "procedure" || o.kind === "package" || o.kind === "sequence" || o.kind === "other") continue;
    const r = matchRank(o.name, typed);
    if (r >= 0) buckets[r].push(o);
    else if (commentMatches(o.comment, typed)) buckets[3].push(o);
  }
  const out: DbObject[] = [];
  for (const b of buckets) {
    for (const o of b) {
      if (out.length >= limit) return out;
      out.push(o);
    }
  }
  return out;
}

function tableOption(p: MetaProvider, o: DbObject, boost = 0): SqlOption {
  const def = defaultSchema(p.schemas());
  const sc = (p.schemas() ?? []).find((s) => s.name === o.schema);
  return {
    label: o.name,
    type: o.kind === "view" || o.kind === "materialized_view" ? "view" : "table",
    detail: o.schema === def?.name ? undefined : sc ? (sc.catalog ? `${sc.catalog}.${schemaLabel(sc)}` : sc.name) : o.schema,
    apply: tableApply(p, o),
    boost,
    match: o.comment,
  };
}

// ------------------------------------------------------------------ aliases

/** Words that can't be a table alias (`as`, `on`, `or`…). */
const RESERVED_ALIAS = new Set([
  "as", "at", "by", "do", "go", "if", "in", "is", "no", "of", "on", "or", "to", "all", "and", "any", "asc", "end", "for", "key", "not", "set",
  "top", "use", "desc", "from", "full", "into", "join", "left", "like", "null", "only", "over", "right", "some", "then", "true", "union",
  "user", "when", "with", "case", "cast", "else", "false", "group", "inner", "limit", "order", "outer", "table", "where", "select", "values",
  ...NOT_ALIAS,
]);

/**
 * Short alias for a table: the initials of its words (`customer_orders` →
 * `co`, `OrderItems` → `oi`, `orders` → `o`), made unique among `taken`.
 */
export function makeAlias(name: string, taken: Iterable<string>): string {
  const used = new Set([...taken].map((t) => t.toLowerCase()));
  const words = name
    .replace(/([a-z0-9])([A-Z])/g, "$1_$2")
    .split(/[^A-Za-z0-9]+/)
    .filter((w) => /^[A-Za-z]/.test(w));
  let base = words.map((w) => w[0]).join("").toLowerCase() || "t";
  if (base.length > 4) base = base.slice(0, 4);
  for (let n = 1; ; n++) {
    const a = n === 1 ? base : `${base}${n}`;
    if (!used.has(a) && !RESERVED_ALIAS.has(a)) return a;
  }
}

/** Is the word being completed a FROM/JOIN item (where an alias belongs)? */
function aliasPosition(before: string): boolean {
  const toks = before.match(new RegExp(`${IDENT}|[(),;*=<>!+\\-/]|\\S`, "g")) ?? [];
  const last = toks[toks.length - 1]?.toLowerCase();
  if (last === "from" || last === "join") return true;
  if (last !== ",") return false;
  for (let j = toks.length - 2; j >= 0; j--) {
    const t = toks[j].toLowerCase();
    if (t === "from") return true;
    if (TABLE_KEYWORDS.has(t) || EXPR_KEYWORDS.has(t) || t === "(" || t === ")") return false;
  }
  return false;
}

/** Something already follows the word (the rest of a name, or an alias). */
function aliasFollows(after: string): boolean {
  if (/^[\w$."`[]/.test(after)) return true;
  const m = new RegExp(`^\\s+(?:as\\s+)?(${IDENT})`, "i").exec(after);
  return !!m && !NOT_ALIAS.has(m[1].toLowerCase()) && !RESERVED_ALIAS.has(m[1].toLowerCase());
}

// ------------------------------------------------------------------ routines

function routineOption(p: MetaProvider, o: DbObject, insert: string, boost = 0): SqlOption {
  const def = defaultSchema(p.schemas());
  const where = o.schema === def?.name ? undefined : o.schema;
  if (o.kind === "package") return { label: o.name, type: "package", detail: where ? `${where} · package` : "package", apply: `${insert}.`, reopen: true, boost };
  const type = o.kind === "procedure" ? "procedure" : "function";
  return { label: o.name, type, detail: where ? `${where} · ${type}` : type, apply: `${insert}(`, boost };
}

/** Routine reference as inserted: schema-qualified, so it runs as is. */
function routineApply(p: MetaProvider, o: DbObject): string {
  return tableApply(p, o);
}

/** The package `path` names (`pkg` or `schema.pkg`), if any. */
async function findPackage(p: MetaProvider, path: string[]): Promise<{ schema: string; name: string } | undefined> {
  if (!p.packageMembers || path.length > 2) return undefined;
  const name = path[path.length - 1].toLowerCase();
  const schema = path.length === 2 ? findSchema(p, [path[0]])?.name ?? path[0] : null;
  const isPkg = (o: DbObject) => o.kind === "package" && o.name.toLowerCase() === name && (!schema || o.schema.toLowerCase() === schema.toLowerCase());
  const cached = (p.cachedNamed ? p.cachedNamed(name) : p.cachedObjects()).find(isPkg);
  if (cached) return cached;
  const def = defaultSchema(p.schemas());
  const found = ((await p.routines?.(schema, path[path.length - 1])) ?? []).filter(isPkg);
  return found.find((o) => o.schema === def?.name) ?? found[0];
}

// ------------------------------------------------------------------ entry point

/**
 * Completions at `pos` in `doc`. `explicit` = invoked with Ctrl-Space (show
 * suggestions even without typed text). Returns null when nothing fits.
 */
export async function completeSql(doc: string, pos: number, provider: MetaProvider, explicit = false): Promise<SqlCompletion | null> {
  // Read the schema list once per request (it is consulted per table option).
  const schemaList = provider.schemas();
  const p: MetaProvider = { ...provider, schemas: () => schemaList };
  const clean = blankLiterals(doc, lexOptionsFor(provider.kind));
  // Inside a string or comment: no completion.
  if (clean[pos - 1] === " " && doc[pos - 1] !== " " && doc[pos - 1] !== "\n" && doc[pos - 1] !== "\t") return null;
  const [s0] = statementBounds(clean, pos);
  const stmtBefore = clean.slice(s0, pos);
  const [, s1] = statementBounds(clean, pos);
  const stmt = clean.slice(s0, s1);

  // Current token: dotted path ending at the cursor.
  let start = pos;
  while (start > s0) {
    const c = clean[start - 1];
    // A quoted part as a whole: it may hold spaces (`"my schema".`).
    const open = c === '"' || c === "`" ? c : c === "]" ? "[" : null;
    if (open && start - 1 > s0) {
      const at = clean.lastIndexOf(open, start - 2);
      if (at >= s0 && !clean.slice(at, start).includes("\n")) {
        start = at;
        continue;
      }
    }
    if (!/[\w$."`[\]]/.test(c)) break;
    start--;
  }
  let token = clean.slice(start, pos);
  if (!PATH_RE.test(token)) {
    // Keep only the trailing simple word.
    const m = /[A-Za-z_][\w$]*$/.exec(token);
    start = pos - (m ? m[0].length : 0);
    token = m ? m[0] : "";
  }
  const parts = splitPath(token);
  const typedRaw = parts[parts.length - 1];
  const typed = unquote(typedRaw);
  const wordFrom = pos - typedRaw.length;
  if (!explicit && parts.length === 1 && typed.length === 0) return null;
  if (/^\d/.test(typed)) return null;

  const ctx = clauseContext(clean.slice(s0, start));
  const refs = tableRefs(stmt);
  const ctes = cteNames(stmt);
  const k = p.kind;
  // Picking a table in FROM/JOIN also writes an alias (`public.orders o`),
  // unless one is already there.
  const withAlias = aliasPosition(clean.slice(s0, start)) && !aliasFollows(clean.slice(pos, pos + 200));
  const taken = new Set<string>(ctes);
  for (const r of refs) {
    if (r.alias) taken.add(r.alias);
    taken.add(r.parts[r.parts.length - 1]);
  }
  /** Add an alias to a table option inserted in FROM/JOIN. */
  const aliased = (o: SqlOption, table: string): SqlOption => (withAlias ? { ...o, apply: `${o.apply ?? o.label} ${makeAlias(table, taken)}` } : o);

  // ---- dotted path: alias.col, schema.table, catalog.schema, results.x
  if (parts.length > 1) {
    const path = parts.slice(0, -1).map(unquote);
    const opts: SqlOption[] = [];
    // alias. / table. → columns
    if (path.length === 1) {
      const ref = refs.find((r) => r.alias?.toLowerCase() === path[0].toLowerCase() || (!r.alias && r.parts[r.parts.length - 1].toLowerCase() === path[0].toLowerCase()));
      if (ref) {
        const c = await columnsFor(p, ref.parts);
        for (const col of c?.columns ?? []) {
          const role = c?.roles?.[col.toLowerCase()];
          opts.push({ label: col, type: "column", detail: role ? `${c?.table} · ${role}` : c?.table, apply: quoteIdent(k, col), boost: role ? 12 : 10, match: c?.comments?.[col.toLowerCase()] });
        }
      }
    }
    // virtual schemas (DuckDB results.)
    for (const v of p.virtualTables?.() ?? []) {
      if (path.length === 1 && v.schema.toLowerCase() === path[0].toLowerCase()) opts.push(aliased({ label: v.name, type: "table", detail: v.schema, apply: quoteIdent(k, v.name) }, v.name));
    }
    // catalog. → schemas
    if (threeLevel(k) && path.length === 1) {
      for (const s of p.schemas() ?? []) {
        if (s.catalog && s.catalog.toLowerCase() === path[0].toLowerCase()) {
          opts.push({ label: schemaLabel(s), type: "schema", detail: s.catalog, apply: `${quoteIdent(k, schemaLabel(s))}.`, reopen: true });
        }
      }
    }
    // schema. → tables (and, outside FROM, functions/procedures/packages)
    const sc = findSchema(p, path);
    if (sc) {
      const objs = matchingRelations((await p.objects(sc.name, typed)) ?? [], typed, MAX_TABLE_OPTIONS);
      for (const o of objs) {
        opts.push(aliased({ label: o.name, type: o.kind === "view" || o.kind === "materialized_view" ? "view" : "table", detail: schemaLabel(sc), apply: quoteIdent(k, o.name), match: o.comment }, o.name));
      }
      if (ctx !== "table" && p.routines) {
        for (const o of await p.routines(sc.name, typed)) {
          if (o.schema.toLowerCase() === sc.name.toLowerCase() && (ctx !== "expr" || o.kind !== "procedure")) opts.push(routineOption(p, o, quoteIdent(k, o.name), -1));
        }
      }
    }
    // pkg. / schema.pkg. → the package's functions and procedures
    if (ctx !== "table" && !opts.some((o) => o.type === "column")) {
      const pkg = await findPackage(p, path);
      if (pkg) {
        for (const m of await p.packageMembers!(pkg.schema, pkg.name)) {
          if (ctx === "expr" && m.kind === "procedure") continue; // not callable in SQL
          opts.push({ label: m.name, type: m.kind === "procedure" ? "procedure" : "function", detail: pkg.name, apply: `${quoteIdent(k, m.name)}(` });
        }
      }
    }
    // schema.table. (or catalog.schema.table.) → columns
    if (!opts.length || path.length >= 2) {
      const c = await columnsFor(p, path);
      for (const col of c?.columns ?? []) opts.push({ label: col, type: "column", detail: c?.table, apply: quoteIdent(k, col), match: c?.comments?.[col.toLowerCase()] });
    }
    const ranked = filterRank(opts, typed);
    return ranked.length ? { from: wordFrom, options: ranked } : null;
  }

  // ---- single word
  const opts: SqlOption[] = [];
  const fns = [...FUNCTIONS, ...(DIALECT_FUNCTIONS[k] ?? [])];
  if (ctx === "start" || (stmtBefore.trim() === "" && !typed)) {
    opts.push(...kw(STATEMENT_START, typed, 5));
    // Procedure calls: `BEGIN pkg.proc…`, `CALL proc(…)`, `EXEC proc`.
    if (typed.length >= 2 && p.routines) for (const o of await p.routines(null, typed)) opts.push(routineOption(p, o, routineApply(p, o)));
  } else if (ctx === "table") {
    // Tables of the connection: cached first, then server search. On big
    // catalogs (10k+ tables) only names matching the typed text are turned
    // into options, best matches first.
    const def = defaultSchema(p.schemas());
    const cached = matchingRelations(p.cachedObjects(), typed, MAX_TABLE_OPTIONS);
    for (const o of cached) opts.push(aliased(tableOption(p, o, o.schema === def?.name ? 3 : 1), o.name));
    if (typed.length >= 1) {
      for (const o of await p.searchTables(typed)) opts.push(aliased(tableOption(p, o, o.schema === def?.name ? 3 : 1), o.name));
    }
    for (const c of ctes) opts.push(aliased({ label: c, type: "table", detail: "CTE", boost: 6 }, c));
    for (const v of p.virtualTables?.() ?? []) opts.push(aliased({ label: v.name, type: "table", detail: v.schema, apply: `${v.schema}.${quoteIdent(k, v.name)}` }, v.name));
    // Namespaces to drill into.
    const schemas = p.schemas() ?? [];
    const cats = new Set<string>();
    for (const s of schemas) {
      if (threeLevel(k) && s.catalog) {
        cats.add(s.catalog);
        if (s.catalog === def?.catalog) opts.push({ label: schemaLabel(s), type: "schema", apply: `${quoteIdent(k, schemaLabel(s))}.`, reopen: true });
      } else opts.push({ label: s.name, type: "schema", apply: `${quoteIdent(k, s.name)}.`, reopen: true });
    }
    for (const c of cats) opts.push({ label: c, type: "catalog", apply: `${quoteIdent(k, c)}.`, reopen: true });
    if (k === "duckdb") opts.push({ label: "results", type: "schema", detail: "outputs", apply: "results.", reopen: true });
    opts.push(...kw(["SELECT", "LATERAL"], typed, -5));
  } else if (ctx === "after_table") {
    opts.push(...kw(AFTER_TABLE, typed, 5));
  } else {
    // Expression: columns of the statement's tables, aliases, functions, keywords.
    const cols = await Promise.all(refs.map((r) => columnsFor(p, r.parts)));
    cols.forEach((c, i) => {
      for (const col of c?.columns ?? []) {
        const role = c!.roles?.[col.toLowerCase()];
        // Key columns first: filtering/joining on them is fast.
        opts.push({ label: col, type: "column", detail: role ? `${c!.table} · ${role}` : c!.table, apply: quoteIdent(k, col), boost: role ? 12 : 10, match: c!.comments?.[col.toLowerCase()] });
      }
      const r = refs[i];
      opts.push({ label: r.alias ?? r.parts[r.parts.length - 1], type: "alias", detail: r.alias ? r.parts.join(".") : "table", apply: `${quoteIdent(k, r.alias ?? r.parts[r.parts.length - 1])}.`, reopen: true, boost: 4 });
    });
    // ClickHouse function names are case-sensitive (`toDate`, `countIf`): inserted as they are written, whatever case was typed.
    const fnOptions = k === "clickhouse" ? fns.map((w): SqlOption => ({ label: w, type: "function", boost: 2 })) : kw(fns, typed, 2, "function");
    opts.push(...fnOptions.map((f) => ({ ...f, apply: `${f.label}(` })));
    // The connection's own functions and packages (procedures can't be used in SQL).
    if (typed.length >= 1 && p.routines) {
      for (const o of await p.routines(null, typed)) if (o.kind !== "procedure") opts.push(routineOption(p, o, routineApply(p, o), 1));
    }
    opts.push(...kw(IN_EXPRESSION, typed, 1));
  }
  const ranked = filterRank(opts, typed);
  return ranked.length ? { from: wordFrom, options: ranked } : null;
}
