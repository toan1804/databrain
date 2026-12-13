import { forwardRef, useId, useLayoutEffect, type ComponentType, type CSSProperties, type ReactNode } from "react";
import { isKind, type BotId, type BotKind, type BotMood } from "../lib/botMotion";
import { drawPack, type BotPack } from "../lib/botPack";

// The session bot's characters: inline SVG (a few KB each, no images) moved
// by the `bot-*` rules in index.css. Every character has the same parts, so
// one set of rules switches their expressions: `eyes-open` (blinking, they
// follow the pointer through --lx/--ly), `eyes-happy`, `eyes-closed`, and the
// mouths `m-smile`, `m-o` and `m-worry`; `tint` reddens it after a failed run.

const round = { fill: "none", strokeLinecap: "round" } as const;

function Face({ color, eyes, y, mouthY }: { color: string; eyes: (x: number) => ReactNode; y: number; mouthY: number }) {
  return (
    <>
      <g className="bot-look">
        <g className="eyes-open bot-blink">
          {eyes(41)}
          {eyes(59)}
        </g>
        <path className="eyes-happy" d={`M37 ${y + 1}q4-5.5 8 0M55 ${y + 1}q4-5.5 8 0`} stroke={color} strokeWidth="2.6" {...round} />
        <path className="eyes-closed" d={`M37 ${y - 1}q4 3.5 8 0M55 ${y - 1}q4 3.5 8 0`} stroke={color} strokeWidth="2.4" {...round} />
      </g>
      <path className="m-smile" d={`M45 ${mouthY}q5 4 10 0`} stroke={color} strokeWidth="2.3" {...round} />
      <ellipse className="m-o" cx="50" cy={mouthY + 2} rx="2.2" ry="2.8" fill={color} />
      <path className="m-worry" d={`M45 ${mouthY + 3}q5-3.5 10 0`} stroke={color} strokeWidth="2.3" {...round} />
    </>
  );
}

const dotEyes = (color: string, y: number) =>
  function DotEye(x: number) {
    return (
      <g key={x}>
        <ellipse cx={x} cy={y} rx="4" ry="5" fill={color} />
        <circle cx={x + 1.4} cy={y - 1.9} r="1.5" fill="#fff" />
      </g>
    );
  };

const cheeks = (y: number, fill = "#f9a8d4", dx = 18) => (
  <>
    <ellipse cx={50 - dx} cy={y} rx="4.2" ry="2.5" fill={fill} opacity=".7" />
    <ellipse cx={50 + dx} cy={y} rx="4.2" ry="2.5" fill={fill} opacity=".7" />
  </>
);

function Brainy({ u }: { u: string }) {
  const shape = "M30 70C17 70 12 57 19 49C12 39 21 26 33 29C35 19 47 17 50 24C53 17 65 19 67 29C79 26 88 39 81 49C88 57 83 70 70 70Z";
  const folds = ["M50 25C47 30 53 34 50 40", "M31 35q7 1 7 8", "M69 35q-7 1-7 8", "M21 46q6-3 10 2", "M79 46q-6-3-10 2"];
  return (
    <>
      <defs>
        <radialGradient id={`${u}b`} cx="40%" cy="30%" r="80%">
          <stop offset="0" stopColor="#fdf2f8" />
          <stop offset=".45" stopColor="#f9a8d4" />
          <stop offset="1" stopColor="#db2777" />
        </radialGradient>
      </defs>
      <ellipse className="bot-shadow" cx="50" cy="92" rx="24" ry="3.5" />
      <g className="bot-floaty">
        <g className="brainy-leg-l">
          <path d="M42 68v14" stroke="#be185d" strokeWidth="3" strokeLinecap="round" />
          <ellipse cx="40" cy="84" rx="5.5" ry="2.8" fill="#be185d" />
        </g>
        <g className="brainy-leg-r">
          <path d="M58 68v14" stroke="#be185d" strokeWidth="3" strokeLinecap="round" />
          <ellipse cx="60" cy="84" rx="5.5" ry="2.8" fill="#be185d" />
        </g>
        <path d={shape} fill={`url(#${u}b)`} stroke="#be185d" strokeWidth="1.5" />
        <path className="bot-tint" d={shape} />
        <g fill="none" stroke="#be185d" strokeOpacity=".45" strokeWidth="1.8" strokeLinecap="round">
          {folds.map((d) => (
            <path key={d} d={d} />
          ))}
        </g>
        <g className="brainy-neurons">
          {folds.map((d) => (
            <path key={d} d={d} />
          ))}
        </g>
        <ellipse cx="37" cy="33" rx="5" ry="2.6" fill="#fff" opacity=".6" transform="rotate(-25 37 33)" />
        <Face color="#500724" eyes={dotEyes("#500724", 53)} y={53} mouthY={60} />
        {cheeks(60, "#fb7185")}
      </g>
    </>
  );
}

function Nova({ u }: { u: string }) {
  return (
    <>
      <defs>
        <radialGradient id={`${u}b`} cx="35%" cy="30%" r="80%">
          <stop offset="0" stopColor="#eef2ff" />
          <stop offset=".38" stopColor="#a5b4fc" />
          <stop offset=".75" stopColor="#6366f1" />
          <stop offset="1" stopColor="#3730a3" />
        </radialGradient>
        <radialGradient id={`${u}a`}>
          <stop offset=".45" stopColor="#818cf8" stopOpacity=".6" />
          <stop offset="1" stopColor="#818cf8" stopOpacity="0" />
        </radialGradient>
      </defs>
      <circle className="nova-aura" cx="50" cy="52" r="48" fill={`url(#${u}a)`} />
      <g className="nova-orbit">
        <circle cx="50" cy="9" r="2.8" fill="#fff" />
        <circle cx="91" cy="60" r="2" fill="#c7d2fe" />
        <circle cx="15" cy="78" r="2.3" fill="#f9a8d4" />
      </g>
      <g className="bot-floaty">
        <g className="nova-ball">
          <circle cx="50" cy="52" r="30" fill={`url(#${u}b)`} />
          <circle className="bot-tint" cx="50" cy="52" r="30" />
          <ellipse cx="39" cy="37" rx="10" ry="5" fill="#fff" opacity=".6" transform="rotate(-30 39 37)" />
          <g className="bot-look">
            <g className="eyes-open bot-blink">
              <rect x="38" y="45" width="7.5" height="12" rx="3.75" fill="#fff" />
              <rect x="54.5" y="45" width="7.5" height="12" rx="3.75" fill="#fff" />
            </g>
            <path className="eyes-happy" d="M37 53q4.75-6 9.5 0M53.5 53q4.75-6 9.5 0" stroke="#fff" strokeWidth="3" {...round} />
            <path className="eyes-closed" d="M37 51q4.75 4 9.5 0M53.5 51q4.75 4 9.5 0" stroke="#fff" strokeWidth="2.6" {...round} />
          </g>
          {cheeks(61, "#f9a8d4", 17)}
          <path className="m-smile" d="M45 63q5 4.5 10 0" stroke="#fff" strokeWidth="2.6" {...round} />
          <ellipse className="m-o" cx="50" cy="65" rx="2.4" ry="3" fill="#fff" />
          <path className="m-worry" d="M45 66q5-3.5 10 0" stroke="#fff" strokeWidth="2.6" {...round} />
        </g>
      </g>
    </>
  );
}

function Mochi({ u }: { u: string }) {
  const a = "M50 26C72 26 84 44 84 64C84 80 72 86 50 86C28 86 16 80 16 64C16 44 28 26 50 26Z";
  const b = "M50 29C74 28 87 45 87 65C87 80 72 86 50 86C28 86 13 80 13 65C13 45 26 30 50 29Z";
  const wobble = <animate attributeName="d" dur="2.6s" repeatCount="indefinite" calcMode="spline" keySplines=".45 0 .55 1;.45 0 .55 1" values={`${a};${b};${a}`} />;
  return (
    <>
      <defs>
        <linearGradient id={`${u}b`} x1="0" y1="0" x2="0" y2="1">
          <stop offset="0" stopColor="#bbf7d0" />
          <stop offset=".5" stopColor="#4ade80" />
          <stop offset="1" stopColor="#059669" />
        </linearGradient>
      </defs>
      <ellipse className="bot-shadow" cx="50" cy="91" rx="28" ry="4" />
      <g className="bot-floaty">
        <g className="mochi-jelly">
          <path className="mochi-leaf" d="M50 27q-3-11 9-15q0 10-9 15" fill="#86efac" stroke="#15803d" strokeWidth="1.5" strokeLinejoin="round" />
          <path d={a} fill={`url(#${u}b)`}>
            {wobble}
          </path>
          <path className="bot-tint" d={a}>
            {wobble}
          </path>
          <ellipse cx="35" cy="40" rx="8" ry="4.5" fill="#fff" opacity=".55" transform="rotate(-28 35 40)" />
          <g className="bot-look">
            <g className="eyes-open bot-blink">
              {dotEyes("#064e3b", 56)(40)}
              {dotEyes("#064e3b", 56)(60)}
            </g>
            <path className="eyes-happy" d="M36 57q4-5.5 8 0M56 57q4-5.5 8 0" stroke="#064e3b" strokeWidth="2.6" {...round} />
            <path className="eyes-closed" d="M36 55q4 3.5 8 0M56 55q4 3.5 8 0" stroke="#064e3b" strokeWidth="2.4" {...round} />
          </g>
          {cheeks(64, "#fb7185", 19)}
          <path className="m-smile" d="M45 64q2.5 3 5 0q2.5 3 5 0" stroke="#064e3b" strokeWidth="2.2" strokeLinejoin="round" {...round} />
          <ellipse className="m-o" cx="50" cy="66" rx="2.2" ry="2.8" fill="#064e3b" />
          <path className="m-worry" d="M45 67q5-3.5 10 0" stroke="#064e3b" strokeWidth="2.2" {...round} />
          <path className="mochi-sweat" d="M77 40q3.5 5.5 0 8q-3.5-2.5 0-8" fill="#93c5fd" stroke="#3b82f6" strokeWidth=".8" />
        </g>
      </g>
    </>
  );
}

function Bolt({ u }: { u: string }) {
  return (
    <>
      <defs>
        <linearGradient id={`${u}m`} x1="0" y1="0" x2="0" y2="1">
          <stop offset="0" stopColor="#f8fafc" />
          <stop offset="1" stopColor="#cbd5e1" />
        </linearGradient>
        <linearGradient id={`${u}v`} x1="0" y1="0" x2="0" y2="1">
          <stop offset="0" stopColor="#1e293b" />
          <stop offset="1" stopColor="#020617" />
        </linearGradient>
        <clipPath id={`${u}c`}>
          <rect x="26" y="32" width="48" height="32" rx="10" />
        </clipPath>
        <filter id={`${u}g`} x="-50%" y="-50%" width="200%" height="200%">
          <feGaussianBlur stdDeviation="1.5" result="b" />
          <feMerge>
            <feMergeNode in="b" />
            <feMergeNode in="SourceGraphic" />
          </feMerge>
        </filter>
      </defs>
      <ellipse className="bot-shadow" cx="50" cy="97" rx="22" ry="3" />
      <g className="bot-floaty">
        <line x1="50" y1="22" x2="50" y2="12" stroke="#94a3b8" strokeWidth="2.5" strokeLinecap="round" />
        <circle className="bolt-signal" cx="50" cy="10" r="4" fill="none" stroke="#67e8f9" strokeWidth="1.2" />
        <circle className="bolt-signal bolt-signal-2" cx="50" cy="10" r="4" fill="none" stroke="#67e8f9" strokeWidth="1.2" />
        <circle className="bolt-bulb" cx="50" cy="10" r="4" />
        <rect className="bolt-ear" x="11" y="40" width="8" height="18" rx="3" />
        <rect className="bolt-ear" x="81" y="40" width="8" height="18" rx="3" />
        <rect x="44" y="72" width="12" height="6" fill="#94a3b8" />
        <path className="bolt-arm-l" d="M34 82q-7 2-9 9" stroke="#94a3b8" strokeWidth="3.2" {...round} />
        <path className="bolt-arm-r" d="M66 82q7 2 9 9" stroke="#94a3b8" strokeWidth="3.2" {...round} />
        <rect x="34" y="77" width="32" height="17" rx="6" fill={`url(#${u}m)`} stroke="#94a3b8" strokeWidth="1.5" />
        <circle className="bolt-heart" cx="50" cy="85.5" r="3" />
        <rect x="18" y="22" width="64" height="52" rx="16" fill={`url(#${u}m)`} stroke="#94a3b8" strokeWidth="1.5" />
        <rect className="bot-tint" x="18" y="22" width="64" height="52" rx="16" />
        <rect x="26" y="32" width="48" height="32" rx="10" fill={`url(#${u}v)`} />
        <g clipPath={`url(#${u}c)`}>
          <rect className="bolt-scan" x="26" y="29" width="48" height="3" fill="#67e8f9" opacity=".2" />
        </g>
        <g className="bolt-glow" filter={`url(#${u}g)`}>
          <g className="bot-look">
            <g className="eyes-open bot-blink">
              <rect x="36" y="41" width="8" height="11" rx="4" />
              <rect x="56" y="41" width="8" height="11" rx="4" />
            </g>
            <path className="eyes-happy" d="M35 48q5-6 10 0M55 48q5-6 10 0" strokeWidth="3" {...round} />
            <path className="eyes-closed" d="M35 47q5 3.5 10 0M55 47q5 3.5 10 0" strokeWidth="2.6" {...round} />
          </g>
          <path className="m-smile" d="M45 56q5 3.5 10 0" strokeWidth="2.2" {...round} />
          <ellipse className="m-o" cx="50" cy="57.5" rx="2" ry="2.5" />
          <path className="m-worry" d="M45 58.5q5-3 10 0" strokeWidth="2.2" {...round} />
        </g>
        <ellipse cx="30" cy="27" rx="6" ry="2.5" fill="#fff" opacity=".8" transform="rotate(-20 30 27)" />
      </g>
    </>
  );
}

function Dibi({ u }: { u: string }) {
  return (
    <>
      <defs>
        <linearGradient id={`${u}s`} x1="0" y1="0" x2="1" y2="0">
          <stop offset="0" stopColor="#1d4ed8" />
          <stop offset=".3" stopColor="#60a5fa" />
          <stop offset=".6" stopColor="#3b82f6" />
          <stop offset="1" stopColor="#1e3a8a" />
        </linearGradient>
        <linearGradient id={`${u}t`} x1="0" y1="0" x2="0" y2="1">
          <stop offset="0" stopColor="#eff6ff" />
          <stop offset="1" stopColor="#93c5fd" />
        </linearGradient>
      </defs>
      <ellipse className="bot-shadow" cx="50" cy="94" rx="30" ry="4" />
      <g className="bot-floaty">
        <g className="dibi-bits">
          <text x="32" y="28">
            1
          </text>
          <text x="48" y="22">
            0
          </text>
          <text x="64" y="28">
            1
          </text>
        </g>
        <ellipse className="dibi-foot-l" cx="37" cy="88" rx="6.5" ry="3.2" fill="#1e3a8a" />
        <ellipse className="dibi-foot-r" cx="63" cy="88" rx="6.5" ry="3.2" fill="#1e3a8a" />
        <path d="M22 36v42a28 9 0 0 0 56 0v-42" fill={`url(#${u}s)`} />
        <path className="bot-tint" d="M22 36v42a28 9 0 0 0 56 0v-42" />
        <path d="M22 69a28 9 0 0 0 56 0" fill="none" stroke="#bfdbfe" strokeOpacity=".6" strokeWidth="1.5" />
        <rect x="28" y="44" width="4" height="22" rx="2" fill="#fff" opacity=".22" />
        <circle className="dibi-led" cx="58" cy="82" r="1.9" />
        <circle className="dibi-led" cx="65" cy="80.5" r="1.9" />
        <circle className="dibi-led" cx="71" cy="78" r="1.9" />
        <g className="dibi-lid">
          <ellipse cx="50" cy="36" rx="28" ry="9" fill={`url(#${u}t)`} stroke="#bfdbfe" strokeWidth="1" />
          <ellipse cx="46" cy="34" rx="16" ry="4" fill="#fff" opacity=".45" />
        </g>
        <Face color="#0b1d4d" eyes={dotEyes("#0b1d4d", 53)} y={53} mouthY={61} />
        {cheeks(61, "#f9a8d4", 17)}
      </g>
    </>
  );
}

const ART: Record<BotKind, ComponentType<{ u: string }>> = { brainy: Brainy, nova: Nova, mochi: Mochi, bolt: Bolt, dibi: Dibi };

/** A parachute over the bot while it floats down (drawn above the character, in the same box). */
function Parachute() {
  return (
    <svg className="bot-chute" viewBox="0 0 100 70" aria-hidden="true">
      <path d="M6 34C10 8 90 8 94 34Z" fill="#f472b6" />
      <path d="M28 34C30 12 50 8 50 8C50 8 70 12 72 34Z" fill="#fbbf24" />
      <path d="M41 34C43 14 50 8 50 8C50 8 57 14 59 34Z" fill="#818cf8" />
      <path d="M6 34q5.5 4 11 0q5.5 4 11 0q5.5 4 11 0q5.5 4 11 0q5.5 4 11 0q5.5 4 11 0q5.5 4 11 0q5.5 4 11 0" fill="#f472b6" />
      <path d="M8 36L36 68M30 36L42 68M70 36L58 68M92 36L64 68" stroke="currentColor" strokeOpacity=".45" strokeWidth="1" />
    </svg>
  );
}

/**
 * Jets under the bot, like Iron Man's boots: sparks when they start, then
 * flames (and smoke) pushing it along. Bolt also comes down on them.
 */
function Jets() {
  return (
    <span className="bot-jets" aria-hidden="true">
      <span className="bot-jet-sparks">
        {Array.from({ length: 8 }, (_, i) => (
          <i key={i} />
        ))}
      </span>
      <span className="bot-jet-smoke">
        <i />
        <i />
        <i />
      </span>
      <svg viewBox="0 0 100 60">
        {[40, 60].map((x) => (
          <g key={x} className="bot-flame">
            <circle cx={x} cy="1" r="5" fill="#fde68a" opacity=".7" />
            <path d={`M${x - 6} 0Q${x} 50 ${x} 56Q${x} 50 ${x + 6} 0Z`} fill="#f97316" />
            <path d={`M${x - 4} 0Q${x} 34 ${x} 38Q${x} 34 ${x + 4} 0Z`} fill="#fbbf24" />
            <path d={`M${x - 2} 0Q${x} 18 ${x} 20Q${x} 18 ${x + 2} 0Z`} fill="#fff7ed" />
          </g>
        ))}
      </svg>
    </span>
  );
}

/** Puffs of dust behind the bot while it runs. */
function Dust() {
  return (
    <span className="bot-dust" aria-hidden="true">
      <i />
      <i />
      <i />
    </span>
  );
}

/** Each pack's scoped CSS is one <style> in the page while any figure of it is shown. */
const packStyles = new Map<string, { el: HTMLStyleElement; users: number }>();
function usePackStyle(id: string, css: string) {
  // Before the first paint: the drawing never shows without its CSS.
  useLayoutEffect(() => {
    let s = packStyles.get(id);
    if (!s) {
      const el = document.createElement("style");
      el.dataset.botPack = id;
      document.head.appendChild(el);
      s = { el, users: 0 };
      packStyles.set(id, s);
    }
    s.users++;
    // textContent: the CSS is text, never markup.
    s.el.textContent = css;
    const held = s;
    return () => {
      held.users--;
      if (held.users <= 0) {
        held.el.remove();
        packStyles.delete(id);
      }
    };
  }, [id, css]);
}

/**
 * A pack's drawing, checked (lib/botPack.ts drawPack: DOMPurify, prefixed
 * ids), painted inside a box it can't draw out of (`contain: paint`).
 */
function PackArt({ pack }: { pack: BotPack }) {
  const d = drawPack(pack);
  usePackStyle(pack.id, d.css);
  return (
    <div className="bot-custom">
      <svg className="bot-art" viewBox={d.viewBox} aria-hidden="true" dangerouslySetInnerHTML={{ __html: d.body }} />
    </div>
  );
}

/**
 * One character with its mood. `mini` draws only the character (no badge,
 * thinking dots or z's), for the card's header and the settings picker.
 * A pack's character (`custom:<id>`) needs its `pack`; without it, Brainy
 * stands in.
 */
export const BotFigure = forwardRef<HTMLDivElement, { kind: BotId; pack?: BotPack; mood: BotMood; size: number; mini?: boolean; className?: string }>(function BotFigure(
  { kind, pack, mood, size, mini, className },
  ref,
) {
  // useId gives ":r1:"; ids in url(#…) keep to letters and digits.
  const u = `bot${useId().replace(/[^a-zA-Z0-9]/g, "")}`;
  const custom = !isKind(kind) && pack ? pack : null;
  const shown: BotId = isKind(kind) || custom ? kind : "brainy";
  const Art = ART[isKind(shown) ? shown : "brainy"];
  const style = { width: size, height: size, "--bot-size": `${size}px`, ...(custom?.jetTop != null ? { "--bot-jet-top": `${custom.jetTop}%` } : {}) } as CSSProperties;
  return (
    <div ref={ref} className={`bot-figure is-${mood} ${mini ? "bot-mini" : ""} ${className ?? ""}`} data-kind={shown} style={style}>
      {!mini && <Parachute />}
      {!mini && <Jets />}
      <div className="bot-hopper">
        <div className="bot-rig">
          {custom ? (
            <PackArt pack={custom} />
          ) : (
            <svg className="bot-art" viewBox="0 0 100 100" aria-hidden="true">
              <Art u={u} />
            </svg>
          )}
        </div>
      </div>
      {!mini && (
        <>
          <Dust />
          <span className="bot-badge" aria-hidden="true">
            !
          </span>
          <span className="bot-dots" aria-hidden="true">
            <i />
            <i />
            <i />
          </span>
          <span className="bot-zz" aria-hidden="true">
            <span>z</span>
            <span>z</span>
            <span>z</span>
          </span>
        </>
      )}
    </div>
  );
});
