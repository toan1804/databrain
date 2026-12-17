import { act, fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useStore } from "../store";
import { TabErrorBoundary } from "./TabErrorBoundary";
import { MenuItem, Modal, Popover, SubMenu, Toasts, placePopover } from "./ui";

afterEach(() => useStore.setState({ toasts: [] }));

describe("Modal", () => {
  it("Escape closes the dialog on top only, then the one under it", () => {
    const outer = vi.fn();
    const inner = vi.fn();
    // Settings first, then a dialog opened from it (the order they open in the app).
    const { rerender } = render(
      <Modal title="Settings" onClose={outer}>
        y
      </Modal>,
    );
    rerender(
      <Modal title="Settings" onClose={outer}>
        <Modal title="Add Whiskers" onClose={inner}>
          x
        </Modal>
      </Modal>,
    );
    fireEvent.keyDown(window, { key: "Escape" });
    expect(inner).toHaveBeenCalledTimes(1);
    expect(outer).not.toHaveBeenCalled();
    rerender(
      <Modal title="Settings" onClose={outer}>
        y
      </Modal>,
    );
    fireEvent.keyDown(window, { key: "Escape" });
    expect(outer).toHaveBeenCalledTimes(1);
    expect(inner).toHaveBeenCalledTimes(1);
  });
});

describe("Toasts", () => {
  it("shows errors as alerts and dismisses on click", async () => {
    render(<Toasts />);
    act(() => {
      useStore.getState().toast("Saved", "success");
      useStore.getState().toast("Could not connect", "error");
    });
    expect(screen.getByRole("alert")).toHaveTextContent("Could not connect");
    expect(screen.getByRole("status")).toHaveTextContent("Saved");
    await userEvent.click(screen.getAllByRole("button", { name: "Dismiss" })[1]);
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(screen.getByRole("status")).toBeInTheDocument();
  });
});

describe("TabErrorBoundary", () => {
  it("keeps a crash inside the tab and recovers with Try again", async () => {
    vi.spyOn(console, "error").mockImplementation(() => {});
    let fail = true;
    function Boom() {
      if (fail) throw new Error("bad plan");
      return <p>fine</p>;
    }
    render(
      <TabErrorBoundary label="tab">
        <Boom />
      </TabErrorBoundary>,
    );
    expect(screen.getByText("This tab hit an error")).toBeInTheDocument();
    expect(screen.getByText("bad plan")).toBeInTheDocument();
    fail = false;
    await userEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(screen.getByText("fine")).toBeInTheDocument();
    vi.restoreAllMocks();
  });
});

describe("placePopover", () => {
  it("keeps a menu that fits where it was opened", () => {
    expect(placePopover(100, 200, 240, 300, 1200, 800)).toEqual({ x: 100, y: 200, tall: false });
  });

  it("moves a menu up and left until it fits, never past the top-left corner", () => {
    // Opened near the bottom right: lifted to end 8px above the bottom.
    expect(placePopover(1100, 700, 240, 300, 1200, 800)).toEqual({ x: 952, y: 492, tall: false });
    // Taller than the window: at the top, and it scrolls.
    expect(placePopover(100, 700, 240, 900, 1200, 800)).toEqual({ x: 100, y: 4, tall: true });
  });
});

describe("Popover", () => {
  // jsdom has no layout: each test says how big the panel is.
  let height = 200;
  let width = 240;
  let observed: ResizeObserverCallback | null = null;
  const size = { width: window.innerWidth, height: window.innerHeight };
  const box = () => ({ x: 0, y: 0, top: 0, left: 0, right: width, bottom: height, width, height, toJSON: () => ({}) }) as DOMRect;
  const resized = () => act(() => observed!([], {} as ResizeObserver));
  beforeEach(() => {
    vi.stubGlobal(
      "ResizeObserver",
      class {
        constructor(cb: ResizeObserverCallback) {
          observed = cb;
        }
        observe() {}
        disconnect() {}
      },
    );
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(box);
    Object.assign(window, { innerWidth: 1200, innerHeight: 800 });
  });
  afterEach(() => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
    Object.assign(window, { innerWidth: size.width, innerHeight: size.height });
    height = 200;
    width = 240;
  });
  const menu = (x: number, y: number) => (
    <Popover x={x} y={y} onClose={() => {}}>
      <span>menu</span>
    </Popover>
  );
  const open = (y: number, x = 10) => {
    const r = render(menu(x, y));
    return { panel: screen.getByText("menu").parentElement!, rerender: r.rerender };
  };

  it("is placed again when its entries grow after it opened", () => {
    const { panel } = open(500);
    expect(panel.style.top).toBe("500px");
    // The foreign keys arrive: 400px now, it would end past the bottom.
    height = 400;
    resized();
    expect(panel.style.top).toBe("392px");
    expect(panel.style.overflowY).toBe("");
  });

  it("taller than the window: at the top, capped, and it stays capped", () => {
    const { panel } = open(500);
    // 789px with its 1px borders: just over the 788px that fit.
    height = 789;
    resized();
    expect(panel.style.top).toBe("4px");
    expect(panel.style.overflowY).toBe("auto");
    // The window's height less 12 px (jsdom 31 writes it `calc(-12px + 100vh)`).
    expect(panel.style.maxHeight).toMatch(/^calc\((100vh - 12px|-12px \+ 100vh)\)$/);
    // Capped, it is measured again: the content (scrollHeight) plus the
    // borders is still 789px, so the cap stays (no flicker).
    height = 788;
    Object.defineProperties(panel, { scrollHeight: { value: 787, configurable: true }, offsetHeight: { value: 788, configurable: true }, clientHeight: { value: 786, configurable: true } });
    resized();
    expect(panel.style.overflowY).toBe("auto");
    expect(panel.style.top).toBe("4px");
  });

  it("a pixel's grace once capped: a fractional height measured in whole pixels keeps the cap", () => {
    const { panel } = open(500);
    // 788.25px: over the 788px that fit, so capped.
    height = 788.25;
    resized();
    expect(panel.style.overflowY).toBe("auto");
    // Capped, its whole-pixel measures add up to 788: still capped.
    height = 788;
    Object.defineProperties(panel, { scrollHeight: { value: 786, configurable: true }, offsetHeight: { value: 788, configurable: true }, clientHeight: { value: 786, configurable: true } });
    resized();
    expect(panel.style.overflowY).toBe("auto");
    // Well under the window once its entries shrink: the cap comes off.
    height = 300;
    Object.defineProperties(panel, { scrollHeight: { value: 298, configurable: true }, offsetHeight: { value: 300, configurable: true }, clientHeight: { value: 298, configurable: true } });
    resized();
    expect(panel.style.overflowY).toBe("");
  });

  it("moves left when it grows wider than the room on the right", () => {
    const { panel } = open(100, 900);
    expect(panel.style.left).toBe("900px");
    width = 400;
    resized();
    expect(panel.style.left).toBe("792px");
  });

  it("opened at another point: placed from there, not kept at the higher of the two", () => {
    const { panel, rerender } = open(500);
    height = 400;
    resized();
    expect(panel.style.top).toBe("392px");
    height = 100;
    rerender(menu(10, 600));
    expect(panel.style.top).toBe("600px");
  });

  it("doesn't move back down when it shrinks (a list filtered while typing)", () => {
    const { panel } = open(500);
    height = 400;
    resized();
    expect(panel.style.top).toBe("392px");
    height = 150;
    resized();
    expect(panel.style.top).toBe("392px");
  });
});

describe("SubMenu", () => {
  it("opens on click, runs an entry, and Escape closes only the submenu", async () => {
    const onClose = vi.fn();
    const onCsv = vi.fn();
    render(
      <Popover x={0} y={0} onClose={onClose}>
        <SubMenu label="Copy as">
          <MenuItem label="CSV" onClick={onCsv} />
        </SubMenu>
      </Popover>,
    );
    expect(screen.queryByRole("button", { name: "CSV" })).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: "Copy as" }));
    expect(screen.getByRole("button", { name: "Copy as" })).toHaveAttribute("aria-expanded", "true");
    // A click inside the submenu is not an outside click: the entry runs.
    await userEvent.click(screen.getByRole("button", { name: "CSV" }));
    expect(onCsv).toHaveBeenCalledOnce();
    expect(onClose).not.toHaveBeenCalled();
    fireEvent.keyDown(screen.getByRole("button", { name: "CSV" }), { key: "Escape" });
    expect(screen.queryByRole("button", { name: "CSV" })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Copy as" })).toHaveFocus();
    expect(onClose).not.toHaveBeenCalled();
    // Escape again, outside the submenu: the whole menu closes.
    fireEvent.keyDown(window, { key: "Escape" });
    expect(onClose).toHaveBeenCalledOnce();
  });

  it("opens with → and puts the focus on its first entry", async () => {
    render(
      <Popover x={0} y={0} onClose={() => {}}>
        <SubMenu label="Related rows">
          <MenuItem label="Open referenced customers" onClick={() => {}} />
        </SubMenu>
      </Popover>,
    );
    screen.getByRole("button", { name: "Related rows" }).focus();
    await userEvent.keyboard("{ArrowRight}");
    await vi.waitFor(() => expect(screen.getByRole("button", { name: "Open referenced customers" })).toHaveFocus());
  });
});

describe("SubMenu placement", () => {
  afterEach(() => vi.restoreAllMocks());

  it("stays beside its entry when the menu moves", async () => {
    let entryTop = 300;
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      const r = (top: number, left: number, w: number, h: number) => ({ x: left, y: top, top, left, right: left + w, bottom: top + h, width: w, height: h, toJSON: () => ({}) }) as DOMRect;
      if (this.getAttribute("aria-haspopup") === "true") return r(entryTop, 100, 240, 28);
      if (this.textContent === "CSV") return r(0, 0, 240, 40);
      return r(0, 0, 240, 100);
    });
    render(
      <Popover x={100} y={0} onClose={() => {}}>
        <SubMenu label="Copy as">
          <MenuItem label="CSV" onClick={() => {}} />
        </SubMenu>
      </Popover>,
    );
    await userEvent.click(screen.getByRole("button", { name: "Copy as" }));
    const panel = screen.getByRole("button", { name: "CSV" }).parentElement!;
    expect(panel.style.left).toBe("342px");
    expect(panel.style.top).toBe("295px");
    // The menu is lifted (its entries grew): the entry is higher, the panel follows.
    entryTop = 200;
    const menu = panel.closest<HTMLElement>("[data-popover]")!;
    await act(async () => {
      menu.style.top = "1px";
    });
    await vi.waitFor(() => expect(panel.style.top).toBe("195px"));
  });
});
