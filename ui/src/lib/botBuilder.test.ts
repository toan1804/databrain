// @vitest-environment jsdom
import { describe, expect, it } from "vitest";
import { checkPack, drawPack } from "./botPack";
import { BODIES, DEFAULT_PARTS, EXTRAS, EYES, IDLES, MOUTHS, buildBot, mix, randomParts, type BotParts } from "./botBuilder";

/** The classes the moods use (BotCharacter.tsx), all of which a built bot has. */
const MOOD_CLASSES = ["eyes-open", "bot-blink", "eyes-happy", "eyes-closed", "m-smile", "m-o", "m-worry", "bot-tint", "bot-look", "bot-floaty", "bot-shadow"];
const classes = (svg: string) => new Set([...svg.matchAll(/class="([^"]*)"/g)].flatMap((m) => m[1].split(/\s+/)));
const pack = (p: BotParts) => ({ format: "databrain-bot", version: 1, name: "Built", ...buildBot(p) });

describe("buildBot", () => {
  it("builds a bot the check keeps whole, with every mood part, from any parts", () => {
    // Every body with every extra and eye style (the extras sit on the body's top); the mouths, cheeks and
    // idles are drawn in the same place on any body, so each comes round with them. Then every idle with
    // every extra, which decides what it moves.
    const all: BotParts[] = [];
    let i = 0;
    for (const body of BODIES)
      for (const extra of EXTRAS)
        for (const eyes of EYES)
          all.push({ ...DEFAULT_PARTS, body: body.id, extra: extra.id, eyes: eyes.id, mouth: MOUTHS[i % MOUTHS.length].id, idle: IDLES[i % IDLES.length].id, cheeks: i++ % 2 === 0 });
    for (const idle of IDLES) for (const extra of EXTRAS) all.push({ ...DEFAULT_PARTS, idle: idle.id, extra: extra.id, body: BODIES[i++ % BODIES.length].id });
    for (const parts of all) {
      const { pack: kept, removed } = checkPack(pack(parts));
      expect(removed, JSON.stringify(parts)).toEqual([]);
      const has = classes(kept.svg);
      expect(MOOD_CLASSES.filter((c) => !has.has(c)), JSON.stringify(parts)).toEqual([]);
    }
    for (const [list, key] of [[MOUTHS, "mouth"], [IDLES, "idle"]] as const) expect(new Set(all.map((p) => p[key])).size).toBe(list.length);
  });

  it("animates what the idle picked moves, faster while thinking, and not at all for reduced motion", () => {
    const sway = buildBot({ ...DEFAULT_PARTS, idle: "sway", extra: "antenna" }).css;
    expect(sway).toContain(".extra { transform-origin: 50px 26px; animation: sway 2s ease-in-out infinite; }");
    expect(sway).toContain(":scope.is-think .extra { animation-duration: 0.67s; }");
    expect(sway).toContain(":scope.is-sleep .extra { animation-duration: 4s; }");
    expect(sway).toContain("@media (prefers-reduced-motion: reduce) { .extra { animation: none; } }");
    // Nothing on top to sway: the whole bot does, a little.
    expect(buildBot({ ...DEFAULT_PARTS, idle: "sway", extra: "none" }).css).toContain(".whole { transform-origin: 50px 88px; animation: sway");
    expect(buildBot({ ...DEFAULT_PARTS, idle: "bounce" }).css).toContain(".squish {");
    expect(buildBot({ ...DEFAULT_PARTS, idle: "still" }).css).toBe("");
    // The keyframes get the pack's prefix where it is drawn.
    const drawn = drawPack({ ...checkPack(pack({ ...DEFAULT_PARTS, idle: "wiggle" })).pack, id: "built" }).css;
    expect(drawn).toContain("@keyframes bp-built_wiggle");
  });

  it("colours the body, the extra and the face as picked, with the body's gradient from its colour", () => {
    const { svg } = buildBot({ ...DEFAULT_PARTS, extra: "hat", bodyColor: "#22C55E", accent: "#123456", face: "#abcdef" });
    expect(svg).toContain(`<stop offset=".5" stop-color="#22c55e"/>`);
    expect(svg).toContain(`<stop offset="0" stop-color="${mix("#22c55e", "#ffffff", 0.7)}"/>`);
    expect(svg).toContain('fill="#123456"');
    expect(svg).toContain('class="m-o" cx="50" cy="66" rx="2.6" ry="3.2" fill="#abcdef"');
    // The hat is drawn over the body, cat ears behind it.
    expect(svg.indexOf('class="extra"')).toBeGreaterThan(svg.indexOf('class="body"'));
    const ears = buildBot({ ...DEFAULT_PARTS, extra: "ears" }).svg;
    expect(ears.indexOf('class="extra"')).toBeLessThan(ears.indexOf('class="body"'));
  });

  it("names the shapes of each extra and the cheeks", () => {
    const { svg } = buildBot({ ...DEFAULT_PARTS, extra: "horns", cheeks: true });
    expect(svg.match(/<path class="horns" /g)).toHaveLength(2);
    expect(svg.match(/<ellipse class="cheek" /g)).toHaveLength(2);
  });

  it("never writes a colour that isn't #rrggbb into the drawing", () => {
    const { svg } = buildBot({ ...DEFAULT_PARTS, bodyColor: 'red" onload="x', accent: "url(https://x)", face: "#fff" });
    expect(svg).not.toMatch(/onload|https|"#fff"/);
    expect(svg).toContain(`stop-color="${DEFAULT_PARTS.bodyColor}"`);
  });

  it("mixes colours", () => {
    expect(mix("#000000", "#ffffff", 0.5)).toBe("#808080");
    expect(mix("#38bdf8", "#38bdf8", 0.3)).toBe("#38bdf8");
  });

  it("picks every kind of part at random", () => {
    const seq = (v: number) => () => v;
    expect(randomParts(seq(0))).toMatchObject({ body: "round", eyes: "dots", extra: "none", cheeks: true, bodyColor: "#38bdf8" });
    expect(randomParts(seq(0.9999))).toMatchObject({ body: "ghost", mouth: "cat", extra: "sprout", idle: "wiggle", cheeks: false, bodyColor: "#fb7185" });
  });
});
