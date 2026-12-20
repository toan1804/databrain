// The session bot: what it reads for the tab in front, what it says about
// it, and the questions it can hand to the assistant. The brief itself is
// local (`session_brief`: the workspace's history, explorer cache and
// knowledge index); only an "Ask AI" question goes to the provider, through
// the assistant and the connection's AI policy.

import type { ConnectorKind } from "./bindings/ConnectorKind";
import type { SessionBrief } from "./bindings/SessionBrief";
import type { BriefTable } from "./bindings/BriefTable";
import type { Tab } from "../store/types";
import { lexOptionsFor, sqlSpans } from "./sqlText";
import { traitsOf } from "./sourceTraits";
import { qualifiedName, relativeTime } from "./util";

export interface BotTarget {
  tabId: string;
  connectionId: string;
  /** The SQL the brief reads tables from: the editor's text, or the table a table/DDL tab shows. */
  sql: string;
  /** The tab is a query editor (its SQL can go to the assistant as context). */
  editor: boolean;
}

/** What the bot reads for a tab: query tabs and table/DDL tabs on a connection. */
export function botTarget(tab: Tab | undefined, kindOf: (connectionId: string) => ConnectorKind | undefined, liveSql?: string | null): BotTarget | null {
  if (!tab?.connection_id) return null;
  const shown = tab.table ?? tab.ddl;
  if (shown) {
    const kind = kindOf(tab.connection_id);
    if (!kind) return null;
    return { tabId: tab.id, connectionId: tab.connection_id, sql: `select * from ${qualifiedName(kind, shown.schema, shown.name)}`, editor: false };
  }
  if (tab.notebook_id || tab.output_ref || tab.lineage || tab.job_id || tab.plan || tab.compare || tab.diff || tab.er || tab.dashboard_id) return null;
  return { tabId: tab.id, connectionId: tab.connection_id, sql: liveSql ?? tab.sql, editor: true };
}

/** A table's short name for display (`orders` for `sales.orders`). */
export function shortName(t: Pick<BriefTable, "name">): string {
  const parts = t.name.split(".");
  return parts[parts.length - 1] || t.name;
}

function list(names: string[], max = 3): string {
  if (names.length <= max) return names.length > 1 ? `${names.slice(0, -1).join(", ")} and ${names[names.length - 1]}` : (names[0] ?? "");
  return `${names.slice(0, max).join(", ")} and ${names.length - max} more`;
}

/** A table this big, read whole, is worth a word (a scan of millions of rows). */
export const BIG_READ_ROWS = 1_000_000;

/**
 * Whether `sql` narrows what it reads: a WHERE (PREWHERE), LIMIT, TOP,
 * FETCH FIRST/NEXT or (TABLE)SAMPLE outside its strings, comments and quoted
 * names, or it is an EXPLAIN (it reads nothing). Anywhere in the text: a
 * script with one of them in any statement counts (the bot keeps quiet
 * rather than warn wrongly).
 */
export function narrowsRead(sql: string, kind?: string): boolean {
  let code = "";
  let at = 0;
  for (const s of sqlSpans(sql, lexOptionsFor(kind as ConnectorKind | undefined))) {
    code += sql.slice(at, s.start) + " ";
    at = s.end;
  }
  code = (code + sql.slice(at)).replace(/\[[^\]\n]*\]/g, " ");
  return /^\s*explain\b/i.test(code) || /\b(?:where|prewhere|limit|top|fetch\s+(?:first|next)|tablesample|sample)\b/i.test(code);
}

/**
 * The bot's speech bubble: the one thing worth knowing about the session,
 * most important first, or nothing (the card's lists say the rest):
 * the last run failed; the query changes a table (named when it is one:
 * the brief also marks a write's joined tables written); it names a table
 * its listed schema doesn't have (`missing`); it reads a table of
 * `BIG_READ_ROWS` or more with no WHERE or LIMIT (SQL query tabs: `read`,
 * the SQL the brief was read for); a table has notes. With nothing at all
 * to show, a hint.
 */
export function botGreeting(b: SessionBrief, read?: { sql: string; editor: boolean }, now = Date.now()): string | null {
  const on = b.connection_name;
  if (b.last_failure) return `Your last run on ${on} failed ${relativeTime(b.last_failure.at, now)}.`;
  const written = b.editor.filter((t) => t.written);
  if (written.length === 1) {
    const rows = written[0].row_estimate;
    return `Careful: this query changes ${shortName(written[0])} on ${on}${rows != null && rows >= 0 ? ` (the table has ~${rows.toLocaleString("en-US")} rows)` : ""}.`;
  }
  if (written.length) return `Careful: this query changes data on ${on}.`;
  const missing = b.editor.filter((t) => t.missing);
  if (missing.length) {
    const one = missing.length === 1;
    return `I can't find ${list(missing.map((t) => t.name))} on ${on}. ${one ? "A typo, or a new table?" : "Typos, or new tables?"} Refresh the explorer to check.`;
  }
  const sql = read?.editor && traitsOf(b.kind).language === "sql" ? read.sql : null;
  const big = sql != null ? b.editor.find((t) => (t.row_estimate ?? 0) >= BIG_READ_ROWS) : undefined;
  if (big && !narrowsRead(sql!, b.kind)) {
    return `${shortName(big)} has ~${big.row_estimate!.toLocaleString("en-US")} rows, and this query has no WHERE or LIMIT: it may read every row.`;
  }
  const noted = b.editor.filter((t) => t.notes > 0);
  if (noted.length === 1) {
    const n = noted[0].notes;
    return `${shortName(noted[0])} has ${n} note${n === 1 ? "" : "s"} in the knowledge index. Worth a read: AI panel → Knowledge.`;
  }
  if (noted.length) return `${list(noted.map(shortName))} have notes in the knowledge index. Worth a read: AI panel → Knowledge.`;
  if (!b.editor.length && !b.recent.length && !b.most_used.length) return `Nothing run on ${on} yet. Write a query and I'll tell you about its tables.`;
  return null;
}

/** Facts about one table for its line in the card: kind, rows, notes, comment. */
export function tableFacts(t: BriefTable): string {
  if (!t.known) return "not in the explorer cache or knowledge index";
  const f: string[] = [];
  if (t.kind && t.kind !== "table") f.push(t.kind.replace(/_/g, " "));
  if (t.row_estimate != null && t.row_estimate >= 0) f.push(`~${t.row_estimate.toLocaleString("en-US")} rows`);
  if (t.notes) f.push(`${t.notes} note${t.notes === 1 ? "" : "s"}`);
  if (t.comment) f.push(t.comment);
  return f.join(" · ");
}

export interface BotQuestion {
  id: string;
  label: string;
  /** What it is about, under the label when it is the card's main action (the error, the tables). */
  about: string;
  message: string;
}

/** Questions the bot can hand to the assistant for this brief. */
export function botQuestions(b: SessionBrief, target: BotTarget): BotQuestion[] {
  const out: BotQuestion[] = [];
  const names = (ts: BriefTable[]) => ts.map((t) => t.name).join(", ");
  if (b.last_failure) {
    out.push({
      id: "failure",
      label: "Why did my last run fail?",
      about: b.last_failure.error.replace(/\s+/g, " ").trim(),
      message: `My last query on this connection failed.\n\nQuery:\n${b.last_failure.sql}\n\nError:\n${b.last_failure.error}\n\nExplain the cause in plain words and how to fix it. Don't run anything.`,
    });
  }
  if (b.editor.length) {
    out.push({
      id: "editor",
      label: target.editor ? "Explain the tables in this query" : "Explain this table",
      about: b.editor.map(shortName).join(", "),
      message: `Explain these tables using the knowledge you have about this connection: ${names(b.editor)}. For each: what it holds, its key columns, and how it relates to the others. Keep it short.`,
    });
  }
  const recent = b.recent.filter((r) => !b.editor.some((e) => e.name.toLowerCase() === r.name.toLowerCase()));
  if (recent.length) {
    out.push({
      id: "recent",
      label: "Summarize what I worked on",
      about: recent.slice(0, 6).map(shortName).join(", "),
      message: `I recently queried these tables on this connection: ${names(recent.slice(0, 6))}. Summarize what they hold and suggest one or two useful next queries. Don't run anything.`,
    });
  }
  return out;
}
