import { useEffect, useRef, useState, type CSSProperties } from "react";
import { AlertTriangle } from "lucide-react";
import type { BotPack } from "../lib/botPack";
import type { BotAct, BotId, BotMood, BotWay, LegMode, Wall } from "../lib/botMotion";
import { BotFigure, type BotGear } from "./BotCharacter";

const MOODS: [BotMood, string][] = [
  ["idle", "Idle"],
  ["think", "Thinking"],
  ["alert", "Run failed"],
  ["happy", "Happy"],
  ["sleep", "Sleepy"],
  ["drag", "Carried"],
];

const ACTS: [BotAct, string][] = [
  ["yawn", "Yawn"],
  ["stretch", "Stretch"],
  ["sneeze", "Sneeze"],
  ["fly", "Fly"],
  ["fish", "Fishing"],
  ["coffee", "Coffee"],
  ["book", "Reading"],
  ["juggle", "Juggling"],
  ["wait", "Long run"],
  ["boom", "Failed run"],
  ["dance", "Run worked"],
  ["lift", "Big result"],
  ["parcel", "Export done"],
  ["grumpy", "Grumpy"],
  ["shy", "Shy"],
];

type Move = "" | LegMode;

/**
 * The moves of the other ways home a pack can get, and after a drag: the
 * way each belongs to and what it draws around the bot (the rope and the
 * slingshot's band are left out: they reach across the editor area).
 */
const TRICKS: { move: LegMode; label: string; way?: BotWay; gear?: BotGear; wall?: Wall }[] = [
  { move: "swing", label: "Swinging", way: "hook" },
  { move: "vanish", label: "Teleport out", way: "teleport", gear: "warp" },
  { move: "appear", label: "Teleport in", way: "teleport", gear: "warp" },
  { move: "fling", label: "Slingshot", way: "sling" },
  { move: "skate", label: "Skating", way: "skate", gear: "board" },
  { move: "dig", label: "Digging", way: "dig", gear: "dirt" },
  { move: "emerge", label: "Coming up", way: "dig", gear: "dirt" },
  { move: "glide", label: "Paper plane", way: "plane", gear: "plane" },
  { move: "balloon", label: "Balloon", way: "balloon", gear: "balloon" },
  { move: "burst", label: "Pop", way: "balloon", gear: "balloon" },
  { move: "slide", label: "Belly slide", way: "slide" },
  { move: "getup", label: "Getting up", way: "slide" },
  { move: "thrown", label: "Thrown" },
  { move: "splat", label: "Splat", wall: "right" },
  { move: "dizzy", label: "Dizzy", gear: "stars" },
  { move: "hang", label: "Hanging", gear: "hands" },
];

/** The format, for people making bots (the app has no copy of the docs). */
export const BOT_PACKS_DOC = "https://github.com/toan1804/databrain/blob/main/docs/BOT_PACKS.md";
const reducedMotion = () => !!window.matchMedia?.("(prefers-reduced-motion: reduce)").matches;

/** The moves a character makes on its way home, in order, with what to call them. */
function movesFor(pack?: BotPack): [Move, string][] {
  const down = pack?.moves.down ?? "chute";
  const floor = pack?.moves.floor ?? "run";
  return [
    ["", "Still"],
    [down, down === "jet" ? "Jets down" : "Parachute"],
    ["ignite", "Lighting the jets"],
    ["fly", "Flying"],
    ["fall", "Falling"],
    ["land", "Landing"],
    [floor, floor === "hop" ? "Hop" : floor === "roll" ? "Roll" : "Run"],
  ];
}

const chip = (on: boolean) =>
  `rounded-full border px-2 py-0.5 text-[11px] transition ${on ? "border-accent bg-accent text-[var(--accent-fg)]" : "border-line text-muted hover:border-muted hover:text-fg"}`;

/**
 * A character in every mood and every move of its way home, played in
 * place: what a pack looks like before it is saved.
 */
export function BotPreview({ kind, pack, size = 96 }: { kind: BotId; pack?: BotPack; size?: number }) {
  const [mood, setMood] = useState<BotMood>("idle");
  const [move, setMove] = useState<Move>("");
  /** The act shown, and how many were asked for (a new figure each, so it plays again). */
  const [act, setAct] = useState<BotAct | null>(null);
  const [acts, setActs] = useState(0);
  /** Clicks so far (a new figure each, so the hop plays again), and whether one is playing. */
  const [hop, setHop] = useState(0);
  const [hopping, setHopping] = useState(false);
  const stage = useRef<HTMLDivElement>(null);
  const figure = useRef<HTMLDivElement>(null);
  const trick = TRICKS.find((t) => t.move === move);
  // The figure says its move too (packs see their own figure only).
  useEffect(() => {
    const f = figure.current;
    if (!f) return;
    if (move) f.dataset.move = move;
    else delete f.dataset.move;
  }, [move, kind, pack, hop, acts]);
  // A hop goes up and down and a roll turns: played here, like on the way home.
  useEffect(() => {
    const s = stage.current;
    if (!s || (move !== "hop" && move !== "roll") || reducedMotion()) return;
    let t = 0;
    const timer = setInterval(() => {
      t += 1;
      if (move === "hop") s.style.setProperty("--bot-preview-y", `${-Math.abs(Math.sin(t / 6)) * 14}px`);
      else s.style.setProperty("--bot-spin", `${(t * 9) % 360}deg`);
    }, 30);
    return () => {
      clearInterval(timer);
      s.style.removeProperty("--bot-preview-y");
      s.style.removeProperty("--bot-spin");
    };
  }, [move]);
  return (
    <div className="flex flex-col gap-2">
      <div
        className="grid h-[170px] place-items-center overflow-hidden rounded-lg border border-line"
        style={{ background: "radial-gradient(circle at 50% 60%, color-mix(in srgb, var(--accent) 14%, transparent), transparent 60%), var(--panel-2)" }}
      >
        <div
          ref={stage}
          className="bot-dock relative"
          data-move={move || undefined}
          data-way={trick?.way}
          data-wall={trick?.wall}
          data-dir="right"
          data-testid="bot-preview"
          // Lower under a balloon, so it fits in the box.
          style={{ "--bot-tilt": "20deg", translate: trick?.gear === "balloon" ? "0 30px" : "0 var(--bot-preview-y, 0)" } as CSSProperties}
        >
          <div onAnimationEnd={(e) => e.animationName === "bot-hop" && setHopping(false)}>
            <BotFigure
              key={`${hop}-${acts}`}
              ref={figure}
              kind={kind}
              pack={pack}
              mood={mood}
              size={size}
              className={hopping ? "is-hop" : ""}
              act={act}
              label={act === "lift" ? "12,345 rows" : undefined}
              gear={trick?.gear ? [trick.gear] : undefined}
            />
          </div>
        </div>
      </div>
      <div className="flex flex-wrap items-center gap-1" role="group" aria-label="Mood">
        <span className="w-12 text-[11px] text-muted">Mood</span>
        {MOODS.map(([m, label]) => (
          <button key={m} className={chip(mood === m)} aria-pressed={mood === m} onClick={() => setMood(m)}>
            {label}
          </button>
        ))}
        <button
          className={chip(false)}
          onClick={() => {
            setHop((n) => n + 1);
            setHopping(true);
          }}
        >
          Click
        </button>
      </div>
      <div className="flex flex-wrap items-center gap-1" role="group" aria-label="Way home">
        <span className="w-12 text-[11px] text-muted">Moves</span>
        {movesFor(pack).map(([m, label]) => (
          <button key={label} className={chip(move === m)} aria-pressed={move === m} onClick={() => setMove(m)}>
            {label}
          </button>
        ))}
      </div>
      <div className="flex flex-wrap items-center gap-1" role="group" aria-label="Tricks">
        <span className="w-12 text-[11px] text-muted">Tricks</span>
        {TRICKS.map((t) => (
          <button key={t.move} className={chip(move === t.move)} aria-pressed={move === t.move} onClick={() => setMove(t.move)}>
            {t.label}
          </button>
        ))}
      </div>
      <div className="flex flex-wrap items-center gap-1" role="group" aria-label="Acts">
        <span className="w-12 text-[11px] text-muted">Acts</span>
        <button className={chip(act === null)} aria-pressed={act === null} onClick={() => setAct(null)}>
          None
        </button>
        {ACTS.map(([a, label]) => (
          <button
            key={a}
            className={chip(act === a)}
            aria-pressed={act === a}
            onClick={() => {
              setAct(a);
              setActs((n) => n + 1);
            }}
          >
            {label}
          </button>
        ))}
      </div>
    </div>
  );
}

/** What the check took out of a pack, said plainly before it is saved. */
export function RemovedList({ removed }: { removed: string[] }) {
  if (!removed.length) return null;
  return (
    <div className="rounded-lg border border-warning/40 bg-warning/10 px-3 py-2 text-[12px]" role="note">
      <p className="flex items-center gap-1.5 font-medium text-warning">
        <AlertTriangle size={13} /> DataBrain took {removed.length === 1 ? "this" : `these ${removed.length}`} out of the bot
      </p>
      <p className="mt-0.5 text-muted">A bot can only draw and animate itself; nothing in it may run, load a file or reach the rest of the app.</p>
      <ul className="mt-1 max-h-24 list-disc space-y-0.5 overflow-auto pl-5 font-mono text-[11px]">
        {removed.map((r) => (
          <li key={r}>{r}</li>
        ))}
      </ul>
    </div>
  );
}
