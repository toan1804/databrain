import { EditorSelection, EditorState } from "@codemirror/state";
import { EditorView, runScopeHandlers } from "@codemirror/view";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { api } from "../lib/api";
import { useAi } from "../aiStore";
import { useStore } from "../store";
import { ghostCompletion, ghostOf, setGhost } from "./ghostExt";

// jsdom has no layout.
Range.prototype.getClientRects = () => Object.assign([], { item: () => null }) as unknown as DOMRectList;
Range.prototype.getBoundingClientRect = () => new DOMRect();

const conn = (ai_enabled: boolean) => ({ id: "pg", name: "Sales", connected: true, env: "none", config: { kind: "postgres", auth: { method: "password" }, options: {} }, ai_policy: { ai_enabled } });

/** Answers of ai_ghost, in the order asked; each waits until `answer(i, text)`. */
let asked: { id: string; prefix: string; connection_id: string; resolve: (s: string) => void }[] = [];
const views: EditorView[] = [];

beforeEach(() => {
  vi.useFakeTimers();
  asked = [];
  (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
  vi.spyOn(api, "aiGhost").mockImplementation((id, r) => new Promise((resolve) => asked.push({ id, prefix: r.prefix, connection_id: r.connection_id, resolve })));
  vi.spyOn(api, "aiCancel").mockResolvedValue(undefined as never);
  useStore.setState({ connections: [conn(true)] as never, inlineAiCompletion: true, inlineAiProvider: null });
  useAi.setState({ providers: [], providerId: "prov", model: null });
});
afterEach(() => {
  views.splice(0).forEach((v) => v.destroy());
  delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
  vi.restoreAllMocks();
  vi.useRealTimers();
});

function editor(doc: string) {
  const v = new EditorView({ parent: document.body, state: EditorState.create({ doc, selection: { anchor: doc.length }, extensions: ghostCompletion(() => "pg") }) });
  views.push(v);
  return v;
}
/** Typed at the cursor, as the keyboard does. */
function type(v: EditorView, text: string) {
  const at = v.state.selection.main.head;
  v.dispatch({ changes: { from: at, insert: text }, selection: { anchor: at + text.length }, userEvent: "input.type" });
}
/** The pause after typing, and the request it sends. */
const pause = () => vi.advanceTimersByTimeAsync(700);
const answer = async (i: number, text: string) => {
  asked[i].resolve(text);
  await vi.advanceTimersByTimeAsync(0);
};
const key = (v: EditorView, init: KeyboardEventInit) => runScopeHandlers(v, new KeyboardEvent("keydown", init), "editor");

describe("ghost text", () => {
  it("asks after a pause in typing and shows the answer at the cursor", async () => {
    const v = editor("select id ");
    type(v, "f");
    await pause();
    expect(asked.map((a) => [a.connection_id, a.prefix])).toEqual([["pg", "select id f"]]);
    await answer(0, "rom orders");
    expect(ghostOf(v.state)).toEqual({ pos: 11, text: "rom orders" });
  });

  it("drops an answer that arrives after more typing", async () => {
    const v = editor("select id ");
    type(v, "f");
    await pause();
    type(v, "r");
    // Typing cancels the request on its way.
    expect(api.aiCancel).toHaveBeenCalledWith(asked[0].id);
    await answer(0, "rom orders");
    expect(ghostOf(v.state)).toBeNull();
  });

  it("drops an answer that arrives after the cursor moved", async () => {
    const v = editor("select id ");
    type(v, "f");
    await pause();
    v.dispatch({ selection: EditorSelection.cursor(3) });
    await answer(0, "rom orders");
    expect(ghostOf(v.state)).toBeNull();
    // Moving doesn't ask again.
    await pause();
    expect(asked).toHaveLength(1);
  });

  it("asks nothing when the connection doesn't allow the AI", async () => {
    useStore.setState({ connections: [conn(false)] as never });
    const v = editor("select id ");
    type(v, "f");
    await pause();
    expect(key(v, { key: "\\", altKey: true })).toBe(true);
    await vi.advanceTimersByTimeAsync(0);
    expect(api.aiGhost).not.toHaveBeenCalled();
  });

  it("Tab accepts the suggestion, Mod-ArrowRight one word of it, Escape clears it", () => {
    const v = editor("select ");
    v.dispatch({ effects: setGhost.of({ pos: 7, text: "id, name from orders" }) });
    expect(key(v, { key: "ArrowRight", ctrlKey: true })).toBe(true);
    expect(v.state.doc.toString()).toBe("select id,");
    expect(ghostOf(v.state)).toEqual({ pos: 10, text: " name from orders" });
    expect(key(v, { key: "Tab" })).toBe(true);
    expect(v.state.doc.toString()).toBe("select id, name from orders");
    expect(ghostOf(v.state)).toBeNull();

    v.dispatch({ effects: setGhost.of({ pos: v.state.doc.length, text: " where id = 1" }) });
    expect(key(v, { key: "Escape" })).toBe(true);
    expect(ghostOf(v.state)).toBeNull();
    expect(v.state.doc.toString()).toBe("select id, name from orders");
    // Without a suggestion the keys are left to the editor.
    expect(key(v, { key: "Tab" })).toBe(false);
    expect(key(v, { key: "Escape" })).toBe(false);
  });

  it("Alt-\\ asks right away, also where it wouldn't ask by itself", async () => {
    // After `;` (a statement's end) a pause asks nothing.
    const v = editor("select 1");
    type(v, ";");
    await pause();
    expect(asked).toHaveLength(0);
    expect(key(v, { key: "\\", altKey: true })).toBe(true);
    await vi.advanceTimersByTimeAsync(0);
    expect(asked.map((a) => a.prefix)).toEqual(["select 1;"]);
    await answer(0, "\nselect 2");
    expect(ghostOf(v.state)?.text).toBe("\nselect 2");
  });

  it("says when an asked-for suggestion comes back empty, and stays quiet when it wasn't asked for", async () => {
    useStore.setState({ toasts: [] });
    const v = editor("select id ");
    type(v, "f");
    await pause();
    await answer(0, "");
    expect(ghostOf(v.state)).toBeNull();
    expect(useStore.getState().toasts).toHaveLength(0);
    key(v, { key: "\\", altKey: true });
    await vi.advanceTimersByTimeAsync(0);
    await answer(1, "");
    expect(useStore.getState().toasts.map((t) => t.message)).toEqual(["Inline completion: the model has nothing to add here"]);
  });

  it("shows why there is no suggestion when the backend says so (reasoning took every token)", async () => {
    useStore.setState({ toasts: [] });
    vi.spyOn(api, "aiGhost").mockRejectedValue({ kind: "provider", message: "o4-mini spent its 2048 output tokens before writing any SQL. Choose a faster model without reasoning for inline completion (Settings → Editor)." });
    const v = editor("select id ");
    type(v, "f");
    await pause();
    await vi.advanceTimersByTimeAsync(0);
    expect(useStore.getState().toasts.map((t) => t.message)).toEqual([
      "Inline completion: o4-mini spent its 2048 output tokens before writing any SQL. Choose a faster model without reasoning for inline completion (Settings → Editor).",
    ]);
  });
});
