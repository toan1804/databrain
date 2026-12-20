import { forwardRef, useId, useLayoutEffect, type ComponentType, type CSSProperties, type ReactNode } from "react";
import { isKind, type BotAct, type BotId, type BotKind, type BotMood } from "../lib/botMotion";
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
  <g className="bot-cheeks">
    <ellipse cx={50 - dx} cy={y} rx="4.2" ry="2.5" fill={fill} opacity=".7" />
    <ellipse cx={50 + dx} cy={y} rx="4.2" ry="2.5" fill={fill} opacity=".7" />
  </g>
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
        <g className="bolt-body">
          <rect x="44" y="72" width="12" height="6" fill="#94a3b8" />
          <path className="bolt-arm-l" d="M34 82q-7 2-9 9" stroke="#94a3b8" strokeWidth="3.2" {...round} />
          <path className="bolt-arm-r" d="M66 82q7 2 9 9" stroke="#94a3b8" strokeWidth="3.2" {...round} />
          <rect x="34" y="77" width="32" height="17" rx="6" fill={`url(#${u}m)`} stroke="#94a3b8" strokeWidth="1.5" />
          <circle className="bolt-heart" cx="50" cy="85.5" r="3" />
        </g>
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

/** What a way home or a drop needs besides the parachute and the jets: drawn only while it is used. */
export type BotGear = "balloon" | "plane" | "board" | "car" | "barrel" | "portal" | "dirt" | "waves" | "warp" | "stars" | "hands";

const dots = (n: number) => Array.from({ length: n }, (_, i) => <i key={i} />);

function Gear({ kind }: { kind: BotGear }) {
  switch (kind) {
    case "balloon":
      return (
        <svg className="bot-balloon" viewBox="0 0 60 110" aria-hidden="true">
          <path d="M30 66q-3 12 2 22q4 9-1 22" stroke="currentColor" strokeOpacity=".5" strokeWidth="1" fill="none" />
          <ellipse cx="30" cy="30" rx="24" ry="29" fill="#f43f5e" stroke="#be123c" strokeWidth="1.2" />
          <path d="M26 58l4 7l4-7z" fill="#e11d48" />
          <ellipse cx="21" cy="18" rx="6" ry="9" fill="#fff" opacity=".45" transform="rotate(-22 21 18)" />
          <g className="bot-pop">
            <path d="M30 2v-12M30 58v12M4 30h-12M56 30h12M12 10l-8-8M48 10l8-8M12 50l-8 8M48 50l8 8" stroke="#fbbf24" strokeWidth="2.4" strokeLinecap="round" />
            <text x="30" y="36" textAnchor="middle" fontSize="17" fontWeight="900" fill="#fde047" stroke="#b45309" strokeWidth="1">
              POP!
            </text>
          </g>
        </svg>
      );
    case "plane":
      return (
        <svg className="bot-plane" viewBox="0 0 100 60" aria-hidden="true">
          <path d="M4 32L96 10L42 38Z" fill="#f8fafc" stroke="#94a3b8" strokeWidth="1.2" strokeLinejoin="round" />
          <path d="M42 38L96 10L54 56Z" fill="#cbd5e1" stroke="#94a3b8" strokeWidth="1.2" strokeLinejoin="round" />
          <path d="M42 38L4 32L34 44Z" fill="#e2e8f0" stroke="#94a3b8" strokeWidth="1.2" strokeLinejoin="round" />
          <path d="M66 22l10-2" stroke="var(--accent)" strokeWidth="3" strokeLinecap="round" />
          <circle cx="58" cy="26" r="1.8" fill="#334155" />
          <circle cx="64" cy="24.5" r="1.8" fill="#334155" />
        </svg>
      );
    case "board":
      return (
        <svg className="bot-board" viewBox="0 0 100 26" aria-hidden="true">
          <path d="M6 6q-4 0-4 4h96q0-4-4-4z" fill="#1e293b" />
          <rect x="2" y="7" width="96" height="6" rx="3" fill="var(--accent)" />
          <path d="M14 10h72" stroke="#fff" strokeOpacity=".4" strokeWidth="1.5" strokeDasharray="6 5" />
          {[24, 76].map((x) => (
            <g key={x}>
              <rect x={x - 6} y="13" width="12" height="3" rx="1" fill="#64748b" />
              <g className="bot-wheel" style={{ transformOrigin: `${x}px 20px` }}>
                <circle cx={x} cy="20" r="5" fill="#fbbf24" stroke="#b45309" strokeWidth="1" />
                <path d={`M${x - 3} 20h6`} stroke="#b45309" strokeWidth="1.2" />
              </g>
            </g>
          ))}
        </svg>
      );
    case "car":
      return (
        <svg className="bot-car" viewBox="0 0 120 50" aria-hidden="true">
          <path d="M8 30q0-12 14-14l18-2h44q18 0 26 12q4 5 2 12H8z" fill="#ef4444" stroke="#991b1b" strokeWidth="1.5" strokeLinejoin="round" />
          <path d="M14 22h92" stroke="#fff" strokeOpacity=".35" strokeWidth="2" strokeLinecap="round" />
          <rect x="104" y="24" width="7" height="5" rx="2" fill="#fde047" className="bot-headlight" />
          <rect x="7" y="27" width="5" height="5" rx="1.5" fill="#fca5a5" />
          {[30, 90].map((x) => (
            <g key={x} className="bot-wheel" style={{ transformOrigin: `${x}px 40px` }}>
              <circle cx={x} cy="40" r="9" fill="#1e293b" />
              <circle cx={x} cy="40" r="4.5" fill="#94a3b8" />
              <path d={`M${x} 32v16M${x - 8} 40h16`} stroke="#475569" strokeWidth="1.6" />
            </g>
          ))}
        </svg>
      );
    case "barrel":
      return (
        <svg className="bot-barrel" viewBox="0 0 100 100" aria-hidden="true">
          <circle cx="50" cy="56" r="36" fill="#1d4ed8" stroke="#1e3a8a" strokeWidth="2" />
          <circle cx="50" cy="56" r="28" fill="none" stroke="#93c5fd" strokeOpacity=".7" strokeWidth="2.5" />
          <circle cx="50" cy="56" r="19" fill="none" stroke="#bfdbfe" strokeOpacity=".7" strokeWidth="2.5" />
          <circle cx="50" cy="56" r="10" fill="#eff6ff" />
          <path d="M50 20v8M50 84v8M14 56h8M78 56h8" stroke="#bfdbfe" strokeWidth="2.5" strokeLinecap="round" />
          <circle cx="46" cy="54" r="1.8" fill="#0b1d4d" />
          <circle cx="54" cy="54" r="1.8" fill="#0b1d4d" />
          <path d="M46.5 59q3.5 2.5 7 0" stroke="#0b1d4d" strokeWidth="1.4" fill="none" strokeLinecap="round" />
        </svg>
      );
    case "portal":
      return (
        <svg className="bot-portal" viewBox="0 0 120 30" aria-hidden="true">
          <ellipse cx="60" cy="15" rx="56" ry="12" fill="#1e1b4b" />
          <ellipse cx="60" cy="15" rx="56" ry="12" fill="none" stroke="#a78bfa" strokeWidth="3" />
          <ellipse className="bot-portal-swirl" cx="60" cy="15" rx="44" ry="8" fill="none" stroke="#f0abfc" strokeWidth="2" strokeDasharray="14 10" />
          <ellipse cx="60" cy="15" rx="28" ry="5" fill="#6d28d9" opacity=".7" />
        </svg>
      );
    case "dirt":
      return (
        <>
          <svg className="bot-mound" viewBox="0 0 100 30" aria-hidden="true">
            <path d="M4 30q10-26 46-26t46 26z" fill="#92400e" />
            <path d="M14 30q10-18 36-18t36 18z" fill="#b45309" />
            <circle cx="30" cy="20" r="2.5" fill="#78350f" />
            <circle cx="62" cy="14" r="2" fill="#78350f" />
            <circle cx="72" cy="22" r="2.5" fill="#d97706" />
          </svg>
          <span className="bot-dirt" aria-hidden="true">
            {dots(10)}
          </span>
        </>
      );
    case "waves":
      return (
        <span className="bot-waves" aria-hidden="true">
          {dots(3)}
        </span>
      );
    case "warp":
      return (
        <span className="bot-warp" aria-hidden="true">
          <b />
          {dots(12)}
        </span>
      );
    case "stars":
      return (
        <span className="bot-stars" aria-hidden="true">
          <i>★</i>
          <i>✦</i>
          <i>★</i>
        </span>
      );
    case "hands":
      // Gloved hands gripping the edge it hangs from.
      return (
        <svg className="bot-hands" viewBox="0 0 100 30" aria-hidden="true">
          <rect x="0" y="0" width="100" height="5" rx="2.5" fill="var(--muted)" opacity=".7" />
          {[28, 72].map((x) => (
            <g key={x}>
              <path d={`M${x} 30V14`} stroke="#94a3b8" strokeWidth="4" strokeLinecap="round" />
              <path d={`M${x - 8} 14q0-11 8-11t8 11q-8 4-16 0z`} fill="#fff" stroke="#1e293b" strokeWidth="1.4" strokeLinejoin="round" />
              <path d={`M${x - 3} 4v6M${x + 3} 4v6`} stroke="#1e293b" strokeWidth="1.1" strokeLinecap="round" />
            </g>
          ))}
        </svg>
      );
  }
}

/** The props of an act (lib/botMotion.ts BotAct), around the character. `label` is what the weight says (rows). */
function ActProps({ act, label }: { act: BotAct; label?: string }) {
  switch (act) {
    case "sneeze":
      return (
        <span className="bot-act bot-sneeze" aria-hidden="true">
          <b>achoo!</b>
          {dots(6)}
        </span>
      );
    case "fly":
      return (
        <svg className="bot-act bot-fly" viewBox="0 0 20 16" aria-hidden="true">
          <ellipse className="bot-fly-wing" cx="7" cy="5" rx="4.5" ry="3" fill="#e0f2fe" opacity=".85" />
          <ellipse className="bot-fly-wing bot-fly-wing-2" cx="13" cy="5" rx="4.5" ry="3" fill="#e0f2fe" opacity=".85" />
          <ellipse cx="10" cy="10" rx="5" ry="4" fill="#1f2937" />
          <circle cx="14" cy="9" r="1.4" fill="#ef4444" />
        </svg>
      );
    case "fish":
      // A fish swims up under the bobber, nibbles, bites; the rod is yanked up and it comes out on the line.
      return (
        <svg className="bot-act bot-fish" viewBox="0 0 120 90" aria-hidden="true">
          <ellipse cx="22" cy="81" rx="24" ry="7" fill="#38bdf8" fillOpacity=".16" />
          <g className="bot-fish-swim" transform="translate(9 83)">
            <path d="M-7 0q7-5 14 0q-7 5-14 0zM-7 0l-5-4v8z" fill="#7dd3fc" fillOpacity=".7" />
          </g>
          <path className="bot-ripple" d="M8 76q14 4 28 0" stroke="#60a5fa" strokeWidth="1.5" fill="none" strokeLinecap="round" />
          <g className="bot-fish-rod">
            <path d="M112 40Q70 8 22 14" stroke="#92400e" strokeWidth="3" fill="none" strokeLinecap="round" />
            <path className="bot-fish-line" d="M22 14V70" stroke="currentColor" strokeOpacity=".5" strokeWidth="1" />
            <g className="bot-fish-reel">
              <g className="bot-catch">
                <path d="M22 72q-6 8 0 16q6-8 0-16z" fill="#38bdf8" stroke="#0369a1" strokeWidth="1" />
                <path d="M22 87l-5 6h10z" fill="#38bdf8" stroke="#0369a1" strokeWidth="1" />
                <circle cx="20.4" cy="76.5" r="1.2" fill="#0c4a6e" />
              </g>
              <g className="bot-bobber">
                <g className="bot-bob">
                  <circle cx="22" cy="70" r="4.5" fill="#fff" />
                  <path d="M17.5 70a4.5 4.5 0 0 1 9 0z" fill="#ef4444" />
                </g>
              </g>
            </g>
          </g>
        </svg>
      );
    case "coffee":
      return (
        <svg className="bot-act bot-coffee" viewBox="0 0 40 44" aria-hidden="true">
          <g className="bot-steam" stroke="currentColor" strokeOpacity=".45" strokeWidth="1.6" fill="none" strokeLinecap="round">
            <path d="M14 14q-3-4 0-7t0-7" />
            <path d="M22 14q-3-4 0-7t0-7" />
          </g>
          <path d="M6 18h24v14q0 10-12 10t-12-10z" fill="#f8fafc" stroke="#64748b" strokeWidth="1.5" />
          <path d="M30 22q8 0 8 6t-8 6" stroke="#64748b" strokeWidth="2.4" fill="none" />
          <path d="M8 21h20" stroke="#78350f" strokeWidth="2.5" />
          <path d="M14 30q4 4 8 0" stroke="var(--accent)" strokeWidth="1.6" fill="none" strokeLinecap="round" />
        </svg>
      );
    case "book":
      return (
        <svg className="bot-act bot-book" viewBox="0 0 60 34" aria-hidden="true">
          <path d="M30 6Q18 0 3 3v27q15-3 27 3z" fill="#fef3c7" stroke="#92400e" strokeWidth="1.4" />
          <path d="M30 6q12-6 27-3v27q-15-3-27 3z" fill="#fef3c7" stroke="#92400e" strokeWidth="1.4" />
          <path className="bot-page" d="M30 6q12-6 27-3v27q-15-3-27 3z" fill="#fde68a" stroke="#b45309" strokeWidth="1" />
          <path d="M8 11h16M8 16h16M8 21h12M36 11h16M36 16h16M36 21h12" stroke="#a16207" strokeOpacity=".5" strokeWidth="1.3" strokeLinecap="round" />
        </svg>
      );
    case "juggle":
      return (
        <span className="bot-act bot-juggle" aria-hidden="true">
          {[0, 1, 2].map((i) => (
            <svg key={i} viewBox="0 0 12 14">
              <path d="M1 3v8a5 2 0 0 0 10 0V3" fill={["#60a5fa", "#f472b6", "#34d399"][i]} />
              <ellipse cx="6" cy="3" rx="5" ry="2" fill="#eff6ff" />
            </svg>
          ))}
        </span>
      );
    case "wait":
      return (
        <svg className="bot-act bot-watch" viewBox="0 0 30 30" aria-hidden="true">
          <circle cx="15" cy="15" r="12" fill="var(--panel)" stroke="var(--accent)" strokeWidth="2.4" />
          <path d="M15 6v2M15 22v2M6 15h2M22 15h2" stroke="var(--muted)" strokeWidth="1.5" strokeLinecap="round" />
          <path className="bot-watch-hand" d="M15 15V8" stroke="currentColor" strokeWidth="2" strokeLinecap="round" />
          <path d="M15 15h4" stroke="currentColor" strokeWidth="2" strokeLinecap="round" />
        </svg>
      );
    case "boom":
      return (
        <span className="bot-act bot-boom" aria-hidden="true">
          <b />
          {dots(5)}
        </span>
      );
    case "dance":
      return (
        <span className="bot-act bot-notes" aria-hidden="true">
          <i>♪</i>
          <i>♫</i>
          <i>♪</i>
        </span>
      );
    case "lift":
      return (
        <span className="bot-act bot-lift" aria-hidden="true">
          <svg viewBox="0 0 100 24">
            <rect x="4" y="10" width="92" height="4" rx="2" fill="#94a3b8" />
            <rect x="2" y="2" width="9" height="20" rx="2" fill="#334155" />
            <rect x="12" y="5" width="6" height="14" rx="2" fill="#475569" />
            <rect x="89" y="2" width="9" height="20" rx="2" fill="#334155" />
            <rect x="82" y="5" width="6" height="14" rx="2" fill="#475569" />
          </svg>
          {label && <b>{label}</b>}
        </span>
      );
    case "parcel":
      return (
        <svg className="bot-act bot-parcel" viewBox="0 0 40 36" aria-hidden="true">
          <path d="M3 10l17-7l17 7v18l-17 7l-17-7z" fill="#d97706" stroke="#92400e" strokeWidth="1.4" strokeLinejoin="round" />
          <path d="M3 10l17 7l17-7M20 17v18" stroke="#92400e" strokeWidth="1.4" fill="none" />
          <path d="M11.5 6.5l17 7v6" stroke="#fde68a" strokeWidth="3" fill="none" />
        </svg>
      );
    case "grumpy":
      return (
        <span className="bot-act bot-hmph" aria-hidden="true">
          <b>hmph</b>
          {dots(3)}
        </span>
      );
    case "shy":
      return (
        <span className="bot-act bot-blush" aria-hidden="true">
          <b>///</b>
        </span>
      );
    default:
      return null;
  }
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
 * `act` plays a little act (with its props), and `gear` draws what the way
 * home in progress needs. `need`: a red dot (a job needs the user), unless
 * the "!" of a failed run shows.
 * A pack's character (`custom:<id>`) needs its `pack`; without it, Brainy
 * stands in.
 */
export const BotFigure = forwardRef<
  HTMLDivElement,
  { kind: BotId; pack?: BotPack; mood: BotMood; size: number; mini?: boolean; className?: string; act?: BotAct | null; label?: string; gear?: readonly BotGear[]; need?: boolean }
>(function BotFigure({ kind, pack, mood, size, mini, className, act, label, gear, need }, ref) {
  // useId gives ":r1:"; ids in url(#…) keep to letters and digits.
  const u = `bot${useId().replace(/[^a-zA-Z0-9]/g, "")}`;
  const custom = !isKind(kind) && pack ? pack : null;
  const shown: BotId = isKind(kind) || custom ? kind : "brainy";
  const Art = ART[isKind(shown) ? shown : "brainy"];
  const style = { width: size, height: size, "--bot-size": `${size}px`, ...(custom?.jetTop != null ? { "--bot-jet-top": `${custom.jetTop}%` } : {}) } as CSSProperties;
  return (
    <div ref={ref} className={`bot-figure is-${mood} ${mini ? "bot-mini" : ""} ${className ?? ""}`} data-kind={shown} data-act={act ?? undefined} style={style}>
      {!mini && <Parachute />}
      {!mini && <Jets />}
      {!mini && gear?.map((g) => <Gear key={g} kind={g} />)}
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
      {!mini && act && <ActProps act={act} label={label} />}
      {!mini && (
        <>
          <Dust />
          <span className="bot-badge" aria-hidden="true">
            !
          </span>
          {need && <span className="bot-need" data-testid="bot-need" aria-hidden="true" />}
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
