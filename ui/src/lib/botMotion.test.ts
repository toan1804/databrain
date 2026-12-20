import { describe, expect, it } from "vitest";
import {
  ACT_MS,
  BOT_KINDS,
  BOT_SIZE,
  BOT_WAYS,
  CHUTE_ABOVE,
  DEFAULT_BOT_LOOK,
  DIZZY_AFTER,
  FLY_AFTER,
  IDLE_ACTS,
  OWN_WAY,
  botKind,
  botMood,
  clampDrag,
  clickSpam,
  dropPath,
  flyArc,
  hookAnchor,
  idleDelay,
  idleWait,
  quietSince,
  legAt,
  nextIdleAct,
  parseBotLook,
  pickWay,
  releaseVelocity,
  returnPath,
  shakeCount,
  throwPath,
  waysFor,
  type Leg,
} from "./botMotion";

describe("parseBotLook", () => {
  it("keeps a saved look and puts anything unknown back to its default", () => {
    expect(parseBotLook({ character: "dibi", effect: "confetti", tips: false, way: "hook", tricks: false, notices: false })).toEqual({
      character: "dibi",
      effect: "confetti",
      tips: false,
      way: "hook",
      tricks: false,
      notices: false,
    });
    expect(parseBotLook({ character: "random", effect: "none", tips: true, way: "random", tricks: true, notices: true })).toEqual({
      character: "random",
      effect: "none",
      tips: true,
      way: "random",
      tricks: true,
      notices: true,
    });
    // Saved before there were ways, tricks and notices: those at their defaults.
    expect(parseBotLook({ character: "dibi", effect: "confetti", tips: false })).toEqual({
      character: "dibi",
      effect: "confetti",
      tips: false,
      way: "random",
      tricks: true,
      notices: true,
    });
    expect(parseBotLook(undefined)).toEqual(DEFAULT_BOT_LOOK);
    expect(parseBotLook("bolt")).toEqual(DEFAULT_BOT_LOOK);
    expect(parseBotLook({ character: "clippy", effect: "fireworks", tips: "yes", way: "rocket", tricks: 1, notices: "on" })).toEqual(DEFAULT_BOT_LOOK);
    expect(DEFAULT_BOT_LOOK).toEqual({ character: "random", effect: "sparkles", tips: true, way: "random", tricks: true, notices: true });
  });
  it("keeps a pack's character, and nothing that only looks like one", () => {
    expect(parseBotLook({ character: "custom:cat-2" }).character).toBe("custom:cat-2");
    for (const bad of ["custom:", "custom:../x", "custom:Cat", "custom:a b", `custom:${"a".repeat(40)}`]) expect(parseBotLook({ character: bad }).character).toBe("random");
  });
});

describe("botKind", () => {
  it("draws the chosen character whatever the random pick", () => {
    for (const k of BOT_KINDS) expect(botKind(k, 0.99)).toBe(k);
  });
  it("picks every character for random, and stays in range", () => {
    const picked = new Set([0, 0.2, 0.4, 0.6, 0.8, 0.9999].map((r) => botKind("random", r)));
    expect([...picked].sort()).toEqual([...BOT_KINDS].sort());
    expect(botKind("random", 1)).toBe(BOT_KINDS[BOT_KINDS.length - 1]);
  });
});

describe("botKind with packs", () => {
  it("draws a chosen pack while it is installed, and random otherwise", () => {
    expect(botKind("custom:cat", 0, ["custom:cat"])).toBe("custom:cat");
    expect(BOT_KINDS).toContain(botKind("custom:gone", 0, ["custom:cat"]));
  });
  it("picks packs too for random", () => {
    expect(botKind("random", 0.9999, ["custom:cat", "custom:dog"])).toBe("custom:dog");
    expect(botKind("random", 0, ["custom:cat"])).toBe(BOT_KINDS[0]);
  });
});

describe("botMood", () => {
  const calm = { dragging: false, cheering: false, running: false, asleep: false, failed: false };
  it("is idle with nothing going on", () => expect(botMood(calm)).toBe("idle"));
  it("puts a drag first, then a cheer, a run, sleep and a failed run", () => {
    expect(botMood({ dragging: true, cheering: true, running: true, asleep: true, failed: true })).toBe("drag");
    expect(botMood({ ...calm, cheering: true, running: true, failed: true })).toBe("happy");
    expect(botMood({ ...calm, running: true, asleep: true, failed: true })).toBe("think");
    expect(botMood({ ...calm, asleep: true, failed: true })).toBe("sleep");
    expect(botMood({ ...calm, failed: true })).toBe("alert");
  });
});

describe("returnPath", () => {
  const modes = (legs: Leg[]) => legs.map((l) => l.mode);

  it("stays put at the corner", () => {
    expect(returnPath({ x: 0, y: 0 }, "brainy")).toEqual([]);
    expect(returnPath({ x: -3, y: -2 }, "brainy")).toEqual([]);
  });

  it("parachutes from high up straight into the corner", () => {
    const legs = returnPath({ x: -400, y: -300 }, "brainy");
    expect(modes(legs)).toEqual(["chute", "land"]);
    expect(legs[0]).toMatchObject({ from: { x: -400, y: -300 }, to: { x: 0, y: 0 } });
    expect(legs[1]).toMatchObject({ from: { x: 0, y: 0 }, to: { x: 0, y: 0 } });
    expect(legs[0].ms).toBe(3200); // 500 px at 120 px/s, at most 3.2 s
    expect(returnPath({ x: -150, y: -200 }, "brainy")[0].ms).toBe(2083);
    for (const k of ["mochi", "nova", "dibi"] as const) expect(modes(returnPath({ x: -600, y: -300 }, k))).toEqual(["chute", "land"]);
  });

  it("gives Bolt its jets to the corner instead of a parachute", () => {
    const legs = returnPath({ x: -200, y: -300 }, "bolt");
    expect(modes(legs)).toEqual(["jet", "land"]);
    expect(legs[0].to).toEqual({ x: 0, y: 0 });
  });

  it("flies home on its jets from far along the floor", () => {
    for (const from of [
      { x: -(FLY_AFTER + 1), y: 0 },
      { x: -700, y: -CHUTE_ABOVE },
    ]) {
      const legs = returnPath(from, "mochi");
      expect(modes(legs)).toEqual(["ignite", "fly", "land"]);
      expect(legs[0]).toMatchObject({ from, to: from, ms: 750 });
      expect(legs[1]).toMatchObject({ from, to: { x: 0, y: 0 } });
      expect(legs[1].ms).toBeGreaterThanOrEqual(600);
      expect(legs[1].ms).toBeLessThanOrEqual(1600);
    }
  });

  it("runs, hops or rolls home when near the corner, after a drop if it is off the floor", () => {
    expect(modes(returnPath({ x: -FLY_AFTER, y: 0 }, "brainy"))).toEqual(["run"]);
    expect(modes(returnPath({ x: -200, y: -CHUTE_ABOVE }, "brainy"))).toEqual(["fall", "land", "run"]);
    expect(modes(returnPath({ x: -200, y: -40 }, "bolt"))).toEqual(["fall", "land", "run"]);
    expect(modes(returnPath({ x: -200, y: 0 }, "mochi"))).toEqual(["hop"]);
    expect(modes(returnPath({ x: -200, y: 0 }, "nova"))).toEqual(["roll"]);
    expect(modes(returnPath({ x: 0, y: -60 }, "brainy"))).toEqual(["fall", "land"]);
    expect(modes(returnPath({ x: 0, y: -300 }, "brainy"))).toEqual(["chute", "land"]);
  });

  it("keeps every leg's time within bounds", () => {
    for (const from of [
      { x: -5000, y: -5000 },
      { x: -6, y: -6 },
      { x: -200, y: -100 },
    ]) {
      for (const leg of returnPath(from, "brainy")) {
        expect(leg.ms).toBeGreaterThanOrEqual(160);
        expect(leg.ms).toBeLessThanOrEqual(3200);
      }
    }
  });
});

describe("returnPath with a pack's moves", () => {
  it("comes down and crosses the floor the way the pack says", () => {
    expect(returnPath({ x: -200, y: -300 }, { down: "jet", floor: "roll" }).map((l) => l.mode)).toEqual(["jet", "land"]);
    expect(returnPath({ x: -200, y: 0 }, { down: "jet", floor: "roll" }).map((l) => l.mode)).toEqual(["roll"]);
    expect(returnPath({ x: -200, y: -300 }, { down: "chute", floor: "hop" }).map((l) => l.mode)).toEqual(["chute", "land"]);
  });
});

describe("legAt", () => {
  const leg = (mode: Leg["mode"], from = { x: -300, y: -200 }, to = { x: -300, y: 0 }): Leg => ({ mode, from, to, ms: 1000 });

  it("starts where the leg starts and ends where it ends", () => {
    expect(legAt(leg("fall"), 0)).toMatchObject({ x: -300, y: -200 });
    expect(legAt(leg("fall"), 1)).toMatchObject({ x: -300, y: 0 });
    for (const m of ["chute", "jet", "fly"] as const) {
      const l = leg(m, { x: -300, y: -200 }, { x: 0, y: 0 });
      expect(legAt(l, 0).x).toBeCloseTo(-300);
      expect(legAt(l, 0).y).toBeCloseTo(-200);
      expect(legAt(l, 1).x).toBeCloseTo(0);
      expect(legAt(l, 1).y).toBeCloseTo(0);
    }
    for (const m of ["run", "hop", "roll"] as const) {
      const l = leg(m, { x: -300, y: 0 }, { x: 0, y: 0 });
      expect(legAt(l, 0).x).toBeCloseTo(-300);
      expect(legAt(l, 0).y).toBeCloseTo(0);
      expect(legAt(l, 1).x).toBeCloseTo(0);
      expect(legAt(l, 1).y).toBeCloseTo(0);
    }
    const ignite = leg("ignite", { x: -400, y: -10 }, { x: -400, y: -10 });
    expect(legAt(ignite, 0)).toMatchObject({ x: -400, y: -10 });
    expect(legAt(ignite, 1).x).toBeCloseTo(-400);
    expect(Math.abs(legAt(ignite, 0.5).x + 400)).toBeLessThanOrEqual(2);
    expect(legAt(leg("land", { x: -50, y: 0 }, { x: -50, y: 0 }), 0.5)).toEqual({ x: -50, y: 0, spin: 0, tilt: 0, k: 0.5, stretch: 1 });
  });

  it("flies up in an arc into the corner, leaning into the flight, upright at both ends", () => {
    const l = leg("fly", { x: -500, y: 0 }, { x: 0, y: 0 });
    expect(flyArc(l)).toEqual({ x: -250, y: -125 });
    for (const t of [0.25, 0.5, 0.75]) expect(legAt(l, t).y).toBeLessThan(0);
    expect(legAt(l, 0).tilt).toBeCloseTo(0);
    expect(legAt(l, 1).tilt).toBeCloseTo(0);
    for (const t of [0.3, 0.5, 0.7]) expect(legAt(l, t).tilt).toBeGreaterThan(5); // leaning right, toward the corner
    // Less lean while climbing than while diving into the corner.
    expect(legAt(l, 0.3).tilt).toBeLessThan(legAt(l, 0.7).tilt);
    for (const t of [0, 0.1, 0.3, 0.5, 0.7, 0.9, 1]) expect(Math.abs(legAt(l, t).tilt)).toBeLessThanOrEqual(40);
    // Flying left (from right of the corner), it leans left.
    expect(legAt(leg("fly", { x: 500, y: 0 }, { x: 0, y: 0 }), 0.5).tilt).toBeLessThan(-5);
    expect(flyArc(leg("fly", { x: -2000, y: -50 }, { x: 0, y: 0 })).y).toBe(-190); // the lift is at most 140 px
  });

  it("falls faster as it goes, and the parachute slows it near the floor", () => {
    expect(legAt(leg("fall"), 0.5).y).toBeCloseTo(-150); // a quarter of the way: -200 + 200 * 0.25
    const chute = leg("chute", { x: -300, y: -200 }, { x: 0, y: 0 });
    const early = legAt(chute, 0.1).y - legAt(chute, 0).y;
    const late = legAt(chute, 1).y - legAt(chute, 0.9).y;
    expect(late).toBeLessThan(early);
  });

  it("hops above the floor and turns while rolling", () => {
    const hop = leg("hop", { x: -280, y: 0 }, { x: 0, y: 0 });
    for (const t of [0.1, 0.3, 0.5, 0.7, 0.9]) expect(legAt(hop, t).y).toBeLessThanOrEqual(0);
    expect(Math.min(...[0.125, 0.375, 0.625, 0.875].map((t) => legAt(hop, t).y))).toBeLessThan(-10);
    const roll = leg("roll", { x: -150.8, y: 0 }, { x: 0, y: 0 });
    expect(legAt(roll, 1).spin).toBeCloseTo(360, 0); // 150.8 px on a 24 px radius is one turn
    expect(legAt(roll, 0).spin).toBe(0);
  });

  it("clamps t outside 0..1", () => {
    expect(legAt(leg("fall"), -1)).toMatchObject({ y: -200 });
    expect(legAt(leg("fly", { x: -300, y: 0 }, { x: 0, y: 0 }), 5)).toMatchObject({ x: 0, y: 0 });
    expect(legAt(leg("fall"), 2)).toMatchObject({ y: 0 });
  });
});

describe("clampDrag", () => {
  const area = { width: 800, height: 600 };
  it("keeps the bot inside its area", () => {
    expect(clampDrag({ x: -100, y: -100 }, area, 64, 12)).toEqual({ x: -100, y: -100 });
    expect(clampDrag({ x: -2000, y: -2000 }, area, 64, 12)).toEqual({ x: -712, y: -512 });
    expect(clampDrag({ x: 500, y: 500 }, area, 64, 12)).toEqual({ x: 12, y: 12 });
  });
  it("has no limit while the area has no size", () => {
    expect(clampDrag({ x: -2000, y: -900 }, { width: 0, height: 0 }, 64, 12)).toEqual({ x: -2000, y: -900 });
  });
});

describe("ways home", () => {
  const HOME = { x: 0, y: 0 };
  const near = (a: { x: number; y: number }, b: { x: number; y: number }, by = 1.5) => Math.hypot(a.x - b.x, a.y - b.y) <= by;
  /**
   * Parts where the bot is meant to jump: it leaves through a teleport or a
   * portal and comes out in the corner, and stretched Mochi already covers
   * the way to the corner when its near side takes over.
   */
  const JUMPS = new Set(["vanish>appear", "sink>rise", "reach>snap"]);

  it("offers the ways that fit where it was let go, and a character's own way only to it", () => {
    const high = waysFor({ x: -400, y: -300 }, "brainy");
    expect(high).toEqual(expect.arrayContaining(["classic", "hook", "teleport", "plane", "balloon", "float"]));
    for (const w of ["sling", "skate", "dig", "slide", "stretch", "drive", "barrel", "portal"] as const) expect(high).not.toContain(w);
    const floor = waysFor({ x: -500, y: 0 }, "nova");
    expect(floor).toEqual(expect.arrayContaining(["classic", "hook", "teleport", "sling", "skate", "dig", "plane", "slide", "portal"]));
    for (const w of ["balloon", "float", "stretch", "drive", "barrel"] as const) expect(floor).not.toContain(w);
    expect(waysFor({ x: -200, y: 0 }, "mochi")).toContain("stretch");
    expect(waysFor({ x: -200, y: 0 }, "bolt")).toContain("drive");
    expect(waysFor({ x: -200, y: 0 }, "dibi")).toContain("barrel");
    expect(waysFor({ x: -200, y: 0 }, "custom:cat")).not.toEqual(expect.arrayContaining(Object.keys(OWN_WAY)));
    // Little floor to cross, or more up than across: no floor ways, no swing.
    const up = waysFor({ x: -30, y: -60 }, "mochi");
    for (const w of ["sling", "skate", "dig", "slide", "stretch", "hook"] as const) expect(up).not.toContain(w);
    expect(waysFor({ x: -100, y: -400 }, "brainy")).not.toContain("hook");
  });

  it("picks the chosen way when it fits, else the classic one, and for random one that fits", () => {
    expect(pickWay("balloon", { x: -300, y: -300 }, "brainy", 0.5)).toBe("balloon");
    expect(pickWay("balloon", { x: -300, y: 0 }, "brainy", 0.5)).toBe("classic");
    expect(pickWay("drive", { x: -300, y: 0 }, "brainy", 0.5)).toBe("classic");
    expect(pickWay("drive", { x: -300, y: 0 }, "bolt", 0.5)).toBe("drive");
    const from = { x: -500, y: 0 };
    const picks = Array.from({ length: 1000 }, (_, i) => pickWay("random", from, "bolt", i / 1000));
    expect(new Set(picks)).toEqual(new Set(waysFor(from, "bolt")));
    // Its own way three times as likely as another, the classic one twice.
    const count = (w: string) => picks.filter((p) => p === w).length;
    expect(count("drive") / count("dig")).toBeCloseTo(3, 0);
    expect(count("classic") / count("dig")).toBeCloseTo(2, 0);
    expect(pickWay("random", from, "bolt", 0)).toBe("classic");
    expect(BOT_WAYS).toContain(pickWay("random", from, "bolt", 1));
  });

  it("every way starts where it was let go, goes on without jumps, and ends in the corner", () => {
    const starts = [
      { x: -420, y: -320 },
      { x: -600, y: -40 },
      { x: -600, y: 0 },
      { x: -180, y: 0 },
      { x: -150, y: -70 },
      { x: -40, y: -200 },
      { x: -900, y: -500 },
    ];
    for (const kind of BOT_KINDS) {
      for (const from of starts) {
        for (const way of waysFor(from, kind)) {
          const legs = returnPath(from, kind, way);
          const what = `${kind} ${way} from ${from.x},${from.y}`;
          expect(legs.length, what).toBeGreaterThan(0);
          expect(near(legAt(legs[0], 0), from), `${what}: starts at ${JSON.stringify(legAt(legs[0], 0))}`).toBe(true);
          expect(near(legAt(legs.at(-1)!, 1), HOME), `${what}: ends at ${JSON.stringify(legAt(legs.at(-1)!, 1))}`).toBe(true);
          for (let i = 1; i < legs.length; i++) {
            if (JUMPS.has(`${legs[i - 1].mode}>${legs[i].mode}`)) continue;
            const a = legAt(legs[i - 1], 1);
            const b = legAt(legs[i], 0);
            expect(near(a, b), `${what}: ${legs[i - 1].mode} ends at ${a.x},${a.y}, ${legs[i].mode} starts at ${b.x},${b.y}`).toBe(true);
          }
          for (const leg of legs) {
            expect(leg.ms, `${what}: ${leg.mode}`).toBeGreaterThanOrEqual(160);
            expect(leg.ms, `${what}: ${leg.mode}`).toBeLessThanOrEqual(3200);
            for (const t of [0, 0.2, 0.4, 0.6, 0.8, 1]) expect(legAt(leg, t).y, `${what}: ${leg.mode} at ${t} is under the floor`).toBeLessThanOrEqual(0.5);
          }
          // Upright again in the corner.
          expect(Math.abs(legAt(legs.at(-1)!, 1).tilt) % 360, what).toBeLessThan(1);
        }
      }
    }
  });

  it("swings on a rope from an anchor above the corner, yanked up first from the floor", () => {
    const legs = returnPath({ x: -500, y: 0 }, "brainy", "hook");
    expect(legs.map((l) => l.mode)).toEqual(["aim", "reel", "swing", "land"]);
    const anchor = legs[0].via!;
    expect(anchor.x).toBe(0);
    expect(anchor.y).toBeLessThan(-200);
    expect(legs.every((l) => l.mode === "land" || l.via === anchor)).toBe(true);
    const swing = legs[2];
    // The rope keeps its length: a pendulum that ends at the bottom of its arc, in the corner.
    for (const t of [0, 0.3, 0.6, 1]) {
      const p = legAt(swing, t);
      expect(Math.hypot(p.x - anchor.x, p.y - anchor.y)).toBeCloseTo(-anchor.y, 0);
    }
    expect(legAt(swing, 0.3).tilt).toBeGreaterThan(5); // leaning toward the anchor, up and right
    expect(hookAnchor({ x: -400, y: -300 })).toEqual({ x: 0, y: -417 });
    expect(returnPath({ x: -400, y: -300 }, "brainy", "hook").map((l) => l.mode)).toEqual(["aim", "swing", "land"]);
  });

  it("hooks no higher than the editor area's top edge: reeled up higher instead, or another way when too far across", () => {
    // Far across and low: the pendulum's anchor would be 1,350 px above the corner.
    expect(-returnPath({ x: -900, y: 0 }, "brainy", "hook")[0].via!.y).toBeGreaterThan(1000);
    const legs = returnPath({ x: -900, y: 0 }, "brainy", "hook", 1000);
    expect(legs.map((l) => l.mode)).toEqual(["aim", "reel", "swing", "land"]);
    const anchor = legs[0].via!;
    expect(anchor).toEqual({ x: 0, y: -1000 });
    // Reeled up to where the rope from the top edge reaches the corner at the bottom of its swing.
    const reel = legs[1];
    expect(reel.from).toEqual({ x: -900, y: 0 });
    expect(reel.to.x).toBe(-900);
    expect(Math.hypot(reel.to.x - anchor.x, reel.to.y - anchor.y)).toBeCloseTo(1000, -1);
    for (const t of [0, 0.5, 1]) {
      const p = legAt(legs[2], t);
      expect(Math.hypot(p.x - anchor.x, p.y - anchor.y)).toBeCloseTo(1000, -1);
    }
    // Let go up high whose own anchor is too high: reeled up from there, not dropped.
    const high = returnPath({ x: -700, y: -150 }, "brainy", "hook", 800);
    expect(high[0].via).toEqual({ x: 0, y: -800 });
    expect(high[1].mode).toBe("reel");
    expect(high[1].to.y).toBeLessThan(-150);
    // An anchor within reach is kept.
    expect(returnPath({ x: -400, y: -300 }, "brainy", "hook", 600)[0].via).toEqual({ x: 0, y: -417 });
    // Farther across than the area is high: the rope can't reach the corner, so no hook.
    expect(waysFor({ x: -900, y: 0 }, "brainy", 1000)).toContain("hook");
    expect(waysFor({ x: -900, y: 0 }, "brainy", 800)).not.toContain("hook");
    expect(pickWay("hook", { x: -900, y: 0 }, "brainy", 0, 800)).toBe("classic");
    for (let r = 0; r < 1; r += 0.05) expect(pickWay("random", { x: -900, y: 0 }, "brainy", r, 800)).not.toBe("hook");
    // Just inside the ceiling: reeled up nearly to the anchor's height, a quarter circle into the corner, the reel taking its time.
    const edge = returnPath({ x: -790, y: 0 }, "brainy", "hook", 800);
    expect(edge.map((l) => l.mode)).toEqual(["aim", "reel", "swing", "land"]);
    expect(edge[1].to.y).toBeLessThan(-600);
    expect(edge[1].ms).toBeGreaterThan(800);
    for (const t of [0, 0.5, 1]) {
      const p = legAt(edge[2], t);
      expect(Math.hypot(p.x - edge[0].via!.x, p.y - edge[0].via!.y)).toBeCloseTo(800, -1);
    }
    // The usual yank off the floor keeps its 300 ms.
    expect(returnPath({ x: -500, y: 0 }, "brainy", "hook")[1].ms).toBe(300);
  });

  it("stretches Mochi along the floor to the corner, then the rest of it comes after", () => {
    const legs = returnPath({ x: -280, y: 0 }, "mochi", "stretch");
    expect(legs.map((l) => l.mode)).toEqual(["reach", "snap"]);
    expect(legAt(legs[0], 0).stretch).toBeCloseTo(1);
    expect(legAt(legs[0], 1).stretch).toBeCloseTo(1 + 280 / BOT_SIZE, 1); // as wide as the way to the corner
    expect(legAt(legs[1], 0).stretch).toBeCloseTo(1 + 280 / BOT_SIZE, 1);
    expect(legAt(legs[1], 1).stretch).toBeCloseTo(1);
    expect(legAt(legs[0], 1).x).toBe(-280); // its far side stays where it was
    expect(legAt(legs[1], 0).x).toBe(0); // and its near side is in the corner
  });

  it("folds into a plane that loops once, and drops from a balloon that pops just above the corner", () => {
    const glide = returnPath({ x: -500, y: -300 }, "brainy", "plane")[1];
    const headings = Array.from({ length: 41 }, (_, i) => legAt(glide, i / 40).tilt);
    // Nose up and over through the loop: the heading turns all the way round.
    expect(Math.min(...headings)).toBeLessThan(-150);
    const balloon = returnPath({ x: -300, y: -300 }, "nova", "balloon");
    expect(balloon.map((l) => l.mode)).toEqual(["balloon", "burst", "fall", "land"]);
    expect(balloon[0].to).toEqual({ x: 0, y: -48 });
  });

  it("rolls the wheels with the distance, and tips over to roll as a barrel", () => {
    const drive = returnPath({ x: -251, y: 0 }, "bolt", "drive")[0];
    expect(legAt(drive, 1).spin).toBeCloseTo((251 / 8) * (180 / Math.PI), 0);
    const barrel = returnPath({ x: -300, y: 0 }, "dibi", "barrel");
    expect(barrel.map((l) => l.mode)).toEqual(["tip", "barrel", "stand"]);
    expect(legAt(barrel[0], 1).tilt).toBeCloseTo(90);
    expect(legAt(barrel[2], 1).tilt).toBeCloseTo(0);
  });
});

describe("after a drag", () => {
  const B = { minX: -700, minY: -500, maxX: 12, maxY: 12 };
  const drag = (pts: [number, number, number][]) => pts.map(([t, x, y]) => ({ t, x, y }));

  it("reads how fast the pointer went as it let go, and none if it had stopped", () => {
    const s = drag([
      [0, 0, 0],
      [50, 50, 0],
      [100, 150, -50],
    ]);
    expect(releaseVelocity(s, 110)).toEqual({ x: 1.5, y: -0.5 });
    expect(releaseVelocity(s, 400)).toEqual({ x: 0, y: 0 }); // held still before letting go
    expect(releaseVelocity(drag([[0, 0, 0]]), 5)).toEqual({ x: 0, y: 0 });
    expect(releaseVelocity([], 0)).toEqual({ x: 0, y: 0 });
  });

  it("is thrown on to the edge it flies at, and goes splat there", () => {
    const left = throwPath({ x: -300, y: -100 }, { x: -3, y: 0 }, B)!;
    expect(left.end).toEqual({ x: -700, y: -100 });
    expect(left.legs.map((l) => [l.mode, l.wall])).toEqual([
      ["thrown", undefined],
      ["splat", "left"],
    ]);
    expect(left.legs[0].ms).toBe(133); // 400 px at 3 px/ms
    expect(throwPath({ x: -300, y: -100 }, { x: -1, y: -4 }, B)!.legs.at(-1)!.wall).toBe("top");
    expect(throwPath({ x: -300, y: -100 }, { x: 2, y: 0.5 }, B)!.legs.at(-1)!.wall).toBe("right");
    expect(throwPath({ x: -300, y: -100 }, { x: 0, y: 3 }, B)!.end).toEqual({ x: -300, y: 12 });
    // Too slow to be a throw, or no area to throw it in.
    expect(throwPath({ x: -300, y: -100 }, { x: -1, y: 0 }, B)).toBeNull();
    expect(throwPath({ x: -300, y: -100 }, { x: -5, y: 0 }, { minX: -Infinity, minY: -Infinity, maxX: 12, maxY: 12 })).toBeNull();
    // Already at the edge: splat right there.
    expect(throwPath({ x: -700, y: -100 }, { x: -3, y: 0 }, B)!.legs.map((l) => l.mode)).toEqual(["splat"]);
  });

  it("counts the turns of a shake, not a straight drag or a tremble", () => {
    const zigzag = drag(Array.from({ length: 12 }, (_, i) => [i * 40, i % 2 ? -260 : -200, -100] as [number, number, number]));
    expect(shakeCount(zigzag)).toBe(10);
    expect(shakeCount(drag(Array.from({ length: 12 }, (_, i) => [i * 40, -i * 30, -100] as [number, number, number])))).toBe(0);
    expect(shakeCount(drag(Array.from({ length: 12 }, (_, i) => [i * 40, i % 2 ? -205 : -200, -100] as [number, number, number])))).toBe(0);
    // Turns longer ago than 1.5 s don't count.
    expect(shakeCount(drag([...zigzag.map((s) => [s.t, s.x, s.y] as [number, number, number]), [5000, -230, -100]]))).toBe(0);
  });

  it("is dizzy after a shake, hangs on at the top edge, and starts home from where it ends up", () => {
    const still = drag([[0, -300, -200]]);
    expect(dropPath({ x: -300, y: -200 }, still, 1000, B)).toEqual({ legs: [], end: { x: -300, y: -200 } });
    const shaken = drag(Array.from({ length: 12 }, (_, i) => [i * 40, i % 2 ? -260 : -200, -100] as [number, number, number]));
    expect(dropPath({ x: -230, y: -100 }, shaken, 2000, B).legs.map((l) => l.mode)).toEqual(["dizzy"]);
    expect(dropPath({ x: -300, y: -500 }, still, 1000, B).legs.map((l) => l.mode)).toEqual(["hang"]);
    const thrown = dropPath(
      { x: -300, y: -100 },
      drag([
        [0, 0, 0],
        [40, -120, 0],
      ]),
      45,
      B,
    );
    expect(thrown.legs.map((l) => l.mode)).toEqual(["thrown", "splat"]);
    expect(thrown.end).toEqual({ x: -700, y: -100 });
    expect(DIZZY_AFTER).toBe(4);
  });
});

describe("acts", () => {
  it("never plays the same idle act twice in a row, and waits 25 to 55 s between them", () => {
    for (const last of IDLE_ACTS) for (const r of [0, 0.3, 0.7, 1]) expect(nextIdleAct(last, r)).not.toBe(last);
    expect(new Set([0, 0.13, 0.26, 0.39, 0.52, 0.65, 0.78, 0.99].map((r) => nextIdleAct(null, r)))).toEqual(new Set(IDLE_ACTS));
    expect(idleDelay(0)).toBe(25_000);
    expect(idleDelay(1)).toBe(55_000);
    // A minute after the user's last key, click or scroll, at least.
    expect(idleWait(100_000, 0, 0)).toBe(25_000);
    expect(idleWait(100_000, 90_000, 0)).toBe(50_000);
    expect(idleWait(100_000, 99_000, 1)).toBe(59_000);
    expect(quietSince(100_000, 40_000)).toBe(true);
    expect(quietSince(100_000, 40_001)).toBe(false);
    for (const a of IDLE_ACTS) expect(ACT_MS[a]).toBeGreaterThan(1000);
    expect(ACT_MS.wait).toBe(0);
    expect(ACT_MS.shy).toBe(0);
  });

  it("is grumpy after five clicks within 2.5 s, not after slower ones", () => {
    expect(clickSpam([0, 400, 800, 1200, 1600], 1600)).toBe(true);
    expect(clickSpam([0, 400, 800, 1200], 1200)).toBe(false);
    expect(clickSpam([0, 1000, 2000, 3000, 4000], 4000)).toBe(false);
  });
});
