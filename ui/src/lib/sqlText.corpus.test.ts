// The backend's corpus of `results.<name>` references
// (crates/connector-core/tests/corpus/results_refs.txt, also run by the
// Rust test `results_refs_corpus.rs`): the UI's scanner finds the same
// references at the same places.
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { outputNames, outputRefs } from "./sqlText";

const FILE = fileURLToPath(new URL("../../../crates/connector-core/tests/corpus/results_refs.txt", import.meta.url));

const cases = readFileSync(FILE, "utf8")
  .split("\n")
  .filter((l) => l.trim() && !l.startsWith("#"))
  .map((l) => {
    const at = l.lastIndexOf(" => ");
    return { sql: l.slice(0, at).replace(/\\n/g, "\n"), refs: JSON.parse(l.slice(at + 4)) as [string, number, number][] };
  });

/** A UTF-16 offset of `s` in characters (the corpus counts characters). */
const chars = (s: string, i: number) => Array.from(s.slice(0, i)).length;

describe("sqlText: the backend's results references corpus", () => {
  it("has the cases", () => expect(cases.length).toBeGreaterThan(20));

  it.each(cases)("$sql", ({ sql, refs }) => {
    expect(outputRefs(sql).map((r) => [r.name, chars(sql, r.from), chars(sql, r.to)])).toEqual(refs);
    // Each once, ASCII case ignored, as `referenced_results` lists them.
    const once: string[] = [];
    for (const [n] of refs) if (!once.some((o) => o.toLowerCase() === n.toLowerCase())) once.push(n);
    expect(outputNames(sql)).toEqual(once);
  });
});
