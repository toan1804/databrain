import { act, render } from "@testing-library/react";
import { useState } from "react";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { NotebookToolbar, type NotebookToolbarProps } from "./NotebookToolbar";

// The notebook renders on every keystroke in a cell; the toolbar measures
// its fit (reads its widths) after each of its own renders. Count the reads.
let reads = 0;
beforeEach(() => {
  reads = 0;
  for (const prop of ["clientWidth", "scrollWidth"] as const)
    Object.defineProperty(HTMLElement.prototype, prop, {
      configurable: true,
      get(this: HTMLElement) {
        if (!this.classList.contains("h-10")) return 0;
        reads++;
        return 500;
      },
    });
});
afterEach(() => {
  // jsdom defines both on Element: dropping ours brings its own back.
  Reflect.deleteProperty(HTMLElement.prototype, "clientWidth");
  Reflect.deleteProperty(HTMLElement.prototype, "scrollWidth");
});

const noop = () => {};
const PROPS: NotebookToolbarProps = {
  notebookId: "nb-1",
  name: "Orders",
  connections: [],
  connId: null,
  running: false,
  canCreateJob: true,
  saving: "idle",
  onRename: noop,
  onConnection: noop,
  onRunAll: noop,
  onStop: noop,
  onAddCell: noop,
  onCreateJob: noop,
};

describe("notebook toolbar", () => {
  it("isn't measured again when the notebook renders with the same toolbar, only when the toolbar changes", () => {
    let type = () => {};
    let save = () => {};
    // Stands in for the notebook: its own state (a cell's text) changes on each key.
    function Host() {
      const [text, setText] = useState("");
      const [saving, setSaving] = useState<NotebookToolbarProps["saving"]>("idle");
      type = () => setText((t) => `${t}x`);
      save = () => setSaving("saving");
      return (
        <>
          <NotebookToolbar {...PROPS} saving={saving} />
          <pre>{text}</pre>
        </>
      );
    }
    const { getByText } = render(<Host />);
    expect(reads).toBeGreaterThan(0);

    reads = 0;
    for (let i = 0; i < 20; i++) act(() => type());
    expect(getByText("x".repeat(20))).toBeTruthy();
    expect(reads).toBe(0);

    // "Saving…" is new content: measured again.
    act(() => save());
    expect(getByText("Saving…")).toBeTruthy();
    expect(reads).toBeGreaterThan(0);
  });
});
