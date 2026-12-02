import type { HistoryEntry } from "./types";

/** A History row: an entry, and for a combined statement's join the parts it ran (in run order). */
export interface HistoryRow {
  entry: HistoryEntry;
  parts: HistoryEntry[];
}

/**
 * Fold each combined statement's parts under its join (docs/design/combined-phase4.md §4).
 * `items` is the list as paged (newest first); `members` holds every entry of a group,
 * fetched when its join is on the page. A group is folded only when its join is on the
 * page: parts without it (still running, the join deleted, or filtered out by a search
 * or a status) are listed each on its own.
 */
export function foldHistory(items: HistoryEntry[], members: Record<string, HistoryEntry[]>): HistoryRow[] {
  const joins = new Map<string, HistoryEntry>();
  const onPage = new Map<string, HistoryEntry[]>();
  for (const h of items) {
    if (!h.group_id) continue;
    if (h.group_join) joins.set(h.group_id, h);
    else onPage.set(h.group_id, [...(onPage.get(h.group_id) ?? []), h]);
  }
  const rows: HistoryRow[] = [];
  const seen = new Set<string>();
  for (const h of items) {
    const g = h.group_id;
    const join = g ? joins.get(g) : undefined;
    if (!g || !join) {
      rows.push({ entry: h, parts: [] });
      continue;
    }
    if (seen.has(g)) continue;
    seen.add(g);
    const parts = new Map<number, HistoryEntry>();
    for (const m of [...(members[g] ?? []), ...(onPage.get(g) ?? [])]) if (!m.group_join) parts.set(m.id, m);
    rows.push({ entry: join, parts: [...parts.values()].sort((a, b) => a.id - b.id) });
  }
  return rows;
}

/** Groups whose join is on the page and whose parts haven't been fetched yet. */
export function groupsToFetch(items: HistoryEntry[], members: Record<string, HistoryEntry[]>): string[] {
  return [...new Set(items.flatMap((h) => (h.group_id && h.group_join && !members[h.group_id] ? [h.group_id] : [])))];
}

/**
 * Where "Run again" opens a combined statement: a tab on its first part's connection
 * (any tab runs one), else the join's, when it still exists.
 */
export function groupRunConnection(row: HistoryRow, existing: (id: string) => boolean): string | null {
  for (const c of [...row.parts.map((p) => p.connection_id), row.entry.connection_id]) if (c && existing(c)) return c;
  return null;
}
