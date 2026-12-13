import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { useAi } from "../../aiStore";
import { api } from "../../lib/api";
import type { AiTraceStep } from "../../lib/bindings/AiTraceStep";
import { useStore } from "../../store";
import { ConversationTrace, mcpState } from "./ConversationTrace";
import { traceFileName } from "./ExportTrace";

vi.mock("@tauri-apps/plugin-dialog", () => ({ save: vi.fn(async () => "/tmp/c.trace.json") }));

const step = (seq: number, s: Partial<AiTraceStep>): AiTraceStep =>
  ({ id: seq, trace_id: "run-1", seq, kind: "tool", started_at: 1000 + seq * 10, duration_ms: 5, tool: null, connection_id: null, decision: null, rule: null, audit_id: null, message_id: null, group_id: null, data: {}, ...s }) as AiTraceStep;

beforeEach(() => {
  useStore.setState({ connections: [{ id: "c1", name: "Shop" }] as never });
  vi.spyOn(api, "aiTraces").mockResolvedValue([
    { id: "run-1", session_id: "s1", caller: "app", owner: "app:1", client: null, provider_id: "p", provider_kind: "openai", model: "gpt-5", connection_id: "c1", started_at: 1000, ended_at: 2000, status: "done", end_reason: null, steps: 3 },
  ] as never);
});

describe("the conversation trace", () => {
  it("shows each turn's steps in words, older ones on request, and a query's own trace", async () => {
    const user = userEvent.setup();
    const pages: (number | undefined)[] = [];
    vi.spyOn(api, "aiTraceSteps").mockImplementation(async (_id, before) => {
      pages.push(before);
      return before
        ? [step(1, { kind: "user", data: { knowledge_tables: 2 } })]
        : [step(2, { kind: "model", data: { report: { input_tokens: 10, output_tokens: 2 }, outcome: "ok" } }), step(3, { tool: "run_query", connection_id: "c1", decision: "executed", rule: [{ code: "ask_read" }] as never, data: { approval: { by: "user" } } })];
    });
    vi.spyOn(api, "aiStepHistory").mockResolvedValue([{ id: 42, duration_ms: 9, group_id: null, group_join: false }] as never);
    const traced = vi.spyOn(api, "historyTrace").mockResolvedValue({ phases: [{ phase: "server", start_us: 0, us: 8000 }] } as never);
    render(<ConversationTrace sessionId="s1" onClose={() => {}} />);
    const turn = await screen.findByRole("region", { name: "Turn 1" });
    expect(turn).toHaveTextContent("openai · gpt-5 · Done");
    expect(turn).toHaveTextContent("10 in / 2 out tokens");
    expect(turn).toHaveTextContent("Shop · executed · a read, asked");
    expect(turn).toHaveTextContent("approved by you");
    await user.click(screen.getByRole("button", { name: "1 earlier steps" }));
    await waitFor(() => expect(turn).toHaveTextContent("2 tables from knowledge"));
    expect(pages).toEqual([undefined, 2]);
    // A new step comes: the turn is read again, its earlier page kept.
    vi.mocked(api.aiTraces).mockResolvedValue([
      { id: "run-1", session_id: "s1", caller: "app", owner: "app:1", client: null, provider_id: "p", provider_kind: "openai", model: "gpt-5", connection_id: "c1", started_at: 1000, ended_at: 2100, status: "done", end_reason: null, steps: 4 },
    ] as never);
    useAi.setState({ traceTicks: { s1: 7 } });
    await waitFor(() => expect(pages).toEqual([undefined, 2, undefined]));
    expect(turn).toHaveTextContent("2 tables from knowledge");
    await user.click(screen.getByRole("button", { name: "Query trace" }));
    await waitFor(() => expect(traced).toHaveBeenCalledWith(42));
    expect(await screen.findByLabelText("On the server: 8.0 ms")).toBeInTheDocument();
  });

  it("says why a conversation has no trace, and reloads as the running turn records steps", async () => {
    vi.spyOn(api, "aiTraces").mockResolvedValueOnce([] as never).mockResolvedValue([] as never);
    const steps = vi.spyOn(api, "aiTraceSteps").mockResolvedValue([]);
    render(<ConversationTrace sessionId="s1" onClose={() => {}} />);
    expect(await screen.findByText(/traces off/)).toBeInTheDocument();
    const calls = vi.mocked(api.aiTraces).mock.calls.length;
    useAi.setState({ traceTicks: { s1: 1 } });
    await waitFor(() => expect(vi.mocked(api.aiTraces).mock.calls.length).toBe(calls + 1));
    expect(steps).not.toHaveBeenCalled();
    // Another conversation's step: not read again.
    useAi.setState({ traceTicks: { s1: 1, other: 5 } });
    await new Promise((r) => setTimeout(r, 30));
    expect(vi.mocked(api.aiTraces).mock.calls.length).toBe(calls + 1);
  });

  it("shows an MCP server's trace, read again while its process runs", async () => {
    const now = Date.now();
    const mcp = { id: "m1", session_id: null, caller: "mcp", owner: "mcp:9", client: "Claude Code 2.1", provider_id: null, provider_kind: null, model: null, connection_id: null, started_at: now - 5000, ended_at: null, status: null, end_reason: null, steps: 1 };
    const read = vi.spyOn(api, "aiTrace").mockResolvedValue(mcp as never);
    vi.spyOn(api, "aiTraceSteps").mockResolvedValue([step(1, { tool: "list_tables", started_at: now - 1000 })]);
    render(<ConversationTrace traceId="m1" onClose={() => {}} />);
    const section = await screen.findByRole("region", { name: "MCP client" });
    expect(section).toHaveTextContent("Claude Code 2.1");
    expect(section).toHaveTextContent("Running");
    expect(section).toHaveTextContent("the client's model is not visible to DataBrain");
    await waitFor(() => expect(read.mock.calls.length).toBeGreaterThan(1), { timeout: 3500 });
    // A call running for minutes is active; quiet a minute without one: quiet, not ended.
    expect(mcpState(mcp as never, [step(1, { started_at: now - 300_000, duration_ms: null })], now)).toBe("active");
    expect(mcpState({ ...mcp, started_at: now - 200_000 } as never, [step(1, { started_at: now - 120_000, duration_ms: 5 })], now)).toBe("quiet");
    expect(mcpState(mcp as never, [step(1, { started_at: now - 1000, duration_ms: 5 })], now)).toBe("active");
    expect(mcpState({ ...mcp, ended_at: now } as never, [], now)).toBe("ended");
  });

  it("exports the conversation, or one turn, with the same text choice", async () => {
    const user = userEvent.setup();
    const turn = (id: string, at: number) => ({ id, session_id: "s1", caller: "app", owner: "app:1", client: null, provider_id: "p", provider_kind: "openai", model: "m", connection_id: "c1", started_at: at, ended_at: at + 10, status: "done", end_reason: null, steps: 0 });
    vi.spyOn(api, "aiTraces").mockResolvedValue([turn("run-1", 1000), turn("run-2", 2000)] as never);
    vi.spyOn(api, "aiTraceSteps").mockResolvedValue([]);
    const exported = vi.spyOn(api, "exportTrace").mockResolvedValue();
    render(<ConversationTrace sessionId="s1" onClose={() => {}} />);
    await screen.findByRole("region", { name: "Turn 2" });
    await user.click(screen.getByRole("button", { name: /Export trace/ }));
    await waitFor(() => expect(exported).toHaveBeenLastCalledWith({ kind: "conversation", session_id: "s1" }, false, "/tmp/c.trace.json"));
    await user.click(screen.getByRole("checkbox", { name: "Include SQL and error text (redacted)" }));
    await user.click(screen.getAllByRole("button", { name: "Export turn…" })[1]);
    await waitFor(() => expect(exported).toHaveBeenLastCalledWith({ kind: "trace", trace_id: "run-2" }, true, "/tmp/c.trace.json"));
  });

  it("names an export by what it holds", () => {
    const day = new Date("2026-03-04T10:00:00Z");
    expect(traceFileName({ kind: "run", history_id: 7 }, day)).toBe("databrain-run-7-2026-03-04.trace.json");
    expect(traceFileName({ kind: "conversation", session_id: "abcdef123456" }, day)).toBe("databrain-conversation-abcdef12-2026-03-04.trace.json");
  });
});
