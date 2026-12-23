import { create } from "zustand";
import { createAppSlice } from "./appSlice";
import { createConnectionsSlice } from "./connectionsSlice";
import { createExplorerSlice } from "./explorerSlice";
import { createLibrarySlice } from "./librarySlice";
import { createParamsSlice } from "./paramsSlice";
import { createRunsSlice } from "./runsSlice";
import { createTabsSlice } from "./tabsSlice";
import { createUiSlice } from "./uiSlice";
import type { State } from "./types";
import { followSplit } from "./split";
import { persistSplit } from "./helpers";

export * from "./types";
export { RESTORED_NOTICE, applyTheme, baseName, chosenSchemaIds, nextSignIn, parseSchemaFilter, restoredRun, shownStatement } from "./helpers";
export { _earlyEventCount, gridChanges } from "./runsSlice";

export const useStore = create<State>()((...a) => ({
  ...createAppSlice(...a),
  ...createUiSlice(...a),
  ...createTabsSlice(...a),
  ...createRunsSlice(...a),
  ...createConnectionsSlice(...a),
  ...createExplorerSlice(...a),
  ...createLibrarySlice(...a),
  ...createParamsSlice(...a),
}));

// The split follows the tabs: opened, closed and focused tabs, whatever
// changed them (`followSplit`). Its own correction isn't followed again.
let fitting = false;
useStore.subscribe((s, p) => {
  if (fitting || (s.tabs === p.tabs && s.activeTabId === p.activeTabId && s.split === p.split)) return;
  const f = followSplit(p, s);
  if (f.split !== s.split || f.activeTabId !== s.activeTabId) {
    fitting = true;
    try {
      useStore.setState(f);
    } finally {
      fitting = false;
    }
  }
  const split = useStore.getState().split;
  if (split !== p.split) persistSplit(split);
});
