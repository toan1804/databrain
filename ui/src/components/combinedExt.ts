// Combined queries in the SQL editor (docs/design/combined-phase3.md §2):
// each part's body is tinted, with a gutter bar, in its connection's colour;
// after `@name` a badge says the environment and read-only; an unknown
// connection is underlined with the run's message; a row above the text
// lists the connections of the combined statement at the cursor. The parts
// come from the backend (`combined_parts`, the run's own reading), asked a
// moment after typing stops; between answers their positions move with the
// edits.
import { RangeSet, StateEffect, StateField, type EditorState, type Extension, type Range } from "@codemirror/state";
import { Decoration, EditorView, GutterMarker, WidgetType, gutter, showPanel, type DecorationSet, type Panel } from "@codemirror/view";
import { useEffect, useRef, type RefObject } from "react";
import { api, isTauri } from "../lib/api";
import type { CombinedPartView } from "../lib/bindings/CombinedPartView";
import type { CombinedStatementView } from "../lib/bindings/CombinedStatementView";
import type { PartConnectionView } from "../lib/bindings/PartConnectionView";
import type { ConnectorKind } from "../lib/types";
import { useStore } from "../store";

export const setCombined = StateEffect.define<CombinedStatementView[]>();

interface Parts {
  stmts: CombinedStatementView[];
  deco: DecorationSet;
  bars: RangeSet<GutterMarker>;
}

class PartBadge extends WidgetType {
  constructor(readonly c: PartConnectionView) {
    super();
  }
  eq(o: PartBadge) {
    return o.c.id === this.c.id && o.c.env === this.c.env && o.c.read_only === this.c.read_only;
  }
  toDOM() {
    const s = document.createElement("span");
    s.className = `cm-part-badge${this.c.env === "prod" ? " cm-part-badge-prod" : ""}`;
    s.textContent = [this.c.env !== "none" ? this.c.env : "", this.c.read_only ? "read-only" : ""].filter(Boolean).join(" · ");
    s.title = `This part runs on ${this.c.name}${this.c.env !== "none" ? ` (${this.c.env})` : ""}${this.c.read_only ? ", a read-only connection" : ""}`;
    return s;
  }
  ignoreEvent() {
    return false;
  }
}

class PartBar extends GutterMarker {
  constructor(readonly color: string) {
    super();
  }
  eq(o: PartBar) {
    return o.color === this.color;
  }
  toDOM() {
    const s = document.createElement("span");
    s.className = "cm-part-bar";
    s.style.background = this.color;
    return s;
  }
}

/** Where `@` of a part is (its connection name follows it). */
function refStart(state: EditorState, p: CombinedPartView): number {
  const at = state.sliceDoc(p.body_start, p.inner_start).indexOf("@");
  return at < 0 ? p.body_start : p.body_start + at;
}

function build(state: EditorState, stmts: CombinedStatementView[]): Parts {
  const len = state.doc.length;
  const deco: Range<Decoration>[] = [];
  const bars: Range<GutterMarker>[] = [];
  const barLines = new Set<number>();
  for (const s of stmts) {
    if (s.loose) continue;
    for (const p of s.parts) {
      if (p.body_end > len || p.body_start >= p.body_end || p.inner_start > p.body_end) continue;
      const color = p.connection ? p.connection.color || "var(--muted)" : "var(--danger)";
      if (p.connection) {
        deco.push(Decoration.mark({ class: "cm-part", attributes: { style: `background-color: color-mix(in srgb, ${color} 9%, transparent)` } }).range(p.body_start, p.body_end));
        if (p.connection.env !== "none" || p.connection.read_only) deco.push(Decoration.widget({ widget: new PartBadge(p.connection), side: 1 }).range(p.inner_start));
      } else {
        const at = refStart(state, p);
        if (at < p.inner_start) {
          deco.push(Decoration.mark({ class: "cm-part-unknown", attributes: { title: p.unknown ?? `No connection named ${p.reference}` } }).range(at, p.inner_start));
        }
      }
      const first = state.doc.lineAt(p.body_start).number;
      const last = state.doc.lineAt(p.body_end).number;
      for (let n = first; n <= last; n++) {
        if (barLines.has(n)) continue;
        barLines.add(n);
        bars.push(new PartBar(color).range(state.doc.line(n).from));
      }
    }
  }
  return { stmts, deco: Decoration.set(deco, true), bars: RangeSet.of(bars, true) };
}

/**
 * `s` with its positions moved through `map` (`assoc` 1: text typed at a
 * position goes before it). A part's end stays before text typed right
 * after its `)` (the query around the parts goes on there).
 */
function mapStatement(s: CombinedStatementView, map: (pos: number, assoc: 1 | -1) => number): CombinedStatementView {
  return {
    ...s,
    start: map(s.start, 1),
    end: map(s.end, 1),
    error: s.error ? { ...s.error, position: map(s.error.position, 1) } : null,
    parts: s.parts.map((p) => {
      const inner_end = map(p.inner_end, 1);
      // Past its SQL's end always (a `)` typed again after one deleted).
      const end = map(p.body_end, -1);
      return { ...p, body_start: map(p.body_start, 1), body_end: end > inner_end ? end : map(p.body_end, 1), inner_start: map(p.inner_start, 1), inner_end };
    }),
  };
}

export const combinedField = StateField.define<Parts>({
  create: () => ({ stmts: [], deco: Decoration.none, bars: RangeSet.empty }),
  update(v, tr) {
    for (const e of tr.effects) if (e.is(setCombined)) return build(tr.state, e.value);
    if (!tr.docChanged || v.stmts.length === 0) return v;
    return build(
      tr.state,
      v.stmts.map((s) => mapStatement(s, (pos, assoc) => tr.changes.mapPos(pos, assoc))),
    );
  },
  provide: (f) => EditorView.decorations.from(f, (v) => v.deco),
});

/** The combined statement at `pos` (not a loose one), and the part whose body holds it. */
export function partAt(state: EditorState, pos: number): { stmt: CombinedStatementView; part: CombinedPartView | null } | null {
  const v = state.field(combinedField, false);
  const stmt = v?.stmts.find((s) => !s.loose && s.start <= pos && pos <= s.end);
  if (!stmt) return null;
  return { stmt, part: stmt.parts.find((p) => p.body_start < pos && pos < p.body_end) ?? null };
}

/** The part's SQL as written (without the spaces around it in its body). */
export function partSqlRange(state: EditorState, p: CombinedPartView): { from: number; to: number } {
  const inner = state.sliceDoc(p.inner_start, p.inner_end);
  const at = inner.indexOf(p.sql);
  return at < 0 ? { from: p.inner_start, to: p.inner_end } : { from: p.inner_start + at, to: p.inner_start + at + p.sql.length };
}

/** One chip per connection of a statement's parts: its parts in order. */
export function connectionChips(stmt: CombinedStatementView): { key: string; label: string; connection: PartConnectionView | null; unknown: string | null; parts: CombinedPartView[] }[] {
  const out = new Map<string, { key: string; label: string; connection: PartConnectionView | null; unknown: string | null; parts: CombinedPartView[] }>();
  for (const p of stmt.parts) {
    const key = p.connection ? p.connection.id : `?${p.reference.toLowerCase()}`;
    const chip = out.get(key) ?? { key, label: p.connection?.name ?? p.reference, connection: p.connection, unknown: p.connection ? null : p.unknown, parts: [] };
    chip.parts.push(p);
    out.set(key, chip);
  }
  return [...out.values()];
}

/**
 * The statement the summary row shows: the one at the cursor, else the last
 * one before it, else the first (the row stays while the text has one, so
 * the editor doesn't jump as the cursor moves).
 */
function summaryStatement(state: EditorState): CombinedStatementView | null {
  const all = (state.field(combinedField, false)?.stmts ?? []).filter((s) => !s.loose && s.parts.length > 0);
  const head = state.selection.main.head;
  return all.find((s) => s.start <= head && head <= s.end) ?? all.filter((s) => s.end < head).at(-1) ?? all[0] ?? null;
}

const summaryPanelFor = (onRunJoin?: (view: EditorView) => void) => (view: EditorView): Panel => {
  const dom = document.createElement("div");
  dom.className = "cm-parts-summary";
  dom.setAttribute("role", "toolbar");
  dom.setAttribute("aria-label", "Connections of this combined query");
  let shown = "";
  const render = (v: EditorView) => {
    const stmt = summaryStatement(v.state);
    const key = stmt ? JSON.stringify([stmt.start, stmt.error?.message, stmt.parts.map((p) => [p.name, p.connection?.id, p.connection?.env, p.connection?.read_only, p.unknown])]) : "";
    if (key === shown) return;
    shown = key;
    dom.replaceChildren();
    if (!stmt) return;
    const lead = document.createElement("span");
    lead.className = "cm-parts-lead";
    lead.textContent = "Parts on";
    dom.appendChild(lead);
    for (const chip of connectionChips(stmt)) {
      const b = document.createElement("button");
      const prod = chip.connection?.env === "prod";
      b.className = `cm-part-chip${prod ? " cm-part-chip-prod" : ""}${chip.connection ? "" : " cm-part-chip-unknown"}`;
      b.type = "button";
      const names = chip.parts.map((p) => p.name).join(", ");
      b.title = chip.connection
        ? `${names}: on ${chip.connection.name}${chip.connection.env !== "none" ? ` (${chip.connection.env})` : ""}${chip.connection.read_only ? ", read-only" : ""}. Click to select ${chip.parts.length > 1 ? "the next of its parts" : "the part"}`
        : (chip.unknown ?? `No connection named ${chip.label}`);
      const dot = document.createElement("span");
      dot.className = "cm-part-chip-dot";
      dot.style.background = chip.connection ? chip.connection.color || "var(--muted)" : "var(--danger)";
      b.appendChild(dot);
      b.appendChild(document.createTextNode(chip.connection ? chip.label : `${chip.label}?`));
      const tags = [chip.connection && chip.connection.env !== "none" ? chip.connection.env : "", chip.connection?.read_only ? "RO" : "", chip.parts.length > 1 ? `×${chip.parts.length}` : ""].filter(Boolean);
      if (tags.length) {
        const t = document.createElement("span");
        t.className = "cm-part-chip-tag";
        t.textContent = tags.join(" · ");
        b.appendChild(t);
      }
      b.onmousedown = (e) => e.preventDefault();
      b.onclick = () => {
        // The next of its parts after the cursor, from the first again
        // (positions as they are now: the text may have changed).
        const head = view.state.selection.main.head;
        const now = summaryStatement(view.state);
        const fresh = now?.parts.filter((p) => chip.parts.some((c) => c.name === p.name)) ?? chip.parts;
        const next = fresh.find((p) => p.inner_start > head) ?? fresh[0];
        if (!next) return;
        const r = partSqlRange(view.state, next);
        view.dispatch({ selection: { anchor: r.from, head: r.to }, scrollIntoView: true });
        view.focus();
      };
      dom.appendChild(b);
    }
    if (stmt.error) {
      const e = document.createElement("span");
      e.className = "cm-parts-error";
      e.textContent = stmt.error.message;
      e.title = stmt.error.message;
      dom.appendChild(e);
    }
    if (onRunJoin && !stmt.error && stmt.parts.every((p) => p.connection)) {
      const run = document.createElement("button");
      run.type = "button";
      run.className = "cm-parts-run";
      run.textContent = "Run the join only";
      run.title = "Run this statement again, reusing the parts this tab already read that nothing DataBrain ran has written to since (the others are read again)";
      run.onmousedown = (e) => e.preventDefault();
      run.onclick = () => {
        // The cursor into the statement shown, so the run finds it.
        const now = summaryStatement(view.state);
        const head = view.state.selection.main.head;
        if (now && !(now.start <= head && head <= now.end)) view.dispatch({ selection: { anchor: now.start } });
        onRunJoin(view);
      };
      dom.appendChild(run);
    }
  };
  render(view);
  return { dom, top: true, update: (u) => render(u.view) };
};

const theme = EditorView.baseTheme({
  ".cm-part-badge": {
    marginLeft: "4px",
    padding: "0 4px",
    borderRadius: "3px",
    fontSize: "9.5px",
    fontWeight: "600",
    textTransform: "uppercase",
    letterSpacing: "0.03em",
    verticalAlign: "1px",
    color: "var(--muted)",
    background: "color-mix(in srgb, var(--muted) 15%, transparent)",
  },
  ".cm-part-badge-prod": { color: "var(--danger)", background: "color-mix(in srgb, var(--danger) 15%, transparent)" },
  ".cm-part-unknown": { textDecoration: "underline wavy var(--danger)", textUnderlineOffset: "3px" },
  ".cm-part-gutter .cm-gutterElement": { padding: "0 1px 0 2px" },
  ".cm-part-bar": { display: "inline-block", width: "3px", height: "100%", minHeight: "1em", borderRadius: "1px", verticalAlign: "top" },
  ".cm-parts-summary": {
    display: "flex",
    alignItems: "center",
    gap: "4px",
    padding: "3px 8px",
    fontSize: "11.5px",
    fontFamily: "var(--font-sans, inherit)",
    borderBottom: "1px solid var(--border)",
    background: "var(--panel)",
    overflowX: "auto",
    whiteSpace: "nowrap",
  },
  ".cm-parts-lead": { color: "var(--muted)", marginRight: "2px" },
  ".cm-part-chip": {
    display: "inline-flex",
    alignItems: "center",
    gap: "5px",
    padding: "1px 7px",
    border: "1px solid var(--border)",
    borderRadius: "999px",
    background: "var(--panel-2)",
    color: "var(--text)",
    cursor: "pointer",
    font: "inherit",
  },
  ".cm-part-chip:hover": { background: "var(--hover)" },
  ".cm-part-chip-prod": { borderColor: "color-mix(in srgb, var(--danger) 55%, transparent)", color: "var(--danger)", background: "color-mix(in srgb, var(--danger) 8%, transparent)" },
  ".cm-part-chip-unknown": { borderColor: "var(--danger)", color: "var(--danger)" },
  ".cm-part-chip-dot": { width: "7px", height: "7px", borderRadius: "999px", flexShrink: "0" },
  ".cm-part-chip-tag": { fontSize: "9.5px", fontWeight: "600", textTransform: "uppercase", opacity: "0.8" },
  ".cm-parts-error": { color: "var(--danger)", marginLeft: "6px", overflow: "hidden", textOverflow: "ellipsis" },
  ".cm-parts-run": {
    marginLeft: "auto",
    padding: "1px 8px",
    border: "1px solid var(--border)",
    borderRadius: "5px",
    background: "transparent",
    color: "var(--accent)",
    cursor: "pointer",
    font: "inherit",
  },
  ".cm-parts-run:hover": { background: "var(--hover)" },
});

/**
 * The parts of combined statements, marked. `gutter`: a bar per line of a
 * part in the gutter; `summary`: the row of the statement's connections,
 * with "Run the join only" when `onRunJoin` is given.
 */
export function combinedParts(o: { gutter: boolean; summary: boolean; onRunJoin?: (view: EditorView) => void }): Extension {
  const summaryPanel = summaryPanelFor(o.onRunJoin);
  return [
    combinedField,
    theme,
    o.gutter ? gutter({ class: "cm-part-gutter", markers: (v) => v.state.field(combinedField).bars, initialSpacer: () => new PartBar("transparent") }) : [],
    o.summary ? showPanel.compute([combinedField], (state) => (summaryStatement(state) ? summaryPanel : null)) : [],
  ];
}

/**
 * Ask the backend for the parts of `sql` a moment after it stops changing
 * (only text with `WITH` and `@`). `onStatements` hears each answer (a
 * notebook cell's label).
 */
export function useCombinedParts(
  view: RefObject<EditorView | null>,
  sql: string,
  kind: ConnectorKind | undefined,
  onStatements?: (stmts: CombinedStatementView[]) => void,
) {
  // A connection renamed, added or deleted changes what a part names.
  const connections = useStore((s) => s.connections);
  const heard = useRef(onStatements);
  heard.current = onStatements;
  useEffect(() => {
    if (!isTauri()) return;
    const t = setTimeout(() => {
      const may = sql.includes("@") && /\bwith\b/i.test(sql);
      const v = view.current;
      // Nothing to ask, nothing marked: still none (a label kept from an
      // earlier text, as a cell turned to text and back, goes).
      if (!may && !v?.state.field(combinedField, false)?.stmts.length) return heard.current?.([]);
      (may ? api.combinedParts(kind ?? "postgres", sql) : Promise.resolve([]))
        .then((stmts) => {
          const v = view.current;
          // Typed meanwhile: the next run of this effect catches up.
          if (!v || v.state.doc.toString() !== sql) return;
          v.dispatch({ effects: setCombined.of(stmts) });
          heard.current?.(stmts);
        })
        .catch(() => heard.current?.([]));
    }, 200);
    return () => clearTimeout(t);
  }, [view, sql, kind, connections]);
}
