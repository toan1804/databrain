// Bot packs: session bot characters the user imports, makes with AI or
// edits (Settings → Editor → Session bot). A pack is one JSON file with a
// drawing (SVG) and its animations (CSS). It never runs code: the app can
// reach the user's databases, so everything in a pack is checked here, on
// import and again every time it is drawn (a settings file can be edited by
// hand):
//
// - The SVG goes through DOMPurify's SVG profile. Scripts, event handlers,
//   <foreignObject>, <style>, <image>, <a>, <use>, SMIL animation, `style`
//   attributes, links that are not to the pack's own `#id`s and `url(…)`
//   that is not `url(#id)` are removed, and ids that name something in the
//   page (`head`, `forms`…). Ids get the pack's prefix, so two packs (or a
//   pack and the app) can't clash.
// - The CSS is parsed by the small parser below, which keeps only style
//   rules, @keyframes and @media (prefers-reduced-motion | prefers-color-scheme),
//   with properties from an allowlist (what animates an SVG). Values can't
//   hold quotes, backslashes or a `url(…)` other than `url(#id)`, so nothing
//   is fetched. Every selector is made to pick elements inside the pack's
//   <svg> only (not its box, the figure or the app), and its keyframes are
//   renamed with the pack's prefix.
// - The drawing is painted inside a box with `contain: paint`, so it can't
//   draw over the rest of the app.
//
// The moods work the way they do for the built-in characters, through the
// class names in BotCharacter.tsx (`eyes-open`, `eyes-happy`, `eyes-closed`,
// `m-smile`, `m-o`, `m-worry`, `bot-tint`, `bot-look`, `bot-blink`,
// `bot-floaty`, `bot-shadow`). A pack's CSS styles what is inside its own
// <svg> only; `:scope` in front of a selector says when, by the figure's
// mood or move: `:scope.is-think .tail`, `:scope[data-move="run"] .leg`.

import DOMPurify from "dompurify";
import type { BotMoves } from "./botMotion";

export type { BotMoves };

export const BOT_PACK_FORMAT = "databrain-bot";
/** The whole pack, as JSON. */
export const MAX_PACK_BYTES = 100_000;
/** Elements in the drawing. */
export const MAX_ELEMENTS = 1500;
/** Packs kept in the settings. */
export const MAX_PACKS = 20;
export const MAX_NAME = 40;

export interface BotPack {
  format: typeof BOT_PACK_FORMAT;
  version: 1;
  /** Letters, digits and dashes; unique among the installed packs. */
  id: string;
  name: string;
  author?: string;
  description?: string;
  /** One <svg> element, drawn in the bot's box (its viewBox; 0 0 100 100 if none). */
  svg: string;
  css: string;
  moves: BotMoves;
  /** Where the jets sit, from the top of the box (percent; 86 if not set). */
  jetTop?: number;
}

/** A pack as checked: the pack to keep, and what the check took out (said to the user on import). */
export interface CheckedPack {
  pack: BotPack;
  removed: string[];
}

/** The figure's kind for a pack: `custom:<id>`. */
export const packKind = (id: string) => `custom:${id}` as const;
const ID = /^[a-z0-9][a-z0-9-]{0,31}$/;
/**
 * The prefix of a pack's ids and keyframes in the page. The underscore ends
 * the pack id (which has none), so two packs' names can't meet: pack `a`'s
 * `b-c` is `bp-a_b-c`, pack `a-b`'s `c` is `bp-a-b_c`.
 */
export const packPrefix = (id: string) => `bp-${id}_`;
/** The selector of a pack's figure (what `:scope` stands for). */
export const packScope = (id: string) => `.bot-figure[data-kind="custom:${id}"]`;

const slug = (s: string) =>
  s
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 24) || "bot";

/** An id for a pack: its own (or one from its name) made unique among `taken`. */
export function packId(wanted: string, taken: Iterable<string>): string {
  const used = new Set(taken);
  const base = ID.test(wanted) ? wanted : slug(wanted);
  if (!used.has(base)) return base;
  for (let n = 2; ; n++) {
    const id = `${base.slice(0, 28)}-${n}`;
    if (!used.has(id)) return id;
  }
}

// ---------------------------------------------------------------- SVG

const LOCAL_REF = /^\s*#[\w-]+\s*$/;
/** CSS functions that load an image without url(). */
const IMAGE_FN = /(image-set|image|cross-fade|element|paint|src)\s*\(/i;
const LOCAL_URL = /^url\(\s*#[\w-]+\s*\)$/i;

let purifier: ReturnType<typeof DOMPurify> | null = null;
let notes: string[] = [];

/** A DOMPurify of our own (hooks on it don't touch any other use). */
function purify() {
  if (purifier) return purifier;
  const p = DOMPurify(window);
  p.addHook("uponSanitizeAttribute", (node, data) => {
    const name = data.attrName.toLowerCase();
    const value = data.attrValue;
    const where = `${data.attrName} on <${node.nodeName.toLowerCase()}>`;
    // A backslash is a CSS escape in presentation attributes (`u\72l(…)` is `url(…)`), and quotes or
    // image functions can name a file without url() (`mask="image-set('https://…' 1x)"`): none of them.
    if (/[\\"']/.test(value) || IMAGE_FN.test(value)) {
      data.keepAttr = false;
      notes.push(`a backslash, quote or image function in ${where}`);
      return;
    }
    if (name === "href" || name === "xlink:href") {
      if (!LOCAL_REF.test(value)) {
        data.keepAttr = false;
        notes.push(`a link out of the drawing (${where})`);
      }
      return;
    }
    // Every url(…) must point into the drawing (gradients, filters, clips).
    const urls = value.match(/url\s*\([^)]*\)?/gi) ?? [];
    if (urls.some((u) => !LOCAL_URL.test(u.replace(/\s+/g, "")))) {
      data.keepAttr = false;
      notes.push(`a url() out of the drawing (${where})`);
    }
  });
  purifier = p;
  return p;
}

const SVG_CONFIG = {
  USE_PROFILES: { svg: true, svgFilters: true },
  FORBID_TAGS: ["style", "foreignObject", "image", "a", "script", "iframe", "animate", "animateMotion", "animateTransform", "set"],
  FORBID_ATTR: ["style"],
  RETURN_DOM_FRAGMENT: true as const,
};

const VIEWBOX = /^\s*-?\d+(\.\d+)?(\s+|\s*,\s*)-?\d+(\.\d+)?(\s+|\s*,\s*)\d+(\.\d+)?(\s+|\s*,\s*)\d+(\.\d+)?\s*$/;

/** The drawing as it may be shown: its viewBox and its content (prefixed ids). Throws when there is no drawing to show. */
export function cleanSvg(svg: string, prefix: string): { viewBox: string; body: string; removed: string[] } {
  if (svg.length > MAX_PACK_BYTES) throw new Error("The drawing is too big.");
  const p = purify();
  notes = [];
  const frag = p.sanitize(svg, SVG_CONFIG);
  if (!frag) throw new Error("The drawing can't be read.");
  const removed = [...notes];
  for (const r of p.removed as { element?: Element; attribute?: Attr; from?: Element }[]) {
    // DOMPurify lists the wrapper it parses into, too.
    if (r.element && r.element.nodeType === 1 && !["body", "html", "head"].includes(r.element.nodeName.toLowerCase()))
      removed.push(`<${r.element.nodeName.toLowerCase()}>`);
    else if (r.attribute) {
      const what = `${r.attribute.name} on <${r.from?.nodeName.toLowerCase() ?? "?"}>`;
      if (!removed.some((x) => x.includes(what))) removed.push(what);
    }
  }
  const root = [...frag.children].find((e) => e.nodeName.toLowerCase() === "svg");
  if (!root) throw new Error("The drawing must be one <svg> element.");
  if (root.querySelectorAll("*").length > MAX_ELEMENTS) throw new Error(`The drawing has more than ${MAX_ELEMENTS} elements.`);
  const vb = root.getAttribute("viewBox");
  const viewBox = vb && VIEWBOX.test(vb) ? vb.trim() : "0 0 100 100";
  for (const el of root.querySelectorAll("*")) {
    for (const a of [...el.attributes]) {
      if (a.name === "id") {
        if (/^[\w-]+$/.test(a.value)) el.setAttribute("id", prefix + a.value);
        else el.removeAttribute("id");
      } else if (a.name === "href" || a.name === "xlink:href") {
        el.setAttribute(a.name, `#${prefix}${a.value.trim().slice(1)}`);
      } else if (/url\(/i.test(a.value)) {
        el.setAttribute(a.name, a.value.replace(/url\(\s*#([\w-]+)\s*\)/gi, (_, id) => `url(#${prefix}${id})`));
      }
    }
  }
  return { viewBox, body: root.innerHTML, removed: [...new Set(removed)] };
}

// ---------------------------------------------------------------- CSS

/** What a pack's CSS may set: what draws and moves an SVG. */
const PROPS = new Set([
  "transform",
  "transform-origin",
  "transform-box",
  "translate",
  "rotate",
  "scale",
  "opacity",
  "visibility",
  "display",
  "fill",
  "fill-opacity",
  "fill-rule",
  "stroke",
  "stroke-width",
  "stroke-opacity",
  "stroke-dasharray",
  "stroke-dashoffset",
  "stroke-linecap",
  "stroke-linejoin",
  "stroke-miterlimit",
  "paint-order",
  "vector-effect",
  "color",
  "stop-color",
  "stop-opacity",
  "flood-color",
  "flood-opacity",
  "filter",
  "mix-blend-mode",
  "r",
  "cx",
  "cy",
  "rx",
  "ry",
  "x",
  "y",
  "width",
  "height",
  "font-size",
  "font-weight",
  "font-style",
  "letter-spacing",
  "text-anchor",
  "dominant-baseline",
  "animation",
  "animation-name",
  "animation-duration",
  "animation-timing-function",
  "animation-delay",
  "animation-iteration-count",
  "animation-direction",
  "animation-fill-mode",
  "animation-play-state",
  "transition",
  "transition-property",
  "transition-duration",
  "transition-timing-function",
  "transition-delay",
]);
/** Values: no quotes, backslashes, braces, semicolons, angle brackets or at-signs. */
const VALUE = /^[\w\s#%().,+\-*/!]*$/;
const KEYFRAME_STOP = /^(from|to|\d{1,3}(\.\d+)?%)(\s*,\s*(from|to|\d{1,3}(\.\d+)?%))*$/;
const MEDIA = /^\(\s*prefers-(reduced-motion\s*:\s*(reduce|no-preference)|color-scheme\s*:\s*(dark|light))\s*\)$/;

interface Block {
  /** The text before `{` (a selector, or an at-rule with its prelude), or the whole statement for `@x …;`. */
  head: string;
  /** The text inside the braces; null for a statement without a block. */
  body: string | null;
}

/** Top-level blocks of `src` (comments already out). Quotes are skipped over, so a brace in a string doesn't count. */
function blocks(src: string): Block[] {
  const out: Block[] = [];
  let i = 0;
  while (i < src.length) {
    while (i < src.length && /\s/.test(src[i])) i++;
    if (i >= src.length) break;
    const start = i;
    let quote = "";
    // The head: up to `{`, or `;` for an at-statement.
    while (i < src.length) {
      const c = src[i];
      if (quote) {
        if (c === quote) quote = "";
      } else if (c === '"' || c === "'") quote = c;
      else if (c === "{" || c === ";" || c === "}") break;
      i++;
    }
    const head = src.slice(start, i).trim();
    if (i >= src.length || src[i] === ";" || src[i] === "}") {
      if (head) out.push({ head, body: null });
      i++;
      continue;
    }
    i++; // {
    const bodyStart = i;
    let depth = 1;
    quote = "";
    while (i < src.length && depth > 0) {
      const c = src[i];
      if (quote) {
        if (c === quote) quote = "";
      } else if (c === '"' || c === "'") quote = c;
      else if (c === "{") depth++;
      else if (c === "}") depth--;
      i++;
    }
    out.push({ head, body: src.slice(bodyStart, depth === 0 ? i - 1 : i) });
  }
  return out;
}

/** Splits at commas outside parentheses, brackets and quotes. */
function splitTop(s: string): string[] {
  const out: string[] = [];
  let depth = 0;
  let quote = "";
  let start = 0;
  for (let i = 0; i < s.length; i++) {
    const c = s[i];
    if (quote) {
      if (c === quote) quote = "";
    } else if (c === '"' || c === "'") quote = c;
    else if (c === "(" || c === "[") depth++;
    else if (c === ")" || c === "]") depth = Math.max(0, depth - 1);
    else if (c === "," && depth === 0) {
      out.push(s.slice(start, i));
      start = i + 1;
    }
  }
  out.push(s.slice(start));
  return out.map((x) => x.trim()).filter(Boolean);
}

/** What `:scope` may say about the figure: its mood, its move and its act (`:scope.is-think`, `:scope[data-move="run"]`, `:scope[data-act="yawn"]`). */
const SCOPE_STATE = /^:scope((?:\.is-[a-z]+|\[data-(?:move|act)(?:=(?:"[a-z]+"|[a-z]+))?\])*)\s+(\S[\s\S]*)$/;
/** The functional pseudo-classes a selector may use, with plain arguments (no nesting, no lists, no url()). */
const NTH = /:nth-(?:last-)?(?:child|of-type)\(\s*(?:odd|even|[+-]?\d*n?\s*(?:[+-]\s*\d+)?)\s*\)/gi;
const NOT = /:not\(\s*[\w.#-]+\s*\)/g;
/** Attribute selectors: a name, and a plain value. */
const ATTR = /\[[\w-]+(?:[~|^$*]?=[\w-]+)?\]/g;
/**
 * The rest of a selector once its allowed parts are taken out: names,
 * classes, ids, simple pseudo-classes and combinators. No parentheses or
 * brackets are left, so the selector list splits where the browser splits
 * it (a `url(` or a quote in a selector made them disagree), and nothing
 * can look at the page around the bot (`:has()`, `:is()`, `:root`).
 */
const SELECTOR_REST = /^[\w\s.#:>+~*-]*$/;
// (No :hover: the drawing takes no pointer events, so it would never match.)
const SELECTOR_PSEUDO = /:(?!(?:first-child|last-child|only-child|first-of-type|last-of-type|only-of-type|empty)\b)[\w-]+/;
function plainSelector(rest: string): boolean {
  const left = rest.replace(NTH, "").replace(NOT, "").replace(ATTR, "");
  return SELECTOR_REST.test(left) && !SELECTOR_PSEUDO.test(left);
}

/**
 * A pack's CSS as it may go into the page: scoped to the pack's figure
 * (`scope`), its keyframes and `#id`s with the pack's prefix, anything not
 * allowed taken out (and listed in `removed`).
 */
export function scopeCss(css: string, scope: string, prefix: string, { source = false }: { source?: boolean } = {}): { css: string; removed: string[] } {
  const removed: string[] = [];
  const src = css.replace(/\/\*[\s\S]*?(\*\/|$)/g, " ");
  if (/[\\<]/.test(src)) return { css: "", removed: ["the whole stylesheet (it has a backslash or a <)"] };
  const top = blocks(src);
  // Keyframes the pack defines: their names get the prefix, here and where animations use them.
  const frames = new Set<string>();
  for (const b of top) {
    const m = /^@(-webkit-)?keyframes\s+([\w-]+)$/i.exec(b.head);
    if (m && b.body != null) frames.add(m[2]);
  }
  const rename = (v: string) =>
    splitTop(v)
      .map((part) =>
        part
          .split(/\s+/)
          .map((t) => (frames.has(t) ? prefix + t : t))
          .join(" "),
      )
      .join(", ");

  const decls = (body: string, where: string): string => {
    const out: string[] = [];
    for (const d of body.split(";")) {
      const at = d.indexOf(":");
      if (at < 0) {
        if (d.trim()) removed.push(`"${d.trim().slice(0, 40)}" (${where})`);
        continue;
      }
      const prop = d.slice(0, at).trim().toLowerCase();
      let value = d.slice(at + 1).trim();
      if (!PROPS.has(prop) && !/^--[\w-]+$/.test(prop)) {
        removed.push(`${prop} (${where})`);
        continue;
      }
      const urls = value.match(/url\s*\([^)]*\)?/gi) ?? [];
      if (urls.some((u) => !LOCAL_URL.test(u.replace(/\s+/g, "")))) {
        removed.push(`${prop}: ${value.slice(0, 40)} (${where}: a url() out of the drawing)`);
        continue;
      }
      if (!VALUE.test(value) || IMAGE_FN.test(value)) {
        removed.push(`${prop}: ${value.slice(0, 40)} (${where}: quotes or other characters a value can't have)`);
        continue;
      }
      value = value.replace(/url\(\s*#([\w-]+)\s*\)/gi, (_, id) => `url(#${prefix}${id})`);
      if (prop === "animation" || prop === "animation-name") value = rename(value);
      out.push(`${prop}: ${value}`);
    }
    return out.join("; ");
  };

  // Every rule styles what is inside the pack's drawing, never the drawing's
  // box, the figure or anything around them: the subject of each selector is
  // a descendant of the pack's <svg> (in the box with `contain: paint`).
  // `:scope` only adds the figure's mood or move in front.
  const inside = `${scope}`;
  const selector = (head: string): string | null => {
    const parts: string[] = [];
    for (const part of splitTop(head)) {
      let state = "";
      let rest = part;
      if (part.startsWith(":scope")) {
        const m = SCOPE_STATE.exec(part);
        if (!m) return null;
        state = m[1];
        rest = m[2];
      }
      if (!plainSelector(rest)) return null;
      // `source`: the rule as the pack writes it (what is kept in the settings and exported).
      if (source) parts.push(part.startsWith(":scope") ? `:scope${state} ${rest}` : rest);
      else parts.push(`${inside}${state} .bot-custom > svg ${rest.replace(/#([\w-]+)/g, (_, id) => `#${prefix}${id}`)}`);
    }
    return parts.length ? parts.join(", ") : null;
  };

  const rules = (list: Block[], inMedia: boolean): string[] => {
    const out: string[] = [];
    for (const b of list) {
      if (b.head.startsWith("@")) {
        const kf = /^@(-webkit-)?keyframes\s+([\w-]+)$/i.exec(b.head);
        if (kf && b.body != null && !inMedia) {
          const stops: string[] = [];
          for (const s of blocks(b.body)) {
            if (s.body == null || !KEYFRAME_STOP.test(s.head)) {
              removed.push(`keyframe "${s.head.slice(0, 30)}" in @keyframes ${kf[2]}`);
              continue;
            }
            stops.push(`${s.head} { ${decls(s.body, `@keyframes ${kf[2]}`)} }`);
          }
          out.push(`@keyframes ${prefix}${kf[2]} { ${stops.join(" ")} }`);
          continue;
        }
        const media = /^@media\s+(.+)$/i.exec(b.head);
        if (media && b.body != null && !inMedia && MEDIA.test(media[1].trim())) {
          out.push(`@media ${media[1].trim()} { ${rules(blocks(b.body), true).join(" ")} }`);
          continue;
        }
        removed.push(`the rule ${b.head.split(/\s+/)[0]}`);
        continue;
      }
      if (b.body == null) {
        removed.push(`"${b.head.slice(0, 40)}"`);
        continue;
      }
      const sel = selector(b.head);
      if (!sel) {
        removed.push(`the selector "${b.head.slice(0, 40)}"`);
        continue;
      }
      const kept = decls(b.body, b.head.slice(0, 30));
      if (kept) out.push(`${sel} { ${kept} }`);
    }
    return out;
  };

  return { css: rules(top, false).join("\n"), removed: [...new Set(removed)] };
}

// ---------------------------------------------------------------- packs

const MOVES_DOWN = new Set(["chute", "jet"]);
const MOVES_FLOOR = new Set(["run", "hop", "roll"]);
const text = (v: unknown, max: number) => (typeof v === "string" ? v.trim().slice(0, max) : undefined);

/**
 * Reads a pack (JSON text, or the parsed value) and checks it: what the
 * user imports, the assistant makes, or the settings hold. `taken` are the
 * ids already used (the pack's own id is kept when free). Throws with a
 * message for the user when it isn't a pack DataBrain can show.
 */
export function checkPack(input: string | unknown, taken: Iterable<string> = []): CheckedPack {
  let v: unknown = input;
  if (typeof input === "string") {
    if (input.length > MAX_PACK_BYTES) throw new Error(`The file is over ${MAX_PACK_BYTES / 1000} KB.`);
    try {
      v = JSON.parse(input);
    } catch {
      throw new Error("The file isn't JSON.");
    }
  } else if (JSON.stringify(input ?? null).length > MAX_PACK_BYTES) {
    throw new Error(`The bot is over ${MAX_PACK_BYTES / 1000} KB.`);
  }
  const o = v && typeof v === "object" && !Array.isArray(v) ? (v as Record<string, unknown>) : null;
  if (!o || o.format !== BOT_PACK_FORMAT) throw new Error(`Not a DataBrain bot (its "format" must be "${BOT_PACK_FORMAT}").`);
  if (o.version !== 1) throw new Error("This bot is for another version of DataBrain (its \"version\" must be 1).");
  const name = text(o.name, MAX_NAME);
  if (!name) throw new Error('The bot needs a "name".');
  if (typeof o.svg !== "string" || !o.svg.trim()) throw new Error('The bot needs a drawing ("svg").');
  const id = packId(typeof o.id === "string" ? o.id : name, taken);
  // What is kept is the pack without what the check takes out: an export writes no removed <script> back.
  const art = cleanSvg(o.svg, "");
  const style = scopeCss(typeof o.css === "string" ? o.css : "", "", "", { source: true });
  const m = o.moves && typeof o.moves === "object" ? (o.moves as Record<string, unknown>) : {};
  const moves: BotMoves = {
    down: typeof m.down === "string" && MOVES_DOWN.has(m.down) ? (m.down as BotMoves["down"]) : "chute",
    floor: typeof m.floor === "string" && MOVES_FLOOR.has(m.floor) ? (m.floor as BotMoves["floor"]) : "run",
  };
  const jetTop = typeof o.jetTop === "number" && Number.isFinite(o.jetTop) ? Math.min(100, Math.max(40, o.jetTop)) : undefined;
  const pack: BotPack = {
    format: BOT_PACK_FORMAT,
    version: 1,
    id,
    name,
    ...(text(o.author, 60) ? { author: text(o.author, 60) } : {}),
    ...(text(o.description, 200) ? { description: text(o.description, 200) } : {}),
    // The drawing and CSS without what was taken out (checked again every time they are drawn).
    svg: `<svg viewBox="${art.viewBox}">${art.body}</svg>`,
    css: style.css,
    moves,
    ...(jetTop != null ? { jetTop } : {}),
  };
  return { pack, removed: [...art.removed, ...style.removed.map((r) => `CSS: ${r}`)] };
}

/**
 * The packs in the settings: each checked again; broken ones, repeated ids
 * and any past MAX_PACKS are not shown but kept in `leftovers`, written back
 * with the others (a later version may read them, and nothing the user
 * added is lost by a save).
 */
export function readStoredPacks(v: unknown): { packs: BotPack[]; leftovers: unknown[] } {
  if (!Array.isArray(v)) return { packs: [], leftovers: [] };
  const packs: BotPack[] = [];
  const leftovers: unknown[] = [];
  for (const raw of v) {
    let pack: BotPack | null = null;
    if (packs.length < MAX_PACKS) {
      try {
        const checked = checkPack(raw, packs.map((p) => p.id)).pack;
        const wanted = raw && typeof raw === "object" ? (raw as Record<string, unknown>).id : null;
        if (checked.id === wanted) pack = checked;
      } catch {
        /* not a pack this version can show */
      }
    }
    if (pack) packs.push(pack);
    else leftovers.push(raw);
  }
  return { packs, leftovers };
}

/** The packs in the settings that can be shown (see readStoredPacks). */
export const parseStoredPacks = (v: unknown): BotPack[] => readStoredPacks(v).packs;

/** A pack as a file to share (the same JSON it was read from). */
export function packFile(pack: BotPack): string {
  return JSON.stringify(pack, null, 2) + "\n";
}

/** What a pack draws, checked: memoized per pack (the check runs once per change, not per frame). */
const drawn = new Map<string, { key: string; art: { viewBox: string; body: string }; css: string }>();
export function drawPack(pack: BotPack): { viewBox: string; body: string; css: string } {
  const key = `${pack.svg}\u0000${pack.css}`;
  const hit = drawn.get(pack.id);
  if (hit && hit.key === key) return { ...hit.art, css: hit.css };
  const prefix = packPrefix(pack.id);
  let art = { viewBox: "0 0 100 100", body: "" };
  try {
    const a = cleanSvg(pack.svg, prefix);
    art = { viewBox: a.viewBox, body: a.body };
  } catch {
    /* nothing to draw */
  }
  const css = scopeCss(pack.css, packScope(pack.id), prefix).css;
  drawn.set(pack.id, { key, art, css });
  return { ...art, css };
}
