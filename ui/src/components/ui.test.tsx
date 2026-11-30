import { act, fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { useStore } from "../store";
import { TabErrorBoundary } from "./TabErrorBoundary";
import { MenuItem, Popover, SubMenu, Toasts, placePopover } from "./ui";

afterEach(() => useStore.setState({ toasts: [] }));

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
  const box = (height: number) => ({ x: 0, y: 0, top: 0, left: 0, right: 240, bottom: height, width: 240, height, toJSON: () => ({}) }) as DOMRect;

  it("is placed again when its entries grow after it opened", () => {
    let observed: ResizeObserverCallback | null = null;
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
    let height = 200;
    const rect = vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(() => box(height));
    Object.assign(window, { innerWidth: 1200, innerHeight: 800 });
    render(
      <Popover x={10} y={500} onClose={() => {}}>
        <span>menu</span>
      </Popover>,
    );
    const panel = screen.getByText("menu").parentElement!;
    expect(panel.style.top).toBe("500px");
    // The foreign keys arrive: 400px now, it would end past the bottom.
    height = 400;
    act(() => observed!([], {} as ResizeObserver));
    expect(panel.style.top).toBe("392px");
    expect(panel.style.overflowY).toBe("");
    // Taller than the window: at the top, capped, and it scrolls.
    height = 900;
    act(() => observed!([], {} as ResizeObserver));
    expect(panel.style.top).toBe("4px");
    expect(panel.style.overflowY).toBe("auto");
    expect(panel.style.maxHeight).toBe("calc(100vh - 12px)");
    rect.mockRestore();
    vi.unstubAllGlobals();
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
    expect(screen.queryByRole("menu", { name: "Copy as" })).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: "Copy as" }));
    expect(screen.getByRole("button", { name: "Copy as" })).toHaveAttribute("aria-expanded", "true");
    // A click inside the submenu is not an outside click: the entry runs.
    await userEvent.click(screen.getByRole("button", { name: "CSV" }));
    expect(onCsv).toHaveBeenCalledOnce();
    expect(onClose).not.toHaveBeenCalled();
    fireEvent.keyDown(screen.getByRole("button", { name: "CSV" }), { key: "Escape" });
    expect(screen.queryByRole("menu", { name: "Copy as" })).not.toBeInTheDocument();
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
