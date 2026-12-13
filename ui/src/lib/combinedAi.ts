// What of the editor's text may go to the AI when it holds combined
// statements (docs/design/combined-phase3.md §0). A part (`orders AS
// (@"Sales PG" SELECT …)`) names another connection, whose SQL goes to a
// provider only when that connection allows the AI and the provider. The
// backend checks what arrives too (crates/ai/src/combined_text.rs), but it
// can't tell a part's own text cut out of its statement: the clipping here
// is what guards that.

import type { AiPolicy } from "./bindings/AiPolicy";
import type { CombinedStatementView } from "./bindings/CombinedStatementView";
import { PREFIX_CHARS } from "./ghostText";

export const PART_AI_OFF = "a combined statement in it has a part on a connection that doesn't allow the AI or this AI provider";
const UNREADABLE = "a combined statement in it can't be read yet (an unknown connection, or a part that isn't closed)";
const CUT = "it holds a part of a combined statement without the statement's start (its WITH)";

/** Whether a connection lets the AI provider `providerId` (`null`: not known yet) see its SQL and schema. */
export function aiAllows(conn: { ai_policy?: Partial<AiPolicy> } | undefined, providerId: string | null): boolean {
  if (!conn || conn.ai_policy?.ai_enabled === false) return false;
  const allowed = conn.ai_policy?.allowed_providers ?? [];
  return allowed.length === 0 || providerId === null || allowed.includes(providerId);
}

/** Why a combined statement's text may not go to the AI (`null`: it may): it reads as one and each part's connection allows it. */
export function statementRefusal(s: CombinedStatementView, allows: (connectionId: string) => boolean): string | null {
  if (s.loose) return CUT;
  if (s.error || s.parts.some((p) => !p.connection)) return UNREADABLE;
  return s.parts.every((p) => p.connection && allows(p.connection.id)) ? null : PART_AI_OFF;
}

/** The window ghost text may send around `pos`, and the connection it is checked against; or why it sends nothing. */
export type GhostScope = { from: number; to: number; connectionId: string } | { off: string };

/**
 * Ghost text in a text with combined statements (`stmts`, from
 * `combined_parts`): inside a part, the part's own text on the part's
 * connection; in the outer query, the statement, when all its parts allow
 * the AI; elsewhere, the text between such statements, on the tab's.
 */
export function ghostScope(stmts: CombinedStatementView[], pos: number, docLength: number, tabConnection: string, allows: (id: string) => boolean): GhostScope {
  const at = stmts.find((s) => s.start <= pos && pos <= s.end);
  if (!at) {
    let from = 0;
    let to = docLength;
    for (const s of stmts) {
      if (s.end <= pos) from = Math.max(from, s.end);
      if (s.start >= pos) to = Math.min(to, s.start);
    }
    return { from, to, connectionId: tabConnection };
  }
  const off = (why: string) => ({ off: `Ghost text is off here: ${why.replace(/^a combined statement in it/, "this combined statement")}` });
  const part = !at.loose && !at.error ? at.parts.find((p) => p.body_start < pos && pos < p.body_end) : undefined;
  if (part) {
    if (pos < part.inner_start) return off("the cursor is in a part's connection name");
    if (!part.connection) return off(part.unknown ?? UNREADABLE);
    if (!allows(part.connection.id)) return off("this part's connection doesn't allow the AI or this AI provider");
    return { from: part.inner_start, to: part.inner_end, connectionId: part.connection.id };
  }
  const why = statementRefusal(at, allows);
  if (why) return off(why);
  // The window must hold the statement's WITH, or the parts can't be checked.
  if (pos - at.start > PREFIX_CHARS) return off("the statement is too long before the cursor to check its parts");
  return { from: at.start, to: at.end, connectionId: tabConnection };
}

/**
 * Why `text` may not go to the AI (`null`: it may). `partsOf` reads a
 * text's combined statements (the backend's `combined_parts`). `inDoc`:
 * where the text is in the editor (a selection), so a selection inside an
 * allowed part counts as that part's text and one inside a closed part,
 * which has no `@` of its own, is caught.
 */
export async function textRefusal(
  text: string,
  partsOf: (text: string) => Promise<CombinedStatementView[]>,
  allows: (id: string) => boolean,
  inDoc?: { doc: string; from: number; to: number },
): Promise<string | null> {
  if (inDoc && inDoc.doc.includes("@")) {
    for (const s of await partsOf(inDoc.doc)) {
      if (s.end <= inDoc.from || s.start >= inDoc.to) continue;
      const why = statementRefusal(s, allows);
      if (!why) continue;
      const part = s.parts.find((p) => p.inner_start <= inDoc.from && inDoc.to <= p.inner_end);
      if (part?.connection && allows(part.connection.id)) continue;
      return why;
    }
  }
  if (!text.includes("@")) return null;
  for (const s of await partsOf(text)) {
    const why = statementRefusal(s, allows);
    if (why) return why;
  }
  return null;
}
