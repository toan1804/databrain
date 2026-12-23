import { beforeEach, describe, expect, it, vi } from "vitest";
import { shownTabs, useStore } from "../store";
import { parseSplit } from "./split";

vi.mock("../lib/api", () => ({
  isTauri: () => false,
  toError: (e: unknown) => ({ kind: "internal", message: String(e) }),
  onJobEvent: async () => () => {},
  onAuthEvent: async () => () => {},
  onOracleAgent: async () => () => {},
  api: new Proxy({}, { get: () => async () => {} }),
}));

const st = () => useStore.getState();
const tab = (id: string) => ({ id, title: id, sql: "", connection_id: null });
const ids = () => st().tabs.map((t) => t.id);

beforeEach(() => {
  useStore.setState({ tabs: ["a", "b", "c", "d"].map(tab), activeTabId: "a", split: null, runs: {}, closedTabs: [] });
});

describe("split editor", () => {
  it("splits a dragged tab to the right, the tab in front staying on the left", () => {
    st().splitTab("c", "right");
    expect(st().split).toEqual({ right: ["c"], other: "a" });
    expect(st().activeTabId).toBe("c");
    expect(shownTabs(st())).toEqual(["c", "a"]);
  });

  it("splits a tab to the left: every other tab goes right", () => {
    st().splitTab("b", "left");
    expect(st().split).toEqual({ right: ["a", "c", "d"], other: "a" });
    expect(st().activeTabId).toBe("b");
  });

  it("splitting the tab in front puts its neighbour in front of the other pane", () => {
    st().splitTab("a", "right");
    expect(st().split).toEqual({ right: ["a"], other: "b" });
  });

  it("⌘\\ on a lone tab opens a new query tab beside it, and joins again", () => {
    useStore.setState({ tabs: [tab("a")], activeTabId: "a" });
    st().toggleSplit();
    const added = st().activeTabId!;
    expect(added).not.toBe("a");
    expect(st().split).toEqual({ right: [added], other: "a" });
    st().toggleSplit();
    expect(st().split).toBeNull();
    expect(st().activeTabId).toBe(added);
    expect(ids()).toEqual(["a", added]);
  });

  it("focusing the other pane keeps the tab left behind in front of its pane", () => {
    st().splitTab("c", "right");
    st().setActiveTab("b");
    expect(st().split).toEqual({ right: ["c"], other: "c" });
    expect(shownTabs(st())).toEqual(["b", "c"]);
    st().setActiveTab("c");
    expect(st().split?.other).toBe("b");
  });

  it("opens a new tab in the focused pane", () => {
    st().splitTab("c", "right");
    const id = st().newTab();
    expect(st().split).toEqual({ right: ["c", id], other: "a" });
    st().setActiveTab("a");
    const left = st().newTab();
    expect(st().split?.right).not.toContain(left);
    expect(st().split?.other).toBe(id);
  });

  it("closing the focused tab shows its neighbour in the same pane", () => {
    st().placeTab("c", 1);
    st().placeTab("d", 1);
    expect(st().split?.right).toEqual(["c", "d"]);
    st().closeTab("d");
    expect(st().activeTabId).toBe("c");
    expect(st().split).toEqual({ right: ["c"], other: "a" });
  });

  it("closing the other pane's tab in front shows its neighbour there", () => {
    st().splitTab("c", "right");
    st().closeTab("a");
    expect(st().activeTabId).toBe("c");
    expect(st().split?.other).toBe("b");
  });

  it("a pane left empty ends the split, the other pane's tab in front", () => {
    st().splitTab("c", "right");
    st().closeTab("c");
    expect(st().split).toBeNull();
    expect(st().activeTabId).toBe("a");
    st().splitTab("d", "right");
    st().placeTab("d", 0);
    expect(st().split).toBeNull();
    expect(st().activeTabId).toBe("d");
  });

  it("moves a tab between panes and reorders within one", () => {
    st().splitTab("c", "right");
    st().placeTab("a", 1, "c");
    expect(ids()).toEqual(["b", "a", "c", "d"]);
    expect(st().split).toEqual({ right: ["a", "c"], other: "b" });
    // At the end of the pane without a place.
    st().placeTab("b", 1);
    expect(ids()).toEqual(["a", "c", "b", "d"]);
    expect(st().split).toEqual({ right: ["a", "c", "b"], other: "d" });
    // Without a split, a reorder only.
    st().toggleSplit();
    st().placeTab("a", 0);
    expect(ids()).toEqual(["c", "b", "d", "a"]);
    expect(st().split).toBeNull();
  });

  it("restores a saved split fitted to the tabs there are", () => {
    expect(parseSplit("x")).toBeNull();
    expect(parseSplit({ right: ["c", 3], other: "a" })).toEqual({ right: ["c"], other: "a" });
    // A tab not restored (a DDL view) is left out; the other pane's front moves to one of its tabs.
    useStore.setState({ split: { right: ["c", "gone"], other: "gone" }, activeTabId: "a" });
    expect(st().split).toEqual({ right: ["c"], other: "c" });
    useStore.setState({ split: { right: ["gone"], other: "a" } });
    expect(st().split).toBeNull();
  });
});
