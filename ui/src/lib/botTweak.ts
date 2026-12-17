// The bot editor's Simple tab (BotEditor.tsx): what a user can change in a
// pack without writing SVG or CSS. Each function reads the pack's text and
// writes the change back into it, leaving the rest as the user wrote it, so
// the code tabs stay what is saved and the pack goes through checkPack as
// before (lib/botPack.ts). Nothing here makes a pack's text safe: it only
// edits it.

/** Attributes and properties that hold a colour. */
const COLOR_PROPS = new Set(["fill", "stroke", "stop-color", "flood-color", "lighting-color", "color"]);
/** Colour names a drawing often uses, and what the colour picker shows for them. */
const NAMED: Record<string, string> = {
  white: "#ffffff",
  black: "#000000",
  red: "#ff0000",
  green: "#008000",
  blue: "#0000ff",
  yellow: "#ffff00",
  orange: "#ffa500",
  pink: "#ffc0cb",
  purple: "#800080",
  gray: "#808080",
  grey: "#808080",
  brown: "#a52a2a",
};
/** A colour in a value: `#rgb`, `#rrggbb` or a name above. */
const COLOR = new RegExp(`(^|[\\s,(])(#[0-9a-f]{6}|#[0-9a-f]{3}|${Object.keys(NAMED).join("|")})(?![\\w-])`, "gi");

/** A colour as the picker takes it (`#rrggbb`, lower case). */
export function hexOf(c: string): string {
  const s = c.toLowerCase();
  if (NAMED[s]) return NAMED[s];
  return s.length === 4 ? `#${s[1]}${s[1]}${s[2]}${s[2]}${s[3]}${s[3]}` : s;
}

/** A piece of the text to replace. */
interface Edit {
  start: number;
  end: number;
  text: string;
}
const apply = (src: string, edits: Edit[]) =>
  [...edits].sort((a, b) => b.start - a.start).reduce((s, e) => s.slice(0, e.start) + e.text + s.slice(e.end), src);

// ---------------------------------------------------------------- the drawing

/** What the moods use, and what the Simple tab calls each part. */
export const MOOD_PARTS: { cls: string; label: string; does: string }[] = [
  { cls: "eyes-open", label: "Open eyes", does: "shown normally" },
  { cls: "bot-blink", label: "Blink", does: "the open eyes blink" },
  { cls: "eyes-happy", label: "Happy eyes", does: "after a good run or a click" },
  { cls: "eyes-closed", label: "Closed eyes", does: "while asleep" },
  { cls: "m-smile", label: "Smile", does: "shown normally" },
  { cls: "m-o", label: "Round mouth", does: "while thinking, asleep or carried" },
  { cls: "m-worry", label: "Worried mouth", does: "after a failed run" },
  { cls: "bot-tint", label: "Red tint", does: "after a failed run" },
  { cls: "bot-look", label: "Looks around", does: "the eyes follow the pointer" },
  { cls: "bot-floaty", label: "Floats", does: "the bot floats up and down" },
  { cls: "bot-shadow", label: "Shadow", does: "shrinks as the bot floats up" },
];
const PART_LABEL = new Map(MOOD_PARTS.map((p) => [p.cls, p.label.toLowerCase()]));
/** Classes that say how a part moves, not what it is. */
const NOT_A_NAME = new Set(["bot-blink", "bot-look", "bot-floaty"]);

/** Every tag of the drawing with its attributes (`<path d="…" fill="…">`), in order. */
const TAG = /<([a-zA-Z][\w:-]*)((?:\s+[\w:-]+\s*=\s*(?:"[^"]*"|'[^']*'))*)\s*\/?>/g;
const ATTR = /([\w:-]+)\s*=\s*("([^"]*)"|'([^']*)')/g;

/** The mood classes the drawing has. */
export function partsOf(svg: string): Set<string> {
  const out = new Set<string>();
  for (const t of svg.matchAll(TAG))
    for (const a of t[2].matchAll(ATTR)) if (a[1] === "class") for (const c of (a[3] ?? a[4]).split(/\s+/)) if (PART_LABEL.has(c)) out.add(c);
  return out;
}

/** One colour of the bot: how it is written the first time, how often it is used and what uses it. */
export interface BotColor {
  hex: string;
  uses: number;
  /** Names of what uses it ("tail", "happy eyes", "fur gradient"), first ones first. */
  parts: string[];
}

interface Found {
  hex: string;
  part: string | null;
  start: number;
  end: number;
}

/** Colours in one value at `offset` (none in a `url(…)`, which names a gradient). */
function colorsIn(value: string, offset: number, part: string | null): Found[] {
  if (/url\s*\(/i.test(value)) return [];
  const out: Found[] = [];
  for (const m of value.matchAll(COLOR)) {
    const start = offset + m.index! + m[1].length;
    out.push({ hex: hexOf(m[2]), part, start, end: start + m[2].length });
  }
  return out;
}

/** What to call an element: its first class or id that says what it is, else nothing. A gradient's stops are numbered (`skin gradient stop 2`). */
function nameOf(tag: string, attrs: Map<string, string>, gradient: { name: string; stops: number } | null): string | null {
  if (tag === "stop") return `${gradient?.name ? `${gradient.name} gradient` : "gradient"} stop ${gradient ? ++gradient.stops : 1}`;
  for (const c of (attrs.get("class") ?? "").split(/\s+/)) {
    if (!c || NOT_A_NAME.has(c)) continue;
    return PART_LABEL.get(c) ?? c.replace(/-/g, " ");
  }
  const id = attrs.get("id");
  return id ? id.replace(/-/g, " ") : null;
}

/** A `<g>` (named or not) opened, or one closed: what a shape without a name of its own is called by. */
const GROUP = /<g\b((?:\s+[\w:-]+\s*=\s*(?:"[^"]*"|'[^']*'))*)\s*(\/?)>|<\/g\s*>/g;

function svgColors(svg: string): Found[] {
  const out: Found[] = [];
  let gradient: { name: string; stops: number } | null = null;
  // The names of the groups open at each tag, read alongside the tags.
  const groups: (string | null)[] = [];
  const marks = [...svg.matchAll(GROUP)];
  let mark = 0;
  for (const t of svg.matchAll(TAG)) {
    for (; mark < marks.length && marks[mark].index! < t.index!; mark++) {
      const g = marks[mark];
      if (g[0].startsWith("</")) groups.pop();
      else if (!g[2]) {
        const attrs = new Map([...g[1].matchAll(ATTR)].map((a) => [a[1], a[3] ?? a[4]] as const));
        groups.push(nameOf("g", attrs, null) ?? groups[groups.length - 1] ?? null);
      }
    }
    const tag = t[1];
    const attrs = new Map<string, string>();
    const values: { name: string; value: string; at: number }[] = [];
    for (const a of t[2].matchAll(ATTR)) {
      const value = a[3] ?? a[4];
      attrs.set(a[1], value);
      // Where the value starts in the drawing: after the tag's name and the attribute's `name="`.
      values.push({ name: a[1], value, at: t.index! + 1 + tag.length + a.index! + a[0].length - 1 - value.length });
    }
    if (/^(linear|radial)Gradient$/.test(tag)) gradient = { name: attrs.get("id")?.replace(/-/g, " ") ?? "", stops: 0 };
    // A shape without a name of its own is named by its group (the whites of `<g class="eyes-open">`).
    const part = nameOf(tag, attrs, gradient) ?? (tag === "g" ? null : (groups[groups.length - 1] ?? null));
    for (const v of values) if (COLOR_PROPS.has(v.name)) out.push(...colorsIn(v.value, v.at, part && v.name === "stroke" ? `${part} outline` : part));
  }
  return out;
}

// ---------------------------------------------------------------- the CSS

/** A declaration of the CSS: where its value is, and the rule it is in. */
interface Decl {
  prop: string;
  /** The value with its comments blanked (each character a space: offsets are the CSS's). */
  value: string;
  /** Where the value starts in the CSS (trimmed). */
  start: number;
  /** The rule's selector; null in a keyframe. */
  selector: string | null;
  /** In `@media (prefers-reduced-motion: reduce)`: the bot's motion for people who asked for less. */
  reduced: boolean;
}

/** The CSS with its comments blanked: the same length, so a place in one is the place in the other. */
const blank = (css: string) => css.replace(/\/\*[\s\S]*?(\*\/|$)/g, (c) => c.replace(/[^\n]/g, " "));

/**
 * The declarations of `css` in order, with where they are: what the Simple
 * tab reads and changes. It reads what the pack check keeps (style rules,
 * @media around them, @keyframes), without comments, and skips quotes.
 */
function declarations(css: string): Decl[] {
  const src = blank(css);
  const out: Decl[] = [];
  const stack: string[] = [];
  let seg = 0;
  let quote = "";
  const end = (i: number) => {
    const head = stack[stack.length - 1];
    if (head == null || head.startsWith("@")) return;
    const inFrames = stack.length > 1 && /^@(-webkit-)?keyframes\b/i.test(stack[stack.length - 2]);
    const text = src.slice(seg, i);
    const colon = text.indexOf(":");
    if (colon < 0) return;
    const prop = text.slice(0, colon).trim().toLowerCase();
    const raw = text.slice(colon + 1);
    const value = raw.trim();
    if (!prop || !value) return;
    const reduced = stack.some((h) => /^@media\s*\(\s*prefers-reduced-motion\s*:\s*reduce\s*\)$/i.test(h));
    out.push({ prop, value, start: seg + colon + 1 + (raw.length - raw.trimStart().length), selector: inFrames ? null : head, reduced });
  };
  for (let i = 0; i < src.length; i++) {
    const c = src[i];
    if (quote) {
      if (c === quote) quote = "";
      continue;
    }
    if (c === '"' || c === "'") quote = c;
    else if (c === "{") {
      stack.push(src.slice(seg, i).trim());
      seg = i + 1;
    } else if (c === ";") {
      end(i);
      seg = i + 1;
    } else if (c === "}") {
      end(i);
      stack.pop();
      seg = i + 1;
    }
  }
  return out;
}

/** The keyframes the CSS defines, in order. */
function keyframesOf(css: string): string[] {
  const out: string[] = [];
  for (const m of blank(css).matchAll(/@(?:-webkit-)?keyframes\s+([\w-]+)\s*\{/gi)) if (!out.includes(m[1])) out.push(m[1]);
  return out;
}

/** What a rule styles once its `:scope` state is taken off, one per selector: `:scope.is-think .tail` styles `.tail`. */
const targets = (selector: string) => selector.split(",").map((s) => s.trim().replace(/^:scope(?:\.is-[a-z]+|\[[^\]]*\])*\s+/, ""));

/** The parts of an `animation` value (one per animation, split at commas outside parentheses). */
function parts(value: string): { text: string; start: number }[] {
  const out: { text: string; start: number }[] = [];
  let depth = 0;
  let from = 0;
  for (let i = 0; i <= value.length; i++) {
    const c = value[i];
    if (c === "(") depth++;
    else if (c === ")") depth = Math.max(0, depth - 1);
    else if ((c === "," && depth === 0) || i === value.length) {
      const raw = value.slice(from, i);
      out.push({ text: raw.trim(), start: from + raw.length - raw.trimStart().length });
      from = i + 1;
    }
  }
  return out.filter((p) => p.text);
}
const words = (s: string) => s.split(/\s+/);
const TIME = /(^|\s)(\d*\.?\d+)(ms|s)(?=\s|$)/;
/** The shortest and the longest loop Slower and Faster make (one already past them is left as it is). */
export const MIN_LOOP_MS = 100;
export const MAX_LOOP_MS = 60_000;

/** A time scaled by `by`, written as short as it reads (`2s` × 0.8 = `1.6s`); null when it stays as it is. */
function scaleTime(n: string, unit: string, by: number): string | null {
  const was = Number(n) * (unit === "s" ? 1000 : 1);
  // 0s is no time at all, and a time past a limit isn't pushed further past it.
  if (!was || (by < 1 && was <= MIN_LOOP_MS) || (by > 1 && was >= MAX_LOOP_MS)) return null;
  const ms = by < 1 ? Math.max(MIN_LOOP_MS, was * by) : Math.min(MAX_LOOP_MS, was * by);
  return unit === "s" ? `${Number((ms / 1000).toFixed(2))}s` : `${Math.round(ms)}ms`;
}

/** The first time in `text` (an animation's duration) scaled, as an edit at `offset`. */
function scaleFirst(text: string, offset: number, by: number): Edit | null {
  const m = TIME.exec(text);
  if (!m) return null;
  const to = scaleTime(m[2], m[3], by);
  if (to == null) return null;
  const start = offset + m.index + m[1].length;
  return { start, end: start + m[2].length + m[3].length, text: to };
}

/** One of the bot's own animations, as the Simple tab shows it. */
export interface BotAnimation {
  name: string;
  /** What it moves (the selectors that use it, without their `:scope` state). */
  moves: string[];
  /** Every `animation` that names it is paused. */
  off: boolean;
  /** It is used in an `animation` shorthand (what Slower and Faster change). */
  used: boolean;
  /**
   * On and Off can say it: it is named only in `animation` shorthands, and
   * nothing it moves has its own `animation-play-state` or `animation-name`
   * (or `!important`), which would play or pause it whatever the switch says.
   */
  switchable: boolean;
}

/** Where each animation is named in an `animation` shorthand: the part's text and its place in the CSS. */
function uses(decls: Decl[], name: string) {
  const out: { decl: Decl; text: string; start: number }[] = [];
  for (const d of decls)
    if (d.prop === "animation" && d.selector != null)
      for (const p of parts(d.value)) if (words(p.text).includes(name)) out.push({ decl: d, text: p.text, start: d.start + p.start });
  return out;
}

// ---------------------------------------------------------------- what the tab reads

/** The bot's colours, in the order they first appear (the drawing, then the CSS). */
export function colorsOf(svg: string, css: string): BotColor[] {
  const found = [...svgColors(svg), ...cssColors(css)];
  const byHex = new Map<string, BotColor>();
  for (const f of found) {
    const c = byHex.get(f.hex) ?? { hex: f.hex, uses: 0, parts: [] };
    c.uses++;
    if (f.part && !c.parts.includes(f.part)) c.parts.push(f.part);
    byHex.set(f.hex, c);
  }
  return [...byHex.values()];
}

function cssColors(css: string): Found[] {
  return declarations(css).flatMap((d) => {
    if (!COLOR_PROPS.has(d.prop)) return [];
    const what = d.selector ? targets(d.selector).join(", ").replace(/[.#]/g, "").replace(/-/g, " ") : "an animation";
    return colorsIn(d.value, d.start, d.prop === "stroke" ? `${what} outline` : what);
  });
}

/** Every use of colour `from` (any way it is written) made `to`, in the drawing and the CSS. */
export function setColor(svg: string, css: string, from: string, to: string): { svg: string; css: string } {
  const want = hexOf(from);
  const edits = (list: Found[]) => list.filter((f) => f.hex === want).map((f) => ({ start: f.start, end: f.end, text: to }));
  return { svg: apply(svg, edits(svgColors(svg))), css: apply(css, edits(cssColors(css))) };
}

/** The animations the CSS defines, with what they move and whether they are paused. */
export function animationsOf(css: string): BotAnimation[] {
  const decls = declarations(css);
  return keyframesOf(css).map((name) => {
    const at = uses(decls, name);
    const moves = [...new Set(at.flatMap((u) => targets(u.decl.selector!)))];
    const mine = new Set(moves);
    const other = decls.some(
      (d) =>
        d.selector != null &&
        ((d.prop === "animation-play-state" && targets(d.selector).some((t) => mine.has(t))) ||
          (d.prop === "animation-name" && (words(d.value).includes(name) || targets(d.selector).some((t) => mine.has(t))))),
    );
    const important = at.some((u) => /!\s*important/i.test(u.decl.value));
    return {
      name,
      moves,
      off: at.length > 0 && at.every((u) => words(u.text).includes("paused")),
      used: at.length > 0,
      switchable: at.length > 0 && !other && !important,
    };
  });
}

/**
 * Animation `name` paused (`off`) or playing: `paused` added to or taken
 * from every `animation` that names it. A paused animation holds its first
 * frame, and the keyframes stay, so it can be played again.
 */
export function setAnimationOff(css: string, name: string, off: boolean): string {
  const edits: Edit[] = [];
  for (const u of uses(declarations(css), name)) {
    if (off && !words(u.text).includes("paused")) {
      const at = u.start + u.text.length;
      edits.push({ start: at, end: at, text: " paused" });
    }
    // Only the word goes: the rest of the value stays as it is written.
    if (!off)
      for (const m of u.text.matchAll(/(^|\s+)paused(?=\s|$)/g)) {
        const start = u.start + m.index!;
        edits.push({ start, end: start + m[0].length, text: "" });
      }
  }
  return apply(css, edits);
}

/**
 * Animations played `by` times as long (below 1: faster). `name`: only
 * that one, with the `animation-duration` of rules that style what it
 * moves (`:scope.is-think .tail { animation-duration: .4s }` for the tail's
 * wag) when nothing else animates there; without it, every animation. The
 * rules for reduced motion are left as they are.
 */
export function scaleAnimations(css: string, by: number, name?: string): string {
  const decls = declarations(css).filter((d) => d.selector != null && !d.reduced);
  const edits: Edit[] = [];
  const scale = (text: string, at: number) => {
    const e = scaleFirst(text, at, by);
    if (e) edits.push(e);
  };
  if (name == null) {
    for (const d of decls) if (d.prop === "animation" || d.prop === "animation-duration") for (const p of parts(d.value)) scale(p.text, d.start + p.start);
    return apply(css, edits);
  }
  const at = uses(decls, name);
  for (const u of at) scale(u.text, u.start);
  // What animates each target: a duration there belongs to `name` only when it is alone.
  const frames = keyframesOf(css);
  const named = new Map<string, Set<string>>();
  for (const d of decls)
    if (d.prop === "animation" || d.prop === "animation-name")
      for (const t of targets(d.selector!)) {
        const set = named.get(t) ?? new Set<string>();
        for (const w of words(d.value.replace(/,/g, " "))) if (frames.includes(w)) set.add(w);
        named.set(t, set);
      }
  const mine = new Set(at.flatMap((u) => targets(u.decl.selector!)));
  for (const d of decls) {
    if (d.prop !== "animation-duration") continue;
    const alone = targets(d.selector!).every((t) => mine.has(t) && named.get(t)?.size === 1);
    if (alone) scale(d.value, d.start);
  }
  return apply(css, edits);
}
