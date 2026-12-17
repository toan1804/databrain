// @vitest-environment jsdom
import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { MAX_ELEMENTS, MAX_PACKS, MAX_PACK_BYTES, checkPack, cleanSvg, drawPack, packFile, packId, packScope, parseStoredPacks, readStoredPacks, scopeCss } from "./botPack";

const P = "bp-cat_";
const SCOPE = packScope("cat");
/** What every pack rule styles: elements inside the pack's own <svg>. */
const IN = `${SCOPE} .bot-custom > svg`;

const CAT = {
  format: "databrain-bot",
  version: 1,
  id: "cat",
  name: "Whiskers",
  author: "Ann",
  description: "A cat that wags its tail",
  svg: `<svg viewBox="0 0 100 100"><defs><linearGradient id="fur"><stop offset="0" stop-color="#fb923c"/></linearGradient></defs>
    <linearGradient id="fur2" href="#fur"/><g class="bot-floaty"><circle id="face" cx="50" cy="50" r="30" fill="url(#fur2)"/>
    <g class="bot-look"><g class="eyes-open bot-blink"><circle cx="40" cy="48" r="4"/></g></g><path class="tail" d="M80 60q10-10 0-20"/></g></svg>`,
  css: `.tail { transform-origin: 80px 60px; animation: wag 1s ease-in-out infinite; }
    @keyframes wag { from { rotate: -10deg; } to { rotate: 10deg; } }
    :scope.is-think .tail { animation-duration: .3s; }
    :scope[data-move="run"] #face { fill: url(#fur); }
    .bot-floaty { animation: bot-float 3s infinite; }
    @media (prefers-reduced-motion: reduce) { .tail { animation: none; } }`,
  moves: { down: "jet", floor: "hop" },
};

describe("cleanSvg: what a drawing keeps", () => {
  it("keeps shapes, classes, gradients and links into the drawing, with the pack's prefix on ids", () => {
    const { viewBox, body, removed } = cleanSvg(CAT.svg, P);
    expect(viewBox).toBe("0 0 100 100");
    expect(removed).toEqual([]);
    expect(body).toContain(`id="${P}fur"`);
    expect(body).toContain(`fill="url(#${P}fur2)"`);
    expect(body).toContain(`href="#${P}fur"`);
    expect(body).toContain('class="eyes-open bot-blink"');
    expect(body).toContain('d="M80 60q10-10 0-20"');
  });

  it("draws in a 100 by 100 box when the viewBox is missing or not numbers", () => {
    expect(cleanSvg("<svg><circle r='1'/></svg>", P).viewBox).toBe("0 0 100 100");
    expect(cleanSvg("<svg viewBox='0 0 javascript:1 2'><circle r='1'/></svg>", P).viewBox).toBe("0 0 100 100");
    expect(cleanSvg("<svg viewBox='-10 -10 120 120'><circle r='1'/></svg>", P).viewBox).toBe("-10 -10 120 120");
  });
});

describe("cleanSvg: what a drawing can't have", () => {
  const clean = (inner: string) => cleanSvg(`<svg viewBox="0 0 100 100">${inner}</svg>`, P);

  it("removes scripts and event handlers", () => {
    const { body, removed } = clean(`<script>alert(1)</script><circle r="5" onload="alert(1)" onclick="alert(2)"/>`);
    expect(body).not.toMatch(/script|alert|onload|onclick/i);
    expect(body).toContain("<circle");
    expect(removed.join(" ")).toMatch(/script/);
    expect(removed.join(" ")).toMatch(/onload/);
  });

  it("removes foreignObject (HTML inside the drawing), <style>, <image> and <a>", () => {
    const { body } = clean(
      `<foreignObject><div xmlns="http://www.w3.org/1999/xhtml"><input placeholder="password"></div></foreignObject>` +
        `<style>* { background: url(https://evil.example/x) }</style>` +
        `<image href="https://evil.example/pixel.png" width="1" height="1"/>` +
        `<a href="javascript:alert(1)"><circle r="3"/></a>`,
    );
    expect(body).not.toMatch(/foreignObject|input|password|<style|evil|<image|<a |javascript/i);
  });

  it("removes SMIL animation (it can set links and handlers)", () => {
    const { body } = clean(`<circle r="5"><animate attributeName="href" values="javascript:alert(1)"/><set attributeName="onclick" to="alert(1)"/></circle>`);
    expect(body).not.toMatch(/animate|<set|javascript|alert/i);
    expect(body).toContain("<circle");
  });

  it("removes quotes and image functions in attributes (they name files without url())", () => {
    const { body, removed } = clean(`<rect mask="image-set('https://evil.example/x' 1x)" width="1" height="1"/><rect filter="cross-fade(a, b)" width="1" height="1"/><text font-family="'Comic Sans'">hi</text>`);
    expect(body).not.toMatch(/evil|image-set|cross-fade|Comic/);
    expect(body).toContain("<text>hi</text>");
    expect(removed.join(" ")).toMatch(/image function/);
  });

  it("removes CSS escapes in attributes (u\\72l( is url()", () => {
    const { body, removed } = clean(`<rect fill="u\\72l(https://evil.example/x.svg#g)" width="1" height="1"/><rect fill="r\\65d" width="1" height="1"/>`);
    expect(body).not.toMatch(/evil|\\/);
    expect(removed.join(" ")).toMatch(/backslash/);
  });

  it("removes links and url()s out of the drawing, and style attributes", () => {
    const { body, removed } = clean(
      `<linearGradient id="g1" href="https://evil.example/sprite.svg#a"/><radialGradient id="g2" xlink:href="data:image/svg+xml,x"/><use href="#g1"/>` +
        `<rect fill="url(https://evil.example/x.svg#g)" width="1" height="1"/><rect filter="url( #ok )" mask="url(http://x/y#z)" width="1" height="1"/>` +
        `<circle r="2" style="position:fixed;inset:0;background:url(https://evil.example)"/>`,
    );
    expect(body).not.toMatch(/evil|data:|http|position|style=|<use/i);
    expect(body).toContain(`filter="url(#${P}ok)"`);
    expect(removed.join(" ")).toMatch(/link out of the drawing/);
    expect(removed.join(" ")).toMatch(/url\(\) out of the drawing/);
  });

  it("drops ids that aren't plain names, or that name something in the page", () => {
    expect(clean(`<circle id="cookie" r="1"/><circle id="head" r="1"/>`).body).toBe(`<circle r="1"></circle><circle r="1"></circle>`);
    expect(clean(`<circle id="a b" r="1"/><circle id="ok_1" r="1"/>`).body).toMatch(new RegExp(`^<circle r="1"></circle><circle id="${P}ok_1" r="1"></circle>$`));
  });

  it("refuses no drawing, a huge one, or one with too many elements", () => {
    expect(() => cleanSvg("<div>hi</div>", P)).toThrow("one <svg> element");
    expect(() => cleanSvg("<svg>" + "<g/>".repeat(MAX_ELEMENTS + 1) + "</svg>", P)).toThrow("more than");
    expect(() => cleanSvg("<svg>" + " ".repeat(MAX_PACK_BYTES) + "</svg>", P)).toThrow("too big");
  });
});

describe("scopeCss: what a stylesheet keeps", () => {
  const { css, removed } = scopeCss(CAT.css, SCOPE, P);

  it("scopes every selector to inside the pack's drawing, with :scope for the figure's mood or move", () => {
    expect(removed).toEqual([]);
    expect(css).toContain(`${IN} .tail { transform-origin: 80px 60px; animation: ${P}wag 1s ease-in-out infinite }`);
    expect(css).toContain(`${SCOPE}.is-think .bot-custom > svg .tail { animation-duration: .3s }`);
    expect(css).toContain(`${SCOPE}[data-move="run"] .bot-custom > svg #${P}face { fill: url(#${P}fur) }`);
  });

  it("renames its keyframes, and leaves the app's own ones alone", () => {
    expect(css).toContain(`@keyframes ${P}wag { from { rotate: -10deg } to { rotate: 10deg } }`);
    expect(css).toContain(`${IN} .bot-floaty { animation: bot-float 3s infinite }`);
  });

  it("keeps reduced-motion and color-scheme media, custom properties and !important", () => {
    expect(css).toContain(`@media (prefers-reduced-motion: reduce) { ${IN} .tail { animation: none } }`);
    const more = scopeCss(`@media (prefers-color-scheme: dark) { .a { --glow: #fff; opacity: 1 !important } }`, SCOPE, P);
    expect(more.removed).toEqual([]);
    expect(more.css).toBe(`@media (prefers-color-scheme: dark) { ${IN} .a { --glow: #fff; opacity: 1 !important } }`);
  });

  it("scopes each part of a selector list, and selectors that name the page (they match nothing inside)", () => {
    const { css } = scopeCss("html, body .x, g > .c:nth-child(2n+1), .a:not(.b) [data-x=y], .e:first-child { opacity: 0 }", SCOPE, P);
    expect(css).toBe(`${IN} html, ${IN} body .x, ${IN} g > .c:nth-child(2n+1), ${IN} .a:not(.b) [data-x=y], ${IN} .e:first-child { opacity: 0 }`);
    // What docs/BOT_PACKS.md lists as allowed.
    expect(scopeCss(".a:nth-last-child(odd), .b:nth-last-of-type(3), [data-k^=x], [data-k*=y], [data-k|=z] { opacity: 0 }", SCOPE, P).removed).toEqual([]);
    expect(scopeCss("@media (prefers-reduced-motion: reduce) and (prefers-color-scheme: dark) { .a { opacity: 0 } }", SCOPE, P).css).toBe("");
    // :hover would never match (the drawing takes no pointer events): refused, not kept dead.
    expect(scopeCss(".f:hover { opacity: 0 }", SCOPE, P).css).toBe("");
  });
});

describe("scopeCss: what a stylesheet can't have", () => {
  it("can't style the drawing's box, the figure or the app: every rule picks inside the pack's <svg>", () => {
    // Each of these covered the window or hid the app before (review of #287).
    for (const attack of [
      `*:not(:scope) { visibility: hidden }`,
      `:scope { filter: drop-shadow(0 0 2000px red) }`,
      `:scope.is-idle { display: contents }`,
      `:scope:not(.x) .y, :root * { opacity: 0 }`,
      `.a[x="["], body * { opacity: .1 }`,
      // url( in a selector: the browser ignores brackets inside it, a checker counting them splits the list elsewhere.
      `:is(url([)), body * { opacity: .1 }`,
      `:where(url(()), .bot-rig { scale: 60 }`,
      `.a:not(url([)), .bot-custom { display: contents }`,
      // Looking at the page around the bot.
      `:is(:root:has(.secret) *) .a { opacity: 0 }`,
      `.a:has(.b), .c { opacity: 0 }`,
      `:root .a { opacity: 0 }`,
      `.a:not(.b, .c) { opacity: 0 }`,
      `[x="y"] { opacity: 0 }`,
    ]) {
      const { css } = scopeCss(attack, SCOPE, P);
      expect(css, attack).toBe("");
    }
    // What is left always ends inside the drawing, whatever the pack names.
    // (`~ *` and `+ *` are siblings of the <svg>, which has none in its box.)
    expect(scopeCss(`.a, :scope ~ * { opacity: 0 }`, SCOPE, P).css).toBe(`${IN} .a, ${IN} ~ * { opacity: 0 }`);
    expect(scopeCss(`:scope > .bot-hopper { scale: 60 }`, SCOPE, P).css).toBe(`${IN} > .bot-hopper { scale: 60 }`);
    for (const sel of [".bot-custom", ".bot-rig", ".bot-hopper", "svg", "~ *", "+ *", "> *"]) {
      const { css } = scopeCss(`${sel} { width: 9999px; scale: 60; filter: url(#flood) }`, SCOPE, P);
      expect(css, sel).toBe(`${IN} ${sel} { width: 9999px; scale: 60; filter: url(#${P}flood) }`);
    }
  });

  it("takes :scope only in front, with the figure's mood, move or act", () => {
    expect(scopeCss(`:scope.is-think.is-hop .a { opacity: 0 }`, SCOPE, P).css).toBe(`${SCOPE}.is-think.is-hop .bot-custom > svg .a { opacity: 0 }`);
    expect(scopeCss(`:scope[data-move] .a { opacity: 0 }`, SCOPE, P).css).toBe(`${SCOPE}[data-move] .bot-custom > svg .a { opacity: 0 }`);
    expect(scopeCss(`:scope[data-act="yawn"] .a { opacity: 0 }`, SCOPE, P).css).toBe(`${SCOPE}[data-act="yawn"] .bot-custom > svg .a { opacity: 0 }`);
    expect(scopeCss(`:scope.is-idle[data-act=fish] .a { opacity: 0 }`, SCOPE, P).css).toBe(`${SCOPE}.is-idle[data-act=fish] .bot-custom > svg .a { opacity: 0 }`);
    for (const bad of [
      `:scope .a :scope { opacity: 0 }`,
      `:scope[data-move="x" i] .a { opacity: 0 }`,
      `:scope[data-act="x" i] .a { opacity: 0 }`,
      `:scope[data-act^="y"] .a { opacity: 0 }`,
      `:scope[data-kind="x"] .a { opacity: 0 }`,
      `:scope[data-act="a b"] .a { opacity: 0 }`,
      `:scope:hover .a { opacity: 0 }`,
      `:scope { opacity: 0 }`,
      `.a :scope .b { opacity: 0 }`,
    ]) {
      expect(scopeCss(bad, SCOPE, P).css, bad).toBe("");
    }
  });

  it("drops @import, @font-face, other media and anything at-rule it doesn't know", () => {
    const { css, removed } = scopeCss(
      `@import url(https://evil.example/x.css); @font-face { font-family: x; src: url(https://evil.example/f) } @media screen { .a { opacity: 0 } } @supports (x: y) { .a { opacity: 0 } } .ok { opacity: 1 }`,
      SCOPE,
      P,
    );
    expect(css).toBe(`${IN} .ok { opacity: 1 }`);
    expect(removed.join(" | ")).toMatch(/@import.*@font-face.*@media.*@supports/);
  });

  it("drops properties outside the list: layout, backgrounds, content, pointer tricks", () => {
    const { css, removed } = scopeCss(`.a { position: fixed; inset: 0; background: red; z-index: 99; pointer-events: auto; cursor: pointer; opacity: .5 }`, SCOPE, P);
    expect(css).toBe(`${IN} .a { opacity: .5 }`);
    expect(removed).toHaveLength(6);
  });

  it("drops a url() out of the drawing, quotes and odd characters in values", () => {
    // A backslash anywhere: nothing is kept (see below).
    expect(scopeCss(`.a { font-size: 1px\\9; color: red }`, SCOPE, P).css).toBe("");
    expect(scopeCss(`.a { stroke: url( "#x" ); color: red }`, SCOPE, P).css).toBe(`${IN} .a { color: red }`);
    const ok = scopeCss(`.a { fill: url(https://evil.example/x.svg#g); stroke: url(#x); filter: drop-shadow(0 0 2px #000) }`, SCOPE, P);
    expect(ok.css).toBe(`${IN} .a { stroke: url(#${P}x); filter: drop-shadow(0 0 2px #000) }`);
    expect(ok.removed.join(" ")).toMatch(/url\(\) out of the drawing/);
    expect(scopeCss(`.a { mask: image-set(a 1x); fill: cross-fade(a, b); opacity: 1 }`, SCOPE, P).css).toBe(`${IN} .a { opacity: 1 }`);
    const quoted = scopeCss(`.a { font-family: "x"; opacity: 1 }`, SCOPE, P);
    expect(quoted.css).toBe(`${IN} .a { opacity: 1 }`);
  });

  it("drops the whole stylesheet when it has a backslash or a < (escapes, </style>)", () => {
    expect(scopeCss(`.a { opacity: 1 } .b { fill: u\\72l(https://evil.example) }`, SCOPE, P).css).toBe("");
    expect(scopeCss(`.a { opacity: 1 } </style><script>alert(1)</script>`, SCOPE, P).css).toBe("");
  });

  it("drops bad selectors and keyframe steps, and keyframes inside media", () => {
    const { css, removed } = scopeCss(
      `.a;{ opacity: 0 } .b@c { opacity: 0 } @keyframes k { 10% { opacity: 0 } bogus { opacity: 1 } } @media (prefers-reduced-motion: reduce) { @keyframes z { to { opacity: 0 } } }`,
      SCOPE,
      P,
    );
    expect(css).not.toContain(".b@c");
    expect(css).toContain(`@keyframes ${P}k { 10% { opacity: 0 } }`);
    expect(css).not.toContain(`${P}z`);
    expect(removed.join(" ")).toMatch(/bogus/);
  });

  it("isn't fooled by braces in strings or comments", () => {
    expect(scopeCss(`/* } .evil { position: fixed } */ .a[title=x] { opacity: 1 }`, SCOPE, P).css).toBe(`${IN} .a[title=x] { opacity: 1 }`);
    // A brace in a string ends no block: that rule's selector is refused, the next rule is read as written.
    const { css, removed } = scopeCss(`.a[title="}{ .evil"] { opacity: 1 } .b { opacity: 0 }`, SCOPE, P);
    expect(css).toBe(`${IN} .b { opacity: 0 }`);
    expect(removed.join(" ")).toMatch(/selector/);
  });
});

describe("checkPack", () => {
  it("reads a pack file, keeps what it says, and lists nothing removed", () => {
    const { pack, removed } = checkPack(JSON.stringify(CAT));
    expect(removed).toEqual([]);
    expect(pack).toMatchObject({ format: "databrain-bot", version: 1, id: "cat", name: "Whiskers", author: "Ann", moves: { down: "jet", floor: "hop" } });
    // Kept without what the check takes out (nothing here), and checked again each time it is drawn.
    expect(pack.svg).toContain('<linearGradient id="fur">');
    expect(pack.svg).toContain('<path class="tail" d="M80 60q10-10 0-20"></path>');
    expect(pack.css).toContain(':scope.is-think .tail { animation-duration: .3s }');
    expect(pack.css).toContain('@keyframes wag { from { rotate: -10deg } to { rotate: 10deg } }');
  });

  it("lists what the check took out of the drawing and the CSS, and keeps the pack without it", () => {
    const { pack, removed } = checkPack({ ...CAT, svg: `<svg><script>x()</script><circle r="1" onclick="x()"/></svg>`, css: `@import url(x.css); .a { position: fixed; opacity: 1 }` });
    expect(removed.join(" | ")).toMatch(/script.*onclick.*CSS: the rule @import.*CSS: position/);
    // What an export writes: none of it.
    expect(packFile(pack)).not.toMatch(/<script|onclick|x\(\)|@import|position/);
    expect(pack.svg).toBe('<svg viewBox="0 0 100 100"><circle r="1"></circle></svg>');
    expect(pack.css).toBe(".a { opacity: 1 }");
  });

  it("defaults the moves, clamps the jets' place, trims the name", () => {
    const { pack } = checkPack({ ...CAT, name: `  ${"x".repeat(60)}  `, moves: { down: "teleport", floor: 3 }, jetTop: 500, author: 7 });
    expect(pack.moves).toEqual({ down: "chute", floor: "run" });
    expect(pack.jetTop).toBe(100);
    expect(pack.name).toHaveLength(40);
    expect(pack.author).toBeUndefined();
  });

  it("makes the id from the name when it has none or a bad one, and unique among the others", () => {
    expect(checkPack({ ...CAT, id: undefined, name: "Mr. Whiskers!" }).pack.id).toBe("mr-whiskers");
    expect(checkPack({ ...CAT, id: "../../etc" }).pack.id).toBe("etc");
    expect(checkPack(CAT, ["cat"]).pack.id).toBe("cat-2");
    expect(packId("cat", ["cat", "cat-2"])).toBe("cat-3");
  });

  it("gives two packs names that can't meet in the page", () => {
    // Pack `a` with id `b-c` and pack `a-b` with id `c` were both `bp-a-b-c`.
    expect(cleanSvg(`<svg><circle id="b-c" r="1"/></svg>`, "bp-a_").body).toContain('id="bp-a_b-c"');
    expect(cleanSvg(`<svg><circle id="c" r="1"/></svg>`, "bp-a-b_").body).toContain('id="bp-a-b_c"');
  });

  it("refuses what isn't a bot, with a message for the user", () => {
    expect(() => checkPack("{nope")).toThrow("isn't JSON");
    expect(() => checkPack({ ...CAT, format: "other" })).toThrow('"format" must be "databrain-bot"');
    expect(() => checkPack({ ...CAT, version: 2 })).toThrow('"version" must be 1');
    expect(() => checkPack({ ...CAT, name: " " })).toThrow('needs a "name"');
    expect(() => checkPack({ ...CAT, svg: "" })).toThrow('needs a drawing ("svg")');
    expect(() => checkPack({ ...CAT, svg: "<p>hi</p>" })).toThrow("one <svg> element");
    expect(() => checkPack(JSON.stringify({ ...CAT, css: "x".repeat(MAX_PACK_BYTES) }))).toThrow("over 100 KB");
    expect(() => checkPack([CAT])).toThrow("Not a DataBrain bot");
  });

  it("writes a pack back as the same file", () => {
    const { pack } = checkPack(CAT);
    expect(checkPack(packFile(pack)).pack).toEqual(pack);
  });
});

describe("parseStoredPacks", () => {
  it("keeps the good packs, leaves out broken ones and repeated ids, and keeps at most MAX_PACKS", () => {
    const dog = { ...CAT, id: "dog", name: "Rex" };
    expect(parseStoredPacks([CAT, { nope: 1 }, dog, { ...CAT, name: "Copy" }, "x"]).map((p) => p.id)).toEqual(["cat", "dog"]);
    expect(parseStoredPacks(null)).toEqual([]);
    const many = Array.from({ length: MAX_PACKS + 5 }, (_, i) => ({ ...CAT, id: `c${i}` }));
    expect(parseStoredPacks(many)).toHaveLength(MAX_PACKS);
  });

  it("keeps what it can't show as leftovers, to write back unchanged", () => {
    const future = { ...CAT, id: "fut", version: 2 };
    const { packs, leftovers } = readStoredPacks([CAT, future, { ...CAT, name: "Copy" }]);
    expect(packs.map((p) => p.id)).toEqual(["cat"]);
    expect(leftovers).toEqual([future, { ...CAT, name: "Copy" }]);
    const many = Array.from({ length: MAX_PACKS + 2 }, (_, i) => ({ ...CAT, id: `c${i}` }));
    expect(readStoredPacks(many).leftovers).toHaveLength(2);
  });
});

describe("drawPack", () => {
  it("draws what the check keeps, every time (a pack edited in the settings is checked again)", () => {
    const evil = { ...checkPack(CAT).pack, svg: `<svg><circle r="1" onmouseover="steal()"/><script>steal()</script></svg>`, css: `.a { position: fixed } .b { opacity: 1 }` };
    const d = drawPack(evil);
    expect(d.body).not.toMatch(/steal|script|onmouseover/);
    expect(d.css).toBe(`${IN} .b { opacity: 1 }`);
    // Memoized per content: the same pack gives the same text.
    expect(drawPack(evil)).toEqual(d);
    expect(drawPack({ ...evil, css: ".c { opacity: 0 }" }).css).toBe(`${IN} .c { opacity: 0 }`);
  });
});

describe("the example in docs/examples", () => {
  it("is a pack the check keeps whole", () => {
    const { pack, removed } = checkPack(readFileSync(`${process.cwd()}/../docs/examples/whiskers.databrain-bot.json`, "utf8"));
    expect(removed).toEqual([]);
    expect(pack).toMatchObject({ id: "whiskers", name: "Whiskers", moves: { down: "chute", floor: "run" }, jetTop: 90 });
    const d = drawPack(pack);
    for (const cls of ["eyes-open", "eyes-happy", "eyes-closed", "m-smile", "m-o", "m-worry", "bot-tint", "bot-look", "bot-floaty", "bot-shadow"]) expect(d.body).toContain(cls);
    expect(d.css).toContain("@keyframes bp-whiskers_wag");
  });
});
