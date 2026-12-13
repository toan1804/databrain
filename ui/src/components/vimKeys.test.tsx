import { EditorState } from "@codemirror/state";
import { EditorView, keymap } from "@codemirror/view";
import { getCM } from "@replit/codemirror-vim";
import { fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { api } from "../lib/api";
import { useStore } from "../store";
import { EditorSettings } from "./EditorSettings";
import { loadVim, vimKeys } from "./sqlEditorSetup";

// jsdom has no layout.
Range.prototype.getClientRects = () => Object.assign([], { item: () => null }) as unknown as DOMRectList;
Range.prototype.getBoundingClientRect = () => new DOMRect();

const views: EditorView[] = [];
afterEach(() => {
  views.splice(0).forEach((v) => v.destroy());
  useStore.setState({ vimKeys: false });
});

/** An editor with Vim keys and a run key, as the SQL editors have. */
function editor(doc: string, onRun: () => void = () => {}) {
  const v = new EditorView({
    parent: document.body,
    state: EditorState.create({
      doc,
      extensions: [
        vimKeys(),
        keymap.of([
          {
            key: "Mod-Enter",
            run: () => {
              onRun();
              return true;
            },
          },
        ]),
      ],
    }),
  });
  views.push(v);
  return v;
}
const press = (v: EditorView, key: string, init: KeyboardEventInit = {}) =>
  v.contentDOM.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true, ...init }));
/** Vim's module has loaded and been applied. */
const loaded = async () => {
  await loadVim();
  await new Promise((r) => setTimeout(r, 0));
};

describe("Vim keys", () => {
  it("are off by default: keys type as usual", async () => {
    const v = editor("select 1");
    await loaded();
    expect(getCM(v)).toBeNull();
  });

  it("follow the setting in an open editor, both ways", async () => {
    const v = editor("select 1");
    useStore.setState({ vimKeys: true });
    await loaded();
    expect(getCM(v)?.state.vim?.insertMode).toBe(false);
    useStore.setState({ vimKeys: false });
    expect(getCM(v)).toBeNull();
  });

  it("start in an editor opened while on, in normal mode", async () => {
    useStore.setState({ vimKeys: true });
    const v = editor("select 1");
    await loaded();
    const cm = getCM(v);
    expect(cm?.state.vim?.insertMode).toBe(false);
    // `x` deletes the character under the cursor in normal mode.
    press(v, "x");
    expect(v.state.doc.toString()).toBe("elect 1");
    // `i` enters insert mode, Esc leaves it.
    press(v, "i");
    expect(cm?.state.vim?.insertMode).toBe(true);
    press(v, "Escape");
    expect(cm?.state.vim?.insertMode).toBe(false);
  });

  it("leave the run key to the editor in normal mode", async () => {
    let runs = 0;
    useStore.setState({ vimKeys: true });
    const v = editor("select 1", () => runs++);
    await loaded();
    // jsdom is not a Mac: Mod is Ctrl.
    press(v, "Enter", { ctrlKey: true });
    expect(runs).toBe(1);
    expect(v.state.doc.toString()).toBe("select 1");
  });
});

describe("Settings → Editor → Vim keys", () => {
  it("turns them on and off, and saves the choice", async () => {
    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
    const saved = vi.spyOn(api, "setSetting").mockResolvedValue(undefined as never);
    try {
      render(<EditorSettings />);
      const box = screen.getByRole("checkbox", { name: "Vim keys" }) as HTMLInputElement;
      expect(box.checked).toBe(false);
      fireEvent.click(box);
      expect(useStore.getState().vimKeys).toBe(true);
      fireEvent.click(box);
      expect(useStore.getState().vimKeys).toBe(false);
      expect(saved.mock.calls.filter(([k]) => k === "vim_keys")).toEqual([
        ["vim_keys", true],
        ["vim_keys", false],
      ]);
    } finally {
      delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
      vi.restoreAllMocks();
    }
  });
});
