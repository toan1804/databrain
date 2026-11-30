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
  // Not when that would shift quoted text across lines (its value).
  if (indent && !quotedAcrossLines(out, kind ?? "duckdb")) out = out.split("\n").map((l, i) => (i === 0 || !l ? l : indent + l)).join("\n");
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
      // `AS (@` only in a string or a comment: an ordinary statement.
      if (s.loose && !holdsPartRef(doc.slice(s.start, s.end), kind)) continue;
      if (s.loose) throw new Error("this statement holds `AS (@` but doesn't read as a combined query: select all of it to leave it as written");
      const p = s.parts.find((p) => p.inner_start <= from && to <= p.inner_end);
      if (!p) throw new Error("select a whole combined query, or text inside one of its parts");
      if (!p.connection) throw new Error(`part \`${p.name}\`: ${p.unknown ?? "its connection isn't known"}`);
      const k = p.connection.kind;
      return { text: formatSql(text, k, { params: await deps.sqlParameters(k, text).catch(() => []) }), notes: [] };
    }
  }
  return formatScript(text, kind, deps);
}

/** How a dialect quotes and comments (its traits' `syntax`). */
interface Quoting {
  backslash_escapes?: boolean;
  dash_comment_needs_space?: boolean;
  backslash_in_double_quotes?: boolean;
  backslash_in_backticks?: boolean;
  backtick?: boolean;
  brackets?: boolean;
  bracket_doubling?: boolean;
  dollar?: string;
  escape_strings?: boolean;
  hash_comment?: boolean;
  slash_comment?: boolean;
  nested_block_comments?: boolean;
  q_quotes?: boolean;
  raw_strings?: boolean;
  triple_quotes?: boolean;
}

const CLOSE: Record<string, string> = { "[": "]", "(": ")", "{": "}", "<": ">" };

/**
 * The comments and quoted text (strings, quoted names) of `sql` as `kind`'s
 * dialect reads them, from its traits: the reading of the backend's
 * statement splitter (`skip_token` in connector-core's `sql/splitter.rs`),
 * in its order, so both see the same quotes. One not closed runs to the end.
 */
function quotedSpans(sql: string, kind: ConnectorKind): { start: number; end: number; quoted: boolean }[] {
  const t = (traitsOf(kind) as unknown as { syntax?: Quoting }).syntax ?? {};
  const out: { start: number; end: number; quoted: boolean }[] = [];
  const n = sql.length;
  // The character before `k` continues a name (`x.r'…'` is no raw string).
  const ident = (k: number) => k > 0 && (/[\w$.]/.test(sql[k - 1]) || sql.charCodeAt(k - 1) >= 0x80);
  const line = (k: number) => {
    const j = sql.indexOf("\n", k);
    return j < 0 ? n : j;
  };
  // `skip_quoted`: a doubled quote is one; with `backslash`, `\` escapes.
  const quotedEnd = (k: number, q: string, backslash: boolean) => {
    let j = k + 1;
    while (j < n) {
      if (backslash && sql[j] === "\\") j += 2;
      else if (sql[j] === q) {
        if (sql[j + 1] === q) j += 2;
        else return j + 1;
      } else j++;
    }
    return n;
  };
  const token = (i: number): [number, boolean] | null => {
    const c = sql[i];
    const next = sql[i + 1];
    if (c === "-" && next === "-" && (!t.dash_comment_needs_space || i + 2 >= n || sql.charCodeAt(i + 2) <= 32 || sql.charCodeAt(i + 2) === 0x7f)) return [line(i), false];
    if (c === "#" && t.hash_comment) return [line(i), false];
    if (c === "/" && t.slash_comment && next === "/") return [line(i), false];
    if (c === "/" && next === "*") {
      let depth = 1;
      let j = i + 2;
      while (j < n && depth > 0) {
        if (sql.startsWith("*/", j)) {
          depth--;
          j += 2;
        } else if (t.nested_block_comments && sql.startsWith("/*", j)) {
          depth++;
          j += 2;
        } else j++;
      }
      return [j, false];
    }
    if ((c === "'" || c === '"') && t.triple_quotes && sql.startsWith(c.repeat(3), i)) {
      const j = sql.indexOf(c.repeat(3), i + 3);
      return [j < 0 ? n : j + 3, true];
    }
    if (c === "'") return [quotedEnd(i, "'", !!t.backslash_escapes), true];
    if (c === '"') return [quotedEnd(i, '"', !!t.backslash_in_double_quotes), true];
    if (c === "`" && t.backtick) return [quotedEnd(i, "`", !!t.backslash_in_backticks), true];
    if (c === "[" && t.brackets) {
      let k = i + 1;
      while (k < n) {
        if (sql[k] === "]") {
          if (t.bracket_doubling && sql[k + 1] === "]") {
            k += 2;
            continue;
          }
          return [k + 1, true];
        }
        k++;
      }
      return [n, true];
    }
    if (c === "$" && t.dollar && t.dollar !== "none") {
      const m = /^\$([A-Za-z_][A-Za-z0-9_]*)?\$/.exec(sql.slice(i, i + 66));
      if (!m || (t.dollar !== "tagged" && m[0] !== "$$")) return null;
      const j = sql.indexOf(m[0], i + m[0].length);
      return [j < 0 ? n : j + m[0].length, true];
    }
    // Databricks r'…' / R"…": raw, the first closing quote ends it.
    if ((c === "r" || c === "R") && t.raw_strings && (next === "'" || next === '"') && !ident(i)) {
      const j = sql.indexOf(next, i + 2);
      return [j < 0 ? n : j + 1, true];
    }
    // Postgres/DuckDB E'…': backslashes escape inside.
    if ((c === "e" || c === "E") && t.escape_strings && next === "'" && !ident(i)) return [quotedEnd(i + 1, "'", true), true];
    // Oracle q'[…]' / nq'{…}': up to the closing delimiter and a quote.
    if (/[qQnN]/.test(c) && t.q_quotes && !ident(i)) {
      const q = /[nN]/.test(c) && /[qQ]/.test(next ?? "") ? i + 1 : i;
      if (!/[qQ]/.test(sql[q]) || sql[q + 1] !== "'" || q + 2 >= n) return null;
      const close = (CLOSE[sql[q + 2]] ?? sql[q + 2]) + "'";
      const j = sql.indexOf(close, q + 3);
      return [j < 0 ? n : j + close.length, true];
    }
    return null;
  };
  let i = 0;
  while (i < n) {
    const tok = token(i);
    if (!tok) {
      i++;
      continue;
    }
    out.push({ start: i, end: tok[0], quoted: tok[1] });
    i = Math.max(tok[0], i + 1);
  }
  return out;
}

/** Whether `sql` has quoted text across lines in `kind`'s dialect: indenting its lines would change that text. */
export function quotedAcrossLines(sql: string, kind: ConnectorKind): boolean {
  return sql.includes("\n") && quotedSpans(sql, kind).some((x) => x.quoted && sql.slice(x.start, x.end).includes("\n"));
}

/** `AS (@` outside strings, names and comments, read in `kind`'s dialect: a part's reference, not text. */
function holdsPartRef(sql: string, kind: ConnectorKind | undefined): boolean {
  let bare = "";
  let at = 0;
  for (const x of quotedSpans(sql, kind ?? "duckdb")) {
    bare += sql.slice(at, x.start) + " ";
    at = x.end;
  }
  bare += sql.slice(at);
  return /\b(as|materialized)\s*\(\s*@/i.test(bare);
}

/** `text` with `indent` before each line after the first (not blank ones). */
const indentLines = (text: string, indent: string) => (indent ? text.split("\n").map((l, i) => (i === 0 || !l ? l : indent + l)).join("\n") : text);

/**
 * Format a script for a tab of `kind`. Statements outside combined queries
 * as [`formatSql`] does; a combined statement part by part: each part's SQL
 * in its connection's dialect, the query around the parts as DuckDB with
 * each part's body replaced by a placeholder (a tag that can't occur in the
 * text, as [`protectParams`] makes), then the bodies put back indented under
 * their CTE. A part that doesn't format (an unknown connection, SQL its
 * dialect's formatter can't read, quoted text across lines) is left exactly
 * as written, and so is a statement that can't be read as a combined query;
 * `notes` say which. When its parts can't be asked for, a text that holds
 * one is refused (formatting it in the tab's dialect would break `@name`).
 */
export async function formatScript(text: string, kind: ConnectorKind | undefined, deps: FormatDeps, opts: { tabWidth?: number } = {}): Promise<Formatted> {
  const format1 = async (seg: string) => {
    if (!seg.trim()) return seg;
    const params = kind ? await deps.sqlParameters(kind, seg).catch(() => []) : [];
    return formatSql(seg, kind, { params, tabWidth: opts.tabWidth });
  };
  // After a statement's `;`: the spaces and comments up to the next
  // statement stay as written, and it starts where it is (they are never
  // taken for an indentation to add to its lines).
  const after = async (seg: string) => {
    let k = 0;
    for (const x of quotedSpans(seg, kind ?? "duckdb")) {
      if (x.quoted || seg.slice(k, x.start).trim()) break;
      k = x.end;
    }
    k += /^\s*/.exec(seg.slice(k))![0].length;
    return seg.slice(0, k) + (await format1(seg.slice(k)));
  };
  let stmts: CombinedStatementView[] = [];
  if (mayHaveParts(text)) {
    try {
      stmts = await deps.combinedParts(kind ?? "duckdb", text);
    } catch (e) {
      if (holdsPartRef(text, kind)) throw new Error(`the combined query's parts couldn't be read (${e instanceof Error ? e.message : String(e)}), so nothing was changed`, { cause: e });
    }
  }
  // Listed only because `AS (@` is in a string or a comment: ordinary statements.
  stmts = stmts.filter((s) => !s.loose || holdsPartRef(text.slice(s.start, s.end), kind));
  if (!stmts.length) return { text: await format1(text), notes: [] };
  const notes: string[] = [];
  let out = "";
  let at = 0;
  for (const s of [...stmts].sort((a, b) => a.start - b.start)) {
    if (s.start < at || s.end > text.length) continue;
    // The statement's own `;` stays with it (the text after it is formatted on its own).
    let end = s.end;
    const semi = /^\s*;/.exec(text.slice(end));
    if (semi) end += semi[0].length;
    out += at === 0 ? await format1(text.slice(0, s.start)) : await after(text.slice(at, s.start));
    const written = text.slice(s.start, s.end);
    let done: string | null = null;
    // Lines it may indent (none holds quoted text across lines).
    let mayIndent = true;
    if (s.loose) notes.push("a statement holding `AS (@` that doesn't read as a combined query");
    else if (s.error || !s.parts.length) notes.push(`a combined query that can't be read${s.error ? ` (${s.error.message})` : ""}`);
    else {
      const c = await formatCombined(text, s, deps, notes, opts.tabWidth ?? 2);
      done = c?.text ?? null;
      mayIndent = !c?.verbatimLines;
    }
    if (done !== null && mayIndent) {
      // Lined up under where the statement starts, as a selection is.
      const line = text.slice(text.lastIndexOf("\n", s.start - 1) + 1, s.start);
      done = indentLines(done, /^\s*$/.test(line) ? line : "");
    }
    out += (done ?? written) + text.slice(s.end, end);
    at = end;
  }
  out += at === 0 ? await format1(text) : await after(text.slice(at));
  return { text: out, notes };
}

/**
 * One combined statement `s` of `text`, formatted (`verbatimLines`: a part
 * left as written spans lines, which mustn't be indented); `null` when it
 * can't be (left as written).
 */
async function formatCombined(text: string, s: CombinedStatementView, deps: FormatDeps, notes: string[], tabWidth: number): Promise<{ text: string; verbatimLines: boolean } | null> {
  const stmt = text.slice(s.start, s.end);
  const parts = [...s.parts].sort((a, b) => a.body_start - b.body_start);
  const rel = (n: number) => n - s.start;
  if (parts.some((p, i) => rel(p.body_start) < 0 || rel(p.body_end) > stmt.length || p.inner_start > p.inner_end || (i > 0 && p.body_start < parts[i - 1].body_end))) {
    notes.push("a combined query whose parts moved while it was formatted");
    return null;
  }
  // Found again case-blind below: never a word of the text in any case.
  let tag = "dbpart";
  while (stmt.toLowerCase().includes(tag)) tag += "x";
  // The query around the parts, each body `(SELECT <tag>i<tag>)`.
  let outer = "";
  let at = 0;
  parts.forEach((p, i) => {
    outer += stmt.slice(at, rel(p.body_start)) + `(SELECT ${tag}${i}${tag})`;
    at = rel(p.body_end);
  });
  outer += stmt.slice(at);
  if (quotedAcrossLines(outer, "duckdb")) {
    notes.push("a combined query with quoted text across lines around its parts");
    return null;
  }
  let formatted: string;
  try {
    formatted = formatSql(outer, "duckdb", { params: await deps.sqlParameters("duckdb", outer).catch(() => []), tabWidth });
  } catch (e) {
    notes.push(`a combined query whose outer query didn't format (${e instanceof Error ? e.message : String(e)})`);
    return null;
  }
  let verbatimLines = false;
  for (const [i, p] of parts.entries()) {
    const re = new RegExp(`\\(\\s*select\\s+${tag}${i}${tag}\\s*\\)`, "i");
    const m = re.exec(formatted);
    if (!m) {
      notes.push("a combined query the formatter rearranged");
      return null;
    }
    const sql = await formatPart(text, p, notes, deps, tabWidth);
    let put: string;
    if (sql === null) {
      // Exactly as written, parentheses and all.
      put = text.slice(p.body_start, p.body_end);
      verbatimLines ||= put.includes("\n");
    } else {
      const lineStart = formatted.lastIndexOf("\n", m.index - 1) + 1;
      const lineIndent = /^\s*/.exec(formatted.slice(lineStart))?.[0] ?? "";
      const inner = lineIndent + " ".repeat(tabWidth);
      put = `(\n${sql
        .split("\n")
        .map((l) => (l.trim() ? inner + l : ""))
        .join("\n")}\n${lineIndent})`;
    }
    formatted = formatted.slice(0, m.index) + put + formatted.slice(m.index + m[0].length);
  }
  return { text: formatted, verbatimLines };
}

/**
 * What goes inside part `p`'s parentheses, formatted: `@connection`, then
 * its SQL in its connection's dialect. `null` (left as written, with a note)
 * for an unknown connection, quoted text across lines (indenting would
 * change it), or SQL the formatter can't read.
 */
async function formatPart(text: string, p: CombinedPartView, notes: string[], deps: FormatDeps, tabWidth: number): Promise<string | null> {
  const written = text.slice(p.inner_start, p.inner_end).trim();
  if (!p.connection) {
    notes.push(`part \`${p.name}\` (${p.unknown ?? "its connection isn't known"})`);
    return null;
  }
  const k = p.connection.kind;
  if (traitsOf(k).language !== "sql") {
    notes.push(`part \`${p.name}\` (a ${kindName(k)} command: Format works on SQL)`);
    return null;
  }
  if (quotedAcrossLines(written, k)) {
    notes.push(`part \`${p.name}\` (it has quoted text across lines)`);
    return null;
  }
  let sql: string;
  try {
    sql = formatSql(written, k, { params: await deps.sqlParameters(k, written).catch(() => []), tabWidth });
  } catch {
    notes.push(`part \`${p.name}\` (it didn't format as ${kindName(k)})`);
    return null;
  }
  // What is between `(` and the part's SQL: `@connection`, and any comment
  // before it (a `--` one ends its line, so each keeps one of its own).
  const head = text
    .slice(p.body_start + 1, p.inner_start)
    .split("\n")
    .map((l) => l.trim())
    .filter(Boolean)
    .join("\n");
  return `${head}\n${sql}`;
}
