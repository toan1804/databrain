import { useEffect, useMemo, useState } from "react";
import { toError } from "../lib/api";
import {
  BOT_PACK_FORMAT,
  MAX_NAME,
  checkPack,
  packKind,
  type BotPack,
  type CheckedPack,
} from "../lib/botPack";
import { useStore } from "../store";
import { BotPreview, RemovedList } from "./BotPreview";
import { Modal } from "./ui";

type Field = "svg" | "css" | "details";

/** What the editor holds: the pack's fields as the user writes them. */
export interface BotDraft {
  name: string;
  author: string;
  description: string;
  svg: string;
  css: string;
  down: BotPack["moves"]["down"];
  floor: BotPack["moves"]["floor"];
  jetTop: string;
}

export const draftOf = (p: BotPack): BotDraft => ({
  name: p.name,
  author: p.author ?? "",
  description: p.description ?? "",
  svg: p.svg,
  css: p.css,
  down: p.moves.down,
  floor: p.moves.floor,
  jetTop: p.jetTop != null ? String(p.jetTop) : "",
});

const packOf = (d: BotDraft, id: string) => ({
  format: BOT_PACK_FORMAT,
  version: 1,
  id,
  name: d.name,
  author: d.author,
  description: d.description,
  svg: d.svg,
  css: d.css,
  moves: { down: d.down, floor: d.floor },
  ...(d.jetTop.trim() ? { jetTop: Number(d.jetTop) } : {}),
});

/** A new bot starts from this: a round face with every mood part, and one animation of its own. */
export const STARTER: BotDraft = {
  name: "My bot",
  author: "",
  description: "",
  svg: `<svg viewBox="0 0 100 100">
  <defs>
    <radialGradient id="skin" cx="40%" cy="30%" r="80%">
      <stop offset="0" stop-color="#e0f2fe"/>
      <stop offset=".5" stop-color="#38bdf8"/>
      <stop offset="1" stop-color="#0369a1"/>
    </radialGradient>
  </defs>
  <ellipse class="bot-shadow" cx="50" cy="92" rx="24" ry="3.5"/>
  <g class="bot-floaty">
    <path class="antenna" d="M50 26v-12" stroke="#0369a1" stroke-width="3" stroke-linecap="round"/>
    <circle class="antenna" cx="50" cy="12" r="4" fill="#fbbf24"/>
    <circle cx="50" cy="56" r="30" fill="url(#skin)"/>
    <circle class="bot-tint" cx="50" cy="56" r="30"/>
    <g class="bot-look">
      <g class="eyes-open bot-blink">
        <circle cx="40" cy="52" r="4.5" fill="#0c4a6e"/>
        <circle cx="60" cy="52" r="4.5" fill="#0c4a6e"/>
      </g>
      <path class="eyes-happy" d="M35 54q5-6 10 0M55 54q5-6 10 0" stroke="#0c4a6e" stroke-width="2.6" stroke-linecap="round" fill="none"/>
      <path class="eyes-closed" d="M35 52q5 4 10 0M55 52q5 4 10 0" stroke="#0c4a6e" stroke-width="2.4" stroke-linecap="round" fill="none"/>
    </g>
    <path class="m-smile" d="M44 64q6 5 12 0" stroke="#0c4a6e" stroke-width="2.4" stroke-linecap="round" fill="none"/>
    <ellipse class="m-o" cx="50" cy="66" rx="2.6" ry="3.2" fill="#0c4a6e"/>
    <path class="m-worry" d="M44 68q6-4 12 0" stroke="#0c4a6e" stroke-width="2.4" stroke-linecap="round" fill="none"/>
  </g>
</svg>`,
  css: `.antenna { transform-origin: 50px 26px; animation: sway 2s ease-in-out infinite; }
@keyframes sway { 0%, 100% { rotate: -10deg; } 50% { rotate: 10deg; } }
:scope.is-think .antenna { animation-duration: .5s; }
@media (prefers-reduced-motion: reduce) { .antenna { animation: none; } }`,
  down: "chute",
  floor: "run",
  jetTop: "88",
};

/**
 * The preview's pack id: one no pack can have (pack ids start with a letter
 * or digit), so a draft never restyles a real bot where that one is shown.
 */
const PREVIEW_ID = "-editing";

/**
 * Settings → Editor → Session bot → Edit (or New bot): the pack's drawing,
 * animations and details as text next to a live preview of every mood and
 * move. The preview is the check's own result (lib/botPack.ts), with what it
 * takes out listed, so what is saved is what is shown. `editing`: the pack
 * changed in place (its id kept); without it a new pack is added.
 */
export function BotEditor({
  start,
  editing,
  onClose,
}: {
  start: BotDraft;
  editing?: BotPack;
  onClose: () => void;
}) {
  const [draft, setDraft] = useState(start);
  const [field, setField] = useState<Field>("svg");
  const [shown, setShown] = useState(start);
  const [error, setError] = useState<string | null>(null);
  const dirty = JSON.stringify(draft) !== JSON.stringify(start);

  // The preview follows the text after a short pause (the check runs on each change).
  useEffect(() => {
    const t = setTimeout(() => setShown(draft), 250);
    return () => clearTimeout(t);
  }, [draft]);

  const result = useMemo((): { ok: CheckedPack } | { problem: string } => {
    try {
      const checked = checkPack(packOf(shown, "draft"));
      return { ok: { ...checked, pack: { ...checked.pack, id: PREVIEW_ID } } };
    } catch (e) {
      return { problem: toError(e).message };
    }
  }, [shown]);
  // The last drawing that worked stays in the preview while the text is broken.
  const [lastGood, setLastGood] = useState<CheckedPack | null>(null);
  useEffect(() => {
    if ("ok" in result) setLastGood(result.ok);
  }, [result]);
  const preview = "ok" in result ? result.ok : lastGood;

  const set = (patch: Partial<BotDraft>) => {
    setDraft((d) => ({ ...d, ...patch }));
    setError(null);
  };

  const save = () => {
    try {
      const { botPacks, botPackLeftovers } = useStore.getState();
      const left = botPackLeftovers.flatMap((v) =>
        v &&
        typeof v === "object" &&
        typeof (v as { id?: unknown }).id === "string"
          ? [(v as { id: string }).id]
          : [],
      );
      const taken = [
        ...botPacks.filter((p) => p.id !== editing?.id).map((p) => p.id),
        ...left,
      ];
      const { pack } = checkPack(
        packOf(draft, editing?.id ?? draft.name),
        taken,
      );
      useStore
        .getState()
        .saveBotPack(editing ? { ...pack, id: editing.id } : pack);
      // A new bot becomes the session bot, as an imported or AI-made one does.
      if (!editing)
        useStore.getState().setSessionBotLook({ character: packKind(pack.id) });
      useStore
        .getState()
        .toast(
          editing ? `Saved ${pack.name}` : `Added ${pack.name}`,
          "success",
        );
      onClose();
    } catch (e) {
      setError(toError(e).message);
    }
  };

  const close = () => {
    if (!dirty) return onClose();
    useStore.getState().askConfirm({
      title: "Close without saving?",
      reasons: [`Your changes to ${draft.name || "this bot"} are lost.`],
      confirmLabel: "Close without saving",
      onConfirm: onClose,
    });
  };

  const tab = (f: Field, label: string) => (
    <button
      role="tab"
      aria-selected={field === f}
      className={`rounded-md px-2.5 py-1 text-[12px] ${field === f ? "bg-hover text-fg" : "text-muted hover:text-fg"}`}
      onClick={() => setField(f)}
    >
      {label}
    </button>
  );

  return (
    <Modal
      title={editing ? `Edit ${editing.name}` : "New bot"}
      onClose={close}
      width={980}
      footer={
        <>
          <span className="mr-auto text-[11.5px] text-muted">
            {dirty ? "Not saved" : "No changes"}
          </span>
          <button className="btn-ghost" onClick={close}>
            Cancel
          </button>
          <button
            className="btn-primary"
            disabled={!dirty && !!editing}
            onClick={save}
          >
            {editing ? "Save" : "Add bot"}
          </button>
        </>
      }
    >
      <div className="grid grid-cols-[1fr_380px] gap-4 text-[12.5px]">
        <div className="flex min-w-0 flex-col gap-2">
          <div
            role="tablist"
            aria-label="Part of the bot"
            className="flex gap-1"
          >
            {tab("svg", "Drawing (SVG)")}
            {tab("css", "Animations (CSS)")}
            {tab("details", "Details")}
          </div>
          {field === "details" ? (
            <div
              className="grid grid-cols-[110px_1fr] items-center gap-x-3 gap-y-2"
              role="tabpanel"
              aria-label="Details"
            >
              <label htmlFor="bot-name">Name</label>
              <input
                id="bot-name"
                className="field"
                maxLength={MAX_NAME}
                value={draft.name}
                onChange={(e) => set({ name: e.target.value })}
              />
              <label htmlFor="bot-author">Author</label>
              <input
                id="bot-author"
                className="field"
                maxLength={60}
                value={draft.author}
                onChange={(e) => set({ author: e.target.value })}
              />
              <label htmlFor="bot-description">Description</label>
              <input
                id="bot-description"
                className="field"
                maxLength={200}
                value={draft.description}
                onChange={(e) => set({ description: e.target.value })}
              />
              <label htmlFor="bot-down">From high up</label>
              <select
                id="bot-down"
                className="field"
                value={draft.down}
                onChange={(e) =>
                  set({ down: e.target.value as BotDraft["down"] })
                }
              >
                <option value="chute">Parachute</option>
                <option value="jet">Jets</option>
              </select>
              <label htmlFor="bot-floor">Along the floor</label>
              <select
                id="bot-floor"
                className="field"
                value={draft.floor}
                onChange={(e) =>
                  set({ floor: e.target.value as BotDraft["floor"] })
                }
              >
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
          ) : (
            <div
              role="tabpanel"
              aria-label={
                field === "svg" ? "Drawing (SVG)" : "Animations (CSS)"
              }
            >
              <textarea
                // One box per tab: their edit histories (undo) stay apart.
                key={field}
                aria-label={
                  field === "svg" ? "Drawing (SVG)" : "Animations (CSS)"
                }
                className="field h-[420px] w-full resize-none font-mono text-[11.5px] leading-[1.5]"
                spellCheck={false}
                value={field === "svg" ? draft.svg : draft.css}
                onChange={(e) =>
                  set(
                    field === "svg"
                      ? { svg: e.target.value }
                      : { css: e.target.value },
                  )
                }
                onKeyDown={(e) => {
                  // Tab at the cursor indents (two spaces); with text selected it moves on as usual (nothing is replaced).
                  const el = e.currentTarget;
                  if (
                    e.key !== "Tab" ||
                    e.shiftKey ||
                    el.selectionStart !== el.selectionEnd
                  )
                    return;
                  e.preventDefault();
                  const a = el.selectionStart;
                  const text = el.value.slice(0, a) + "  " + el.value.slice(a);
                  set(field === "svg" ? { svg: text } : { css: text });
                  requestAnimationFrame(() =>
                    el.setSelectionRange(a + 2, a + 2),
                  );
                }}
              />
            </div>
          )}
          <p className="text-[11.5px] text-muted">
            The moods use class names in the drawing (eyes-open, eyes-happy,
            m-smile…), and the CSS reaches the figure's mood or move with :scope
            (:scope.is-think .tail). Everything else about the format is in How
            to make one.
          </p>
        </div>
        <div className="flex min-w-0 flex-col gap-2">
          {preview ? (
            <BotPreview kind={packKind(PREVIEW_ID)} pack={preview.pack} />
          ) : (
            <div className="grid h-[170px] place-items-center rounded-lg border border-line text-muted">
              Nothing to show yet
            </div>
          )}
          {"problem" in result && (
            <p className="text-danger" role="alert">
              {result.problem}
            </p>
          )}
          {"ok" in result && <RemovedList removed={result.ok.removed} />}
          {error && !("problem" in result && result.problem === error) && (
            <p className="text-danger" role="alert">
              {error}
            </p>
          )}
        </div>
      </div>
    </Modal>
  );
}
