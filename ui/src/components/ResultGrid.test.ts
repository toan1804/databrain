import { describe, expect, it } from "vitest";
import { cellPreview, isOneCell } from "./ResultGrid";

describe("what a copy counts as one value", () => {
  it("one cell of one row; a whole row only when the result has one column", () => {
    expect(isOneCell(1, [2], 5)).toBe(true);
    expect(isOneCell(1, [], 1)).toBe(true);
    // Several cells: copied spreadsheet-safe.
    expect(isOneCell(1, [], 5)).toBe(false);
    expect(isOneCell(1, [1, 2], 5)).toBe(false);
    expect(isOneCell(2, [2], 5)).toBe(false);
  });
});

describe("what a cell draws of a large value", () => {
  it("cuts a long value to 1,000 characters, and draws line breaks as ↵ on one line", () => {
    const big = "x".repeat(5_000_000);
    const shown = cellPreview(big);
    expect(shown).toHaveLength(1001);
    expect(shown.endsWith("…")).toBe(true);
    expect(cellPreview("a\nb\r\nc\rd")).toBe("a↵b↵c↵d");
    // A long multi-line value (a CLOB): cut first, then one line.
    const clob = "line\n".repeat(1000);
    expect(cellPreview(clob)).toBe(`${"line↵".repeat(200)}…`);
    expect(cellPreview("x".repeat(1000))).toBe("x".repeat(1000));
    expect(cellPreview("")).toBe("");
  });
});
