// Things elsewhere in the app the session bot reacts to (SessionBot.tsx),
// without those places knowing about it: a cue goes to whoever listens.

/** `export`: an export of a result finished. */
export type BotCue = "export";

const listeners = new Set<(cue: BotCue) => void>();

export function cueBot(cue: BotCue): void {
  for (const f of [...listeners]) f(cue);
}

/** Listens for cues until the returned function is called. */
export function onBotCue(f: (cue: BotCue) => void): () => void {
  listeners.add(f);
  return () => {
    listeners.delete(f);
  };
}
