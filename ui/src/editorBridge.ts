import type { EditorView } from "@codemirror/view";
import type { EditProposal } from "./lib/types";

/**
 * Live CodeMirror views by key: SQL tab id, or `nb:{notebook}:{cell}` for
 * notebook cells. Used by sidebar inserts, palette actions and the AI agent.
 */
const views = new Map<string, EditorView>();
let lastFocused: string | null = null;

export const editorBridge = {
  register(key: string, view: EditorView) {
    views.set(key, view);
  },
  unregister(key: string, view: EditorView) {
    if (views.get(key) === view) views.delete(key);
  },
  get(key: string | null | undefined): EditorView | undefined {
    return key ? views.get(key) : undefined;
  },
  setFocused(key: string) {
    lastFocused = key;
  },
  /** Most recently focused editor key that still exists. */
  focused(): string | null {
    return lastFocused && views.has(lastFocused) ? lastFocused : null;
  },
  insert(key: string | null | undefined, text: string) {
    const v = this.get(key);
    if (!v) return;
    const { from, to } = v.state.selection.main;
    v.dispatch({
      changes: { from, to, insert: text },
      selection: { anchor: from + text.length },
      scrollIntoView: true,
    });
    v.focus();
  },
  focus(key: string | null | undefined) {
    this.get(key)?.focus();
  },
  /** Select `from..to` and scroll it into view. */
  select(key: string | null | undefined, from: number, to: number) {
    const v = this.get(key);
    if (!v) return;
    const len = v.state.doc.length;
    v.dispatch({ selection: { anchor: Math.min(from, len), head: Math.min(to, len) }, scrollIntoView: true });
  },
  /** Editor snapshot for the AI (`get_editor`); `range` is where the selection is. */
  snapshot(key: string | null | undefined): { sql: string; selection: string | null; range: { from: number; to: number } | null } | null {
    const v = this.get(key);
    if (!v) return null;
    const { from, to } = v.state.selection.main;
    return { sql: v.state.doc.toString(), selection: to > from ? v.state.sliceDoc(from, to) : null, range: to > from ? { from, to } : null };
  },
  /**
   * Apply an accepted AI proposal. Returns false if the editor is gone, or
   * the text it was made for is no longer there. `at`: the editor when it
   * was made, its selection (`null`: none) and its whole text. A
   * `replace_selection` edit replaces that selection even if the cursor has
   * moved since; one that replaces the whole text (`replace_all`, or no
   * selection then) only when the text is still the same: it would
   * otherwise throw away what was typed since, unseen.
   */
  apply(key: string | null | undefined, p: EditProposal, at?: { selection: string | null; doc: string }): boolean {
    const v = this.get(key);
    if (!v) return false;
    let { from, to } = v.state.selection.main;
    const len = v.state.doc.length;
    const whole = p.mode === "replace_all" || (p.mode === "replace_selection" && !!at && at.selection === null);
    if (at && whole && v.state.doc.toString() !== at.doc) return false;
    const target = at?.selection;
    if (p.mode === "replace_selection" && at && at.selection === null) {
      from = 0;
      to = len;
    } else if (p.mode === "replace_selection" && target && v.state.sliceDoc(from, to) !== target) {
      const doc = v.state.doc.toString();
      // The occurrence nearest to the cursor.
      let best = -1;
      for (let i = doc.indexOf(target); i >= 0; i = doc.indexOf(target, i + 1)) {
        if (best < 0 || Math.abs(i - from) < Math.abs(best - from)) best = i;
      }
      if (best >= 0) {
        from = best;
        to = best + target.length;
      } else {
        // The text the proposal was made for is no longer in the editor
        // (it was edited since): nothing says where the proposal belongs,
        // and replacing whatever is selected now, or the whole script,
        // would lose text the proposal never saw.
        return false;
      }
    }
    const change =
      p.mode === "replace_all"
        ? { from: 0, to: len, insert: p.sql }
        : p.mode === "insert_at_cursor"
          ? { from: to, to, insert: p.sql }
          : to > from
            ? { from, to, insert: p.sql }
            : { from: 0, to: len, insert: p.sql };
    v.dispatch({
      changes: change,
      selection: { anchor: change.from, head: change.from + p.sql.length },
      scrollIntoView: true,
    });
    v.focus();
    return true;
  },
};
