import { useEffect, useLayoutEffect, useReducer, useRef, useState } from "react";
import { startJobRunOpens, useJobs } from "./jobsStore";
import { useRunning } from "./runningStore";
import { Command, Moon, Settings2, Sparkles, Sun, TriangleAlert } from "lucide-react";
import { useStore } from "./store";
import { toError } from "./lib/api";
import { Sidebar } from "./components/Sidebar";
import { EditorPane } from "./components/EditorPane";
import { ConnectionDialog } from "./components/ConnectionDialog";
import { SaveQueryDialog } from "./components/SaveQueryDialog";
import { ImportConnectionsDialog } from "./components/ConnectionsIoDialog";
import { CommandPalette } from "./components/CommandPalette";
import { ConfirmDialog, Toasts } from "./components/ui";
import { CompareDialogHost } from "./components/OutputChip";
import { TestDataDialogHost } from "./components/TestDataDialog";
import { AiPanel } from "./components/AiPanel";
import { SessionBot } from "./components/SessionBot";
import { ExcelSheetDialog } from "./components/ExcelSheetDialog";
import { SchemaPickerDialog } from "./components/SchemaPickerDialog";
import { SplitHandle } from "./components/SplitHandle";
import { SettingsDialog } from "./components/SettingsDialog";
import { SignInDialog } from "./components/SignInDialog";
import { IndexScopeDialog } from "./components/IndexScopeDialog";
import { OracleClientDialog } from "./components/OracleClient";
import { ExpiredPasswordDialog } from "./components/connection/ChangePasswordDialog";
import { SshHostKeyDialog } from "./components/SshHostKeyDialog";
import { InlineAi } from "./components/InlineAi";
import { UpdateBanner } from "./components/UpdateBanner";
import { MoveToApplications } from "./components/MoveToApplications";
import { DuckdbEngineBanner } from "./components/DuckdbEngine";
import { useAi } from "./aiStore";
import { isMac, kbd } from "./lib/platform";
import { onGlobalKey } from "./globalShortcuts";
import { installQuitGuard } from "./quit";
import { ActivityBar } from "./components/ActivityBar";
import { startDbrOpens } from "./dbrOpen";
import { AI_PANEL_MIN, MAIN_MIN, SIDEBAR_MIN, fitSidePanes } from "./lib/resize";

function useGlobalShortcuts() {
  useEffect(() => {
    window.addEventListener("keydown", onGlobalKey);
    // Files changed by other programs while DataBrain was in the background.
    const onFocus = () => void useStore.getState().checkFiles();
    window.addEventListener("focus", onFocus);
    return () => {
      window.removeEventListener("keydown", onGlobalKey);
      window.removeEventListener("focus", onFocus);
    };
  }, []);
}

function ImportConnections() {
  const open = useStore((s) => s.importConnectionsOpen);
  const setOpen = useStore((s) => s.setImportConnectionsOpen);
  return open ? <ImportConnectionsDialog onClose={() => setOpen(false)} /> : null;
}

export default function App() {
  const ready = useStore((s) => s.ready);
  const backend = useStore((s) => s.backendAvailable);
  const theme = useStore((s) => s.theme);
  const setTheme = useStore((s) => s.setTheme);
  const setPalette = useStore((s) => s.setPaletteOpen);
  const [sidebarW, setSidebarW] = useState(() => Number(localStorage.getItem("db.sidebar")) || 300);
  const [aiW, setAiW] = useState(() => Number(localStorage.getItem("db.aiw")) || 400);
  const aiOpen = useAi((s) => s.open);
  const setAiOpen = useAi((s) => s.setOpen);
  // A saved width wider than this window allows is shown narrower, so the
  // editor keeps its room; the saved width comes back in a wider window.
  const shown = fitSidePanes(window.innerWidth, sidebarW, aiW, aiOpen);
  // Laid out again on a resize only when that changes the shown widths (not
  // the whole app on every resize event).
  const [, refit] = useReducer((n: number) => n + 1, 0);
  const fitted = useRef({ sidebarW, aiW, aiOpen, shown });
  useLayoutEffect(() => {
    fitted.current = { sidebarW, aiW, aiOpen, shown };
  });
  useEffect(() => {
    const onResize = () => {
      const f = fitted.current;
      const now = fitSidePanes(window.innerWidth, f.sidebarW, f.aiW, f.aiOpen);
      if (now.sidebar !== f.shown.sidebar || now.ai !== f.shown.ai) refit();
    };
    window.addEventListener("resize", onResize);
    return () => window.removeEventListener("resize", onResize);
  }, []);

  useEffect(() => {
    // Each part on its own: a failed one says so and doesn't keep the
    // others from starting (a failed AI start left jobs without their
    // run events, silently).
    const toast = (what: string) => (e: unknown) => useStore.getState().toast(`${what} did not start: ${toError(e).message}`, "error");
    void useStore
      .getState()
      .init()
      .catch(toast("DataBrain"))
      .then(() =>
        Promise.allSettled([
          useAi.getState().init().catch(toast("The assistant")),
          useJobs.getState().init().catch(toast("Jobs")),
          // Clicks on job run notifications (and the one that started the app).
          startJobRunOpens().catch(toast("Opening job runs from notifications")),
          // Queries running anywhere in DataBrain (History → Running now).
          useRunning.getState().init().catch(toast("Running queries")),
          // What `dbr` hands the app (and sent while it was starting).
          startDbrOpens().catch(toast("Opening from dbr")),
        ]),
      );
  }, []);

  // Closing the window saves what waits for a pause first, and asks before work is lost.
  useEffect(() => {
    let undo: (() => void) | undefined;
    let gone = false;
    void installQuitGuard().then(
      (u) => (gone ? u() : (undo = u)),
      (e) => useStore.getState().toast(`Saving before quitting did not start: ${toError(e).message}`, "error"),
    );
    return () => {
      gone = true;
      undo?.();
    };
  }, []);

  useEffect(() => {
    document.documentElement.classList.toggle("dark", theme === "dark");
    document.documentElement.style.colorScheme = theme;
  }, [theme]);
  useGlobalShortcuts();

  const save = (key: string) => (w: number) => localStorage.setItem(key, String(w));
  // Keep the editor at least MAIN_MIN wide. The sidebar stops at the AI
  // panel, unless the panel is narrowed (a small window): then a wider
  // sidebar takes room from it, down to its least width, as the fit gives a
  // narrower sidebar's room back to it, so the divider moves both ways.
  const aiRoom = !aiOpen ? 0 : shown.ai < aiW ? Math.min(aiW, AI_PANEL_MIN) : shown.ai;
  const maxSidebar = () => Math.min(640, window.innerWidth - aiRoom - MAIN_MIN);
  const maxAi = () => Math.min(1100, window.innerWidth - shown.sidebar - MAIN_MIN);

  if (!ready) {
    return <div className="flex h-full items-center justify-center text-muted">Loading…</div>;
  }

  return (
    <div className="flex h-full flex-col">
      {/* Title bar area (macOS overlay title bar leaves room for traffic lights). */}
      {/* macOS draws its window buttons over this bar (overlay title bar); elsewhere the system title bar is above it. */}
      <div className={`flex h-9 shrink-0 items-center border-b border-line bg-bg ${isMac ? "pl-20" : "pl-3"} pr-2`} data-tauri-drag-region>
        <div className="flex items-center gap-2 text-[12.5px] font-semibold tracking-tight" data-tauri-drag-region>
          <span className="flex h-5 w-5 items-center justify-center rounded-md bg-accent text-[11px] font-bold text-accent-fg">D</span>
          DataBrain
        </div>
        <button
          className="mx-auto flex h-6 w-[360px] items-center gap-2 rounded-md border border-line bg-panel px-2 text-[12px] text-muted hover:text-fg"
          onClick={() => setPalette(true)}
        >
          <Command size={12} /> Search commands, connections, saved queries…
          <span className="kbd ml-auto">{kbd("⌘K")}</span>
        </button>
        <button
          className={`icon-btn ${aiOpen ? "text-accent" : ""}`}
          aria-label="AI assistant"
          aria-pressed={aiOpen}
          title={kbd("AI assistant (⌘L)")}
          onClick={() => setAiOpen(!aiOpen)}
        >
          <Sparkles size={14} />
        </button>
        <button className="icon-btn" aria-label="Settings" title={kbd("Settings (⌘,)")} onClick={() => useStore.getState().setSettingsOpen(true)}>
          <Settings2 size={14} />
        </button>
        <button
          className="icon-btn"
          aria-label={theme === "dark" ? "Switch to light theme" : "Switch to dark theme"}
          title="Toggle theme"
          onClick={() => setTheme(theme === "dark" ? "light" : "dark")}
        >
          {theme === "dark" ? <Sun size={14} /> : <Moon size={14} />}
        </button>
      </div>
      <MoveToApplications />
      <UpdateBanner />
      <DuckdbEngineBanner />
      {!backend && (
        <div className="flex items-center gap-2 border-b border-warning/40 bg-warning/10 px-3 py-1.5 text-[12px] text-warning" role="status">
          <TriangleAlert size={13} /> Backend not available — run inside the desktop app (<span className="font-mono">npm run tauri dev</span>).
        </div>
      )}
      <div className="flex min-h-0 flex-1">
        <div style={{ width: shown.sidebar }} className="shrink-0">
          <Sidebar />
        </div>
        <SplitHandle
          side="left"
          label="Resize sidebar"
          width={shown.sidebar}
          min={SIDEBAR_MIN}
          max={maxSidebar}
          onChange={setSidebarW}
          onCommit={save("db.sidebar")}
          onReset={() => (setSidebarW(300), save("db.sidebar")(300))}
        />
        <div className="relative min-w-0 flex-1">
          <EditorPane />
          <SessionBot />
        </div>
        {aiOpen && (
          <>
            <SplitHandle
              side="right"
              label="Resize assistant"
              width={shown.ai}
              min={AI_PANEL_MIN}
              max={maxAi}
              onChange={setAiW}
              onCommit={save("db.aiw")}
              onReset={() => (setAiW(400), save("db.aiw")(400))}
            />
            <div style={{ width: shown.ai }} className="shrink-0">
              <AiPanel />
            </div>
          </>
        )}
      </div>
      <ActivityBar />
      <ConnectionDialog />
      <SaveQueryDialog />
      <ImportConnections />
      <CommandPalette />
      <SettingsDialog />
      <SignInDialog />
      <IndexScopeDialog />
      <OracleClientDialog />
      <SshHostKeyDialog />
      <ExpiredPasswordDialog />
      <InlineAi />
      <ConfirmDialog />
      <CompareDialogHost />
      <TestDataDialogHost />
      <ExcelSheetDialog />
      <SchemaPickerDialog />
      <Toasts />
    </div>
  );
}
