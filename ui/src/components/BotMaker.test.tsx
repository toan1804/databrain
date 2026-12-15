import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { readFileSync } from "node:fs";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ProviderView } from "../lib/bindings/ProviderView";

vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn(), save: vi.fn() }));

const { api } = await import("../lib/api");
const { useStore } = await import("../store");
const { useAi } = await import("../aiStore");
const { BotMaker } = await import("./BotMaker");
const { BotPackList } = await import("./BotPacks");
const { checkPack } = await import("../lib/botPack");
const checkPackOf = (text: string) => checkPack(text).pack;

const EXAMPLE = readFileSync(`${process.cwd()}/../docs/examples/whiskers.databrain-bot.json`, "utf8");
const provider = (over: Partial<ProviderView> = {}): ProviderView =>
  ({ id: "p1", kind: "openai", name: "OpenAI", has_key: true, config: {}, created_at: 0, updated_at: 0, ...over }) as ProviderView;
const initial = useStore.getState();
const initialAi = useAi.getState();

beforeEach(() => {
  (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
  vi.spyOn(api, "setSetting").mockResolvedValue(undefined as never);
  useAi.setState({ providers: [provider(), provider({ id: "p2", name: "Claude", kind: "anthropic" })], providerId: "p2", model: "claude-x" });
});

afterEach(() => {
  delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
  useStore.setState(initial, true);
  useAi.setState(initialAi, true);
  vi.restoreAllMocks();
});

const describeBot = (text: string) => fireEvent.change(screen.getByRole("textbox", { name: "Describe your bot" }), { target: { value: text } });

describe("BotMaker", () => {
  it("asks the AI panel's provider and model with the description only, then shows the bot and adds it", async () => {
    const made = vi.spyOn(api, "aiMakeBot").mockResolvedValue(EXAMPLE);
    const onClose = vi.fn();
    render(<BotMaker onClose={onClose} />);
    expect(screen.getByText(/Claude \(the AI panel's provider\) draws it\. Only what you write here is sent, and for a change the bot shown\./)).toBeTruthy();
    const make = screen.getByRole("button", { name: /Make it/ });
    expect(make).toBeDisabled();
    describeBot("an orange cat");
    fireEvent.click(make);
    expect(await screen.findByRole("status")).toHaveTextContent("Drawing your bot");
    await screen.findByRole("button", { name: "Add bot" });
    expect(made).toHaveBeenCalledTimes(1);
    expect(made.mock.calls[0][1]).toEqual({ provider_id: "p2", model: "claude-x", description: "an orange cat", base: null, earlier: [], retry: null });
    // Drawn under an id no pack has (versions don't restyle each other or a bot of the same id).
    expect(screen.getByTestId("bot-preview").querySelector('.bot-figure[data-kind="custom:-ai-0"] .tail')).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Add bot" }));
    expect(useStore.getState().botPacks.map((p) => p.id)).toEqual(["whiskers"]);
    expect(useStore.getState().sessionBotLook.character).toBe("custom:whiskers");
    expect(onClose).toHaveBeenCalled();
  });

  it("starts from an idea", () => {
    render(<BotMaker onClose={() => {}} />);
    fireEvent.click(screen.getByRole("button", { name: "A tiny dragon that puffs sparks" }));
    expect((screen.getByRole("textbox", { name: "Describe your bot" }) as HTMLTextAreaElement).value).toBe("A tiny dragon that puffs sparks");
  });

  it("sends a refused answer back once with why, and shows the fixed bot", async () => {
    const made = vi.spyOn(api, "aiMakeBot").mockResolvedValueOnce(`{"format": "cat"}`).mockResolvedValueOnce(EXAMPLE);
    render(<BotMaker onClose={() => {}} />);
    describeBot("a cat");
    fireEvent.click(screen.getByRole("button", { name: /Make it/ }));
    await screen.findByRole("button", { name: "Add bot" });
    expect(made).toHaveBeenCalledTimes(2);
    expect(made.mock.calls[1][1].retry).toEqual({ answer: `{"format": "cat"}`, problem: 'Not a DataBrain bot (its "format" must be "databrain-bot").' });
  });

  it("says why when the fixed answer is refused too, and can try again", async () => {
    vi.spyOn(api, "aiMakeBot").mockResolvedValue("I can't draw that.");
    render(<BotMaker onClose={() => {}} />);
    describeBot("a cat");
    fireEvent.click(screen.getByRole("button", { name: /Make it/ }));
    expect((await screen.findByRole("alert")).textContent).toBe("The AI's bot couldn't be used: The file isn't JSON.");
    expect(screen.queryByRole("button", { name: "Add bot" })).toBeNull();
    expect(screen.getByRole("button", { name: /Make it/ })).toBeEnabled();
  });

  it("shows what the check took out of the AI's bot", async () => {
    vi.spyOn(api, "aiMakeBot").mockResolvedValue(JSON.stringify({ ...JSON.parse(EXAMPLE), css: ".tail { position: fixed; opacity: 1 }" }));
    render(<BotMaker onClose={() => {}} />);
    describeBot("a cat");
    fireEvent.click(screen.getByRole("button", { name: /Make it/ }));
    expect((await screen.findByRole("note")).textContent).toContain("position");
  });

  it("stops the call when stopped or closed, and a late answer shows nothing", async () => {
    let answer!: (s: string) => void;
    vi.spyOn(api, "aiMakeBot").mockImplementation(() => new Promise((r) => (answer = r)));
    const cancel = vi.spyOn(api, "aiCancel").mockResolvedValue(true);
    const { unmount } = render(<BotMaker onClose={() => {}} />);
    describeBot("a cat");
    fireEvent.click(screen.getByRole("button", { name: /Make it/ }));
    await screen.findByRole("status");
    fireEvent.click(screen.getByRole("button", { name: "Stop" }));
    expect(cancel).toHaveBeenCalledWith(expect.stringMatching(/^bot-/));
    await act(async () => answer(EXAMPLE));
    expect(screen.queryByRole("button", { name: "Add bot" })).toBeNull();
    expect(screen.queryByRole("status")).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: /Make it/ }));
    await screen.findByRole("status");
    unmount();
    expect(cancel).toHaveBeenCalledTimes(2);
  });

  it("can't make a bot without a provider, or with 20 bots already; Kiro can", async () => {
    useAi.setState({ providers: [] });
    const { unmount } = render(<BotMaker onClose={() => {}} />);
    describeBot("a cat");
    expect(screen.getByText("Add an AI provider in the AI panel first.")).toBeTruthy();
    expect(screen.getByRole("button", { name: /Make it/ })).toBeDisabled();
    unmount();

    useAi.setState({ providers: [provider()], providerId: "p1" });
    const { checkPack } = await import("../lib/botPack");
    const pack = checkPack(EXAMPLE).pack;
    useStore.setState({ botPacks: Array.from({ length: 20 }, (_, i) => ({ ...pack, id: `c${i}` })) });
    const made = vi.spyOn(api, "aiMakeBot").mockResolvedValue(EXAMPLE);
    const second = render(<BotMaker onClose={() => {}} />);
    describeBot("a cat");
    expect(screen.getByText("You have 20 bots already: delete one first.")).toBeTruthy();
    expect(screen.getByRole("button", { name: /Make it/ })).toBeDisabled();
    expect(made).not.toHaveBeenCalled();
    second.unmount();

    useStore.setState({ botPacks: [] });
    useAi.setState({ providers: [provider({ kind: "kiro", name: "Kiro" })], providerId: "p1", model: null });
    render(<BotMaker onClose={() => {}} />);
    describeBot("a cat");
    fireEvent.click(screen.getByRole("button", { name: /Make it/ }));
    await screen.findByRole("button", { name: "Add bot" });
    expect(made.mock.calls[0][1]).toMatchObject({ provider_id: "p1" });
  });

  it("makes one bot at a time: ⌘↵ while it works asks nothing more", async () => {
    let answer!: (s: string) => void;
    const made = vi.spyOn(api, "aiMakeBot").mockImplementation(() => new Promise((r) => (answer = r)));
    render(<BotMaker onClose={() => {}} />);
    describeBot("a cat");
    fireEvent.click(screen.getByRole("button", { name: /Make it/ }));
    await screen.findByRole("status");
    fireEvent.keyDown(screen.getByRole("textbox", { name: "Describe your bot" }), { key: "Enter", metaKey: true });
    fireEvent.keyDown(screen.getByRole("textbox", { name: "Describe your bot" }), { key: "Enter", ctrlKey: true });
    expect(made).toHaveBeenCalledTimes(1);
    await act(async () => answer(EXAMPLE));
    expect(await screen.findByRole("button", { name: "Add bot" })).toBeTruthy();
  });

  it("adds the bot without making it the session bot when the box is cleared", async () => {
    vi.spyOn(api, "aiMakeBot").mockResolvedValue(EXAMPLE);
    render(<BotMaker onClose={() => {}} />);
    describeBot("a cat");
    fireEvent.click(screen.getByRole("button", { name: /Make it/ }));
    fireEvent.click(await screen.findByRole("checkbox", { name: "Use it as the session bot" }));
    fireEvent.click(screen.getByRole("button", { name: "Add bot" }));
    expect(useStore.getState().botPacks).toHaveLength(1);
    expect(useStore.getState().sessionBotLook.character).toBe("random");
  });

  it("says why both tries failed when the fix round fails too", async () => {
    vi.spyOn(api, "aiMakeBot").mockResolvedValueOnce(`{"format": "cat"}`).mockRejectedValueOnce({ kind: "provider", message: "rate limited" });
    render(<BotMaker onClose={() => {}} />);
    describeBot("a cat");
    fireEvent.click(screen.getByRole("button", { name: /Make it/ }));
    expect((await screen.findByRole("alert")).textContent).toBe(
      'The AI\'s bot couldn\'t be used: rate limited (the first try: Not a DataBrain bot (its "format" must be "databrain-bot").)',
    );
  });

  it("never gives the AI's bot the id of an entry kept for a later version", async () => {
    useStore.setState({ botPackLeftovers: [{ format: "databrain-bot", version: 2, id: "whiskers" }] });
    vi.spyOn(api, "aiMakeBot").mockResolvedValue(EXAMPLE);
    render(<BotMaker onClose={() => {}} />);
    describeBot("a cat");
    fireEvent.click(screen.getByRole("button", { name: /Make it/ }));
    fireEvent.click(await screen.findByRole("button", { name: "Add bot" }));
    expect(useStore.getState().botPacks.map((p) => p.id)).toEqual(["whiskers-2"]);
  });

  it("uses the first provider with its own model when the panel has none chosen", async () => {
    useAi.setState({ providerId: null, model: "claude-x" });
    const made = vi.spyOn(api, "aiMakeBot").mockResolvedValue(EXAMPLE);
    render(<BotMaker onClose={() => {}} />);
    describeBot("a cat");
    fireEvent.click(screen.getByRole("button", { name: /Make it/ }));
    await waitFor(() => expect(made).toHaveBeenCalled());
    expect(made.mock.calls[0][1]).toMatchObject({ provider_id: "p1", model: null });
  });

  const changeBot = (text: string) => fireEvent.change(screen.getByRole("textbox", { name: "What should change?" }), { target: { value: text } });
  const named = (name: string) => JSON.stringify({ ...JSON.parse(EXAMPLE), name });

  it("changes the bot as asked: each answer is a version, and a change is made to the version shown", async () => {
    const made = vi.spyOn(api, "aiMakeBot").mockResolvedValueOnce(EXAMPLE).mockResolvedValueOnce(named("Big ears")).mockResolvedValueOnce(named("Blue scarf"));
    render(<BotMaker onClose={() => {}} />);
    describeBot("an orange cat");
    fireEvent.click(screen.getByRole("button", { name: /Make it/ }));
    await screen.findByRole("button", { name: "Add bot" });
    // The box is cleared and now asks for a change, with change ideas.
    expect((screen.getByRole("textbox", { name: "What should change?" }) as HTMLTextAreaElement).value).toBe("");
    expect(screen.getByRole("button", { name: "Bigger eyes" })).toBeTruthy();
    expect(screen.getByRole("button", { name: /Change it/ })).toBeDisabled();
    const v1 = made.mock.calls.length;
    expect(v1).toBe(1);

    changeBot("bigger ears");
    fireEvent.click(screen.getByRole("button", { name: /Change it/ }));
    expect(await screen.findByRole("status")).toHaveTextContent("Changing your bot");
    await screen.findByRole("button", { name: /Version 2 · Big ears/ });
    const first = checkPackOf(EXAMPLE);
    expect(made.mock.calls[1][1]).toEqual({ provider_id: "p2", model: "claude-x", description: "bigger ears", base: JSON.stringify(first), earlier: ["an orange cat"], retry: null });
    const chat = screen.getByRole("list", { name: "Your chat with the AI" });
    expect(within(chat).getByText("an orange cat")).toBeTruthy();
    expect(within(chat).getByText("bigger ears")).toBeTruthy();
    expect(screen.getByRole("button", { name: /Version 2 · Big ears/ })).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByTestId("bot-preview").querySelector('.bot-figure[data-kind="custom:-ai-1"]')).toBeTruthy();

    // Back to version 1: the next change is made to it, with its own asks only.
    fireEvent.click(screen.getByRole("button", { name: /Version 1 · Whiskers/ }));
    expect(screen.getByRole("button", { name: /Version 1 · Whiskers/ })).toHaveAttribute("aria-pressed", "true");
    changeBot("a blue scarf");
    fireEvent.keyDown(screen.getByRole("textbox", { name: "What should change?" }), { key: "Enter", metaKey: true });
    await screen.findByRole("button", { name: /Version 3 · Blue scarf \(from version 1\)/ });
    expect(made.mock.calls[2][1]).toMatchObject({ description: "a blue scarf", base: JSON.stringify(first), earlier: ["an orange cat"] });

    // The version shown is the one added.
    fireEvent.click(screen.getByRole("button", { name: /Version 2 · Big ears/ }));
    fireEvent.click(screen.getByRole("button", { name: "Add bot" }));
    expect(useStore.getState().botPacks.map((p) => p.name)).toEqual(["Big ears"]);
  });

  it("asks a version's earlier asks along with a change of it", async () => {
    const made = vi.spyOn(api, "aiMakeBot").mockResolvedValueOnce(EXAMPLE).mockResolvedValueOnce(named("Big ears")).mockResolvedValueOnce(named("Scarf"));
    render(<BotMaker onClose={() => {}} />);
    describeBot("an orange cat");
    fireEvent.click(screen.getByRole("button", { name: /Make it/ }));
    await screen.findByRole("button", { name: "Add bot" });
    changeBot("bigger ears");
    fireEvent.click(screen.getByRole("button", { name: /Change it/ }));
    await screen.findByRole("button", { name: /Version 2/ });
    changeBot("a scarf");
    fireEvent.click(screen.getByRole("button", { name: /Change it/ }));
    await screen.findByRole("button", { name: /Version 3/ });
    expect(made.mock.calls[2][1]).toMatchObject({ description: "a scarf", earlier: ["an orange cat", "bigger ears"], base: JSON.stringify(checkPackOf(named("Big ears"))) });
  });

  it("tries the last ask again on the same version", async () => {
    const made = vi.spyOn(api, "aiMakeBot").mockResolvedValueOnce(EXAMPLE).mockResolvedValueOnce(named("Big ears")).mockResolvedValueOnce(named("Other ears"));
    render(<BotMaker onClose={() => {}} />);
    expect(screen.queryByRole("button", { name: /Try again/ })).toBeNull();
    describeBot("an orange cat");
    fireEvent.click(screen.getByRole("button", { name: /Make it/ }));
    await screen.findByRole("button", { name: "Add bot" });
    changeBot("bigger ears");
    fireEvent.click(screen.getByRole("button", { name: /Change it/ }));
    await screen.findByRole("button", { name: /Version 2/ });
    fireEvent.click(screen.getByRole("button", { name: /Try again/ }));
    await screen.findByRole("button", { name: /Version 3 · Other ears \(from version 1\)/ });
    expect(made.mock.calls[2][1]).toEqual(made.mock.calls[1][1]);
  });

  it("keeps the versions and the text when a change fails", async () => {
    vi.spyOn(api, "aiMakeBot").mockResolvedValueOnce(EXAMPLE).mockRejectedValueOnce({ kind: "provider", message: "rate limited" });
    render(<BotMaker onClose={() => {}} />);
    describeBot("an orange cat");
    fireEvent.click(screen.getByRole("button", { name: /Make it/ }));
    await screen.findByRole("button", { name: "Add bot" });
    changeBot("bigger ears");
    fireEvent.click(screen.getByRole("button", { name: /Change it/ }));
    expect((await screen.findByRole("alert")).textContent).toBe("The AI's bot couldn't be used: rate limited");
    expect((screen.getByRole("textbox", { name: "What should change?" }) as HTMLTextAreaElement).value).toBe("bigger ears");
    expect(screen.getByRole("button", { name: /Version 1 · Whiskers/ })).toHaveAttribute("aria-pressed", "true");
    expect(screen.queryByText("bigger ears", { selector: "li *" })).toBeNull();
    expect(screen.getByRole("button", { name: /Change it/ })).toBeEnabled();
  });

  it("asks before closing with a bot the AI drew that isn't added", async () => {
    vi.spyOn(api, "aiMakeBot").mockResolvedValue(EXAMPLE);
    const onClose = vi.fn();
    render(<BotMaker onClose={onClose} />);
    describeBot("an orange cat");
    fireEvent.click(screen.getByRole("button", { name: /Make it/ }));
    await screen.findByRole("button", { name: "Add bot" });
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(onClose).not.toHaveBeenCalled();
    expect(useStore.getState().confirm?.title).toBe("Close without saving?");
  });

  it("improves a bot the user has: Save changes replaces it, its id and the session bot kept", async () => {
    const pack = checkPackOf(EXAMPLE);
    useStore.setState({ botPacks: [pack, { ...pack, id: "other", name: "Other" }] });
    const made = vi.spyOn(api, "aiMakeBot").mockResolvedValue(named("Whiskers with a hat"));
    render(<BotPackList />);
    fireEvent.click(screen.getByRole("button", { name: "Improve Whiskers with AI" }));
    const dialog = screen.getByRole("dialog", { name: "Improve Whiskers with AI" });
    // The bot is there to change from the start; nothing to save yet, and no confirm to close.
    expect(within(dialog).getByRole("button", { name: /Your bot · Whiskers/ })).toHaveAttribute("aria-pressed", "true");
    expect(within(dialog).queryByRole("button", { name: "Save changes" })).toBeNull();
    expect(within(dialog).queryByRole("checkbox", { name: "Use it as the session bot" })).toBeNull();
    expect(within(dialog).getByRole("textbox", { name: "What should change?" })).toBeTruthy();
    changeBot("add a hat");
    fireEvent.click(within(dialog).getByRole("button", { name: /Change it/ }));
    await within(dialog).findByRole("button", { name: /Version 2 · Whiskers with a hat/ });
    expect(made.mock.calls[0][1]).toMatchObject({ description: "add a hat", base: JSON.stringify(pack), earlier: [] });
    fireEvent.click(within(dialog).getByRole("button", { name: "Save changes" }));
    expect(useStore.getState().botPacks.map((p) => [p.id, p.name])).toEqual([
      ["whiskers", "Whiskers with a hat"],
      ["other", "Other"],
    ]);
    expect(useStore.getState().sessionBotLook.character).toBe("random");
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("drops a change's late answer after Stop, and the next change is the next version", async () => {
    let late!: (s: string) => void;
    const made = vi
      .spyOn(api, "aiMakeBot")
      .mockResolvedValueOnce(EXAMPLE)
      .mockImplementationOnce(() => new Promise((r) => (late = r)))
      .mockResolvedValueOnce(named("Scarf"));
    vi.spyOn(api, "aiCancel").mockResolvedValue(true);
    render(<BotMaker onClose={() => {}} />);
    describeBot("an orange cat");
    fireEvent.click(screen.getByRole("button", { name: /Make it/ }));
    await screen.findByRole("button", { name: "Add bot" });
    changeBot("bigger ears");
    fireEvent.click(screen.getByRole("button", { name: /Change it/ }));
    await screen.findByRole("status");
    fireEvent.click(screen.getByRole("button", { name: "Stop" }));
    changeBot("a scarf");
    fireEvent.click(screen.getByRole("button", { name: /Change it/ }));
    await screen.findByRole("button", { name: /Version 2 · Scarf/ });
    await act(async () => late(named("Big ears")));
    expect(screen.queryByRole("button", { name: /Big ears/ })).toBeNull();
    expect(screen.getByRole("button", { name: /Version 2 · Scarf/ })).toHaveAttribute("aria-pressed", "true");
    expect(made).toHaveBeenCalledTimes(3);
  });

  it("asks before closing by Escape too, and says what is lost when improving a bot", async () => {
    const pack = checkPackOf(EXAMPLE);
    useStore.setState({ botPacks: [pack] });
    vi.spyOn(api, "aiMakeBot").mockResolvedValue(named("Hat"));
    const onClose = vi.fn();
    render(<BotMaker start={pack} onClose={onClose} />);
    // Nothing changed yet: closes at once.
    fireEvent.keyDown(window, { key: "Escape" });
    expect(onClose).toHaveBeenCalledTimes(1);
    changeBot("add a hat");
    fireEvent.click(screen.getByRole("button", { name: /Change it/ }));
    await screen.findByRole("button", { name: "Save changes" });
    fireEvent.keyDown(window, { key: "Escape" });
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(useStore.getState().confirm).toMatchObject({ title: "Close without saving?", reasons: ["The changes the AI made to Whiskers are lost."] });
  });

  it("keeps another bot's id off the bot being improved", async () => {
    const pack = checkPackOf(EXAMPLE);
    useStore.setState({ botPacks: [pack, { ...pack, id: "other", name: "Other" }] });
    vi.spyOn(api, "aiMakeBot").mockResolvedValue(JSON.stringify({ ...JSON.parse(EXAMPLE), id: "other", name: "Hat" }));
    render(<BotMaker start={pack} onClose={() => {}} />);
    changeBot("add a hat");
    fireEvent.click(screen.getByRole("button", { name: /Change it/ }));
    fireEvent.click(await screen.findByRole("button", { name: "Save changes" }));
    expect(useStore.getState().botPacks.map((p) => [p.id, p.name])).toEqual([
      ["whiskers", "Hat"],
      ["other", "Other"],
    ]);
  });

  it("fixes a refused change once, with the bot and the ask kept", async () => {
    const made = vi.spyOn(api, "aiMakeBot").mockResolvedValueOnce(`{"format": "cat"}`).mockResolvedValueOnce(named("Hat"));
    const pack = checkPackOf(EXAMPLE);
    render(<BotMaker start={pack} onClose={() => {}} />);
    changeBot("add a hat");
    fireEvent.click(screen.getByRole("button", { name: /Change it/ }));
    await screen.findByRole("button", { name: /Version 2 · Hat/ });
    expect(made.mock.calls[1][1]).toMatchObject({ description: "add a hat", base: JSON.stringify(pack), retry: { answer: `{"format": "cat"}` } });
  });

  it("says a bot too big for the AI to send back is changed in the editor, without asking", () => {
    const pack = checkPackOf(EXAMPLE);
    const big = { ...pack, css: `${pack.css}\n/* ${"x".repeat(50_000)} */` };
    const made = vi.spyOn(api, "aiMakeBot");
    render(<BotMaker start={big} onClose={() => {}} />);
    changeBot("add a hat");
    fireEvent.click(screen.getByRole("button", { name: /Change it/ }));
    expect(screen.getByRole("alert").textContent).toMatch(/^This bot is too big for the AI to change \(5\d KB, at most 45 KB\)/);
    expect(made).not.toHaveBeenCalled();
  });

  it("improving a bot with 20 bots already is allowed (it replaces one)", () => {
    const pack = checkPackOf(EXAMPLE);
    useStore.setState({ botPacks: Array.from({ length: 20 }, (_, i) => ({ ...pack, id: i ? `c${i}` : "whiskers" })) });
    render(<BotMaker start={pack} onClose={() => {}} />);
    changeBot("add a hat");
    expect(screen.getByRole("button", { name: /Change it/ })).toBeEnabled();
  });

  it("opens from Settings → Editor → Session bot", () => {
    render(<BotPackList />);
    fireEvent.click(screen.getByRole("button", { name: /Make one with AI/ }));
    const dialog = screen.getByRole("dialog", { name: "Make a bot with AI" });
    fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
    expect(screen.queryByRole("dialog")).toBeNull();
  });
});
