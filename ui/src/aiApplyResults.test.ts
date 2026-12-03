import { beforeEach, describe, expect, it, vi } from "vitest";

// The assistant proposes SQL over outputs (results.<name>) for a tab on
// another connection: accepting it moves the tab to Results (DuckDB), as the
// toolbar would, so an open transaction is asked about first.
vi.stubGlobal("localStorage", { getItem: () => null, setItem: () => {}, removeItem: () => {} });

const responded: { accepted: boolean }[] = [];
const txEnds: [string, string, boolean][] = [];
vi.mock("./lib/api", () => ({
  isTauri: () => false,
  toError: (e: unknown) => ({ kind: "internal", message: String(e) }),
  onJobEvent: async () => () => {},
  onAuthEvent: async () => () => {},
  onAiEvent: async () => () => {},
  onKnowledgeEvent: async () => () => {},
  api: {
    setSetting: async () => {},
    resultsConnection: async () => "res",
    aiRespond: async (_id: string, answer: { accepted: boolean }) => {
      responded.push(answer);
      return true;
    },
    endTransaction: async (conn: string, tab: string, commit: boolean) => {
      txEnds.push([conn, tab, commit]);
      return false;
    },
  },
}));
vi.mock("./editorBridge", () => ({ editorBridge: { apply: () => true, get: () => undefined, snapshot: () => undefined } }));

const { useStore } = await import("./store");
const { useAi } = await import("./aiStore");
const st = () => useStore.getState();

const conn = (id: string, kind: string) => ({ id, name: id, config: { kind } }) as never;

/** A pending edit proposal replacing all of tab `t` with SQL over an output. */
function propose() {
  const chat = { ...useAi.getState().chats[0], id: "chat", items: [{ id: "e1", kind: "edit", requestId: "r1", targetKey: "t", proposal: { mode: "replace_all", sql: "select * from results.orders", title: "" }, before: "", state: "pending" }] };
  useAi.setState({ chats: [chat as never], activeChatId: "chat" });
}

beforeEach(() => {
  responded.length = 0;
  txEnds.length = 0;
  useStore.setState({
    connections: [conn("pg", "postgres"), conn("res", "duckdb")],
    tabs: [{ id: "t", title: "Q", sql: "select 1", connection_id: "pg" }],
    activeTabId: "t",
    txOpen: {},
    runs: {},
    confirm: null,
    toast: vi.fn() as never,
  });
});

describe("the assistant moving a tab to Results", () => {
  it("moves at once without a transaction", async () => {
    propose();
    await useAi.getState().respondEdit("e1", true);
    expect(st().tabs[0].connection_id).toBe("res");
    expect(st().confirm).toBeNull();
    expect(responded).toEqual([{ accepted: true }]);
  });

  it("with a transaction open asks first, and doesn't hold the assistant's answer meanwhile", async () => {
    useStore.setState({ txOpen: { t: "pg" } });
    propose();
    await useAi.getState().respondEdit("e1", true);
    // The assistant has its answer; the tab waits for the user's.
    expect(responded).toEqual([{ accepted: true }]);
    expect(st().tabs[0].connection_id).toBe("pg");
    expect(st().confirm?.title).toBe("Switch connections with an open transaction?");

    // Commit: ended on its own connection, then moved.
    st().confirm!.onConfirm();
    await vi.waitFor(() => expect(st().tabs[0].connection_id).toBe("res"));
    expect(txEnds).toEqual([["pg", "t", true]]);
  });
});
