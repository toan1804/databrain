import { useCallback, useEffect, useMemo, useRef, useState, type CSSProperties, type PointerEvent as ReactPointerEvent } from "react";
import { createPortal, flushSync } from "react-dom";
import { ArrowRight, ChevronRight, RefreshCw, Sparkles, X } from "lucide-react";
import { api, toError } from "../lib/api";
import type { SessionBrief } from "../lib/bindings/SessionBrief";
import type { BriefTable } from "../lib/bindings/BriefTable";
import { editorBridge } from "../editorBridge";
import { useAi } from "../aiStore";
import { useStore } from "../store";
import { useJobs } from "../jobsStore";
import { useBotJobs, watchAway, watchJobAttention } from "../botJobsStore";
import { attentionLine, attentionTitle, dayList, shownAttention, type JobAttention } from "../lib/botJobs";
import { InfoTip } from "./job/shared";
import { botGreeting, botQuestions, botTarget, shortName, tableFacts, type BotQuestion } from "../lib/sessionBot";
import {
  ACT_MS,
  HEAVY_ROWS,
  WAIT_AFTER_MS,
  botKind,
  botMood,
  clampDrag,
  clickSpam,
  dragBounds,
  dropPath,
  idleWait,
  isKind,
  legAt,
  nextIdleAct,
  pickWay,
  quietSince,
  returnPath,
  type BotAct,
  type BotEffect,
  type BotId,
  type BotWay,
  type Leg,
  type Pt,
  type Sample,
} from "../lib/botMotion";
import { packKind } from "../lib/botPack";
import { onBotCue } from "../lib/botCue";
import { watchBotNotices, type BotNotice } from "../lib/botNotices";
import { formatCount } from "../lib/util";
import { BotFigure, type BotGear } from "./BotCharacter";
import { TOAST_MARGIN, TOAST_WIDTH } from "./ui";

/** The character's size in the corner, and its distance from the editor area's edges (px). */
const SIZE = 56;
const MARGIN = 12;
/** A press that moves farther than this is a drag, not a click. */
const DRAG_PX = 5;
/** Without a key or pointer move for this long, the bot dozes off. */
export const SLEEP_AFTER_MS = 90_000;
const TIP_MS = 6000;
/** How long a notice stays (a failure longer), and after the pointer leaves it. */
export const NOTICE_MS = 7000;
export const NOTICE_ERROR_MS = 15_000;
const NOTICE_LEAVE_MS = 2500;
/**
 * Notices waiting their turn, at most (the oldest go), and for this long (the bot hidden meanwhile: another kind of tab in front).
 * "While you were away" waits as long as it takes, and goes last: it is told once.
 */
const NOTICE_QUEUE = 3;
const NOTICE_STALE_MS = 5 * 60_000;
/** Whether the card's "More" is open (kept between openings). */
const MORE_KEY = "db.bot.more";
/** Jobs the card lists at most (the rest are counted). */
const JOBS_SHOWN = 3;
const DRAG_HINT = "Drag me anywhere: I'll find my way back.";

/** A bot this close to the window's bottom edge (px) sits where the toasts appear. */
const TOAST_ZONE = 160;
/** The gap the toasts keep from the bot (px). */
const TOAST_GAP = 8;

/**
 * How far from the window's right edge the toasts go so they don't cover a
 * bot whose editor area is `area` (null: where they always go). A bot
 * outside their column or well above the window's bottom edge is not in
 * the way.
 */
export function toastRight(area: { right: number; bottom: number }, win: { width: number; height: number }): number | null {
  const right = area.right - MARGIN;
  const bottom = area.bottom - MARGIN;
  if (right <= win.width - TOAST_MARGIN - TOAST_WIDTH || win.height - bottom > TOAST_ZONE) return null;
  return Math.max(TOAST_MARGIN, win.width - (right - SIZE) + TOAST_GAP);
}

/** The bot's button (px, its h-16), and where the hook's rope starts on it (from its top: `.bot-line` in index.css). */
const BUTTON = 64;
const ROPE_TOP = 10;
/** The rope's end keeps this far inside the editor area's top edge (px): the whole claw, turned along the rope, is inside. */
const CLAW_ROOM = 16;

/**
 * How far above the corner the hook's anchor may be (px) in an editor area
 * `height` tall: the claw catches its top edge, not something above it.
 */
export function hookCeiling(height: number): number {
  return Math.max(0, height - MARGIN - BUTTON + ROPE_TOP - CLAW_ROOM);
}

/** "Random" picks once per app start, so the character stays the same while the app runs. */
const LAUNCH_PICK = Math.random();
/** That pick, kept while it exists: adding or deleting a pack doesn't change the bot in front of the user. */
let randomPick: BotId | null = null;
/** Failures before the app started get no tip; each later one gets one. */
const STARTED = Date.now();
const tipped = new Set<number>();
/** Notices shown already (one bubble per thing that ended, whichever tab is in front). */
const toldNotices = new Set<string>();

const reducedMotion = () => !!window.matchMedia?.("(prefers-reduced-motion: reduce)").matches;

const isAway = (n: BotNotice) => n.key.startsWith("away:");
/** At most {@link NOTICE_QUEUE} waiting: the oldest go, a "While you were away" last. */
function keepQueue<T extends { n: BotNotice }>(q: T[]): T[] {
  const out = [...q];
  while (out.length > NOTICE_QUEUE) {
    const i = out.findIndex((x) => !isAway(x.n));
    out.splice(i < 0 ? 0 : i, 1);
  }
  return out;
}

/** What a way home draws besides the character (the rope and the slingshot are the dock's). */
const WAY_GEAR: Record<BotWay, BotGear[]> = {
  classic: [],
  hook: [],
  teleport: ["warp"],
  sling: [],
  skate: ["board"],
  dig: ["dirt"],
  plane: ["plane"],
  balloon: ["balloon"],
  slide: [],
  float: ["waves"],
  portal: ["portal"],
  stretch: [],
  drive: ["car"],
  barrel: ["barrel"],
};
/** And what the parts before it (after a drag) draw. */
const LEG_GEAR: Partial<Record<Leg["mode"], BotGear>> = { dizzy: "stars", hang: "hands" };
/** Ways with speed lines behind (the dock's: they stay level while the bot leans or tumbles). */
const FAST: ReadonlySet<BotWay> = new Set(["skate", "slide", "drive"]);
const NOTICE_BORDER: Record<BotNotice["tone"], string> = { success: "border-success/50", error: "border-danger/60" };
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

/** A question for the assistant; the card's main one says under its label what it is about. */
function AskButton({ q, primary, onAsk }: { q: BotQuestion; primary?: boolean; onAsk: (q: BotQuestion) => void }) {
  return (
    <button
      className={`bot-ask flex w-full items-center gap-2 rounded-lg border bg-panel-2 px-2.5 py-1.5 text-left transition hover:border-accent ${primary ? "border-accent/55" : "border-line"}`}
      style={primary ? ({ "--i": 1 } as CSSProperties) : undefined}
      onClick={() => onAsk(q)}
    >
      <Sparkles size={12} className="bot-ask-star shrink-0 text-accent" />
      <span className="flex min-w-0 flex-1 flex-col">
        <span>{q.label}</span>
        {primary && q.about && (
          <span className={`truncate ${q.id === "failure" ? "font-mono text-[11px] text-danger" : "text-[11.5px] text-muted"}`}>{q.about}</span>
        )}
      </span>
      <ArrowRight size={12} className="bot-ask-arrow ml-auto shrink-0 text-muted" />
    </button>
  );
}

function TableList({ title, tables, i, info }: { title: string; tables: BriefTable[]; i: number; info?: string }) {
  if (!tables.length) return null;
  return (
    <section style={{ "--i": i } as CSSProperties}>
      <h4 className={`${heading} flex items-center gap-1.5`}>
        {title}
        {info && <InfoTip text={info} />}
      </h4>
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
  /** The SQL that brief was read for (what the bot says about the query is about that text). */
  const [briefSql, setBriefSql] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [burst, setBurst] = useState<{ from: DOMRect; n: number } | null>(null);
  const [hopping, setHopping] = useState(false);
  const [cheering, setCheering] = useState(false);
  const [asleep, setAsleep] = useState(false);
  const [dragging, setDragging] = useState(false);
  const [tip, setTip] = useState<string | null>(null);
  /** The notice in the bubble (lib/botNotices.ts), and those waiting (with when they came). */
  const [notice, setNotice] = useState<BotNotice | null>(null);
  const noticeNow = useRef<BotNotice | null>(null);
  const noticeQueue = useRef<{ n: BotNotice; at: number }[]>([]);
  const noticeTimer = useRef<ReturnType<typeof setTimeout>>();
  /** Whether a notice may show now: the bot is shown and its card closed. */
  const noticesShown = useRef(false);
  /** Scheduled jobs with days not loaded, less those dismissed: the red dot, and the card's first rows. */
  const attention = useBotJobs((s) => s.attention);
  const dismissed = useBotJobs((s) => s.dismissed);
  const need = useMemo(() => shownAttention(attention, dismissed), [attention, dismissed]);
  const [more, setMore] = useState(() => localStorage.getItem(MORE_KEY) === "1");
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
  /** The user's last key, click or scroll (idle acts wait a minute after it; a pointer move isn't work). */
  const lastWork = useRef(Date.now());
  /** The pointer is down on the bot (held, maybe not dragged yet). */
  const held = useRef(false);
  /** The way home in progress, and what it draws. */
  const [way, setWay] = useState<BotWay | null>(null);
  const [gear, setGear] = useState<BotGear[]>([]);
  const [fast, setFast] = useState(false);
  /** The act playing (lib/botMotion.ts BotAct), and what the weight says. */
  const [act, setAct] = useState<{ name: BotAct; label?: string } | null>(null);
  const actNow = useRef<BotAct | null>(null);
  const actTimer = useRef<ReturnType<typeof setTimeout>>();
  /** The pointer during a drag (to tell a throw or a shake), and the last clicks (too many: grumpy). */
  const samples = useRef<Sample[]>([]);
  const clicks = useRef<number[]>([]);
  /** For listeners set up once: whether it may play an idle act now, and its character and tricks setting. */
  const idleNow = useRef(false);
  const kindNow = useRef<BotId>("brainy");
  const tricksNow = useRef(look.tricks);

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
      setBriefSql(text);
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

  /** Plays an act (none with reduced motion); `wait` and `shy` last until stopped. Grumpy forgives with a smile. */
  const play = useCallback(
    (name: BotAct, label?: string) => {
      if (reducedMotion()) return;
      clearTimeout(actTimer.current);
      const start = () => {
        setAct({ name, label });
        const ms = ACT_MS[name];
        if (!ms) return;
        actTimer.current = setTimeout(() => {
          actNow.current = null;
          setAct(null);
          if (name === "grumpy") cheer(900);
        }, ms);
      };
      const again = actNow.current === name;
      actNow.current = name;
      if (!again) return start();
      // The same act again: off for a few frames, so its animations start over.
      setAct(null);
      actTimer.current = setTimeout(start, 40);
    },
    [cheer],
  );
  /** Stops the act playing (only `name`, if given). */
  const stopAct = useCallback((name?: BotAct) => {
    if (!actNow.current || (name && actNow.current !== name)) return;
    clearTimeout(actTimer.current);
    actNow.current = null;
    setAct(null);
  }, []);
  useEffect(() => () => clearTimeout(actTimer.current), []);
  /** Sitting still in its corner: not held, dragged or on its way home (acts play only then). */
  const atHome = useCallback(() => !held.current && !frame.current && !pos.current.x && !pos.current.y, []);
  /** The next notice waiting, or none: in the bubble for a while, with a reaction. */
  const nextNotice = useCallback(() => {
    clearTimeout(noticeTimer.current);
    noticeTimer.current = undefined;
    const fresh = Date.now() - NOTICE_STALE_MS;
    noticeQueue.current = noticeQueue.current.filter((q) => q.at >= fresh || isAway(q.n));
    const n = noticesShown.current ? (noticeQueue.current.shift()?.n ?? null) : null;
    noticeNow.current = n;
    setNotice(n);
    if (!n) return;
    toldNotices.add(n.key);
    if (n.tone === "success") cheer(1600);
    // A failure cuts a success's dance short; an export carries its parcel off already (its cue).
    if (tricksNow.current && atHome() && (!actNow.current || (n.tone === "error" && actNow.current === "dance"))) {
      if (n.tone === "success" && !n.key.startsWith("export:")) play("dance");
      else if (n.tone === "error") play("boom");
    }
    noticeTimer.current = setTimeout(nextNotice, n.tone === "error" ? NOTICE_ERROR_MS : NOTICE_MS);
  }, [cheer, play, atHome]);
  /** The bubble goes (dismissed, or not to be shown now): what waits stays. */
  const dropNotice = useCallback(() => {
    clearTimeout(noticeTimer.current);
    noticeTimer.current = undefined;
    noticeNow.current = null;
    setNotice(null);
  }, []);
  useEffect(() => () => clearTimeout(noticeTimer.current), []);
  // Work out of sight ended: the bot says so while the user is in the window (else the desktop
  // notifications do). Heard while the bot is hidden or its card open, it waits its turn. Scheduled
  // jobs that failed while the user was away (the app closed, or the window not in front) are told
  // when the user is back.
  useEffect(() => {
    if (!enabled || !look.notices) return;
    const tell = (n: BotNotice) => {
      const known = toldNotices.has(n.key) || noticeNow.current?.key === n.key || noticeQueue.current.some((q) => q.n.key === n.key);
      if (known || !document.hasFocus()) return;
      noticeQueue.current = keepQueue([...noticeQueue.current, { n, at: Date.now() }]);
      if (!noticeNow.current) nextNotice();
    };
    const off = watchBotNotices(tell);
    const offAway = watchAway(tell, () => setOpen(true));
    return () => {
      off();
      offAway();
      noticeQueue.current = [];
      dropNotice();
    };
  }, [enabled, look.notices, nextNotice, dropNotice]);
  // Shown again (or the card closed): the next notice comes up. Hidden: the one shown goes (it was seen).
  const noticesNow = shown && !open;
  noticesShown.current = noticesNow;
  useEffect(() => {
    if (!noticesNow) dropNotice();
    else if (!noticeNow.current && noticeQueue.current.length) nextNotice();
  }, [noticesNow, nextNotice, dropNotice]);

  // The jobs that need the user, read again when the job list changes.
  useEffect(() => {
    if (!enabled || !backend) return;
    return watchJobAttention();
  }, [enabled, backend]);

  // Tricks turned off: the act playing stops too (shy and wait would never end).
  useEffect(() => {
    if (!look.tricks) stopAct();
  }, [look.tricks, stopAct]);
  // Another character: Mochi's shyness doesn't carry over.
  useEffect(() => () => stopAct("shy"), [kind, stopAct]);
  // Hidden (another kind of tab, or turned off), maybe on its way home: it is back in its corner when shown again.
  useEffect(() => {
    if (shown) return;
    cancelAnimationFrame(frame.current);
    frame.current = 0;
    pos.current = { x: 0, y: 0 };
    unlisten.current?.();
    held.current = false;
    setDragging(false);
    setWay(null);
    setGear((g) => (g.length ? [] : g));
    setFast(false);
    stopAct();
  }, [shown, stopAct]);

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
  // Leaving a running tab is not the end of a run: the tab in front now gets no reaction.
  const wasRunning = useRef<string | null>(null);
  useEffect(() => {
    if (running) {
      wasRunning.current = tabId;
      return;
    }
    const was = wasRunning.current;
    wasRunning.current = null;
    if (!was || was !== tabId || !shown) return;
    if (run?.finishedStatus === "success") cheer(1600);
    if (look.tricks && atHome()) {
      if (run?.finishedStatus === "success") {
        const rows = Math.max(0, ...(run.statements ?? []).map((st) => st.result?.total_rows ?? 0));
        if (rows >= HEAVY_ROWS) play("lift", `${formatCount(rows)} rows`);
        else play("dance");
      } else if (run?.finishedStatus === "error") play("boom");
    }
    const t = setTimeout(() => void load(), 400);
    return () => clearTimeout(t);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- only when the run starts or ends, or another tab is in front
  }, [running, tabId]);

  // A long run: a foot tap and a look at the watch, until it ends.
  useEffect(() => {
    if (!running || !shown || !look.tricks) return;
    const t = setTimeout(() => !actNow.current && atHome() && play("wait"), Math.max(0, WAIT_AFTER_MS - (Date.now() - (run?.startedAt ?? Date.now()))));
    return () => {
      clearTimeout(t);
      stopAct("wait");
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps -- from when the run starts until it ends (in the tab in front)
  }, [running, shown, look.tricks, tabId]);

  // Now and then while it sits idle in its corner, once the user hasn't worked for a minute: a little act.
  useEffect(() => {
    if (!shown || !look.tricks) return;
    let t: ReturnType<typeof setTimeout>;
    let last: BotAct | null = null;
    const next = () => {
      t = setTimeout(() => {
        if (quietSince(Date.now(), lastWork.current) && idleNow.current && !actNow.current && atHome() && document.visibilityState !== "hidden") {
          last = nextIdleAct(last, Math.random());
          play(last);
        }
        next();
      }, idleWait(Date.now(), lastWork.current, Math.random()));
    };
    next();
    return () => clearTimeout(t);
  }, [shown, look.tricks, play, atHome]);

  // An export finished: it carries the parcel off.
  useEffect(() => {
    if (!shown || !look.tricks) return;
    return onBotCue((cue) => cue === "export" && atHome() && play("parcel"));
  }, [shown, look.tricks, play, atHome]);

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
      // Mochi is shy: it hides its face while the pointer is close.
      const near = Math.hypot(dx, dy) * 220;
      if (actNow.current === "shy") {
        if (near > 110 || kindNow.current !== "mochi" || !tricksNow.current || !atHome()) stopAct("shy");
      } else if (near < 80 && kindNow.current === "mochi" && tricksNow.current && idleNow.current && !actNow.current && atHome()) play("shy");
    };
    // The pointer left the window (the bot sits by its edge): nobody is close any more.
    const out = (e: MouseEvent) => !e.relatedTarget && stopAct("shy");
    const blur = () => stopAct("shy");
    const input = () => {
      lastInput.current = Date.now();
      if (asleepNow.current) {
        asleepNow.current = false;
        setAsleep(false);
        cheer(900);
      }
    };
    const work = () => {
      lastWork.current = Date.now();
      input();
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
        if (tricksNow.current && !actNow.current) play("yawn");
      }
    }, 5000);
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerdown", work);
    window.addEventListener("keydown", work);
    window.addEventListener("wheel", work, { passive: true });
    document.addEventListener("mouseout", out);
    window.addEventListener("blur", blur);
    return () => {
      cancelAnimationFrame(queued);
      clearInterval(check);
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerdown", work);
      window.removeEventListener("keydown", work);
      window.removeEventListener("wheel", work);
      document.removeEventListener("mouseout", out);
      window.removeEventListener("blur", blur);
    };
  }, [shown, cheer, play, stopAct, atHome]);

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

  // Toasts appear in the window's bottom-right corner: while the bot sits there, they keep to its left.
  useEffect(() => {
    const area = dock.current?.parentElement;
    if (!shown || !area) return;
    const root = document.documentElement;
    const update = () => {
      const at = toastRight(area.getBoundingClientRect(), { width: window.innerWidth, height: window.innerHeight });
      if (at == null) root.style.removeProperty("--bot-avoid");
      else root.style.setProperty("--bot-avoid", `${at}px`);
    };
    update();
    // The area changes with the sidebar and the assistant panel, and with the window.
    const watch = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(update);
    watch?.observe(area);
    window.addEventListener("resize", update);
    return () => {
      watch?.disconnect();
      window.removeEventListener("resize", update);
      root.style.removeProperty("--bot-avoid");
    };
  }, [shown]);

  // Off screen: no frame or drag listener is left behind.
  useEffect(
    () => () => {
      cancelAnimationFrame(frame.current);
      unlisten.current?.();
    },
    [],
  );

  const endBurst = useCallback(() => setBurst(null), []);
  const mood = botMood({ dragging, cheering, running, asleep, failed: !!brief?.last_failure });
  idleNow.current = mood === "idle" && !open && !dragging;
  kindNow.current = kind;
  tricksNow.current = look.tricks;
  const greeting = useMemo(() => (brief ? botGreeting(brief, { sql: briefSql, editor }) : null), [brief, briefSql, editor]);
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
      delete d.dataset.wall;
      delete d.dataset.end;
    }
    if (figure.current) delete figure.current.dataset.move;
    // At once, in this frame: what hides the rope and the gear on landing (`[data-move="land"]`) is gone
    // now, and a later render would show them for a frame before taking them away.
    flushSync(() => {
      setWay(null);
      setGear((g) => (g.length ? [] : g));
      setFast(false);
    });
  };

  /**
   * Back to the corner from `from`, after the parts `before` (thrown, dizzy,
   * hanging): the way home Settings picks (lib/botMotion.ts pickWay), for
   * example by parachute from high up, flying on its jets from far along the
   * floor, or a drop and a run, hop or roll.
   */
  const goHome = (from: Pt, before: Leg[] = []) => {
    settle();
    stopAct(); // no act on the way
    if (reducedMotion()) {
      place({ x: 0, y: 0 });
      return;
    }
    const area = dock.current?.parentElement;
    // Not laid out (no height): no ceiling.
    const ceiling = area?.clientHeight ? hookCeiling(area.clientHeight) : Infinity;
    const w = pickWay(look.way, from, kind, Math.random(), ceiling);
    const legs = [...before, ...returnPath(from, isKind(kind) ? kind : (pack?.moves ?? "brainy"), w, ceiling)];
    if (!legs.length) {
      place({ x: 0, y: 0 });
      return;
    }
    setWay(w);
    setGear([...new Set([...WAY_GEAR[w], ...legs.flatMap((l) => LEG_GEAR[l.mode] ?? [])])]);
    setFast(FAST.has(w) || legs.some((l) => l.mode === "thrown"));
    let i = 0;
    let start = performance.now();
    const first = legs[0].from;
    if (dock.current) dock.current.dataset.dir = first.x <= 0 ? "right" : "left";
    const step = (now: number) => {
      let leg = legs[i];
      let t = (now - start) / leg.ms;
      while (t >= 1 && i < legs.length - 1) {
        start += leg.ms;
        leg = legs[++i];
        t = (now - start) / leg.ms;
      }
      const d = dock.current;
      if (!d) {
        // Hidden on the way: back in its corner (the effect on `shown` clears the rest).
        frame.current = 0;
        pos.current = { x: 0, y: 0 };
        return;
      }
      const p = legAt(leg, t);
      d.dataset.move = leg.mode;
      // The last part: what a way brought along goes (the skateboard is kicked away).
      if (i === legs.length - 1) d.dataset.end = "";
      else delete d.dataset.end;
      // On the figure too: a pack's CSS sees its own figure only (`:scope[data-move="run"]`).
      if (figure.current) figure.current.dataset.move = leg.mode;
      if (leg.wall) d.dataset.wall = leg.wall;
      else delete d.dataset.wall;
      if (leg.to.x !== leg.from.x) d.dataset.dir = leg.to.x > leg.from.x ? "right" : "left";
      d.style.setProperty("--bot-spin", `${p.spin.toFixed(1)}deg`);
      d.style.setProperty("--bot-tilt", `${p.tilt.toFixed(1)}deg`);
      d.style.setProperty("--bot-k", p.k.toFixed(3));
      d.style.setProperty("--bot-stretch", p.stretch.toFixed(3));
      const at = t >= 1 ? leg.to : p;
      if (leg.via) {
        // The rope to the hook's anchor, or the band to the slingshot: from the bot, in the dock's own px.
        const ax = leg.via.x - at.x;
        const ay = leg.via.y - at.y;
        d.style.setProperty("--ax", `${ax.toFixed(1)}px`);
        d.style.setProperty("--ay", `${ay.toFixed(1)}px`);
        d.style.setProperty("--line-len", `${Math.hypot(ax, ay).toFixed(1)}px`);
        d.style.setProperty("--line-angle", `${((Math.atan2(ay, ax) * 180) / Math.PI).toFixed(1)}deg`);
      }
      place(at);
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
    held.current = true;
    stopAct("shy"); // caught
    const from = pos.current;
    const sx = e.clientX;
    const sy = e.clientY;
    let moved = false;
    samples.current = [{ x: sx, y: sy, t: performance.now() }];
    const move = (m: PointerEvent) => {
      const dx = m.clientX - sx;
      const dy = m.clientY - sy;
      samples.current.push({ x: m.clientX, y: m.clientY, t: performance.now() });
      if (samples.current.length > 120) samples.current.splice(0, 40);
      if (!moved) {
        if (Math.hypot(dx, dy) < DRAG_PX) return;
        moved = true;
        setDragging(true);
        setOpen(false);
        setTip(null);
        stopAct();
      }
      const area = dock.current?.parentElement;
      place(clampDrag({ x: from.x + dx, y: from.y + dy }, { width: area?.clientWidth ?? 0, height: area?.clientHeight ?? 0 }, SIZE + 8, MARGIN));
    };
    const up = () => {
      unlisten.current?.();
      held.current = false;
      if (moved) {
        // The click that follows the release is not a click on the bot.
        skipClick.current = true;
        setTimeout(() => (skipClick.current = false), 0);
        setDragging(false);
        // Thrown at an edge, shaken or let go at the top edge: that first (with tricks on).
        const area = dock.current?.parentElement;
        const bounds = dragBounds({ width: area?.clientWidth ?? 0, height: area?.clientHeight ?? 0 }, SIZE + 8, MARGIN);
        const drop = look.tricks && !reducedMotion() ? dropPath(pos.current, samples.current, performance.now(), bounds) : { legs: [], end: pos.current };
        goHome(drop.end, drop.legs);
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
    // Clicked too often: it turns its back for a moment (and isn't listening, nor counting).
    if (actNow.current === "grumpy") return;
    const now = Date.now();
    clicks.current = [...clicks.current.filter((t) => now - t <= 5000), now];
    if (look.tricks && !reducedMotion() && clickSpam(clicks.current, now)) {
      clicks.current = [];
      settle();
      place({ x: 0, y: 0 });
      setOpen(false);
      play("grumpy");
      return;
    }
    stopAct();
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
  const mostUsed = brief?.most_used ?? [];
  const top = Math.max(1, ...mostUsed.map((u) => u.queries));
  // The card's one main action: the jobs that need the user, else the first question.
  const main = need.length ? null : (questions[0] ?? null);
  const rest = main ? questions.slice(1) : questions;
  const tableNames = [...new Set([...(brief?.editor ?? []), ...recent].map(shortName))];
  const moreText = [
    tableNames.length > 3 ? `${tableNames.slice(0, 3).join(", ")}…` : tableNames.join(", "),
    rest.length ? `${rest.length} ${main ? "more " : ""}question${rest.length === 1 ? "" : "s"}${main ? "" : " for AI"}` : "",
  ]
    .filter(Boolean)
    .join(" · ");
  const toggleMore = () => {
    setMore((m) => {
      try {
        localStorage.setItem(MORE_KEY, m ? "0" : "1");
      } catch {
        /* storage unavailable */
      }
      return !m;
    });
  };
  const openJob = (a: JobAttention) => {
    setOpen(false);
    useJobs.getState().open(a.jobId, a.name);
  };
  const needTitle = attentionTitle(need);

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
          <div className="bot-card-body flex min-h-0 flex-col gap-2.5 overflow-y-auto px-3 py-3 text-[12.5px]">
            {error && <p className="text-danger">{error}</p>}
            {!brief && !error && <p className="text-muted">Reading this session…</p>}
            {greeting && (
              <div className="rounded-xl rounded-tl-sm border border-accent/25 bg-accent/10 px-2.5 py-1.5" style={{ "--i": 0 } as CSSProperties}>
                <Typed text={greeting} />
              </div>
            )}
            {need.length > 0 && (
              <section className="space-y-1.5" aria-label="Jobs that need you" style={{ "--i": 1 } as CSSProperties}>
                {need.slice(0, JOBS_SHOWN).map((a) => (
                  <div key={a.jobId} className="bot-job flex items-center gap-1 rounded-lg border border-danger/60 bg-danger/[0.07] py-1.5 pl-2.5 pr-1.5">
                    <button className="flex min-w-0 flex-1 items-center gap-2 text-left" title={a.error ?? undefined} onClick={() => openJob(a)}>
                      <span className="flex min-w-0 flex-1 flex-col">
                        <span className="truncate font-medium">
                          {a.name}: {attentionLine(a)}
                        </span>
                        <span className="truncate text-[11.5px] text-muted">{dayList(a.days)}</span>
                      </span>
                      <span className="flex shrink-0 items-center gap-1 text-[11.5px] text-muted">
                        Open <ArrowRight size={11} />
                      </span>
                    </button>
                    <button
                      className="icon-btn h-6 w-6 shrink-0"
                      aria-label={`Dismiss ${a.name}`}
                      title="Dismiss: the red dot comes back if it fails again"
                      onClick={() => useBotJobs.getState().dismiss(a)}
                    >
                      <X size={12} />
                    </button>
                  </div>
                ))}
                {need.length > JOBS_SHOWN && <p className="text-[11.5px] text-muted">and {need.length - JOBS_SHOWN} more in Jobs</p>}
              </section>
            )}
            {main && <AskButton q={main} primary onAsk={ask} />}
            {brief && (
              <button
                className="flex items-center gap-1 border-t border-line pt-2 text-left text-[11.5px] text-muted hover:text-fg"
                aria-expanded={more}
                onClick={toggleMore}
                style={{ "--i": 2 } as CSSProperties}
              >
                <ChevronRight size={12} className={`shrink-0 transition-transform ${more ? "rotate-90" : ""}`} />
                <span className="font-medium text-fg">{more ? "Less" : "More"}</span>
                {!more && moreText && <span className="truncate">· {moreText}</span>}
              </button>
            )}
            {brief && more && (
              <>
                {need.length > 0 && brief.last_failure && (
                  <section>
                    <h4 className={heading}>Last error</h4>
                    <p className="line-clamp-3 rounded-md border-l-[3px] border-danger bg-danger/10 px-2 py-1.5 font-mono text-[11.5px] text-danger">
                      {brief.last_failure.error || "(no message)"}
                    </p>
                  </section>
                )}
                <TableList
                  title={editor ? "In this query" : "This table"}
                  tables={brief.editor}
                  i={3}
                  info={brief.indexed ? undefined : "The assistant knows more once this connection's knowledge index is built (AI panel → Knowledge)."}
                />
                <TableList title="Recently used" tables={recent} i={4} />
                {mostUsed.length > 0 && (
                  <section style={{ "--i": 5 } as CSSProperties}>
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
                {rest.length > 0 && (
                  <section className="space-y-1.5" style={{ "--i": 6 } as CSSProperties}>
                    <h4 className={`${heading} flex items-center gap-1.5`}>
                      Ask AI <InfoTip text="Goes to the assistant, under this connection's AI settings." />
                    </h4>
                    {rest.map((q) => (
                      <AskButton key={q.id} q={q} onAsk={ask} />
                    ))}
                  </section>
                )}
                <div className="flex text-[11px] text-muted">
                  <button className="ml-auto hover:text-fg" onClick={hide}>
                    Hide the bot
                  </button>
                </div>
              </>
            )}
          </div>
        </div>
      )}
      <div ref={dock} className="bot-dock absolute bottom-3 right-3 z-30" data-testid="bot-dock" data-way={way ?? undefined}>
        {(way === "hook" || way === "sling") && (
          <span className={`bot-line bot-line-${way}`} aria-hidden="true">
            {way === "hook" && (
              <svg className="bot-claw" viewBox="0 0 20 20">
                <path d="M4 10h8M12 10q6-6 4-9M12 10q6 6 4 9M12 10h6" stroke="#94a3b8" strokeWidth="2.4" fill="none" strokeLinecap="round" />
              </svg>
            )}
          </span>
        )}
        {fast && (
          <span className="bot-speed" aria-hidden="true">
            <i />
            <i />
            <i />
          </span>
        )}
        {way === "sling" && (
          <svg className="bot-fork" viewBox="0 0 40 50" aria-hidden="true">
            <path d="M20 50V28M20 28L6 6M20 28L34 6" stroke="#92400e" strokeWidth="5" fill="none" strokeLinecap="round" strokeLinejoin="round" />
            <path d="M20 50V28" stroke="#b45309" strokeWidth="2" />
          </svg>
        )}
        {tip && (
          <div
            role="status"
            className="bot-peek absolute bottom-5 right-full mr-1 w-max max-w-[220px] rounded-xl rounded-br-sm border border-line bg-panel px-3 py-2 text-[12px] shadow-lg"
          >
            {tip}
          </div>
        )}
        {/* Read out as it comes (a region mounted with its text in it often isn't). */}
        <div className="sr-only" aria-live="polite">
          {notice ? `${notice.kicker ? `${notice.kicker}: ` : ""}${notice.text}. ${notice.detail ?? ""}` : ""}
        </div>
        {notice && (
          <div
            key={notice.key}
            data-testid="bot-notice"
            data-tone={notice.tone}
            className={`bot-peek absolute bottom-full right-0 mb-1 w-max min-w-[200px] max-w-[260px] rounded-xl rounded-br-sm border bg-panel px-3 py-2 text-[12px] shadow-lg ${NOTICE_BORDER[notice.tone]}`}
            // Read at leisure: it stays while the pointer or the keyboard focus is on it.
            onMouseEnter={() => clearTimeout(noticeTimer.current)}
            onMouseLeave={() => {
              clearTimeout(noticeTimer.current);
              noticeTimer.current = setTimeout(nextNotice, NOTICE_LEAVE_MS);
            }}
            onFocus={() => clearTimeout(noticeTimer.current)}
            onBlur={(e) => {
              if (e.currentTarget.contains(e.relatedTarget as Node | null)) return;
              clearTimeout(noticeTimer.current);
              noticeTimer.current = setTimeout(nextNotice, NOTICE_LEAVE_MS);
            }}
          >
            {notice.kicker && <div className="text-[11px] text-muted">{notice.kicker}</div>}
            <div className="flex items-start gap-2">
              <span className={`font-medium ${notice.tone === "error" ? "text-danger" : ""}`}>{notice.text}</span>
              <button className="-mr-1 ml-auto shrink-0 text-muted hover:text-fg" aria-label="Dismiss" onClick={nextNotice}>
                <X size={12} />
              </button>
            </div>
            {notice.detail && <div className="mt-0.5 line-clamp-2 text-[11.5px] text-muted">{notice.detail}</div>}
            {(notice.action || notice.more) && (
              <div className="mt-1 flex items-center gap-3">
                {[notice.action, notice.more].map(
                  (a) =>
                    a && (
                      <button
                        key={a.label}
                        className="inline-flex items-center gap-1 text-[11.5px] text-accent hover:underline"
                        onClick={() => {
                          a.run();
                          nextNotice();
                        }}
                      >
                        {a.label} <ArrowRight size={11} />
                      </button>
                    ),
                )}
              </div>
            )}
          </div>
        )}
        <button
          ref={button}
          className="bot-button relative grid h-16 w-16 touch-none select-none place-items-center rounded-full"
          aria-label="Session bot"
          aria-expanded={open}
          // Only while it is about the text there now (the brief isn't read again while the card is closed).
          title={[needTitle, (briefSql === sql && greeting) || "What I know about this session", DRAG_HINT].filter(Boolean).join("\n")}
          onPointerDown={pointerDown}
          onClick={click}
          onAnimationEnd={(e) => e.animationName === "bot-hop" && setHopping(false)}
        >
          <BotFigure ref={figure} kind={kind} pack={pack} mood={mood} size={SIZE} className={hopping ? "is-hop" : ""} act={act?.name} label={act?.label} gear={gear} need={need.length > 0} />
        </button>
      </div>
      {burst && <Burst key={burst.n} from={burst.from} effect={look.effect} onDone={endBurst} />}
    </>
  );
}
