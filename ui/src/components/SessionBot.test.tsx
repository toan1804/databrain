import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { SessionBrief } from "../lib/bindings/SessionBrief";
import type { BotWay } from "../lib/botMotion";

const { api } = await import("../lib/api");
const { useStore } = await import("../store");
const { useAi } = await import("../aiStore");
const { SessionBot, SLEEP_AFTER_MS, NOTICE_ERROR_MS, NOTICE_MS, hookCeiling, toastRight } = await import("./SessionBot");
const { useJobs } = await import("../jobsStore");
const { useBotJobs } = await import("../botJobsStore");
const { today } = await import("./job/runDate");
const { useExports } = await import("../exportsStore");
const { Toasts } = await import("./ui");
const { BOT_KINDS, DEFAULT_BOT_LOOK, HEAVY_ROWS, IDLE_ACTS, WAIT_AFTER_MS } = await import("../lib/botMotion");
const { cueBot } = await import("../lib/botCue");
/** The tests pick one character and one way home (the defaults are a different one each time, and each character moves its own way). */
const LOOK = { ...DEFAULT_BOT_LOOK, character: "brainy" as const, way: "classic" as const };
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
  editor: [{ name: "main.orders", known: true, missing: false, kind: "table", comment: null, row_estimate: 3000, notes: 1, written: false, last_used: null }],
  recent: [{ name: "main.customers", known: true, missing: false, kind: "table", comment: "People who ordered", row_estimate: null, notes: 0, written: false, last_used: Date.now() }],
  most_used: [{ table: "main.orders", queries: 4, days: 2, last_seen: 0 }],
  last_failure: null,
  indexed: true,
};

const initial = useStore.getState();

beforeEach(() => {
  localStorage.removeItem("db.bot.more");
  useStore.setState({
    backendAvailable: true,
    sessionBot: true,
    tabs: [{ id: "t1", title: "Query", sql: "select * from orders", connection_id: "c1" }],
    activeTabId: "t1",
    sessionBotLook: LOOK,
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
    // What's worth knowing (its note), not the tables again: the card lists them under "In this query".
    await waitFor(() => expect(card.textContent).toContain("orders has 1 note in the knowledge index. Worth a read: AI panel → Knowledge."));
    // The greeting and one action; the rest folded, said in a line.
    const mainAsk = screen.getByRole("button", { name: /Explain the tables in this query/ });
    expect(mainAsk.textContent).toContain("orders");
    expect(card.textContent).not.toContain("In this query");
    expect(card.textContent).not.toContain("Hide the bot");
    const fold = screen.getByRole("button", { name: /More/ });
    expect(fold.textContent).toBe("More· orders, customers · 1 more question");
    fireEvent.click(fold);
    expect(fold.getAttribute("aria-expanded")).toBe("true");
    expect(localStorage.getItem("db.bot.more")).toBe("1");
    expect(card.textContent).toContain("In this query");
    expect(card.textContent).not.toContain("This editor reads");
    expect(read).toHaveBeenCalledWith("c1", "select * from orders");
    expect(card.textContent).toContain("~3,000 rows · 1 note");
    expect(card.textContent).toContain("customers");
    expect(card.textContent).toContain("People who ordered");
    expect(card.textContent).toContain("4 queries");
    fireEvent.keyDown(window, { key: "Escape" });
    expect(screen.queryByRole("dialog", { name: "Session bot" })).toBeNull();
  });

  it("says what it read the query for, and its tooltip goes back to plain once the query changed", async () => {
    const big = { ...BRIEF, editor: [{ ...BRIEF.editor[0], row_estimate: 12_000_000, notes: 0 }] };
    vi.spyOn(api, "sessionBrief").mockResolvedValue(big);
    render(<SessionBot />);
    const bot = screen.getByRole("button", { name: "Session bot" });
    fireEvent.click(bot);
    const warning = "orders has ~12,000,000 rows, and this query has no WHERE or LIMIT: it may read every row.";
    const card = await screen.findByRole("dialog", { name: "Session bot" });
    await waitFor(() => expect(card.textContent).toContain(warning));
    fireEvent.keyDown(window, { key: "Escape" });
    const drag = "\nDrag me anywhere: I'll find my way back.";
    expect(bot.title).toBe(warning + drag);
    // Typed on with the card closed (the brief isn't read again): not a warning about text that is gone.
    act(() => useStore.setState({ tabs: [{ id: "t1", title: "Query", sql: "select * from orders where id = 1", connection_id: "c1" }] }));
    expect(bot.title).toBe("What I know about this session" + drag);
  });

  it("hands a question to the assistant on the tab's connection", async () => {
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    const send = vi.spyOn(useAi.getState(), "send").mockResolvedValue();
    render(<SessionBot />);
    fireEvent.click(screen.getByRole("button", { name: "Session bot" }));
    fireEvent.click(await screen.findByRole("button", { name: /Explain the tables in this query/ }));
    expect(send).toHaveBeenCalledTimes(1);
    const input = send.mock.calls[0][0];
    expect(input).toMatchObject({ targetKey: "t1", connectionId: "c1" });
    expect(input.message).toContain("main.orders");
    expect(input.context).toBeUndefined();
    expect(screen.queryByRole("dialog", { name: "Session bot" })).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "Session bot" }));
    fireEvent.click(await screen.findByRole("button", { name: /More/ }));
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
    fireEvent.click(await screen.findByRole("button", { name: /More/ }));
    fireEvent.click(await screen.findByRole("button", { name: "Hide the bot" }));
    expect(useStore.getState().sessionBot).toBe(false);
    expect(toast).toHaveBeenCalledWith(expect.stringContaining("Settings → Editor"), "info");
    expect(screen.queryByRole("button", { name: "Session bot" })).toBeNull();
  });

  it("draws the character from Settings, and a random one when asked", () => {
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    useStore.setState({ sessionBotLook: { ...LOOK, character: "dibi" } });
    const { rerender } = render(<SessionBot />);
    expect(figure().dataset.kind).toBe("dibi");
    act(() => useStore.setState({ sessionBotLook: { ...LOOK, character: "random" } }));
    rerender(<SessionBot />);
    const first = figure().dataset.kind;
    expect(BOT_KINDS).toContain(first);
    // Random stays the same character while the app runs.
    rerender(<SessionBot />);
    expect(figure().dataset.kind).toBe(first);
  });

  it("plays the click effect from Settings, or none", () => {
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    useStore.setState({ sessionBotLook: { ...LOOK, effect: "confetti" } });
    render(<SessionBot />);
    const bot = screen.getByRole("button", { name: "Session bot" });
    fireEvent.click(bot);
    expect(screen.getByTestId("bot-burst").dataset.effect).toBe("confetti");
    expect(screen.getByTestId("bot-burst").querySelectorAll(".bot-fx-confetti").length).toBeGreaterThan(10);
    fireEvent.click(bot);
    act(() => useStore.setState({ sessionBotLook: { ...LOOK, effect: "none" } }));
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
    useStore.setState({ sessionBotLook: { ...LOOK, tips: false } });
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
    useStore.setState({ sessionBotLook: { ...LOOK, character: "brainy" } });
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

  /** The editor area the bot lives in, with a size (jsdom lays nothing out). */
  const area = (width = 800, height = 600) => {
    const div = document.createElement("div");
    Object.defineProperty(div, "clientWidth", { value: width });
    Object.defineProperty(div, "clientHeight", { value: height });
    document.body.appendChild(div);
    return { container: div };
  };
  /** Frames and the clock both under the test's control. */
  const clock = () => {
    const frames: FrameRequestCallback[] = [];
    let now = 0;
    vi.spyOn(window, "requestAnimationFrame").mockImplementation((cb) => frames.push(cb));
    vi.spyOn(performance, "now").mockImplementation(() => now);
    return {
      at: (t: number) => (now = t),
      tick: (t: number) => {
        now = t;
        act(() => frames.splice(0).forEach((cb) => cb(t)));
      },
      /** One frame as the browser runs it: what it shows is the DOM when the frame's callbacks return. */
      frame: (t: number) => {
        now = t;
        frames.splice(0).forEach((cb) => cb(t));
      },
    };
  };
  const modes = (c: ReturnType<typeof clock>, from: number, to: number, step = 50) => {
    const seen: string[] = [];
    for (let t = from; t <= to; t += step) {
      c.tick(t);
      const m = dock().dataset.move ?? "";
      if (seen.at(-1) !== m) seen.push(m);
    }
    return seen;
  };

  it("comes home the way Settings picks: teleport, with its pixels, then nothing left behind", () => {
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    useStore.setState({ sessionBotLook: { ...LOOK, character: "brainy", way: "teleport" } });
    const c = clock();
    render(<SessionBot />);
    const bot = screen.getByRole("button", { name: "Session bot" });
    fireEvent.pointerDown(bot, { button: 0, clientX: 500, clientY: 500 });
    fireEvent.pointerMove(window, { clientX: 200, clientY: 300 });
    fireEvent.pointerUp(window);
    expect(dock().dataset.way).toBe("teleport");
    expect(figure().querySelectorAll(".bot-warp i").length).toBeGreaterThan(5);
    expect(modes(c, 10, 1400)).toEqual(["vanish", "appear", ""]);
    expect(dock().style.transform).toBe("");
    expect(dock().dataset.way).toBeUndefined();
    expect(figure().querySelector(".bot-warp")).toBeNull();
  });

  it("swings home on a rope it shoots to an anchor above the corner", () => {
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    useStore.setState({ sessionBotLook: { ...LOOK, character: "dibi", way: "hook" } });
    const c = clock();
    render(<SessionBot />);
    fireEvent.pointerDown(screen.getByRole("button", { name: "Session bot" }), { button: 0, clientX: 900, clientY: 500 });
    fireEvent.pointerMove(window, { clientX: 400, clientY: 500 });
    fireEvent.pointerUp(window);
    c.tick(100);
    expect(dock().dataset.move).toBe("aim");
    const rope = dock().querySelector(".bot-line-hook") as HTMLElement;
    expect(rope.querySelector(".bot-claw")).toBeTruthy();
    expect(parseFloat(dock().style.getPropertyValue("--line-len"))).toBeGreaterThan(300);
    expect(parseFloat(dock().style.getPropertyValue("--line-angle"))).toBeLessThan(-45); // up and to the right
    expect(modes(c, 150, 4000)).toEqual(["aim", "reel", "swing", "land", ""]);
    expect(dock().querySelector(".bot-line")).toBeNull();
  });

  it("hooks the editor area's top edge, not above it, and goes another way when the rope can't reach", () => {
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    useStore.setState({ sessionBotLook: { ...LOOK, character: "dibi", way: "hook" } });
    const c = clock();
    render(<SessionBot />);
    const area = dock().parentElement!;
    const tall = (h: number) => Object.defineProperty(area, "clientHeight", { configurable: true, value: h });
    // 700 px tall: the anchor is at most 700 - 12 - 64 + 10 - 16 = 618 px above the corner (the claw inside the edge).
    expect(hookCeiling(700)).toBe(618);
    tall(700);
    fireEvent.pointerDown(screen.getByRole("button", { name: "Session bot" }), { button: 0, clientX: 900, clientY: 500 });
    fireEvent.pointerMove(window, { clientX: 300, clientY: 500 });
    fireEvent.pointerUp(window);
    c.tick(100);
    expect(dock().dataset.way).toBe("hook");
    // Let go on the floor 600 px across: the rope goes straight up to the anchor (618 px up, not 1,000+).
    expect(parseFloat(dock().style.getPropertyValue("--ay"))).toBeCloseTo(-618, 0);
    expect(modes(c, 150, 4000)).toEqual(["aim", "reel", "swing", "land", ""]);

    // 500 px tall: 600 px across is farther than the rope reaches, so the usual way home.
    tall(500);
    fireEvent.pointerDown(screen.getByRole("button", { name: "Session bot" }), { button: 0, clientX: 900, clientY: 500 });
    fireEvent.pointerMove(window, { clientX: 300, clientY: 500 });
    fireEvent.pointerUp(window);
    c.tick(100);
    expect(dock().dataset.way).toBe("classic");
    expect(dock().querySelector(".bot-line")).toBeNull();
  });

  it.each([
    ["hook", ".bot-line"],
    ["balloon", ".bot-balloon"],
    ["sling", ".bot-fork"],
  ])("takes the %s's %s away in the frame it lands, not a frame later", (way, gear) => {
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    useStore.setState({ sessionBotLook: { ...LOOK, character: "brainy", way: way as BotWay } });
    const c = clock();
    render(<SessionBot />);
    Object.defineProperty(dock().parentElement!, "clientHeight", { configurable: true, value: 900 });
    fireEvent.pointerDown(screen.getByRole("button", { name: "Session bot" }), { button: 0, clientX: 900, clientY: 500 });
    // Along the floor for the rope and the slingshot, high up for the balloon.
    fireEvent.pointerMove(window, way === "balloon" ? { clientX: 500, clientY: 200 } : { clientX: 300, clientY: 500 });
    fireEvent.pointerUp(window);
    c.tick(100);
    expect(dock().dataset.way).toBe(way);
    expect(dock().querySelector(gear)).toBeTruthy();
    let t = 100;
    while (dock().dataset.move && t < 10_000) c.frame((t += 16));
    // Its CSS hid it while landing; with that gone, it must be gone too in the same frame.
    expect(dock().dataset.move).toBeUndefined();
    expect(dock().querySelector(gear)).toBeNull();
  });

  it("picks a different fitting way each time for random", () => {
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    useStore.setState({ sessionBotLook: { ...LOOK, character: "bolt", way: "random" } });
    const c = clock();
    const random = vi.spyOn(Math, "random").mockReturnValue(0.999);
    render(<SessionBot />);
    const bot = screen.getByRole("button", { name: "Session bot" });
    const throwOnce = () => {
      fireEvent.pointerDown(bot, { button: 0, clientX: 900, clientY: 500 });
      fireEvent.pointerMove(window, { clientX: 500, clientY: 500 });
      fireEvent.pointerUp(window);
    };
    throwOnce();
    // The last of those that fit 400 px along the floor: Bolt's own, its car.
    expect(dock().dataset.way).toBe("drive");
    expect(figure().querySelector(".bot-car")).toBeTruthy();
    c.tick(10_000);
    c.tick(20_000);
    random.mockReturnValue(0);
    throwOnce();
    expect(dock().dataset.way).toBe("classic");
  });

  it("thrown hard at an edge, it goes splat there, then comes home from it", () => {
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    const c = clock();
    render(<SessionBot />, area());
    fireEvent.pointerDown(screen.getByRole("button", { name: "Session bot" }), { button: 0, clientX: 900, clientY: 500 });
    c.at(20);
    fireEvent.pointerMove(window, { clientX: 860, clientY: 500 });
    c.at(60);
    fireEvent.pointerMove(window, { clientX: 760, clientY: 500 });
    c.at(70);
    fireEvent.pointerUp(window);
    c.tick(80);
    expect(dock().dataset.move).toBe("thrown");
    expect(dock().querySelector(".bot-speed")).toBeTruthy(); // level speed lines, in the dock (the bot tumbles)
    c.tick(400);
    expect(dock().dataset.move).toBe("splat");
    expect(dock().dataset.wall).toBe("left");
    // Flat against the left edge (jsdom 31 writes a zero y as `translate(-712px)`).
    expect(dock().style.transform).toMatch(/^translate\(-712px(, 0px)?\)$/);
    c.tick(1700);
    expect(dock().dataset.wall).toBeUndefined();
    expect(["ignite", "fly"]).toContain(dock().dataset.move); // then home, far along the floor
  });

  it("is dizzy after a shake, and hangs on when let go at the top edge", () => {
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    const c = clock();
    render(<SessionBot />, area());
    const bot = screen.getByRole("button", { name: "Session bot" });
    fireEvent.pointerDown(bot, { button: 0, clientX: 900, clientY: 500 });
    for (let i = 0; i < 10; i++) {
      c.at(i * 60);
      fireEvent.pointerMove(window, { clientX: i % 2 ? 640 : 700, clientY: 400 });
    }
    c.at(2000); // held still before letting go: not a throw
    fireEvent.pointerUp(window);
    c.tick(2010);
    expect(dock().dataset.move).toBe("dizzy");
    expect(figure().querySelectorAll(".bot-stars i")).toHaveLength(3);
    c.tick(10_000);
    c.tick(20_000);
    expect(dock().dataset.move).toBeUndefined();

    fireEvent.pointerDown(bot, { button: 0, clientX: 900, clientY: 600 });
    c.at(20_100);
    fireEvent.pointerMove(window, { clientX: 700, clientY: 0 });
    c.at(21_000);
    fireEvent.pointerUp(window);
    c.tick(21_010);
    expect(dock().dataset.move).toBe("hang");
    expect(dock().style.transform).toBe("translate(-200px, -512px)");
    expect(figure().querySelector(".bot-hands")).toBeTruthy();
    c.tick(23_100);
    expect(dock().dataset.move).toBe("chute"); // then down from up there
  });

  it("with tricks off, a throw or a shake is just a drag", () => {
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    useStore.setState({ sessionBotLook: { ...LOOK, character: "brainy", tricks: false } });
    const c = clock();
    render(<SessionBot />, area());
    fireEvent.pointerDown(screen.getByRole("button", { name: "Session bot" }), { button: 0, clientX: 900, clientY: 500 });
    c.at(20);
    fireEvent.pointerMove(window, { clientX: 860, clientY: 500 });
    c.at(60);
    fireEvent.pointerMove(window, { clientX: 700, clientY: 500 });
    fireEvent.pointerUp(window);
    c.tick(70);
    expect(dock().dataset.move).toBe("run");
  });

  it("plays a little act now and then while idle in its corner, a minute after the user's last key", () => {
    vi.useFakeTimers();
    vi.spyOn(Math, "random").mockReturnValue(0);
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    render(<SessionBot />);
    // Not in the first minute (the app just opened: as if the user just typed).
    act(() => vi.advanceTimersByTime(59_000));
    expect(figure().dataset.act).toBeUndefined();
    act(() => vi.advanceTimersByTime(1_500));
    expect(figure().dataset.act).toBe(IDLE_ACTS[0]);
    act(() => vi.advanceTimersByTime(3_000));
    expect(figure().dataset.act).toBeUndefined();
    // Never the same one twice in a row (the next 25 s after the first one started).
    act(() => vi.advanceTimersByTime(22_000));
    expect(figure().dataset.act).toBe(IDLE_ACTS[1]);
    // A pointer move isn't work (it keeps the bot awake); a key is: the next act waits a minute after it.
    fireEvent.pointerMove(window, { clientX: 10, clientY: 10 });
    fireEvent.keyDown(window, { key: "a" });
    act(() => vi.advanceTimersByTime(59_000));
    expect(figure().dataset.act).toBeUndefined();
    act(() => vi.advanceTimersByTime(1_500));
    expect(figure().dataset.act).toBe(IDLE_ACTS[0]);
  });

  describe("jobs that need the user", () => {
    const botJobsAtStart = useBotJobs.getState();
    const jobsAtStart = useJobs.getState();
    afterEach(() => {
      useBotJobs.setState(botJobsAtStart, true);
      useJobs.setState(jobsAtStart, true);
      delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
      localStorage.removeItem("db.bot.seenAt");
    });
    const need = (jobId: string, name: string, days: string[], at = 1_000) => ({ jobId, name, days: days.map((day) => ({ day, at })), error: "ORA-00942" });
    /** `n` days ago, as a run's day ("2026-12-13"). */
    const ago = (n: number) => today(new Date(Date.now() - n * 86_400_000));

    it("shows a red dot while one does; the card lists it first, Open opens it, and Dismiss takes the dot away", async () => {
      vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
      const open = vi.spyOn(useJobs.getState(), "open").mockImplementation(() => {});
      render(<SessionBot />);
      expect(screen.queryByTestId("bot-need")).toBeNull();
      act(() => useBotJobs.setState({ attention: [need("j1", "job_a", [ago(2), ago(1)])] }));
      expect(screen.getByTestId("bot-need")).toBeTruthy();
      const bot = screen.getByRole("button", { name: "Session bot" });
      expect(bot.title).toContain("job_a needs you: 2 days not loaded");
      fireEvent.click(bot);
      const jobs = await screen.findByRole("region", { name: "Jobs that need you" });
      expect(jobs.textContent).toContain("job_a: 2 days not loaded");
      // The jobs are the one action: the questions wait under More.
      await waitFor(() => expect(screen.getByRole("button", { name: /More/ }).textContent).toContain("2 questions for AI"));
      expect(screen.queryByRole("button", { name: /Explain the tables/ })).toBeNull();
      fireEvent.click(screen.getByRole("button", { name: /job_a: 2 days not loaded/ }));
      expect(open).toHaveBeenCalledWith("j1", "job_a");
      fireEvent.click(bot);
      fireEvent.click(await screen.findByRole("button", { name: "Dismiss job_a" }));
      expect(screen.queryByTestId("bot-need")).toBeNull();
      expect(screen.queryByRole("region", { name: "Jobs that need you" })).toBeNull();
      expect(screen.getByRole("button", { name: /Explain the tables in this query/ })).toBeTruthy();
    });

    it("the \"!\" of a failed run wins over the dot", async () => {
      vi.spyOn(api, "sessionBrief").mockResolvedValue({ ...BRIEF, last_failure: { sql: "x", error: "boom", at: Date.now() } });
      render(<SessionBot />);
      act(() => useBotJobs.setState({ attention: [need("j1", "job_a", [ago(1)])] }));
      await waitFor(() => expect(figure().className).toContain("is-alert"));
      // Drawn, and hidden by `.is-alert .bot-need` (index.css).
      expect(screen.getByTestId("bot-need")).toBeTruthy();
    });

    it("says on opening which scheduled jobs failed while the user was away: the newest opens directly, Show all opens the card", async () => {
      vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
      vi.spyOn(document, "hasFocus").mockReturnValue(true);
      (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
      const yesterday = new Date(Date.now() - 86_400_000);
      yesterday.setHours(6, 0, 0, 0);
      const at = yesterday.getTime();
      const run = (id: number, job_id: string) => ({
        id,
        job_id,
        trigger: "schedule",
        started_at: at + id,
        finished_at: at + id + 1_000,
        status: "error",
        error: "ORA-00942",
        nodes: [{ node_id: "n1", name: "load", status: "error", finished_at: at + id + 1_000, duration_ms: 1 }],
      });
      const summary = (id: string, name: string, r: ReturnType<typeof run>) => ({ id, name, node_count: 1, step_names: [], schedule: { enabled: true, mode: "daily", minutes: 0, at: "06:00", weekdays: [] }, last_run: r, updated_at: 1 });
      const runs = { j1: run(1, "j1"), j2: run(2, "j2") };
      vi.spyOn(api, "listJobs").mockResolvedValue({ jobs: [summary("j1", "job_a", runs.j1), summary("j2", "daily_sales", runs.j2)], running: [], elsewhere: [] } as never);
      vi.spyOn(api, "getJob").mockImplementation(async (id) => ({ id, name: id, nodes: [{ id: "n1" }] }) as never);
      vi.spyOn(api, "jobRuns").mockImplementation(async (id) => [runs[id as "j1" | "j2"]] as never);
      const open = vi.spyOn(useJobs.getState(), "open").mockImplementation(() => {});
      localStorage.setItem("db.bot.seenAt", String(at - 60_000));
      // Another kind of tab in front at first, for longer than a notice waits: told once the bot is back.
      useStore.setState({ tabs: [{ id: "t1", title: "Query", sql: "", connection_id: null }] });
      render(<SessionBot />);
      await waitFor(() => expect(localStorage.getItem("db.bot.seenAt")).not.toBe(String(at - 60_000)));
      expect(screen.queryByTestId("bot-notice")).toBeNull();
      const later = Date.now() + 10 * 60_000;
      vi.spyOn(Date, "now").mockReturnValue(later);
      act(() => useStore.setState({ tabs: [{ id: "t1", title: "Query", sql: "select * from orders", connection_id: "c1" }] }));
      const bubble = await screen.findByTestId("bot-notice");
      expect(bubble.textContent).toContain("While you were away");
      expect(bubble.textContent).toContain("2 jobs failed");
      expect(bubble.textContent).toContain("daily_sales, job_a");
      fireEvent.click(screen.getByRole("button", { name: /Show all/ }));
      expect(await screen.findByRole("region", { name: "Jobs that need you" })).toBeTruthy();
      expect(screen.getByTestId("bot-need")).toBeTruthy();
      expect(open).not.toHaveBeenCalled();
    });
  });

  describe("notices", () => {
    const jobsAtStart = useJobs.getState();
    const exportsAtStart = useExports.getState();
    afterEach(() => {
      useJobs.setState(jobsAtStart, true);
      useExports.setState(exportsAtStart, true);
    });
    const node = { node_id: "n1", name: "load_sales", status: "running", rows: null, error: null, started_at: 0, finished_at: null, notices: [] };
    /** A run of job j1 seen running, then ended `status`. */
    const jobEnds = (id: number, status: string, error: string | null = null) => {
      const run = { id, job_id: "j1", status: "running", trigger: "manual", started_at: 0, finished_at: null, error: null, nodes: [node] };
      act(() => useJobs.setState({ jobs: [{ id: "j1", name: "Nightly sales" }] as never, runs: { j1: run as never } }));
      const end = { ...run, status, error, finished_at: 5_000, nodes: [{ ...node, status: status === "success" ? "success" : "error", error, finished_at: 5_000 }] };
      act(() => useJobs.setState({ runs: { j1: end as never } }));
    };
    const exportEnds = (id: string) => {
      const x = { id, fileName: "all.csv", path: "/tmp/all.csv", source: "Revenue", phase: "writing", rows: 50_000, bytes: 1, started: 0, status: "running" };
      act(() => useExports.setState({ items: [x as never] }));
      act(() => useExports.setState({ items: [{ ...x, status: "done" } as never] }));
    };
    const bubble = () => screen.queryByTestId("bot-notice");

    it("tells in a bubble when a job run ends out of sight, dances, and Open opens the run", () => {
      vi.useFakeTimers();
      vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
      vi.spyOn(document, "hasFocus").mockReturnValue(true);
      const open = vi.spyOn(useJobs.getState(), "openRun").mockResolvedValue();
      render(<SessionBot />);
      expect(bubble()).toBeNull();
      jobEnds(101, "success");
      expect(bubble()!.dataset.tone).toBe("success");
      expect(bubble()!.textContent).toContain('Job "Nightly sales" finished');
      expect(bubble()!.textContent).toContain("5.00 s");
      expect(figure().dataset.act).toBe("dance");
      fireEvent.click(screen.getByRole("button", { name: /Open/ }));
      expect(open).toHaveBeenCalledWith("j1", 101);
      expect(bubble()).toBeNull();
    });

    it("keeps a failure up longer, shows the next one after it, and stays while pointed at", () => {
      vi.useFakeTimers();
      vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
      vi.spyOn(document, "hasFocus").mockReturnValue(true);
      render(<SessionBot />);
      // A success dancing, then a failure: the dance is cut short.
      jobEnds(106, "success");
      expect(figure().dataset.act).toBe("dance");
      fireEvent.click(screen.getByRole("button", { name: "Dismiss" }));
      jobEnds(102, "error", "relation sales does not exist");
      act(() => vi.advanceTimersByTime(50));
      exportEnds("e102");
      expect(bubble()!.dataset.tone).toBe("error");
      expect(bubble()!.textContent).toContain('Job "Nightly sales" failed');
      expect(figure().dataset.act).toBe("boom");
      act(() => vi.advanceTimersByTime(NOTICE_MS + 100));
      expect(bubble()!.dataset.tone).toBe("error");
      act(() => vi.advanceTimersByTime(NOTICE_ERROR_MS - NOTICE_MS));
      expect(bubble()!.textContent).toContain("Exported 50,000 rows to all.csv");
      fireEvent.mouseEnter(bubble()!);
      act(() => vi.advanceTimersByTime(60_000));
      expect(bubble()!.textContent).toContain("all.csv");
      fireEvent.mouseLeave(bubble()!);
      act(() => vi.advanceTimersByTime(3_000));
      expect(bubble()).toBeNull();
      // Dismissed with ×.
      exportEnds("e103");
      expect(bubble()).not.toBeNull();
      fireEvent.click(screen.getByRole("button", { name: "Dismiss" }));
      expect(bubble()).toBeNull();
    });

    it("keeps what waits while the bot is hidden (Open went to a job's tab) or its card is open, and shows it after", () => {
      vi.useFakeTimers();
      vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
      vi.spyOn(document, "hasFocus").mockReturnValue(true);
      vi.spyOn(useJobs.getState(), "openRun").mockResolvedValue();
      render(<SessionBot />);
      jobEnds(110, "success");
      exportEnds("e110");
      expect(bubble()!.textContent).toContain("Nightly sales");
      // Another kind of tab in front: the bot is hidden, the export's notice waits.
      act(() => useStore.setState({ tabs: [...useStore.getState().tabs, { id: "job-tab", title: "Nightly sales", sql: "", connection_id: null, job_id: "j1" }], activeTabId: "job-tab" }));
      expect(screen.queryByRole("button", { name: "Session bot" })).toBeNull();
      act(() => vi.advanceTimersByTime(60_000));
      act(() => useStore.setState({ activeTabId: "t1" }));
      expect(bubble()!.textContent).toContain("Exported 50,000 rows");
      // The card open: the bubble goes, the next one waits until it closes.
      fireEvent.click(screen.getByRole("button", { name: "Session bot" }));
      expect(bubble()).toBeNull();
      exportEnds("e111");
      expect(bubble()).toBeNull();
      fireEvent.keyDown(window, { key: "Escape" });
      expect(bubble()!.textContent).toContain("Exported 50,000 rows");
      // What waited too long (5 minutes) is dropped.
      act(() => vi.advanceTimersByTime(NOTICE_MS + 100));
      act(() => useStore.setState({ activeTabId: "job-tab" }));
      exportEnds("e112");
      act(() => vi.advanceTimersByTime(6 * 60_000));
      act(() => useStore.setState({ activeTabId: "t1" }));
      expect(bubble()).toBeNull();
    });

    it("stays while the keyboard focus is on it", () => {
      vi.useFakeTimers();
      vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
      vi.spyOn(document, "hasFocus").mockReturnValue(true);
      render(<SessionBot />);
      exportEnds("e120");
      const dismiss = screen.getByRole("button", { name: "Dismiss" });
      act(() => dismiss.focus());
      act(() => vi.advanceTimersByTime(NOTICE_MS * 3));
      expect(bubble()).not.toBeNull();
      act(() => dismiss.blur());
      act(() => vi.advanceTimersByTime(3_000));
      expect(bubble()).toBeNull();
    });

    it("says nothing while the window isn't focused, with notices off, or twice for one run", () => {
      vi.useFakeTimers();
      vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
      const focused = vi.spyOn(document, "hasFocus").mockReturnValue(false);
      const { unmount } = render(<SessionBot />);
      jobEnds(103, "success");
      expect(bubble()).toBeNull();
      focused.mockReturnValue(true);
      act(() => useStore.setState({ sessionBotLook: { ...LOOK, notices: false } }));
      jobEnds(104, "success");
      expect(bubble()).toBeNull();
      act(() => useStore.setState({ sessionBotLook: LOOK }));
      jobEnds(105, "success");
      expect(bubble()).not.toBeNull();
      // Shown again (another tab in front and back): the same run isn't told again.
      unmount();
      render(<SessionBot />);
      act(() => useJobs.setState({ runs: {} }));
      jobEnds(105, "success");
      expect(bubble()).toBeNull();
    });
  });

  it("plays no act with tricks off, or with reduced motion", () => {
    vi.useFakeTimers();
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    useStore.setState({ sessionBotLook: { ...LOOK, tricks: false } });
    const { unmount } = render(<SessionBot />);
    act(() => vi.advanceTimersByTime(60_000));
    act(() => cueBot("export"));
    expect(figure().dataset.act).toBeUndefined();
    unmount();
    reduceMotion(true);
    useStore.setState({ sessionBotLook: LOOK });
    render(<SessionBot />);
    act(() => vi.advanceTimersByTime(60_000));
    act(() => cueBot("export"));
    expect(figure().dataset.act).toBeUndefined();
  });

  it("reacts to runs: a watch on a long one, a dance when it worked, a weight for a big result, an explosion when it failed", () => {
    vi.useFakeTimers();
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    render(<SessionBot />);
    const runs = (r: object) => act(() => useStore.setState({ runs: { t1: { jobId: "j", startedAt: Date.now(), statements: [], activeIndex: null, running: false, ...r } } }));
    runs({ running: true });
    act(() => vi.advanceTimersByTime(WAIT_AFTER_MS - 100));
    expect(figure().dataset.act).toBeUndefined();
    act(() => vi.advanceTimersByTime(200));
    expect(figure().dataset.act).toBe("wait");
    expect(figure().querySelector(".bot-watch")).toBeTruthy();
    runs({ finishedStatus: "success" });
    expect(figure().dataset.act).toBe("dance");

    runs({ running: true });
    const big = { plan: {}, status: "done", notices: [], result: { total_rows: HEAVY_ROWS + 2345 } };
    runs({ finishedStatus: "success", statements: [big] });
    expect(figure().dataset.act).toBe("lift");
    expect(figure().querySelector(".bot-lift")).toHaveTextContent("12,345 rows");

    runs({ running: true });
    runs({ finishedStatus: "error" });
    expect(figure().dataset.act).toBe("boom");
    act(() => vi.advanceTimersByTime(3000));
    expect(figure().dataset.act).toBeUndefined();
  });

  it("carries a parcel off when an export is done", () => {
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    render(<SessionBot />);
    act(() => cueBot("export"));
    expect(figure().dataset.act).toBe("parcel");
    expect(figure().querySelector(".bot-parcel")).toBeTruthy();
  });

  it("turns its back when clicked too often, and isn't listening until it forgives", () => {
    vi.useFakeTimers();
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    render(<SessionBot />);
    const bot = screen.getByRole("button", { name: "Session bot" });
    for (let i = 0; i < 4; i++) {
      fireEvent.click(bot);
      act(() => vi.advanceTimersByTime(300));
    }
    expect(figure().dataset.act).toBeUndefined();
    fireEvent.click(bot);
    expect(figure().dataset.act).toBe("grumpy");
    expect(screen.queryByRole("dialog", { name: "Session bot" })).toBeNull();
    fireEvent.click(bot);
    expect(screen.queryByRole("dialog", { name: "Session bot" })).toBeNull();
    act(() => vi.advanceTimersByTime(3700));
    expect(figure().dataset.act).toBeUndefined();
    expect(figure().className).toContain("is-happy");
    fireEvent.click(bot);
    expect(screen.getByRole("dialog", { name: "Session bot" })).toBeTruthy();
  });

  it("Mochi is shy while the pointer is close", () => {
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    useStore.setState({ sessionBotLook: { ...LOOK, character: "mochi" } });
    const tick = playFrames();
    render(<SessionBot />);
    // (jsdom puts the figure at 0, 0.)
    fireEvent.pointerMove(window, { clientX: 30, clientY: 20 });
    tick(16);
    expect(figure().dataset.act).toBe("shy");
    fireEvent.pointerMove(window, { clientX: 300, clientY: 200 });
    tick(32);
    expect(figure().dataset.act).toBeUndefined();
  });

  it("hidden on its way home, it is back in its corner when shown again, with nothing left drawn, and acts again", () => {
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    useStore.setState({
      sessionBotLook: { ...LOOK, character: "brainy", way: "teleport" },
      tabs: [
        { id: "t1", title: "Query", sql: "select * from orders", connection_id: "c1" },
        { id: "t2", title: "Notes", sql: "", connection_id: null },
      ],
    });
    const c = clock();
    render(<SessionBot />);
    const bot = screen.getByRole("button", { name: "Session bot" });
    fireEvent.pointerDown(bot, { button: 0, clientX: 500, clientY: 500 });
    fireEvent.pointerMove(window, { clientX: 200, clientY: 300 });
    fireEvent.pointerUp(window);
    c.tick(100);
    expect(dock().dataset.move).toBe("vanish");
    act(() => useStore.setState({ activeTabId: "t2" }));
    expect(screen.queryByRole("button", { name: "Session bot" })).toBeNull();
    c.tick(200); // a frame asked for before it hid
    act(() => useStore.setState({ activeTabId: "t1" }));
    expect(dock().style.transform).toBe("");
    expect(dock().dataset.move).toBeUndefined();
    expect(dock().dataset.way).toBeUndefined();
    expect(figure().querySelector(".bot-warp")).toBeNull();
    act(() => cueBot("export"));
    expect(figure().dataset.act).toBe("parcel");
  });

  it("plays no act while it is held, dragged or on its way home", () => {
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    useStore.setState({ sessionBotLook: { ...LOOK, character: "brainy", way: "teleport" } });
    const c = clock();
    render(<SessionBot />);
    const runs = (r: object) => act(() => useStore.setState({ runs: { t1: { jobId: "j", startedAt: Date.now(), statements: [], activeIndex: null, running: false, ...r } } }));
    const bot = screen.getByRole("button", { name: "Session bot" });
    runs({ running: true });
    fireEvent.pointerDown(bot, { button: 0, clientX: 500, clientY: 500 });
    act(() => cueBot("export"));
    expect(figure().dataset.act).toBeUndefined(); // held
    fireEvent.pointerMove(window, { clientX: 200, clientY: 300 });
    runs({ finishedStatus: "success" });
    act(() => cueBot("export"));
    expect(figure().dataset.act).toBeUndefined(); // dragged
    fireEvent.pointerUp(window);
    c.tick(100);
    runs({ running: true });
    runs({ finishedStatus: "error" });
    act(() => cueBot("export"));
    expect(figure().dataset.act).toBeUndefined(); // on its way
    expect(figure().querySelector(".bot-act")).toBeNull();
    modes(c, 150, 1400);
    expect(dock().style.transform).toBe("");
    act(() => cueBot("export"));
    expect(figure().dataset.act).toBe("parcel");
  });

  it("doesn't react to the end of a run in a tab it left", () => {
    vi.useFakeTimers();
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    useStore.setState({
      tabs: [
        { id: "t1", title: "Query", sql: "select * from orders", connection_id: "c1" },
        { id: "t2", title: "Query 2", sql: "select 1", connection_id: "c1" },
      ],
    });
    const run = { jobId: "j", startedAt: Date.now(), statements: [], activeIndex: null };
    act(() => useStore.setState({ runs: { t1: { ...run, running: true }, t2: { ...run, running: false, finishedStatus: "error" as const } } }));
    render(<SessionBot />);
    act(() => useStore.setState({ activeTabId: "t2" }));
    expect(figure().dataset.act).toBeUndefined(); // t2's old failure is not news
    act(() => useStore.setState({ activeTabId: "t1" }));
    act(() => useStore.setState({ runs: { t1: { ...run, running: false, finishedStatus: "success" as const }, t2: { ...run, running: false, finishedStatus: "error" as const } } }));
    expect(figure().dataset.act).toBe("dance");
  });

  it("plays the same act again from the start", () => {
    vi.useFakeTimers();
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    render(<SessionBot />);
    act(() => cueBot("export"));
    expect(figure().dataset.act).toBe("parcel");
    act(() => vi.advanceTimersByTime(1000));
    act(() => cueBot("export"));
    expect(figure().dataset.act).toBeUndefined(); // off for a moment: its animations start over
    act(() => vi.advanceTimersByTime(50));
    expect(figure().dataset.act).toBe("parcel");
    act(() => vi.advanceTimersByTime(2900));
    expect(figure().dataset.act).toBe("parcel"); // its whole length again
    act(() => vi.advanceTimersByTime(200));
    expect(figure().dataset.act).toBeUndefined();
  });

  it("with tricks off, reacts to no run, gets no grumpy and Mochi isn't shy", () => {
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    useStore.setState({ sessionBotLook: { ...LOOK, character: "mochi", tricks: false } });
    const tick = playFrames();
    render(<SessionBot />);
    const runs = (r: object) => act(() => useStore.setState({ runs: { t1: { jobId: "j", startedAt: Date.now(), statements: [], activeIndex: null, running: false, ...r } } }));
    runs({ running: true });
    runs({ finishedStatus: "success" });
    expect(figure().dataset.act).toBeUndefined();
    runs({ running: true });
    runs({ finishedStatus: "error" });
    expect(figure().dataset.act).toBeUndefined();
    const bot = screen.getByRole("button", { name: "Session bot" });
    for (let i = 0; i < 5; i++) fireEvent.click(bot);
    expect(figure().dataset.act).toBeUndefined();
    expect(screen.getByRole("dialog", { name: "Session bot" })).toBeTruthy(); // the fifth click opened it
    fireEvent.click(bot);
    fireEvent.pointerMove(window, { clientX: 30, clientY: 20 });
    tick(16);
    expect(figure().dataset.act).toBeUndefined();
  });

  it("with reduced motion, clicking often still opens and closes the card", () => {
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    reduceMotion(true);
    render(<SessionBot />);
    const bot = screen.getByRole("button", { name: "Session bot" });
    for (let i = 0; i < 5; i++) fireEvent.click(bot);
    expect(figure().dataset.act).toBeUndefined();
    expect(screen.getByRole("dialog", { name: "Session bot" })).toBeTruthy();
  });

  it("doesn't count the clicks while grumpy toward the next sulk", () => {
    vi.useFakeTimers();
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    render(<SessionBot />);
    const bot = screen.getByRole("button", { name: "Session bot" });
    for (let i = 0; i < 5; i++) fireEvent.click(bot);
    expect(figure().dataset.act).toBe("grumpy");
    act(() => vi.advanceTimersByTime(3000));
    for (let i = 0; i < 4; i++) {
      fireEvent.click(bot);
      act(() => vi.advanceTimersByTime(100));
    }
    act(() => vi.advanceTimersByTime(300)); // it forgives
    expect(figure().dataset.act).toBeUndefined();
    fireEvent.click(bot);
    expect(figure().dataset.act).toBeUndefined();
    expect(screen.getByRole("dialog", { name: "Session bot" })).toBeTruthy();
  });

  it("Mochi stops being shy when the pointer leaves the window, and when tricks are turned off", () => {
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    useStore.setState({ sessionBotLook: { ...LOOK, character: "mochi" } });
    const tick = playFrames();
    render(<SessionBot />);
    fireEvent.pointerMove(window, { clientX: 30, clientY: 20 });
    tick(16);
    expect(figure().dataset.act).toBe("shy");
    fireEvent.mouseOut(document.body, { relatedTarget: null });
    expect(figure().dataset.act).toBeUndefined();
    fireEvent.pointerMove(window, { clientX: 31, clientY: 20 });
    tick(32);
    expect(figure().dataset.act).toBe("shy");
    act(() => useStore.setState({ sessionBotLook: { ...LOOK, character: "mochi", tricks: false } }));
    expect(figure().dataset.act).toBeUndefined();
  });

  it("says how far left the toasts keep: only when it sits where they appear", () => {
    const win = { width: 1400, height: 900 };
    // In the window's corner: left of the bot (56 px, 12 px in), with a gap.
    expect(toastRight({ right: 1400, bottom: 880 }, win)).toBe(1400 - (1400 - 12 - 56) + 8);
    // The assistant panel is open: the bot is left of the toasts' column.
    expect(toastRight({ right: 1000, bottom: 880 }, win)).toBeNull();
    // Partly under the column.
    expect(toastRight({ right: 1200, bottom: 880 }, win)).toBe(1400 - (1200 - 12 - 56) + 8);
    // Well above the window's bottom edge.
    expect(toastRight({ right: 1400, bottom: 600 }, win)).toBeNull();
  });

  it("moves the toasts left of it while shown, and back when it hides", () => {
    vi.spyOn(api, "sessionBrief").mockResolvedValue(BRIEF);
    const div = document.createElement("div");
    document.body.appendChild(div);
    vi.spyOn(div, "getBoundingClientRect").mockReturnValue({ right: window.innerWidth, bottom: window.innerHeight } as DOMRect);
    act(() => useStore.getState().toast("Exported 3 rows", "success"));
    render(<Toasts />);
    const column = () => screen.getByRole("status").parentElement as HTMLElement;
    expect(column().style.right).toBe("var(--bot-avoid, 16px)");
    const { unmount } = render(<SessionBot />, { container: div });
    const avoid = () => document.documentElement.style.getPropertyValue("--bot-avoid");
    expect(avoid()).toBe(`${12 + 56 + 8}px`);
    act(() => useStore.setState({ sessionBot: false }));
    expect(avoid()).toBe("");
    act(() => useStore.setState({ sessionBot: true }));
    expect(avoid()).toBe(`${12 + 56 + 8}px`);
    unmount();
    expect(avoid()).toBe("");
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

  it("Settings → Editor picks the character, the click effect, the tips, the way home, the tricks and the notices, and saves them", async () => {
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
      expect((screen.getByLabelText("Way home") as HTMLSelectElement).value).toBe("random");
      fireEvent.change(screen.getByLabelText("Way home"), { target: { value: "balloon" } });
      fireEvent.click(screen.getByRole("checkbox", { name: /^Tricks/ }));
      fireEvent.click(screen.getByRole("checkbox", { name: /^Tell me in a bubble when a job, export, load or a query in another tab ends/ }));
      const look = { character: "mochi", effect: "ripple", tips: false, way: "balloon", tricks: false, notices: false };
      expect(useStore.getState().sessionBotLook).toEqual(look);
      expect(saved.mock.calls.filter(([k]) => k === "session_bot_look").at(-1)).toEqual(["session_bot_look", look]);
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
    useStore.setState({ botPacks: [PACK], sessionBotLook: { ...LOOK, character: "custom:cat" } });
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
    useStore.setState({ botPacks: [PACK], sessionBotLook: { ...LOOK, character: "custom:cat" } });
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
    useStore.setState({ sessionBotLook: { ...LOOK, character: "random" } });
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
