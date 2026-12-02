import { render } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { OutputInfo, ResultInfo } from "../../lib/types";
import { ResultToolbar } from "./ResultToolbar";

// jsdom has no layout: the toolbar is `box` wide, its content 900 px with
// labels and 400 without.
let box = 0;
const FULL = 900;
const ICONS = 400;
const isBar = (el: HTMLElement) => el.classList.contains("group") && el.classList.contains("h-10");

beforeEach(() => {
  Object.defineProperty(HTMLElement.prototype, "clientWidth", {
    configurable: true,
    get(this: HTMLElement) {
      return isBar(this) ? box : 0;
    },
  });
  Object.defineProperty(HTMLElement.prototype, "scrollWidth", {
    configurable: true,
    get(this: HTMLElement) {
      if (!isBar(this)) return 0;
      return this.dataset.compact === undefined ? FULL : ICONS;
    },
  });
});
afterEach(() => {
  Reflect.deleteProperty(HTMLElement.prototype, "clientWidth");
  Reflect.deleteProperty(HTMLElement.prototype, "scrollWidth");
});

const info = { id: "r1", columns: [], total_rows: 3, complete: true, truncated: false, bytes: 10, on_disk: false, disk_bytes: 0 } as ResultInfo;
const output = {
  handle: "r1",
  name: null,
  tab_id: "t1",
  statement_index: 0,
  result_id: "r1",
  connection_id: "c1",
  connection_name: "pg",
  kind: "postgres",
  sql: "select 1",
  rows: 3,
  columns: [],
  state: "live",
  kept: false,
  pinned: false,
} as unknown as OutputInfo;

function toolbar(withOutput: boolean) {
  return render(
    <ResultToolbar
      stmt={{ durationMs: 5, output: withOutput ? output : undefined }}
      info={info}
      tabId="t1"
      connId="c1"
      mode="grid"
      setMode={vi.fn()}
      quick=""
      setQuick={vi.fn()}
      sourceKey={null}
      keptQuick={undefined}
      view={{ filters: [], sort: [] }}
      setView={vi.fn()}
      openFind={vi.fn()}
      valueOpen={false}
      setValueOpen={vi.fn()}
      send={vi.fn()}
      target={null}
      checkingEdit={false}
      startEditing={vi.fn()}
      stopEditing={vi.fn()}
      setLoadOpen={vi.fn()}
      setExportOpen={vi.fn()}
    />,
  );
}

const LABELS = ["Keep", "Views", "Ask AI", "Edit", "Load into…", "Compare with…", "Export"];

describe("ResultToolbar labels", () => {
  it("every button label hides with the toolbar's compact state", () => {
    box = 2000;
    const { container, getByText } = toolbar(true);
    const bar = container.firstElementChild as HTMLElement;
    expect(bar.classList.contains("group")).toBe(true);
    for (const label of LABELS) expect(getByText(label).className).toContain("group-data-compact:hidden");
  });

  it("shows the labels when they fit", () => {
    box = FULL;
    const { container } = toolbar(true);
    expect((container.firstElementChild as HTMLElement).dataset.compact).toBeUndefined();
  });

  it("drops them when they don't fit, even wider than the old 768 px breakpoint (no AI panel open)", () => {
    box = 800;
    const { container, getByLabelText } = toolbar(true);
    const bar = container.firstElementChild as HTMLElement;
    expect(bar.dataset.compact).toBe("");
    // The buttons stay, named for screen readers and tooltips.
    expect(getByLabelText("Export")).toBeTruthy();
    expect(getByLabelText("Compare with…")).toBeTruthy();
  });

  it("scrolls when even the icons don't fit, so Export can still be reached", () => {
    box = ICONS - 50;
    const { container } = toolbar(false);
    const bar = container.firstElementChild as HTMLElement;
    expect(bar.dataset.compact).toBe("");
    expect(bar.className).toContain("overflow-x-auto");
  });
});
