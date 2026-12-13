import { render, screen } from "@testing-library/react";
import type { EditorView } from "@codemirror/view";
import { beforeEach, describe, expect, it } from "vitest";
import { globalRunApplies } from "./shortcuts";
import { onGlobalKey } from "../globalShortcuts";
import { useStore } from "../store";
import { editorBridge } from "../editorBridge";
import { ConfirmDialog } from "../components/ui";
import { SettingsDialog } from "../components/SettingsDialog";

/** The guard as the global keydown listener sees a ⌘↵ press on `el`. */
function pressOn(el: Element, handled = false): boolean {
  let applies: boolean | null = null;
  const listener = (e: KeyboardEvent) => {
    applies = globalRunApplies(e);
  };
  window.addEventListener("keydown", listener);
  const ev = new KeyboardEvent("keydown", { key: "Enter", metaKey: true, bubbles: true, cancelable: true });
  if (handled) el.addEventListener("keydown", (e) => e.preventDefault(), { once: true });
  el.dispatchEvent(ev);
  window.removeEventListener("keydown", listener);
  return applies!;
}

describe("global ⌘↵", () => {
  it("runs the tab from the grid or the page, not from text fields", () => {
    const { getByTestId } = render(
      <div>
        <div data-testid="grid" tabIndex={0} />
        <input data-testid="input" />
        <textarea data-testid="textarea" />
        <select data-testid="select" />
        <div data-testid="rich" contentEditable suppressContentEditableWarning />
        <div className="cm-editor">
          <div data-testid="editor" className="cm-content" contentEditable suppressContentEditableWarning />
        </div>
        <input data-testid="param" data-run-shortcut />
      </div>,
    );
    expect(pressOn(getByTestId("grid"))).toBe(true);
    expect(pressOn(document.body)).toBe(true);
    for (const id of ["input", "textarea", "select", "rich", "editor"]) expect(pressOn(getByTestId(id)), id).toBe(false);
    // The tab's parameter bar opts in.
    expect(pressOn(getByTestId("param"))).toBe(true);
  });

  it("leaves a key a component already handled", () => {
    const { getByTestId } = render(<div data-testid="cell" tabIndex={0} />);
    expect(pressOn(getByTestId("cell"), true)).toBe(false);
  });
});

describe("app-wide shortcuts behind a dialog", () => {
  // A ⌘ press on the page (the grid has focus), as the window's listener gets it.
  const press = (key: string) => window.dispatchEvent(new KeyboardEvent("keydown", { key, metaKey: true, bubbles: true, cancelable: true }));
  let closed: string[];
  let runs: string[];
  beforeEach(() => {
    closed = [];
    runs = [];
    useStore.setState({
      tabs: [{ id: "t1", title: "Query 1", sql: "select 1", connection_id: "c1" }],
      activeTabId: "t1",
      confirm: null,
      settingsOpen: false,
      paletteOpen: false,
      requestCloseTab: (id: string) => void closed.push(id),
      runTab: (async (id: string) => void runs.push(id)) as never,
    });
    const view = { state: { doc: { toString: () => "select 1" }, selection: { main: { from: 0, to: 0, head: 0 } } } } as unknown as EditorView;
    editorBridge.register("t1", view);
    window.addEventListener("keydown", onGlobalKey);
    return () => {
      window.removeEventListener("keydown", onGlobalKey);
      editorBridge.unregister("t1", view);
    };
  });

  it("act on the page with no dialog open", () => {
    press("Enter");
    press("w");
    expect(runs).toEqual(["t1"]);
    expect(closed).toEqual(["t1"]);
  });

  it("do nothing behind a confirmation", () => {
    useStore.getState().askConfirm({ title: "Delete it?", reasons: [], confirmLabel: "Delete", onConfirm: () => {} });
    render(<ConfirmDialog />);
    expect(screen.getByRole("dialog")).toBeInTheDocument();
    press("Enter");
    press("w");
    expect(runs).toEqual([]);
    expect(closed).toEqual([]);
  });

  it("do nothing behind Settings", () => {
    useStore.setState({ settingsOpen: true });
    render(<SettingsDialog />);
    expect(screen.getByRole("dialog")).toBeInTheDocument();
    press("Enter");
    press("w");
    expect(runs).toEqual([]);
    expect(closed).toEqual([]);
  });

  it("with the command palette open, only ⌘K acts (it closes the palette)", () => {
    useStore.setState({ paletteOpen: true });
    press("Enter");
    press("w");
    press("t");
    expect(runs).toEqual([]);
    expect(closed).toEqual([]);
    expect(useStore.getState().tabs).toHaveLength(1);
    press("k");
    expect(useStore.getState().paletteOpen).toBe(false);
  });
});
