import { beforeEach, describe, expect, it, vi } from "vitest";

const calls: string[] = [];
vi.mock("./lib/api", () => ({
  isTauri: () => false,
  toError: (e: unknown) => ({ kind: "internal", message: String(e) }),
  onJobEvent: async () => () => {},
  onAuthEvent: async () => () => {},
  onOracleAgent: async () => () => {},
  api: new Proxy({}, { get: (_t, name) => async () => void calls.push(String(name)) }),
}));
vi.mock("@tauri-apps/plugin-clipboard-manager", () => ({ writeText: async () => {} }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ save: async () => null, open: async () => null }));

const { useStore, isQueryTab } = await import("./store");
const { openColumnLineage } = await import("./components/LineageTab");
const { openLineage } = await import("./components/openTabs");

beforeEach(() => {
  calls.length = 0;
  useStore.setState({ tabs: [{ id: "q", title: "Sales", sql: "select a from t", connection_id: "c" }], activeTabId: "q", runs: {} });
});

describe("lineage tab", () => {
  it("opens a view-only tab with the editor's SQL and reuses it", () => {
    openLineage("q");
    const st = useStore.getState();
    const t = st.tabs.find((x) => x.id === st.activeTabId)!;
    expect(t.title).toBe("Lineage · Sales");
    expect(t.lineage).toEqual({ source: "q", base: 0, whole: true });
    expect(t.sql).toBe("select a from t");
    expect(t.connection_id).toBe("c");
    expect(isQueryTab(t)).toBe(false);
    useStore.getState().updateTab("q", { sql: "select b from t" });
    useStore.getState().setActiveTab("q");
    openLineage("q");
    expect(useStore.getState().tabs.filter((x) => x.lineage)).toHaveLength(1);
    expect(useStore.getState().tabs.find((x) => x.lineage)!.sql).toBe("select b from t");
  });

  it("opens one column's flow in its own tab, reused per column", () => {
    openLineage("q");
    const diagram = useStore.getState().tabs.find((x) => x.lineage)!;
    openColumnLineage(diagram, "Result", "total");
    const st = useStore.getState();
    const col = st.tabs.find((x) => x.id === st.activeTabId)!;
    expect(col.title).toBe("Lineage · total");
    expect(col.lineage).toEqual({ source: "q", base: 0, whole: true, column: { node: "Result", column: "total" } });
    expect(isQueryTab(col)).toBe(false);
    openColumnLineage(diagram, "Result", "total");
    openColumnLineage(diagram, "Result", "name");
    expect(useStore.getState().tabs.filter((x) => x.lineage?.column)).toHaveLength(2);
    // "Lineage" from the editor goes back to the diagram tab, not a column tab.
    openLineage("q");
    expect(useStore.getState().activeTabId).toBe(diagram.id);
  });

  it("keeps a part's column tab apart from the diagram's, and moves a reused one to the new source", () => {
    openLineage("q");
    const diagram = useStore.getState().tabs.find((x) => x.lineage && !x.lineage.column)!;
    const part = { ...diagram, id: "p", sql: "select total from orders", connection_id: "pg", lineage: { source: "q", base: 12, whole: false, part: "o" } };
    useStore.setState({ tabs: [...useStore.getState().tabs, part] });
    openColumnLineage(diagram, "Result", "total");
    openColumnLineage(part, "Result", "total");
    const cols = useStore.getState().tabs.filter((x) => x.lineage?.column);
    expect(cols.map((t) => [t.connection_id, t.lineage?.base, t.lineage?.part ?? null])).toEqual([
      ["c", 0, null],
      ["pg", 12, "o"],
    ]);
    // The part moved in the editor (and its connection changed): the reused tab follows.
    openColumnLineage({ ...part, connection_id: "pg2", lineage: { ...part.lineage, base: 30 } }, "Result", "total");
    const moved = useStore.getState().tabs.filter((x) => x.lineage?.column && x.lineage.part === "o");
    expect(moved).toHaveLength(1);
    expect([moved[0].connection_id, moved[0].lineage?.base]).toEqual(["pg2", 30]);
  });

  it("can't be run; nothing to trace in an empty editor", async () => {
    openLineage("q");
    const id = useStore.getState().activeTabId!;
    await useStore.getState().runTab(id, "all", { doc: "drop table t", selFrom: 0, selTo: 0, cursor: 0 });
    expect(calls).toEqual([]);
    useStore.setState({ tabs: [{ id: "e", title: "Empty", sql: "  ", connection_id: null }], activeTabId: "e" });
    openLineage("e");
    expect(useStore.getState().tabs).toHaveLength(1);
  });

  it("traces a combined query's part on its own connection, in a tab of its own", async () => {
    const { openPartLineage } = await import("./components/openTabs");
    const sql = 'with o as (@"Sales PG"  select id from orders) select * from o';
    useStore.setState({ tabs: [{ id: "q", title: "Sales", sql, connection_id: "c" }], activeTabId: "q" });
    openLineage("q");
    const diagram = useStore.getState().tabs.find((x) => x.lineage)!;
    const b = sql.indexOf("(@");
    const part = {
      name: "o",
      reference: "Sales PG",
      body_start: b,
      body_end: sql.indexOf(") select") + 1,
      inner_start: sql.indexOf('"  ') + 1,
      inner_end: sql.indexOf(") select"),
      sql: "select id from orders",
      connection: { id: "pg", name: "Sales PG", kind: "postgres" as const, env: "none" as const, read_only: false, color: null },
      unknown: null,
    };
    openPartLineage(diagram, part);
    const st = useStore.getState();
    const t = st.tabs.find((x) => x.id === st.activeTabId)!;
    expect([t.title, t.sql, t.connection_id]).toEqual(["Lineage · o (Sales PG)", "select id from orders", "pg"]);
    expect(t.lineage).toEqual({ source: "q", base: sql.indexOf("select id"), whole: false, part: "o" });
    // Reused for the part; "Lineage" from the editor still opens the diagram.
    openPartLineage(diagram, part);
    expect(useStore.getState().tabs.filter((x) => x.lineage?.part)).toHaveLength(1);
    openLineage("q");
    expect(useStore.getState().activeTabId).toBe(diagram.id);
    // A part on an unknown connection can't be traced.
    openPartLineage(diagram, { ...part, name: "x", connection: null });
    expect(useStore.getState().tabs.filter((x) => x.lineage?.part)).toHaveLength(1);
  });
});
