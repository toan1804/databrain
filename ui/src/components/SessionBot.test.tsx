import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { SessionBrief } from "../lib/bindings/SessionBrief";

const { api } = await import("../lib/api");
const { useStore } = await import("../store");
const { useAi } = await import("../aiStore");
const { SessionBot, SLEEP_AFTER_MS } = await import("./SessionBot");
const { BOT_KINDS, DEFAULT_BOT_LOOK } = await import("../lib/botMotion");
const { checkPack } = await import("../lib/botPack");
const { BotFigure } = await import("./BotCharacter");

const PACK = checkPack({
  format: "databrain-bot",
  version: 1,
  id: "cat",
  name: "Whiskers",
  svg: `<svg viewBox="0 0 100 100"><circle class="head" cx="50" cy="50" r="30" onclick="steal()"/><script>steal()</script><g class="eyes-open"><circle cx="40" cy="48" r="4"/></g></svg>`,
  css: `.head { fill: #fb923c; animation: purr 1s infinite } @keyframes purr { to { scale: 1.05 } } .x { position: fixed }`,
  moves: { down: "jet", floor: "hop" },
  jetTop: 70,
}).pack;

const BRIEF: SessionBrief = {
  connection_name: "Sample shop",
  kind: "sqlite",
  editor: [{ name: "main.orders", known: true, kind: "table", comment: null, row_estimate: 3000, notes: 1, written: false, last_used: null }],
  recent: [{ name: "main.customers", known: true, kind: "table", comment: "People who ordered", row_estimate: null, notes: 0, written: false, last_used: Date.now() }],
  most_used: [{ table: "main.orders", queries: 4, days: 2, last_seen: 0 }],
  last_failure: null,
  indexed: true,
};

const initial = useStore.getState();

beforeEach(() => {
  useStore.setState({
    backendAvailable: true,
    sessionBot: true,
    tabs: [{ id: "t1", title: "Query", sql: "select * from orders", connection_id: "c1" }],
    activeTabId: "t1",
  });
});

afterEach(() => {
  useStore.setState(initial, true);
  vi.restoreAllMocks();
  vi.useRealTimers();
});

const figure = () => screen.getByRole("button", { name: "Session bot" }).querySelector(".bot-figure") as HTMLElement;
const dock = () => screen.getByTestId("bot-dock");
const reduceMotion = (on: boolean) =>
  vi.spyOn(window, "matchMedia").mockImplementation(
    (q: string) => ({ matches: on && q.includes("reduce"), media: q, addEventListener() {}, removeEventListener() {} }) as unknown as MediaQueryList,
  );

describe("SessionBot", () => {
  it("opens with a burst and shows the brief of the tab in front", async () => {
    const read = vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    render(<SessionBot />);
    const bot = screen.getByRole("button", { name: "Session bot" });
    fireEvent.click(bot);
    expect(screen.getByTestId("bot-burst")).toBeTruthy();
    expect(bot.querySelector(".bot-figure")!.className).toContain("is-hop");
    const card = await screen.findByRole("dialog", { name: "Session bot" });
    await waitFor(() => expect(card.textContent).toContain("This editor reads orders."));
    expect(read).toHaveBeenCalledWith("c1", "select * from orders");
    expect(card.textContent).toContain("~3,000 rows · 1 note");
    expect(card.textContent).toContain("customers");
    expect(card.textContent).toContain("People who ordered");
    expect(card.textContent).toContain("4 queries");
    fireEvent.keyDown(window, { key: "Escape" });
    expect(screen.queryByRole("dialog", { name: "Session bot" })).toBeNull();
  });

  it("hands a question to the assistant on the tab's connection", async () => {
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    const send = vi.spyOn(useAi.getState(), "send").mockResolvedValue();
    render(<SessionBot />);
    fireEvent.click(screen.getByRole("button", { name: "Session bot" }));
    fireEvent.click(await screen.findByRole("button", { name: /Explain the tables in this editor/ }));
    expect(send).toHaveBeenCalledTimes(1);
    const input = send.mock.calls[0][0];
    expect(input).toMatchObject({ targetKey: "t1", connectionId: "c1" });
    expect(input.message).toContain("main.orders");
    expect(input.context).toBeUndefined();
    expect(screen.queryByRole("dialog", { name: "Session bot" })).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "Session bot" }));
    fireEvent.click(await screen.findByRole("button", { name: /Summarize what I worked on/ }));
    // Not about the editor: its text doesn't go along.
    expect(send.mock.calls[1][0].context).toEqual({ editor_sql: null, selection: null, last_error: null, result_id: null });
  });

  it("marks a failed last run and says why it can't read", async () => {
    vi.spyOn(api, "sessionBrief").mockResolvedValueOnce({ ...BRIEF, last_failure: { sql: "select x", error: "no such column: x", at: Date.now() } });
    render(<SessionBot />);
    fireEvent.click(screen.getByRole("button", { name: "Session bot" }));
    const card = await screen.findByRole("dialog", { name: "Session bot" });
    await waitFor(() => expect(card.textContent).toContain("no such column: x"));
    expect(screen.getByRole("button", { name: /Why did my last run fail/ })).toBeTruthy();

    vi.spyOn(api, "sessionBrief").mockRejectedValue({ kind: "not_found", message: "connection not found" });
    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    await waitFor(() => expect(card.textContent).toContain("connection not found"));
  });

  it("is not shown when turned off, outside the app, or without a connection", () => {
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    const { rerender } = render(<SessionBot />);
    expect(screen.getByRole("button", { name: "Session bot" })).toBeTruthy();
    act(() => useStore.setState({ sessionBot: false }));
    rerender(<SessionBot />);
    expect(screen.queryByRole("button", { name: "Session bot" })).toBeNull();
    act(() => useStore.setState({ sessionBot: true, backendAvailable: false }));
    expect(screen.queryByRole("button", { name: "Session bot" })).toBeNull();
    act(() => useStore.setState({ backendAvailable: true, tabs: [{ id: "t1", title: "Query", sql: "", connection_id: null }] }));
    expect(screen.queryByRole("button", { name: "Session bot" })).toBeNull();
  });

  it("is off by default, and Settings → Editor turns it on and saves the choice", async () => {
    useStore.setState(initial, true);
    expect(useStore.getState().sessionBot).toBe(false);
    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
    const saved = vi.spyOn(api, "setSetting").mockResolvedValue(undefined as never);
    const { EditorSettings } = await import("./EditorSettings");
    try {
      render(<EditorSettings />);
      const box = screen.getByRole("checkbox", { name: "Show the session bot" }) as HTMLInputElement;
      expect(box.checked).toBe(false);
      fireEvent.click(box);
      expect(useStore.getState().sessionBot).toBe(true);
      expect(saved.mock.calls.filter(([k]) => k === "session_bot")).toEqual([["session_bot", true]]);
    } finally {
      delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
    }
  });

  it("Hide the bot turns the setting off", async () => {
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    const toast = vi.spyOn(useStore.getState(), "toast");
    render(<SessionBot />);
    fireEvent.click(screen.getByRole("button", { name: "Session bot" }));
    fireEvent.click(await screen.findByRole("button", { name: "Hide the bot" }));
    expect(useStore.getState().sessionBot).toBe(false);
    expect(toast).toHaveBeenCalledWith(expect.stringContaining("Settings → Editor"), "info");
    expect(screen.queryByRole("button", { name: "Session bot" })).toBeNull();
  });

  it("draws the character from Settings, and a random one when asked", () => {
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    useStore.setState({ sessionBotLook: { ...DEFAULT_BOT_LOOK, character: "dibi" } });
    const { rerender } = render(<SessionBot />);
    expect(figure().dataset.kind).toBe("dibi");
    act(() => useStore.setState({ sessionBotLook: { ...DEFAULT_BOT_LOOK, character: "random" } }));
    rerender(<SessionBot />);
    const first = figure().dataset.kind;
    expect(BOT_KINDS).toContain(first);
    // Random stays the same character while the app runs.
    rerender(<SessionBot />);
    expect(figure().dataset.kind).toBe(first);
  });

  it("plays the click effect from Settings, or none", () => {
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    useStore.setState({ sessionBotLook: { ...DEFAULT_BOT_LOOK, effect: "confetti" } });
    render(<SessionBot />);
    const bot = screen.getByRole("button", { name: "Session bot" });
    fireEvent.click(bot);
    expect(screen.getByTestId("bot-burst").dataset.effect).toBe("confetti");
    expect(screen.getByTestId("bot-burst").querySelectorAll(".bot-fx-confetti").length).toBeGreaterThan(10);
    fireEvent.click(bot);
    act(() => useStore.setState({ sessionBotLook: { ...DEFAULT_BOT_LOOK, effect: "none" } }));
    fireEvent.click(bot);
    expect(screen.queryByTestId("bot-burst")).toBeNull();
  });

  it("looks busy while the tab runs, cheers when it worked, and reads the brief again", async () => {
    const read = vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    render(<SessionBot />);
    await waitFor(() => expect(read).toHaveBeenCalledTimes(1));
    expect(figure().className).toContain("is-idle");
    act(() => useStore.setState({ runs: { t1: { jobId: "j", running: true, startedAt: Date.now(), statements: [], activeIndex: null } } }));
    expect(figure().className).toContain("is-think");
    act(() => useStore.setState({ runs: { t1: { jobId: "j", running: false, startedAt: Date.now(), finishedStatus: "success", statements: [], activeIndex: null } } }));
    expect(figure().className).toContain("is-happy");
    await waitFor(() => expect(read).toHaveBeenCalledTimes(2));
  });

  it("looks worried after a failed run and says so once in a bubble", async () => {
    const failure = { sql: "select x", error: "no such column: x", at: Date.now() };
    vi.spyOn(api, "sessionBrief").mockResolvedValue({ ...BRIEF, last_failure: failure });
    const first = render(<SessionBot />);
    expect(await screen.findByRole("status")).toHaveTextContent("Your last run failed");
    expect(figure().className).toContain("is-alert");
    first.unmount();
    // The same failure: no second bubble.
    render(<SessionBot />);
    await waitFor(() => expect(figure().className).toContain("is-alert"));
    expect(screen.queryByRole("status")).toBeNull();
  });

  it("keeps quiet about a failure when tips are off", async () => {
    vi.spyOn(api, "sessionBrief").mockResolvedValue({ ...BRIEF, last_failure: { sql: "select y", error: "boom", at: Date.now() + 1 } });
    useStore.setState({ sessionBotLook: { ...DEFAULT_BOT_LOOK, tips: false } });
    render(<SessionBot />);
    await waitFor(() => expect(figure().className).toContain("is-alert"));
    expect(screen.queryByRole("status")).toBeNull();
  });

  it("dozes off when left alone and wakes up on a key", () => {
    vi.useFakeTimers();
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    render(<SessionBot />);
    act(() => vi.advanceTimersByTime(SLEEP_AFTER_MS - 10_000));
    expect(figure().className).not.toContain("is-sleep");
    act(() => vi.advanceTimersByTime(15_000));
    expect(figure().className).toContain("is-sleep");
    act(() => void fireEvent.keyDown(window, { key: "a" }));
    expect(figure().className).toContain("is-happy");
    act(() => vi.advanceTimersByTime(1000));
    expect(figure().className).toContain("is-idle");
  });

  const playFrames = () => {
    const frames: FrameRequestCallback[] = [];
    vi.spyOn(window, "requestAnimationFrame").mockImplementation((cb) => frames.push(cb));
    vi.spyOn(performance, "now").mockReturnValue(0);
    return (t: number) => act(() => frames.splice(0).forEach((cb) => cb(t)));
  };

  it("can be dragged away, is not clicked by the drag, and parachutes straight into its corner", () => {
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    useStore.setState({ sessionBotLook: { ...DEFAULT_BOT_LOOK, character: "brainy" } });
    const tick = playFrames();
    render(<SessionBot />);
    const bot = screen.getByRole("button", { name: "Session bot" });

    fireEvent.pointerDown(bot, { button: 0, clientX: 500, clientY: 500 });
    fireEvent.pointerMove(window, { clientX: 498, clientY: 499 });
    expect(dock().style.transform).toBe(""); // a few pixels: still a click
    fireEvent.pointerMove(window, { clientX: 200, clientY: 200 });
    expect(dock().style.transform).toBe("translate(-300px, -300px)");
    expect(figure().className).toContain("is-drag");
    fireEvent.pointerUp(window);
    fireEvent.click(bot);
    expect(screen.queryByRole("dialog", { name: "Session bot" })).toBeNull();
    expect(screen.queryByTestId("bot-burst")).toBeNull();

    tick(100);
    expect(dock().dataset.move).toBe("chute");
    const [, x, y] = /translate\((-?[\d.]+)px, (-?[\d.]+)px\)/.exec(dock().style.transform)!.map(Number);
    expect(x).toBeGreaterThan(-300); // gliding toward the corner, not just down
    expect(y).toBeGreaterThan(-300);
    tick(3250); // 424 px of glide: the longest chute, 3.2 s
    expect(dock().dataset.move).toBe("land");
    expect(dock().style.transform).toBe(""); // landed in the corner: no run
    tick(10_000);
    expect(dock().dataset.move).toBeUndefined();
    expect(dock().style.transform).toBe("");
    expect(figure().className).toContain("is-happy");
  });

  it("lights the jets under it with sparks and flies home from far along the floor", () => {
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    const tick = playFrames();
    render(<SessionBot />);
    const bot = screen.getByRole("button", { name: "Session bot" });
    fireEvent.pointerDown(bot, { button: 0, clientX: 900, clientY: 500 });
    fireEvent.pointerMove(window, { clientX: 300, clientY: 490 });
    fireEvent.pointerUp(window);

    tick(100);
    expect(dock().dataset.move).toBe("ignite");
    expect(dock().dataset.dir).toBe("right");
    expect(figure().querySelectorAll(".bot-jets .bot-flame")).toHaveLength(2);
    expect(figure().querySelectorAll(".bot-jet-sparks i").length).toBeGreaterThan(0);
    tick(900); // 750 ms to light them
    expect(dock().dataset.move).toBe("fly");
    const [, , y] = /translate\((-?[\d.]+)px, (-?[\d.]+)px\)/.exec(dock().style.transform)!.map(Number);
    expect(y).toBeLessThan(-10); // up in its arc
    expect(parseFloat(dock().style.getPropertyValue("--bot-tilt"))).toBeGreaterThan(0); // leaning into the flight to the right
    tick(1800); // then 923 ms to fly 600 px
    expect(dock().dataset.move).toBe("land");
    expect(dock().style.transform).toBe("");
    tick(10_000);
    expect(dock().dataset.move).toBeUndefined();
    expect(dock().style.transform).toBe("");
  });

  it("goes straight back to its corner with reduced motion", () => {
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    reduceMotion(true);
    render(<SessionBot />);
    const bot = screen.getByRole("button", { name: "Session bot" });
    fireEvent.pointerDown(bot, { button: 0, clientX: 500, clientY: 500 });
    fireEvent.pointerMove(window, { clientX: 300, clientY: 400 });
    expect(dock().style.transform).toBe("translate(-200px, -100px)");
    fireEvent.pointerUp(window);
    expect(dock().style.transform).toBe("");
    expect(dock().dataset.move).toBeUndefined();
    // No effect either.
    fireEvent.click(bot);
    expect(screen.queryByTestId("bot-burst")).toBeNull();
  });

  it("Settings → Editor picks the character, the click effect and the tips, and saves them", async () => {
    useStore.setState(initial, true);
    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
    const saved = vi.spyOn(api, "setSetting").mockResolvedValue(undefined as never);
    const { EditorSettings } = await import("./EditorSettings");
    try {
      render(<EditorSettings />);
      expect(screen.getByRole("radio", { name: "Random" })).toHaveAttribute("aria-checked", "true");
      fireEvent.click(screen.getByRole("radio", { name: "Mochi" }));
      expect(screen.getByRole("radio", { name: "Mochi" })).toHaveAttribute("aria-checked", "true");
      fireEvent.change(screen.getByLabelText("When clicked"), { target: { value: "ripple" } });
      fireEvent.click(screen.getByRole("checkbox", { name: "Say so in a bubble when a run fails" }));
      expect(useStore.getState().sessionBotLook).toEqual({ character: "mochi", effect: "ripple", tips: false });
      expect(saved.mock.calls.filter(([k]) => k === "session_bot_look").at(-1)).toEqual(["session_bot_look", { character: "mochi", effect: "ripple", tips: false }]);
    } finally {
      delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
    }
  });

  it("draws a pack's character checked, with its scoped CSS in the page while it is shown", () => {
    const { container, unmount } = render(<BotFigure kind="custom:cat" pack={PACK} mood="think" size={56} />);
    const fig = container.querySelector(".bot-figure") as HTMLElement;
    expect(fig.dataset.kind).toBe("custom:cat");
    expect(fig.className).toContain("is-think");
    expect(fig.style.getPropertyValue("--bot-jet-top")).toBe("70%");
    const art = fig.querySelector(".bot-custom svg")!;
    expect(art.querySelector("circle.head")).toBeTruthy();
    expect(art.innerHTML).not.toMatch(/steal|script|onclick/);
    const style = document.head.querySelector('style[data-bot-pack="cat"]')!;
    expect(style.textContent).toBe('.bot-figure[data-kind="custom:cat"] .bot-custom > svg .head { fill: #fb923c; animation: bp-cat_purr 1s infinite }\n@keyframes bp-cat_purr { to { scale: 1.05 } }');
    unmount();
    expect(document.head.querySelector('style[data-bot-pack="cat"]')).toBeNull();
  });

  it("stands Brainy in for a pack it doesn't have", () => {
    const { container } = render(<BotFigure kind="custom:gone" mood="idle" size={56} />);
    expect((container.querySelector(".bot-figure") as HTMLElement).dataset.kind).toBe("brainy");
  });

  it("shows the chosen pack in the corner and brings it home with the pack's moves", () => {
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    useStore.setState({ botPacks: [PACK], sessionBotLook: { ...DEFAULT_BOT_LOOK, character: "custom:cat" } });
    const tick = playFrames();
    render(<SessionBot />);
    expect(figure().dataset.kind).toBe("custom:cat");
    const bot = screen.getByRole("button", { name: "Session bot" });
    fireEvent.pointerDown(bot, { button: 0, clientX: 500, clientY: 500 });
    fireEvent.pointerMove(window, { clientX: 300, clientY: 200 });
    fireEvent.pointerUp(window);
    tick(100);
    expect(dock().dataset.move).toBe("jet"); // the pack comes down on its jets, not a parachute
    expect(figure().dataset.move).toBe("jet"); // and its CSS can see that on its own figure
    tick(10_000);
    expect(figure().dataset.move).toBeUndefined();
  });

  it("deleting the chosen pack puts the bot back to Random", () => {
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    useStore.setState({ botPacks: [PACK], sessionBotLook: { ...DEFAULT_BOT_LOOK, character: "custom:cat" } });
    render(<SessionBot />);
    act(() => useStore.getState().deleteBotPack("cat"));
    expect(useStore.getState().botPacks).toEqual([]);
    expect(useStore.getState().sessionBotLook.character).toBe("random");
    expect(BOT_KINDS).toContain(figure().dataset.kind);
  });

  it("saving a pack writes the leftovers back too, and refuses one past the limit", () => {
    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
    const saved = vi.spyOn(api, "setSetting").mockResolvedValue(undefined as never);
    try {
      const future = { format: "databrain-bot", version: 2, id: "fut" };
      useStore.setState({ botPacks: [], botPackLeftovers: [future] });
      useStore.getState().saveBotPack(PACK);
      expect(saved).toHaveBeenLastCalledWith("session_bot_packs", [PACK, future]);
      useStore.getState().saveBotPack({ ...PACK, name: "Tom" }); // the same id: replaced
      expect(useStore.getState().botPacks.map((p) => p.name)).toEqual(["Tom"]);
      useStore.setState({ botPacks: Array.from({ length: 20 }, (_, i) => ({ ...PACK, id: `c${i}` })) });
      expect(() => useStore.getState().saveBotPack({ ...PACK, id: "one-more" })).toThrow("20 bots already");
      // Deleting a pack also drops a left-over copy with its id (it would come back under that id).
      useStore.setState({ botPacks: [PACK], botPackLeftovers: [{ ...PACK, name: "Copy" }, future] });
      useStore.getState().deleteBotPack("cat");
      expect(saved).toHaveBeenLastCalledWith("session_bot_packs", [future]);
    } finally {
      delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
    }
  });

  it("keeps the random pick when a pack is added or removed", () => {
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    useStore.setState({ sessionBotLook: { ...DEFAULT_BOT_LOOK, character: "random" } });
    const { rerender } = render(<SessionBot />);
    const first = figure().dataset.kind;
    for (let i = 0; i < 6; i++) {
      act(() => useStore.setState({ botPacks: Array.from({ length: i }, (_, k) => ({ ...PACK, id: `c${k}` })) }));
      rerender(<SessionBot />);
      expect(figure().dataset.kind).toBe(first);
    }
  });

  it("Settings → Editor lists added packs with the built-in characters", async () => {
    useStore.setState({ botPacks: [PACK] });
    const { EditorSettings } = await import("./EditorSettings");
    render(<EditorSettings />);
    fireEvent.click(screen.getByRole("radio", { name: "Whiskers" }));
    expect(useStore.getState().sessionBotLook.character).toBe("custom:cat");
  });
});
