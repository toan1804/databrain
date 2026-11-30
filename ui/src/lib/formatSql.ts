// SQL formatting for the editor (selection or whole script), per dialect.
import { format, type SqlLanguage } from "sql-formatter";
import type { ConnectorKind } from "./types";
import type { CombinedPartView } from "./bindings/CombinedPartView";
import type { CombinedStatementView } from "./bindings/CombinedStatementView";
import { traitsOf } from "./sourceTraits";

export function formatterDialect(kind: ConnectorKind | undefined): SqlLanguage {
  return (traitsOf(kind).formatter || "sql") as SqlLanguage;
}

/** Where a parameter (`:name`, Oracle `&name`) is in the text (UTF-16 offsets). */
export interface Span {
  from: number;
  to: number;
}

/**
 * `sql` with each parameter replaced by a placeholder word the formatter
 * reads as a plain name, and how to put them back. The formatter's own
 * parameter rules differ by dialect: most refuse `:name`, and some split it
 * into `: name`, which no longer is a parameter.
 */
export function protectParams(sql: string, params: Span[]): { text: string; restore: (s: string) => string } {
  const spans = params.filter((p) => p.from >= 0 && p.to <= sql.length && p.from < p.to).sort((a, b) => a.from - b.from);
  if (!spans.length) return { text: sql, restore: (s) => s };
  let tag = "dbparam";
  while (sql.includes(tag)) tag += "x";
  const originals: string[] = [];
  let text = "";
  let at = 0;
  for (const p of spans) {
    if (p.from < at) continue; // overlapping: keep the first
    text += sql.slice(at, p.from) + `${tag}${originals.length}${tag}`;
    originals.push(sql.slice(p.from, p.to));
    at = p.to;
  }
  text += sql.slice(at);
  const re = new RegExp(`${tag}(\\d+)${tag}`, "g");
  return { text, restore: (s) => s.replace(re, (_, i: string) => originals[Number(i)]) };
}

/**
 * Format `sql` for a connection kind. Keeps the leading indentation and
 * trailing whitespace of the original (so a formatted selection sits where it
 * was). Falls back to the generic dialect when the engine's parser rejects it;
 * throws when neither can parse it. `params` are the parameters in `sql`
 * (from the backend's `sql_parameters`): kept exactly as written.
 */
export function formatSql(sql: string, kind: ConnectorKind | undefined, opts: { tabWidth?: number; uppercase?: boolean; params?: Span[] } = {}): string {
  const lead = sql.match(/^\s*/)?.[0] ?? "";
  const trail = sql.match(/\s*$/)?.[0] ?? "";
  const body0 = sql.trim();
  if (!body0) return sql;
  // Parameters' offsets in the trimmed body.
  const { text: body, restore } = protectParams(
    body0,
    (opts.params ?? []).map((p) => ({ from: p.from - lead.length, to: p.to - lead.length })),
  );
  if (traitsOf(kind).language !== "sql") throw new Error(`Format works on SQL; ${traitsOf(kind).name} queries are left as written`);
  // Indent continuation lines like the first line (selection inside a block).
  const indent = lead.slice(lead.lastIndexOf("\n") + 1);
  const run = (language: SqlLanguage) =>
    format(body, {
      language,
      tabWidth: opts.tabWidth ?? 2,
      keywordCase: opts.uppercase === false ? "preserve" : "upper",
      linesBetweenQueries: 1,
    });
  let out: string;
  try {
    out = run(formatterDialect(kind));
  } catch (e) {
    if (formatterDialect(kind) === "sql") throw e;
    out = run("sql");
  }
  out = restore(out);
  if (indent) out = out.split("\n").map((l, i) => (i === 0 || !l ? l : indent + l)).join("\n");
  return lead + out + trail;
}

/** What formatting asks the backend (injected: tests, and no backend outside the app). */
export interface FormatDeps {
  /** `combined_parts`: the combined statements of a text and their parts. */
  combinedParts: (kind: ConnectorKind, text: string) => Promise<CombinedStatementView[]>;
  /** `sql_parameters`: where the parameters are, in a dialect. */
  sqlParameters: (kind: ConnectorKind, text: string) => Promise<Span[]>;
}

/** A text formatted, and what was left as written in it (and why). */
export interface Formatted {
  text: string;
  notes: string[];
}

/** Text that may hold a combined statement (as `useCombinedParts` asks). */
const mayHaveParts = (text: string) => text.includes("@") && /\bwith\b/i.test(text);

const kindName = (kind: ConnectorKind) => traitsOf(kind).name;

/**
 * Format `doc` from `from` to `to` (the selection, or all of it) for a tab
 * of `kind` (docs/design/combined-phase3.md §3). Combined statements are
 * formatted part by part ([`formatScript`]). A selection inside one part's
 * SQL is formatted in that part's dialect; one that cuts a combined
 * statement otherwise is refused (it would be read in the tab's dialect).
 */
export async function formatRange(doc: string, from: number, to: number, kind: ConnectorKind | undefined, deps: FormatDeps): Promise<Formatted> {
  const text = doc.slice(from, to);
  if ((from > 0 || to < doc.length) && mayHaveParts(doc)) {
    for (const s of await deps.combinedParts(kind ?? "duckdb", doc)) {
      if (s.end <= from || to <= s.start || (from <= s.start && s.end <= to)) continue;
      const p = s.parts.find((p) => p.inner_start <= from && to <= p.inner_end);
      if (!p || s.loose) throw new Error("select a whole combined query, or text inside one of its parts");
      if (!p.connection) throw new Error(`part \`${p.name}\`: ${p.unknown ?? "its connection isn't known"}`);
      const k = p.connection.kind;
      return { text: formatSql(text, k, { params: await deps.sqlParameters(k, text).catch(() => []) }), notes: [] };
    }
  }
  return formatScript(text, kind, deps);
}

/**
 * Format a script for a tab of `kind`. Statements outside combined queries
 * as [`formatSql`] does; a combined statement part by part: each part's SQL
 * in its connection's dialect, the query around the parts as DuckDB with
 * each part's body replaced by a placeholder (a tag that can't occur in the
 * text, as [`protectParams`] makes), then the bodies put back indented under
 * their CTE. A part that doesn't format (an unknown connection, SQL its
 * dialect's formatter can't read) is left as written, and so is a statement
 * that can't be read as a combined query; `notes` say which.
 */
export async function formatScript(text: string, kind: ConnectorKind | undefined, deps: FormatDeps, opts: { tabWidth?: number } = {}): Promise<Formatted> {
  const plain = async (seg: string) => {
    if (!seg.trim()) return seg;
    const params = kind ? await deps.sqlParameters(kind, seg).catch(() => []) : [];
    return formatSql(seg, kind, { params, tabWidth: opts.tabWidth });
  };
  const stmts = mayHaveParts(text) ? await deps.combinedParts(kind ?? "duckdb", text).catch(() => [] as CombinedStatementView[]) : [];
  if (!stmts.length) return { text: await plain(text), notes: [] };
  const notes: string[] = [];
  let out = "";
  let at = 0;
  for (const s of [...stmts].sort((a, b) => a.start - b.start)) {
    if (s.start < at || s.end > text.length) continue;
    // The statement's own `;` stays with it (the text after it is formatted on its own).
    let end = s.end;
    const semi = /^\s*;/.exec(text.slice(end));
    if (semi) end += semi[0].length;
    out += await plain(text.slice(at, s.start));
    const written = text.slice(s.start, s.end);
    let done: string | null = null;
    if (s.loose) notes.push("a statement holding `AS (@` that isn't a combined query");
    else if (s.error || !s.parts.length) notes.push(`a combined query that can't be read${s.error ? ` (${s.error.message})` : ""}`);
    else done = await formatCombined(text, s, deps, notes, opts.tabWidth ?? 2);
    if (done !== null) {
      // Lined up under where the statement starts, as a selection is.
      const line = text.slice(text.lastIndexOf("\n", s.start - 1) + 1, s.start);
      const indent = /^\s*$/.test(line) ? line : "";
      if (indent) done = done.split("\n").map((l, i) => (i === 0 || !l ? l : indent + l)).join("\n");
    }
    out += (done ?? written) + text.slice(s.end, end);
    at = end;
  }
  out += await plain(text.slice(at));
  return { text: out, notes };
}

/** One combined statement `s` of `text`, formatted; `null` when it can't be (left as written). */
async function formatCombined(text: string, s: CombinedStatementView, deps: FormatDeps, notes: string[], tabWidth: number): Promise<string | null> {
  const stmt = text.slice(s.start, s.end);
  const parts = [...s.parts].sort((a, b) => a.body_start - b.body_start);
  const rel = (n: number) => n - s.start;
  if (parts.some((p, i) => rel(p.body_start) < 0 || rel(p.body_end) > stmt.length || p.inner_start > p.inner_end || (i > 0 && p.body_start < parts[i - 1].body_end))) {
    notes.push("a combined query whose parts moved while it was formatted");
    return null;
  }
  let tag = "dbpart";
  while (stmt.includes(tag)) tag += "x";
  // The query around the parts, each body `(SELECT <tag>i<tag>)`.
  let outer = "";
  let at = 0;
  parts.forEach((p, i) => {
    outer += stmt.slice(at, rel(p.body_start)) + `(SELECT ${tag}${i}${tag})`;
    at = rel(p.body_end);
  });
  outer += stmt.slice(at);
  let formatted: string;
  try {
    formatted = formatSql(outer, "duckdb", { params: await deps.sqlParameters("duckdb", outer).catch(() => []), tabWidth });
  } catch (e) {
    notes.push(`a combined query whose outer query didn't format (${e instanceof Error ? e.message : String(e)})`);
    return null;
  }
  for (const [i, p] of parts.entries()) {
    const re = new RegExp(`\\(\\s*select\\s+${tag}${i}${tag}\\s*\\)`, "i");
    const m = re.exec(formatted);
    if (!m) {
      notes.push("a combined query the formatter rearranged");
      return null;
    }
    const lineStart = formatted.lastIndexOf("\n", m.index - 1) + 1;
    const lineIndent = /^\s*/.exec(formatted.slice(lineStart))?.[0] ?? "";
    const inner = lineIndent + " ".repeat(tabWidth);
    const body = await formatPart(text, p, notes, deps, tabWidth);
    const lines = body.split("\n").map((l) => (l.trim() ? inner + l : ""));
    const put = `(\n${lines.join("\n")}\n${lineIndent})`;
    formatted = formatted.slice(0, m.index) + put + formatted.slice(m.index + m[0].length);
  }
  return formatted;
}

/** What goes inside part `p`'s parentheses: `@connection`, then its SQL (formatted, or as written). */
async function formatPart(text: string, p: CombinedPartView, notes: string[], deps: FormatDeps, tabWidth: number): Promise<string> {
  // What is between `(` and the part's SQL: `@connection` (and any comment before it).
  const head = text
    .slice(p.body_start + 1, p.inner_start)
    .split("\n")
    .map((l) => l.trim())
    .filter(Boolean)
    .join("\n");
  const written = text.slice(p.inner_start, p.inner_end).trim();
  // As written: its lines as they are, only their common indentation taken off.
  const asWritten = () => {
    const ls = written.split("\n");
    const rest = ls.slice(1).filter((l) => l.trim());
    const cut = rest.length ? Math.min(...rest.map((l) => /^\s*/.exec(l)![0].length)) : 0;
    return [ls[0], ...ls.slice(1).map((l) => l.slice(Math.min(cut, /^\s*/.exec(l)![0].length)))].join("\n");
  };
  let sql: string;
  if (!p.connection) {
    notes.push(`part \`${p.name}\` (${p.unknown ?? "its connection isn't known"})`);
    sql = asWritten();
  } else {
    const k = p.connection.kind;
    try {
      sql = formatSql(written, k, { params: await deps.sqlParameters(k, written).catch(() => []), tabWidth });
    } catch {
      notes.push(`part \`${p.name}\` (it didn't format as ${kindName(k)})`);
      sql = asWritten();
    }
  }
  return `${head}\n${sql}`;
}
