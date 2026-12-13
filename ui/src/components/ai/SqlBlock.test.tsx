import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";

/** Whether the test runs as the desktop app. */
let inApp = true;
vi.mock("../../lib/api", async (orig) => ({ ...(await orig<typeof import("../../lib/api")>()), isTauri: () => inApp }));

const { api } = await import("../../lib/api");
const { useStore } = await import("../../store");
const { useAi } = await import("../../aiStore");
const { SqlBlock } = await import("./ChatItems");

describe("SqlBlock", () => {
  it("wraps long lines instead of cutting them at the panel's edge, and keeps the text as it is", () => {
    const sql = "create table bookings (id bigint, booking_date date, amount numeric(18, 2), note text) partition by range (booking_date);\nselect 1";
    render(<SqlBlock code={sql} lang="sql" />);
    const pre = screen.getByText((_, el) => el?.tagName === "PRE" && el.textContent === sql);
    // Wrapped where it can, and inside a long name if it must.
    expect(pre).toHaveClass("whitespace-pre-wrap", "wrap-anywhere");
    expect(pre.textContent).toContain("partition by range (booking_date);");
  });
});

describe("Run in tab", () => {
  const q = "with a as (@Sales select 1), b as (@crm select 2) select * from a, b";
  const part = (name: string, env: "dev" | "prod") => ({
    name,
    reference: name,
    body_start: 0,
    body_end: 0,
    inner_start: 0,
    inner_end: 0,
    sql: "select 1",
    connection: { id: name, name, kind: "postgres" as const, env, read_only: false, color: null },
    unknown: null,
  });
  const runTab = vi.fn(async () => {});
  const toast = vi.fn();
  beforeEach(() => {
    runTab.mockClear();
    toast.mockClear();
    useStore.setState({
      tabs: [],
      runTab,
      toast,
      connections: [{ id: "chat-conn", name: "Shop", connected: false, config: { kind: "postgres", auth: { method: "none" }, options: {} } }] as never,
    });
    useAi.setState({ connectionId: "chat-conn" });
    inApp = true;
  });

  it("is offered on a combined query only", () => {
    const { rerender } = render(<SqlBlock code="select 1 from orders" lang="sql" />);
    expect(screen.queryByRole("button", { name: /Run in tab/ })).not.toBeInTheDocument();
    rerender(<SqlBlock code={q} lang="sql" />);
    expect(screen.getByRole("button", { name: /Run in tab/ })).toBeInTheDocument();
    rerender(<SqlBlock code={q} lang="python" />);
    expect(screen.queryByRole("button", { name: /Run in tab/ })).not.toBeInTheDocument();
  });

  it("opens it in a tab on the chat's connection and runs it", async () => {
    const user = userEvent.setup();
    const parts = vi.spyOn(api, "combinedParts").mockResolvedValue([{ start: 0, end: q.length, parts: [part("Sales", "dev"), part("crm", "dev")], error: null, loose: false }]);
    render(<SqlBlock code={q} lang="sql" />);
    await user.click(screen.getByRole("button", { name: /Run in tab/ }));
    await waitFor(() => expect(runTab).toHaveBeenCalled());
    const tab = useStore.getState().tabs.at(-1)!;
    expect([tab.sql, tab.connection_id]).toEqual([q, "chat-conn"]);
    expect(parts).toHaveBeenCalledWith("postgres", q);
    expect(runTab).toHaveBeenCalledWith(tab.id, "all", expect.objectContaining({ doc: q }));
  });

  it("only opens it when a part is on a production connection, and says why", async () => {
    const user = userEvent.setup();
    vi.spyOn(api, "combinedParts").mockResolvedValue([{ start: 0, end: q.length, parts: [part("Sales", "prod"), part("crm", "dev")], error: null, loose: false }]);
    render(<SqlBlock code={q} lang="sql" />);
    await user.click(screen.getByRole("button", { name: /Run in tab/ }));
    await waitFor(() => expect(toast).toHaveBeenCalled());
    expect(toast.mock.calls[0][0]).toContain('"Sales", a production connection');
    expect(useStore.getState().tabs.at(-1)?.sql).toBe(q);
    expect(runTab).not.toHaveBeenCalled();
  });

  it("only opens it when its parts can't be read", async () => {
    const user = userEvent.setup();
    vi.spyOn(api, "combinedParts").mockRejectedValue({ kind: "internal", message: "backend gone" });
    render(<SqlBlock code={q} lang="sql" />);
    await user.click(screen.getByRole("button", { name: /Run in tab/ }));
    await waitFor(() => expect(toast).toHaveBeenCalled());
    expect(toast.mock.calls[0][0]).toContain("backend gone");
    expect(runTab).not.toHaveBeenCalled();
  });

  it("only opens it when the chat has no connection, or outside the app", async () => {
    const user = userEvent.setup();
    const parts = vi.spyOn(api, "combinedParts").mockResolvedValue([]);
    useAi.setState({ connectionId: null });
    const { unmount } = render(<SqlBlock code={q} lang="sql" />);
    await user.click(screen.getByRole("button", { name: /Run in tab/ }));
    await waitFor(() => expect(toast).toHaveBeenCalled());
    expect(toast.mock.calls[0][0]).toContain("Choose the tab's connection");
    expect(useStore.getState().tabs.at(-1)?.sql).toBe(q);
    unmount();
    useStore.setState({ tabs: [] });
    useAi.setState({ connectionId: "chat-conn" });
    inApp = false;
    render(<SqlBlock code={q} lang="sql" />);
    await user.click(screen.getByRole("button", { name: /Run in tab/ }));
    await waitFor(() => expect(toast).toHaveBeenCalledTimes(2));
    expect(toast.mock.calls[1][0]).toContain("run in the DataBrain app");
    expect(useStore.getState().tabs.at(-1)?.sql).toBe(q);
    expect(parts).not.toHaveBeenCalled();
    expect(runTab).not.toHaveBeenCalled();
  });
});

describe("the approval of a query over several connections", () => {
  it("lists each part on its connection, production marked, and says Auto-approve doesn't answer it", async () => {
    const { ChatItemView } = await import("./ChatItems");
    const detail = {
      sql: "with o as (@id:p1 select 1), c as (@id:p2 select 2) select * from o, c",
      combined: true,
      connection: "Results (DuckDB)",
      connection_id: "results",
      kind: "read",
      parts: [
        { name: "o", connection: "Sales PG", connection_id: "p1", env: "prod", sql: "select 1" },
        { name: "c", connection: "CRM", connection_id: "p2", env: "dev", sql: "select 2" },
      ],
    };
    render(<ChatItemView item={{ id: "a1", kind: "approval", requestId: "r1", tool: "run_query", summary: "Revenue", detail, state: "pending" }} />);
    const parts = screen.getAllByRole("listitem");
    expect(parts).toHaveLength(2);
    expect(parts[0]).toHaveTextContent("o");
    expect(parts[0]).toHaveTextContent("on “Sales PG”");
    expect(parts[0]).toHaveTextContent("PRODUCTION");
    expect(parts[1]).toHaveTextContent("on “CRM”");
    expect(parts[1]).not.toHaveTextContent("PRODUCTION");
    expect(screen.getByText(/Auto-approve doesn't answer this/)).toBeInTheDocument();
  });

  it("lists no parts for a query on one connection", async () => {
    const { ChatItemView } = await import("./ChatItems");
    render(<ChatItemView item={{ id: "a2", kind: "approval", requestId: "r2", tool: "run_query", summary: "", detail: { sql: "select 1", connection_id: "chat-conn" }, state: "pending" }} />);
    expect(screen.queryByRole("list", { name: "Parts" })).not.toBeInTheDocument();
  });
});
