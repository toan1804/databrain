import { describe, expect, it } from "vitest";
import { AI_PANEL_MIN, EDITOR_MIN, MAIN_MIN, OUTPUT_MAX, SIDEBAR_MIN, clampHeight, fitSidePanes } from "./resize";

describe("cell resize", () => {
  it("clamps to the allowed range", () => {
    expect(clampHeight(10, EDITOR_MIN, 500)).toBe(EDITOR_MIN);
    expect(clampHeight(99999, 120, OUTPUT_MAX)).toBe(OUTPUT_MAX);
    expect(clampHeight(250.6, 120, 2000)).toBe(251);
  });
});

describe("side panes in the window", () => {
  it("shows the saved widths when they fit", () => {
    expect(fitSidePanes(1600, 300, 400, true)).toEqual({ sidebar: 300, ai: 400 });
    expect(fitSidePanes(300 + 400 + MAIN_MIN, 300, 400, true)).toEqual({ sidebar: 300, ai: 400 });
  });

  it("narrows the AI panel first so the editor keeps its room", () => {
    // Saved 1000 px wide, window 1200: 1200 - 300 - 360 = 540 left for the panel.
    expect(fitSidePanes(1200, 300, 1000, true)).toEqual({ sidebar: 300, ai: 540 });
  });

  it("then the sidebar, neither under its minimum", () => {
    expect(fitSidePanes(1000, 500, 1000, true)).toEqual({ sidebar: 1000 - AI_PANEL_MIN - MAIN_MIN, ai: AI_PANEL_MIN });
    // Too small for all three: both at their minimums, the editor gets the rest.
    expect(fitSidePanes(700, 500, 1000, true)).toEqual({ sidebar: SIDEBAR_MIN, ai: AI_PANEL_MIN });
  });

  it("leaves the AI panel's width alone while it is closed", () => {
    expect(fitSidePanes(900, 300, 1000, false)).toEqual({ sidebar: 300, ai: 1000 });
    expect(fitSidePanes(500, 300, 1000, false)).toEqual({ sidebar: SIDEBAR_MIN, ai: 1000 });
  });

  it("doesn't widen a pane saved narrower than its minimum", () => {
    expect(fitSidePanes(600, 150, 250, true)).toEqual({ sidebar: 150, ai: 250 });
  });
});
