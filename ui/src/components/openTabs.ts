// Opening the tabs that are loaded on first use (lineage, schema compare,
// ER diagram): kept apart from their components so that menus and editors
// can open them without loading the components up front.
import { traitsOf } from "../lib/sourceTraits";
import type { CompareSpec, ConnectionView, DbObject } from "../lib/types";
import type { CombinedPartView } from "../lib/bindings/CombinedPartView";
import { useStore, type CompareRef, type DiffRef, type Tab } from "../store";
import { editorBridge } from "../editorBridge";

/**
 * Open (or refresh) the lineage tab of an editor: its selection, else the
 * whole script. `editorKey` is a query tab id or a notebook cell key.
 */
export function openLineage(editorKey: string, connectionId?: string | null) {
  const st = useStore.getState();
  const view = editorBridge.get(editorKey);
  const srcTab = st.tabs.find((t) => t.id === editorKey);
  const nbTab = editorKey.startsWith("nb:") ? st.tabs.find((t) => t.notebook_id && editorKey.startsWith(`nb:${t.notebook_id}:`)) : undefined;
  const doc = view?.state.doc.toString() ?? srcTab?.sql ?? "";
  const sel = view?.state.selection.main;
  const whole = !sel || sel.empty;
  const sql = whole ? doc : doc.slice(sel.from, sel.to);
  if (!sql.trim()) return st.toast("Nothing to trace: write a query first", "info");
  const conn = connectionId !== undefined ? connectionId : (srcTab?.connection_id ?? nbTab?.connection_id ?? null);
  const kind = st.connections.find((c) => c.id === conn)?.config.kind;
  if (kind && traitsOf(kind).language !== "sql") return st.toast(`Lineage traces SQL; ${traitsOf(kind).name} queries aren't supported`, "info");
  const lineage = { source: editorKey, base: whole ? 0 : sel.from, whole };
  const existing = st.tabs.find((t) => t.lineage?.source === editorKey && !t.lineage.column && !t.lineage.part);
  if (existing) {
    st.updateTab(existing.id, { sql, lineage, connection_id: conn });
    return st.setActiveTab(existing.id);
  }
  const title = `Lineage · ${(srcTab ?? nbTab)?.title ?? "SQL"}`;
  st.newTab({ title, sql, connection_id: conn, lineage });
}

/**
 * Trace one part of a combined query (in the lineage tab `from`) on its own
 * connection, in a tab of its own: a combined statement isn't traced as a
 * whole yet.
 */
export function openPartLineage(from: Tab, part: CombinedPartView) {
  const st = useStore.getState();
  const ref = from.lineage;
  if (!ref || !part.connection) return;
  if (traitsOf(part.connection.kind).language !== "sql") return st.toast(`Lineage traces SQL; ${traitsOf(part.connection.kind).name} queries aren't supported`, "info");
  // Where the part's SQL is in the source editor (Show in SQL goes there).
  const at = from.sql.slice(part.inner_start, part.inner_end).indexOf(part.sql);
  const lineage = { source: ref.source, base: ref.base + part.inner_start + Math.max(0, at), whole: false, part: part.name };
  const same = st.tabs.find((t) => t.lineage?.source === ref.source && t.lineage.part === part.name && !t.lineage.column);
  if (same) {
    st.updateTab(same.id, { sql: part.sql, lineage, connection_id: part.connection.id });
    return st.setActiveTab(same.id);
  }
  st.newTab({ title: `Lineage · ${part.name} (${part.connection.name})`, sql: part.sql, connection_id: part.connection.id, lineage });
}

type Side = NonNullable<CompareRef["source"]>;

/** Open a schema compare tab (`source` filled in when started from a schema). */
export function openCompare(source?: Side) {
  const st = useStore.getState();
  st.newTab({ title: "Compare schemas", sql: "", compare: { source: source ?? null, target: null }, connection_id: source?.connection_id ?? null });
}

/** Open a tab comparing the data of two outputs. */
export function openOutputCompare(spec: CompareSpec, title: string, sources?: DiffRef["sources"]) {
  useStore.getState().newTab({ title, sql: "", connection_id: null, diff: { spec, sources } });
}

/** Open (or show the open) ER diagram of a schema; `focus`: a table of it to trace. */
export function openErDiagram(connectionId: string, schema: string, label: string, focus?: string) {
  const st = useStore.getState();
  const open = st.tabs.find((t) => t.er && t.connection_id === connectionId && t.er.schema === schema);
  if (open) {
    if (focus && open.er) st.updateTab(open.id, { er: { ...open.er, focus, focus_at: Date.now() } });
    return st.setActiveTab(open.id);
  }
  st.newTab({ title: `ER · ${label}`, sql: "", connection_id: connectionId, er: { schema, label, focus: focus ?? null, focus_at: focus ? Date.now() : null } });
}

/** Open the table explorer of `obj` (or show its tab if it is open). */
export function openTable(conn: ConnectionView, obj: Pick<DbObject, "schema" | "name" | "kind">) {
  const st = useStore.getState();
  const open = st.tabs.find((t) => t.table && t.connection_id === conn.id && t.table.schema === obj.schema && t.table.name === obj.name);
  if (open) return st.setActiveTab(open.id);
  st.newTab({ title: obj.name, sql: "", connection_id: conn.id, table: { schema: obj.schema, name: obj.name, kind: obj.kind } });
}
