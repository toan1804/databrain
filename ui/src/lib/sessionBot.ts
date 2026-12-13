// The session bot: what it reads for the tab in front, what it says about
// it, and the questions it can hand to the assistant. The brief itself is
// local (`session_brief`: the workspace's history, explorer cache and
// knowledge index); only an "Ask AI" question goes to the provider, through
// the assistant and the connection's AI policy.

import type { ConnectorKind } from "./bindings/ConnectorKind";
import type { SessionBrief } from "./bindings/SessionBrief";
import type { BriefTable } from "./bindings/BriefTable";
import type { Tab } from "../store/types";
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

/** The bot's speech bubble: one or two plain sentences about the session. */
export function botGreeting(b: SessionBrief, now = Date.now()): string {
  const out: string[] = [];
  if (b.last_failure) out.push(`Your last run on ${b.connection_name} failed ${relativeTime(b.last_failure.at, now)}.`);
  if (b.editor.length) {
    const written = b.editor.filter((t) => t.written).map(shortName);
    const read = b.editor.filter((t) => !t.written).map(shortName);
    if (written.length) out.push(`This editor changes ${list(written)}${read.length ? ` and reads ${list(read)}` : ""}.`);
    else out.push(`This editor reads ${list(read)}.`);
  } else if (b.recent.length) {
    const last = b.recent[0];
    out.push(`You last used ${shortName(last)}${last.last_used ? ` ${relativeTime(last.last_used, now)}` : ""} on ${b.connection_name}.`);
  } else {
    out.push(`Nothing run on ${b.connection_name} yet. Write a query and I'll tell you about its tables.`);
  }
  return out.join(" ");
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
      message: `My last query on this connection failed.\n\nQuery:\n${b.last_failure.sql}\n\nError:\n${b.last_failure.error}\n\nExplain the cause in plain words and how to fix it. Don't run anything.`,
    });
  }
  if (b.editor.length) {
    out.push({
      id: "editor",
      label: target.editor ? "Explain the tables in this editor" : "Explain this table",
      message: `Explain these tables using the knowledge you have about this connection: ${names(b.editor)}. For each: what it holds, its key columns, and how it relates to the others. Keep it short.`,
    });
  }
  const recent = b.recent.filter((r) => !b.editor.some((e) => e.name.toLowerCase() === r.name.toLowerCase()));
  if (recent.length) {
    out.push({
      id: "recent",
      label: "Summarize what I worked on",
      message: `I recently queried these tables on this connection: ${names(recent.slice(0, 6))}. Summarize what they hold and suggest one or two useful next queries. Don't run anything.`,
    });
  }
  return out;
}
