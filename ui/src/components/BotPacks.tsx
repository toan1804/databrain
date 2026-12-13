import { useEffect, useRef, useState, type CSSProperties } from "react";
import { open as openDialog, save as saveDialog } from "@tauri-apps/plugin-dialog";
import { AlertTriangle, Download, ExternalLink, Trash2, Upload } from "lucide-react";
import { api, toError } from "../lib/api";
import { MAX_PACKS, checkPack, packFile, packKind, type BotPack, type CheckedPack } from "../lib/botPack";
import type { BotId, BotMood } from "../lib/botMotion";
import { useStore } from "../store";
import { BotFigure } from "./BotCharacter";
import { Modal } from "./ui";

const MOODS: [BotMood, string][] = [
  ["idle", "Idle"],
  ["think", "Thinking"],
  ["alert", "Run failed"],
  ["happy", "Happy"],
  ["sleep", "Sleepy"],
  ["drag", "Carried"],
];

type Move = "" | "chute" | "jet" | "ignite" | "fly" | "fall" | "run" | "hop" | "roll" | "land";

/** The format, for people making bots (the app has no copy of the docs). */
export const BOT_PACKS_DOC = "https://github.com/toan1804/databrain/blob/main/docs/BOT_PACKS.md";
const reducedMotion = () => !!window.matchMedia?.("(prefers-reduced-motion: reduce)").matches;

/** The moves a character makes on its way home, in order, with what to call them. */
function movesFor(pack?: BotPack): [Move, string][] {
  const down = pack?.moves.down ?? "chute";
  const floor = pack?.moves.floor ?? "run";
  return [
    ["", "Still"],
    [down, down === "jet" ? "Jets down" : "Parachute"],
    ["ignite", "Lighting the jets"],
    ["fly", "Flying"],
    ["fall", "Falling"],
    ["land", "Landing"],
    [floor, floor === "hop" ? "Hop" : floor === "roll" ? "Roll" : "Run"],
  ];
}

const chip = (on: boolean) =>
  `rounded-full border px-2 py-0.5 text-[11px] transition ${on ? "border-accent bg-accent text-[var(--accent-fg)]" : "border-line text-muted hover:border-muted hover:text-fg"}`;

/**
 * A character in every mood and every move of its way home, played in
 * place: what a pack looks like before it is saved.
 */
export function BotPreview({ kind, pack, size = 96 }: { kind: BotId; pack?: BotPack; size?: number }) {
  const [mood, setMood] = useState<BotMood>("idle");
  const [move, setMove] = useState<Move>("");
  /** Clicks so far (a new figure each, so the hop plays again), and whether one is playing. */
  const [hop, setHop] = useState(0);
  const [hopping, setHopping] = useState(false);
  const stage = useRef<HTMLDivElement>(null);
  const figure = useRef<HTMLDivElement>(null);
  // The figure says its move too (packs see their own figure only).
  useEffect(() => {
    const f = figure.current;
    if (!f) return;
    if (move) f.dataset.move = move;
    else delete f.dataset.move;
  }, [move, kind, pack, hop]);
  // A hop goes up and down and a roll turns: played here, like on the way home.
  useEffect(() => {
    const s = stage.current;
    if (!s || (move !== "hop" && move !== "roll") || reducedMotion()) return;
    let t = 0;
    const timer = setInterval(() => {
      t += 1;
      if (move === "hop") s.style.setProperty("--bot-preview-y", `${-Math.abs(Math.sin(t / 6)) * 14}px`);
      else s.style.setProperty("--bot-spin", `${(t * 9) % 360}deg`);
    }, 30);
    return () => {
      clearInterval(timer);
      s.style.removeProperty("--bot-preview-y");
      s.style.removeProperty("--bot-spin");
    };
  }, [move]);
  return (
    <div className="flex flex-col gap-2">
      <div
        className="grid h-[170px] place-items-center overflow-hidden rounded-lg border border-line"
        style={{ background: "radial-gradient(circle at 50% 60%, color-mix(in srgb, var(--accent) 14%, transparent), transparent 60%), var(--panel-2)" }}
      >
        <div
          ref={stage}
          className="bot-dock relative"
          data-move={move || undefined}
          data-dir="right"
          data-testid="bot-preview"
          style={{ "--bot-tilt": "20deg", translate: "0 var(--bot-preview-y, 0)" } as CSSProperties}
        >
          <div onAnimationEnd={(e) => e.animationName === "bot-hop" && setHopping(false)}>
            <BotFigure key={hop} ref={figure} kind={kind} pack={pack} mood={mood} size={size} className={hopping ? "is-hop" : ""} />
          </div>
        </div>
      </div>
      <div className="flex flex-wrap items-center gap-1" role="group" aria-label="Mood">
        <span className="w-12 text-[11px] text-muted">Mood</span>
        {MOODS.map(([m, label]) => (
          <button key={m} className={chip(mood === m)} aria-pressed={mood === m} onClick={() => setMood(m)}>
            {label}
          </button>
        ))}
        <button
          className={chip(false)}
          onClick={() => {
            setHop((n) => n + 1);
            setHopping(true);
          }}
        >
          Click
        </button>
      </div>
      <div className="flex flex-wrap items-center gap-1" role="group" aria-label="Way home">
        <span className="w-12 text-[11px] text-muted">Moves</span>
        {movesFor(pack).map(([m, label]) => (
          <button key={label} className={chip(move === m)} aria-pressed={move === m} onClick={() => setMove(m)}>
            {label}
          </button>
        ))}
      </div>
    </div>
  );
}

/** What the check took out of a pack, said plainly before it is saved. */
export function RemovedList({ removed }: { removed: string[] }) {
  if (!removed.length) return null;
  return (
    <div className="rounded-lg border border-warning/40 bg-warning/10 px-3 py-2 text-[12px]" role="note">
      <p className="flex items-center gap-1.5 font-medium text-warning">
        <AlertTriangle size={13} /> DataBrain took {removed.length === 1 ? "this" : `these ${removed.length}`} out of the bot
      </p>
      <p className="mt-0.5 text-muted">A bot can only draw and animate itself; nothing in it may run, load a file or reach the rest of the app.</p>
      <ul className="mt-1 max-h-24 list-disc space-y-0.5 overflow-auto pl-5 font-mono text-[11px]">
        {removed.map((r) => (
          <li key={r}>{r}</li>
        ))}
      </ul>
    </div>
  );
}

/**
 * A pack read from a file, shown before it is added. `replaces`: a bot the
 * user has with the id the file asks for (the same bot imported again);
 * replacing it is the default, keeping both gives the new one another id.
 */
export function BotPackDialog({ checked, replaces, onClose }: { checked: CheckedPack; replaces?: BotPack; onClose: () => void }) {
  const [use, setUse] = useState(true);
  const [replace, setReplace] = useState(!!replaces);
  const [error, setError] = useState<string | null>(null);
  const { removed } = checked;
  const pack = replace && replaces ? { ...checked.pack, id: replaces.id } : checked.pack;
  const save = () => {
    try {
      useStore.getState().saveBotPack(pack);
      if (use) useStore.getState().setSessionBotLook({ character: packKind(pack.id) });
      useStore.getState().toast(replace && replaces ? `Replaced ${replaces.name}` : `Added ${pack.name}`, "success");
      onClose();
    } catch (e) {
      setError(toError(e).message);
    }
  };
  return (
    <Modal
      title={`Add ${pack.name}`}
      onClose={onClose}
      width={560}
      footer={
        <>
          <label className="mr-auto flex items-center gap-2 text-[12px]">
            <input type="checkbox" checked={use} onChange={(e) => setUse(e.target.checked)} /> Use it as the session bot
          </label>
          <button className="btn-ghost" onClick={onClose}>
            Cancel
          </button>
          <button className="btn-primary" onClick={save}>
            {replace && replaces ? "Replace bot" : "Add bot"}
          </button>
        </>
      }
    >
      <div className="space-y-3 text-[12.5px]">
        <div>
          <div className="font-medium">{pack.name}</div>
          <div className="text-[11.5px] text-muted">
            {[pack.author && `by ${pack.author}`, pack.description].filter(Boolean).join(" · ") || "No description"}
          </div>
        </div>
        <BotPreview kind={packKind(pack.id)} pack={pack} />
        <RemovedList removed={removed} />
        {replaces && (
          <label className="flex items-center gap-2 text-[12px]">
            <input type="checkbox" checked={replace} onChange={(e) => setReplace(e.target.checked)} /> Replace the {replaces.name} you have (clear to keep
            both)
          </label>
        )}
        {error && (
          <p className="text-danger" role="alert">
            {error}
          </p>
        )}
      </div>
    </Modal>
  );
}

/** Settings → Editor → Session bot: the packs the user added, with import, export and delete. */
export function BotPackList() {
  const packs = useStore((s) => s.botPacks);
  const [checked, setChecked] = useState<{ checked: CheckedPack; replaces?: BotPack } | null>(null);

  const importFile = async () => {
    try {
      const path = await openDialog({ multiple: false, directory: false, filters: [{ name: "DataBrain bot", extensions: ["json"] }] });
      if (typeof path !== "string") return;
      const { text } = await api.readSqlFile(path);
      const { botPacks, botPackLeftovers } = useStore.getState();
      // Ids kept for entries this version can't show are taken too: a new pack never lands on one.
      const leftoverIds = botPackLeftovers.flatMap((v) => (v && typeof v === "object" && typeof (v as { id?: unknown }).id === "string" ? [(v as { id: string }).id] : []));
      const wanted = checkPack(text).pack.id;
      const replaces = botPacks.find((p) => p.id === wanted);
      if (!replaces && botPacks.length >= MAX_PACKS) throw new Error(`you have ${MAX_PACKS} bots already: delete one first.`);
      setChecked({ checked: checkPack(text, [...botPacks.map((p) => p.id), ...leftoverIds]), replaces });
    } catch (e) {
      useStore.getState().toast(`That bot can't be added: ${toError(e).message}`, "error");
    }
  };

  const exportPack = async (pack: BotPack) => {
    try {
      const path = await saveDialog({ defaultPath: `${pack.id}.databrain-bot.json`, filters: [{ name: "DataBrain bot", extensions: ["json"] }] });
      if (!path) return;
      await api.saveTextFile(path, packFile(pack));
      useStore.getState().toast(`Saved ${path.split(/[\\/]/).pop()}`, "success");
    } catch (e) {
      useStore.getState().toast(toError(e).message, "error");
    }
  };

  const remove = (pack: BotPack) =>
    useStore.getState().askConfirm({
      title: `Delete ${pack.name}?`,
      reasons: [
        "The bot is removed from DataBrain. Export it first to keep a copy.",
        ...(useStore.getState().sessionBotLook.character === packKind(pack.id) ? ["It is your session bot now: Random takes its place."] : []),
      ],
      confirmLabel: "Delete",
      onConfirm: () => useStore.getState().deleteBotPack(pack.id),
    });

  return (
    <div className="space-y-1.5 pt-1">
      {packs.length > 0 && (
        <ul className="divide-y divide-line rounded-lg border border-line" aria-label="Your bots">
          {packs.map((p) => (
            <li key={p.id} className="flex items-center gap-2 px-2 py-1.5">
              <BotFigure kind={packKind(p.id)} pack={p} mood="idle" size={28} mini />
              <span className="min-w-0 flex-1 truncate text-[12px]">
                {p.name}
                {p.author && <span className="text-muted"> · by {p.author}</span>}
              </span>
              <button className="icon-btn h-6 w-6" aria-label={`Export ${p.name}`} title="Export to a file" onClick={() => void exportPack(p)}>
                <Download size={13} />
              </button>
              <button className="icon-btn h-6 w-6" aria-label={`Delete ${p.name}`} title="Delete" onClick={() => remove(p)}>
                <Trash2 size={13} />
              </button>
            </li>
          ))}
        </ul>
      )}
      <div className="flex flex-wrap items-center gap-2">
        <button className="btn-ghost border border-line" onClick={() => void importFile()}>
          <Upload size={13} /> Import a bot…
        </button>
      </div>
      <p className="text-[11.5px] text-muted">
        A bot is one JSON file with its drawing (SVG) and animations (CSS). DataBrain checks it when you add it and every time it shows it: nothing in a
        bot runs, loads a file or reaches the rest of the app.{" "}
        <button className="inline-flex items-center gap-0.5 text-accent hover:underline" onClick={() => void api.openLink(BOT_PACKS_DOC).catch(() => {})}>
          How to make one <ExternalLink size={10} />
        </button>
      </p>
      {checked && <BotPackDialog checked={checked.checked} replaces={checked.replaces} onClose={() => setChecked(null)} />}
    </div>
  );
}
