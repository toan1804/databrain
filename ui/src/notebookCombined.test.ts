import { describe, expect, it, vi } from "vitest";
import type { CombinedStatementView } from "./lib/bindings/CombinedStatementView";

vi.stubGlobal("localStorage", { getItem: () => null, setItem: () => {}, removeItem: () => {} });

const asked: string[] = [];
/** What `combined_parts` answers, read loosely: statements split on `;`, a `WITH` one holding `(@` is combined. */
function fakeParts(text: string): CombinedStatementView[] {
  const out: CombinedStatementView[] = [];
  let at = 0;
  for (const seg of text.split(";")) {
    const start = at;
    at += seg.length + 1;
    if (!seg.includes("(@")) continue;
    const parts = [...seg.matchAll(/(\w+) as \(@(\w+)/gi)].map((m) => ({ name: m[1], reference: m[2] }));
    out.push({ start, end: start + seg.length, parts, error: null, loose: !/^\s*with\b/i.test(seg) } as unknown as CombinedStatementView);
  }
  return out;
}

vi.mock("./lib/api", () => ({
  isTauri: () => true,
  toError: (e: unknown) => ({ kind: "internal", message: String(e) }),
  api: {
    combinedParts: async (_kind: string, text: string) => {
      asked.push(text);
      return fakeParts(text);
    },
  },
}));

const { combinedPartCount, readsOutputsOutsideParts } = await import("./components/notebook/shared");

/** Notebook cells (docs/design/combined-phase3.md §7): a combined cell is sent as is. */
describe("a notebook cell that reads outputs", () => {
  it("runs on Results when a plain statement reads them", async () => {
    expect(await readsOutputsOutsideParts("select * from results.orders", "postgres")).toBe(true);
    // Beside a combined statement, the plain one still moves the cell.
    expect(await readsOutputsOutsideParts("with a as (@crm select 1 as x) select * from a; select * from results.orders", "postgres")).toBe(true);
    // A `WITH … (@` that doesn't start the statement isn't combined (loose): it still moves the cell.
    expect(await readsOutputsOutsideParts("select * from results.o where x in (with a as (@crm select 1) select * from a)", "postgres")).toBe(true);
  });

  it("is sent as is when only its combined statements read them", async () => {
    expect(await readsOutputsOutsideParts("with a as (@crm select id from c) select * from a join results.orders o using (id)", "postgres")).toBe(false);
    expect(await readsOutputsOutsideParts("select 1", "postgres")).toBe(false);
  });

  it("asks the backend only for text that may hold parts", async () => {
    asked.length = 0;
    await readsOutputsOutsideParts("select * from results.orders", "postgres");
    await readsOutputsOutsideParts("select 1", "postgres");
    expect(asked).toEqual([]);
  });

  it("counts the parts of the statements that run as combined queries", () => {
    expect(combinedPartCount(fakeParts("with a as (@crm select 1), b as (@shop select 2) select * from a, b; select 1"))).toBe(2);
    expect(combinedPartCount(fakeParts("select * from (with a as (@crm select 1) select * from a)"))).toBe(0);
    expect(combinedPartCount([])).toBe(0);
  });
});
