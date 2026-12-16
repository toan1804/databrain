// @vitest-environment jsdom
import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { checkPack } from "./botPack";
import { animationsOf, colorsOf, hexOf, partsOf, scaleAnimations, setAnimationOff, setColor } from "./botTweak";

const whiskers = () => checkPack(readFileSync(`${process.cwd()}/../docs/examples/whiskers.databrain-bot.json`, "utf8")).pack;

describe("bot colours", () => {
  it("lists each colour once, however it is written, with what uses it", () => {
    const svg = `<svg viewBox="0 0 100 100">
  <defs><linearGradient id="fur-tone"><stop offset="0" stop-color="#FFF"/><stop offset="1" stop-color="#ea580c"/></linearGradient></defs>
  <circle class="bot-floaty body" cx="50" cy="50" r="30" fill="url(#fur-tone)" stroke="#ea580c"/>
  <path class="eyes-happy" d="M1 1" stroke="white"/>
  <rect id="nose-tip" fill="#ffffff" width="2" height="2"/>
</svg>`;
    expect(colorsOf(svg, ":scope.is-alert .body { fill: #EA580C; }")).toEqual([
      { hex: "#ffffff", uses: 3, parts: ["fur tone gradient stop 1", "happy eyes outline", "nose tip"] },
      { hex: "#ea580c", uses: 3, parts: ["fur tone gradient stop 2", "body outline", "body"] },
    ]);
  });

  it("names a shape without a name by its group", () => {
    const svg = `<svg><g class="bot-floaty"><g class="eyes-open bot-blink"><circle fill="#ffffff"/><g><circle fill="#111111"/></g></g><g class="bot-look"><path fill="#222222"/></g><circle fill="#333333"/></g></svg>`;
    expect(colorsOf(svg, "").map((c) => [c.hex, c.parts])).toEqual([
      ["#ffffff", ["open eyes"]],
      ["#111111", ["open eyes"]],
      ["#222222", []],
      ["#333333", []],
    ]);
  });

  it("never takes a gradient's or an element's id for a colour", () => {
    // `#abc` and `#bad` read as colours, but here they are ids.
    const svg = `<svg><defs><radialGradient id="abc"><stop stop-color="#123456"/></radialGradient></defs><circle fill="url(#abc)" href="#bad"/></svg>`;
    expect(colorsOf(svg, ".x { fill: url(#abc); }").map((c) => c.hex)).toEqual(["#123456"]);
    expect(setColor(svg, "", "#abc", "#000000").svg).toBe(svg);
  });

  it("changes every use of a colour in the drawing and the CSS, and nothing else", () => {
    const { svg, css } = whiskers();
    const out = setColor(svg, `${css}\n:scope.is-alert .tail { stroke: #EA580C; }`, "#ea580c", "#2563eb");
    expect(out.svg).not.toMatch(/#ea580c/i);
    expect(out.svg.match(/#2563eb/g)?.length).toBe(colorsOf(svg, "").find((c) => c.hex === "#ea580c")!.uses);
    expect(out.css).toContain(".tail { stroke: #2563eb; }");
    // Only the colour changed: the rest is as written, and the pack still passes the check whole.
    expect(out.svg.replace(/#2563eb/g, "#ea580c")).toBe(svg);
    expect(checkPack({ ...whiskers(), ...out }).removed).toEqual([]);
  });

  it("writes 3-digit and named colours as the picker shows them", () => {
    expect(["#AbC", "White", "#1f2937", "grey"].map(hexOf)).toEqual(["#aabbcc", "#ffffff", "#1f2937", "#808080"]);
  });
});

describe("bot animations", () => {
  it("lists the bot's own animations with what they move", () => {
    expect(animationsOf(whiskers().css)).toEqual([
      { name: "wag", moves: [".tail"], off: false, used: true, switchable: true },
      { name: "twitch", moves: [".whiskers"], off: false, used: true, switchable: true },
      { name: "step", moves: [".paw"], off: false, used: true, switchable: true },
    ]);
    expect(animationsOf("@keyframes spin { to { rotate: 1turn; } } .a { animation-name: spin; }")).toEqual([{ name: "spin", moves: [], off: false, used: false, switchable: false }]);
  });

  it("pauses an animation and plays it again, keeping its keyframes", () => {
    const css = ".a { animation: wag 1s infinite, glow 2s infinite; } :scope.is-think .a { animation: wag .3s infinite; } @keyframes wag { to { rotate: 5deg; } } @keyframes glow { to { opacity: .5; } }";
    const off = setAnimationOff(css, "wag", true);
    expect(off).toBe(".a { animation: wag 1s infinite paused, glow 2s infinite; } :scope.is-think .a { animation: wag .3s infinite paused; } @keyframes wag { to { rotate: 5deg; } } @keyframes glow { to { opacity: .5; } }");
    expect(animationsOf(off).map((a) => [a.name, a.off])).toEqual([
      ["wag", true],
      ["glow", false],
    ]);
    expect(setAnimationOff(off, "wag", true)).toBe(off);
    expect(setAnimationOff(off, "wag", false)).toBe(css);
    // What the check keeps reads the same, so a saved bot can be played again.
    const kept = checkPack({ format: "databrain-bot", version: 1, name: "x", svg: "<svg/>", css: off }).pack.css;
    expect(animationsOf(kept).map((a) => a.off)).toEqual([true, false]);
    expect(animationsOf(setAnimationOff(kept, "wag", false)).map((a) => a.off)).toEqual([false, false]);
  });

  it("speeds one animation up with the mood durations of what it alone moves", () => {
    const css = whiskers().css;
    const out = scaleAnimations(css, 0.5, "wag");
    expect(out).toContain(".tail { transform-origin: 68px 78px; animation: wag 0.6s ease-in-out infinite }");
    expect(out).toContain(":scope.is-think .tail { animation-duration: 0.2s }");
    // The others keep their time.
    expect(out).toContain("animation: twitch 3s infinite }");
    expect(out).toContain("animation: step .25s ease-in-out infinite alternate }");
    // A duration where two animations play isn't one's own.
    const two = ".a { animation: wag 1s, glow 2s; } :scope.is-think .a { animation-duration: .5s; } @keyframes wag { to { rotate: 1deg; } } @keyframes glow { to { opacity: 1; } }";
    expect(scaleAnimations(two, 2, "wag")).toBe(two.replace("wag 1s", "wag 2s"));
  });

  it("slows every animation down, delays and the reduced-motion rules left as they are", () => {
    const css = ".a { animation: wag 1.2s ease-in 500ms infinite, glow 250ms; } :scope.is-think .a { animation-duration: .4s, 1s; } @media (prefers-reduced-motion: reduce) { .a { animation: none; } } @keyframes wag { 50% { rotate: 1deg; } }";
    expect(scaleAnimations(css, 1.25)).toBe(
      ".a { animation: wag 1.5s ease-in 500ms infinite, glow 313ms; } :scope.is-think .a { animation-duration: 0.5s, 1.25s; } @media (prefers-reduced-motion: reduce) { .a { animation: none; } } @keyframes wag { 50% { rotate: 1deg; } }",
    );
  });

  it("keeps a loop between 100 ms and a minute, and leaves no time and one past a limit as they are", () => {
    expect(scaleAnimations(".a { animation: x 120ms; } .b { animation: y 50s; }", 0.1)).toBe(".a { animation: x 100ms; } .b { animation: y 5s; }");
    expect(scaleAnimations(".b { animation: y 50s; }", 10)).toBe(".b { animation: y 60s; }");
    const past = ".a { animation: x 40ms; } .b { animation: y 0s; } .c { animation: z 90s; }";
    expect(scaleAnimations(past, 0.8)).toBe(".a { animation: x 40ms; } .b { animation: y 0s; } .c { animation: z 72s; }");
    expect(scaleAnimations(past, 1.25)).toBe(".a { animation: x 50ms; } .b { animation: y 0s; } .c { animation: z 90s; }");
  });

  it("leaves what people who asked for less motion get as it is", () => {
    const css = ".a { animation: wag 1s infinite; } @media (prefers-reduced-motion: reduce) { .a { animation: wag .01ms 1; } } @keyframes wag { to { rotate: 1deg; } }";
    expect(scaleAnimations(css, 1.25)).toBe(css.replace("wag 1s", "wag 1.25s"));
    expect(scaleAnimations(css, 1.25, "wag")).toBe(css.replace("wag 1s", "wag 1.25s"));
  });

  it("offers On and Off only where the switch decides", () => {
    const frames = "@keyframes wag { to { rotate: 1deg; } }";
    const switchable = (css: string) => animationsOf(`${css} ${frames}`)[0].switchable;
    expect(switchable(".a { animation: wag 1s; }")).toBe(true);
    // Paused or played by a longhand, or !important (where `paused` can't go after it).
    expect(switchable(".a { animation: wag 1s; } :scope.is-think .a { animation-play-state: running; }")).toBe(false);
    expect(switchable(".a { animation: wag 1s; } .b { animation-name: wag; }")).toBe(false);
    expect(switchable(".a { animation: wag 1s !important; }")).toBe(false);
    expect(switchable(".a { animation-name: wag; }")).toBe(false);
  });

  it("reads past comments in a value, and plays one again keeping how it is written", () => {
    const css = ".a { animation: wag 1s /* not paused, white */ infinite; fill: /* red */ #00f; } @keyframes wag { to { rotate: 1deg; } }";
    expect(animationsOf(css)[0].off).toBe(false);
    expect(colorsOf("<svg/>", css).map((c) => c.hex)).toEqual(["#0000ff"]);
    const off = setAnimationOff(css, "wag", true);
    expect(off).toContain("infinite paused;");
    expect(setAnimationOff(off, "wag", false)).toBe(css);
    const lines = ".a {\n  animation: wag 1s\n    infinite paused;\n} @keyframes wag { to { rotate: 1deg; } }";
    expect(setAnimationOff(lines, "wag", false)).toBe(lines.replace(" paused", ""));
  });

  it("scales a mood's duration for a selector list when the animation alone moves each", () => {
    const css = ".tail, .paw { animation: wag 1s; } :scope.is-think .tail, :scope.is-think .paw { animation-duration: .5s; } @keyframes wag { to { rotate: 1deg; } }";
    expect(scaleAnimations(css, 2, "wag")).toBe(css.replace("wag 1s", "wag 2s").replace(".5s", "1s"));
    expect(animationsOf(css)[0].moves).toEqual([".tail", ".paw"]);
  });

  it("names a part's outline apart from its fill", () => {
    expect(colorsOf('<svg><circle class="head" fill="#111111" stroke="#222222"/></svg>', ".head { stroke: #333333; }").map((c) => c.parts)).toEqual([["head"], ["head outline"], ["head outline"]]);
  });

  it("reads around comments and quotes", () => {
    const css = `/* the tail */ .tail { /* wags */ animation: wag 1s infinite; } :scope[data-move="run"] .tail { animation: wag .2s infinite; } @keyframes wag { to { rotate: 3deg; } }`;
    expect(animationsOf(css)).toEqual([{ name: "wag", moves: [".tail"], off: false, used: true, switchable: true }]);
    expect(scaleAnimations(css, 2, "wag")).toContain(`:scope[data-move="run"] .tail { animation: wag 0.4s infinite; }`);
    expect(scaleAnimations(css, 2, "wag")).toContain(`/* wags */ animation: wag 2s infinite;`);
  });
});

describe("bot mood parts", () => {
  it("finds the mood classes the drawing has", () => {
    expect([...partsOf('<svg><g class="bot-look"><g class="eyes-open  bot-blink"/></g><path class="m-smile tail"/></svg>')].sort()).toEqual([
      "bot-blink",
      "bot-look",
      "eyes-open",
      "m-smile",
    ]);
  });
});
