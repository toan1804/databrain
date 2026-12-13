import { describe, expect, it } from "vitest";
import { BOT_KINDS, CHUTE_ABOVE, DEFAULT_BOT_LOOK, botKind, botMood, clampDrag, legAt, parseBotLook, returnPath, type Leg } from "./botMotion";

describe("parseBotLook", () => {
  it("keeps a saved look and puts anything unknown back to its default", () => {
    expect(parseBotLook({ character: "dibi", effect: "confetti", tips: false })).toEqual({ character: "dibi", effect: "confetti", tips: false });
    expect(parseBotLook({ character: "random", effect: "none", tips: true })).toEqual({ character: "random", effect: "none", tips: true });
    expect(parseBotLook(undefined)).toEqual(DEFAULT_BOT_LOOK);
    expect(parseBotLook("bolt")).toEqual(DEFAULT_BOT_LOOK);
    expect(parseBotLook({ character: "clippy", effect: "fireworks", tips: "yes" })).toEqual(DEFAULT_BOT_LOOK);
    expect(DEFAULT_BOT_LOOK).toEqual({ character: "random", effect: "sparkles", tips: true });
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

  it("parachutes from high up, lands, then runs home", () => {
    const legs = returnPath({ x: -400, y: -300 }, "brainy");
    expect(modes(legs)).toEqual(["chute", "land", "run"]);
    expect(legs[0]).toMatchObject({ from: { x: -400, y: -300 }, to: { x: -400, y: 0 } });
    expect(legs[2]).toMatchObject({ from: { x: -400, y: 0 }, to: { x: 0, y: 0 } });
    expect(legs[0].ms).toBe(2500);
  });

  it("gives Bolt rockets, Mochi hops and Nova a roll", () => {
    expect(modes(returnPath({ x: -200, y: -300 }, "bolt"))).toEqual(["jet", "land", "run"]);
    expect(modes(returnPath({ x: -200, y: -300 }, "mochi"))).toEqual(["chute", "land", "hop"]);
    expect(modes(returnPath({ x: -200, y: -300 }, "nova"))).toEqual(["chute", "land", "roll"]);
    expect(modes(returnPath({ x: -200, y: -300 }, "dibi"))).toEqual(["chute", "land", "run"]);
  });

  it("drops from low down, and goes straight down or straight across", () => {
    expect(modes(returnPath({ x: -200, y: -CHUTE_ABOVE }, "brainy"))).toEqual(["fall", "land", "run"]);
    expect(modes(returnPath({ x: 0, y: -300 }, "brainy"))).toEqual(["chute", "land"]);
    expect(modes(returnPath({ x: -300, y: 0 }, "brainy"))).toEqual(["run"]);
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

describe("legAt", () => {
  const leg = (mode: Leg["mode"], from = { x: -300, y: -200 }, to = { x: -300, y: 0 }): Leg => ({ mode, from, to, ms: 1000 });

  it("starts where the leg starts and ends where it ends", () => {
    for (const m of ["fall", "chute", "jet"] as const) {
      expect(legAt(leg(m), 0)).toMatchObject({ x: -300, y: -200 });
      expect(legAt(leg(m), 1)).toMatchObject({ x: -300, y: 0 });
    }
    for (const m of ["run", "hop", "roll"] as const) {
      const l = leg(m, { x: -300, y: 0 }, { x: 0, y: 0 });
      expect(legAt(l, 0).x).toBeCloseTo(-300);
      expect(legAt(l, 0).y).toBeCloseTo(0);
      expect(legAt(l, 1).x).toBeCloseTo(0);
      expect(legAt(l, 1).y).toBeCloseTo(0);
    }
    expect(legAt(leg("land", { x: -50, y: 0 }, { x: -50, y: 0 }), 0.5)).toEqual({ x: -50, y: 0, spin: 0 });
  });

  it("falls faster as it goes, and the parachute slows it near the floor", () => {
    expect(legAt(leg("fall"), 0.5).y).toBeCloseTo(-150); // a quarter of the way: -200 + 200 * 0.25
    const chute = leg("chute");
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
