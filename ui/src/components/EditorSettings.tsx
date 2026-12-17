import { useEffect, useState } from "react";
import { useAi } from "../aiStore";
import { inlineCapable, reasonsFirst } from "../lib/inlineAi";
import { Plus, Shuffle, Trash2 } from "lucide-react";
import { kbd } from "../lib/platform";
import { BUILTIN_SNIPPETS, snippetPreview, type Snippet } from "../lib/snippets";
import { useStore } from "../store";
import { BOT_KINDS, BOT_NAMES, BOT_WAYS, WAY_NAMES, type BotChoice, type BotEffect, type WayChoice } from "../lib/botMotion";
import { packKind, type BotPack } from "../lib/botPack";
import { BotFigure } from "./BotCharacter";
import { BotPackList } from "./BotPacks";

/** Settings → Editor: Vim keys, the session bot, inline AI completion and SQL snippets. */
export function EditorSettings() {
  const inline = useStore((s) => s.inlineAiCompletion);
  const setInline = useStore((s) => s.setInlineAiCompletion);
  const choice = useStore((s) => s.inlineAiProvider);
  const setChoice = useStore((s) => s.setInlineAiProvider);
  const providers = useAi((s) => s.providers);
  const panelId = useAi((s) => s.providerId);
  const loadModels = useAi((s) => s.loadModels);
  const capable = inlineCapable(providers);
  // A chosen provider that was removed: the AI panel's is used.
  const chosen = choice && capable.some((p) => p.id === choice.provider_id) ? choice : null;
  const panel = providers.find((p) => p.id === panelId) ?? providers[0];
  const [models, setModels] = useState<string[]>([]);
  const chosenId = chosen?.provider_id ?? null;
  useEffect(() => {
    setModels([]);
    if (!chosenId) return;
    let alive = true;
    loadModels(chosenId)
      .then((m) => alive && setModels(m))
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, [chosenId, loadModels]);
  const chosenView = chosen ? capable.find((p) => p.id === chosen.provider_id) : undefined;
  const defaultModel = chosenView?.config.fast_model || chosenView?.config.default_model || "";
  // The model suggestions come from: the one chosen here, else its provider's, else the AI panel's.
  const inlineModel = chosen ? chosen.model.trim() || defaultModel : panel?.config.fast_model || panel?.config.default_model || "";
  const vimKeys = useStore((s) => s.vimKeys);
  const setVimKeys = useStore((s) => s.setVimKeys);
  const sessionBot = useStore((s) => s.sessionBot);
  const setSessionBot = useStore((s) => s.setSessionBot);
  const botLook = useStore((s) => s.sessionBotLook);
  const setBotLook = useStore((s) => s.setSessionBotLook);
  const botPacks = useStore((s) => s.botPacks);
  const snippets = useStore((s) => s.sqlSnippets);
  const setSnippets = useStore((s) => s.setSqlSnippets);
  const [draft, setDraft] = useState<Snippet>({ prefix: "", body: "", description: "" });
  const prefixOk = /^[\w$#@-]+$/.test(draft.prefix.trim());
  const canAdd = prefixOk && draft.body.trim() !== "";
  const add = () => {
    if (!canAdd) return;
    const p = draft.prefix.trim();
    setSnippets([...snippets.filter((s) => s.prefix.toLowerCase() !== p.toLowerCase()), { prefix: p, body: draft.body, description: draft.description?.trim() || undefined }]);
    setDraft({ prefix: "", body: "", description: "" });
  };
  return (
    <div className="max-w-xl space-y-2 text-[12.5px]">
      <h3 className="text-[13px] font-medium">Keys</h3>
      <label className="flex items-center gap-2 text-[12px]">
        <input type="checkbox" checked={vimKeys} onChange={(e) => setVimKeys(e.target.checked)} /> Vim keys
      </label>
      <p className="text-[11.5px] text-muted">
        Normal, insert and visual modes in query tabs and notebook cells, with the mode and <code>:</code> commands in a line under the editor. Editors
        start in normal mode. {kbd("Esc")} first dismisses an inline AI suggestion, then leaves insert mode. {kbd("⌘↵")} and the other run keys work in
        every mode.
      </p>

      <h3 className="pt-3 text-[13px] font-medium">Session bot</h3>
      <label className="flex items-center gap-2 text-[12px]">
        <input type="checkbox" checked={sessionBot} onChange={(e) => setSessionBot(e.target.checked)} /> Show the session bot
      </label>
      <p className="text-[11.5px] text-muted">
        A small character in the corner of the editor area. Click it for what DataBrain knows about the tab in front: the tables its SQL names, the
        tables you used lately and most, and your last error. That comes from this computer (history, the explorer cache and the knowledge index); only
        a question you pick under "Ask AI" goes to the assistant. Drag it anywhere and it finds its way back to the corner.
      </p>
      <div role="radiogroup" aria-label="Character" className="flex flex-wrap gap-1.5 pt-1">
        {[
          ...BOT_KINDS.map((k) => ({ choice: k as BotChoice, label: BOT_NAMES[k].name, title: `${BOT_NAMES[k].name}, ${BOT_NAMES[k].what}` })),
          ...botPacks.map((p) => ({ choice: packKind(p.id) as BotChoice, label: p.name, title: p.description ?? `${p.name}, a bot you added`, pack: p })),
          { choice: "random" as BotChoice, label: "Random", title: "A different one each time DataBrain starts" },
        ].map(({ choice, label, title, pack }: { choice: BotChoice; label: string; title: string; pack?: BotPack }) => {
          const on = botLook.character === choice;
          return (
            <button
              key={choice}
              role="radio"
              aria-checked={on}
              aria-label={label}
              title={title}
              className={`flex w-[68px] flex-col items-center gap-0.5 rounded-lg border px-1 pb-1 pt-1.5 text-[11px] transition ${on ? "border-accent bg-accent/10 text-fg" : "border-line text-muted hover:border-muted hover:text-fg"}`}
              onClick={() => setBotLook({ character: choice })}
            >
              {choice === "random" ? (
                <span className="grid h-10 w-10 place-items-center">
                  <Shuffle size={18} />
                </span>
              ) : (
                <BotFigure kind={choice} pack={pack} mood={on ? "happy" : "idle"} size={40} mini />
              )}
              <span className="w-full truncate text-center">{label}</span>
            </button>
          );
        })}
      </div>
      <BotPackList />
      <div className="grid grid-cols-[auto_1fr] items-center gap-x-2 gap-y-1.5 pt-1 text-[12px]">
        <label htmlFor="bot-effect" className="text-muted">
          When clicked
        </label>
        <select
          id="bot-effect"
          className="field h-7 w-40 py-0"
          value={botLook.effect}
          onChange={(e) => setBotLook({ effect: e.target.value as BotEffect })}
        >
          <option value="sparkles">Sparkles</option>
          <option value="confetti">Confetti</option>
          <option value="ripple">Ripple</option>
          <option value="none">Nothing</option>
        </select>
        <label htmlFor="bot-way" className="text-muted">
          Way home
        </label>
        <select id="bot-way" className="field h-7 w-56 py-0" value={botLook.way} onChange={(e) => setBotLook({ way: e.target.value as WayChoice })}>
          <option value="random">A different one each time</option>
          {BOT_WAYS.map((w) => (
            <option key={w} value={w}>
              {WAY_NAMES[w]}
            </option>
          ))}
        </select>
      </div>
      <p className="text-[11.5px] text-muted">
        A way that doesn't fit where you let go (a balloon from the floor, another character's own way) falls back to the parachute, the jets or a run.
      </p>
      <label className="flex items-center gap-2 text-[12px]">
        <input type="checkbox" checked={botLook.tips} onChange={(e) => setBotLook({ tips: e.target.checked })} /> Say so in a bubble when a run fails
      </label>
      <label className="flex items-center gap-2 text-[12px]">
        <input type="checkbox" checked={botLook.tricks} onChange={(e) => setBotLook({ tricks: e.target.checked })} /> Tricks: little acts while idle, and
        reactions to runs, exports, shakes and throws
      </label>
      <label className="flex items-center gap-2 text-[12px]">
        <input type="checkbox" checked={botLook.notices} onChange={(e) => setBotLook({ notices: e.target.checked })} /> Tell me in a bubble when a job,
        export, load or a query in another tab ends
      </label>

      <h3 className="pt-3 text-[13px] font-medium">Inline AI completion</h3>
      <label className="flex items-center gap-2 text-[12px]">
        <input type="checkbox" checked={inline} onChange={(e) => setInline(e.target.checked)} /> Suggest how the SQL goes on while I type
      </label>
      <p className="text-[11.5px] text-muted">
        After a short pause, the provider below suggests the rest of the statement in grey at the cursor. {kbd("Tab")} accepts it,{" "}
        {kbd("⌘→")} accepts the next word, {kbd("Esc")} dismisses it, and {kbd("⌥\\")} asks right away (also with this turned off). The SQL around the
        cursor and a few relevant tables from the connection's knowledge index are sent to the provider; connections with AI turned off, or providers
        the connection doesn't allow, get no suggestions.
      </p>
      <div className="grid grid-cols-[auto_1fr] items-center gap-x-2 gap-y-1.5 text-[12px]">
        <label htmlFor="inline-provider" className="text-muted">
          Provider
        </label>
        <select
          id="inline-provider"
          className="field h-7 py-0"
          value={chosen?.provider_id ?? ""}
          onChange={(e) => setChoice(e.target.value ? { provider_id: e.target.value, model: "" } : null)}
        >
          <option value="">Same as the AI panel{panel ? ` (${panel.name})` : ""}</option>
          {capable.map((p) => (
            <option key={p.id} value={p.id}>
              {p.name}
            </option>
          ))}
        </select>
        {chosen && (
          <>
            <label htmlFor="inline-model" className="text-muted">
              Model
            </label>
            <input
              id="inline-model"
              className="field h-7 py-0 font-mono text-[11.5px]"
              list="inline-models"
              placeholder={defaultModel ? `${defaultModel} (the provider's ${chosenView?.config.fast_model ? "fast" : "default"} model)` : "Model"}
              value={chosen.model}
              onChange={(e) => setChoice({ ...chosen, model: e.target.value })}
            />
            <datalist id="inline-models">
              {models.map((m) => (
                <option key={m} value={m} />
              ))}
            </datalist>
          </>
        )}
      </div>
      {reasonsFirst(inlineModel) && (
        <p className="text-[11.5px] text-warning">
          {inlineModel} reasons before it answers, so suggestions come slower and cost more (it is asked to reason as little as it may). A fast model without
          reasoning suits inline completion best.
        </p>
      )}
      {!chosen && panel?.kind === "kiro" && (
        <p className="text-[11.5px] text-warning">
          The AI panel uses Kiro, which runs as an agent and can't complete inline: choose another provider here (a local model in Ollama or LM Studio
          works well and keeps the SQL on this computer).
        </p>
      )}
      {capable.length === 0 && providers.length > 0 && (
        <p className="text-[11.5px] text-muted">Add a model provider (OpenAI, Anthropic, Gemini, Ollama, …) in Settings → AI providers to get suggestions.</p>
      )}

      <h3 className="pt-3 text-[13px] font-medium">SQL snippets</h3>
      <p className="text-[11.5px] text-muted">
        Type a snippet's prefix in the editor and pick it from the completion list. <code>${"{name}"}</code> marks a field: {kbd("Tab")} goes to the next one,{" "}
        {kbd("⇧Tab")} back. Your snippets come first; one with the prefix of a built-in snippet replaces it.
      </p>
      {snippets.length > 0 && (
        <ul className="divide-y divide-line rounded-md border border-line">
          {snippets.map((s) => (
            <li key={s.prefix} className="flex items-start gap-2 px-2 py-1.5">
              <code className="w-20 shrink-0 truncate font-medium">{s.prefix}</code>
              <div className="min-w-0 flex-1">
                {s.description && <div className="text-[11.5px] text-muted">{s.description}</div>}
                <pre className="whitespace-pre-wrap break-words font-mono text-[11.5px]">{snippetPreview(s.body)}</pre>
              </div>
              <button
                className="icon-btn h-6 w-6 shrink-0"
                aria-label={`Delete snippet ${s.prefix}`}
                title="Delete"
                onClick={() => setSnippets(snippets.filter((x) => x.prefix !== s.prefix))}
              >
                <Trash2 size={12} />
              </button>
            </li>
          ))}
        </ul>
      )}
      <div className="space-y-1.5 rounded-md border border-line p-2">
        <div className="flex gap-2">
          <input
            className={`field w-28 ${draft.prefix && !prefixOk ? "border-danger" : ""}`}
            placeholder="Prefix"
            aria-label="Snippet prefix"
            value={draft.prefix}
            onChange={(e) => setDraft({ ...draft, prefix: e.target.value })}
          />
          <input className="field min-w-0 flex-1" placeholder="Description (optional)" aria-label="Snippet description" value={draft.description ?? ""} onChange={(e) => setDraft({ ...draft, description: e.target.value })} />
        </div>
        <textarea
          className="field h-20 w-full font-mono text-[12px]"
          placeholder={"SELECT ${columns}\nFROM ${table}"}
          aria-label="Snippet text"
          value={draft.body}
          onChange={(e) => setDraft({ ...draft, body: e.target.value })}
        />
        <button className="btn-ghost border border-line" disabled={!canAdd} onClick={add}>
          <Plus size={13} /> Add snippet
        </button>
      </div>
      <details className="text-[12px]">
        <summary className="cursor-pointer text-muted">Built-in snippets ({BUILTIN_SNIPPETS.length})</summary>
        <ul className="mt-1 space-y-1">
          {BUILTIN_SNIPPETS.map((s) => (
            <li key={s.prefix} className="flex gap-2">
              <code className="w-12 shrink-0 font-medium">{s.prefix}</code>
              <span className="text-muted">{s.description}</span>
            </li>
          ))}
        </ul>
      </details>
    </div>
  );
}
