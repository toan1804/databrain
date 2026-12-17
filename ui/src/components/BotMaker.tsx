import { useEffect, useRef, useState } from "react";
import { Loader2, RefreshCw, Sparkles } from "lucide-react";
import { api, toError } from "../lib/api";
import { MAX_PACKS, checkPack, packKind, type BotPack, type CheckedPack } from "../lib/botPack";
import { uid } from "../lib/util";
import { useAi } from "../aiStore";
import { useStore } from "../store";
import { BotFigure } from "./BotCharacter";
import { BotPreview, RemovedList } from "./BotPreview";
import { Modal } from "./ui";

/** Ideas to start from. */
export const BOT_IDEAS = ["A cat that wags its tail", "A tiny dragon that puffs sparks", "A cup of coffee with steam", "A ghost that waves"];
/** Ideas for a change, once there is a bot. */
export const CHANGE_IDEAS = ["Bigger eyes", "Brighter colours", "Simpler shapes", "More movement while idle"];

/** A bot bigger than this (bytes of JSON) is too big for the AI to change: it couldn't send it back whole (crates/ai/src/bot.rs MAX_BASE). */
export const MAX_CHANGE_BYTES = 45_000;

/** Ids a new pack may not take: the packs shown and the entries kept for a later version. */
function takenIds(): string[] {
  const { botPacks, botPackLeftovers } = useStore.getState();
  const left = botPackLeftovers.flatMap((v) => (v && typeof v === "object" && typeof (v as { id?: unknown }).id === "string" ? [(v as { id: string }).id] : []));
  return [...botPacks.map((p) => p.id), ...left];
}

/**
 * One version of the bot in the chat: what was asked, the version it
 * changed (null: drawn from scratch, or the bot the chat started from) and
 * the checked pack.
 */
interface Version {
  ask: string;
  from: number | null;
  made: CheckedPack;
}

/**
 * A version as the dialog draws it: an id no pack can have (pack ids start
 * with a letter or digit), so versions don't restyle each other or the
 * bot of the same id where it is shown.
 */
const drawnAs = (pack: BotPack, i: number): BotPack => ({ ...pack, id: `-ai-${i}` });

/**
 * Settings → Editor → Session bot → Make one with AI (or a bot's Improve
 * with AI): the user describes a bot and the AI panel's provider writes its
 * pack, then says what to change ("bigger ears") as often as they like:
 * each answer is a new version of the bot, and any version can be picked
 * again (a change is made to the version shown). Only what the user writes
 * goes to the provider, with the bot shown when a change is asked. Each
 * answer is checked like an imported pack (one round of fixing when it is
 * refused) and shown in every mood and move before it is added. `start`: a
 * bot the user has; saving replaces it (its id kept).
 */
export function BotMaker({ onClose, start }: { onClose: () => void; start?: BotPack }) {
  const providers = useAi((s) => s.providers);
  const providerId = useAi((s) => s.providerId);
  const model = useAi((s) => s.model);
  const provider = providers.find((p) => p.id === providerId) ?? providers[0];
  const [text, setText] = useState("");
  const [versions, setVersions] = useState<Version[]>(() => (start ? [{ ask: "", from: null, made: { pack: start, removed: [] } }] : []));
  const [shown, setShown] = useState<number | null>(start ? 0 : null);
  /** The ask being answered (shown in the chat until its answer comes). */
  const [pending, setPending] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [use, setUse] = useState(true);
  const running = useRef<string | null>(null);
  const asked = useRef(0);
  const log = useRef<HTMLOListElement>(null);

  // Closed while it works: the call is stopped.
  useEffect(
    () => () => {
      asked.current++;
      if (running.current) void api.aiCancel(running.current).catch(() => {});
    },
    [],
  );
  // The newest ask or version comes into view.
  useEffect(() => {
    const el = log.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [versions.length, pending]);

  const full = useStore((s) => !start && s.botPacks.length >= MAX_PACKS);
  const blocked = !provider ? "Add an AI provider in the AI panel first." : full ? `You have ${MAX_PACKS} bots already: delete one first.` : null;
  const current = shown != null ? versions[shown] : undefined;
  const changing = !!current;
  const making = pending != null;

  /** What was asked on the way to version `i`, oldest first. */
  const asksTo = (i: number | null): string[] => {
    const out: string[] = [];
    for (let at = i; at != null; at = versions[at].from) if (versions[at].ask) out.unshift(versions[at].ask);
    return out;
  };

  const call = async (ask: string, from: number | null, retry?: { answer: string; problem: string }) => {
    const rid = `bot-${uid()}`;
    running.current = rid;
    const base = from != null ? JSON.stringify(versions[from].made.pack) : null;
    try {
      return await api.aiMakeBot(rid, {
        provider_id: provider?.id ?? null,
        model: provider?.id === providerId ? model : null,
        description: ask,
        base,
        earlier: asksTo(from),
        retry: retry ?? null,
      });
    } finally {
      if (running.current === rid) running.current = null;
    }
  };

  /** Asks for `ask` made to version `from` (null: a new bot); the answer becomes the newest version. */
  const send = async (ask: string, from: number | null) => {
    // One call at a time (⌘↵ while one runs would leave the first running, out of Stop's reach).
    if (!ask.trim() || blocked || running.current) return;
    if (from != null) {
      const bytes = new TextEncoder().encode(JSON.stringify(versions[from].made.pack)).length;
      if (bytes > MAX_CHANGE_BYTES)
        return setError(
          `This bot is too big for the AI to change (${Math.ceil(bytes / 1000)} KB, at most ${MAX_CHANGE_BYTES / 1000} KB): it couldn't send it back whole. Change it in the editor (✎) instead.`,
        );
    }
    const n = ++asked.current;
    // The bot being changed keeps its id: only the others are taken.
    const taken = takenIds().filter((id) => id !== start?.id);
    let first: string | null = null;
    setPending(ask.trim());
    setError(null);
    try {
      const answer = await call(ask, from);
      if (n !== asked.current) return;
      let result: CheckedPack;
      try {
        result = checkPack(answer, taken);
      } catch (e) {
        // One round of fixing: the model sees what was refused and why.
        first = toError(e).message;
        const fixed = await call(ask, from, { answer, problem: first });
        if (n !== asked.current) return;
        result = checkPack(fixed, taken);
      }
      // One call at a time: no version was added since this one was asked.
      setVersions([...versions, { ask: ask.trim(), from, made: result }]);
      setShown(versions.length);
      // The box is cleared once it worked (a failed ask stays, to change or send again).
      setText((t) => (t === ask ? "" : t));
    } catch (e) {
      if (n !== asked.current) return;
      const err = toError(e);
      const why = first && first !== err.message ? ` (the first try: ${first})` : "";
      setError(err.kind === "cancelled" ? null : `The AI's bot couldn't be used: ${err.message}${why}`);
    } finally {
      if (n === asked.current) setPending(null);
    }
  };

  const submit = () => void send(text, shown);
  /** The newest version's ask again, to the same version: another try at it. */
  const last = versions.length ? versions[versions.length - 1] : undefined;
  const again = last && last.ask ? () => void send(last.ask, last.from) : undefined;

  const stop = () => {
    asked.current++;
    if (running.current) void api.aiCancel(running.current).catch(() => {});
    running.current = null;
    setPending(null);
  };

  /** A version the AI made that isn't saved: closing asks first. */
  const unsaved = versions.some((v) => v.ask);
  const close = () => {
    if (!unsaved) return onClose();
    useStore.getState().askConfirm({
      title: "Close without saving?",
      reasons: [start ? `The changes the AI made to ${start.name} are lost.` : "The bot the AI drew is lost."],
      confirmLabel: "Close without saving",
      onConfirm: onClose,
    });
  };

  const save = () => {
    if (!current) return;
    try {
      const pack = start ? { ...current.made.pack, id: start.id } : current.made.pack;
      useStore.getState().saveBotPack(pack);
      if (use && !start) useStore.getState().setSessionBotLook({ character: packKind(pack.id) });
      useStore.getState().toast(start ? `Saved ${pack.name}` : `Added ${pack.name}`, "success");
      onClose();
    } catch (e) {
      setError(toError(e).message);
    }
  };

  const label = (i: number) => (start ? (i ? `Version ${i + 1}` : "Your bot") : `Version ${i + 1}`);
  /** A version's name, and the version it changed when that isn't the one before. */
  const named = (v: Version, i: number) => `${v.made.pack.name}${v.from != null && v.from !== i - 1 ? ` (from ${label(v.from).toLowerCase()})` : ""}`;
  const field = changing ? "What should change?" : "Describe your bot";

  return (
    <Modal
      title={start ? `Improve ${start.name} with AI` : "Make a bot with AI"}
      onClose={close}
      width={600}
      footer={
        <>
          {current && !start && (
            <label className="mr-auto flex items-center gap-2 text-[12px]">
              <input type="checkbox" checked={use} onChange={(e) => setUse(e.target.checked)} /> Use it as the session bot
            </label>
          )}
          <button className="btn-ghost" onClick={close}>
            Cancel
          </button>
          {making ? (
            <button className="btn" onClick={stop}>
              Stop
            </button>
          ) : (
            <>
              {again && (
                <button className="btn" disabled={!!blocked} title={`Ask "${last!.ask}" again for another try`} onClick={again}>
                  <RefreshCw size={13} /> Try again
                </button>
              )}
              <button className={current && (!start || current.ask) ? "btn" : "btn-primary"} disabled={!text.trim() || !!blocked} onClick={submit}>
                <Sparkles size={13} /> {changing ? "Change it" : "Make it"}
              </button>
            </>
          )}
          {current && (start ? current.ask : true) && (
            <button className="btn-primary" disabled={making} onClick={save}>
              {start ? "Save changes" : "Add bot"}
            </button>
          )}
        </>
      }
    >
      <div className="space-y-3 text-[12.5px]">
        {(versions.length > 0 || pending) && (
          <ol ref={log} className="max-h-44 space-y-1.5 overflow-y-auto rounded-lg border border-line bg-panel-2 p-2" aria-label="Your chat with the AI">
            {versions.map((v, i) => (
              <li key={i} className="space-y-1">
                {v.ask && <div className="ml-auto w-fit max-w-[80%] rounded-xl rounded-br-sm bg-accent/15 px-2.5 py-1 text-[12px]">{v.ask}</div>}
                <button
                  className={`flex items-center gap-2 rounded-lg border px-2 py-1 text-left text-[12px] transition ${shown === i ? "border-accent bg-panel" : "border-line hover:border-muted"}`}
                  aria-pressed={shown === i}
                  aria-label={`${label(i)} · ${named(v, i)}`}
                  title={shown === i ? "Shown below: a change is made to this one" : "Show this version (a change is then made to it)"}
                  onClick={() => setShown(i)}
                >
                  <BotFigure kind={packKind(drawnAs(v.made.pack, i).id)} pack={drawnAs(v.made.pack, i)} mood="idle" size={24} mini />
                  <span>
                    <span className="font-medium">{label(i)}</span>
                    <span className="text-muted"> · {named(v, i)}</span>
                  </span>
                </button>
              </li>
            ))}
            {pending && (
              <li className="space-y-1">
                <div className="ml-auto w-fit max-w-[80%] rounded-xl rounded-br-sm bg-accent/15 px-2.5 py-1 text-[12px]">{pending}</div>
                <div className="flex items-center gap-2" role="status">
                  <BotFigure kind="brainy" mood="think" size={32} mini />
                  <span className="flex items-center gap-1.5 text-muted">
                    <Loader2 size={13} className="animate-spin" /> {changing ? "Changing your bot…" : "Drawing your bot…"} this can take a minute.
                  </span>
                </div>
              </li>
            )}
          </ol>
        )}
        <label className="block space-y-1">
          <span className="text-[12px] font-medium">{field}</span>
          <textarea
            className="field min-h-[56px] w-full resize-y"
            autoFocus
            maxLength={1000}
            placeholder={changing ? "Make the ears bigger and give it a blue scarf" : "A round owl with big eyes that flaps its wings while a query runs"}
            value={text}
            onChange={(e) => setText(e.target.value)}
            onKeyDown={(e) => e.key === "Enter" && (e.metaKey || e.ctrlKey) && submit()}
          />
        </label>
        <div className="flex flex-wrap gap-1">
          {(changing ? CHANGE_IDEAS : BOT_IDEAS).map((idea) => (
            <button key={idea} className="rounded-full border border-line px-2 py-0.5 text-[11px] text-muted hover:border-muted hover:text-fg" onClick={() => setText(idea)}>
              {idea}
            </button>
          ))}
        </div>
        <p className="text-[11.5px] text-muted">
          {blocked ??
            `${provider!.name} (the AI panel's provider) draws it. Only what you write here is sent, and for a change the bot shown. DataBrain checks what comes back like any bot file.`}
        </p>
        {error && (
          <p className="text-danger" role="alert">
            {error}
          </p>
        )}
        {current && (
          <>
            <div>
              <div className="font-medium">{current.made.pack.name}</div>
              {current.made.pack.description && <div className="text-[11.5px] text-muted">{current.made.pack.description}</div>}
            </div>
            <BotPreview kind={packKind(drawnAs(current.made.pack, shown!).id)} pack={drawnAs(current.made.pack, shown!)} />
            <RemovedList removed={current.made.removed} />
          </>
        )}
      </div>
    </Modal>
  );
}
