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

const box = (name: string) => screen.getByRole("tabpanel", { name }) as HTMLTextAreaElement;
const previewStyle = () => document.head.querySelector('style[data-bot-pack="editing"]')?.textContent ?? "";

describe("BotEditor", () => {
  it("edits an added bot's CSS with a live preview, and saves it under its own id", async () => {
    useStore.setState({ botPacks: [pack()] });
    render(<BotPackList />);
    fireEvent.click(screen.getByRole("button", { name: "Edit Whiskers" }));
    const dialog = screen.getByRole("dialog", { name: "Edit Whiskers" });
    expect(box("Drawing (SVG)").value).toContain('class="tail"');
    fireEvent.click(within(dialog).getByRole("tab", { name: "Animations (CSS)" }));
    fireEvent.change(box("Animations (CSS)"), { target: { value: `${pack().css}\n.whiskers { opacity: .4 }` } });
    // The preview has its own id: the bot being edited keeps its own styles where it is shown.
    await waitFor(() => expect(previewStyle()).toContain('.bot-figure[data-kind="custom:editing"] .bot-custom > svg .whiskers { opacity: .4 }'));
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

  it("makes a new bot from the starter, named in Details", async () => {
    expect(checkPack({ format: "databrain-bot", version: 1, name: "x", svg: STARTER.svg, css: STARTER.css }).removed).toEqual([]);
    render(<BotPackList />);
    fireEvent.click(screen.getByRole("button", { name: /New bot/ }));
    const dialog = screen.getByRole("dialog", { name: "New bot" });
    fireEvent.click(within(dialog).getByRole("tab", { name: "Details" }));
    fireEvent.change(within(dialog).getByLabelText("Name"), { target: { value: "Zip" } });
    fireEvent.change(within(dialog).getByLabelText("From high up"), { target: { value: "jet" } });
    fireEvent.change(within(dialog).getByLabelText("Along the floor"), { target: { value: "hop" } });
    await waitFor(() => expect(within(dialog).getByRole("button", { name: "Jets down" })).toBeTruthy());
    expect(within(dialog).getByRole("button", { name: "Hop" })).toBeTruthy();
    fireEvent.click(within(dialog).getByRole("button", { name: "Add bot" }));
    const [zip] = useStore.getState().botPacks;
    expect(zip).toMatchObject({ id: "zip", name: "Zip", moves: { down: "jet", floor: "hop" }, jetTop: 88 });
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
    fireEvent.change(box("Drawing (SVG)"), { target: { value: "<svg></svg>" } });
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(onClose).toHaveBeenCalledTimes(1);
    const ask = screen.getByRole("dialog", { name: "Close without saving?" });
    fireEvent.click(within(ask).getByRole("button", { name: "Close without saving" }));
    expect(onClose).toHaveBeenCalledTimes(2);
  });

  it("indents with Tab in the code box", () => {
    render(<BotEditor start={{ ...STARTER, css: "ab" }} onClose={() => {}} />);
    fireEvent.click(screen.getByRole("tab", { name: "Animations (CSS)" }));
    const css = box("Animations (CSS)");
    css.setSelectionRange(1, 1);
    fireEvent.keyDown(css, { key: "Tab" });
    expect(box("Animations (CSS)").value).toBe("a  b");
  });
});
