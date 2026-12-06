import { useState } from "react";
import { Activity, BookOpen, History, MessageSquarePlus, Settings2, Sparkles, X } from "lucide-react";
import { useStore } from "../store";
import { useAi } from "../aiStore";
import { kbd } from "../lib/platform";
import { useLabelsFit } from "../lib/hooks";
import { ChatTabs } from "./ai/ChatTabs";
import { Chat } from "./ai/Chat";
import { Sessions } from "./ai/Sessions";
import { Knowledge } from "./ai/Knowledge";
import { ConversationTrace } from "./ai/ConversationTrace";

export { SqlBlock } from "./ai/ChatItems";

export function AiPanel() {
  const view = useAi((s) => s.view);
  const setView = useAi((s) => s.setView);
  const setOpen = useAi((s) => s.setOpen);
  const newChat = useAi((s) => s.newChat);
  const activeChatId = useAi((s) => s.activeChatId);
  const setSettingsOpen = useStore((s) => s.setSettingsOpen);
  // The conversation in front, once it has a session (a first question sent).
  const traceSession = useAi((s) => s.chats.find((c) => c.id === s.activeChatId)?.sessionId ?? null);
  const [tracing, setTracing] = useState<string | null>(null);
  // The tabs' labels show while they fit; past that the tabs are icons, so the buttons on the right stay whole.
  const header = useLabelsFit<HTMLDivElement>();

  const tab = (v: typeof view, icon: React.ReactNode, label: string) => (
    <button
      role="tab"
      aria-selected={view === v}
      aria-label={label}
      title={label}
      onClick={() => setView(v)}
      className={`flex h-7 shrink-0 items-center gap-1.5 rounded-md px-2 text-[12px] ${view === v ? "bg-hover text-fg" : "text-muted hover:text-fg"}`}
    >
      {icon}
      <span className="group-data-compact:hidden">{label}</span>
    </button>
  );

  return (
    <div className="flex h-full min-w-0 flex-col border-l border-line bg-panel">
      <div ref={header} className="group no-scrollbar flex h-10 shrink-0 items-center gap-0.5 overflow-x-auto border-b border-line px-2" role="tablist">
        {tab("chat", <Sparkles size={13} />, "Assistant")}
        {tab("history", <History size={13} />, "History")}
        {tab("knowledge", <BookOpen size={13} />, "Knowledge")}
        <div className="ml-auto flex shrink-0 items-center">
          <button
            className="icon-btn"
            title="Conversation trace: what the assistant did, step by step"
            aria-label="Conversation trace"
            disabled={!traceSession}
            onClick={() => traceSession && setTracing(traceSession)}
          >
            <Activity size={14} />
          </button>
          <button className="icon-btn" title="New chat (opens next to the others)" aria-label="New chat" onClick={() => newChat()}>
            <MessageSquarePlus size={14} />
          </button>
          <button className="icon-btn" title="AI settings" aria-label="AI settings" onClick={() => setSettingsOpen(true)}>
            <Settings2 size={14} />
          </button>
          <button className="icon-btn" title={kbd("Close (⌘L)")} aria-label="Close assistant" onClick={() => setOpen(false)}>
            <X size={14} />
          </button>
        </div>
      </div>
      {view === "chat" && <ChatTabs />}
      {view === "chat" && <Chat key={activeChatId} chatId={activeChatId} />}
      {view === "history" && <Sessions />}
      {view === "knowledge" && <Knowledge />}
      {tracing && <ConversationTrace sessionId={tracing} onClose={() => setTracing(null)} />}
    </div>
  );
}
