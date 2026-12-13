import { describe, expect, it } from "vitest";
import type { AiTrace } from "./bindings/AiTrace";
import type { AiTraceStep } from "./bindings/AiTraceStep";
import { endedText, ruleText, stepBar, stepLines, turnEnd } from "./aiTrace";

const step = (s: Partial<AiTraceStep>): AiTraceStep =>
  ({ id: 1, trace_id: "t", seq: 1, kind: "tool", started_at: 1000, duration_ms: null, tool: null, connection_id: null, decision: null, rule: null, audit_id: null, message_id: null, group_id: null, data: {}, ...s }) as AiTraceStep;
const turn = (t: Partial<AiTrace>): AiTrace =>
  ({ id: "t", session_id: "s", caller: "app", owner: "app:1", client: null, provider_id: null, provider_kind: "openai", model: "gpt", connection_id: null, started_at: 1000, ended_at: null, status: null, end_reason: null, steps: 0, ...t }) as AiTrace;
const names = (id: string) => ({ c1: "Shop", c2: "CRM" })[id] ?? id;

describe("the assistant's trace in words", () => {
  it("says each rule, nested ones too", () => {
    expect(ruleText({ code: "ask_read" })).toBe("a read, asked");
    expect(ruleText({ code: "ask_write", missing_where: true })).toBe("a write without WHERE, asked");
    expect(ruleText({ code: "table_denied", table: "app.hr.pay", list: "read_deny" })).toBe("table app.hr.pay: it is on the read deny list");
    expect(ruleText({ code: "tables_unknown", cause: "not_qualified", table: "hr.pay" })).toBe("table rules are set and a table name lacks its catalog or schema (hr.pay)");
    expect(ruleText({ code: "unknown_functions", names: ["mystery", "x.y"] })).toBe("it calls mystery, x.y, which could write");
    expect(ruleText({ code: "part", name: "c", connection_id: "c2", rule: { code: "auto_read" } }, names)).toBe("part c on CRM: a read, run without asking");
    expect(ruleText({ code: "output", handle: "r2", rule: { code: "mcp_not_shared", connection_id: "c1" } }, names)).toBe("output r2: Shop is not shared with MCP");
    expect(ruleText({ code: "combined_refused", part: "b", why: "must_read" })).toBe("part b: a part, or the query around them, doesn't only read");
    expect(ruleText({ code: "something_new" })).toBe("something_new");
  });

  it("says what a tool call decided, who approved it and what went back, never a value", () => {
    const lines = stepLines(
      step({
        kind: "tool",
        tool: "run_query",
        connection_id: "c1",
        decision: "executed",
        rule: [{ code: "ask_read" }] as never,
        data: {
          approval: { by: "auto", edited: true },
          results: [{ rows: 1200, rows_sent: 50, shared: true, masked: ["email", "phone"], whole: false }],
          time_limit_secs: 600,
          cut: true,
          chars: 16500,
        },
      }),
      names,
    );
    expect(lines).toEqual([
      "Shop · executed · a read, asked",
      "approved by Auto-approve, edited",
      "1,200 rows; 50 sent to the model; masked: email, phone",
      "Its result was cut to fit (16,500 characters)",
      "Query time limit: 10m 0s",
    ]);
    expect(stepLines(step({ kind: "tool", data: { results: [{ rows: 3, shared: false, masked: ["a"], whole: true }] } }))).toContain("3 rows; rows not shared; masked whole");
    expect(stepLines(step({ kind: "tool", data: { approval: { by: "blocked" }, error: "Only the user can approve this" } }))).toEqual([
      "refused: only you may approve it, in DataBrain",
      "Error: Only the user can approve this",
    ]);
  });

  it("says what the provider reported for a model request, and what it didn't", () => {
    const full = stepLines(
      step({ kind: "model", data: { report: { model: "gpt-5", input_tokens: 1200, output_tokens: 40, cached_input_tokens: 1024, reasoning_tokens: 12, request_id: "req_9" }, first_ms: 1500, tool_calls: 2, outcome: "ok" } }),
    );
    expect(full).toEqual(["gpt-5 · 1,200 in / 40 out tokens (1,024 cached), 12 thinking · first answer after 1.50 s", "Request id: req_9", "Asked for 2 tool calls"]);
    const bare = stepLines(step({ kind: "model", data: { report: {}, outcome: "error", error: "rate limited" } }));
    expect(bare).toEqual(["tokens not reported", "error: rate limited"]);
    expect(stepLines(step({ kind: "model", data: { report: {}, credits: 0.25, note: "Kiro runs its own steps" } }))[0]).toContain("0.25 credits");
  });

  it("says the question, the provider's own tools, the answer and the end", () => {
    expect(stepLines(step({ kind: "user", data: { mode: "fix_error", knowledge_tables: 3 } }))).toEqual(["Mode: fix_error · 3 tables from knowledge"]);
    expect(stepLines(step({ kind: "agent_tool", data: { status: "completed" } }))[0]).toContain("provider's own agent (completed)");
    expect(stepLines(step({ kind: "answer", data: { chars: 1234 } }))).toEqual(["1,234 characters"]);
    expect(stepLines(step({ kind: "end", data: { status: "steps_limit" } }))).toEqual(["Stopped after the most steps a turn may take"]);
    expect(endedText(turn({ status: "stopped" }))).toBe("Stopped");
    expect(endedText(turn({}))).toBe("Running");
  });

  it("places each step on its turn's time axis", () => {
    const t = turn({ started_at: 1000, ended_at: 3000 });
    const s = step({ started_at: 1500, duration_ms: 1000 });
    expect(turnEnd(t, [s])).toBe(3000);
    expect(stepBar(t, s, 3000)).toEqual({ left: 25, width: 50 });
    // Still running: its last step's end.
    expect(turnEnd(turn({ started_at: 1000 }), [step({ started_at: 1200, duration_ms: 800 })])).toBe(2000);
  });

  it("says what older steps folded into a summary did, in counts", () => {
    const lines = stepLines(
      step({
        kind: "summary",
        tool: "run_query",
        data: { calls: 1500, refused: 12, errors: 3, time_limit: 1, total_ms: 90_000, longest_ms: 4200, approved_by: { mcp_client: 1400 }, audit_from: 7, audit_to: 3007 },
      }),
    );
    expect(lines).toEqual([
      "1,500 calls, 12 refused, 3 failed, 1 stopped at the time limit",
      "approved by the MCP client 1,400",
      "1m 30s in all, the longest 4.20 s",
      "In the audit log: entries 7 to 3007",
    ]);
  });
});
