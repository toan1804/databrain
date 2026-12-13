/** Clamp a dragged height (px) to the allowed range. */
export function clampHeight(h: number, min: number, max: number): number {
  return Math.round(Math.min(max, Math.max(min, h)));
}

export const EDITOR_MIN = 38;
export const EDITOR_MAX = 1600;
export const OUTPUT_MIN = 120;
export const OUTPUT_MAX = 2000;
export const OUTPUT_DEFAULT = 300;

export const SIDEBAR_MIN = 200;
export const AI_PANEL_MIN = 300;
/** The editor's least width beside the sidebar and the AI panel. */
export const MAIN_MIN = 360;

/**
 * The sidebar and AI panel widths shown in a window `windowWidth` px wide.
 * The saved widths, narrowed (the AI panel first, then the sidebar, neither
 * under its minimum) until the editor has `MAIN_MIN`. The saved widths
 * themselves stay, so a wider window shows them again.
 */
export function fitSidePanes(windowWidth: number, sidebar: number, ai: number, aiOpen: boolean): { sidebar: number; ai: number } {
  let over = sidebar + (aiOpen ? ai : 0) + MAIN_MIN - windowWidth;
  let shownAi = ai;
  if (aiOpen && over > 0) {
    shownAi = Math.max(Math.min(ai, AI_PANEL_MIN), ai - over);
    over -= ai - shownAi;
  }
  const shownSidebar = over > 0 ? Math.max(Math.min(sidebar, SIDEBAR_MIN), sidebar - over) : sidebar;
  return { sidebar: Math.round(shownSidebar), ai: Math.round(shownAi) };
}
