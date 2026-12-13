import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { readFileSync } from "node:fs";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const dialog = vi.hoisted(() => ({ open: vi.fn(), save: vi.fn() }));
vi.mock("@tauri-apps/plugin-dialog", () => dialog);

const { api } = await import("../lib/api");
const { useStore } = await import("../store");
const { checkPack, packFile } = await import("../lib/botPack");
const { BotPackList, BotPreview } = await import("./BotPacks");
const { ConfirmDialog } = await import("./ui");

const EXAMPLE = readFileSync(`${process.cwd()}/../docs/examples/whiskers.databrain-bot.json`, "utf8");
const initial = useStore.getState();

beforeEach(() => {
  (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
  vi.spyOn(api, "setSetting").mockResolvedValue(undefined as never);
});

afterEach(() => {
  delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
  useStore.setState(initial, true);
  vi.restoreAllMocks();
  dialog.open.mockReset();
  dialog.save.mockReset();
});

const file = (text: string) => vi.spyOn(api, "readSqlFile").mockResolvedValue({ path: "/tmp/bot.json", text, mtime_ms: 0 });

describe("BotPackList", () => {
  it("imports a bot: reads the file, shows it, and adds it as the session bot", async () => {
    dialog.open.mockResolvedValue("/tmp/whiskers.json");
    const read = file(EXAMPLE);
    render(<BotPackList />);
    fireEvent.click(screen.getByRole("button", { name: /Import a bot/ }));
    const add = await screen.findByRole("dialog", { name: "Add Whiskers" });
    expect(read).toHaveBeenCalledWith("/tmp/whiskers.json");
    expect(add.textContent).toContain("by DataBrain");
    expect(within(add).queryByRole("note")).toBeNull(); // nothing taken out of the example
    expect(add.querySelector('.bot-figure[data-kind="custom:whiskers"] .bot-custom svg .tail')).toBeTruthy();
    fireEvent.click(within(add).getByRole("button", { name: "Add bot" }));
    expect(useStore.getState().botPacks.map((p) => p.id)).toEqual(["whiskers"]);
    expect(useStore.getState().sessionBotLook.character).toBe("custom:whiskers");
    expect(api.setSetting).toHaveBeenCalledWith("session_bot_packs", [expect.objectContaining({ id: "whiskers" })]);
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(screen.getByRole("list", { name: "Your bots" }).textContent).toContain("Whiskers");
  });

  it("says what it took out of a bot before adding it, and can add it without using it", async () => {
    dialog.open.mockResolvedValue("/tmp/evil.json");
    file(JSON.stringify({ ...JSON.parse(EXAMPLE), svg: `<svg><script>steal()</script><circle r="9" onclick="steal()"/></svg>`, css: `@import url(x.css); .a { position: fixed }` }));
    render(<BotPackList />);
    fireEvent.click(screen.getByRole("button", { name: /Import a bot/ }));
    const add = await screen.findByRole("dialog", { name: "Add Whiskers" });
    const note = within(add).getByRole("note");
    expect(note.textContent).toContain("DataBrain took these 4 out of the bot");
    expect(note.textContent).toMatch(/script.*onclick.*@import.*position/s);
    expect(add.innerHTML).not.toMatch(/steal\(\)/);
    fireEvent.click(within(add).getByRole("checkbox", { name: "Use it as the session bot" }));
    fireEvent.click(within(add).getByRole("button", { name: "Add bot" }));
    expect(useStore.getState().botPacks).toHaveLength(1);
    expect(useStore.getState().sessionBotLook.character).toBe("random");
  });

  it("refuses a file that isn't a bot, saying why", async () => {
    dialog.open.mockResolvedValue("/tmp/notes.json");
    file(`{"hello": 1}`);
    const toast = vi.spyOn(useStore.getState(), "toast");
    render(<BotPackList />);
    fireEvent.click(screen.getByRole("button", { name: /Import a bot/ }));
    await waitFor(() => expect(toast).toHaveBeenCalledWith(expect.stringContaining('Not a DataBrain bot (its "format" must be "databrain-bot")'), "error"));
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("does nothing when the file picker is closed", async () => {
    dialog.open.mockResolvedValue(null);
    const read = file(EXAMPLE);
    render(<BotPackList />);
    fireEvent.click(screen.getByRole("button", { name: /Import a bot/ }));
    await act(async () => {});
    expect(read).not.toHaveBeenCalled();
  });

  it("keeps both when the same bot is imported twice, and says when there are too many", async () => {
    const pack = checkPack(EXAMPLE).pack;
    useStore.setState({ botPacks: [pack] });
    dialog.open.mockResolvedValue("/tmp/whiskers.json");
    file(EXAMPLE);
    render(<BotPackList />);
    fireEvent.click(screen.getByRole("button", { name: /Import a bot/ }));
    fireEvent.click(within(await screen.findByRole("dialog", { name: "Add Whiskers" })).getByRole("button", { name: "Add bot" }));
    expect(useStore.getState().botPacks.map((p) => p.id)).toEqual(["whiskers", "whiskers-2"]);

    act(() => useStore.setState({ botPacks: Array.from({ length: 20 }, (_, i) => ({ ...pack, id: `c${i}` })) }));
    fireEvent.click(screen.getByRole("button", { name: /Import a bot/ }));
    const add = await screen.findByRole("dialog", { name: "Add Whiskers" });
    fireEvent.click(within(add).getByRole("button", { name: "Add bot" }));
    expect(add.textContent).toContain("You have 20 bots already: delete one first.");
    expect(useStore.getState().botPacks).toHaveLength(20);
  });

  it("exports a bot to the file chosen, as the same JSON", async () => {
    const pack = checkPack(EXAMPLE).pack;
    useStore.setState({ botPacks: [pack] });
    dialog.save.mockResolvedValue("/tmp/out/whiskers.databrain-bot.json");
    const saved = vi.spyOn(api, "saveTextFile").mockResolvedValue(undefined as never);
    render(<BotPackList />);
    fireEvent.click(screen.getByRole("button", { name: "Export Whiskers" }));
    await waitFor(() => expect(saved).toHaveBeenCalledWith("/tmp/out/whiskers.databrain-bot.json", packFile(pack)));
    expect(dialog.save).toHaveBeenCalledWith(expect.objectContaining({ defaultPath: "whiskers.databrain-bot.json" }));
    expect(checkPack(saved.mock.calls[0][1]).pack).toEqual(pack);
  });

  it("deletes a bot after asking, and the session bot goes back to Random", () => {
    const pack = checkPack(EXAMPLE).pack;
    useStore.setState({ botPacks: [pack], sessionBotLook: { ...useStore.getState().sessionBotLook, character: "custom:whiskers" } });
    render(
      <>
        <BotPackList />
        <ConfirmDialog />
      </>,
    );
    fireEvent.click(screen.getByRole("button", { name: "Delete Whiskers" }));
    const ask = screen.getByRole("dialog", { name: "Delete Whiskers?" });
    expect(ask.textContent).toContain("Random takes its place");
    expect(useStore.getState().botPacks).toHaveLength(1); // not before the answer
    fireEvent.click(within(ask).getByRole("button", { name: "Delete" }));
    expect(useStore.getState().botPacks).toEqual([]);
    expect(useStore.getState().sessionBotLook.character).toBe("random");
  });
});

describe("BotPreview", () => {
  it("shows every mood and plays every move of the way home in place", () => {
    const pack = checkPack({ ...JSON.parse(EXAMPLE), moves: { down: "jet", floor: "roll" } }).pack;
    render(<BotPreview kind="custom:whiskers" pack={pack} />);
    const stage = screen.getByTestId("bot-preview");
    const fig = () => stage.querySelector(".bot-figure") as HTMLElement;
    const moods = screen.getByRole("group", { name: "Mood" });
    for (const [label, mood] of [
      ["Thinking", "is-think"],
      ["Run failed", "is-alert"],
      ["Happy", "is-happy"],
      ["Sleepy", "is-sleep"],
      ["Carried", "is-drag"],
    ]) {
      fireEvent.click(within(moods).getByRole("button", { name: label }));
      expect(fig().className).toContain(mood);
    }
    const moves = screen.getByRole("group", { name: "Way home" });
    // The pack's own moves: jets down, a roll along the floor.
    expect(within(moves).queryByRole("button", { name: "Parachute" })).toBeNull();
    for (const [label, move] of [
      ["Jets down", "jet"],
      ["Lighting the jets", "ignite"],
      ["Flying", "fly"],
      ["Landing", "land"],
      ["Roll", "roll"],
    ]) {
      fireEvent.click(within(moves).getByRole("button", { name: label }));
      expect(stage.dataset.move).toBe(move);
      expect(fig().dataset.move).toBe(move);
    }
    fireEvent.click(within(moves).getByRole("button", { name: "Still" }));
    expect(stage.dataset.move).toBeUndefined();
    expect(fig().dataset.move).toBeUndefined();
    fireEvent.click(within(moods).getByRole("button", { name: "Click" }));
    expect(fig().className).toContain("is-hop");
  });
});
