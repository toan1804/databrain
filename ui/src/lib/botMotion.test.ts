import { describe, expect, it } from "vitest";
import { BOT_KINDS, CHUTE_ABOVE, DEFAULT_BOT_LOOK, FLY_AFTER, botKind, botMood, clampDrag, legAt, flyArc, parseBotLook, returnPath, type Leg } from "./botMotion";

describe("parseBotLook", () => {
  it("keeps a saved look and puts anything unknown back to its default", () => {
    expect(parseBotLook({ character: "dibi", effect: "confetti", tips: false })).toEqual({ character: "dibi", effect: "confetti", tips: false });
    expect(parseBotLook({ character: "random", effect: "none", tips: true })).toEqual({ character: "random", effect: "none", tips: true });
    expect(parseBotLook(undefined)).toEqual(DEFAULT_BOT_LOOK);
    expect(parseBotLook("bolt")).toEqual(DEFAULT_BOT_LOOK);
    expect(parseBotLook({ character: "clippy", effect: "fireworks", tips: "yes" })).toEqual(DEFAULT_BOT_LOOK);
    expect(DEFAULT_BOT_LOOK).toEqual({ character: "random", effect: "sparkles", tips: true });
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
    expect(legAt(leg("land", { x: -50, y: 0 }, { x: -50, y: 0 }), 0.5)).toEqual({ x: -50, y: 0, spin: 0, tilt: 0 });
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
