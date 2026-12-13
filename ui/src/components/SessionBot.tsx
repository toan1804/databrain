import { useCallback, useEffect, useRef, useState, type CSSProperties, type PointerEvent as ReactPointerEvent } from "react";
import { createPortal } from "react-dom";
import { ArrowRight, RefreshCw, Sparkles, X } from "lucide-react";
import { api, toError } from "../lib/api";
import type { SessionBrief } from "../lib/bindings/SessionBrief";
import type { BriefTable } from "../lib/bindings/BriefTable";
import { editorBridge } from "../editorBridge";
import { useAi } from "../aiStore";
import { useStore } from "../store";
import { botGreeting, botQuestions, botTarget, shortName, tableFacts, type BotQuestion } from "../lib/sessionBot";
import { botKind, botMood, clampDrag, isKind, legAt, returnPath, type BotEffect, type BotId, type Pt } from "../lib/botMotion";
import { packKind } from "../lib/botPack";
import { BotFigure } from "./BotCharacter";

/** The character's size in the corner, and its distance from the editor area's edges (px). */
const SIZE = 56;
const MARGIN = 12;
/** A press that moves farther than this is a drag, not a click. */
const DRAG_PX = 5;
/** Without a key or pointer move for this long, the bot dozes off. */
export const SLEEP_AFTER_MS = 90_000;
const TIP_MS = 6000;

/** "Random" picks once per app start, so the character stays the same while the app runs. */
const LAUNCH_PICK = Math.random();
/** That pick, kept while it exists: adding or deleting a pack doesn't change the bot in front of the user. */
let randomPick: BotId | null = null;
/** Failures before the app started get no tip; each later one gets one. */
const STARTED = Date.now();
const tipped = new Set<number>();

const reducedMotion = () => !!window.matchMedia?.("(prefers-reduced-motion: reduce)").matches;
const COLORS = ["var(--accent)", "#f472b6", "#fbbf24", "#34d399", "#60a5fa"];

/** What flies out of the bot when clicked, across the window (pointer events pass through). */
function Burst({ from, effect, onDone }: { from: DOMRect; effect: BotEffect; onDone: () => void }) {
  useEffect(() => {
    const t = setTimeout(onDone, 1600);
    return () => clearTimeout(t);
  }, [onDone]);
  const [parts] = useState(() => {
    const out: { cls: string; style: Record<string, string>; text?: string }[] = [];
    if (effect === "sparkles") {
      for (let i = 0; i < 16; i++) {
        const a = (i / 16) * Math.PI * 2 + Math.random() * 0.3;
        const d = 60 + Math.random() * 90;
        const style = {
          "--dx": `${Math.cos(a) * d}px`,
          "--dy": `${Math.sin(a) * d}px`,
          "--r": `${Math.random() * 360 - 180}deg`,
          "--s": `${10 + Math.random() * 12}px`,
          "--c": COLORS[i % 5],
          "--d": `${Math.random() * 90}ms`,
        };
        out.push({ cls: "bot-fx-star", style, text: i % 3 ? "✦" : "✧" });
      }
    } else if (effect === "confetti") {
      for (let i = 0; i < 34; i++) {
        const a = -Math.PI / 2 + (Math.random() - 0.5) * 2.2;
        const d = 120 + Math.random() * 160;
        const style = { "--dx": `${Math.cos(a) * d}px`, "--dy": `${Math.sin(a) * d}px`, "--r": `${Math.random() * 900 - 450}deg`, "--c": COLORS[i % 5], "--d": `${Math.random() * 120}ms` };
        out.push({ cls: "bot-fx-confetti", style });
      }
    } else {
      for (let i = 0; i < 3; i++) out.push({ cls: "bot-fx-ring", style: { "--d": `${i * 130}ms` } });
    }
    return out;
  });
  const at = { "--x": `${from.left + from.width / 2}px`, "--y": `${from.top + from.height / 2}px` } as CSSProperties;
  return createPortal(
    <div className="bot-fx pointer-events-none fixed inset-0 z-[45] overflow-hidden" style={at} data-testid="bot-burst" data-effect={effect} aria-hidden="true">
      <span className="bot-fx-glow" />
      {parts.map((p, i) => (
        <span key={i} className={p.cls} style={p.style as CSSProperties}>
          {p.text}
        </span>
      ))}
    </div>,
    document.body,
  );
}

/** The greeting, typed out a letter at a time (all at once with reduced motion). The full text holds the bubble's size and is what screen readers read. */
function Typed({ text }: { text: string }) {
  const [n, setN] = useState(() => (reducedMotion() ? text.length : 0));
  useEffect(() => {
    if (reducedMotion()) {
      setN(text.length);
      return;
    }
    setN(0);
    const t = setInterval(() => setN((k) => (k >= text.length ? (clearInterval(t), k) : k + 1)), 16);
    return () => clearInterval(t);
  }, [text]);
  return (
    <span className="relative block">
      <span className="opacity-0">{text}</span>
      <span className="absolute inset-0" aria-hidden="true">
        {text.slice(0, n)}
        {n < text.length && <span className="bot-caret" />}
      </span>
    </span>
  );
}

const heading = "mb-1 text-[10.5px] font-semibold uppercase tracking-wider text-muted";

function TableList({ title, tables, i }: { title: string; tables: BriefTable[]; i: number }) {
  if (!tables.length) return null;
  return (
    <section style={{ "--i": i } as CSSProperties}>
      <h4 className={heading}>{title}</h4>
      <ul className="space-y-1">
        {tables.map((t) => {
          const facts = tableFacts(t);
          return (
            <li
              key={t.name}
              className="flex min-w-0 items-baseline gap-1.5 rounded-md border border-line bg-panel-2 px-2 py-1 transition hover:-translate-y-px hover:border-accent"
              title={t.name}
            >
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
 * The session bot: a small character in the corner of the editor area that
 * knows the tab in front (its connection and the tables its SQL names) and
 * what the user ran there lately. It follows the pointer with its eyes, looks
 * busy while the tab runs, worried after a failed run, happy after a good
 * one, and dozes off when left alone. Clicking it plays an effect and opens
 * a card with that brief (local data only) and questions it hands to the
 * assistant. Dragged away, it finds its way back to the corner (by
 * parachute, or flying on jets under it, or along the floor).
 */
export function SessionBot() {
  const enabled = useStore((s) => s.sessionBot);
  const setEnabled = useStore((s) => s.setSessionBot);
  const look = useStore((s) => s.sessionBotLook);
  const packs = useStore((s) => s.botPacks);
  const backend = useStore((s) => s.backendAvailable);
  const tab = useStore((s) => s.tabs.find((t) => t.id === s.activeTabId));
  const connections = useStore((s) => s.connections);
  const target = botTarget(tab, (id) => connections.find((c) => c.id === id)?.config.kind);
  const tabId = target?.tabId ?? null;
  const run = useStore((s) => (tabId ? s.runs[tabId] : undefined));
  const [open, setOpen] = useState(false);
  const [brief, setBrief] = useState<SessionBrief | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [burst, setBurst] = useState<{ from: DOMRect; n: number } | null>(null);
  const [hopping, setHopping] = useState(false);
  const [cheering, setCheering] = useState(false);
  const [asleep, setAsleep] = useState(false);
  const [dragging, setDragging] = useState(false);
  const [tip, setTip] = useState<string | null>(null);
  const button = useRef<HTMLButtonElement>(null);
  const card = useRef<HTMLDivElement>(null);
  const dock = useRef<HTMLDivElement>(null);
  const figure = useRef<HTMLDivElement>(null);
  const asked = useRef(0);
  const pos = useRef<Pt>({ x: 0, y: 0 });
  const frame = useRef(0);
  const unlisten = useRef<(() => void) | null>(null);
  const skipClick = useRef(false);
  const cheerTimer = useRef<ReturnType<typeof setTimeout>>();
  const asleepNow = useRef(false);
  const lastInput = useRef(Date.now());

  const customs = packs.map((p) => packKind(p.id));
  let kind = botKind(look.character, LAUNCH_PICK, customs);
  if (look.character === "random" || kind !== look.character) {
    if (!randomPick || (!isKind(randomPick) && !customs.includes(randomPick))) randomPick = kind;
    kind = randomPick;
  }
  const pack = isKind(kind) ? undefined : packs.find((p) => packKind(p.id) === kind);
  const connectionId = target?.connectionId ?? null;
  const sql = target?.sql ?? "";
  const editor = target?.editor ?? false;
  const shown = enabled && backend && !!target;
  const running = !!run?.running;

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

  const cheer = useCallback((ms: number) => {
    setCheering(true);
    clearTimeout(cheerTimer.current);
    cheerTimer.current = setTimeout(() => setCheering(false), ms);
  }, []);
  useEffect(() => () => clearTimeout(cheerTimer.current), []);

  // Another tab or connection: the brief is read again (for the alert badge while closed).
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

  // A run of this tab ended: a cheer when it worked, and the brief read again (it is in the history now).
  const wasRunning = useRef(false);
  useEffect(() => {
    if (running) {
      wasRunning.current = true;
      return;
    }
    if (!wasRunning.current) return;
    wasRunning.current = false;
    if (!shown) return;
    if (run?.finishedStatus === "success") cheer(1600);
    const t = setTimeout(() => void load(), 400);
    return () => clearTimeout(t);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- only when the run starts or ends
  }, [running]);

  // A new failure: a tip next to the bot, once.
  const failedAt = brief?.last_failure?.at ?? null;
  useEffect(() => {
    if (failedAt == null || !look.tips || open || failedAt < STARTED || tipped.has(failedAt)) return;
    tipped.add(failedAt);
    setTip("Your last run failed. Click me and I'll help.");
    const t = setTimeout(() => setTip(null), TIP_MS);
    return () => clearTimeout(t);
  }, [failedAt, look.tips, open]);

  // Input wakes the bot (with a little cheer); none for a while puts it to sleep. The eyes follow the pointer.
  useEffect(() => {
    if (!shown) return;
    let queued = 0;
    let px = 0;
    let py = 0;
    const lookAt = () => {
      queued = 0;
      const f = figure.current;
      if (!f) return;
      const r = f.getBoundingClientRect();
      const dx = (px - (r.left + r.width / 2)) / 220;
      const dy = (py - (r.top + r.height / 2)) / 220;
      const n = Math.max(1, Math.hypot(dx, dy));
      f.style.setProperty("--lx", (dx / n).toFixed(3));
      f.style.setProperty("--ly", (dy / n).toFixed(3));
    };
    const input = () => {
      lastInput.current = Date.now();
      if (asleepNow.current) {
        asleepNow.current = false;
        setAsleep(false);
        cheer(900);
      }
    };
    const move = (e: PointerEvent) => {
      input();
      px = e.clientX;
      py = e.clientY;
      if (!queued) queued = requestAnimationFrame(lookAt);
    };
    const check = setInterval(() => {
      if (!asleepNow.current && Date.now() - lastInput.current >= SLEEP_AFTER_MS) {
        asleepNow.current = true;
        setAsleep(true);
        setTip(null);
      }
    }, 5000);
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerdown", input);
    window.addEventListener("keydown", input);
    window.addEventListener("wheel", input, { passive: true });
    return () => {
      cancelAnimationFrame(queued);
      clearInterval(check);
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerdown", input);
      window.removeEventListener("keydown", input);
      window.removeEventListener("wheel", input);
    };
  }, [shown, cheer]);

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

  // Off screen: no frame or drag listener is left behind.
  useEffect(
    () => () => {
      cancelAnimationFrame(frame.current);
      unlisten.current?.();
    },
    [],
  );

  const endBurst = useCallback(() => setBurst(null), []);
  if (!shown) return null;

  /** Puts the bot `p` away from its corner (the corner itself leaves no transform: a still button). */
  const place = (p: Pt) => {
    pos.current = p;
    const d = dock.current;
    if (d) d.style.transform = p.x || p.y ? `translate(${p.x}px, ${p.y}px)` : "";
  };
  const settle = () => {
    cancelAnimationFrame(frame.current);
    frame.current = 0;
    const d = dock.current;
    if (d) {
      delete d.dataset.move;
      delete d.dataset.dir;
    }
    if (figure.current) delete figure.current.dataset.move;
  };

  /** Back to the corner from where the user let go: by parachute (Bolt on its jets) from high up, flying on its jets from far along the floor, else a drop and a run, hop or roll. */
  const goHome = (from: Pt) => {
    settle();
    const legs = reducedMotion() ? [] : returnPath(from, isKind(kind) ? kind : (pack?.moves ?? "brainy"));
    if (!legs.length) {
      place({ x: 0, y: 0 });
      return;
    }
    let i = 0;
    let start = performance.now();
    if (dock.current) dock.current.dataset.dir = from.x <= 0 ? "right" : "left";
    const step = (now: number) => {
      let leg = legs[i];
      let t = (now - start) / leg.ms;
      while (t >= 1 && i < legs.length - 1) {
        start += leg.ms;
        leg = legs[++i];
        t = (now - start) / leg.ms;
      }
      const d = dock.current;
      if (!d) return;
      const p = legAt(leg, t);
      d.dataset.move = leg.mode;
      // On the figure too: a pack's CSS sees its own figure only (`:scope[data-move="run"]`).
      if (figure.current) figure.current.dataset.move = leg.mode;
      if (leg.to.x !== leg.from.x) d.dataset.dir = leg.to.x > leg.from.x ? "right" : "left";
      d.style.setProperty("--bot-spin", `${p.spin.toFixed(1)}deg`);
      d.style.setProperty("--bot-tilt", `${p.tilt.toFixed(1)}deg`);
      place(t >= 1 ? leg.to : p);
      if (t >= 1) {
        settle();
        place({ x: 0, y: 0 });
        cheer(900);
        return;
      }
      frame.current = requestAnimationFrame(step);
    };
    frame.current = requestAnimationFrame(step);
  };

  const pointerDown = (e: ReactPointerEvent) => {
    if (e.button !== 0) return;
    settle(); // caught on the way home: it stays where it is until let go
    const from = pos.current;
    const sx = e.clientX;
    const sy = e.clientY;
    let moved = false;
    const move = (m: PointerEvent) => {
      const dx = m.clientX - sx;
      const dy = m.clientY - sy;
      if (!moved) {
        if (Math.hypot(dx, dy) < DRAG_PX) return;
        moved = true;
        setDragging(true);
        setOpen(false);
        setTip(null);
      }
      const area = dock.current?.parentElement;
      place(clampDrag({ x: from.x + dx, y: from.y + dy }, { width: area?.clientWidth ?? 0, height: area?.clientHeight ?? 0 }, SIZE + 8, MARGIN));
    };
    const up = () => {
      unlisten.current?.();
      if (moved) {
        // The click that follows the release is not a click on the bot.
        skipClick.current = true;
        setTimeout(() => (skipClick.current = false), 0);
        setDragging(false);
        goHome(pos.current);
      } else if (pos.current.x || pos.current.y) {
        goHome(pos.current);
      }
    };
    unlisten.current?.();
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
    window.addEventListener("pointercancel", up);
    unlisten.current = () => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
      window.removeEventListener("pointercancel", up);
      unlisten.current = null;
    };
  };

  const click = () => {
    if (skipClick.current) {
      skipClick.current = false;
      return;
    }
    settle();
    place({ x: 0, y: 0 });
    const r = button.current?.getBoundingClientRect();
    // Each click starts a new effect (a new key: new particles).
    setBurst(r && look.effect !== "none" && !reducedMotion() ? { from: r, n: (burst?.n ?? 0) + 1 } : null);
    setHopping(true);
    setTip(null);
    cheer(1200);
    setOpen((o) => !o);
  };

  const ask = (q: BotQuestion) => {
    setOpen(false);
    void useAi.getState().send({
      message: q.message,
      targetKey: target!.tabId,
      connectionId: target!.connectionId,
      // The question carries what it is about; the editor goes along only for questions about it.
      ...(q.id === "editor" && target!.editor ? {} : { context: { editor_sql: null, selection: null, last_error: null, result_id: null } }),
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
  const mostUsed = brief?.most_used ?? [];
  const top = Math.max(1, ...mostUsed.map((u) => u.queries));
  const mood = botMood({ dragging, cheering, running, asleep, failed: !!brief?.last_failure });

  return (
    <>
      {open && (
        <div
          ref={card}
          role="dialog"
          aria-label="Session bot"
          className="bot-card absolute bottom-[84px] right-3 z-40 flex max-h-[62vh] w-[350px] flex-col overflow-hidden rounded-2xl border border-line shadow-2xl"
        >
          <div className="flex items-center gap-2.5 border-b border-line px-3 py-2">
            <BotFigure kind={kind} pack={pack} mood={mood === "drag" ? "idle" : mood} size={30} mini />
            <span className="flex min-w-0 flex-col">
              <span className="truncate text-[12.5px] font-semibold">{brief?.connection_name ?? "This session"}</span>
              <span className="flex items-center gap-1.5 text-[11px] text-muted">
                <span className="bot-live" /> {running ? "Your query is running" : editor ? "Watching this editor" : "Watching this table"}
              </span>
            </span>
            <button className="icon-btn ml-auto h-6 w-6" aria-label="Refresh" title="Read again" onClick={() => void load()}>
              <RefreshCw size={12} className={loading ? "animate-spin" : ""} />
            </button>
            <button className="icon-btn h-6 w-6" aria-label="Close" title="Close (Esc)" onClick={() => setOpen(false)}>
              <X size={13} />
            </button>
          </div>
          <div className="bot-card-body flex min-h-0 flex-col gap-3 overflow-y-auto px-3 py-3 text-[12.5px]">
            {error && <p className="text-danger">{error}</p>}
            {!brief && !error && <p className="text-muted">Reading this session…</p>}
            {greeting && (
              <div className="rounded-xl rounded-tl-sm border border-accent/25 bg-accent/10 px-2.5 py-1.5" style={{ "--i": 0 } as CSSProperties}>
                <Typed text={greeting} />
              </div>
            )}
            {brief?.last_failure && (
              <section style={{ "--i": 1 } as CSSProperties}>
                <h4 className={heading}>Last error</h4>
                <p className="line-clamp-3 rounded-md border-l-[3px] border-danger bg-danger/10 px-2 py-1.5 font-mono text-[11.5px] text-danger">
                  {brief.last_failure.error || "(no message)"}
                </p>
              </section>
            )}
            {brief && <TableList title={editor ? "In this editor" : "This table"} tables={brief.editor} i={2} />}
            {brief && <TableList title="Recently used" tables={recent} i={3} />}
            {mostUsed.length > 0 && (
              <section style={{ "--i": 4 } as CSSProperties}>
                <h4 className={heading}>Most used</h4>
                <ul className="space-y-1 text-[11.5px] text-muted">
                  {mostUsed.map((u) => (
                    <li key={u.table} className="grid grid-cols-[96px_1fr_auto] items-center gap-2" title={u.table}>
                      <code className="truncate text-fg">{u.table.split(".").pop()}</code>
                      <span className="h-1.5 overflow-hidden rounded-full bg-hover">
                        <span className="bot-bar" style={{ width: `${(u.queries / top) * 100}%` }} />
                      </span>
                      <span>
                        {u.queries} quer{u.queries === 1 ? "y" : "ies"}
                      </span>
                    </li>
                  ))}
                </ul>
              </section>
            )}
            {brief && !brief.indexed && (
              <p className="text-[11.5px] text-muted" style={{ "--i": 5 } as CSSProperties}>
                The assistant knows more once this connection's knowledge index is built (AI panel → Knowledge).
              </p>
            )}
            {questions.length > 0 && (
              <section className="space-y-1.5 border-t border-line pt-2.5" style={{ "--i": 6 } as CSSProperties}>
                <h4 className={heading}>Ask AI</h4>
                {questions.map((q) => (
                  <button
                    key={q.id}
                    className="bot-ask flex w-full items-center gap-2 rounded-lg border border-line bg-panel-2 px-2.5 py-1.5 text-left transition hover:border-accent"
                    onClick={() => ask(q)}
                  >
                    <Sparkles size={12} className="bot-ask-star shrink-0 text-accent" /> {q.label}
                    <ArrowRight size={12} className="bot-ask-arrow ml-auto shrink-0 text-muted" />
                  </button>
                ))}
                <p className="text-[11px] text-muted">Goes to the assistant, under this connection's AI settings.</p>
              </section>
            )}
          </div>
          <div className="flex items-center border-t border-line px-3 py-1.5 text-[11px] text-muted">
            <span>Drag me anywhere: I'll find my way back.</span>
            <button className="ml-auto hover:text-fg" onClick={hide}>
              Hide the bot
            </button>
          </div>
        </div>
      )}
      <div ref={dock} className="bot-dock absolute bottom-3 right-3 z-30" data-testid="bot-dock">
        {tip && (
          <div
            role="status"
            className="bot-peek absolute bottom-5 right-full mr-1 w-max max-w-[220px] rounded-xl rounded-br-sm border border-line bg-panel px-3 py-2 text-[12px] shadow-lg"
          >
            {tip}
          </div>
        )}
        <button
          ref={button}
          className="bot-button relative grid h-16 w-16 touch-none select-none place-items-center rounded-full"
          aria-label="Session bot"
          aria-expanded={open}
          title={greeting ?? "What I know about this session"}
          onPointerDown={pointerDown}
          onClick={click}
          onAnimationEnd={(e) => e.animationName === "bot-hop" && setHopping(false)}
        >
          <BotFigure ref={figure} kind={kind} pack={pack} mood={mood} size={SIZE} className={hopping ? "is-hop" : ""} />
        </button>
      </div>
      {burst && <Burst key={burst.n} from={burst.from} effect={look.effect} onDone={endBurst} />}
    </>
  );
}
