// App-wide keyboard shortcuts (⌘K, ⌘W, ⌘↵, ⌘1-9, …), on the window.
import { useStore } from "./store";
import { useAi } from "./aiStore";
import { editorBridge } from "./editorBridge";
import { modalOpen } from "./lib/platform";
import { globalRunApplies } from "./lib/shortcuts";

/** The window's keydown: what an app-wide shortcut does. */
export function onGlobalKey(e: KeyboardEvent) {
  const mod = e.metaKey || e.ctrlKey;
  if (!mod) return;
  const st = useStore.getState();
  const key = e.key.toLowerCase();
  // Not behind a dialog (⌘W would close the tab under it, ⌘↵ run a
  // query): the palette only closes again with ⌘K.
  if (modalOpen() || (st.paletteOpen && key !== "k")) return;
  if (key === "l" && !e.shiftKey) {
    e.preventDefault();
    const ai = useAi.getState();
    ai.setOpen(!ai.open, "chat");
  } else if (key === ",") {
    e.preventDefault();
    st.setSettingsOpen(true);
  } else if (key === "k") {
    e.preventDefault();
    st.setPaletteOpen(!st.paletteOpen);
  } else if (key === "o" && !e.shiftKey && !e.altKey) {
    e.preventDefault();
    void st.openSqlFile();
  } else if (key === "p" && !e.shiftKey) {
    // Find a table in the explorer.
    e.preventDefault();
    st.openCatalogSearch();
  } else if (key === "t" && e.shiftKey) {
    e.preventDefault();
    if (!st.reopenClosedTab()) st.toast("No closed tab to reopen", "info");
  } else if (key === "t") {
    e.preventDefault();
    st.newTab();
  } else if (key === "\\" && !e.shiftKey && !e.altKey) {
    e.preventDefault();
    st.toggleSplit();
  } else if (key === "w") {
    e.preventDefault();
    // Asks first when the tab has unsaved edits, as its close button does.
    if (st.activeTabId) st.requestCloseTab(st.activeTabId);
  } else if (key === ".") {
    e.preventDefault();
    if (st.activeTabId) void st.cancelTab(st.activeTabId);
  } else if (key === "enter" && st.activeTabId && globalRunApplies(e)) {
    // Run from outside the editor (e.g. while the grid has focus), not from a text field.
    const v = editorBridge.get(st.activeTabId);
    if (!v) return;
    e.preventDefault();
    const sel = v.state.selection.main;
    void st.runTab(st.activeTabId, e.shiftKey ? "all" : "statement", {
      doc: v.state.doc.toString(),
      selFrom: sel.from,
      selTo: sel.to,
      cursor: sel.head,
    });
  } else if (/^[1-9]$/.test(key) && !e.shiftKey && !e.altKey) {
    const t = st.tabs[Number(key) - 1];
    if (t) {
      e.preventDefault();
      st.setActiveTab(t.id);
    }
  }
}
