import { useStore } from "../../store";
import { api } from "../../lib/api";
import { referencedOutputs } from "../../lib/dataflow";
import type { CombinedStatementView } from "../../lib/bindings/CombinedStatementView";
import type { ConnectorKind } from "../../lib/types";

export const cellKey = (nbId: string, cellId: string) => `nb:${nbId}:${cellId}`;

/** Wait until the run for `key` is no longer running. */
export function waitForRun(key: string): Promise<void> {
  return new Promise((resolve) => {
    const check = () => !useStore.getState().runs[key]?.running;
    if (check()) return resolve();
    const unsub = useStore.subscribe((s) => {
      if (!s.runs[key]?.running) {
        unsub();
        resolve();
      }
    });
  });
}

/** The parts of a cell's combined statements (those that run as one: not `loose`). */
export const combinedPartCount = (stmts: CombinedStatementView[]) =>
  stmts.filter((s) => !s.loose).reduce((n, s) => n + s.parts.length, 0);

/**
 * Whether a cell on a connection of `kind` (not DuckDB) must run on Results
 * instead: a statement of it reads `results.<name>` and is no combined query.
 * A combined statement runs as written wherever it is sent (its parts on
 * their connections, the query reading them in DuckDB), so its own
 * `results.` references don't move the cell (docs/design/combined-phase3.md §7).
 */
export async function readsOutputsOutsideParts(sql: string, kind: ConnectorKind): Promise<boolean> {
  if (referencedOutputs(sql).length === 0) return false;
  if (!sql.includes("@") || !/\bwith\b/i.test(sql)) return true;
  const stmts = await api.combinedParts(kind, sql).catch(() => [] as CombinedStatementView[]);
  const rest = stmts
    .filter((s) => !s.loose)
    .sort((a, b) => b.start - a.start)
    .reduce((t, s) => t.slice(0, s.start) + " ".repeat(s.end - s.start) + t.slice(s.end), sql);
  return referencedOutputs(rest).length > 0;
}
