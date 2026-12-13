import { useEffect, useRef, useState } from "react";
import { Loader2, Sparkles } from "lucide-react";
import { api, toError } from "../lib/api";
import { MAX_PACKS, checkPack, packKind, type CheckedPack } from "../lib/botPack";
import { uid } from "../lib/util";
import { useAi } from "../aiStore";
import { useStore } from "../store";
import { BotFigure } from "./BotCharacter";
import { BotPreview, RemovedList } from "./BotPreview";
import { Modal } from "./ui";

/** Ideas to start from. */
export const BOT_IDEAS = ["A cat that wags its tail", "A tiny dragon that puffs sparks", "A cup of coffee with steam", "A ghost that waves"];

/** Ids a new pack may not take: the packs shown and the entries kept for a later version. */
function takenIds(): string[] {
  const { botPacks, botPackLeftovers } = useStore.getState();
  const left = botPackLeftovers.flatMap((v) => (v && typeof v === "object" && typeof (v as { id?: unknown }).id === "string" ? [(v as { id: string }).id] : []));
  return [...botPacks.map((p) => p.id), ...left];
}

/**
 * Settings → Editor → Session bot → Make one with AI: the user describes a
 * bot and the AI panel's provider writes its pack. Only the description goes
 * to the provider. The answer is checked like an imported pack (one round
 * of fixing when it is refused) and shown in every mood and move before it
 * is added.
 */
export function BotMaker({ onClose }: { onClose: () => void }) {
  const providers = useAi((s) => s.providers);
  const providerId = useAi((s) => s.providerId);
  const model = useAi((s) => s.model);
  const provider = providers.find((p) => p.id === providerId) ?? providers[0];
  const [description, setDescription] = useState("");
  const [making, setMaking] = useState(false);
  const [checked, setChecked] = useState<CheckedPack | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [use, setUse] = useState(true);
  const running = useRef<string | null>(null);
  const asked = useRef(0);

  // Closed while it works: the call is stopped.
  useEffect(
    () => () => {
      asked.current++;
      if (running.current) void api.aiCancel(running.current).catch(() => {});
    },
    [],
  );

  const full = useStore((s) => s.botPacks.length >= MAX_PACKS);
  const blocked = !provider ? "Add an AI provider in the AI panel first." : full ? `You have ${MAX_PACKS} bots already: delete one first.` : null;

  const ask = async (retry?: { answer: string; problem: string }) => {
    const rid = `bot-${uid()}`;
    running.current = rid;
    try {
      return await api.aiMakeBot(rid, { provider_id: provider?.id ?? null, model: provider?.id === providerId ? model : null, description, retry: retry ?? null });
    } finally {
      if (running.current === rid) running.current = null;
    }
  };

  const make = async () => {
    // One call at a time (⌘↵ while one runs would leave the first running, out of Stop's reach).
    if (!description.trim() || blocked || running.current) return;
    const n = ++asked.current;
    let first: string | null = null;
    setMaking(true);
    setError(null);
    setChecked(null);
    try {
      const answer = await ask();
      if (n !== asked.current) return;
      let result: CheckedPack;
      try {
        result = checkPack(answer, takenIds());
      } catch (e) {
        // One round of fixing: the model sees what was refused and why.
        first = toError(e).message;
        const fixed = await ask({ answer, problem: first });
        if (n !== asked.current) return;
        result = checkPack(fixed, takenIds());
      }
      setChecked(result);
    } catch (e) {
      if (n !== asked.current) return;
      const err = toError(e);
      const why = first && first !== err.message ? ` (the first try: ${first})` : "";
      setError(err.kind === "cancelled" ? null : `The AI's bot couldn't be used: ${err.message}${why}`);
    } finally {
      if (n === asked.current) setMaking(false);
    }
  };

  const stop = () => {
    asked.current++;
    if (running.current) void api.aiCancel(running.current).catch(() => {});
    running.current = null;
    setMaking(false);
  };

  const add = () => {
    if (!checked) return;
    try {
      useStore.getState().saveBotPack(checked.pack);
      if (use) useStore.getState().setSessionBotLook({ character: packKind(checked.pack.id) });
      useStore.getState().toast(`Added ${checked.pack.name}`, "success");
      onClose();
    } catch (e) {
      setError(toError(e).message);
    }
  };

  return (
    <Modal
      title="Make a bot with AI"
      onClose={onClose}
      width={580}
      footer={
        <>
          {checked && (
            <label className="mr-auto flex items-center gap-2 text-[12px]">
              <input type="checkbox" checked={use} onChange={(e) => setUse(e.target.checked)} /> Use it as the session bot
            </label>
          )}
          <button className="btn-ghost" onClick={onClose}>
            Cancel
          </button>
          {making ? (
            <button className="btn" onClick={stop}>
              Stop
            </button>
          ) : (
            <button className={checked ? "btn" : "btn-primary"} disabled={!description.trim() || !!blocked} onClick={() => void make()}>
              <Sparkles size={13} /> {checked ? "Make it again" : "Make it"}
            </button>
          )}
          {checked && (
            <button className="btn-primary" onClick={add}>
              Add bot
            </button>
          )}
        </>
      }
    >
      <div className="space-y-3 text-[12.5px]">
        <label className="block space-y-1">
          <span className="text-[12px] font-medium">Describe your bot</span>
          <textarea
            className="field min-h-[64px] w-full resize-y"
            autoFocus
            maxLength={1000}
            placeholder="A round owl with big eyes that flaps its wings while a query runs"
            value={description}
            onChange={(e) => setDescription(e.target.value)}
            onKeyDown={(e) => e.key === "Enter" && (e.metaKey || e.ctrlKey) && void make()}
          />
        </label>
        <div className="flex flex-wrap gap-1">
          {BOT_IDEAS.map((idea) => (
            <button key={idea} className="rounded-full border border-line px-2 py-0.5 text-[11px] text-muted hover:border-muted hover:text-fg" onClick={() => setDescription(idea)}>
              {idea}
            </button>
          ))}
        </div>
        <p className="text-[11.5px] text-muted">
          {blocked ?? `${provider!.name} (the AI panel's provider) draws it. Only your description is sent. DataBrain checks what comes back like any bot file.`}
        </p>
        {making && (
          <div className="flex items-center gap-3 rounded-lg border border-line bg-panel-2 px-3 py-2" role="status">
            <BotFigure kind="brainy" mood="think" size={40} mini />
            <span className="flex items-center gap-1.5 text-muted">
              <Loader2 size={13} className="animate-spin" /> Drawing your bot… this can take a minute.
            </span>
          </div>
        )}
        {checked && (
          <>
            <div>
              <div className="font-medium">{checked.pack.name}</div>
              {checked.pack.description && <div className="text-[11.5px] text-muted">{checked.pack.description}</div>}
            </div>
            <BotPreview kind={packKind(checked.pack.id)} pack={checked.pack} />
            <RemovedList removed={checked.removed} />
          </>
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
