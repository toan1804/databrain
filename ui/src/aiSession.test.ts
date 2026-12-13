import { describe, expect, it, vi } from "vitest";
import type { AgentEvent } from "./lib/types";

vi.stubGlobal("localStorage", { getItem: () => null, setItem: () => {}, removeItem: () => {} });

let handler: ((e: AgentEvent) => void) | null = null;
const sent: { session_id?: string | null; context?: { connections?: string[] } }[] = [];
let n = 0;
const responses: { request_id: string; body: unknown }[] = [];
const cancelled: string[] = [];
const left: string[] = [];
/** When set, ai_send only returns the run id; the test sends the events. */
let manual = false;
/** What ai_respond answers: delivered (true), nothing waits (false), or a failure. */
let respond: boolean | Error = true;
/** When set, ai_send waits for it before returning (a run that is starting). */
let hold: Promise<void> | null = null;

/** What `combined_parts` answers, read loosely: `name as (@conn sql)` parts in `;`-separated statements. */
function fakeParts(text: string) {
  const out: unknown[] = [];
  let at = 0;
  for (const seg of text.split(";")) {
    const start = at + (seg.length - seg.trimStart().length);
    const end = at + seg.trimEnd().length;
    at += seg.length + 1;
    if (!seg.includes("(@")) continue;
    const parts = [...seg.matchAll(/(\w+) as \(@(\w+)( [^)]*)\)/gi)].map((m) => {
      const body = at - seg.length - 1 + m.index + m[0].indexOf("(");
      const known = ["shop", "payroll", "local"].includes(m[2].toLowerCase());
      return {
        name: m[1],
        reference: m[2],
        body_start: body,
        body_end: body + m[0].length - m[0].indexOf("("),
        inner_start: body + 2 + m[2].length,
        inner_end: body + m[0].length - m[0].indexOf("(") - 1,
        sql: m[3].trim(),
        connection: known ? { id: m[2].toLowerCase(), name: m[2] } : null,
        unknown: known ? null : `no connection named "${m[2]}"`,
      };
    });
    out.push({ start, end, parts, error: null, loose: !/^\s*with\b/i.test(seg) });
  }
  return out;
}

vi.mock("./lib/api", () => ({
  isTauri: () => true,
  toError: (e: unknown) => ({ kind: "internal", message: String(e) }),
  onJobEvent: async () => () => {},
  onAuthEvent: async () => () => {},
  onAiEvent: async (h: (e: AgentEvent) => void) => {
    handler = h;
    return () => {};
  },
  onKnowledgeEvent: async () => () => {},
  api: {
    combinedParts: async (_kind: string, text: string) => fakeParts(text),
    getSettings: async () => ({}),
    aiCancel: async (run_id: string) => {
      cancelled.push(run_id);
      return true;
    },
    aiLeaveSession: async (id: string) => {
      left.push(id);
    },
    // A saved conversation, for loadSession.
    aiSessions: async () => [{ id: "s-other", title: "Other", connection_id: "c1" }],
    aiSessionMessages: async () => [],
    aiRespond: async (request_id: string, body: unknown) => {
      if (respond instanceof Error) throw respond;
      responses.push({ request_id, body });
      return respond;
    },
    setSetting: async () => {},
    aiListProviders: async () => [{ id: "p", name: "P", kind: "openai", config: {}, has_key: true }],
    aiSend: async (req: (typeof sent)[number]) => {
      sent.push(req);
      const run_id = `run${++n}`;
      if (hold) await hold;
      if (manual) return run_id;
      // A fast backend: the run starts (and finishes) before ai_send returns.
      handler?.({ type: "started", session_id: "sess-1", run_id } as AgentEvent);
      handler?.({ type: "finished", session_id: "sess-1", run_id, text: "ok" } as AgentEvent);
      return run_id;
    },
  },
}));

describe("AI conversation memory", () => {
  it("keeps the session when the run's first events beat ai_send's reply", async () => {
    const { useStore } = await import("./store");
    const { useAi } = await import("./aiStore");
    useStore.setState({ backendAvailable: true });
    await useAi.getState().init();
    await useAi.getState().send({ message: "top customers?", connectionId: "c1", targetKey: null });
    expect(useAi.getState().sessionId).toBe("sess-1");
    expect(useAi.getState().running).toBe(false);
    // The next question continues it, also on another connection.
    await useAi.getState().send({ message: "and by month?", connectionId: "c2", targetKey: null });
    expect(sent.map((r) => r.session_id)).toEqual([null, "sess-1"]);
  });
});

describe("AI on several connections", () => {
  it("sends the other chosen connections that still have AI on", async () => {
    const { useStore } = await import("./store");
    const { useAi } = await import("./aiStore");
    const conn = (id: string, ai: boolean) => ({ id, name: id, ai_policy: { ai_enabled: ai } });
    useStore.setState({ connections: [conn("c1", true), conn("c2", true), conn("off", false)] as never });
    useAi.getState().setAlsoConnections(["c2", "off", "gone", "c1"]);
    await useAi.getState().send({ message: "compare both", connectionId: "c1", targetKey: null });
    expect(sent.at(-1)?.context?.connections).toEqual(["c2"]);
  });
});

describe("auto-approve", () => {
  it("approves this conversation's requests, and asks again in a new chat", async () => {
    const { useAi } = await import("./aiStore");
    const ask = (id: string) => handler?.({ type: "approval_request", run_id: "rx", request_id: id, tool: "run_query", summary: "write", detail: { sql: "delete from t" } } as unknown as AgentEvent);
    const shown = (patch: Record<string, unknown>) => {
      const s = useAi.getState();
      useAi.setState({ chats: s.chats.map((c) => (c.id === s.activeChatId ? { ...c, ...patch } : c)), ...patch });
    };
    shown({ runId: "rx", running: true, items: [], autoApprove: false });
    ask("q1");
    expect(responses.find((r) => r.request_id === "q1")).toBeUndefined();
    // Turning it on approves what is waiting, and what comes next.
    useAi.getState().setAutoApprove(true);
    ask("q2");
    await Promise.resolve();
    expect(responses.filter((r) => ["q1", "q2"].includes(r.request_id)).map((r) => (r.body as { approved: boolean }).approved)).toEqual([true, true]);
    await new Promise((r) => setTimeout(r, 0));
    expect(useAi.getState().items.filter((i) => i.kind === "approval").every((i) => i.kind === "approval" && i.state === "approved" && i.auto)).toBe(true);
    // A new conversation asks again.
    useAi.getState().newChat();
    expect(useAi.getState().autoApprove).toBe(false);
    // (The first conversation keeps its run in its own tab; this one has another.)
    shown({ runId: "ry", running: true });
    handler?.({ type: "approval_request", run_id: "ry", request_id: "q3", tool: "run_query", summary: "write", detail: { sql: "delete from t" } } as unknown as AgentEvent);
    expect(responses.find((r) => r.request_id === "q3")).toBeUndefined();
  });
});

describe("several conversations", () => {
  it("work at the same time, each with its own run, answer and approvals", async () => {
    const { useAi } = await import("./aiStore");
    manual = true;
    const ai = () => useAi.getState();
    const a = ai().newChat();
    await ai().send({ chatId: a, message: "question A", connectionId: "c1", targetKey: null });
    // B starts while A is still working: it is not queued behind A.
    const b = ai().newChat();
    expect(b).not.toBe(a);
    await ai().send({ chatId: b, message: "question B", connectionId: "c1", targetKey: null });
    const chatA = () => ai().chats.find((c) => c.id === a)!;
    const chatB = () => ai().chats.find((c) => c.id === b)!;
    expect(chatA().running && chatB().running).toBe(true);
    expect(chatB().queued).toEqual([]);
    const [runA, runB] = [chatA().runId!, chatB().runId!];
    expect(runA).not.toBe(runB);

    // Events go to the conversation of their run.
    handler?.({ type: "started", session_id: "sA", run_id: runA } as AgentEvent);
    handler?.({ type: "started", session_id: "sB", run_id: runB } as AgentEvent);
    handler?.({ type: "text_delta", session_id: "sA", run_id: runA, text: "answer A" } as AgentEvent);
    handler?.({ type: "text_delta", session_id: "sB", run_id: runB, text: "answer B" } as AgentEvent);
    handler?.({ type: "approval_request", run_id: runA, request_id: "ra", tool: "run_query", summary: "", detail: {} } as unknown as AgentEvent);
    const texts = (id: string) => ai().chats.find((c) => c.id === id)!.items.filter((i) => i.kind === "assistant").map((i) => (i as { text: string }).text);
    expect(texts(a)).toEqual(["answer A"]);
    expect(texts(b)).toEqual(["answer B"]);
    expect(chatA().items.some((i) => i.kind === "approval")).toBe(true);
    expect(chatB().items.some((i) => i.kind === "approval")).toBe(false);
    expect([chatA().sessionId, chatB().sessionId]).toEqual(["sA", "sB"]);

    // B is shown; A finishing in the background is marked unread.
    expect(ai().activeChatId).toBe(b);
    handler?.({ type: "finished", session_id: "sA", run_id: runA, text: "answer A" } as AgentEvent);
    expect(chatA().running).toBe(false);
    expect(chatA().unread).toBe(true);
    expect(chatB().running).toBe(true);
    ai().switchChat(a);
    expect(ai().activeChatId).toBe(a);
    expect(chatA().unread).toBe(false);
    expect(ai().items).toBe(chatA().items);

    // Closing B stops its run and lets its results go (it stays in history); A stays.
    ai().closeChat(b);
    expect(cancelled).toContain(runB);
    expect(left).toEqual(["sB"]);
    expect(ai().chats.some((c) => c.id === b)).toBe(false);
    expect(ai().activeChatId).toBe(a);
    manual = false;
  });

  it("a new chat in the background leaves the shown one shown", async () => {
    const { useAi } = await import("./aiStore");
    const shown = useAi.getState().activeChatId;
    const id = useAi.getState().newChat({ activate: false });
    expect(useAi.getState().activeChatId).toBe(shown);
    expect(useAi.getState().chats.some((c) => c.id === id)).toBe(true);
  });

  it("opening a history entry that is open shows its tab", async () => {
    const { useAi } = await import("./aiStore");
    const open = useAi.getState().chats.find((c) => c.sessionId === "sA")!;
    const n = useAi.getState().chats.length;
    useAi.getState().newChat();
    await useAi.getState().loadSession("sA");
    expect(useAi.getState().activeChatId).toBe(open.id);
    expect(useAi.getState().chats.length).toBeLessThanOrEqual(n + 1);
  });
});

describe("approval answers", () => {
  it("show the outcome only once the backend took it, and say when nothing waits any more", async () => {
    const { useStore } = await import("./store");
    const { useAi } = await import("./aiStore");
    const toasts: string[] = [];
    useStore.setState({ toast: (m: string) => void toasts.push(m) });
    const shown = (patch: Record<string, unknown>) => {
      const s = useAi.getState();
      useAi.setState({ chats: s.chats.map((c) => (c.id === s.activeChatId ? { ...c, ...patch } : c)), ...patch });
    };
    useAi.getState().newChat();
    shown({ runId: "rz", running: true, items: [], autoApprove: false });
    const ask = (id: string) => handler?.({ type: "approval_request", run_id: "rz", request_id: id, tool: "run_query", summary: "", detail: { sql: "select 1" } } as unknown as AgentEvent);
    const item = (rid: string) => useAi.getState().items.find((i) => i.kind === "approval" && i.requestId === rid) as { id: string; state: string; sending?: boolean };

    // The run stopped meanwhile: not "Approved".
    respond = false;
    ask("e1");
    await useAi.getState().respondApproval(item("e1").id, true);
    expect(item("e1").state).toBe("expired");

    // Sending failed: still pending (try again), and the user is told.
    respond = new Error("backend gone");
    ask("e2");
    await useAi.getState().respondApproval(item("e2").id, true);
    expect([item("e2").state, item("e2").sending]).toEqual(["pending", false]);
    expect(toasts.some((t) => t.includes("not sent") && t.includes("backend gone"))).toBe(true);

    // Delivered: approved. The answer says whether Auto-approve gave it (for the trace).
    respond = true;
    await useAi.getState().respondApproval(item("e2").id, true);
    expect(item("e2").state).toBe("approved");
    expect(responses.at(-1)?.body).toMatchObject({ approved: true, auto: false });
    ask("e3");
    await useAi.getState().respondApproval(item("e3").id, true, undefined, true);
    expect(responses.at(-1)?.body).toMatchObject({ approved: true, auto: true });
  });
});

// docs/design/combined-phase3.md §0: a combined statement's parts name other
// connections; their SQL goes to the AI only when each allows it.
describe("combined statements in the assistant's context", () => {
  const closed = "with p as (@Payroll select salary from staff) select * from p";
  const fine = "with a as (@Shop select id from orders) select count(*) from a";

  async function setup() {
    const { useStore } = await import("./store");
    const conn = (id: string, ai: object) => ({ id, name: id, config: { kind: "postgres" }, ai_policy: { ai_enabled: true, allowed_providers: [], ...ai } });
    useStore.setState({ backendAvailable: true, connections: [conn("shop", {}), conn("payroll", { ai_enabled: false }), conn("local", { allowed_providers: ["local-model"] })] as never });
    return import("./aiStore");
  }

  it("leaves out editor text with a part whose connection doesn't allow the AI, and says why", async () => {
    const { useAi } = await setup();
    useAi.getState().newChat();
    await useAi.getState().send({ message: "explain", connectionId: "shop", targetKey: null, context: { editor_sql: `${fine};\n${closed}`, selection: fine } });
    const ctx = (sent.at(-1) as { context: Record<string, unknown> }).context;
    expect(ctx.editor_sql).toBeNull();
    expect(ctx.selection).toBe(fine);
    expect(String(ctx.left_out)).toContain("the editor's SQL");
    // Everything allowed: nothing is left out.
    useAi.getState().newChat();
    await useAi.getState().send({ message: "explain", connectionId: "shop", targetKey: null, context: { editor_sql: fine } });
    const ok = (sent.at(-1) as { context: Record<string, unknown> }).context;
    expect([ok.editor_sql, ok.left_out ?? null]).toEqual([fine, null]);
  });

  it("checks each text: another provider, an unknown connection, a statement cut after its WITH", async () => {
    const { leaveOutClosedParts } = await setup();
    const check = async (text: string, provider = "cloud") =>
      (await leaveOutClosedParts({ editor: text, selection: null, failed: null }, null, "shop", provider)).texts.editor;
    expect(await check(fine)).toBe(fine);
    expect(await check("with l as (@Local select 1) select * from l")).toBeNull();
    expect(await check("with l as (@Local select 1) select * from l", "local-model")).not.toBeNull();
    expect(await check("with n as (@Nobody select 1) select * from n")).toBeNull();
    expect(await check("1), p as (@Shop select 2) select * from p")).toBeNull();
    expect(await check("select * from t where id in (1, 2)")).not.toBeNull();
  });

  it("a selection inside a part is that part's text", async () => {
    const { leaveOutClosedParts } = await setup();
    const doc = "with a as (@Shop select id from orders), p as (@Payroll select salary from staff) select * from a, p";
    const select = async (inner: string) => {
      const from = doc.indexOf(inner);
      const snap = { sql: doc, selection: inner, range: { from, to: from + inner.length } };
      return (await leaveOutClosedParts({ editor: null, selection: inner, failed: null }, snap, "shop", "cloud")).texts.selection;
    };
    // The closed part's own SQL has no `@` of its own: its place in the editor tells.
    expect(await select("select salary from staff")).toBeNull();
    expect(await select("select id from orders")).toBe("select id from orders");
    expect(await select("select * from a, p")).toBeNull();
  });
});

/** An editor the store can read and change (a CodeMirror state without a view). */
async function fakeEditor(key: string, doc: string) {
  const { EditorState } = await import("@codemirror/state");
  const { editorBridge } = await import("./editorBridge");
  const view = {
    state: EditorState.create({ doc }),
    dispatch(spec: import("@codemirror/state").TransactionSpec) {
      view.state = view.state.update(spec).state;
    },
    focus() {},
  };
  editorBridge.register(key, view as never);
  return {
    text: () => view.state.doc.toString(),
    type: (insert: string) => view.dispatch({ changes: { from: view.state.doc.length, insert } }),
    close: () => editorBridge.unregister(key, view as never),
  };
}

/** Show a conversation of its own, with `patch`. */
async function shownChat(patch: Record<string, unknown>) {
  const { useAi } = await import("./aiStore");
  useAi.getState().newChat();
  const s = useAi.getState();
  useAi.setState({ chats: s.chats.map((c) => (c.id === s.activeChatId ? { ...c, ...patch } : c)), ...patch });
  return useAi.getState().activeChatId;
}

const tick = () => new Promise((r) => setTimeout(r, 0));
const answer = (id: string) => responses.find((r) => r.request_id === id)?.body;

describe("edit proposals", () => {
  it("Auto-approve applies an edit only onto the editor the assistant read", async () => {
    const { useStore } = await import("./store");
    const { useAi } = await import("./aiStore");
    const toasts: string[] = [];
    useStore.setState({ toast: (m: string) => void toasts.push(m) });
    const ed = await fakeEditor("tab-e", "select 1");
    await shownChat({ runId: "re", running: true, items: [], autoApprove: true, targetKey: "tab-e" });
    const propose = (id: string, sql: string) =>
      handler?.({ type: "edit_proposal", run_id: "re", request_id: id, proposal: { sql, mode: "replace_all" } } as unknown as AgentEvent);

    // The assistant reads the editor, the user types, then the proposal comes: not applied.
    handler?.({ type: "editor_request", run_id: "re", request_id: "read1" } as unknown as AgentEvent);
    await tick();
    expect((answer("read1") as { sql: string }).sql).toBe("select 1");
    ed.type(" -- mine");
    propose("p1", "select 2");
    await tick();
    expect(ed.text()).toBe("select 1 -- mine");
    expect(answer("p1")).toEqual({ accepted: false });
    expect(toasts.some((t) => t.startsWith("Not applied") && t.includes("edited since"))).toBe(true);
    expect(useAi.getState().items.find((i) => i.kind === "edit" && i.requestId === "p1")).toMatchObject({ state: "rejected" });

    // Read again, unchanged since: applied; and the next edit builds on it.
    handler?.({ type: "editor_request", run_id: "re", request_id: "read2" } as unknown as AgentEvent);
    await tick();
    propose("p2", "select 2");
    await tick();
    expect([ed.text(), answer("p2")]).toEqual(["select 2", { accepted: true }]);
    propose("p3", "select 3");
    await tick();
    expect([ed.text(), answer("p3")]).toEqual(["select 3", { accepted: true }]);

    // The editor is closed: not applied, the assistant is told, and so is the user.
    ed.close();
    toasts.length = 0;
    propose("p4", "select 4");
    await tick();
    expect(answer("p4")).toEqual({ accepted: false });
    expect(toasts).toContain("Not applied: the target editor was closed");
  });

  it("by hand, an edit is applied onto the editor the card was shown with", async () => {
    const { useAi } = await import("./aiStore");
    const ed = await fakeEditor("tab-h", "select 1");
    await shownChat({ runId: "rh", running: true, items: [], autoApprove: false, targetKey: "tab-h" });
    handler?.({ type: "editor_request", run_id: "rh", request_id: "hr" } as unknown as AgentEvent);
    await tick();
    ed.type(" -- mine");
    handler?.({ type: "edit_proposal", run_id: "rh", request_id: "hp", proposal: { sql: "select 2", mode: "replace_all" } } as unknown as AgentEvent);
    await tick();
    expect(answer("hp")).toBeUndefined();
    const item = useAi.getState().items.find((i) => i.kind === "edit" && i.requestId === "hp")!;
    await useAi.getState().respondEdit(item.id, true);
    expect([ed.text(), answer("hp")]).toEqual(["select 2", { accepted: true }]);
    ed.close();
  });
});

describe("closing a conversation", () => {
  it("declines its pending approval and edit", async () => {
    const { useAi } = await import("./aiStore");
    const id = await shownChat({ runId: "rc", running: true, items: [], autoApprove: false, targetKey: null });
    handler?.({ type: "approval_request", run_id: "rc", request_id: "ca", tool: "run_query", summary: "", detail: { sql: "select 1" } } as unknown as AgentEvent);
    handler?.({ type: "edit_proposal", run_id: "rc", request_id: "ce", proposal: { sql: "select 1", mode: "new_tab" } } as unknown as AgentEvent);
    expect([answer("ca"), answer("ce")]).toEqual([undefined, undefined]);
    useAi.getState().closeChat(id);
    await tick();
    expect([answer("ca"), answer("ce")]).toEqual([{ approved: false }, { accepted: false }]);
    expect(cancelled).toContain("rc");
  });
});

describe("late events", () => {
  it("of a closed conversation's run are ignored, and its questions declined", async () => {
    const { useAi } = await import("./aiStore");
    const id = await shownChat({ runId: "rgone", running: true, items: [], autoApprove: true });
    useAi.getState().closeChat(id);
    const before = JSON.stringify(useAi.getState().chats.map((c) => c.items));
    handler?.({ type: "text_delta", session_id: "s-gone", run_id: "rgone", text: "late words" } as AgentEvent);
    handler?.({ type: "approval_request", run_id: "rgone", request_id: "late1", tool: "run_query", summary: "", detail: { sql: "select 1" } } as unknown as AgentEvent);
    handler?.({ type: "edit_proposal", run_id: "rgone", request_id: "late2", proposal: { sql: "select 1", mode: "new_tab" } } as unknown as AgentEvent);
    await tick();
    expect(JSON.stringify(useAi.getState().chats.map((c) => c.items))).toBe(before);
    expect([answer("late1"), answer("late2")]).toEqual([{ approved: false }, { accepted: false }]);
  });

  it("that come while another conversation starts are declined once it has started", async () => {
    const { useAi } = await import("./aiStore");
    const id = await shownChat({ runId: "rold", running: true, items: [] });
    useAi.getState().closeChat(id);
    let release = () => {};
    hold = new Promise<void>((r) => (release = r));
    manual = true;
    const fresh = useAi.getState().newChat();
    const sending = useAi.getState().send({ chatId: fresh, message: "q", connectionId: "c1", targetKey: null });
    for (let i = 0; i < 20 && sent.length === 0; i++) await tick();
    await tick();
    expect(useAi.getState().chats.find((c) => c.id === fresh)).toMatchObject({ running: true, runId: null });
    // Kept: it could be the starting run's.
    handler?.({ type: "approval_request", run_id: "rold", request_id: "late3", tool: "run_query", summary: "", detail: {} } as unknown as AgentEvent);
    await tick();
    expect(answer("late3")).toBeUndefined();
    release();
    await sending;
    await tick();
    expect(answer("late3")).toEqual({ approved: false });
    expect(useAi.getState().chats.find((c) => c.id === fresh)!.items.some((i) => i.kind === "approval")).toBe(false);
    hold = null;
    manual = false;
  });

  it("opening a history entry while the shown conversation runs opens it in a new tab", async () => {
    const { useAi } = await import("./aiStore");
    const id = await shownChat({ runId: "rrun", running: true, sessionId: "s-run", items: [{ id: "u1", kind: "user", text: "q", mode: "chat" }] });
    const runningBefore = useAi.getState().chats.find((c) => c.id === id)!;
    await useAi.getState().loadSession("s-other");
    const opened = useAi.getState().chats.find((c) => c.sessionId === "s-other");
    expect(opened && opened.id !== id).toBe(true);
    expect(useAi.getState().activeChatId).toBe(opened!.id);
    expect(useAi.getState().sessionId).toBe("s-other");
    const after = useAi.getState().chats.find((c) => c.id === id)!;
    expect([after.runId, after.running, after.sessionId, after.items]).toEqual([runningBefore.runId, true, "s-run", runningBefore.items]);
    // Its events still reach it.
    handler?.({ type: "text_delta", session_id: "s-run", run_id: "rrun", text: "still mine" } as AgentEvent);
    expect(useAi.getState().chats.find((c) => c.id === id)!.items.some((i) => i.kind === "assistant" && i.text === "still mine")).toBe(true);
  });
});
