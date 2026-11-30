// "Run in tab" on a combined SQL block in the chat (docs/design/combined-phase4.md §1):
// the user runs the assistant's combined query in a query tab, where it reads
// every part whole, and the assistant then reads the join's output with the
// usual checks. It runs at once only when the block is that one combined
// statement and nothing in it needs the user's eyes first; otherwise the tab
// opens with the parts marked and the user presses Run.
import type { CombinedStatementView } from "./bindings/CombinedStatementView";

export type RunInTab = { run: true } | { run: false; why: string };

/** Whether `code`'s combined statement (`stmts`, as `combined_parts` read it) runs as the tab opens. */
export function runInTabPlan(code: string, stmts: CombinedStatementView[]): RunInTab {
  if (stmts.length !== 1) return { run: false, why: "The block isn't one combined query: check it, then press Run." };
  const s = stmts[0];
  if (s.loose) return { run: false, why: "This isn't a combined query DataBrain can read (a part outside a WITH): check it, then press Run." };
  if (s.error) return { run: false, why: `It can't run as written: ${s.error.message}` };
  // Only that statement (a `;` after it at most): other SQL in the block would run on the tab's connection.
  // Offsets are UTF-16, as JavaScript strings index.
  const outside = code.slice(0, s.start) + code.slice(s.end);
  // Comments run nothing (whatever is left of a string cut by this is SQL, and counts).
  const rest = outside.replace(/\/\*[\s\S]*?\*\//g, "").replace(/--[^\n]*/g, "").replace(/;/g, "");
  if (rest.trim()) return { run: false, why: "The block has SQL besides the combined query: check it, then press Run." };
  const unknown = s.parts.find((p) => !p.connection);
  if (unknown) return { run: false, why: unknown.unknown ?? `Part \`${unknown.name}\` names no saved connection.` };
  const prod = s.parts.filter((p) => p.connection?.env === "prod").map((p) => p.connection!.name);
  if (prod.length) return { run: false, why: `A part reads ${[...new Set(prod)].map((n) => `"${n}"`).join(", ")}, a production connection: check the parts, then press Run.` };
  return { run: true };
}
