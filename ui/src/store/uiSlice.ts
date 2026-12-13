import type { StateCreator } from "zustand";
import { DEFAULT_APPEARANCE, applyAppearance, parseAppearance, type Appearance } from "../lib/appearance";
import { api, isTauri, type SshHostKeyPrompt } from "../lib/api";
import { DEFAULT_SLOW_QUERY_SECONDS } from "../queryTips";
import { uid } from "../lib/util";
import { parseSnippets, type Snippet } from "../lib/snippets";
import { parseViews, rememberQuickFilter, type QuickFilterEntry, type SavedView } from "../lib/gridViews";
import { applyTheme, persistQuickFilters } from "./helpers";
import type { ConfirmState, SidebarPanel, State, Theme, Toast } from "./types";
import type { CompareSource, OutputInfo } from "../lib/types";
import type { InlineAiProvider } from "../lib/inlineAi";
import { DEFAULT_TEST_DATA_AI, type TestDataAiSettings } from "../lib/testDataAi";
import { DEFAULT_BOT_LOOK, type BotLook } from "../lib/botMotion";
import { MAX_PACKS, packKind, type BotPack } from "../lib/botPack";

let appearanceSave: ReturnType<typeof setTimeout> | undefined;

export interface UiSlice {
  settingsOpen: boolean;
  theme: Theme;
  /** Background, fonts and code font size (Settings → Appearance). */
  appearance: Appearance;
  setAppearance: (patch: Partial<Appearance>) => void;
  rowLimit: number;
  /** Tips are computed for statements running at least this long (0 = off). */
  slowQuerySeconds: number;
  setSlowQuerySeconds: (s: number) => void;
  /** Inline AI suggestions while typing (off by default: it sends the SQL around the cursor to the AI provider). */
  inlineAiCompletion: boolean;
  setInlineAiCompletion: (on: boolean) => void;
  /** Vim keys in the SQL editors (Settings → Editor). */
  vimKeys: boolean;
  /** The session bot in the corner of the editor area (setting `session_bot`, off until turned on). */
  sessionBot: boolean;
  /** Its character, click effect and tips (setting `session_bot_look`). */
  sessionBotLook: BotLook;
  setVimKeys: (on: boolean) => void;
  setSessionBot: (on: boolean) => void;
  setSessionBotLook: (patch: Partial<BotLook>) => void;
  /** Characters the user added (setting `session_bot_packs`, checked by lib/botPack.ts). */
  botPacks: BotPack[];
  /** Entries of `session_bot_packs` this version can't show: written back as they were. */
  botPackLeftovers: unknown[];
  /** Adds a pack, or replaces the one with its id. Throws when MAX_PACKS are already there. */
  saveBotPack: (pack: BotPack) => void;
  /** Removes a pack; a bot showing it goes back to Random. */
  deleteBotPack: (id: string) => void;
  /** Provider (and model) for inline completion; null = the AI panel's. */
  inlineAiProvider: InlineAiProvider | null;
  setInlineAiProvider: (p: InlineAiProvider | null) => void;
  /** Generate test data → "Generate with AI" (remembered). */
  testDataAi: TestDataAiSettings;
  setTestDataAi: (s: TestDataAiSettings) => void;
  /** Generate test data → column patterns by table (`patternsKey`), remembered. */
  testDataPatterns: Record<string, Record<string, string>>;
  setTestDataPatterns: (key: string, patterns: Record<string, string>) => void;
  /** The user's SQL snippets (built-in ones are added by the editor). */
  sqlSnippets: Snippet[];
  setSqlSnippets: (s: Snippet[]) => void;
  /** Saved result grid views (setting `grid_views`). */
  gridViews: SavedView[];
  saveGridView: (v: SavedView) => void;
  deleteGridView: (id: string) => void;
  /** Quick filters by table (`tableKey`), restored when the table's rows are shown again. */
  quickFilters: Record<string, QuickFilterEntry>;
  setQuickFilter: (key: string, q: string) => void;
  sidebarPanel: SidebarPanel;
  toasts: Toast[];
  confirm: ConfirmState | null;
  paletteOpen: boolean;
  /** Show the Oracle Instant Client install prompt. */
  oracleClientPrompt: boolean;
  /** The folder the prompt checks (a connection's "Instant Client directory"; null: the default one). */
  oracleClientPromptDir: string | null;
  /** An SSH server whose key the user is asked to check and trust. */
  sshHostKey: SshHostKeyPrompt | null;
  /** A connection whose password expired: the change-password dialog is open for it. */
  expiredPassword: string | null;
  /** Connections whose expired-password dialog was cancelled: the explorer doesn't open it again (a run does). */
  expiredDismissed: string[];
  toast: (message: string, kind?: Toast["kind"]) => void;
  dismissToast: (id: string) => void;
  setTheme: (t: Theme) => void;
  setRowLimit: (n: number) => void;
  setSidebarPanel: (p: SidebarPanel) => void;
  setSettingsOpen: (open: boolean) => void;
  setPaletteOpen: (open: boolean) => void;
  askConfirm: (c: ConfirmState | null) => void;
  /** The compare-outputs dialog, opened from anywhere (explorer, result toolbar). */
  compareDialog: CompareRequest | null;
  openCompareDialog: (r: CompareRequest | null) => void;
  /** "Generate test data…" for a table (explorer). */
  testDataDialog: TestDataRequest | null;
  openTestDataDialog: (r: TestDataRequest | null) => void;
}

/** The table test data is made for. */
export interface TestDataRequest {
  connection_id: string;
  schema: string;
  table: string;
}

/** What the compare dialog starts with: an output, or table/file sides to read. */
export interface CompareRequest {
  initial?: OutputInfo;
  before?: CompareSource;
  after?: CompareSource;
}

export const createUiSlice: StateCreator<State, [], [], UiSlice> = (set, get) => ({
  settingsOpen: false,
  theme: "dark",
  appearance: DEFAULT_APPEARANCE,
  rowLimit: 1000,
  slowQuerySeconds: DEFAULT_SLOW_QUERY_SECONDS,
  inlineAiCompletion: false,
  vimKeys: false,
  sessionBot: false,
  sessionBotLook: DEFAULT_BOT_LOOK,
  botPacks: [],
  botPackLeftovers: [],
  inlineAiProvider: null,
  testDataAi: DEFAULT_TEST_DATA_AI,
  testDataPatterns: {},
  sqlSnippets: [],
  gridViews: [],
  quickFilters: {},
  sidebarPanel: "connections",
  oracleClientPrompt: false,
  oracleClientPromptDir: null,
  sshHostKey: null,
  expiredPassword: null,
  expiredDismissed: [],
  toasts: [],
  confirm: null,
  compareDialog: null,
  testDataDialog: null,
  paletteOpen: false,
  toast: (message, kind = "info") => {
    const id = uid();
    set((s) => ({ toasts: [...s.toasts, { id, kind, message }] }));
    setTimeout(() => get().dismissToast(id), kind === "error" ? 8000 : 3500);
  },
  dismissToast: (id) => set((s) => ({ toasts: s.toasts.filter((t) => t.id !== id) })),

  setTheme: (theme) => {
    applyTheme(theme, get().appearance);
    set({ theme });
    if (isTauri()) api.setSetting("theme", theme).catch(() => {});
  },
  setAppearance: (patch) => {
    const appearance = parseAppearance({ ...get().appearance, ...patch });
    // Before the store changes, like the theme: the grid reads the variables while rendering.
    applyAppearance(appearance, get().theme);
    set({ appearance });
    // The colour picker and size slider change it continuously: save once they settle.
    clearTimeout(appearanceSave);
    if (isTauri()) appearanceSave = setTimeout(() => api.setSetting("appearance", get().appearance).catch(() => {}), 300);
  },
  setRowLimit: (rowLimit) => {
    set({ rowLimit });
    if (isTauri()) api.setSetting("row_limit", rowLimit).catch(() => {});
  },
  setSlowQuerySeconds: (n) => {
    const slowQuerySeconds = Number.isFinite(n) ? Math.max(0, Math.round(n)) : DEFAULT_SLOW_QUERY_SECONDS;
    set({ slowQuerySeconds });
    if (isTauri()) api.setSetting("slow_query_seconds", slowQuerySeconds).catch(() => {});
  },
  setInlineAiCompletion: (inlineAiCompletion) => {
    set({ inlineAiCompletion });
    if (isTauri()) api.setSetting("inline_ai_completion", inlineAiCompletion).catch(() => {});
  },
  setVimKeys: (vimKeys) => {
    set({ vimKeys });
    if (isTauri()) api.setSetting("vim_keys", vimKeys).catch(() => {});
  },
  setSessionBot: (sessionBot) => {
    set({ sessionBot });
    if (isTauri()) api.setSetting("session_bot", sessionBot).catch(() => {});
  },
  setSessionBotLook: (patch) => {
    const sessionBotLook = { ...get().sessionBotLook, ...patch };
    set({ sessionBotLook });
    if (isTauri()) api.setSetting("session_bot_look", sessionBotLook).catch(() => {});
  },
  saveBotPack: (pack) => {
    const now = get().botPacks;
    const replaces = now.some((p) => p.id === pack.id);
    if (!replaces && now.length >= MAX_PACKS) throw new Error(`You have ${MAX_PACKS} bots already: delete one first.`);
    const botPacks = replaces ? now.map((p) => (p.id === pack.id ? pack : p)) : [...now, pack];
    set({ botPacks });
    if (isTauri()) api.setSetting("session_bot_packs", [...botPacks, ...get().botPackLeftovers]).catch(() => {});
  },
  deleteBotPack: (id) => {
    const botPacks = get().botPacks.filter((p) => p.id !== id);
    // A copy with the same id left over would come back under that id after a restart.
    const botPackLeftovers = get().botPackLeftovers.filter((v) => !(v && typeof v === "object" && (v as { id?: unknown }).id === id));
    set({ botPacks, botPackLeftovers });
    if (isTauri()) api.setSetting("session_bot_packs", [...botPacks, ...botPackLeftovers]).catch(() => {});
    if (get().sessionBotLook.character === packKind(id)) get().setSessionBotLook({ character: "random" });
  },
  setInlineAiProvider: (inlineAiProvider) => {
    set({ inlineAiProvider });
    if (isTauri()) api.setSetting("inline_ai_provider", inlineAiProvider).catch(() => {});
  },
  setTestDataAi: (testDataAi) => {
    set({ testDataAi });
    if (isTauri()) api.setSetting("test_data_ai", testDataAi).catch(() => {});
  },
  setTestDataPatterns: (key, patterns) => {
    const testDataPatterns = { ...get().testDataPatterns, [key]: patterns };
    set({ testDataPatterns });
    if (isTauri()) api.setSetting("test_data_patterns", testDataPatterns).catch(() => {});
  },
  setSqlSnippets: (s) => {
    const sqlSnippets = parseSnippets(s);
    set({ sqlSnippets });
    if (isTauri()) api.setSetting("sql_snippets", sqlSnippets).catch(() => {});
  },
  saveGridView: (v) => {
    const gridViews = parseViews([v, ...get().gridViews.filter((x) => x.id !== v.id)]);
    set({ gridViews });
    if (isTauri()) api.setSetting("grid_views", gridViews).catch(() => {});
  },
  deleteGridView: (id) => {
    const gridViews = get().gridViews.filter((x) => x.id !== id);
    set({ gridViews });
    if (isTauri()) api.setSetting("grid_views", gridViews).catch(() => {});
  },
  setQuickFilter: (key, q) => {
    const cur = get().quickFilters[key];
    if ((cur?.q ?? "") === q.trim()) return;
    const quickFilters = rememberQuickFilter(get().quickFilters, key, q.trim());
    set({ quickFilters });
    persistQuickFilters(quickFilters);
  },
  setSidebarPanel: (sidebarPanel) => set({ sidebarPanel }),
  setSettingsOpen: (settingsOpen) => set({ settingsOpen }),
  setPaletteOpen: (paletteOpen) => set({ paletteOpen }),
  // One dialog at a time: the one it replaces is answered "no", so whoever
  // waits for it goes on (and a click meant for it can't land on the new one's button unanswered).
  askConfirm: (confirm) => {
    const waiting = get().confirm;
    set({ confirm });
    // (`null` closes the dialog after its own answer: nothing left to cancel.)
    if (confirm && waiting && waiting !== confirm) waiting.onCancel?.();
  },
  openCompareDialog: (compareDialog) => set({ compareDialog }),
  openTestDataDialog: (testDataDialog) => set({ testDataDialog }),
});
