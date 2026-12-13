// The session bot's look and motion: which character it is (setting
// `session_bot_look`), its mood, and the way back to its corner after the
// user drags it away. Pure functions; SessionBot.tsx plays them.

export const BOT_KINDS = ["brainy", "nova", "mochi", "bolt", "dibi"] as const;
export type BotKind = (typeof BOT_KINDS)[number];
/** A character from a bot pack the user added (lib/botPack.ts): `custom:<pack id>`. */
export type CustomKind = `custom:${string}`;
export type BotId = BotKind | CustomKind;
/** A character, or a new one each time the app starts. */
export type BotChoice = BotId | "random";

/** How a character comes home after a drag. */
export interface BotMoves {
  /** From high up: a parachute, or the jets under the bot. */
  down: "chute" | "jet";
  /** Along the floor near the corner. */
  floor: "run" | "hop" | "roll";
}

/** The built-in characters' moves: Bolt comes down on its jets, Mochi hops and Nova rolls. */
export function movesOf(kind: BotKind): BotMoves {
  return { down: kind === "bolt" ? "jet" : "chute", floor: kind === "mochi" ? "hop" : kind === "nova" ? "roll" : "run" };
}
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

export const isKind = (v: unknown): v is BotKind => typeof v === "string" && (BOT_KINDS as readonly string[]).includes(v);
export const isCustomKind = (v: unknown): v is CustomKind => typeof v === "string" && /^custom:[a-z0-9][a-z0-9-]{0,31}$/.test(v);

/** The saved setting, with anything unknown or missing at its default. */
export function parseBotLook(v: unknown): BotLook {
  const o = v && typeof v === "object" ? (v as Record<string, unknown>) : {};
  return {
    character: o.character === "random" || isKind(o.character) || isCustomKind(o.character) ? o.character : DEFAULT_BOT_LOOK.character,
    effect: typeof o.effect === "string" && (BOT_EFFECTS as readonly string[]).includes(o.effect) ? (o.effect as BotEffect) : DEFAULT_BOT_LOOK.effect,
    tips: typeof o.tips === "boolean" ? o.tips : DEFAULT_BOT_LOOK.tips,
  };
}

/**
 * The character to draw: the chosen one, or one picked by `random` (0..1)
 * among the built-in ones and the packs in `customs`. A chosen pack that was
 * deleted counts as random.
 */
export function botKind(choice: BotChoice, random: number, customs: readonly CustomKind[] = []): BotId {
  if (isKind(choice)) return choice;
  if (choice !== "random" && customs.includes(choice)) return choice;
  const all: BotId[] = [...BOT_KINDS, ...customs];
  return all[Math.min(all.length - 1, Math.floor(random * all.length))];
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
 * One part of the way home. `chute` glides down to the corner under a
 * parachute and `jet` flies there on its jets (Bolt). Near the floor, `fall`
 * drops, then `run`, `hop` (Mochi) or `roll` (Nova) cross the floor; far
 * from the corner, `ignite` lights jets under the bot (sparks first) and
 * `fly` lets them push it home, like Iron Man's boots.
 * `land` squashes in place.
 */
export interface Leg {
  mode: "fall" | "chute" | "jet" | "land" | "run" | "hop" | "roll" | "ignite" | "fly";
  from: Pt;
  to: Pt;
  ms: number;
}

/** Higher than this above the floor, the bot comes down by parachute (or jets) instead of dropping. */
export const CHUTE_ABOVE = 90;
/** Farther than this from the corner along the floor, the bot flies home on its jets instead of running. */
export const FLY_AFTER = 260;
const clamp = (v: number, lo: number, hi: number) => Math.min(hi, Math.max(lo, v));
const HOME: Pt = { x: 0, y: 0 };

/**
 * The way back to the corner from where the user let go: from high up
 * straight to the corner by parachute (or jets); near the floor and far away
 * on the jets under it; otherwise down to the floor and along it (running,
 * hopping or rolling). `how` is a built-in character or a pack's moves.
 */
export function returnPath(from: Pt, how: BotKind | BotMoves): Leg[] {
  const moves = typeof how === "string" ? movesOf(how) : how;
  const up = -from.y;
  const across = Math.abs(from.x);
  const dist = Math.hypot(from.x, from.y);
  if (dist <= 4 || (up <= 4 && across <= 4)) return [];
  if (up > CHUTE_ABOVE) {
    const jet = moves.down === "jet";
    return [
      { mode: jet ? "jet" : "chute", from, to: HOME, ms: Math.round(clamp((dist / (jet ? 260 : 120)) * 1000, 700, 3200)) },
      { mode: "land", from: HOME, to: HOME, ms: 320 },
    ];
  }
  if (across > FLY_AFTER) {
    return [
      { mode: "ignite", from, to: from, ms: 750 },
      { mode: "fly", from, to: HOME, ms: Math.round(clamp((dist / 650) * 1000, 600, 1600)) },
      { mode: "land", from: HOME, to: HOME, ms: 320 },
    ];
  }
  const legs: Leg[] = [];
  const floor: Pt = { x: from.x, y: 0 };
  if (up > 4) {
    legs.push({ mode: "fall", from, to: floor, ms: Math.round(clamp(Math.sqrt(up) * 38, 160, 420)) });
    legs.push({ mode: "land", from: floor, to: floor, ms: 260 });
  }
  if (across > 4) {
    const mode = moves.floor;
    const speed = mode === "hop" ? 230 : mode === "roll" ? 320 : 300;
    legs.push({ mode, from: floor, to: HOME, ms: Math.round(clamp((across / speed) * 1000, 300, 2600)) });
  }
  return legs;
}

/** The arc the bot flies: up first, then down into the corner (a quadratic curve through this control point). */
export function flyArc(leg: Pick<Leg, "from" | "to">): Pt {
  const lift = clamp(Math.hypot(leg.to.x - leg.from.x, leg.to.y - leg.from.y) * 0.25, 40, 140);
  return { x: (leg.from.x + leg.to.x) / 2, y: Math.min(leg.from.y, leg.to.y) - lift };
}

/**
 * The pose `t` (0..1) through a leg: where the bot is, for a roll how far it
 * has turned, and in flight how far it leans into the way it flies (degrees,
 * clockwise: positive flying right). It leans less while climbing and more
 * while diving, and stands upright to take off and to land.
 */
export function legAt(leg: Leg, t: number): Pt & { spin: number; tilt: number } {
  const k = clamp(t, 0, 1);
  const lerp = (a: number, b: number, e: number) => a + (b - a) * e;
  const at = (x: number, y: number, spin = 0, tilt = 0) => ({ x, y, spin, tilt });
  const inOut = k < 0.5 ? 2 * k * k : 1 - Math.pow(-2 * k + 2, 2) / 2;
  switch (leg.mode) {
    case "fall": {
      const e = k * k; // gravity
      return at(leg.from.x, lerp(leg.from.y, leg.to.y, e));
    }
    case "chute": {
      // Slows near the corner; drifts side to side under the canopy, less and less, to land right in it.
      const e = 1 - (1 - k) * (1 - k) * 0.6 - (1 - k) * 0.4;
      return at(lerp(leg.from.x, leg.to.x, e) + Math.sin(k * Math.PI * 3) * 12 * (1 - k), lerp(leg.from.y, leg.to.y, e));
    }
    case "jet":
      return at(lerp(leg.from.x, leg.to.x, inOut), lerp(leg.from.y, leg.to.y, inOut));
    case "land":
      return at(leg.to.x, leg.to.y);
    case "ignite":
      // Shakes as the engine starts (still at both ends).
      return at(leg.from.x + Math.sin(k * 70) * 2 * Math.sin(k * Math.PI), leg.from.y);
    case "fly": {
      const c = flyArc(leg);
      const e = inOut;
      const u = 1 - e;
      const x = u * u * leg.from.x + 2 * u * e * c.x + e * e * leg.to.x;
      const y = u * u * leg.from.y + 2 * u * e * c.y + e * e * leg.to.y;
      const dx = 2 * u * (c.x - leg.from.x) + 2 * e * (leg.to.x - c.x);
      const dy = 2 * u * (c.y - leg.from.y) + 2 * e * (leg.to.y - c.y);
      const climb = (Math.atan2(dy, Math.abs(dx)) * 180) / Math.PI; // < 0 going up
      const upright = Math.min(1, k * 5, (1 - k) * 5);
      const lean = clamp(22 + climb * 0.5, 8, 40) * upright * (dx >= 0 ? 1 : -1);
      return at(x, y, 0, lean);
    }
    case "run": {
      const e = k < 0.15 ? (k / 0.15) * 0.1 : 0.1 + ((k - 0.15) / 0.85) * 0.9; // a short start, then a steady run
      return at(lerp(leg.from.x, leg.to.x, e), 0);
    }
    case "hop": {
      const hops = Math.max(1, Math.round(Math.abs(leg.to.x - leg.from.x) / 70));
      return at(lerp(leg.from.x, leg.to.x, k), -Math.abs(Math.sin(k * Math.PI * hops)) * 16);
    }
    case "roll": {
      const e = 1 - Math.pow(1 - k, 2);
      const x = lerp(leg.from.x, leg.to.x, e);
      // Rolling without slipping: the turn follows the distance (radius ~24 px).
      return at(x, 0, ((x - leg.from.x) / 24) * (180 / Math.PI));
    }
  }
}

/** Where a drag may put the bot: inside its area, `margin` from the edges (no limit while the area has no size). */
export function clampDrag(p: Pt, area: { width: number; height: number }, size: number, margin: number): Pt {
  const minX = area.width ? Math.min(0, -(area.width - size - 2 * margin)) : -Infinity;
  const minY = area.height ? Math.min(0, -(area.height - size - 2 * margin)) : -Infinity;
  return { x: clamp(p.x, minX, margin), y: clamp(p.y, minY, margin) };
}
