// The assistant's trace (AiTrace, AiTraceStep) as the timeline says it.
import type { AiTrace } from "./bindings/AiTrace";
import type { AiTraceStep } from "./bindings/AiTraceStep";
import { formatCount, formatDuration } from "./util";

type Rule = { code: string; [k: string]: unknown };

const LIST: Record<string, string> = {
  read_deny: "it is on the read deny list",
  read_allow: "it is not on the read list",
  write_deny: "it is on the write deny list",
  write_allow: "it is not on the write list",
};

const UNKNOWN_TABLES: Record<string, string> = {
  default_changed: "the query changes the default database or schema",
  hidden: "its tables are named in text or at run time",
  opaque: "its statement's tables can't be read",
  not_qualified: "a table name lacks its catalog or schema",
};

const COMBINED: Record<string, string> = {
  duckdb_part: "a DuckDB part could read outputs without their masks",
  needs_user: "only you may approve a part (it may write through a function)",
  must_read: "a part, or the query around them, doesn't only read",
  edited_parts: "the edited SQL reads other connections",
};

/** One rule (a `policy::Rule` code) in words. */
export function ruleText(r: Rule, name: (id: string) => string = (id) => id): string {
  const s = (k: string) => String(r[k] ?? "");
  switch (r.code) {
    case "ai_off":
      return "AI is off for the connection";
    case "run_query_never":
      return "the assistant may not run queries there";
    case "no_sql":
      return "no statement";
    case "read_only":
      return `the connection is read-only (${s("keyword")})`;
    case "writes_off":
      return "writes are off for the assistant";
    case "production":
      return "it may not write on a production connection";
    case "ask_write":
      return r.missing_where ? "a write without WHERE, asked" : "a write, asked";
    case "ask_session":
      return "a session or transaction statement, asked";
    case "ask_read":
      return "a read, asked";
    case "auto_read":
      return "a read, run without asking";
    case "unknown_functions":
      return `it calls ${((r.names as string[]) ?? []).join(", ")}, which could write`;
    case "table_denied":
      return `table ${s("table")}: ${LIST[s("list")] ?? "refused"}`;
    case "tables_unknown":
      return `table rules are set and ${UNKNOWN_TABLES[s("cause")] ?? "the tables can't be told"}${r.table ? ` (${s("table")})` : ""}`;
    case "provider_not_allowed":
      return `${name(s("connection_id"))} doesn't allow this AI provider`;
    case "other_connection":
      return `on ${name(s("connection_id"))}, by its rules`;
    case "mcp_not_shared":
      return `${name(s("connection_id"))} is not shared with MCP`;
    case "app_only_tool":
      return "only in DataBrain's assistant";
    case "editor_tool":
      return "works on the app's editor";
    case "malformed":
      return "its arguments were cut off";
    case "part":
      return `part ${s("name")} on ${name(s("connection_id"))}: ${ruleText(r.rule as Rule, name)}`;
    case "combined_one_approval":
      return "one approval for all its parts";
    case "outer":
      return `the query around the parts: ${ruleText(r.rule as Rule, name)}`;
    case "combined_refused":
      return `${r.part ? `part ${s("part")}: ` : ""}${COMBINED[s("why")] ?? "refused"}`;
    case "output":
      return `output ${s("handle")}: ${ruleText(r.rule as Rule, name)}`;
    case "source_gone":
      return "where its rows came from is gone";
    case "rows_not_shared":
      return `${name(s("connection_id"))} doesn't share result rows`;
    case "reads_only":
      return "the tool only runs reads";
    default:
      return r.code;
  }
}

const BY: Record<string, string> = {
  user: "approved by you",
  auto: "approved by Auto-approve",
  mcp_client: "approved by the MCP client",
  mcp_user: "approved by you, through the MCP client",
  declined: "declined",
  no_answer: "asked, no answer came",
  expired: "the question expired",
  stopped: "stopped while asking",
  blocked: "refused: only you may approve it, in DataBrain",
};

const ENDED: Record<string, string> = {
  done: "Done",
  failed: "Failed",
  stopped: "Stopped",
  steps_limit: "Stopped after the most steps a turn may take",
};

export const STEP_LABEL: Record<string, string> = {
  user: "Question",
  model: "Model",
  tool: "Tool",
  agent_tool: "Agent's tool",
  answer: "Answer",
  end: "End",
  summary: "Earlier steps",
};

const num = (v: unknown) => (typeof v === "number" ? v : null);

/** A step's line(s) under its label. */
export function stepLines(s: AiTraceStep, name: (id: string) => string = (id) => id): string[] {
  const d = s.data ?? {};
  const out: string[] = [];
  switch (s.kind) {
    case "user": {
      const k = num(d.knowledge_tables);
      out.push([d.mode && d.mode !== "chat" ? `Mode: ${String(d.mode)}` : "", k ? `${k} table${k === 1 ? "" : "s"} from knowledge` : "", d.no_database ? "no database" : ""].filter(Boolean).join(" · ") || "The question");
      break;
    }
    case "model": {
      const r = (d.report ?? {}) as Record<string, unknown>;
      const tokens =
        r.input_tokens != null || r.output_tokens != null
          ? `${formatCount(num(r.input_tokens) ?? 0)} in / ${formatCount(num(r.output_tokens) ?? 0)} out tokens${r.cached_input_tokens ? ` (${formatCount(num(r.cached_input_tokens)!)} cached)` : ""}${r.reasoning_tokens ? `, ${formatCount(num(r.reasoning_tokens)!)} thinking` : ""}`
          : "tokens not reported";
      const first = num(d.first_ms);
      out.push([r.model ? String(r.model) : "", tokens, first != null ? `first answer after ${formatDuration(first)}` : "", d.credits != null ? `${String(d.credits)} credits` : ""].filter(Boolean).join(" · "));
      if (r.request_id) out.push(`Request id: ${String(r.request_id)}`);
      if (num(d.tool_calls)) out.push(`Asked for ${String(d.tool_calls)} tool call${d.tool_calls === 1 ? "" : "s"}`);
      if (num(d.results_dropped)) out.push(`${String(d.results_dropped)} old tool results left out to fit the context`);
      if (d.outcome && d.outcome !== "ok") out.push(d.error ? `${String(d.outcome)}: ${String(d.error)}` : `Ended: ${String(d.outcome)}`);
      if (d.note) out.push(String(d.note));
      break;
    }
    case "tool": {
      const rules = ((s.rule as Rule[] | null) ?? []).map((r) => ruleText(r, name));
      out.push([s.connection_id ? name(s.connection_id) : "", s.decision ?? "", rules.join("; ")].filter(Boolean).join(" · "));
      const a = d.approval as Record<string, unknown> | null | undefined;
      if (a) out.push(`${BY[String(a.by)] ?? String(a.by)}${a.edited ? ", edited" : ""}`);
      for (const r of (d.results as Record<string, unknown>[] | undefined) ?? []) {
        const masked = (r.masked as string[] | undefined) ?? [];
        out.push(
          `${formatCount(num(r.rows) ?? 0)} rows; ${r.shared ? `${formatCount(num(r.rows_sent) ?? 0)} sent to the model` : "rows not shared"}${r.whole ? "; masked whole" : masked.length ? `; masked: ${masked.join(", ")}` : ""}`,
        );
      }
      if (d.cut) out.push(`Its result was cut to fit (${formatCount(num(d.chars) ?? 0)} characters)`);
      if (d.time_limit_secs) out.push(`Query time limit: ${formatDuration(num(d.time_limit_secs)! * 1000)}`);
      if (d.error) out.push(`Error: ${String(d.error)}`);
      break;
    }
    case "agent_tool":
      out.push(`Run by the provider's own agent (${String(d.status ?? "running")}); DataBrain doesn't decide these`);
      break;
    case "answer":
      out.push(`${formatCount(num(d.chars) ?? 0)} characters`);
      break;
    case "summary": {
      // Older steps folded together (a busy MCP client): counts only.
      const by = Object.entries((d.approved_by as Record<string, number> | undefined) ?? {}).map(([k, n]) => `${BY[k] ?? k} ${formatCount(n)}`);
      out.push(
        [`${formatCount(num(d.calls) ?? 0)} calls`, num(d.refused) ? `${formatCount(num(d.refused)!)} refused` : "", num(d.errors) ? `${formatCount(num(d.errors)!)} failed` : "", num(d.time_limit) ? `${formatCount(num(d.time_limit)!)} stopped at the time limit` : ""]
          .filter(Boolean)
          .join(", "),
      );
      if (by.length) out.push(by.join(", "));
      out.push(`${formatDuration(num(d.total_ms) ?? 0)} in all, the longest ${formatDuration(num(d.longest_ms) ?? 0)}`);
      if (d.audit_from != null) out.push(`In the audit log: entries ${String(d.audit_from)} to ${String(d.audit_to)}`);
      break;
    }
    case "end":
      out.push(ENDED[String(d.status)] ?? String(d.status ?? ""));
      break;
  }
  return out.filter(Boolean);
}

/** Where a step's bar sits on its turn's time axis, in %. */
export function stepBar(t: AiTrace, s: AiTraceStep, end: number): { left: number; width: number } {
  const span = Math.max(1, end - t.started_at);
  return { left: Math.max(0, ((s.started_at - t.started_at) / span) * 100), width: ((s.duration_ms ?? 0) / span) * 100 };
}

/** The turn's end on its axis: when it ended, else its last step's end. */
export function turnEnd(t: AiTrace, steps: AiTraceStep[]): number {
  return Math.max(t.ended_at ?? 0, ...steps.map((s) => s.started_at + (s.duration_ms ?? 0)), t.started_at + 1);
}

export function endedText(t: AiTrace): string {
  return t.status ? (ENDED[t.status] ?? t.status) : "Running";
}
