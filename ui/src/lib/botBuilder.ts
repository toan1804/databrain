// "Build a bot" (BotBuilder.tsx): a bot pack put together from parts the
// user picks (a body, eyes, a mouth, an extra, colours and an idle
// animation), for people who don't write SVG or CSS. Every bot it builds
// has each part the moods use (BotCharacter.tsx's class names: open,
// happy and closed eyes, the three mouths, the red tint in the body's
// shape, the shadow) and passes the pack check whole (botPack.ts), which
// still runs on it like on any pack.

export const BODIES = [
  { id: "round", label: "Round" },
  { id: "square", label: "Square" },
  { id: "egg", label: "Egg" },
  { id: "blob", label: "Blob" },
  { id: "ghost", label: "Ghost" },
] as const;
export const EYES = [
  { id: "dots", label: "Dots" },
  { id: "big", label: "Big" },
  { id: "ovals", label: "Ovals" },
] as const;
export const MOUTHS = [
  { id: "smile", label: "Smile" },
  { id: "grin", label: "Grin" },
  { id: "cat", label: "Cat" },
] as const;
export const EXTRAS = [
  { id: "none", label: "None" },
  { id: "antenna", label: "Antenna" },
  { id: "ears", label: "Cat ears" },
  { id: "horns", label: "Horns" },
  { id: "hat", label: "Top hat" },
  { id: "bow", label: "Bow" },
  { id: "sprout", label: "Sprout" },
] as const;
export const IDLES = [
  { id: "still", label: "None" },
  { id: "sway", label: "Sway" },
  { id: "bounce", label: "Bounce" },
  { id: "wiggle", label: "Wiggle" },
] as const;
/** Colour sets to start from: body, extra, face. */
export const PALETTES = [
  { id: "sky", label: "Sky", body: "#38bdf8", accent: "#fbbf24", face: "#0c4a6e" },
  { id: "mint", label: "Mint", body: "#34d399", accent: "#f472b6", face: "#064e3b" },
  { id: "peach", label: "Peach", body: "#fb923c", accent: "#fde047", face: "#7c2d12" },
  { id: "grape", label: "Grape", body: "#a78bfa", accent: "#facc15", face: "#3b0764" },
  { id: "slate", label: "Slate", body: "#94a3b8", accent: "#f43f5e", face: "#0f172a" },
  { id: "rose", label: "Rose", body: "#fb7185", accent: "#fef08a", face: "#881337" },
] as const;

type Id<T extends readonly { id: string }[]> = T[number]["id"];

/** What the user picked. */
export interface BotParts {
  body: Id<typeof BODIES>;
  eyes: Id<typeof EYES>;
  mouth: Id<typeof MOUTHS>;
  extra: Id<typeof EXTRAS>;
  idle: Id<typeof IDLES>;
  cheeks: boolean;
  /** `#rrggbb` each. */
  bodyColor: string;
  accent: string;
  face: string;
}

export const DEFAULT_PARTS: BotParts = {
  body: "round",
  eyes: "big",
  mouth: "smile",
  extra: "antenna",
  idle: "sway",
  cheeks: true,
  bodyColor: PALETTES[0].body,
  accent: PALETTES[0].accent,
  face: PALETTES[0].face,
};

const HEX = /^#[0-9a-f]{6}$/i;
/** A colour as the drawing may hold it: `#rrggbb`, or `fallback` for anything else. */
const color = (c: string, fallback: string) => (HEX.test(c) ? c.toLowerCase() : fallback);

/** `a` mixed with `b`: `t` of the way from one to the other. */
export function mix(a: string, b: string, t: number): string {
  const ch = (h: string, i: number) => parseInt(h.slice(1 + 2 * i, 3 + 2 * i), 16);
  return `#${[0, 1, 2]
    .map((i) =>
      Math.round(ch(a, i) + (ch(b, i) - ch(a, i)) * t)
        .toString(16)
        .padStart(2, "0"),
    )
    .join("")}`;
}

/** Each body: its shape (with the attributes given), where its top is (for the extras) and its bottom (for the jets). */
const BODY: Record<BotParts["body"], { top: number; bottom: number; shape: (attrs: string) => string }> = {
  round: { top: 26, bottom: 86, shape: (a) => `<circle cx="50" cy="56" r="30" ${a}/>` },
  square: { top: 28, bottom: 86, shape: (a) => `<rect x="21" y="28" width="58" height="58" rx="14" ${a}/>` },
  egg: { top: 27, bottom: 89, shape: (a) => `<ellipse cx="50" cy="58" rx="26" ry="31" ${a}/>` },
  blob: {
    top: 25,
    bottom: 89,
    shape: (a) => `<path d="M50 25c16 0 31 10 31 28 0 10 3 14 3 20 0 10-14 16-34 16S16 83 16 73c0-6 3-10 3-20 0-18 15-28 31-28z" ${a}/>`,
  },
  ghost: { top: 28, bottom: 86, shape: (a) => `<path d="M22 56a28 28 0 0 1 56 0v30l-7-5-7 5-7-5-7 5-7-5-7 5-7-5-7 5z" ${a}/>` },
};

/** Both eyes from one at x = 40 (the other mirrored at 60). */
const pair = (f: (x: number, d: number) => string) => f(40, 1) + f(60, -1);

function eyes(kind: BotParts["eyes"], face: string): string {
  if (kind === "dots") return pair((x) => `<circle cx="${x}" cy="52" r="4.5" fill="${face}"/>`);
  if (kind === "ovals")
    return pair((x) => `<ellipse cx="${x}" cy="51" rx="3.2" ry="5" fill="${face}"/><circle cx="${x + 1.2}" cy="49.2" r="1.2" fill="#ffffff"/>`);
  return pair(
    (x, d) =>
      `<circle cx="${x - d}" cy="51" r="7.5" fill="#ffffff"/><circle cx="${x}" cy="52" r="3.8" fill="${face}"/><circle cx="${x + 1.5}" cy="50.2" r="1.3" fill="#ffffff"/>`,
  );
}

function smile(kind: BotParts["mouth"], face: string): string {
  const line = `stroke="${face}" stroke-width="2.4" stroke-linecap="round" fill="none"`;
  if (kind === "grin") return `<path class="m-smile" d="M42 62h16q-1.5 9-8 9t-8-9z" fill="${face}"/>`;
  if (kind === "cat") return `<path class="m-smile" d="M43 63q3.5 3.5 7 0q3.5 3.5 7 0" ${line}/>`;
  return `<path class="m-smile" d="M44 64q6 5 12 0" ${line}/>`;
}

/** An extra: drawn behind the body (`back`) or over it. */
function extra(kind: BotParts["extra"], t: number, c: { body: string; accent: string; dark: string }): { back: boolean; svg: string } | null {
  switch (kind) {
    case "none":
      return null;
    case "antenna":
      return {
        back: true,
        svg: `<path d="M50 ${t + 2}v-13" stroke="${c.dark}" stroke-width="3" stroke-linecap="round"/><circle cx="50" cy="${t - 12}" r="4" fill="${c.accent}"/>`,
      };
    case "ears":
      return {
        back: true,
        svg:
          `<polygon points="27,${t + 14} 31,${t - 10} 46,${t + 4}" fill="${c.body}"/><polygon points="73,${t + 14} 69,${t - 10} 54,${t + 4}" fill="${c.body}"/>` +
          `<polygon points="30,${t + 9} 32,${t - 3} 41,${t + 5}" fill="${c.accent}"/><polygon points="70,${t + 9} 68,${t - 3} 59,${t + 5}" fill="${c.accent}"/>`,
      };
    case "horns":
      return {
        back: true,
        svg: `<path d="M34 ${t + 6}q-6-12 2-18q-1 9 6 14z" fill="${c.accent}"/><path d="M66 ${t + 6}q6-12-2-18q1 9-6 14z" fill="${c.accent}"/>`,
      };
    case "hat":
      return {
        back: false,
        svg:
          `<rect x="36" y="${t - 16}" width="28" height="16" rx="2" fill="${c.accent}"/>` +
          `<rect x="36" y="${t - 6}" width="28" height="3" fill="${c.dark}"/><rect x="30" y="${t - 2}" width="40" height="4" rx="2" fill="${c.accent}"/>`,
      };
    case "bow":
      return {
        back: false,
        svg: `<path d="M62 ${t + 4}l-9-6v12zM62 ${t + 4}l9-6v12z" fill="${c.accent}"/><circle cx="62" cy="${t + 4}" r="2.6" fill="${c.dark}"/>`,
      };
    case "sprout":
      return {
        back: true,
        svg:
          `<path d="M50 ${t + 3}q0-8-2-12" stroke="${c.dark}" stroke-width="2.4" stroke-linecap="round" fill="none"/>` +
          `<path d="M48 ${t - 9}q-10-5-13 3q8 5 13-3z" fill="${c.accent}"/><path d="M48 ${t - 9}q8-7 12-1q-6 6-12 1z" fill="${c.accent}"/>`,
      };
  }
}

/** The idle animation's CSS: what moves, around where, and how it changes with the mood. */
function idleCss(p: BotParts, top: number): string {
  if (p.idle === "still") return "";
  const [what, origin, frames, time] =
    p.idle === "sway"
      ? p.extra === "none"
        ? [".whole", "50px 88px", "0%, 100% { rotate: -3deg; } 50% { rotate: 3deg; }", 2.4]
        : [".extra", `50px ${top}px`, "0%, 100% { rotate: -8deg; } 50% { rotate: 8deg; }", 2]
      : p.idle === "bounce"
        ? [".squish", "50px 88px", "0%, 100% { scale: 1 1; } 50% { scale: 1.05 .95; }", 1.6]
        : [".whole", "50px 88px", "0%, 15%, 45%, 100% { rotate: 0deg; } 25% { rotate: -5deg; } 35% { rotate: 5deg; }", 2.4];
  return [
    `${what} { transform-origin: ${origin}; animation: ${p.idle} ${time}s ease-in-out infinite; }`,
    `@keyframes ${p.idle} { ${frames} }`,
    `:scope.is-think ${what} { animation-duration: ${Number((time / 3).toFixed(2))}s; }`,
    `:scope.is-sleep ${what} { animation-duration: ${time * 2}s; }`,
    `@media (prefers-reduced-motion: reduce) { ${what} { animation: none; } }`,
  ].join("\n");
}

/** Where the jets go for a body: just under it (percent from the top of the box). */
export const jetTopFor = (body: BotParts["body"]) => (BODY[body] ?? BODY.round).bottom + 2;

/** Names each shape of a part (`<path class="horns" …>`), so the editor's Simple tab can say what uses a colour. */
const named = (name: string, svg: string) => svg.replace(/<(\w+) /g, `<$1 class="${name}" `);

/** The bot's drawing and CSS from the parts picked. */
export function buildBot(parts: BotParts): { svg: string; css: string } {
  const body = color(parts.bodyColor, DEFAULT_PARTS.bodyColor);
  const accent = color(parts.accent, DEFAULT_PARTS.accent);
  const face = color(parts.face, DEFAULT_PARTS.face);
  const light = mix(body, "#ffffff", 0.7);
  const dark = mix(body, "#000000", 0.45);
  const b = BODY[parts.body] ?? BODY.round;
  const top = b.top;
  const ex = extra(parts.extra, top, { body, accent, dark });
  if (ex) ex.svg = named(parts.extra, ex.svg);
  const wrap = (svg: string) => `\n      <g class="extra">${svg}</g>`;
  const line = `stroke="${face}" stroke-width="2.6" stroke-linecap="round" fill="none"`;
  const svg = `<svg viewBox="0 0 100 100">
  <defs>
    <radialGradient id="skin" cx="40%" cy="30%" r="80%">
      <stop offset="0" stop-color="${light}"/>
      <stop offset=".5" stop-color="${body}"/>
      <stop offset="1" stop-color="${dark}"/>
    </radialGradient>
  </defs>
  <ellipse class="bot-shadow" cx="50" cy="92" rx="24" ry="3.5"/>
  <g class="bot-floaty">
    <g class="whole">
    <g class="squish">${ex?.back ? wrap(ex.svg) : ""}
      ${b.shape('class="body" fill="url(#skin)"')}
      ${b.shape('class="bot-tint"')}${
        parts.cheeks
          ? `\n      <g class="cheeks"><ellipse class="cheek" cx="31" cy="62" rx="4.5" ry="2.8" fill="#f472b6" opacity=".55"/><ellipse class="cheek" cx="69" cy="62" rx="4.5" ry="2.8" fill="#f472b6" opacity=".55"/></g>`
          : ""
      }
      <g class="bot-look">
        <g class="eyes-open bot-blink">${eyes(parts.eyes, face)}</g>
        <path class="eyes-happy" d="M35 54q5-6 10 0M55 54q5-6 10 0" ${line}/>
        <path class="eyes-closed" d="M35 52q5 4 10 0M55 52q5 4 10 0" ${line}/>
      </g>
      ${smile(parts.mouth, face)}
      <ellipse class="m-o" cx="50" cy="66" rx="2.6" ry="3.2" fill="${face}"/>
      <path class="m-worry" d="M44 68q6-4 12 0" stroke="${face}" stroke-width="2.4" stroke-linecap="round" fill="none"/>${ex && !ex.back ? wrap(ex.svg) : ""}
    </g>
    </g>
  </g>
</svg>`;
  return { svg, css: idleCss(parts, top) };
}

/** Parts picked at random (`rand` gives 0 ≤ n < 1), for "Surprise me". */
export function randomParts(rand: () => number = Math.random): BotParts {
  const one = <T>(list: readonly T[]) => list[Math.min(list.length - 1, Math.floor(rand() * list.length))];
  const palette = one(PALETTES);
  return {
    body: one(BODIES).id,
    eyes: one(EYES).id,
    mouth: one(MOUTHS).id,
    extra: one(EXTRAS).id,
    idle: one(IDLES).id,
    cheeks: rand() < 0.5,
    bodyColor: palette.body,
    accent: palette.accent,
    face: palette.face,
  };
}
