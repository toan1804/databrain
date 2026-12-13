// The session bot's look and motion: which character it is (setting
// `session_bot_look`), its mood, and the way back to its corner after the
// user drags it away. Pure functions; SessionBot.tsx plays them.

export const BOT_KINDS = ["brainy", "nova", "mochi", "bolt", "dibi"] as const;
export type BotKind = (typeof BOT_KINDS)[number];
/** A character, or a new one each time the app starts. */
export type BotChoice = BotKind | "random";
export const BOT_EFFECTS = ["sparkles", "confetti", "ripple", "none"] as const;
export type BotEffect = (typeof BOT_EFFECTS)[number];

export interface BotLook {
  character: BotChoice;
  /** What flies out when the bot is clicked. */
  effect: BotEffect;
  /** A speech bubble next to the bot when the last run failed. */
  tips: boolean;
}

export const DEFAULT_BOT_LOOK: BotLook = { character: "random", effect: "sparkles", tips: true };

export const BOT_NAMES: Record<BotKind, { name: string; what: string }> = {
  brainy: { name: "Brainy", what: "a brain on little feet" },
  nova: { name: "Nova", what: "a glowing orb" },
  mochi: { name: "Mochi", what: "a jelly" },
  bolt: { name: "Bolt", what: "a robot" },
  dibi: { name: "Dibi", what: "a little database" },
};

const isKind = (v: unknown): v is BotKind => typeof v === "string" && (BOT_KINDS as readonly string[]).includes(v);

/** The saved setting, with anything unknown or missing at its default. */
export function parseBotLook(v: unknown): BotLook {
  const o = v && typeof v === "object" ? (v as Record<string, unknown>) : {};
  return {
    character: o.character === "random" || isKind(o.character) ? o.character : DEFAULT_BOT_LOOK.character,
    effect: typeof o.effect === "string" && (BOT_EFFECTS as readonly string[]).includes(o.effect) ? (o.effect as BotEffect) : DEFAULT_BOT_LOOK.effect,
    tips: typeof o.tips === "boolean" ? o.tips : DEFAULT_BOT_LOOK.tips,
  };
}

/** The character to draw: the chosen one, or one picked by `random` (0..1). */
export function botKind(choice: BotChoice, random: number): BotKind {
  if (choice !== "random") return choice;
  return BOT_KINDS[Math.min(BOT_KINDS.length - 1, Math.floor(random * BOT_KINDS.length))];
}

export type BotMood = "idle" | "think" | "alert" | "happy" | "sleep" | "drag";

/** What the bot looks like now: being dragged, then a short cheer, then a run in progress, then asleep, then a failed last run. */
export function botMood(s: { dragging: boolean; cheering: boolean; running: boolean; asleep: boolean; failed: boolean }): BotMood {
  if (s.dragging) return "drag";
  if (s.cheering) return "happy";
  if (s.running) return "think";
  if (s.asleep) return "sleep";
  if (s.failed) return "alert";
  return "idle";
}

/** A point relative to the bot's corner (px; left and up are negative). */
export interface Pt {
  x: number;
  y: number;
}

/**
 * One part of the way home. `fall` drops, `chute` floats down under a
 * parachute, `jet` flies down on rockets (Bolt), `land` squashes in place,
 * `run`, `hop` (Mochi) and `roll` (Nova) cross the floor.
 */
export interface Leg {
  mode: "fall" | "chute" | "jet" | "land" | "run" | "hop" | "roll";
  from: Pt;
  to: Pt;
  ms: number;
}

/** Higher than this above the floor, the bot comes down by parachute (or rockets) instead of dropping. */
export const CHUTE_ABOVE = 90;
const clamp = (v: number, lo: number, hi: number) => Math.min(hi, Math.max(lo, v));

/** The way back to the corner from where the user let go: down to the floor first, then along it. */
export function returnPath(from: Pt, kind: BotKind): Leg[] {
  const legs: Leg[] = [];
  const floor: Pt = { x: from.x, y: 0 };
  const up = -from.y;
  if (up > CHUTE_ABOVE) {
    const jet = kind === "bolt";
    legs.push({ mode: jet ? "jet" : "chute", from, to: floor, ms: Math.round(clamp((up / (jet ? 260 : 120)) * 1000, 700, 3200)) });
    legs.push({ mode: "land", from: floor, to: floor, ms: 320 });
  } else if (up > 4) {
    legs.push({ mode: "fall", from, to: floor, ms: Math.round(clamp(Math.sqrt(up) * 38, 160, 420)) });
    legs.push({ mode: "land", from: floor, to: floor, ms: 260 });
  }
  const across = Math.abs(from.x);
  if (across > 4) {
    const mode = kind === "mochi" ? "hop" : kind === "nova" ? "roll" : "run";
    const speed = mode === "hop" ? 230 : mode === "roll" ? 320 : 300;
    legs.push({ mode, from: floor, to: { x: 0, y: 0 }, ms: Math.round(clamp((across / speed) * 1000, 300, 2600)) });
  }
  return legs;
}

/** The pose `t` (0..1) through a leg: where the bot is, and for a roll how far it has turned (degrees). */
export function legAt(leg: Leg, t: number): Pt & { spin: number } {
  const k = clamp(t, 0, 1);
  const lerp = (a: number, b: number, e: number) => a + (b - a) * e;
  switch (leg.mode) {
    case "fall": {
      const e = k * k; // gravity
      return { x: leg.from.x, y: lerp(leg.from.y, leg.to.y, e), spin: 0 };
    }
    case "chute": {
      // Slows near the floor; drifts side to side under the canopy.
      const e = 1 - (1 - k) * (1 - k) * 0.6 - (1 - k) * 0.4;
      return { x: leg.from.x + Math.sin(k * Math.PI * 3) * 10 * (1 - k), y: lerp(leg.from.y, leg.to.y, e), spin: 0 };
    }
    case "jet": {
      const e = k < 0.5 ? 2 * k * k : 1 - Math.pow(-2 * k + 2, 2) / 2;
      return { x: leg.from.x, y: lerp(leg.from.y, leg.to.y, e), spin: 0 };
    }
    case "land":
      return { ...leg.to, spin: 0 };
    case "run": {
      const e = k < 0.15 ? (k / 0.15) * 0.1 : 0.1 + ((k - 0.15) / 0.85) * 0.9; // a short start, then a steady run
      return { x: lerp(leg.from.x, leg.to.x, e), y: 0, spin: 0 };
    }
    case "hop": {
      const hops = Math.max(1, Math.round(Math.abs(leg.to.x - leg.from.x) / 70));
      return { x: lerp(leg.from.x, leg.to.x, k), y: -Math.abs(Math.sin(k * Math.PI * hops)) * 16, spin: 0 };
    }
    case "roll": {
      const e = 1 - Math.pow(1 - k, 2);
      const x = lerp(leg.from.x, leg.to.x, e);
      // Rolling without slipping: the turn follows the distance (radius ~24 px).
      return { x, y: 0, spin: ((x - leg.from.x) / 24) * (180 / Math.PI) };
    }
  }
}

/** Where a drag may put the bot: inside its area, `margin` from the edges (no limit while the area has no size). */
export function clampDrag(p: Pt, area: { width: number; height: number }, size: number, margin: number): Pt {
  const minX = area.width ? Math.min(0, -(area.width - size - 2 * margin)) : -Infinity;
  const minY = area.height ? Math.min(0, -(area.height - size - 2 * margin)) : -Infinity;
  return { x: clamp(p.x, minX, margin), y: clamp(p.y, minY, margin) };
}
