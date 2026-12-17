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

  it("replaces a bot imported again, or keeps both when asked", async () => {
    const pack = checkPack(EXAMPLE).pack;
    useStore.setState({ botPacks: [{ ...pack, name: "Old whiskers" }] });
    dialog.open.mockResolvedValue("/tmp/whiskers.json");
    file(EXAMPLE);
    render(<BotPackList />);
    fireEvent.click(screen.getByRole("button", { name: /Import a bot/ }));
    let add = await screen.findByRole("dialog", { name: "Add Whiskers" });
    expect(within(add).getByRole("checkbox", { name: /Replace the Old whiskers you have/ })).toBeChecked();
    fireEvent.click(within(add).getByRole("button", { name: "Replace bot" }));
    expect(useStore.getState().botPacks.map((p) => [p.id, p.name])).toEqual([["whiskers", "Whiskers"]]);

    fireEvent.click(screen.getByRole("button", { name: /Import a bot/ }));
    add = await screen.findByRole("dialog", { name: "Add Whiskers" });
    fireEvent.click(within(add).getByRole("checkbox", { name: /Replace the Whiskers you have/ }));
    fireEvent.click(within(add).getByRole("button", { name: "Add bot" }));
    expect(useStore.getState().botPacks.map((p) => p.id)).toEqual(["whiskers", "whiskers-2"]);
  });

  it("says there are too many bots before showing a new one, but still replaces one", async () => {
    const pack = checkPack(EXAMPLE).pack;
    useStore.setState({ botPacks: Array.from({ length: 20 }, (_, i) => ({ ...pack, id: `c${i}` })) });
    dialog.open.mockResolvedValue("/tmp/whiskers.json");
    file(EXAMPLE);
    const toast = vi.spyOn(useStore.getState(), "toast");
    render(<BotPackList />);
    fireEvent.click(screen.getByRole("button", { name: /Import a bot/ }));
    await waitFor(() => expect(toast).toHaveBeenCalledWith(expect.stringContaining("you have 20 bots already: delete one first."), "error"));
    expect(screen.queryByRole("dialog")).toBeNull();

    act(() => useStore.setState({ botPacks: [...useStore.getState().botPacks.slice(1), pack] }));
    fireEvent.click(screen.getByRole("button", { name: /Import a bot/ }));
    fireEvent.click(within(await screen.findByRole("dialog", { name: "Add Whiskers" })).getByRole("button", { name: "Replace bot" }));
    expect(useStore.getState().botPacks).toHaveLength(20);
  });

  it("shows a save that fails in the dialog, as an alert", async () => {
    dialog.open.mockResolvedValue("/tmp/whiskers.json");
    file(EXAMPLE);
    render(<BotPackList />);
    fireEvent.click(screen.getByRole("button", { name: /Import a bot/ }));
    const add = await screen.findByRole("dialog", { name: "Add Whiskers" });
    vi.spyOn(useStore.getState(), "saveBotPack").mockImplementation(() => {
      throw new Error("You have 20 bots already: delete one first.");
    });
    fireEvent.click(within(add).getByRole("button", { name: "Add bot" }));
    expect(within(add).getByRole("alert").textContent).toBe("You have 20 bots already: delete one first.");
  });

  it("never gives a new bot the id of an entry it can't show", async () => {
    useStore.setState({ botPackLeftovers: [{ format: "databrain-bot", version: 2, id: "whiskers" }] });
    dialog.open.mockResolvedValue("/tmp/whiskers.json");
    file(EXAMPLE);
    render(<BotPackList />);
    fireEvent.click(screen.getByRole("button", { name: /Import a bot/ }));
    fireEvent.click(within(await screen.findByRole("dialog", { name: "Add Whiskers" })).getByRole("button", { name: "Add bot" }));
    expect(useStore.getState().botPacks.map((p) => p.id)).toEqual(["whiskers-2"]);
    expect(api.setSetting).toHaveBeenCalledWith("session_bot_packs", [expect.objectContaining({ id: "whiskers-2" }), { format: "databrain-bot", version: 2, id: "whiskers" }]);
  });

  it("says when the file can't be read, and Cancel or Escape adds nothing", async () => {
    dialog.open.mockResolvedValue("/tmp/gone.json");
    vi.spyOn(api, "readSqlFile").mockRejectedValue({ kind: "io", message: "/tmp/gone.json: No such file" });
    const toast = vi.spyOn(useStore.getState(), "toast");
    render(<BotPackList />);
    fireEvent.click(screen.getByRole("button", { name: /Import a bot/ }));
    await waitFor(() => expect(toast).toHaveBeenCalledWith("That bot can't be added: /tmp/gone.json: No such file", "error"));

    file(EXAMPLE);
    fireEvent.click(screen.getByRole("button", { name: /Import a bot/ }));
    fireEvent.click(within(await screen.findByRole("dialog", { name: "Add Whiskers" })).getByRole("button", { name: "Cancel" }));
    fireEvent.click(screen.getByRole("button", { name: /Import a bot/ }));
    await screen.findByRole("dialog", { name: "Add Whiskers" });
    fireEvent.keyDown(window, { key: "Escape" });
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(useStore.getState().botPacks).toEqual([]);
  });

  it("shows a pack's name, author and description as text, never as markup", async () => {
    dialog.open.mockResolvedValue("/tmp/x.json");
    file(JSON.stringify({ ...JSON.parse(EXAMPLE), name: "<img src=x onerror=steal()>", author: "<b>Ann</b>", description: "<script>steal()</script>" }));
    render(<BotPackList />);
    fireEvent.click(screen.getByRole("button", { name: /Import a bot/ }));
    const add = await screen.findByRole("dialog", { name: /Add <img src=x onerror=steal\(\)>/ });
    expect(add.querySelector("img, b, script")).toBeNull();
    expect(add.textContent).toContain("by <b>Ann</b>");
    expect(add.textContent).toContain("<script>steal()</script>");
  });

  it("links to how to make a bot", () => {
    const open = vi.spyOn(api, "openLink").mockResolvedValue(undefined as never);
    render(<BotPackList />);
    fireEvent.click(screen.getByRole("button", { name: /How to make one/ }));
    expect(open).toHaveBeenCalledWith("https://github.com/toan1804/databrain/blob/main/docs/BOT_PACKS.md");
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

  it("writes nothing when the save dialog is closed, and says when the save fails", async () => {
    const pack = checkPack(EXAMPLE).pack;
    useStore.setState({ botPacks: [pack] });
    const saved = vi.spyOn(api, "saveTextFile").mockRejectedValue({ kind: "io", message: "read-only disk" });
    const toast = vi.spyOn(useStore.getState(), "toast");
    render(<BotPackList />);
    dialog.save.mockResolvedValue(null);
    fireEvent.click(screen.getByRole("button", { name: "Export Whiskers" }));
    await act(async () => {});
    expect(saved).not.toHaveBeenCalled();
    dialog.save.mockResolvedValue("/ro/whiskers.json");
    fireEvent.click(screen.getByRole("button", { name: "Export Whiskers" }));
    await waitFor(() => expect(toast).toHaveBeenCalledWith("read-only disk", "error"));
  });

  it("keeps a bot when the delete is cancelled, and deletes one that isn't the session bot without touching the choice", () => {
    const pack = checkPack(EXAMPLE).pack;
    useStore.setState({ botPacks: [pack], sessionBotLook: { ...useStore.getState().sessionBotLook, character: "nova" } });
    render(
      <>
        <BotPackList />
        <ConfirmDialog />
      </>,
    );
    fireEvent.click(screen.getByRole("button", { name: "Delete Whiskers" }));
    let ask = screen.getByRole("dialog", { name: "Delete Whiskers?" });
    expect(ask.textContent).not.toContain("Random takes its place");
    fireEvent.click(within(ask).getByRole("button", { name: "Cancel" }));
    expect(useStore.getState().botPacks).toHaveLength(1);
    fireEvent.click(screen.getByRole("button", { name: "Delete Whiskers" }));
    ask = screen.getByRole("dialog", { name: "Delete Whiskers?" });
    fireEvent.click(within(ask).getByRole("button", { name: "Delete" }));
    expect(useStore.getState().botPacks).toEqual([]);
    expect(useStore.getState().sessionBotLook.character).toBe("nova");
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
    fireEvent.click(within(moves).getByRole("button", { name: "Falling" }));
    expect(stage.dataset.move).toBe("fall");
    fireEvent.click(within(moves).getByRole("button", { name: "Still" }));
    expect(stage.dataset.move).toBeUndefined();
    expect(fig().dataset.move).toBeUndefined();
  });

  it("plays each act with its props, again on each click, keeping the move", () => {
    const pack = checkPack(EXAMPLE).pack;
    render(<BotPreview kind="custom:whiskers" pack={pack} />);
    const stage = screen.getByTestId("bot-preview");
    const fig = () => stage.querySelector(".bot-figure") as HTMLElement;
    const acts = screen.getByRole("group", { name: "Acts" });
    fireEvent.click(within(screen.getByRole("group", { name: "Way home" })).getByRole("button", { name: "Run" }));
    fireEvent.click(within(acts).getByRole("button", { name: "Fishing" }));
    expect(fig().dataset.act).toBe("fish");
    expect(fig().querySelector(".bot-fish")).toBeTruthy();
    expect(fig().dataset.move).toBe("run");
    const first = fig();
    fireEvent.click(within(acts).getByRole("button", { name: "Fishing" }));
    expect(fig()).not.toBe(first); // a new figure: it plays from the start
    fireEvent.click(within(acts).getByRole("button", { name: "Big result" }));
    expect(fig().querySelector(".bot-lift")).toHaveTextContent("12,345 rows");
    fireEvent.click(within(acts).getByRole("button", { name: "None" }));
    expect(fig().dataset.act).toBeUndefined();
  });

  it("fishes a fish that was in the water all along: it swims up, bites, and comes up on the line", () => {
    render(<BotPreview kind="brainy" />);
    fireEvent.click(within(screen.getByRole("group", { name: "Acts" })).getByRole("button", { name: "Fishing" }));
    const fish = screen.getByTestId("bot-preview").querySelector(".bot-fish")!;
    expect(fish.querySelector(".bot-fish-swim")).toBeTruthy();
    // The caught fish hangs from the line's end, which the yank lifts (not a fish thrown in the air).
    expect(fish.querySelector(".bot-fish-rod .bot-fish-reel .bot-catch")).toBeTruthy();
    expect(fish.querySelector(".bot-fish-rod .bot-fish-reel .bot-bobber")).toBeTruthy();

    // The timing (index.css, on the act's 6.4 s): the frames each animation has, by percent.
    // Line ends as \n (a Windows checkout has \r\n).
    const css = readFileSync(`${process.cwd()}/src/index.css`, "utf8").replace(/\r\n/g, "\n");
    const frames = (name: string) => {
      const body = css.slice(css.indexOf(`@keyframes ${name} {`)).split(/\n}\n/)[0];
      const out = new Map<number, string>();
      for (const [, at, rule] of body.matchAll(/((?:\d+%,?\s*)+)\{([^}]*)\}/g)) for (const p of at.match(/\d+/g)!) out.set(+p, rule);
      return out;
    };
    // The line's end stays on the bobber while it dunks and is reeled up: 14 + 56 * the line's scale
    // (from its top, 56 px long) = 70 + the reel + the bite (the bobber's centre), at each frame from the bite on.
    const num = (rule: string) => parseFloat(rule.match(/\(([-\d.]+)/)![1]);
    const at = (f: Map<number, string>, p: number) => {
      const keys = [...f.keys()].sort((a, b) => a - b);
      const hi = keys.find((k) => k >= p)!;
      const lo = keys.filter((k) => k <= p).at(-1)!;
      return hi === lo ? num(f.get(lo)!) : num(f.get(lo)!) + ((num(f.get(hi)!) - num(f.get(lo)!)) * (p - lo)) / (hi - lo);
    };
    const line = frames("bot-line-tug");
    const bite = frames("bot-bob-bite");
    const lifted = frames("bot-fish-reel");
    const shared = [...new Set([70, ...line.keys(), ...bite.keys(), ...lifted.keys()])].filter((p) => p >= 70);
    for (const p of shared) expect(14 + 56 * at(line, p), `at ${p}%`).toBeCloseTo(70 + at(lifted, p) + at(bite, p), 0);
    // Before it: the line is still, the bobber only nibbles (at most 3 px down, inside its 4.5 px radius).
    for (let p = 0; p <= 69; p++) {
      expect(at(line, p)).toBe(1);
      expect(at(lifted, p)).toBe(0);
      expect(at(bite, p)).toBeLessThanOrEqual(3);
    }

    const swim = frames("bot-fish-swim");
    const caught = frames("bot-catch");
    const reel = frames("bot-fish-reel");
    // Seen under the water from 10% (0.6 s), long before the pull, and gone once it bit.
    expect(swim.get(10)).toContain("opacity: 1");
    expect(swim.get(70)).toContain("opacity: 1");
    expect(swim.get(72)).toContain("opacity: 0");
    // On the line from the bite (70%), and not before; the line comes up after (73%) and the fish stays on it.
    expect(caught.get(70)).toContain("opacity: 0");
    expect(caught.get(73)).toContain("opacity: 1");
    expect(caught.get(100)).toContain("opacity: 1");
    expect(reel.get(73)).toContain("translateY(0)");
    expect(reel.get(100)).toContain("translateY(-30px)");
  });

  it("previews the tricks of the other ways home and after a drag, with what they draw", () => {
    const pack = checkPack(EXAMPLE).pack;
    render(<BotPreview kind="custom:whiskers" pack={pack} />);
    const stage = screen.getByTestId("bot-preview");
    const fig = () => stage.querySelector(".bot-figure") as HTMLElement;
    const tricks = screen.getByRole("group", { name: "Tricks" });
    fireEvent.click(within(tricks).getByRole("button", { name: "Skating" }));
    expect(stage.dataset.move).toBe("skate");
    expect(stage.dataset.way).toBe("skate");
    expect(fig().dataset.move).toBe("skate");
    expect(fig().querySelector(".bot-board")).toBeTruthy();
    fireEvent.click(within(tricks).getByRole("button", { name: "Splat" }));
    expect(stage.dataset.wall).toBe("right");
    expect(stage.dataset.way).toBeUndefined();
    expect(fig().querySelector(".bot-board")).toBeNull();
    fireEvent.click(within(tricks).getByRole("button", { name: "Hanging" }));
    expect(fig().dataset.move).toBe("hang");
    expect(fig().querySelector(".bot-hands")).toBeTruthy();
    fireEvent.click(within(screen.getByRole("group", { name: "Way home" })).getByRole("button", { name: "Still" }));
    expect(stage.dataset.move).toBeUndefined();
    expect(fig().querySelector(".bot-hands")).toBeNull();
  });

  it("plays a click once, keeping the move on the new figure", () => {
    const pack = checkPack(EXAMPLE).pack;
    render(<BotPreview kind="custom:whiskers" pack={pack} />);
    const stage = screen.getByTestId("bot-preview");
    const fig = () => stage.querySelector(".bot-figure") as HTMLElement;
    fireEvent.click(within(screen.getByRole("group", { name: "Way home" })).getByRole("button", { name: "Run" }));
    fireEvent.click(within(screen.getByRole("group", { name: "Mood" })).getByRole("button", { name: "Click" }));
    expect(fig().className).toContain("is-hop");
    expect(fig().dataset.move).toBe("run");
    // jsdom has no AnimationEvent, so React listens for the prefixed name there: the end of the hop, with its name.
    for (const type of ["animationend", "webkitAnimationEnd"]) {
      const end = Object.assign(new Event(type, { bubbles: true }), { animationName: "bot-hop" });
      act(() => void fig().querySelector(".bot-hopper")?.dispatchEvent(end));
    }
    expect(fig().className).not.toContain("is-hop");
    expect(fig().dataset.move).toBe("run");
  });

  it("turns a rolling bot and hops a hopping one, and stops when the move changes", () => {
    vi.useFakeTimers();
    try {
      const pack = checkPack({ ...JSON.parse(EXAMPLE), moves: { down: "chute", floor: "roll" } }).pack;
      const { unmount } = render(<BotPreview kind="custom:whiskers" pack={pack} />);
      const stage = screen.getByTestId("bot-preview");
      fireEvent.click(within(screen.getByRole("group", { name: "Way home" })).getByRole("button", { name: "Roll" }));
      act(() => vi.advanceTimersByTime(300));
      expect(stage.style.getPropertyValue("--bot-spin")).toBe("90deg");
      fireEvent.click(within(screen.getByRole("group", { name: "Way home" })).getByRole("button", { name: "Still" }));
      expect(stage.style.getPropertyValue("--bot-spin")).toBe("");
      unmount();
      const hopper = checkPack({ ...JSON.parse(EXAMPLE), moves: { down: "chute", floor: "hop" } }).pack;
      render(<BotPreview kind="custom:whiskers" pack={hopper} />);
      fireEvent.click(within(screen.getByRole("group", { name: "Way home" })).getByRole("button", { name: "Hop" }));
      act(() => vi.advanceTimersByTime(300));
      expect(parseFloat(screen.getByTestId("bot-preview").style.getPropertyValue("--bot-preview-y"))).toBeLessThan(0);
    } finally {
      vi.useRealTimers();
    }
  });

  it("doesn't move the stage with reduced motion", () => {
    vi.useFakeTimers();
    vi.spyOn(window, "matchMedia").mockImplementation((q: string) => ({ matches: q.includes("reduce"), media: q, addEventListener() {}, removeEventListener() {} }) as unknown as MediaQueryList);
    try {
      const pack = checkPack({ ...JSON.parse(EXAMPLE), moves: { down: "chute", floor: "roll" } }).pack;
      render(<BotPreview kind="custom:whiskers" pack={pack} />);
      fireEvent.click(within(screen.getByRole("group", { name: "Way home" })).getByRole("button", { name: "Roll" }));
      act(() => vi.advanceTimersByTime(300));
      expect(screen.getByTestId("bot-preview").style.getPropertyValue("--bot-spin")).toBe("");
    } finally {
      vi.useRealTimers();
    }
  });
});
