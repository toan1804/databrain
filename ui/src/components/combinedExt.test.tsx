import { EditorState } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { afterEach, describe, expect, it } from "vitest";
import type { CombinedStatementView } from "../lib/bindings/CombinedStatementView";
import { combinedField, combinedParts, connectionChips, partAt, partSqlRange, setCombined } from "./combinedExt";

// jsdom has no layout.
Range.prototype.getClientRects = () => Object.assign([], { item: () => null }) as unknown as DOMRectList;
Range.prototype.getBoundingClientRect = () => new DOMRect();

const doc = "select 0;\nwith o as (@\"Sales PG\" select id from orders),\n  c as (@crm select id from customers),\n  x as (@nope select 1)\nselect * from o, c, x";
const at = (s: string) => doc.indexOf(s);
function part(name: string, body: string, conn: { id: string; name: string; env?: "none" | "prod"; read_only?: boolean } | null) {
  const b = at(body);
  const ref = body.slice(1, body.indexOf(" s"));
  return {
    name,
    reference: ref.slice(1).replaceAll('"', ""),
    body_start: b,
    body_end: b + body.length,
    inner_start: b + 1 + ref.length,
    inner_end: b + body.length - 1,
    sql: body.slice(1 + ref.length, -1).trim(),
    connection: conn ? { kind: "postgres" as const, env: conn.env ?? "none", read_only: conn.read_only ?? false, color: "#ff0000", ...conn } : null,
    unknown: conn ? null : 'no connection named "nope"',
  };
}
const stmt: CombinedStatementView = {
  start: at("with o"),
  end: doc.length,
  parts: [
    part("o", '(@"Sales PG" select id from orders)', { id: "pg", name: "Sales PG", env: "prod" }),
    part("c", "(@crm select id from customers)", { id: "crm", name: "crm", read_only: true }),
    part("x", "(@nope select 1)", null),
  ],
  error: null,
  loose: false,
};

const views: EditorView[] = [];
afterEach(() => {
  views.splice(0).forEach((v) => v.destroy());
  document.body.innerHTML = "";
});
function editor(cursor = 0, onRunJoin?: (v: EditorView) => void, s: CombinedStatementView = stmt) {
  const v = new EditorView({ parent: document.body, state: EditorState.create({ doc, selection: { anchor: cursor }, extensions: combinedParts({ gutter: true, summary: true, onRunJoin }) }) });
  views.push(v);
  v.dispatch({ effects: setCombined.of([s]) });
  return v;
}

describe("combined query parts in the editor", () => {
  it("tints each part, badges its environment and read-only, underlines an unknown connection", () => {
    const v = editor();
    const marks = [...v.dom.querySelectorAll(".cm-part")].map((e) => e.textContent).join("|");
    expect(marks).toContain("select id from orders");
    expect(marks).toContain("select id from customers");
    expect(marks).not.toContain("select 1");
    expect([...v.dom.querySelectorAll(".cm-part-badge")].map((e) => e.textContent)).toEqual(["prod", "read-only"]);
    const unknown = v.dom.querySelector(".cm-part-unknown");
    expect([unknown?.textContent, unknown?.getAttribute("title")]).toEqual(["@nope", 'no connection named "nope"']);
    expect(v.dom.querySelectorAll(".cm-part-bar").length).toBeGreaterThanOrEqual(3);
  });

  it("keeps the parts in place while typing", () => {
    const v = editor();
    v.dispatch({ changes: { from: 0, insert: "-- note\n" } });
    const p = v.state.field(combinedField).stmts[0].parts[0];
    expect(v.state.sliceDoc(p.body_start, p.body_end)).toBe('(@"Sales PG" select id from orders)');
    expect(v.state.sliceDoc(partSqlRange(v.state, p).from, partSqlRange(v.state, p).to)).toBe("select id from orders");
    // Typed at the end of a part's SQL: still the part's.
    const c = v.state.field(combinedField).stmts[0].parts[1];
    v.dispatch({ changes: { from: c.inner_end, insert: " where id > 1" } });
    const c2 = v.state.field(combinedField).stmts[0].parts[1];
    expect(v.state.sliceDoc(c2.inner_start, c2.inner_end)).toBe(" select id from customers where id > 1");
  });

  it("finds the part at the cursor", () => {
    const v = editor();
    expect(partAt(v.state, at("from orders"))?.part?.name).toBe("o");
    expect(partAt(v.state, at("from o, c"))?.part).toBeNull();
    expect(partAt(v.state, 2)).toBeNull();
  });

  it("lists the statement's connections above the text when the cursor is in it, and selects a part on click", () => {
    const v = editor(at("from o, c"));
    const chips = [...v.dom.querySelectorAll<HTMLButtonElement>(".cm-part-chip")];
    expect(chips.map((c) => c.textContent)).toEqual(["Sales PGprod", "crmRO", "nope?"]);
    expect(chips[0].className).toContain("cm-part-chip-prod");
    expect(chips[2].className).toContain("cm-part-chip-unknown");
    chips[1].click();
    const sel = v.state.selection.main;
    expect(v.state.sliceDoc(sel.from, sel.to)).toBe("select id from customers");
    // Outside the statement: the row stays (the editor doesn't jump), on the nearest one.
    v.dispatch({ selection: { anchor: 2 } });
    expect(v.dom.querySelectorAll(".cm-part-chip")).toHaveLength(3);
    // No combined statement left: no row.
    v.dispatch({ effects: setCombined.of([]) });
    expect(v.dom.querySelector(".cm-parts-summary")).toBeNull();
  });

  it("offers Run the join only when every part's connection is known", () => {
    const known = { ...stmt, parts: stmt.parts.slice(0, 2) };
    let ran: number | null = null;
    const v = editor(2, (view) => (ran = view.state.selection.main.head), known);
    const button = v.dom.querySelector<HTMLButtonElement>(".cm-parts-run");
    expect(button?.textContent).toBe("Run the join only");
    // The cursor goes into the statement shown, so the run finds it.
    button!.click();
    expect(ran).toBe(known.start);
    // An unknown connection, or no callback: not offered.
    expect(editor(2, () => {}).dom.querySelector(".cm-parts-run")).toBeNull();
    expect(editor(2, undefined, known).dom.querySelector(".cm-parts-run")).toBeNull();
  });

  it("groups a connection's parts in one chip", () => {
    const two = { ...stmt, parts: [stmt.parts[0], { ...stmt.parts[1], connection: stmt.parts[0].connection }] };
    expect(connectionChips(two).map((c) => [c.label, c.parts.map((p) => p.name)])).toEqual([["Sales PG", ["o", "c"]]]);
  });
});
