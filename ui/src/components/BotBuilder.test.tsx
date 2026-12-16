import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { readFileSync } from "node:fs";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn(), save: vi.fn() }));

const { api } = await import("../lib/api");
const { useStore } = await import("../store");
const { checkPack } = await import("../lib/botPack");
const { BotPackList } = await import("./BotPacks");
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
});

const open = () => {
  render(
    <>
      <BotPackList />
      <ConfirmDialog />
    </>,
  );
  fireEvent.click(screen.getByRole("button", { name: /Build one/ }));
  return screen.getByRole("dialog", { name: "Build a bot" });
};
const pick = (dialog: HTMLElement, group: string, option: string) =>
  fireEvent.click(within(within(dialog).getByRole("radiogroup", { name: group })).getByRole("radio", { name: option }));
const preview = () => screen.getByTestId("bot-preview");

describe("BotBuilder", () => {
  it("builds a bot from parts with a live preview, and adds it as the session bot", async () => {
    const dialog = open();
    expect(within(dialog).getByRole("radio", { name: "Round" })).toHaveAttribute("aria-checked", "true");
    pick(dialog, "Body", "Ghost");
    pick(dialog, "Extra", "Cat ears");
    pick(dialog, "Colour sets", "Grape");
    fireEvent.change(within(dialog).getByLabelText("Face colour"), { target: { value: "#112233" } });
    fireEvent.change(within(dialog).getByRole("textbox"), { target: { value: "Boo" } });
    fireEvent.change(within(dialog).getByLabelText("Along the floor"), { target: { value: "hop" } });
    await waitFor(() => expect(preview().querySelector("path.body")?.getAttribute("d")).toMatch(/^M22 56a28 28/));
    expect(preview().querySelector("polygon")).toBeTruthy();
    expect(within(dialog).getByRole("button", { name: "Hop" })).toBeTruthy();
    fireEvent.click(within(dialog).getByRole("button", { name: "Add bot" }));
    const [boo] = useStore.getState().botPacks;
    expect(boo).toMatchObject({ id: "boo", name: "Boo", moves: { down: "chute", floor: "hop" } });
    expect(boo.svg).toContain('stop-color="#a78bfa"');
    expect(boo.svg).toContain('fill="#112233"');
    // What was added is what the check keeps: nothing taken out.
    expect(checkPack(boo).removed).toEqual([]);
    expect(useStore.getState().sessionBotLook.character).toBe("custom:boo");
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("gives a new bot its own id next to one of the same name", () => {
    useStore.setState({ botPacks: [{ ...checkPack(EXAMPLE).pack, id: "my-bot" }] });
    const dialog = open();
    fireEvent.click(within(dialog).getByRole("button", { name: "Add bot" }));
    expect(useStore.getState().botPacks.map((p) => p.id)).toEqual(["my-bot", "my-bot-2"]);
  });

  it("names a bot with a blank name My bot, in its id too, and never takes a kept entry's id", () => {
    useStore.setState({ botPackLeftovers: [{ id: "my-bot", format: "databrain-bot", version: 2 }] });
    const dialog = open();
    fireEvent.change(within(dialog).getByLabelText("Name"), { target: { value: "  " } });
    fireEvent.click(within(dialog).getByRole("button", { name: "Add bot" }));
    expect(useStore.getState().botPacks.map((p) => [p.id, p.name])).toEqual([["my-bot-2", "My bot"]]);
  });

  it("puts the jets just under the body", () => {
    const dialog = open();
    pick(dialog, "Body", "Egg");
    fireEvent.click(within(dialog).getByRole("button", { name: "Add bot" }));
    expect(useStore.getState().botPacks[0].jetTop).toBe(91);
  });

  it("asks before closing only after a real change", () => {
    const dialog = open();
    // The part already picked, picked again: nothing changed.
    pick(dialog, "Body", "Round");
    fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("hands the bot to the editor to fine-tune, which asks before it is lost", () => {
    const dialog = open();
    pick(dialog, "Extra", "Top hat");
    fireEvent.click(within(dialog).getByRole("button", { name: /Fine-tune in the editor/ }));
    expect(screen.queryByRole("dialog", { name: "Build a bot" })).toBeNull();
    const editor = screen.getByRole("dialog", { name: "New bot" });
    fireEvent.click(within(editor).getByRole("tab", { name: "Drawing (SVG)" }));
    expect((within(editor).getByRole("textbox", { name: "Drawing (SVG)" }) as HTMLTextAreaElement).value).toContain('<rect class="hat" x="36" y="10" width="28" height="16"');
    expect(within(editor).getByText("Not saved")).toBeTruthy();
    // The moves are on the editor's Simple tab.
    fireEvent.click(within(editor).getByRole("tab", { name: "Simple" }));
    // Its colours are named by its parts there.
    expect(within(editor).getAllByLabelText(/^Colour of .*\bhat\b/).length).toBeGreaterThan(0);
    expect(within(editor).queryByLabelText(/unnamed parts/)).toBeNull();
    expect(within(editor).getByLabelText("Jets at (40–100 %)")).toHaveValue(88);
    fireEvent.click(within(editor).getByRole("button", { name: "Cancel" }));
    expect(screen.getByRole("dialog", { name: "Close without saving?" }).textContent).toContain("My bot isn't added.");
  });

  it("asks before closing with a change, and closes at once without", () => {
    open();
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(screen.queryByRole("dialog")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: /Build one/ }));
    pick(screen.getByRole("dialog", { name: "Build a bot" }), "Mouth", "Grin");
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    fireEvent.click(within(screen.getByRole("dialog", { name: "Close without saving?" })).getByRole("button", { name: "Close without saving" }));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(useStore.getState().botPacks).toEqual([]);
  });

  it("picks every part at random with Surprise me", () => {
    vi.spyOn(Math, "random").mockReturnValue(0.9999);
    const dialog = open();
    fireEvent.click(within(dialog).getByRole("button", { name: /Surprise me/ }));
    for (const [group, option] of [
      ["Body", "Ghost"],
      ["Eyes", "Ovals"],
      ["Mouth", "Cat"],
      ["Extra", "Sprout"],
      ["Animation", "Wiggle"],
      ["Colour sets", "Rose"],
    ])
      expect(within(within(dialog).getByRole("radiogroup", { name: group })).getByRole("radio", { name: option })).toHaveAttribute("aria-checked", "true");
    expect(within(dialog).getByRole("checkbox", { name: "Rosy cheeks" })).not.toBeChecked();
  });

  it("can't start with 20 bots already", () => {
    useStore.setState({ botPacks: Array.from({ length: 20 }, (_, i) => ({ ...checkPack(EXAMPLE).pack, id: `c${i}` })) });
    render(<BotPackList />);
    expect(screen.getByRole("button", { name: /Build one/ })).toBeDisabled();
  });
});
