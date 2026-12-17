import { describe, expect, it, vi } from "vitest";

vi.stubGlobal("localStorage", { getItem: () => null, setItem: () => {}, removeItem: () => {} });

vi.mock("./lib/api", () => ({
  isTauri: () => false,
  toError: (e: unknown) => ({ kind: "internal", message: String(e) }),
  onJobEvent: async () => () => {},
  onAuthEvent: async () => () => {},
  onAiEvent: async () => () => {},
  onKnowledgeEvent: async () => () => {},
  api: {
    setSetting: async () => {},
    aiListModels: async (id: string) => {
      modelCalls.push(id);
      return [{ id: `${id}-a` }, { id: `${id}-b` }];
    },
    aiCancel: async (id: string) => {
      cancelCalls.push(id);
      return backendKnowsRun.value;
    },
    aiSessionMessages: async () => [{ role: "user", content: { text: "hello" } }],
    aiSessions: async () => [
      { id: "s-old", title: "old", connection_id: "conn-of-session" },
      { id: "s-two", title: "two", connection_id: "conn-of-session" },
    ],
    aiSend: async () => {
      throw "provider unreachable";
    },
  },
}));
const modelCalls: string[] = [];
const cancelCalls: string[] = [];
const backendKnowsRun = { value: true };

/** Change the shown conversation (as the store does: in `chats`, mirrored at the top). */
async function setShown(patch: Record<string, unknown>) {
  const { useAi } = await import("./aiStore");
  const s = useAi.getState();
  const chats = s.chats.map((c) => (c.id === s.activeChatId ? { ...c, ...patch } : c));
  useAi.setState({ chats, ...patch });
}

describe("aiStore: provider settings and models", () => {
  it("offers provider settings for sign-in and key errors only", async () => {
    const { needsProviderSettings } = await import("./aiStore");
    expect(needsProviderSettings({ kind: "auth", message: "Kiro: Not signed in. Use “Sign in with browser”." })).toBe(true);
    expect(needsProviderSettings({ kind: "provider", message: "HTTP 401: invalid api key" })).toBe(true);
    expect(needsProviderSettings({ kind: "config", message: "choose a model for \"OpenAI\"" })).toBe(true);
    expect(needsProviderSettings({ kind: "provider", message: "rate limited, retry later" })).toBe(false);
    expect(needsProviderSettings({ kind: "policy", message: "provider \"x\" is not allowed for this connection" })).toBe(false);
  });

  it("loads a provider's models once and shares them", async () => {
    const { useAi } = await import("./aiStore");
    const [a, b] = await Promise.all([useAi.getState().loadModels("p1"), useAi.getState().loadModels("p1")]);
    expect(a).toEqual(["p1-a", "p1-b"]);
    expect(b).toBe(a);
    // Picking a model does not drop the list.
    useAi.getState().setProvider("p1", "p1-b");
    expect(useAi.getState().models.p1).toEqual(["p1-a", "p1-b"]);
    await useAi.getState().loadModels("p1");
    expect(modelCalls).toEqual(["p1"]);
    await useAi.getState().loadModels("p1", true);
    expect(modelCalls).toEqual(["p1", "p1"]);
  });
});

describe("aiStore: chat items", () => {
  it("shows a tool waiting for approval once, as the approval card", async () => {
    const { visibleItems } = await import("./aiStore");
    const items = [
      { id: "1", kind: "tool" as const, callId: "c1", tool: "run_query", args: { sql: "select 1" }, done: false },
      { id: "2", kind: "approval" as const, requestId: "r1", tool: "run_query", summary: "", detail: { sql: "select 1" }, state: "pending" as const },
    ];
    expect(visibleItems(items).map((i) => i.id)).toEqual(["2"]);
    // After approving, the running card shows again (spinner, then the result).
    const approved = [items[0], { ...items[1], state: "approved" as const }];
    expect(visibleItems(approved).map((i) => i.id)).toEqual(["1", "2"]);
  });
});

describe("aiStore: failed statement", () => {
  const doc = "select 1;\n\nselec 2 from t;\n";
  it("finds the failed statement at its run offsets, then by text when the doc moved", async () => {
    const { locateStatement, lineOf } = await import("./aiStore");
    const at = locateStatement(doc, { sql: "selec 2 from t", start: 11, end: 25 })!;
    expect(doc.slice(at.from, at.to)).toBe("selec 2 from t");
    expect(lineOf(doc, at.from)).toBe(3);
    // Text inserted above since the run: still found, nearest to the old offset.
    const moved = "-- note\n" + doc;
    const m = locateStatement(moved, { sql: "selec 2 from t", start: 11, end: 25 })!;
    expect(moved.slice(m.from, m.to)).toBe("selec 2 from t");
    expect(lineOf(moved, m.from)).toBe(4);
    // Edited away: not found.
    expect(locateStatement("select 1;", { sql: "selec 2 from t", start: 11, end: 25 })).toBeNull();
  });
});

describe("aiStore: while the assistant works", () => {
  it("queues a new question instead of dropping it", async () => {
    const { useAi } = await import("./aiStore");
    const { useStore } = await import("./store");
    useStore.setState({ backendAvailable: true });
    await setShown({ running: true, queued: [] });
    await useAi.getState().send({ message: "and by month?" });
    expect(useAi.getState().queued.map((q) => q.message)).toEqual(["and by month?"]);
    useAi.getState().removeQueued(useAi.getState().queued[0].id);
    expect(useAi.getState().queued).toEqual([]);
    await setShown({ running: false });
  });

  it("says what it is doing", async () => {
    const { workingStatus } = await import("./aiStore");
    expect(workingStatus([]).text).toBe("Thinking…");
    expect(workingStatus([{ id: "1", kind: "tool", callId: "c", tool: "run_query", args: {}, done: false }]).text).toBe("Working: run query…");
    expect(workingStatus([{ id: "1", kind: "assistant", text: "x", streaming: true }]).text).toBe("Writing the answer…");
    const wait = workingStatus([{ id: "1", kind: "approval", requestId: "r", tool: "run_query", summary: "", detail: {}, state: "pending" }]);
    expect(wait.waitingForYou).toBe(true);
  });
});

describe("aiStore: resend a failed question", () => {
  it("marks errors after signing in again and sends the question again", async () => {
    const { useAi } = await import("./aiStore");
    const retry = { message: "top customers?" };
    await setShown({
      running: true,
      queued: [],
      items: [{ id: "e1", kind: "error", text: "Kiro: Not signed in", providerId: "p1", retry }],
    });
    useAi.getState().markReauthed("p1");
    const e = useAi.getState().items[0];
    expect(e.kind === "error" && e.reauthed).toBe(true);
    // Still busy: the question waits instead of being dropped.
    useAi.getState().resend("e1");
    expect(useAi.getState().items).toEqual([]);
    expect(useAi.getState().queued.map((q) => q.message)).toEqual(["top customers?"]);
    await setShown({ running: false, queued: [] });
  });
});

describe("aiStore: Stop, queued questions and History", () => {
  it("a queued question keeps the editor it was asked from", async () => {
    const { useAi } = await import("./aiStore");
    const { useStore } = await import("./store");
    useStore.setState({ backendAvailable: true, tabs: [{ id: "tab-a", title: "a", sql: "", connection_id: null } as never], activeTabId: "tab-a" });
    await setShown({ running: true, queued: [] });
    await useAi.getState().send({ message: "and by month?" });
    // Another tab comes to the front before it is sent.
    useStore.setState({ tabs: [{ id: "tab-a" } as never, { id: "tab-b", title: "b", sql: "", connection_id: null } as never], activeTabId: "tab-b" });
    expect(useAi.getState().queued[0].targetKey).toBe("tab-a");
    useAi.getState().removeQueued(useAi.getState().queued[0].id);
    await setShown({ running: false });
  });

  it("Stop before the run's id is known stops it once it is; a run the backend lost ends here", async () => {
    const { useAi } = await import("./aiStore");
    cancelCalls.length = 0;
    await setShown({ running: true, runId: null });
    await useAi.getState().cancel();
    const shown = () => useAi.getState().chats.find((c) => c.id === useAi.getState().activeChatId)!;
    expect(shown().stopAsked).toBe(true);
    // Said at once, before the backend answers.
    expect(shown().stopping).toBe(true);
    expect(cancelCalls).toEqual([]);
    // The backend no longer knows the run: the conversation is not left "running".
    backendKnowsRun.value = false;
    await setShown({ running: true, runId: "lost", stopAsked: false, items: [{ id: "a", kind: "assistant", text: "half", streaming: true }] });
    await useAi.getState().cancel();
    expect(cancelCalls).toEqual(["lost"]);
    expect(shown().running).toBe(false);
    expect(shown().stopping).toBe(false);
    expect(shown().items[0]).toMatchObject({ streaming: false });
    // It does know it: its own end event finishes it, nothing changes here.
    backendKnowsRun.value = true;
    await setShown({ running: true, runId: "live" });
    await useAi.getState().cancel();
    expect(shown().running).toBe(true);
    expect(shown().stopping).toBe(true);
    await setShown({ running: false, runId: null, items: [], stopping: false });
  });

  it("a History conversation opened into an empty chat doesn't inherit its Auto-approve", async () => {
    const { useAi } = await import("./aiStore");
    await setShown({ sessionId: null, running: false, items: [], queued: [], autoApprove: true });
    await useAi.getState().loadSession("s-old");
    const shown = useAi.getState().chats.find((c) => c.sessionId === "s-old")!;
    expect(shown.autoApprove).toBe(false);
  });
});

describe("aiStore: what Auto-approve may answer", () => {
  it("only calls on the conversation's own connection, never jobs or what only the user may approve", async () => {
    const { autoApprovable } = await import("./aiStore");
    const { useStore } = await import("./store");
    useStore.setState({ connections: [{ id: "dev", name: "Dev" } as never, { id: "prod", name: "Prod" } as never] });
    // Allowed: its own connection, by id or name, or a call that names none (a note, an editor read).
    expect(autoApprovable("dev", "run_query", { sql: "delete from t", connection_id: "dev" })).toBe(true);
    expect(autoApprovable("dev", "index_tables", { connection: "Dev" })).toBe(true);
    expect(autoApprovable("dev", "save_query", { name: "x" })).toBe(true);
    // Refused: another connection, a job, an only-the-user approval.
    expect(autoApprovable("dev", "run_query", { sql: "delete from orders", connection_id: "prod", connection: "Prod" })).toBe(false);
    expect(autoApprovable("dev", "run_query", { sql: "delete from orders", connection: "Prod" })).toBe(false);
    for (const tool of ["create_job", "update_job", "run_job"]) expect(autoApprovable("dev", tool, { connection_id: "dev" })).toBe(false);
    expect(autoApprovable("dev", "run_query", { sql: "select dbo.f()", connection_id: "dev", only_user: true })).toBe(false);
 
    // A query over several connections, even on the conversation's own connection: always the user's.
    expect(autoApprovable("dev", "run_query", { sql: "with a as (@id:dev select 1) select * from a", connection_id: "dev", combined: true })).toBe(false);
    expect(autoApprovable("dev", "run_query", { sql: "with a as (select 1) select * from a", connection_id: "dev", combined: false })).toBe(true);
  });
});

describe("aiStore: a failed start and History", () => {
  it("a failed start leaves no Stop armed for the next question", async () => {
    const { useAi } = await import("./aiStore");
    const { useStore } = await import("./store");
    useStore.setState({ backendAvailable: true });
    useAi.setState({ providerId: "p1" });
    await setShown({ running: false, runId: null, stopAsked: true, connectionId: "conn", items: [] });
    await useAi.getState().send({ message: "hello", connectionId: "conn" });
    const shown = useAi.getState().chats.find((c) => c.id === useAi.getState().activeChatId)!;
    expect(shown.running).toBe(false);
    expect(shown.stopAsked).toBe(false);
    await setShown({ items: [] });
  });

  it("a History conversation opened into an empty chat is on its own connection", async () => {
    const { useAi } = await import("./aiStore");
    await useAi.getState().newChat();
    await setShown({ sessionId: null, running: false, items: [], queued: [], connectionId: "blank-chats-connection" });
    await useAi.getState().loadSession("s-two");
    const shown = useAi.getState().chats.find((c) => c.sessionId === "s-two")!;
    expect(shown.connectionId).toBe("conn-of-session");
  });
});
