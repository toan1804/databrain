import { useMemo, useState } from "react";
import { Dices } from "lucide-react";
import { toError } from "../lib/api";
import { BOT_PACK_FORMAT, MAX_NAME, checkPack, packKind, type BotPack, type CheckedPack } from "../lib/botPack";
import { BODIES, DEFAULT_PARTS, EXTRAS, EYES, IDLES, MOUTHS, PALETTES, buildBot, jetTopFor, randomParts, type BotParts } from "../lib/botBuilder";
import { useStore } from "../store";
import type { BotDraft } from "./BotEditor";
import { BotPreview } from "./BotPreview";
import { Modal } from "./ui";

/** The preview's pack id: one no pack can have (pack ids start with a letter or digit). */
const PREVIEW_ID = "-building";

const chip = (on: boolean) =>
  `rounded-full border px-2.5 py-0.5 text-[11.5px] transition ${on ? "border-accent bg-accent text-[var(--accent-fg)]" : "border-line text-muted hover:border-muted hover:text-fg"}`;

/** One choice of parts as a row of chips (a radio group). */
function Choice<T extends string>({ label, options, value, onPick }: { label: string; options: readonly { id: T; label: string }[]; value: T; onPick: (v: T) => void }) {
  return (
    <div className="grid grid-cols-[84px_1fr] items-start gap-2">
      <span className="pt-0.5 text-[12px]">{label}</span>
      <div role="radiogroup" aria-label={label} className="flex flex-wrap gap-1">
        {options.map((o) => (
          <button key={o.id} role="radio" aria-checked={value === o.id} className={chip(value === o.id)} onClick={() => onPick(o.id)}>
            {o.label}
          </button>
        ))}
      </div>
    </div>
  );
}

/** The pack the builder makes (checked before it is shown or added). */
const packFrom = (id: string, name: string, built: { svg: string; css: string }, moves: BotPack["moves"], body: BotParts["body"]) => ({
  format: BOT_PACK_FORMAT,
  version: 1,
  id,
  name: name.trim() || "My bot",
  ...built,
  moves,
  jetTop: jetTopFor(body),
});

/** Ids a new pack may not take: the packs shown and the entries kept for a later version. */
function takenIds(): string[] {
  const { botPacks, botPackLeftovers } = useStore.getState();
  const left = botPackLeftovers.flatMap((v) => (v && typeof v === "object" && typeof (v as { id?: unknown }).id === "string" ? [(v as { id: string }).id] : []));
  return [...botPacks.map((p) => p.id), ...left];
}

/**
 * Settings → Editor → Session bot → Build one: a bot put together from
 * parts (a body, eyes, a mouth, an extra, colours, an idle animation),
 * shown in every mood and move as it is built, without any code. The
 * parts are drawn by lib/botBuilder.ts and checked like any pack. "Fine-tune
 * in the editor" hands the bot built so far to the editor (`onFineTune`)
 * for changes the parts don't offer.
 */
export function BotBuilder({ onClose, onFineTune }: { onClose: () => void; onFineTune: (draft: BotDraft) => void }) {
  const [parts, setParts] = useState<BotParts>(DEFAULT_PARTS);
  const [name, setName] = useState("My bot");
  const [down, setDown] = useState<BotPack["moves"]["down"]>("chute");
  const [floor, setFloor] = useState<BotPack["moves"]["floor"]>("run");
  const [error, setError] = useState<string | null>(null);
  const changed = JSON.stringify(parts) !== JSON.stringify(DEFAULT_PARTS) || name !== "My bot" || down !== "chute" || floor !== "run";

  const set = (patch: Partial<BotParts>) => {
    setParts((p) => ({ ...p, ...patch }));
    setError(null);
  };
  const built = useMemo(() => buildBot(parts), [parts]);
  const draft = (): BotDraft => ({ name: name.trim() || "My bot", author: "", description: "", ...built, down, floor, jetTop: String(jetTopFor(parts.body)) });
  const packOf = (id: string) => packFrom(id, name, built, { down, floor }, parts.body);

  const preview = useMemo((): CheckedPack | null => {
    try {
      const checked = checkPack(packFrom("draft", name, built, { down, floor }, parts.body));
      return { ...checked, pack: { ...checked.pack, id: PREVIEW_ID } };
    } catch {
      return null;
    }
  }, [built, name, down, floor, parts.body]);

  const add = () => {
    try {
      // A blank name is "My bot", in its id too.
      const { pack } = checkPack(packOf(name.trim() || "My bot"), takenIds());
      useStore.getState().saveBotPack(pack);
      useStore.getState().setSessionBotLook({ character: packKind(pack.id) });
      useStore.getState().toast(`Added ${pack.name}`, "success");
      onClose();
    } catch (e) {
      setError(toError(e).message);
    }
  };

  const close = () => {
    if (!changed) return onClose();
    useStore.getState().askConfirm({
      title: "Close without saving?",
      reasons: [`The bot you built (${name || "My bot"}) is lost.`],
      confirmLabel: "Close without saving",
      onConfirm: onClose,
    });
  };

  const palette = PALETTES.find((p) => p.body === parts.bodyColor && p.accent === parts.accent && p.face === parts.face)?.id;

  return (
    <Modal
      title="Build a bot"
      onClose={close}
      width={900}
      footer={
        <>
          <button className="btn-ghost mr-auto" title="Pick every part at random" onClick={() => set(randomParts())}>
            <Dices size={13} /> Surprise me
          </button>
          <button className="btn-ghost" onClick={close}>
            Cancel
          </button>
          <button className="btn" title="Open this bot in the editor, to change its drawing and animations further" onClick={() => onFineTune(draft())}>
            Fine-tune in the editor…
          </button>
          <button className="btn-primary" onClick={add}>
            Add bot
          </button>
        </>
      }
    >
      <div className="grid grid-cols-[1fr_380px] gap-4 text-[12.5px]">
        <div className="flex min-w-0 flex-col gap-2.5">
          <div className="grid grid-cols-[84px_1fr] items-center gap-2">
            <label htmlFor="build-name" className="text-[12px]">
              Name
            </label>
            <input id="build-name" className="field" maxLength={MAX_NAME} value={name} onChange={(e) => setName(e.target.value)} />
          </div>
          <Choice label="Body" options={BODIES} value={parts.body} onPick={(body) => set({ body })} />
          <Choice label="Eyes" options={EYES} value={parts.eyes} onPick={(eyes) => set({ eyes })} />
          <Choice label="Mouth" options={MOUTHS} value={parts.mouth} onPick={(mouth) => set({ mouth })} />
          <Choice label="Extra" options={EXTRAS} value={parts.extra} onPick={(extra) => set({ extra })} />
          <Choice label="Animation" options={IDLES} value={parts.idle} onPick={(idle) => set({ idle })} />
          <div className="grid grid-cols-[84px_1fr] items-start gap-2">
            <span className="pt-0.5 text-[12px]">Colours</span>
            <div className="space-y-1.5">
              <div role="radiogroup" aria-label="Colour sets" className="flex flex-wrap gap-1">
                {PALETTES.map((p) => (
                  <button
                    key={p.id}
                    role="radio"
                    aria-checked={palette === p.id}
                    className={`${chip(palette === p.id)} flex items-center gap-1`}
                    onClick={() => set({ bodyColor: p.body, accent: p.accent, face: p.face })}
                  >
                    <span className="h-2.5 w-2.5 rounded-full" style={{ background: p.body }} />
                    <span className="h-2.5 w-2.5 rounded-full" style={{ background: p.accent }} />
                    {p.label}
                  </button>
                ))}
              </div>
              <div className="flex flex-wrap items-center gap-3">
                {(
                  [
                    ["bodyColor", "Body"],
                    ["accent", "Extra"],
                    ["face", "Face"],
                  ] as const
                ).map(([key, label]) => (
                  <label key={key} className="flex items-center gap-1.5 text-[12px]">
                    <input
                      type="color"
                      aria-label={`${label} colour`}
                      className="h-7 w-10 cursor-pointer rounded border border-line bg-transparent"
                      value={parts[key]}
                      onChange={(e) => set({ [key]: e.target.value })}
                    />
                    {label}
                  </label>
                ))}
                <label className="flex items-center gap-1.5 text-[12px]">
                  <input type="checkbox" checked={parts.cheeks} onChange={(e) => set({ cheeks: e.target.checked })} /> Rosy cheeks
                </label>
              </div>
            </div>
          </div>
          <div className="grid grid-cols-[84px_1fr] items-center gap-2">
            <label htmlFor="build-down" className="text-[12px]">
              From high up
            </label>
            <select id="build-down" className="field" value={down} onChange={(e) => setDown(e.target.value as BotPack["moves"]["down"])}>
              <option value="chute">Parachute</option>
              <option value="jet">Jets</option>
            </select>
            <label htmlFor="build-floor" className="text-[12px]">
              Along the floor
            </label>
            <select id="build-floor" className="field" value={floor} onChange={(e) => setFloor(e.target.value as BotPack["moves"]["floor"])}>
              <option value="run">Run</option>
              <option value="hop">Hop</option>
              <option value="roll">Roll</option>
            </select>
          </div>
          <p className="text-[11.5px] text-muted">Every bot built here has the eyes and mouths the moods use. To change it beyond these parts, fine-tune it in the editor.</p>
        </div>
        <div className="flex min-w-0 flex-col gap-2">
          {preview ? <BotPreview kind={packKind(PREVIEW_ID)} pack={preview.pack} /> : null}
          {error && (
            <p className="text-danger" role="alert">
              {error}
            </p>
          )}
        </div>
      </div>
    </Modal>
  );
}
