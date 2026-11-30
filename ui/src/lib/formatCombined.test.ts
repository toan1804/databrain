import { describe, expect, it } from "vitest";
import type { CombinedStatementView } from "./bindings/CombinedStatementView";
import type { ConnectorKind } from "./types";
import { formatRange, formatScript, type FormatDeps } from "./formatSql";

/** The connections the fake knows: name → kind. */
const KINDS: Record<string, ConnectorKind> = { pg: "postgres", ms: "mssql", ora: "oracle", mongo: "mongodb", "Sales MY": "mysql", my: "mysql", lite: "sqlite", bq: "bigquery", dbx: "databricks" };

/**
 * What `combined_parts` answers, read loosely: statements split on `;`; one
 * starting with `WITH` holding `(@` is combined, its parts `name [(cols)] AS
 * (@ref sql)` with at most one level of parentheses inside; `(@` elsewhere is
 * loose; an unclosed part is an error.
 */
function fakeParts(_kind: ConnectorKind, text: string): Promise<CombinedStatementView[]> {
  const out: CombinedStatementView[] = [];
  let at = 0;
  for (const seg of text.split(";")) {
    const start = at + (seg.length - seg.trimStart().length);
    const end = at + seg.trimEnd().length;
    const base = at;
    at += seg.length + 1;
    if (!/\(\s*@/.test(seg)) continue;
    // As `parse_combined`: a WITH whose `(@` is only in a string is no combined query.
    const bare = seg.replace(/'[^']*'/g, "''");
    if (!/^\s*with\b/i.test(seg) || !/\(\s*@/.test(bare)) {
      out.push({ start, end, parts: [], error: null, loose: true });
      continue;
    }
    if ((bare.match(/\(/g) ?? []).length !== (bare.match(/\)/g) ?? []).length) {
      out.push({ start, end, parts: [], error: { message: "a part isn't closed", position: end }, loose: false });
      continue;
    }
    const re = /(\w+)(?:\s*\([^)]*\))?\s+as\s+(\(\s*@("[^"]+"|\w+)((?:[^()]|\([^()]*\))*)\))/gi;
    const parts = [...seg.matchAll(re)].map((m) => {
      const bodyStart = base + m.index + m[0].indexOf(m[2]);
      const bodyEnd = bodyStart + m[2].length;
      const ref = m[3].replace(/"/g, "");
      const innerStart = bodyStart + m[2].indexOf(m[3]) + m[3].length;
      const kind = KINDS[ref];
      return {
        name: m[1],
        reference: ref,
        body_start: bodyStart,
        body_end: bodyEnd,
        inner_start: innerStart,
        inner_end: bodyEnd - 1,
        sql: m[4].trim(),
        connection: kind ? { id: ref, name: ref, kind, env: "none", read_only: false, color: null } : null,
        unknown: kind ? null : `no connection named "${ref}"`,
      } as CombinedStatementView["parts"][number];
    });
    // As `parse_combined`: a MongoDB part fails the statement (until §8).
    const mongo = parts.find((p) => p.connection?.kind === "mongodb");
    if (mongo) out.push({ start, end, parts: [], error: { message: `Part \`${mongo.name}\`: MongoDB connections can't be parts yet`, position: start }, loose: false });
    else out.push({ start, end, parts, error: null, loose: false });
  }
  return Promise.resolve(out);
}

/** `:name` and `&name` (Oracle) outside quotes, as `sql_parameters` finds them. */
const params = (kind: ConnectorKind, text: string) =>
  Promise.resolve([...text.matchAll(kind === "oracle" ? /(?<![:\w])[:&][A-Za-z_]\w*/g : /(?<![:\w]):[A-Za-z_]\w*/g)].map((m) => ({ from: m.index, to: m.index + m[0].length })));

const deps: FormatDeps = { combinedParts: fakeParts, sqlParameters: params };

describe("Format of a combined query (docs/design/combined-phase3.md §3)", () => {
  const sql =
    "with o as (@pg select id, total::numeric from orders where d > :since), c(cid) as (@ms select top 5 [id] from [dbo].[c]) select o.id from o join c on c.cid = o.id where o.total > :min;\nselect 1";
  const want = [
    "WITH",
    "  o AS (",
    "    @pg",
    "    SELECT",
    "      id,",
    "      total::numeric",
    "    FROM",
    "      orders",
    "    WHERE",
    "      d > :since",
    "  ),",
    "  c (cid) AS (",
    "    @ms",
    "    SELECT",
    "      TOP 5 [id]",
    "    FROM",
    "      [dbo].[c]",
    "  )",
    "SELECT",
    "  o.id",
    "FROM",
    "  o",
    "  JOIN c ON c.cid = o.id",
    "WHERE",
    "  o.total > :min;",
    "SELECT",
    "  1",
  ].join("\n");

  it("formats each part in its connection's dialect and the outer query as DuckDB", async () => {
    const out = await formatScript(sql, "sqlite", deps);
    expect(out).toEqual({ text: want, notes: [] });
    // Formatting it again changes nothing.
    expect((await formatScript(want, "sqlite", deps)).text).toBe(want);
  });

  it("keeps each part's parameters in its own dialect", async () => {
    const out = await formatScript("with e as (@ora select * from emp where dept = &dept and id = :id) select * from e where x = :x", "postgres", deps);
    expect(out.text).toContain("dept = &dept");
    expect(out.text).toContain("id = :id");
    expect(out.text).toContain("x = :x");
    expect(out.notes).toEqual([]);
  });

  it("leaves a part it can't format exactly as written, and says so", async () => {
    const out = await formatScript('with a as (@nope select   1\n      from t), b as (@"Sales MY" select `x` from t) select * from a, b', "postgres", deps);
    expect(out.text).toContain("  a AS (@nope select   1\n      from t),");
    expect(out.text).toContain("    @\"Sales MY\"\n    SELECT\n      `x`");
    expect(out.notes).toEqual(['part `a` (no connection named "nope")']);
    // A MongoDB part: the statement doesn't read yet, so all of it stays.
    const mongo = "with m as (@mongo db.c.find({})) select * from m";
    expect(await formatScript(mongo, "postgres", deps)).toEqual({ text: mongo, notes: ["a combined query that can't be read (Part `m`: MongoDB connections can't be parts yet)"] });
  });

  it("never changes quoted text across lines", async () => {
    for (const body of ["select 'line1\n  line2' as s", "select $$x\ny$$", "select 'p\n   \nq'"]) {
      for (const ref of ["pg", "nope"]) {
        const sql = `  with a as (@${ref} ${body}), b as (@pg select 1) select * from a, b`;
        const out = await formatScript(sql, "postgres", deps);
        expect(out.text, sql).toContain(`(@${ref} ${body})`);
        expect(out.notes.length, sql).toBe(1);
        // Again: still as written.
        expect((await formatScript(out.text, "postgres", deps)).text).toContain(`(@${ref} ${body})`);
      }
    }
    // Around the parts: the statement is left as written.
    const outer = "with a as (@pg select 1) select 'x\n  y' from a";
    expect((await formatScript(outer, "postgres", deps)).text).toBe(outer);
    // Quotes the plain reading doesn't know.
    const q = "with a as (@ora select q'[it's\n  here]' from dual) select * from a";
    expect((await formatScript(q, "postgres", deps)).text).toContain("(@ora select q'[it's\n  here]' from dual)");
    const br = "with a as (@ms select 1 as [a\n  b]) select * from a";
    expect((await formatScript(br, "postgres", deps)).text).toContain("(@ms select 1 as [a\n  b])");
    // Each dialect's own quotes: MySQL `\"` in a "string", SQLite [names], BigQuery triple quotes.
    for (const part of ['@my select "a\\"\n  b"', "@lite select 1 as [a\n  b]", "@bq select '''a\n  b'''", '@dbx select r"C:\\" as p, "a\n b"', "@ora select nq'[it's]' as p, 'a\n b' from dual"]) {
      const q2 = `with a as (${part}) select * from a`;
      expect((await formatScript(q2, "postgres", deps)).text, part).toContain(`(${part})`);
    }
    // A selection inside a part, or an indented one, never shifts a string's lines.
    const sel = "with a as (@pg\n  select 'x\n y' as s\n  from t) select * from a";
    const from = sel.indexOf("  select 'x");
    expect((await formatRange(sel, from, sel.indexOf("\n  from t") + 9, "postgres", deps)).text).toContain("'x\n y'");
  });

  it("refuses a text holding a part when its parts can't be asked for, and formats one that only looks like it", async () => {
    const failing: FormatDeps = { ...deps, combinedParts: () => Promise.reject(new Error("no answer")) };
    await expect(formatScript('with a as (@"Sales PG" select 1) select * from a', "postgres", failing)).rejects.toThrow(/couldn't be read \(no answer\)/);
    // `AS (@` only in a string: no part, formatted as before (also when it is listed as loose).
    const str = "with a as (select 1) select 'x as (@y' from a";
    expect((await formatScript(str, "postgres", failing)).text.startsWith("WITH")).toBe(true);
    expect((await formatScript(`select 'x as (@y'`, "postgres", deps)).text).toBe("SELECT\n  'x as (@y'");
    expect((await formatRange("select 'x as (@y' from t", 0, 6, "postgres", deps)).text).toBe("SELECT");
  });

  it("keeps what follows a combined query's semicolon where it is, and its strings as written", async () => {
    const q = "with a as (@pg select 1) select * from a;";
    for (const [rest, want] of [
      [" -- done\nselect 2", " -- done\nSELECT\n  2"],
      ["\n  select 'x\n y'", "\n  SELECT\n  'x\n y'"],
      [" select 'x\n y'", " SELECT\n  'x\n y'"],
      [" select 2;\nselect 3", " SELECT\n  2;\n\nSELECT\n  3"],
      [" /* c */\nselect 2", " /* c */\nSELECT\n  2"],
    ]) {
      const out = await formatScript(q + rest, "postgres", deps);
      expect(out.text.endsWith("  a;" + want), JSON.stringify(out.text)).toBe(true);
      expect((await formatScript(out.text, "postgres", deps)).text, rest).toBe(out.text);
    }
  });

  it("formats a script whose only `AS (@` is in a string as it did before", async () => {
    const sql = "with a as (select 1) select 'as (@x' from a;\n\n\nselect 2";
    const before = await formatScript(sql, "postgres", { ...deps, combinedParts: () => Promise.resolve([]) });
    expect((await formatScript(sql, "postgres", deps)).text).toBe(before.text);
  });

  it("never takes a word of the text, in any case, for a placeholder", async () => {
    const out = await formatScript("with a as (@pg select 1 as DBPART0DBPART) select DBPART0DBPART from a", "postgres", deps);
    expect(out.text).toContain("SELECT\n      1 AS DBPART0DBPART");
    expect(out.text).toContain("SELECT\n  DBPART0DBPART\nFROM");
  });

  it("leaves a statement that isn't read as a combined query as written, and formats the rest", async () => {
    const loose = "insert into t with a as (@pg select 1) select * from a";
    const open = "with a as (@pg select (1) select * from a";
    for (const stmt of [loose, open]) {
      const out = await formatScript(`select 1;\n${stmt};\nselect 2`, "postgres", deps);
      expect(out.text).toBe(`SELECT\n  1;\n${stmt};\nSELECT\n  2`);
      expect(out.notes.length).toBe(1);
    }
  });

  it("lines a combined query up under where it starts", async () => {
    const out = await formatScript("  with a as (@pg select 1) select * from a", "postgres", deps);
    expect(out.text).toBe("  WITH\n    a AS (\n      @pg\n      SELECT\n        1\n    )\n  SELECT\n    *\n  FROM\n    a");
  });

  it("formats a selection inside a part in the part's dialect, and refuses one that cuts a combined query", async () => {
    const doc = "with a as (@ms select top 5 [id] from t), b as (@pg select 1) select * from a, b";
    const from = doc.indexOf("select top");
    const to = doc.indexOf(" from t)") + " from t".length;
    expect((await formatRange(doc, from, to, "postgres", deps)).text).toBe("SELECT\n  TOP 5 [id]\nFROM\n  t");
    await expect(formatRange(doc, doc.indexOf("@pg"), doc.length, "postgres", deps)).rejects.toThrow(/whole combined query/);
    await expect(formatRange(doc, 0, doc.indexOf("), b"), "postgres", deps)).rejects.toThrow(/whole combined query/);
    const loose = "insert into t with a as (@pg select 1) select * from a";
    await expect(formatRange(loose, 0, 6, "postgres", deps)).rejects.toThrow(/doesn't read as a combined query/);
    // A selection holding the whole statement is formatted as the script is.
    const all = await formatRange(`select 1;\n${doc}`, 0, `select 1;\n${doc}`.length, "postgres", deps);
    expect(all.text).toContain("    @ms\n    SELECT\n      TOP 5 [id]");
    // Inside a part on an unknown connection: refused with why.
    const unknown = "with a as (@nope select 1) select * from a";
    await expect(formatRange(unknown, unknown.indexOf("select 1"), unknown.indexOf("select 1") + 8, "postgres", deps)).rejects.toThrow(/no connection named/);
  });

  it("asks nothing and formats as before without parts", async () => {
    const asked: string[] = [];
    const out = await formatScript("select a from t where x = :x", "postgres", { ...deps, combinedParts: (k, t) => (asked.push(t), fakeParts(k, t)) });
    expect(out.text).toBe("SELECT\n  a\nFROM\n  t\nWHERE\n  x = :x");
    expect(asked).toEqual([]);
  });
});
