import { useMemo, useState, type ReactNode } from "react";
import { Check, Minus } from "lucide-react";
import { MOOD_PARTS, animationsOf, colorsOf, partsOf, scaleAnimations, setAnimationOff, setColor } from "../lib/botTweak";
import type { BotDraft } from "./BotEditor";

/** One step of Slower and Faster: a time 1.25 times as long, or 0.8 of it. */
const STEP = 1.25;

/** A selector as a part's name: `.paw-2` is "paw 2". */
const plain = (selector: string) => selector.replace(/[.#]/g, "").replace(/-/g, " ");

const small = "rounded-md border border-line px-2 py-0.5 text-[11px] text-muted hover:border-muted hover:text-fg";

function Section({ title, hint, children }: { title: string; hint?: string; children: ReactNode }) {
  return (
    <section className="space-y-1.5" aria-label={title}>
      <h3 className="text-[12px] font-medium">{title}</h3>
      {hint && <p className="text-[11.5px] text-muted">{hint}</p>}
      {children}
    </section>
  );
}

/** Slower and Faster for one animation (`name`) or every one. */
function Speed({ name, onScale }: { name?: string; onScale: (by: number) => void }) {
  const what = name ? ` ${name}` : "";
  return (
    <span className="flex gap-1">
      <button className={small} aria-label={`Slower${what}`} title="Each loop takes longer" onClick={() => onScale(STEP)}>
        Slower
      </button>
      <button className={small} aria-label={`Faster${what}`} title="Each loop is shorter" onClick={() => onScale(1 / STEP)}>
        Faster
      </button>
    </span>
  );
}

/**
 * The bot editor's Simple tab: the bot's colours, animations, moves and
 * mood parts as controls, for people who don't write SVG or CSS. Each
 * control changes the drawing's or the CSS's text (lib/botTweak.ts), so
 * the code tabs show what changed and the preview and check work as they
 * do for typed text.
 */
export function BotSimple({ draft, set }: { draft: BotDraft; set: (patch: Partial<BotDraft>) => void }) {
  /**
   * A colour being picked: the text before the picker opened, and the
   * colour picked so far. Each step is made to that text, so a colour
   * passed on the way to another (the picker's drag goes through many)
   * isn't merged with the bot's other parts of that colour.
   */
  const [picking, setPicking] = useState<{ svg: string; css: string; from: string; index: number; to: string } | null>(null);
  const colors = useMemo(() => (picking ? colorsOf(picking.svg, picking.css) : colorsOf(draft.svg, draft.css)), [picking, draft.svg, draft.css]);
  const animations = useMemo(() => animationsOf(draft.css), [draft.css]);
  const has = useMemo(() => partsOf(draft.svg), [draft.svg]);
  const missing = MOOD_PARTS.filter((p) => !has.has(p.cls));

  const pick = (index: number, from: string, to: string) => {
    const base = picking && picking.index === index ? picking : { svg: draft.svg, css: draft.css, from, index, to };
    setPicking({ ...base, to });
    set(setColor(base.svg, base.css, base.from, to));
  };

  return (
    <div className="h-[420px] space-y-4 overflow-y-auto pr-1" role="tabpanel" aria-label="Simple">
      <Section title="Colours" hint={colors.length ? "Each colour of the bot, with what uses it. A change recolours every part of that colour." : undefined}>
        {colors.length ? (
          <ul className="grid grid-cols-2 gap-x-3 gap-y-1.5">
            {colors.map((c, i) => {
              const what = c.parts.length ? c.parts.slice(0, 3).join(", ") + (c.parts.length > 3 ? "…" : "") : "unnamed parts";
              const value = picking?.index === i ? picking.to : c.hex;
              return (
                <li key={i} className="flex min-w-0 items-center gap-2">
                  <input
                    type="color"
                    aria-label={`Colour of ${what}`}
                    className="h-7 w-10 shrink-0 cursor-pointer rounded border border-line bg-transparent"
                    value={value}
                    onChange={(e) => pick(i, c.hex, e.target.value)}
                    onBlur={() => setPicking(null)}
                  />
                  <span className="min-w-0">
                    <span className="block truncate text-[12px]" title={c.parts.join(", ")}>
                      {what}
                    </span>
                    <span className="block font-mono text-[10.5px] text-muted">
                      {value} · {c.uses === 1 ? "1 use" : `${c.uses} uses`}
                    </span>
                  </span>
                </li>
              );
            })}
          </ul>
        ) : (
          <p className="text-[11.5px] text-muted">The drawing has no colours written as #rrggbb or a name to change here.</p>
        )}
      </Section>

      <Section title="Animations" hint={animations.length ? "Faster or slower loops, and On or Off. An animation that is off holds its first pose." : undefined}>
        {animations.length ? (
          <ul className="space-y-1">
            <li className="flex items-center gap-2">
              <span className="mr-auto text-[12px]">All of them</span>
              <Speed onScale={(by) => set({ css: scaleAnimations(draft.css, by) })} />
            </li>
            {animations.map((a) => (
              <li key={a.name} className="flex items-center gap-2">
                <label className="mr-auto flex min-w-0 items-center gap-2 text-[12px]">
                  <input
                    type="checkbox"
                    aria-label={`Play ${a.name}`}
                    disabled={!a.used}
                    checked={!a.off}
                    onChange={(e) => set({ css: setAnimationOff(draft.css, a.name, !e.target.checked) })}
                  />
                  <span className="truncate">
                    <span className="font-mono">{a.name}</span>
                    <span className="text-muted">{a.used ? (a.moves.length ? ` · moves ${a.moves.map(plain).join(", ")}` : "") : " · set by animation-name in the CSS"}</span>
                  </span>
                </label>
                {a.used && <Speed name={a.name} onScale={(by) => set({ css: scaleAnimations(draft.css, by, a.name) })} />}
              </li>
            ))}
          </ul>
        ) : (
          <p className="text-[11.5px] text-muted">The bot has no animations of its own. It still floats, blinks and moves like every bot.</p>
        )}
      </Section>

      <Section title="Moves">
        <div className="grid grid-cols-[130px_1fr] items-center gap-x-3 gap-y-2">
          <label htmlFor="bot-down">From high up</label>
          <select id="bot-down" className="field" value={draft.down} onChange={(e) => set({ down: e.target.value as BotDraft["down"] })}>
            <option value="chute">Parachute</option>
            <option value="jet">Jets</option>
          </select>
          <label htmlFor="bot-floor">Along the floor</label>
          <select id="bot-floor" className="field" value={draft.floor} onChange={(e) => set({ floor: e.target.value as BotDraft["floor"] })}>
            <option value="run">Run</option>
            <option value="hop">Hop</option>
            <option value="roll">Roll</option>
          </select>
          <label htmlFor="bot-jet-top">Jets at (40–100 %)</label>
          <input
            id="bot-jet-top"
            className="field w-24"
            type="number"
            min={40}
            max={100}
            placeholder="86"
            value={draft.jetTop}
            onChange={(e) => set({ jetTop: e.target.value })}
          />
        </div>
      </Section>

      <Section
        title="Mood parts"
        hint={
          missing.length
            ? "The bot shows its mood with these parts of the drawing. Ask the AI to add a missing one (✦ Improve with AI), or draw it in Drawing (SVG)."
            : "The drawing has every part the moods use."
        }
      >
        <ul className="grid grid-cols-2 gap-x-3 gap-y-1" aria-label="Mood parts">
          {MOOD_PARTS.map((p) => {
            const ok = has.has(p.cls);
            return (
              <li key={p.cls} className="flex items-start gap-1.5 text-[12px]" aria-label={`${p.label}: ${ok ? "in the drawing" : "missing"}`}>
                {ok ? <Check size={13} className="mt-0.5 shrink-0 text-success" /> : <Minus size={13} className="mt-0.5 shrink-0 text-muted" />}
                <span className={ok ? "" : "text-muted"}>
                  {p.label} <span className="text-[11px] text-muted">({p.does})</span>
                </span>
              </li>
            );
          })}
        </ul>
      </Section>
    </div>
  );
}
