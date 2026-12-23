import type { Tab } from "./types";

/**
 * The editor split in two panes side by side. `right`: the tabs of the
 * right-hand pane (every other tab is in the left one); `other`: the tab in
 * front of the pane without focus (the focused pane's is `activeTabId`).
 */
export interface SplitState {
  right: string[];
  other: string;
}

interface View {
  tabs: Tab[];
  activeTabId: string | null;
  split: SplitState | null;
}

/** The `editor_split` setting as saved; `followSplit` fits it to the tabs restored. */
export function parseSplit(v: unknown): SplitState | null {
  if (!v || typeof v !== "object") return null;
  const { right, other } = v as Record<string, unknown>;
  if (!Array.isArray(right) || typeof other !== "string") return null;
  return { right: right.filter((x): x is string => typeof x === "string"), other };
}

/** The pane of a tab: 0 left (or no split), 1 right. */
export const paneOf = (split: SplitState | null, id: string | null | undefined): 0 | 1 => (split && id && split.right.includes(id) ? 1 : 0);

/** The tabs on screen: the focused pane's front tab, then the other pane's. */
export function shownTabs(s: Pick<View, "activeTabId" | "split">): string[] {
  const out = s.activeTabId ? [s.activeTabId] : [];
  if (s.split) out.push(s.split.other);
  return out;
}

/** The tab next to `gone` in `prev` (the one after it first) that `keep` takes. */
export function nearTab(prev: Tab[], gone: string, keep: (id: string) => boolean): string | null {
  const i = prev.findIndex((t) => t.id === gone);
  for (let j = i + 1; j < prev.length; j++) if (keep(prev[j].id)) return prev[j].id;
  for (let j = i - 1; j >= 0; j--) if (keep(prev[j].id)) return prev[j].id;
  return null;
}

/**
 * The split after the store went from `p` to `s`. A split an action set (it
 * differs from `p`'s) is only fitted to the tabs; otherwise it follows them:
 * a new tab opens in the focused pane, a closed focused tab gives focus to its
 * neighbour in the same pane, focusing a tab of the other pane keeps the tab
 * left behind in front of its pane, and a pane left empty ends the split.
 * Returns `s.split` itself when nothing changes.
 */
export function followSplit(p: View, s: View): Pick<View, "split" | "activeTabId"> {
  const sp = s.split;
  let active = s.activeTabId;
  if (!sp || active === null) return { split: null, activeTabId: active };
  const follow = s.split === p.split;
  const ids = new Set(s.tabs.map((t) => t.id));
  const was = new Set(sp.right);
  const right = new Set(sp.right.filter((id) => ids.has(id)));
  const prevActive = p.activeTabId;
  if (follow && prevActive !== null && was.has(prevActive)) {
    const before = new Set(p.tabs.map((t) => t.id));
    for (const t of s.tabs) if (!before.has(t.id)) right.add(t.id);
  }
  if (right.size === 0 || right.size === ids.size) {
    // One pane left. The focused tab closed with its pane: the other pane's tab is in front.
    if (follow && prevActive !== null && !ids.has(prevActive) && ids.has(sp.other)) active = sp.other;
    return { split: null, activeTabId: active };
  }
  // Closed tabs count in the pane they were in.
  const pane = (id: string) => right.has(id) || was.has(id);
  const samePane = (gone: string) => (id: string) => ids.has(id) && pane(id) === pane(gone);
  let other = sp.other;
  if (follow) {
    if (prevActive !== null && !ids.has(prevActive)) active = nearTab(p.tabs, prevActive, samePane(prevActive)) ?? active;
    if (!ids.has(other)) other = nearTab(p.tabs, other, samePane(other)) ?? other;
    if (prevActive !== null && active !== prevActive && ids.has(prevActive) && pane(active) !== pane(prevActive)) other = prevActive;
  }
  const focused = pane(active);
  if (!ids.has(other) || pane(other) === focused) other = s.tabs.find((t) => pane(t.id) !== focused)!.id;
  const same = other === sp.other && right.size === sp.right.length && sp.right.every((id) => right.has(id));
  return { split: same ? sp : { right: s.tabs.filter((t) => right.has(t.id)).map((t) => t.id), other }, activeTabId: active };
}
