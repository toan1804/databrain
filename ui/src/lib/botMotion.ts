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
  /** How it comes home after a drag: one way, or a different fitting one each time. */
  way: WayChoice;
  /** Little acts while idle, reactions to runs and exports, and to being shaken, thrown or hung on an edge. */
  tricks: boolean;
  /** A bubble when work out of sight ends: a job run, an export, a load, a query in another tab (lib/botNotices.ts). */
  notices: boolean;
}

export const DEFAULT_BOT_LOOK: BotLook = { character: "random", effect: "sparkles", tips: true, way: "random", tricks: true, notices: true };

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
    way: o.way === "random" || (BOT_WAYS as readonly unknown[]).includes(o.way) ? (o.way as WayChoice) : DEFAULT_BOT_LOOK.way,
    tricks: typeof o.tricks === "boolean" ? o.tricks : DEFAULT_BOT_LOOK.tricks,
    notices: typeof o.notices === "boolean" ? o.notices : DEFAULT_BOT_LOOK.notices,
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
 * `land` squashes in place and wobbles like a jelly.
 *
 * The other ways (BOT_WAYS) have their own parts: `aim`, `reel` and `swing`
 * (a grappling hook, `via` its anchor); `vanish` and `appear` (teleport);
 * `pull` and `fling` (a slingshot at `via`); `skate`; `dig`, `tunnel` and
 * `emerge`; `fold`, `glide` and `unfold` (a paper plane); `balloon` and
 * `burst`; `slide` and `getup` (on its belly); `float` (Brainy);
 * `sink` and `rise` (Nova's portals); `reach` and `snap` (Mochi stretching
 * to `via`, then coming after it); `drive` (Bolt as a car); `tip`, `barrel`
 * and `stand` (Dibi rolling on its side). After a drag: `thrown` and
 * `splat` (against `wall`), `dizzy` and `hang` (from the top edge).
 */
export type LegMode =
  | "fall"
  | "chute"
  | "jet"
  | "land"
  | "run"
  | "hop"
  | "roll"
  | "ignite"
  | "fly"
  | "aim"
  | "reel"
  | "swing"
  | "vanish"
  | "appear"
  | "pull"
  | "fling"
  | "skate"
  | "dig"
  | "tunnel"
  | "emerge"
  | "fold"
  | "glide"
  | "unfold"
  | "balloon"
  | "burst"
  | "slide"
  | "getup"
  | "float"
  | "sink"
  | "rise"
  | "reach"
  | "snap"
  | "drive"
  | "tip"
  | "barrel"
  | "stand"
  | "thrown"
  | "splat"
  | "dizzy"
  | "hang";
export type Wall = "left" | "top" | "right" | "bottom";
export interface Leg {
  mode: LegMode;
  from: Pt;
  to: Pt;
  ms: number;
  /** The hook's anchor, the slingshot, or where Mochi stretches to. */
  via?: Pt;
  /** The edge a thrown bot hits. */
  wall?: Wall;
}

/** Ways home after a drag. `classic` is the parachute, the jets or a run; the last five are one character's own. */
export const BOT_WAYS = ["classic", "hook", "teleport", "sling", "skate", "dig", "plane", "balloon", "slide", "float", "portal", "stretch", "drive", "barrel"] as const;
export type BotWay = (typeof BOT_WAYS)[number];
/** A way, or a different one that fits each time. */
export type WayChoice = BotWay | "random";

export const WAY_NAMES: Record<BotWay, string> = {
  classic: "Parachute, jets or a run",
  hook: "Grappling hook",
  teleport: "Teleport",
  sling: "Slingshot",
  skate: "Skateboard",
  dig: "Dig like a mole",
  plane: "Paper plane",
  balloon: "Balloon",
  slide: "Belly slide",
  float: "Telekinesis (Brainy)",
  portal: "Portal (Nova)",
  stretch: "Stretch (Mochi)",
  drive: "Car (Bolt)",
  barrel: "Barrel roll (Dibi)",
};
/** The ways only one character has. */
export const OWN_WAY: Partial<Record<BotWay, BotKind>> = { float: "brainy", portal: "nova", stretch: "mochi", drive: "bolt", barrel: "dibi" };

/** Higher than this above the floor, the bot comes down by parachute (or jets) instead of dropping. */
export const CHUTE_ABOVE = 90;
/** Farther than this from the corner along the floor, the bot flies home on its jets instead of running. */
export const FLY_AFTER = 260;
/** The bot's size (px) that Mochi's stretch is measured in. */
export const BOT_SIZE = 56;
const clamp = (v: number, lo: number, hi: number) => Math.min(hi, Math.max(lo, v));
const HOME: Pt = { x: 0, y: 0 };
const ms = (px: number, perSecond: number, lo: number, hi: number) => Math.round(clamp((px / perSecond) * 1000, lo, hi));

/** Where the bot starts home from: high up, far along the floor, or near the corner. */
type Zone = "high" | "far" | "near";
function zoneOf(from: Pt): Zone {
  if (-from.y > CHUTE_ABOVE) return "high";
  return Math.abs(from.x) > FLY_AFTER ? "far" : "near";
}
/** Ways that cross the floor need some floor to cross. */
const FLOOR_WAYS: readonly BotWay[] = ["sling", "skate", "dig", "slide", "stretch", "drive", "barrel"];
const FITS: Record<BotWay, readonly Zone[]> = {
  classic: ["high", "far", "near"],
  hook: ["high", "far", "near"],
  teleport: ["high", "far", "near"],
  sling: ["far", "near"],
  skate: ["far", "near"],
  dig: ["far", "near"],
  plane: ["high", "far"],
  balloon: ["high"],
  slide: ["far", "near"],
  float: ["high", "far", "near"],
  portal: ["high", "far", "near"],
  stretch: ["far", "near"],
  drive: ["far", "near"],
  barrel: ["far", "near"],
};

/**
 * The ways home that fit starting at `from`, for `kind` (a character's own
 * way only for it). `ceiling`: how far above the corner the hook's anchor
 * can be (px, the editor area's top edge); farther across than that, its
 * rope can't reach the corner.
 */
export function waysFor(from: Pt, kind: BotId, ceiling = Infinity): BotWay[] {
  const zone = zoneOf(from);
  const across = Math.abs(from.x);
  return BOT_WAYS.filter((w) => {
    if (!FITS[w].includes(zone)) return false;
    if (OWN_WAY[w] && OWN_WAY[w] !== kind) return false;
    if (FLOOR_WAYS.includes(w) && across < 60) return false;
    // The rope swings it down from above the corner: it has to be at least as far across as up.
    if (w === "hook" && (across < 120 || across < -from.y || across > ceiling)) return false;
    return true;
  });
}

/**
 * The way home this time: the chosen one when it fits (else the classic
 * one), or for `random` (`random` 0..1) one of those that fit, a
 * character's own way three times as likely and the classic one twice.
 */
export function pickWay(choice: WayChoice, from: Pt, kind: BotId, random: number, ceiling = Infinity): BotWay {
  const fit = waysFor(from, kind, ceiling);
  if (choice !== "random") return fit.includes(choice) ? choice : "classic";
  const bag = fit.flatMap((w) => Array<BotWay>(w === "classic" ? 2 : OWN_WAY[w] ? 3 : 1).fill(w));
  return bag[Math.min(bag.length - 1, Math.floor(clamp(random, 0, 1) * bag.length))];
}

/** Down to the floor first (a drop and a squash) when off it. */
function toFloor(from: Pt): { legs: Leg[]; floor: Pt } {
  const floor: Pt = { x: from.x, y: 0 };
  const up = -from.y;
  if (up <= 4) return { legs: [], floor };
  return {
    legs: [
      { mode: "fall", from, to: floor, ms: Math.round(clamp(Math.sqrt(up) * 38, 160, 420)) },
      { mode: "land", from: floor, to: floor, ms: LAND_MS },
    ],
    floor,
  };
}
const LAND_MS = 480;

/**
 * The hook's anchor: straight above the corner, as high as makes the swing
 * end there at the bottom of its arc (a pendulum through `from`). Off the
 * floor first: on the floor the rope would have to be endless.
 */
export function hookAnchor(from: Pt): Pt {
  const y = Math.min(from.y, -60);
  return { x: 0, y: -Math.round((from.x * from.x + y * y) / (2 * -y)) };
}

/** Another way home (pickWay), from where the user let go; `ceiling` as in {@link waysFor}. */
function wayPath(from: Pt, way: Exclude<BotWay, "classic">, ceiling: number): Leg[] {
  const dist = Math.hypot(from.x, from.y);
  const across = Math.abs(from.x);
  switch (way) {
    case "hook": {
      // Yanked up on the rope first when low (a swing from the floor would be flat), then a pendulum swing into the corner.
      const lift = Math.round(Math.min(across * 0.6, 200));
      let start: Pt = -from.y >= lift ? from : { x: from.x, y: -lift };
      let via = hookAnchor(start);
      if (-via.y > ceiling) {
        // The anchor would be above the editor area (the claw catching nothing): it hooks
        // the top edge instead, and the bot is reeled up to where that rope reaches the corner.
        const r = Math.max(ceiling, across);
        via = { x: 0, y: -Math.round(r) };
        start = { x: from.x, y: -Math.round(r - Math.sqrt(r * r - across * across)) };
      }
      const r = -via.y;
      const arc = r * Math.abs(Math.atan2(start.y - via.y, start.x - via.x) - Math.PI / 2);
      const legs: Leg[] = [{ mode: "aim", from, to: from, ms: 420, via }];
      // Reeled up at about 700 px/s: 300 ms for the usual yank, longer when hooked high (capped).
      if (start !== from) legs.push({ mode: "reel", from, to: start, ms: ms(Math.abs(from.y - start.y), 700, 300, 900), via });
      legs.push({ mode: "swing", from: start, to: HOME, ms: ms(arc, 520, 700, 1800), via }, { mode: "land", from: HOME, to: HOME, ms: LAND_MS });
      return legs;
    }
    case "teleport":
      return [
        { mode: "vanish", from, to: from, ms: 560 },
        { mode: "appear", from: HOME, to: HOME, ms: 560 },
      ];
    case "sling": {
      // Back a little against the band (away from the corner), then flung in an arc with a somersault.
      const u = { x: from.x / dist, y: from.y / dist };
      const pulled = { x: Math.round(from.x + u.x * 44), y: Math.round(Math.min(0, from.y + u.y * 44)) };
      return [
        { mode: "pull", from, to: pulled, ms: 700, via: from },
        { mode: "fling", from: pulled, to: HOME, ms: ms(dist, 900, 450, 1100), via: from },
        { mode: "land", from: HOME, to: HOME, ms: LAND_MS },
      ];
    }
    case "skate": {
      const { legs, floor } = toFloor(from);
      return [...legs, { mode: "skate", from: floor, to: HOME, ms: ms(across, 480, 400, 2000) }, { mode: "land", from: HOME, to: HOME, ms: LAND_MS }];
    }
    case "dig": {
      const { legs, floor } = toFloor(from);
      return [
        ...legs,
        { mode: "dig", from: floor, to: floor, ms: 650 },
        { mode: "tunnel", from: floor, to: HOME, ms: ms(across, 360, 400, 2200) },
        { mode: "emerge", from: HOME, to: HOME, ms: 650 },
      ];
    }
    case "plane":
      return [
        { mode: "fold", from, to: from, ms: 380 },
        { mode: "glide", from, to: HOME, ms: ms(dist, 260, 1400, 3200) },
        { mode: "unfold", from: HOME, to: HOME, ms: 380 },
      ];
    case "balloon": {
      // Floats down to just above the corner, the balloon pops, and the bot drops in.
      const above: Pt = { x: 0, y: -48 };
      return [
        { mode: "balloon", from, to: above, ms: ms(Math.hypot(from.x - above.x, from.y - above.y), 110, 1200, 3200) },
        { mode: "burst", from: above, to: above, ms: 300 },
        { mode: "fall", from: above, to: HOME, ms: 260 },
        { mode: "land", from: HOME, to: HOME, ms: LAND_MS },
      ];
    }
    case "slide": {
      const { legs, floor } = toFloor(from);
      return [...legs, { mode: "slide", from: floor, to: HOME, ms: ms(across, 420, 450, 2200) }, { mode: "getup", from: floor, to: HOME, ms: 420 }];
    }
    case "float":
      return [
        { mode: "float", from, to: HOME, ms: ms(dist, 220, 900, 3000) },
        { mode: "land", from: HOME, to: HOME, ms: LAND_MS },
      ];
    case "portal":
      return [
        { mode: "sink", from, to: from, ms: 700 },
        { mode: "rise", from: HOME, to: HOME, ms: 700 },
      ];
    case "stretch": {
      // Mochi stretches along the floor until it touches the corner, then the rest of it comes after.
      const { legs, floor } = toFloor(from);
      return [...legs, { mode: "reach", from: floor, to: floor, ms: ms(across, 500, 500, 1200), via: HOME }, { mode: "snap", from: HOME, to: HOME, ms: 650, via: floor }];
    }
    case "drive": {
      const { legs, floor } = toFloor(from);
      return [...legs, { mode: "drive", from: floor, to: HOME, ms: ms(across, 520, 400, 1800) }, { mode: "land", from: HOME, to: HOME, ms: LAND_MS }];
    }
    case "barrel": {
      const { legs, floor } = toFloor(from);
      return [
        ...legs,
        { mode: "tip", from: floor, to: HOME, ms: 320 },
        { mode: "barrel", from: floor, to: HOME, ms: ms(across, 360, 400, 2400) },
        { mode: "stand", from: floor, to: HOME, ms: 360 },
      ];
    }
  }
}

/**
 * The way back to the corner from where the user let go. The classic way:
 * from high up straight to the corner by parachute (or jets); near the
 * floor and far away on the jets under it; otherwise down to the floor and
 * along it (running, hopping or rolling). `how` is a built-in character or a
 * pack's moves. Another `way` (pickWay) has its own parts (Leg).
 */
export function returnPath(from: Pt, how: BotKind | BotMoves, way: BotWay = "classic", ceiling = Infinity): Leg[] {
  const moves = typeof how === "string" ? movesOf(how) : how;
  const up = -from.y;
  const across = Math.abs(from.x);
  const dist = Math.hypot(from.x, from.y);
  if (dist <= 4 || (up <= 4 && across <= 4)) return [];
  if (way !== "classic") return wayPath(from, way, ceiling);
  if (up > CHUTE_ABOVE) {
    const jet = moves.down === "jet";
    return [
      { mode: jet ? "jet" : "chute", from, to: HOME, ms: Math.round(clamp((dist / (jet ? 260 : 120)) * 1000, 700, 3200)) },
      { mode: "land", from: HOME, to: HOME, ms: LAND_MS },
    ];
  }
  if (across > FLY_AFTER) {
    return [
      { mode: "ignite", from, to: from, ms: 750 },
      { mode: "fly", from, to: HOME, ms: Math.round(clamp((dist / 650) * 1000, 600, 1600)) },
      { mode: "land", from: HOME, to: HOME, ms: LAND_MS },
    ];
  }
  const { legs, floor } = toFloor(from);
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
 * The pose `t` (0..1) through a leg: where the bot is; for a roll (and the
 * wheels, a somersault or a tumble) how far it has turned; and how far it
 * leans (degrees, clockwise: in flight into the way it flies, on a rope
 * along it, on its belly or side 80 to 90). It leans less while climbing and
 * more while diving, and stands upright to take off and to land. `k` is how
 * far the leg's own animation is (0..1), and `stretch` how wide Mochi is
 * (1: as wide as it is).
 */
export function legAt(leg: Leg, t: number): Pt & { spin: number; tilt: number; k: number; stretch: number } {
  const k = clamp(t, 0, 1);
  const lerp = (a: number, b: number, e: number) => a + (b - a) * e;
  const at = (x: number, y: number, spin = 0, tilt = 0, stretch = 1) => ({ x, y, spin, tilt, k, stretch });
  const inOut = k < 0.5 ? 2 * k * k : 1 - Math.pow(-2 * k + 2, 2) / 2;
  const out = 1 - (1 - k) * (1 - k);
  const dir = leg.to.x >= leg.from.x ? 1 : -1;
  const upright = Math.min(1, k * 5, (1 - k) * 5);
  /** A quadratic curve from `from` to `to` through control point `c`, at `e`. */
  const curve = (c: Pt, e: number) => {
    const u = 1 - e;
    return { x: u * u * leg.from.x + 2 * u * e * c.x + e * e * leg.to.x, y: u * u * leg.from.y + 2 * u * e * c.y + e * e * leg.to.y };
  };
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
    case "thrown":
      return leg.mode === "jet"
        ? at(lerp(leg.from.x, leg.to.x, inOut), lerp(leg.from.y, leg.to.y, inOut))
        : // Flying straight at the edge, tumbling.
          at(lerp(leg.from.x, leg.to.x, k), lerp(leg.from.y, leg.to.y, k), 0, k * 540 * dir);
    case "land":
    case "dizzy":
    case "hang":
    case "splat":
    case "appear":
    case "rise":
    case "emerge":
    case "unfold":
      return at(leg.to.x, leg.to.y);
    case "ignite":
      // Shakes as the engine starts (still at both ends).
      return at(leg.from.x + Math.sin(k * 70) * 2 * Math.sin(k * Math.PI), leg.from.y);
    case "fly": {
      const c = flyArc(leg);
      const e = inOut;
      const u = 1 - e;
      const p = curve(c, e);
      const dx = 2 * u * (c.x - leg.from.x) + 2 * e * (leg.to.x - c.x);
      const dy = 2 * u * (c.y - leg.from.y) + 2 * e * (leg.to.y - c.y);
      const climb = (Math.atan2(dy, Math.abs(dx)) * 180) / Math.PI; // < 0 going up
      const lean = clamp(22 + climb * 0.5, 8, 40) * upright * (dx >= 0 ? 1 : -1);
      return at(p.x, p.y, 0, lean);
    }
    case "run": {
      const e = k < 0.15 ? (k / 0.15) * 0.1 : 0.1 + ((k - 0.15) / 0.85) * 0.9; // a short start, then a steady run
      return at(lerp(leg.from.x, leg.to.x, e), 0);
    }
    case "hop": {
      const hops = Math.max(1, Math.round(Math.abs(leg.to.x - leg.from.x) / 70));
      return at(lerp(leg.from.x, leg.to.x, k), -Math.abs(Math.sin(k * Math.PI * hops)) * 16);
    }
    case "roll":
    case "barrel": {
      const e = leg.mode === "roll" ? out : inOut;
      const x = lerp(leg.from.x, leg.to.x, e);
      // Rolling without slipping: the turn follows the distance (radius ~24 px).
      return at(x, 0, ((x - leg.from.x) / 24) * (180 / Math.PI), leg.mode === "barrel" ? 90 * dir : 0);
    }
    case "aim":
    case "vanish":
    case "sink":
    case "dig":
    case "fold":
      return at(leg.from.x, leg.from.y);
    case "reel":
      return at(lerp(leg.from.x, leg.to.x, out), lerp(leg.from.y, leg.to.y, out));
    case "swing": {
      // A pendulum around the anchor, faster on the way down; the body hangs along the rope.
      const v = leg.via ?? HOME;
      const a0 = Math.atan2(leg.from.y - v.y, leg.from.x - v.x);
      const a1 = Math.atan2(leg.to.y - v.y, leg.to.x - v.x);
      const r0 = Math.hypot(leg.from.x - v.x, leg.from.y - v.y);
      const r1 = Math.hypot(leg.to.x - v.x, leg.to.y - v.y);
      const e = k * k * (3 - 2 * k) * 0.4 + k * k * 0.6;
      const a = lerp(a0, a1, e);
      const r = lerp(r0, r1, e);
      const lean = ((a * 180) / Math.PI - 90) * Math.min(1, (1 - k) * 4);
      return at(v.x + Math.cos(a) * r, Math.min(0, v.y + Math.sin(a) * r), 0, lean);
    }
    case "pull": {
      // Back against the band, slowly, trembling at the end.
      const e = out;
      return at(lerp(leg.from.x, leg.to.x, e) + Math.sin(k * 90) * 1.2 * k, lerp(leg.from.y, leg.to.y, e));
    }
    case "fling": {
      const c = flyArc(leg);
      const p = curve(c, out);
      return at(p.x, p.y, 0, 360 * inOut * dir);
    }
    case "skate": {
      // Three kicks, gliding between them, then rolling in.
      const e = inOut * 0.85 + k * 0.15;
      return at(lerp(leg.from.x, leg.to.x, e), 0, 0, 6 * dir * upright);
    }
    case "tunnel":
      return at(lerp(leg.from.x, leg.to.x, inOut), 0);
    case "glide": {
      // A gentle arc with one loop the loop halfway, nose along the way it goes.
      const pos = (q: number) => {
        const b = q < 0.35 ? (q / 0.35) * 0.45 : q < 0.65 ? 0.45 + ((q - 0.35) / 0.3) * 0.1 : 0.55 + ((q - 0.65) / 0.35) * 0.45;
        const p = curve(flyArc(leg), b);
        if (q > 0.35 && q < 0.65) {
          const th = ((q - 0.35) / 0.3) * Math.PI * 2;
          p.x += 34 * Math.sin(th) * dir;
          p.y -= 34 * (1 - Math.cos(th));
        }
        return p;
      };
      const p = pos(k);
      const a = pos(Math.max(0, k - 0.01));
      const b2 = pos(Math.min(1, k + 0.01));
      const heading = (Math.atan2(b2.y - a.y, b2.x - a.x) * 180) / Math.PI;
      return at(p.x, p.y, 0, dir > 0 ? heading : heading - 180);
    }
    case "balloon": {
      const e = inOut;
      return at(lerp(leg.from.x, leg.to.x, e) + Math.sin(k * Math.PI * 4) * 10 * (1 - k), lerp(leg.from.y, leg.to.y, e), 0, Math.sin(k * Math.PI * 4) * 6 * (1 - k));
    }
    case "burst":
      return at(leg.from.x, leg.from.y + Math.sin(k * Math.PI) * -4);
    case "slide":
      // Dives on its belly and slides, slowing down.
      return at(lerp(leg.from.x, leg.to.x, 1 - Math.pow(1 - k, 2.4)), 0, 0, 80 * dir * Math.min(1, k / 0.12));
    case "getup":
      return at(leg.to.x, 0, 0, 80 * dir * (1 - out));
    case "float": {
      const c = { x: (leg.from.x + leg.to.x) / 2, y: Math.min(leg.from.y, leg.to.y) - 50 };
      const p = curve(c, inOut);
      return at(p.x, p.y + Math.sin(k * Math.PI * 4) * 4 * upright, 0, Math.sin(k * Math.PI * 2) * 5);
    }
    case "reach": {
      // Wider and wider until it touches `via`, a little past it, and back.
      const reach = Math.abs((leg.via ?? HOME).x - leg.from.x) / BOT_SIZE;
      const e = k < 0.8 ? out * 1.08 : 1.08 - ((k - 0.8) / 0.2) * 0.08;
      return at(leg.from.x, 0, 0, 0, 1 + reach * Math.min(1.08, e));
    }
    case "snap": {
      // The rest of it comes after, and it wobbles like a jelly.
      const reach = Math.abs((leg.via ?? HOME).x - leg.from.x) / BOT_SIZE;
      const e = k < 0.45 ? 1 - Math.pow(1 - k / 0.45, 2) : 1 + Math.sin(((k - 0.45) / 0.55) * Math.PI * 3) * 0.12 * (1 - k);
      return at(leg.to.x, 0, 0, 0, Math.max(0.8, 1 + reach * (1 - e)));
    }
    case "drive": {
      const e = inOut;
      const x = lerp(leg.from.x, leg.to.x, e);
      // Wheels of radius ~8 px; a bump now and then.
      return at(x, -Math.abs(Math.sin(k * Math.PI * 5)) * 2, ((x - leg.from.x) / 8) * (180 / Math.PI));
    }
    case "tip":
      return at(leg.from.x, 0, 0, 90 * dir * out);
    case "stand":
      return at(leg.to.x, 0, 0, 90 * dir * (1 - out));
  }
}

/** How far a drag may take the bot from its corner (px; none while the area has no size). */
export interface Bounds {
  minX: number;
  minY: number;
  maxX: number;
  maxY: number;
}
export function dragBounds(area: { width: number; height: number }, size: number, margin: number): Bounds {
  return {
    minX: area.width ? Math.min(0, -(area.width - size - 2 * margin)) : -Infinity,
    minY: area.height ? Math.min(0, -(area.height - size - 2 * margin)) : -Infinity,
    maxX: margin,
    maxY: margin,
  };
}

/** Where a drag may put the bot: inside its area, `margin` from the edges (no limit while the area has no size). */
export function clampDrag(p: Pt, area: { width: number; height: number }, size: number, margin: number): Pt {
  const b = dragBounds(area, size, margin);
  return { x: clamp(p.x, b.minX, b.maxX), y: clamp(p.y, b.minY, b.maxY) };
}

/** A pointer position during a drag, with its time (ms). */
export interface Sample extends Pt {
  t: number;
}
/** Let go faster than this (px/ms), the bot is thrown. */
export const THROW_SPEED = 1.6;

/**
 * How fast the pointer moved as it let go (px/ms): over the last 100 ms of
 * the drag, and none if it had stopped before letting go (`now`).
 */
export function releaseVelocity(samples: readonly Sample[], now: number): Pt {
  const last = samples.at(-1);
  if (!last || now - last.t > 60) return { x: 0, y: 0 };
  const first = samples.find((s) => last.t - s.t <= 100) ?? last;
  const dt = last.t - first.t;
  if (dt < 12) return { x: 0, y: 0 };
  return { x: (last.x - first.x) / dt, y: (last.y - first.y) / dt };
}

/**
 * Thrown (let go faster than THROW_SPEED): it flies straight on to the edge
 * of its area, tumbling, and goes splat against it. `end` is where it hits.
 * None when let go slower, or while the area has no size.
 */
export function throwPath(from: Pt, v: Pt, b: Bounds): { legs: Leg[]; end: Pt } | null {
  const speed = Math.hypot(v.x, v.y);
  if (speed < THROW_SPEED) return null;
  let t = Infinity;
  let wall: Wall = "bottom";
  const hit = (d: number, w: Wall) => {
    if (d >= 0 && d < t) {
      t = d;
      wall = w;
    }
  };
  if (v.x < 0) hit((b.minX - from.x) / v.x, "left");
  if (v.x > 0) hit((b.maxX - from.x) / v.x, "right");
  if (v.y < 0) hit((b.minY - from.y) / v.y, "top");
  if (v.y > 0) hit((b.maxY - from.y) / v.y, "bottom");
  if (!Number.isFinite(t)) return null;
  const end = { x: Math.round(clamp(from.x + v.x * t, b.minX, b.maxX)), y: Math.round(clamp(from.y + v.y * t, b.minY, b.maxY)) };
  const legs: Leg[] = [];
  if (Math.hypot(end.x - from.x, end.y - from.y) > 4) legs.push({ mode: "thrown", from, to: end, ms: Math.round(clamp(t, 120, 700)) });
  legs.push({ mode: "splat", from: end, to: end, ms: 1200, wall });
  return { legs, end };
}

/** Shaken while dragged (this many quick turns left and right), the bot is dizzy after. */
export const DIZZY_AFTER = 4;

/** How many times the drag turned back left or right, after moving at least 24 px each way, in the last 1.5 s. */
export function shakeCount(samples: readonly Sample[]): number {
  const end = samples.at(-1)?.t ?? 0;
  let turns = 0;
  let dir = 0;
  let anchor: number | null = null;
  for (const s of samples) {
    if (end - s.t > 1500) continue;
    if (anchor == null) {
      anchor = s.x;
      continue;
    }
    const d = s.x - anchor;
    if (Math.abs(d) < 24) {
      // Still going the same way: the far end is where the next turn counts from.
      if (dir !== 0 && Math.sign(d) === dir) anchor = s.x;
      continue;
    }
    const now = Math.sign(d);
    if (dir !== 0 && now !== dir) turns++;
    dir = now;
    anchor = s.x;
  }
  return turns;
}

/**
 * The legs before the way home after a drag, with tricks on: thrown at an
 * edge and splat, dizzy when shaken, or hanging by its hands when let go at
 * the top edge. `end` is where the way home starts.
 */
export function dropPath(at: Pt, samples: readonly Sample[], now: number, b: Bounds): { legs: Leg[]; end: Pt } {
  const legs: Leg[] = [];
  let end = at;
  const thrown = throwPath(at, releaseVelocity(samples, now), b);
  if (thrown) {
    legs.push(...thrown.legs);
    end = thrown.end;
  }
  if (shakeCount(samples) >= DIZZY_AFTER) legs.push({ mode: "dizzy", from: end, to: end, ms: 1800 });
  else if (!thrown && Number.isFinite(b.minY) && end.y <= b.minY + 2 && -end.y > CHUTE_ABOVE) legs.push({ mode: "hang", from: end, to: end, ms: 2000 });
  return { legs, end };
}

/**
 * Little acts. While idle in its corner (now and then): `yawn`, `stretch`,
 * `sneeze`, `fly` (chases one), `fish`, `coffee`, `book` and `juggle`.
 * Reactions: `wait` (a run takes long), `boom` (it failed), `dance` (it
 * worked), `lift` (a big result), `parcel` (an export is done), `grumpy`
 * (clicked too often) and `shy` (Mochi, the pointer close).
 */
export const IDLE_ACTS = ["yawn", "stretch", "sneeze", "fly", "fish", "coffee", "book", "juggle"] as const;
export type IdleAct = (typeof IDLE_ACTS)[number];
export type BotAct = IdleAct | "wait" | "boom" | "dance" | "lift" | "parcel" | "grumpy" | "shy";
/** How long each act plays (ms); `wait` and `shy` last as long as their reason. */
export const ACT_MS: Record<BotAct, number> = {
  yawn: 2200,
  stretch: 2400,
  sneeze: 2000,
  fly: 5200,
  fish: 6400,
  coffee: 4200,
  book: 6000,
  juggle: 4800,
  wait: 0,
  boom: 2600,
  dance: 2400,
  lift: 2800,
  parcel: 3000,
  grumpy: 3600,
  shy: 0,
};
/** A run longer than this gets a foot tap and a look at the watch. */
export const WAIT_AFTER_MS = 5000;
/** A result with at least this many rows gets lifted like a weight. */
export const HEAVY_ROWS = 10_000;
/** This many clicks within GRUMPY_WITHIN_MS make it grumpy. */
export const GRUMPY_CLICKS = 5;
export const GRUMPY_WITHIN_MS = 2500;

/** The next idle act (`random` 0..1), never the one just played. */
export function nextIdleAct(last: BotAct | null, random: number): IdleAct {
  const pool = IDLE_ACTS.filter((a) => a !== last);
  return pool[Math.min(pool.length - 1, Math.floor(clamp(random, 0, 1) * pool.length))];
}
/** How long it sits still before the next idle act (`random` 0..1): 25 to 55 s. */
export const idleDelay = (random: number) => Math.round(25_000 + clamp(random, 0, 1) * 30_000);
/** No idle act until the user hasn't typed, clicked or scrolled for this long (ms). */
export const QUIET_MS = 60_000;
/**
 * How long until the next idle act, at `now`, after the user's last key,
 * click or scroll at `lastWork` (`random` 0..1): its usual pause, or longer
 * when the user worked less than {@link QUIET_MS} ago.
 */
export const idleWait = (now: number, lastWork: number, random: number) => Math.max(idleDelay(random), lastWork + QUIET_MS - now);
/** Whether an idle act may play at `now`: the user hasn't worked for {@link QUIET_MS}. */
export const quietSince = (now: number, lastWork: number) => now - lastWork >= QUIET_MS;

/** Whether the clicks at `times` (ms) are too many too fast. */
export function clickSpam(times: readonly number[], now: number): boolean {
  return times.filter((t) => now - t <= GRUMPY_WITHIN_MS).length >= GRUMPY_CLICKS;
}
