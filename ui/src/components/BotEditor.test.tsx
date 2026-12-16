import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { readFileSync } from "node:fs";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn(), save: vi.fn() }));

const { api } = await import("../lib/api");
const { useStore } = await import("../store");
const { checkPack } = await import("../lib/botPack");
const { BotEditor, STARTER, draftOf } = await import("./BotEditor");
const { BotPackList } = await import("./BotPacks");
const { ConfirmDialog } = await import("./ui");

const EXAMPLE = readFileSync(`${process.cwd()}/../docs/examples/whiskers.databrain-bot.json`, "utf8");
const initial = useStore.getState();
const pack = () => checkPack(EXAMPLE).pack;

beforeEach(() => {
  (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
  vi.spyOn(api, "setSetting").mockResolvedValue(undefined as never);
});

afterEach(() => {
  delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
  useStore.setState(initial, true);
  vi.restoreAllMocks();
});

const box = (name: string) => screen.getByRole("textbox", { name }) as HTMLTextAreaElement;
const openTab = (name: string) => fireEvent.click(screen.getByRole("tab", { name }));
const previewStyle = () => document.head.querySelector('style[data-bot-pack="-editing"]')?.textContent ?? "";

describe("BotEditor", () => {
  it("edits an added bot's CSS with a live preview, and saves it under its own id", async () => {
    useStore.setState({ botPacks: [pack()] });
    render(<BotPackList />);
    fireEvent.click(screen.getByRole("button", { name: "Edit Whiskers" }));
    const dialog = screen.getByRole("dialog", { name: "Edit Whiskers" });
    // The editor opens on Simple: the code is a tab away.
    expect(within(dialog).getByRole("tab", { name: "Simple" })).toHaveAttribute("aria-selected", "true");
    openTab("Drawing (SVG)");
    expect(box("Drawing (SVG)").value).toContain('class="tail"');
    fireEvent.click(within(dialog).getByRole("tab", { name: "Animations (CSS)" }));
    fireEvent.change(box("Animations (CSS)"), { target: { value: `${pack().css}\n.whiskers { opacity: .4 }` } });
    // The preview has its own id: the bot being edited keeps its own styles where it is shown.
    await waitFor(() => expect(previewStyle()).toContain('.bot-figure[data-kind="custom:-editing"] .bot-custom > svg .whiskers { opacity: .4 }'));
    expect(within(dialog).getByText("Not saved")).toBeTruthy();
    fireEvent.click(within(dialog).getByRole("button", { name: "Save" }));
    const saved = useStore.getState().botPacks;
    expect(saved.map((p) => p.id)).toEqual(["whiskers"]);
    expect(saved[0].css).toContain(".whiskers { opacity: .4 }");
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("keeps the last good drawing in the preview while the text is broken, and won't save it", async () => {
    render(<BotEditor start={draftOf(pack())} editing={pack()} onClose={() => {}} />);
    await waitFor(() => expect(screen.getByTestId("bot-preview").querySelector(".tail")).toBeTruthy());
    openTab("Drawing (SVG)");
    fireEvent.change(box("Drawing (SVG)"), { target: { value: "<p>not a drawing</p>" } });
    expect((await screen.findByRole("alert")).textContent).toBe("The drawing must be one <svg> element.");
    expect(screen.getByTestId("bot-preview").querySelector(".tail")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    expect(screen.getAllByRole("alert").map((a) => a.textContent)).toContain("The drawing must be one <svg> element.");
    expect(useStore.getState().botPacks).toEqual([]);
  });

  it("lists what the check takes out as the user types", async () => {
    render(<BotEditor start={draftOf(pack())} editing={pack()} onClose={() => {}} />);
    fireEvent.click(screen.getByRole("tab", { name: "Animations (CSS)" }));
    fireEvent.change(box("Animations (CSS)"), { target: { value: ".tail { position: fixed; opacity: 1 } @import url(x.css);" } });
    const note = await screen.findByRole("note");
    expect(note.textContent).toMatch(/position.*@import/s);
  });

  it("makes a new bot from the starter, named in Details, its moves in Simple", async () => {
    expect(checkPack({ format: "databrain-bot", version: 1, name: "x", svg: STARTER.svg, css: STARTER.css }).removed).toEqual([]);
    render(<BotPackList />);
    fireEvent.click(screen.getByRole("button", { name: /New bot/ }));
    const dialog = screen.getByRole("dialog", { name: "New bot" });
    fireEvent.click(within(dialog).getByRole("tab", { name: "Details" }));
    fireEvent.change(within(dialog).getByLabelText("Name"), { target: { value: "Zip" } });
    fireEvent.click(within(dialog).getByRole("tab", { name: "Simple" }));
    fireEvent.change(within(dialog).getByLabelText("From high up"), { target: { value: "jet" } });
    fireEvent.change(within(dialog).getByLabelText("Along the floor"), { target: { value: "hop" } });
    await waitFor(() => expect(within(dialog).getByRole("button", { name: "Jets down" })).toBeTruthy());
    expect(within(dialog).getByRole("button", { name: "Hop" })).toBeTruthy();
    fireEvent.click(within(dialog).getByRole("button", { name: "Add bot" }));
    const [zip] = useStore.getState().botPacks;
    expect(zip).toMatchObject({ id: "zip", name: "Zip", moves: { down: "jet", floor: "hop" }, jetTop: 88 });
    // A new bot is picked, as an imported one is.
    expect(useStore.getState().sessionBotLook.character).toBe("custom:zip");
  });

  it("asks before closing with changes, and closes at once without", () => {
    const onClose = vi.fn();
    const { unmount } = render(
      <>
        <BotEditor start={draftOf(pack())} editing={pack()} onClose={onClose} />
        <ConfirmDialog />
      </>,
    );
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(onClose).toHaveBeenCalledTimes(1);
    unmount();
    render(
      <>
        <BotEditor start={draftOf(pack())} editing={pack()} onClose={onClose} />
        <ConfirmDialog />
      </>,
    );
    openTab("Drawing (SVG)");
    fireEvent.change(box("Drawing (SVG)"), { target: { value: "<svg></svg>" } });
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(onClose).toHaveBeenCalledTimes(1);
    const ask = screen.getByRole("dialog", { name: "Close without saving?" });
    fireEvent.click(within(ask).getByRole("button", { name: "Close without saving" }));
    expect(onClose).toHaveBeenCalledTimes(2);
  });

  it("indents with Tab at the cursor, and never replaces selected text", () => {
    render(<BotEditor start={{ ...STARTER, css: "line1\nline2" }} onClose={() => {}} />);
    fireEvent.click(screen.getByRole("tab", { name: "Animations (CSS)" }));
    const css = box("Animations (CSS)");
    css.setSelectionRange(1, 1);
    fireEvent.keyDown(css, { key: "Tab" });
    expect(box("Animations (CSS)").value).toBe("l  ine1\nline2");
    box("Animations (CSS)").setSelectionRange(0, 8);
    fireEvent.keyDown(box("Animations (CSS)"), { key: "Tab" });
    expect(box("Animations (CSS)").value).toBe("l  ine1\nline2");
  });

  it("never restyles a real bot whose id is the preview's word", async () => {
    // A bot named "Editing" gets the id `editing`; the preview's is `-editing`.
    const real = checkPack({ ...JSON.parse(EXAMPLE), id: "editing", name: "Editing" }).pack;
    const { BotFigure } = await import("./BotCharacter");
    render(
      <>
        <BotFigure kind="custom:editing" pack={real} mood="idle" size={56} />
        <BotEditor start={{ ...draftOf(real), css: ".tail { opacity: 0 }" }} editing={real} onClose={() => {}} />
      </>,
    );
    await waitFor(() => expect(previewStyle()).toContain(".tail { opacity: 0 }"));
    const own = document.head.querySelector('style[data-bot-pack="editing"]')!.textContent!;
    expect(own).toContain("@keyframes bp-editing_wag");
    expect(own).not.toContain("opacity: 0");
  });

  it("keeps an edited bot's id when it is renamed, and Save waits for a change", () => {
    useStore.setState({ botPacks: [pack()] });
    render(<BotEditor start={draftOf(pack())} editing={pack()} onClose={() => {}} />);
    expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();
    fireEvent.click(screen.getByRole("tab", { name: "Details" }));
    fireEvent.change(screen.getByLabelText("Name"), { target: { value: "Tom" } });
    expect(screen.getByRole("button", { name: "Save" })).toBeEnabled();
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    expect(useStore.getState().botPacks.map((p) => [p.id, p.name])).toEqual([["whiskers", "Tom"]]);
  });

  it("takes an empty jets place as the default and keeps one out of range within 40 to 100", () => {
    const first = render(<BotEditor start={{ ...STARTER, jetTop: "" }} onClose={() => {}} />);
    fireEvent.click(screen.getByRole("button", { name: "Add bot" }));
    expect(useStore.getState().botPacks[0].jetTop).toBeUndefined();
    first.unmount();
    for (const [typed, kept] of [
      ["500", 100],
      ["10", 40],
    ] as const) {
      const r = render(<BotEditor start={{ ...STARTER, name: `Bot ${typed}` }} onClose={() => {}} />);
      fireEvent.change(screen.getByLabelText("Jets at (40–100 %)"), { target: { value: typed } });
      fireEvent.click(screen.getByRole("button", { name: "Add bot" }));
      expect(useStore.getState().botPacks.at(-1)!.jetTop).toBe(kept);
      r.unmount();
    }
  });

  it("can't start a new bot with 20 already", () => {
    useStore.setState({ botPacks: Array.from({ length: 20 }, (_, i) => ({ ...pack(), id: `c${i}` })) });
    render(<BotPackList />);
    expect(screen.getByRole("button", { name: /New bot/ })).toBeDisabled();
  });

  it("recolours every part of a colour from Simple, shown in the preview and saved", async () => {
    useStore.setState({ botPacks: [pack()] });
    render(<BotEditor start={draftOf(pack())} editing={pack()} onClose={() => {}} />);
    const simple = screen.getByRole("tabpanel", { name: "Simple" });
    // The tail and the fur gradient's edge share a colour.
    const tail = within(simple).getByLabelText(/^Colour of .*tail/) as HTMLInputElement;
    expect(tail.value).toBe("#ea580c");
    fireEvent.change(tail, { target: { value: "#2563eb" } });
    await waitFor(() => expect(screen.getByTestId("bot-preview").innerHTML).toContain("#2563eb"));
    expect(screen.getByTestId("bot-preview").innerHTML).not.toMatch(/#ea580c/i);
    openTab("Drawing (SVG)");
    expect(box("Drawing (SVG)").value).toContain('class="tail" d="M68 78Q90 74 85 54" stroke="#2563eb"');
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    expect(useStore.getState().botPacks[0].svg).not.toMatch(/#ea580c/i);
  });

  it("doesn't merge a colour with another one the picker passes on its way", () => {
    render(<BotEditor start={draftOf(pack())} editing={pack()} onClose={() => {}} />);
    const before = screen.getAllByLabelText(/^Colour of /).length;
    const paw = screen.getByLabelText(/^Colour of paw/) as HTMLInputElement;
    // The drag goes through the tail's orange, then on to green.
    fireEvent.change(paw, { target: { value: "#ea580c" } });
    expect(screen.getAllByLabelText(/^Colour of /)).toHaveLength(before);
    fireEvent.change(screen.getByLabelText(/^Colour of paw/), { target: { value: "#16a34a" } });
    // No blur needed (a native colour panel may take the focus): the next colour picked starts anew.
    expect((screen.getByLabelText(/^Colour of .*tail/) as HTMLInputElement).value).toBe("#ea580c");
    expect((screen.getByLabelText(/^Colour of paw/) as HTMLInputElement).value).toBe("#16a34a");
    expect(screen.getAllByLabelText(/^Colour of /)).toHaveLength(before);
    fireEvent.change(screen.getByLabelText(/^Colour of .*tail/), { target: { value: "#7c3aed" } });
    expect((screen.getByLabelText(/^Colour of paw/) as HTMLInputElement).value).toBe("#16a34a");
    openTab("Drawing (SVG)");
    expect(box("Drawing (SVG)").value).toContain('class="paw" cx="41" cy="88" rx="6" ry="3.2" fill="#16a34a"');
    expect(box("Drawing (SVG)").value).toContain('class="tail" d="M68 78Q90 74 85 54" stroke="#7c3aed"');
  });

  it("turns an animation off and on, and changes its speed, from Simple", () => {
    render(<BotEditor start={draftOf(pack())} editing={pack()} onClose={() => {}} />);
    const wag = screen.getByRole("checkbox", { name: "Play wag" });
    expect(wag).toBeChecked();
    fireEvent.click(wag);
    expect(screen.getByRole("checkbox", { name: "Play wag" })).not.toBeChecked();
    fireEvent.click(screen.getByRole("button", { name: "Faster wag" }));
    fireEvent.click(screen.getByRole("button", { name: "Slower" }));
    openTab("Animations (CSS)");
    const css = box("Animations (CSS)").value;
    // Faster: 1.2s × 0.8; then everything slower: × 1.25.
    expect(css).toContain("animation: wag 1.2s ease-in-out infinite paused");
    expect(css).toContain("animation: twitch 3.75s infinite");
    openTab("Simple");
    fireEvent.click(screen.getByRole("checkbox", { name: "Play wag" }));
    openTab("Animations (CSS)");
    expect(box("Animations (CSS)").value).not.toContain("paused");
  });

  it("lists the mood parts the drawing has and the ones it is missing", () => {
    const svg = '<svg viewBox="0 0 100 100"><circle cx="50" cy="50" r="30" fill="#38bdf8"/><g class="eyes-open"><circle cx="40" cy="45" r="4"/></g></svg>';
    render(<BotEditor start={{ ...STARTER, svg, css: "" }} onClose={() => {}} />);
    const list = screen.getByRole("list", { name: "Mood parts" });
    expect(within(list).getByLabelText("Open eyes: in the drawing")).toBeTruthy();
    expect(within(list).getByLabelText("Happy eyes: missing")).toBeTruthy();
    expect(screen.getByText(/Draw a missing one in Drawing \(SVG\)/)).toBeTruthy();
    expect(screen.getByText(/no animations of its own/)).toBeTruthy();
  });

  it("Escape asks first with changes, and Escape on the question closes only the question", () => {
    const onClose = vi.fn();
    render(
      <>
        <BotEditor start={draftOf(pack())} editing={pack()} onClose={onClose} />
        <ConfirmDialog />
      </>,
    );
    openTab("Drawing (SVG)");
    fireEvent.change(box("Drawing (SVG)"), { target: { value: "<svg></svg>" } });
    fireEvent.keyDown(window, { key: "Escape" });
    expect(screen.getByRole("dialog", { name: "Close without saving?" })).toBeTruthy();
    fireEvent.keyDown(window, { key: "Escape" });
    expect(screen.queryByRole("dialog", { name: "Close without saving?" })).toBeNull();
    expect(screen.getByRole("dialog", { name: "Edit Whiskers" })).toBeTruthy();
    expect(onClose).not.toHaveBeenCalled();
  });
});
