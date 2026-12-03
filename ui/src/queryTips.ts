// Query tips for slow statements: once a statement has run longer than the
// slow-query threshold (Settings → Queries, default 1 minute), look at the
// tables it uses (indexes, partitions, cluster keys) and suggest how to make
// it cheaper. Computed while it is still running, on the connection's
// metadata session (not the busy one), and refreshed when the run ends.
// Shown above the result and as underlines on the statement.
//
// Column types add more (backend `type_hints`): on Oracle, columns of types
// slow to fetch (XMLTYPE, LOBs, objects…) with a rewrite that selects them
// as text; on Oracle, MySQL and SQL Server, filters that convert the column
// (`recid = 123` on a text column) with the literal quoted.
import { api } from "./lib/api";
import type { TypeHints } from "./lib/bindings/TypeHints";
import type { TypedColumn } from "./lib/bindings/TypedColumn";
import { analyzeStatement, refsWithPos, type HintLevel, type LayoutRef } from "./lib/queryHints";
import type { ColumnMeta, ConnectorKind, PlannedStatement, TableLayout } from "./lib/types";

export interface RunTip {
  statementIndex: number;
  /** Document offsets of the highlighted text (statement start + offset). */
  from: number;
  to: number;
  level: HintLevel;
  message: string;
}

/** A table used by the run, for the editor's hover card. */
export interface RunTable {
  from: number;
  to: number;
  title: string;
  layout: TableLayout;
}

export interface RunTips {
  tips: RunTip[];
  tables: RunTable[];
  /** Statements analysed (their SQL as run, to check the editor still shows it). */
  statements: { index: number; start: number; sql: string }[];
  /** Tables whose layout could not be read. */
  unavailable: { table: string; error: string }[];
  /** Statements the type hints can rewrite ("Rewrite"): `sql` as it was written, at `start`. */
  rewrites?: RunRewrite[];
}

export interface RunRewrite {
  statementIndex: number;
  start: number;
  sql: string;
  rewrite: string;
}

type TypeHintFetch = (connId: string, written: string, bound: string | null, result: TypedColumn[]) => Promise<TypeHints>;

/** Engines with column-type hints (the backend's `type_hints_supported`). */
export const TYPE_HINT_KINDS: ReadonlySet<string> = new Set(["oracle", "mysql", "mssql"]);

type Fetch = (connId: string, tables: string[]) => Promise<{ written: string; layout?: TableLayout | null; error?: string | null }[]>;

const TTL = 5 * 60_000;
const cache = new Map<string, { at: number; layout: TableLayout | null; error?: string }>();

/** Layouts for references as written, cached per connection for a few minutes. */
async function layoutsFor(connId: string, written: string[], fetch: Fetch): Promise<Map<string, { layout: TableLayout | null; error?: string }>> {
  const key = (w: string) => `${connId}|${w.toLowerCase()}`;
  const now = Date.now();
  const missing = [...new Set(written)].filter((w) => {
    const c = cache.get(key(w));
    return !c || now - c.at > TTL;
  });
  if (missing.length) {
    const got = await fetch(connId, missing);
    for (const g of got) cache.set(key(g.written), { at: now, layout: g.layout ?? null, error: g.error ?? undefined });
  }
  const out = new Map<string, { layout: TableLayout | null; error?: string }>();
  for (const w of written) {
    const c = cache.get(key(w));
    if (c) out.set(w, c);
  }
  return out;
}

export function clearTipCache() {
  cache.clear();
}

/** Statements worth tips: reads (and changes that filter rows) that finished. */
/** Default slow-query threshold (Settings → Queries). */
export const DEFAULT_SLOW_QUERY_SECONDS = 60;

function analysable(s: { plan: PlannedStatement; status: string }): boolean {
  const k = s.plan.classification.kind;
  return (s.status === "done" || s.status === "running") && (k === "read" || k === "dml");
}

/**
 * Statements that count as slow at `now`: finished after running at least
 * `thresholdMs`, or still running for that long. A threshold of 0 or less
 * turns tips off.
 */
/**
 * Statements slow enough for tips. Time spent downloading a result after the
 * server has finished (e.g. Databricks external links) doesn't count: a
 * statement being downloaded is not checked, and a finished one is judged
 * by its time on the server.
 */
export function slowStatements<T extends { status: string; durationMs?: number; startedAt?: number; downloading?: boolean; serverMs?: number }>(statements: T[], thresholdMs: number, now: number): T[] {
  if (!(thresholdMs > 0)) return [];
  return statements.filter((s) =>
    s.status === "running"
      ? !s.downloading && s.startedAt !== undefined && now - s.startedAt >= thresholdMs
      : s.status === "done" && (s.serverMs ?? s.durationMs ?? 0) >= thresholdMs,
  );
}

/**
 * Tips for the finished statements of a run. Tables are resolved by the
 * backend (knowledge index, then the live connection), so this works whether
 * or not the explorer has loaded them.
 */
export async function computeRunTips(
  connId: string,
  kind: ConnectorKind | undefined,
  statements: { plan: PlannedStatement; status: string; written?: string; result?: { columns: ColumnMeta[] } }[],
  fetch: Fetch = (c, t) => api.hintLayouts(c, t),
  fetchTypes: TypeHintFetch = (c, w, b, r) => api.typeHints(c, w, b, r),
): Promise<RunTips> {
  const out: RunTips = { tips: [], tables: [], statements: [], unavailable: [] };
  const todo = statements.filter(analysable).slice(0, 20);
  const refs = todo.map((s) =>
    refsWithPos(s.written ?? s.plan.sql, kind).filter((r) => !(kind === "duckdb" && r.parts[0]?.toLowerCase() === "results")),
  );
  const written = refs.flat().map((r) => r.parts.join("."));
  const typed = kind && TYPE_HINT_KINDS.has(kind);
  if (!written.length && !typed) return out;
  // Layouts and type hints are asked together; either may fail alone.
  const [layouts, types] = await Promise.all([
    written.length ? layoutsFor(connId, written, fetch).catch(() => new Map<string, { layout: TableLayout | null; error?: string }>()) : new Map<string, { layout: TableLayout | null; error?: string }>(),
    Promise.all(
      todo.map((s) => {
        if (!typed) return null;
        const text = s.written ?? s.plan.sql;
        const result = (s.result?.columns ?? []).filter((c) => c.db_type).map((c) => ({ name: c.name, data_type: c.db_type! }));
        return fetchTypes(connId, text, s.plan.sql === text ? null : s.plan.sql, result).catch(() => null);
      }),
    ),
  ]);
  const reported = new Set<string>();
  todo.forEach((s, i) => {
    const known: LayoutRef[] = [];
    for (const ref of refs[i]) {
      const w = ref.parts.join(".");
      const l = layouts.get(w);
      if (l?.layout) {
        known.push({ ref, layout: l.layout });
        out.tables.push({ from: s.plan.start + ref.from, to: s.plan.start + ref.to, title: w, layout: l.layout });
      } else if (l?.error && !reported.has(w.toLowerCase())) {
        reported.add(w.toLowerCase());
        out.unavailable.push({ table: w, error: l.error });
      }
    }
    // Positions in the editor count in the text as written.
    const text = s.written ?? s.plan.sql;
    out.statements.push({ index: s.plan.index, start: s.plan.start, sql: text });
    for (const h of analyzeStatement(text, known, kind)) {
      out.tips.push({ statementIndex: s.plan.index, from: s.plan.start + h.from, to: s.plan.start + h.to, level: h.level, message: h.message });
    }
    const t = types[i];
    if (!t) return;
    for (const h of t.hints) {
      // Not placed (parameters the parser couldn't read): the whole statement.
      const [from, to] = h.to > h.from ? [h.from, h.to] : [0, text.length];
      out.tips.push({ statementIndex: s.plan.index, from: s.plan.start + from, to: s.plan.start + to, level: h.kind === "date_text" ? "info" : "warn", message: h.message });
    }
    if (t.rewrite && t.rewrite !== text) (out.rewrites ??= []).push({ statementIndex: s.plan.index, start: s.plan.start, sql: text, rewrite: t.rewrite });
  });
  return out;
}

/**
 * Message asking the AI to make one statement faster. Its context is only
 * that statement (sent as the selection) plus its tips and the layouts of
 * the tables it uses; not the rest of the editor or the result.
 */
export function optimizePrompt(tips: RunTips, statementIndex: number, durationMs?: number): string | null {
  const st = tips.statements.find((s) => s.index === statementIndex);
  if (!st) return null;
  const end = st.start + st.sql.length;
  const mine = tips.tips.filter((t) => t.statementIndex === statementIndex);
  const lines = [`Make this query faster${durationMs ? ` (it ran for ${Math.round(durationMs / 1000)} s)` : ""}. Keep the same results.`];
  if (mine.length) {
    lines.push("", "[Query tips]");
    for (const t of mine) lines.push(`- ${t.message} (at: ${st.sql.slice(t.from - st.start, t.to - st.start).replace(/\s+/g, " ").slice(0, 120)})`);
  }
  const seen = new Set<string>();
  const tables = tips.tables.filter((t) => t.from >= st.start && t.to <= end && !seen.has(t.title.toLowerCase()) && seen.add(t.title.toLowerCase()));
  if (tables.length) {
    lines.push("", "[Table layouts]");
    for (const t of tables) {
      const l = t.layout;
      const parts: string[] = [];
      if (l.row_estimate !== undefined) parts.push(`~${l.row_estimate} rows`);
      if (l.partition_by.length) parts.push(`partitioned by ${l.partition_kind ? `${l.partition_kind} ` : ""}(${l.partition_by.join(", ")})${l.requires_partition_filter ? ", partition filter required" : ""}`);
      if (l.cluster_by.length) parts.push(`clustered by (${l.cluster_by.join(", ")})`);
      for (const i of l.indexes.slice(0, 12)) parts.push(`${i.primary ? "primary key" : i.unique ? "unique index" : "index"} ${i.name} (${i.columns.join(", ")})`);
      if (l.indexes.length > 12) parts.push(`${l.indexes.length - 12} more indexes`);
      parts.push(...l.notes);
      lines.push(`- ${t.title}: ${parts.join("; ") || "no indexes, partitions or cluster keys"}`);
    }
  }
  return lines.join("\n");
}
