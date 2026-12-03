import { fireEvent, render, screen, within } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { ChartPin, Dashboard } from "../lib/charts";
import { useStore } from "../store";
import { DashboardTab } from "./DashboardTab";

const chart = (id: string, connection_id: string, sql: string): ChartPin => ({ id, title: `Chart ${id}`, connection_id, sql, kind: "bar", x: "day", y: ["total"], agg: "sum", series: null, limit: 20 });
const dash: Dashboard = { id: "d1", name: "Sales", charts: [chart("a", "pg", "select day, total from sales"), chart("b", "crm", "select day, total from leads")] };
const conn = (id: string, name: string) => ({ id, name, connected: true, env: "none", config: { kind: "postgres", auth: { method: "none" }, options: {} } });

let runSql: ReturnType<typeof vi.fn>;
beforeEach(() => {
  runSql = vi.fn(async () => {});
  useStore.setState({
    connections: [conn("pg", "Sales PG"), conn("crm", "CRM")] as never,
    dashboards: [dash],
    tabs: [{ id: "t1", title: "Sales", sql: "", connection_id: null, dashboard_id: "d1" }] as never,
    runs: {},
    runSql: runSql as never,
  });
});

describe("dashboard tab", () => {
  it("runs each chart once on its own connection and session, with the dashboard's row limit, the first time it shows", () => {
    const { rerender } = render(<DashboardTab tabId="t1" visible={false} />);
    // Hidden (restored at start-up behind another tab): nothing runs yet.
    expect(runSql).not.toHaveBeenCalled();

    rerender(<DashboardTab tabId="t1" visible />);
    expect(runSql.mock.calls.map((c) => [c[0], c[1], c[2], c[7]])).toEqual([
      ["dash:d1:a", "pg", "select day, total from sales", 100_000],
      ["dash:d1:b", "crm", "select day, total from leads", 100_000],
    ]);

    // Shown again: the charts keep their results.
    rerender(<DashboardTab tabId="t1" visible={false} />);
    rerender(<DashboardTab tabId="t1" visible />);
    expect(runSql).toHaveBeenCalledTimes(2);
  });

  it("says so when its dashboard was deleted", () => {
    useStore.setState({ dashboards: [] });
    render(<DashboardTab tabId="t1" visible />);
    expect(screen.getByText("This dashboard was deleted.")).toBeTruthy();
    expect(runSql).not.toHaveBeenCalled();
  });

  it("a chart whose connection was deleted says so and isn't run, on opening or on Refresh all", () => {
    useStore.setState({ connections: [conn("pg", "Sales PG")] as never });
    render(<DashboardTab tabId="t1" visible />);
    const card = screen.getByRole("region", { name: "Chart b" });
    expect(card.textContent).toContain("Its connection no longer exists.");
    expect(card.textContent).not.toContain("Running…");
    // Only the other chart runs.
    expect(runSql.mock.calls.map((c) => c[0])).toEqual(["dash:d1:a"]);
    fireEvent.click(screen.getByRole("button", { name: /Refresh all/ }));
    expect(runSql.mock.calls.map((c) => c[0])).toEqual(["dash:d1:a", "dash:d1:a"]);
    expect((within(card).getByRole("button", { name: "Refresh chart" }) as HTMLButtonElement).disabled).toBe(true);
  });

  it("shows a chart's failed query as its error", () => {
    useStore.setState({ runs: { "dash:d1:a": { running: false, statements: [{ index: 0, sql: "", error: { kind: "query", message: 'relation "sales" does not exist' } }] } } as never });
    render(<DashboardTab tabId="t1" visible />);
    expect(screen.getByRole("region", { name: "Chart a" }).textContent).toContain('relation "sales" does not exist');
  });
});
