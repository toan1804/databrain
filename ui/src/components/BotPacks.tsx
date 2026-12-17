import { useState } from "react";
import { open as openDialog, save as saveDialog } from "@tauri-apps/plugin-dialog";
import { Download, ExternalLink, Pencil, Plus, Shapes, Sparkles, Trash2, Upload } from "lucide-react";
import { api, toError } from "../lib/api";
import { MAX_PACKS, checkPack, packFile, packKind, type BotPack, type CheckedPack } from "../lib/botPack";
import { useStore } from "../store";
import { BotFigure } from "./BotCharacter";
import { Modal } from "./ui";
import { BOT_PACKS_DOC, BotPreview, RemovedList } from "./BotPreview";
import { BotMaker } from "./BotMaker";
import { BotEditor, STARTER, draftOf, type BotDraft } from "./BotEditor";
import { BotBuilder } from "./BotBuilder";

export { BotPreview, RemovedList };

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
  /** The AI dialog: a bot to improve, or a new one. */
  const [making, setMaking] = useState<{ pack?: BotPack } | null>(null);
  /** The editor: a pack to change, or a new one (from the starter, or what the builder made). */
  const [editing, setEditing] = useState<{ pack?: BotPack; draft?: BotDraft } | null>(null);
  /** Build one: a new bot from parts. */
  const [building, setBuilding] = useState(false);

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
              <button className="icon-btn h-6 w-6" aria-label={`Improve ${p.name} with AI`} title="Improve it with AI: say what to change" onClick={() => setMaking({ pack: p })}>
                <Sparkles size={13} />
              </button>
              <button className="icon-btn h-6 w-6" aria-label={`Edit ${p.name}`} title="Edit its drawing and animations" onClick={() => setEditing({ pack: p })}>
                <Pencil size={13} />
              </button>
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
        <button className="btn-ghost border border-line" onClick={() => setMaking({})}>
          <Sparkles size={13} className="text-accent" /> Make one with AI…
        </button>
        <button
          className="btn-ghost border border-line"
          disabled={packs.length >= MAX_PACKS}
          title={packs.length >= MAX_PACKS ? `You have ${MAX_PACKS} bots already: delete one first.` : "Pick a body, eyes, a mouth and colours: no code"}
          onClick={() => setBuilding(true)}
        >
          <Shapes size={13} /> Build one…
        </button>
        <button
          className="btn-ghost border border-line"
          disabled={packs.length >= MAX_PACKS}
          title={packs.length >= MAX_PACKS ? `You have ${MAX_PACKS} bots already: delete one first.` : undefined}
          onClick={() => setEditing({})}
        >
          <Plus size={13} /> New bot…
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
      {making && <BotMaker start={making.pack} onClose={() => setMaking(null)} />}
      {building && (
        <BotBuilder
          onClose={() => setBuilding(false)}
          onFineTune={(draft) => {
            setBuilding(false);
            setEditing({ draft });
          }}
        />
      )}
      {editing && (
        <BotEditor start={editing.pack ? draftOf(editing.pack) : (editing.draft ?? STARTER)} editing={editing.pack} unsaved={!!editing.draft} onClose={() => setEditing(null)} />
      )}
    </div>
  );
}
