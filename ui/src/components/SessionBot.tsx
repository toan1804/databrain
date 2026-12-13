import { useCallback, useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { RefreshCw, Sparkles, X } from "lucide-react";
import { api, toError } from "../lib/api";
import type { SessionBrief } from "../lib/bindings/SessionBrief";
import type { BriefTable } from "../lib/bindings/BriefTable";
import { editorBridge } from "../editorBridge";
import { useAi } from "../aiStore";
import { useStore } from "../store";
import { botGreeting, botQuestions, botTarget, shortName, tableFacts, type BotQuestion } from "../lib/sessionBot";

/** Particles of the click burst: their direction (degrees) and distance (px). */
const BURST = Array.from({ length: 14 }, (_, i) => ({ angle: (360 / 14) * i + (i % 2 ? 9 : 0), dist: 70 + (i % 3) * 38 }));

/** The bot's face: a small robot head whose eyes blink. */
function BotFace({ alert }: { alert: boolean }) {
  return (
    <svg viewBox="0 0 40 40" width="30" height="30" className="bot-face" aria-hidden="true">
      <line x1="20" y1="4" x2="20" y2="10" stroke="currentColor" strokeWidth="2" strokeLinecap="round" />
      <circle cx="20" cy="4" r="2.6" className={alert ? "fill-danger" : "fill-accent"} />
      <rect x="6" y="10" width="28" height="24" rx="8" className="fill-panel" stroke="currentColor" strokeWidth="2" />
      <g className="bot-eyes">
        <circle cx="15" cy="21" r="2.8" fill="currentColor" />
        <circle cx="25" cy="21" r="2.8" fill="currentColor" />
      </g>
      <path d="M15 28 q5 3.5 10 0" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" />
    </svg>
  );
}

/** Particles flying out of the bot across the window (pointer events pass through). */
function Burst({ from, onDone }: { from: DOMRect; onDone: () => void }) {
  useEffect(() => {
    const t = setTimeout(onDone, 1000);
    return () => clearTimeout(t);
  }, [onDone]);
  const x = from.left + from.width / 2;
  const y = from.top + from.height / 2;
  return createPortal(
    <div className="pointer-events-none fixed inset-0 z-[45] overflow-hidden" data-testid="bot-burst" aria-hidden="true">
      <span className="bot-ring" style={{ left: x, top: y }} />
      {BURST.map((p, i) => (
        <span
          key={i}
          className={`bot-spark ${i % 3 === 0 ? "bg-accent" : i % 3 === 1 ? "bg-warning" : "bg-success"}`}
          style={
            {
              left: x,
              top: y,
              "--dx": `${Math.cos((p.angle * Math.PI) / 180) * p.dist}px`,
              "--dy": `${Math.sin((p.angle * Math.PI) / 180) * p.dist}px`,
              animationDelay: `${(i % 4) * 30}ms`,
            } as React.CSSProperties
          }
        />
      ))}
    </div>,
    document.body,
  );
}

function TableList({ title, tables, extra }: { title: string; tables: BriefTable[]; extra?: (t: BriefTable) => string | null }) {
  if (!tables.length) return null;
  return (
    <section>
      <h4 className="mb-0.5 text-[11px] font-medium uppercase tracking-wide text-muted">{title}</h4>
      <ul className="space-y-0.5">
        {tables.map((t) => {
          const facts = [extra?.(t), tableFacts(t)].filter(Boolean).join(" · ");
          return (
            <li key={t.name} className="flex min-w-0 items-baseline gap-1.5" title={t.name}>
              <code className={`shrink-0 text-[12px] ${t.known ? "" : "text-muted"}`}>{shortName(t)}</code>
              {t.written && <span className="shrink-0 rounded bg-warning/15 px-1 text-[10.5px] text-warning">writes</span>}
              {facts && <span className="truncate text-[11.5px] text-muted">{facts}</span>}
            </li>
          );
        })}
      </ul>
    </section>
  );
}

/**
 * The session bot: a small robot in the corner of the editor area that
 * knows the tab in front (its connection and the tables its SQL names) and
 * what the user ran there lately. Clicking it plays a burst and opens a card
 * with that brief (local data only) and questions it hands to the assistant.
 */
export function SessionBot() {
  const enabled = useStore((s) => s.sessionBot);
  const setEnabled = useStore((s) => s.setSessionBot);
  const backend = useStore((s) => s.backendAvailable);
  const tab = useStore((s) => s.tabs.find((t) => t.id === s.activeTabId));
  const connections = useStore((s) => s.connections);
  const target = botTarget(tab, (id) => connections.find((c) => c.id === id)?.config.kind);
  const [open, setOpen] = useState(false);
  const [brief, setBrief] = useState<SessionBrief | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [burst, setBurst] = useState<DOMRect | null>(null);
  const [hopping, setHopping] = useState(false);
  const button = useRef<HTMLButtonElement>(null);
  const card = useRef<HTMLDivElement>(null);
  const asked = useRef(0);

  const tabId = target?.tabId ?? null;
  const connectionId = target?.connectionId ?? null;
  const sql = target?.sql ?? "";
  const editor = target?.editor ?? false;

  const load = useCallback(async () => {
    if (!tabId || !connectionId) return;
    const n = ++asked.current;
    setLoading(true);
    try {
      // The editor's text as it is now (the tab's copy lags behind typing).
      const text = editor ? (editorBridge.snapshot(tabId)?.sql ?? sql) : sql;
      const b = await api.sessionBrief(connectionId, text);
      if (n !== asked.current) return;
      setBrief(b);
      setError(null);
    } catch (e) {
      if (n !== asked.current) return;
      setError(toError(e).message);
    } finally {
      if (n === asked.current) setLoading(false);
    }
  }, [tabId, connectionId, sql, editor]);

  // Another tab or connection: the brief is read again (for the alert dot while closed).
  useEffect(() => {
    setBrief(null);
    setError(null);
    if (!backend || !enabled || !tabId || !connectionId) return;
    const t = setTimeout(() => void load(), 600);
    return () => clearTimeout(t);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- read again for another tab or connection only, not on every keystroke (the open card follows the text)
  }, [backend, enabled, tabId, connectionId]);

  // While the card is open, the brief follows the editor's text.
  useEffect(() => {
    if (!open) return;
    const t = setTimeout(() => void load(), 500);
    return () => clearTimeout(t);
  }, [open, load]);

  useEffect(() => {
    if (!open) return;
    const key = (e: KeyboardEvent) => e.key === "Escape" && setOpen(false);
    const down = (e: MouseEvent) => {
      const n = e.target as Node;
      if (!card.current?.contains(n) && !button.current?.contains(n)) setOpen(false);
    };
    window.addEventListener("keydown", key);
    window.addEventListener("mousedown", down);
    return () => {
      window.removeEventListener("keydown", key);
      window.removeEventListener("mousedown", down);
    };
  }, [open]);

  const endBurst = useCallback(() => setBurst(null), []);
  if (!enabled || !backend || !target) return null;

  const click = () => {
    const r = button.current?.getBoundingClientRect();
    if (r && !window.matchMedia?.("(prefers-reduced-motion: reduce)").matches) setBurst(r);
    setHopping(true);
    setOpen((o) => !o);
  };

  const ask = (q: BotQuestion) => {
    setOpen(false);
    void useAi.getState().send({
      message: q.message,
      targetKey: target.tabId,
      connectionId: target.connectionId,
      // The question carries what it is about; the editor goes along only for questions about it.
      ...(q.id === "editor" && target.editor ? {} : { context: { editor_sql: null, selection: null, last_error: null, result_id: null } }),
    });
  };

  const hide = () => {
    setOpen(false);
    setEnabled(false);
    useStore.getState().toast("The session bot is off. Turn it on again in Settings → Editor.", "info");
  };

  const questions = brief && target ? botQuestions(brief, target) : [];
  const recent = brief ? brief.recent.filter((r) => !brief.editor.some((e) => e.name.toLowerCase() === r.name.toLowerCase())) : [];
  const greeting = brief ? botGreeting(brief) : null;

  return (
    <>
      {open && (
        <div
          ref={card}
          role="dialog"
          aria-label="Session bot"
          className="bot-card absolute bottom-16 right-4 z-40 flex max-h-[60vh] w-[340px] flex-col rounded-xl border border-line bg-panel shadow-xl"
        >
          <div className="flex items-center gap-2 border-b border-line px-3 py-2">
            <span className="truncate text-[12.5px] font-medium">{brief?.connection_name ?? "This session"}</span>
            <button className="icon-btn ml-auto h-6 w-6" aria-label="Refresh" title="Read again" onClick={() => void load()}>
              <RefreshCw size={12} className={loading ? "animate-spin" : ""} />
            </button>
            <button className="icon-btn h-6 w-6" aria-label="Close" title="Close (Esc)" onClick={() => setOpen(false)}>
              <X size={13} />
            </button>
          </div>
          <div className="min-h-0 space-y-2.5 overflow-y-auto px-3 py-2.5 text-[12.5px]">
            {error && <p className="text-danger">{error}</p>}
            {!brief && !error && <p className="text-muted">Reading this session…</p>}
            {greeting && <p className="rounded-lg bg-hover px-2.5 py-1.5">{greeting}</p>}
            {brief?.last_failure && (
              <section>
                <h4 className="mb-0.5 text-[11px] font-medium uppercase tracking-wide text-muted">Last error</h4>
                <p className="line-clamp-3 font-mono text-[11.5px] text-danger">{brief.last_failure.error || "(no message)"}</p>
              </section>
            )}
            {brief && <TableList title={editor ? "In this editor" : "This table"} tables={brief.editor} />}
            {brief && <TableList title="Recently used" tables={recent} />}
            {brief && brief.most_used.length > 0 && (
              <section>
                <h4 className="mb-0.5 text-[11px] font-medium uppercase tracking-wide text-muted">Most used</h4>
                <p className="text-[11.5px] text-muted">
                  {brief.most_used.map((u, i) => (
                    <span key={u.table}>
                      {i > 0 && " · "}
                      <code className="text-fg">{u.table.split(".").pop()}</code> {u.queries} quer{u.queries === 1 ? "y" : "ies"}
                    </span>
                  ))}
                </p>
              </section>
            )}
            {brief && !brief.indexed && (
              <p className="text-[11.5px] text-muted">The assistant knows more once this connection's knowledge index is built (AI panel → Knowledge).</p>
            )}
            {questions.length > 0 && (
              <section className="space-y-1 border-t border-line pt-2">
                <h4 className="text-[11px] font-medium uppercase tracking-wide text-muted">Ask AI</h4>
                {questions.map((q) => (
                  <button key={q.id} className="btn-ghost w-full justify-start border border-line text-left" onClick={() => ask(q)}>
                    <Sparkles size={12} className="shrink-0 text-accent" /> {q.label}
                  </button>
                ))}
                <p className="text-[11px] text-muted">Goes to the assistant, under this connection's AI settings.</p>
              </section>
            )}
          </div>
          <div className="border-t border-line px-3 py-1.5 text-right">
            <button className="text-[11px] text-muted hover:text-fg" onClick={hide}>
              Hide the bot
            </button>
          </div>
        </div>
      )}
      <button
        ref={button}
        className={`bot-button absolute bottom-4 right-4 z-30 flex h-11 w-11 items-center justify-center rounded-full border border-line bg-panel text-fg shadow-lg hover:border-accent ${hopping ? "bot-hop" : ""}`}
        aria-label="Session bot"
        aria-expanded={open}
        title={greeting ?? "What I know about this session"}
        onClick={click}
        onAnimationEnd={(e) => e.animationName === "bot-hop" && setHopping(false)}
      >
        <BotFace alert={!!brief?.last_failure} />
      </button>
      {burst && <Burst from={burst} onDone={endBurst} />}
    </>
  );
}
