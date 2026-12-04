import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";

const clip = vi.hoisted(() => ({ text: "" }));
vi.mock("@tauri-apps/plugin-clipboard-manager", () => ({ writeText: vi.fn(async (t: string) => void (clip.text = t)) }));

const { api } = await import("../../lib/api");
const { useStore } = await import("../../store");
const { Messages } = await import("./RunStatus");
const { TraceView } = await import("./TraceView");
type StatementRun = import("../../store").StatementRun;
type TabRun = import("../../store").TabRun;

const trace = { phases: [{ phase: "server", start_us: 0, us: 9000 }], server: { query_id: "q-1" }, session_id: "4242" } as never;
const target = { connectionId: "pg", sql: "select 1", startedAt: 1000, durationMs: 9, sessionKey: "tab1" };

beforeEach(() => {
  useStore.setState({ toast: vi.fn(), slowQuerySeconds: 0 });
});

describe("Server details", () => {
  it("runs only when clicked, with the trace's ids, and shows what the server kept", async () => {
    const user = userEvent.setup();
    const asked = vi.spyOn(api, "serverDetails").mockResolvedValue({
      kind: "found",
      source: "pg_stat_statements",
      items: [{ label: "Calls", value: "3" }],
      note: "Totals for this query text over every run, not this run alone.",
    });
    render(<TraceView trace={trace} durationMs={9} details={target} />);
    expect(asked).not.toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: /Server details/ }));
    expect(asked).toHaveBeenCalledWith("pg", {
      session_key: "tab1",
      query_id: "q-1",
      session_id: "4242",
      sql: "select 1",
      started_at_ms: 1000,
      duration_ms: 9,
      confirmed: false,
    });
    const region = await screen.findByRole("region", { name: "Server details" });
    expect(region).toHaveTextContent("Calls3");
    expect(region).toHaveTextContent("From pg_stat_statements. Totals for this query text");
  });

  it("explains a missing privilege with the statement for a DBA, to copy", async () => {
    const user = userEvent.setup();
    vi.spyOn(api, "serverDetails").mockResolvedValue({
      kind: "missing",
      message: "Your login can't read query statistics: it needs VIEW SERVER STATE.",
      grant: "GRANT VIEW SERVER STATE TO [ann];",
    });
    render(<TraceView trace={trace} details={target} />);
    await user.click(screen.getByRole("button", { name: /Server details/ }));
    expect(await screen.findByText(/needs VIEW SERVER STATE/)).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Copy the statement" }));
    await waitFor(() => expect(clip.text).toBe("GRANT VIEW SERVER STATE TO [ann];"));
  });

  it("asks before what reading costs, then reads with the user's yes", async () => {
    const user = userEvent.setup();
    const asked = vi
      .spyOn(api, "serverDetails")
      .mockResolvedValueOnce({ kind: "confirm", message: "Reading query history needs the warehouse WH, which is suspended" })
      .mockResolvedValueOnce({ kind: "not_found", message: "Not in query history yet" });
    render(<TraceView trace={trace} details={target} />);
    await user.click(screen.getByRole("button", { name: /Server details/ }));
    await user.click(await screen.findByRole("button", { name: "Read anyway" }));
    await screen.findByText("Not in query history yet");
    expect(asked.mock.calls.map((c) => c[1].confirmed)).toEqual([false, true]);
  });

  it("shows the server's own error as it wrote it", async () => {
    const user = userEvent.setup();
    vi.spyOn(api, "serverDetails").mockRejectedValue({ kind: "query", message: "terminating connection due to administrator command" });
    render(<TraceView trace={trace} details={target} />);
    await user.click(screen.getByRole("button", { name: /Server details/ }));
    expect(await screen.findByText("terminating connection due to administrator command")).toBeInTheDocument();
  });

  it("is under each finished statement in Messages, on its tab's session; not for a combined query's join", () => {
    const stmt = (t: unknown) =>
      ({ status: "done", notices: [], durationMs: 9, startedAt: 1000, rowsAffected: null, plan: { index: 0, sql: "select 1", start: 0, end: 8 }, trace: t }) as unknown as StatementRun;
    const run = (s: StatementRun) => ({ jobId: "j", running: false, startedAt: 0, statements: [s] }) as unknown as TabRun;
    const { rerender } = render(<Messages run={run(stmt(trace))} tabId="tab1" connectionId="pg" />);
    expect(screen.getByRole("button", { name: /Server details/ })).toBeInTheDocument();
    rerender(<Messages run={run(stmt({ ...(trace as object), combined: { parts: [] } }))} tabId="tab1" connectionId="pg" />);
    expect(screen.queryByRole("button", { name: /Server details/ })).toBeNull();
    // No connection (Results): nothing to ask.
    rerender(<Messages run={run(stmt(trace))} tabId="tab1" />);
    expect(screen.queryByRole("button", { name: /Server details/ })).toBeNull();
  });
});
