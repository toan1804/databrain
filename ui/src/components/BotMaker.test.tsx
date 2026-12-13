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
    expect(screen.getByText(/Claude \(the AI panel's provider\) draws it\. Only your description is sent\./)).toBeTruthy();
    const make = screen.getByRole("button", { name: /Make it/ });
    expect(make).toBeDisabled();
    describeBot("an orange cat");
    fireEvent.click(make);
    expect(await screen.findByRole("status")).toHaveTextContent("Drawing your bot");
    await screen.findByRole("button", { name: "Add bot" });
    expect(made).toHaveBeenCalledTimes(1);
    expect(made.mock.calls[0][1]).toEqual({ provider_id: "p2", model: "claude-x", description: "an orange cat", retry: null });
    expect(screen.getByTestId("bot-preview").querySelector('.bot-figure[data-kind="custom:whiskers"] .tail')).toBeTruthy();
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

  it("opens from Settings → Editor → Session bot", () => {
    render(<BotPackList />);
    fireEvent.click(screen.getByRole("button", { name: /Make one with AI/ }));
    const dialog = screen.getByRole("dialog", { name: "Make a bot with AI" });
    fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
    expect(screen.queryByRole("dialog")).toBeNull();
  });
});
