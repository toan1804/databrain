import { act, render } from "@testing-library/react";
import { useEffect, useState } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useEvent, useLabelsFit } from "./hooks";

describe("useEvent", () => {
  it("is stable across renders and calls the latest function", () => {
    const seen: number[] = [];
    const identities = new Set<unknown>();
    let bump = () => {};
    function Probe() {
      const [n, setN] = useState(0);
      bump = () => setN((x) => x + 1);
      const read = useEvent(() => n);
      identities.add(read);
      // Runs once: the function's identity never changes.
      useEffect(() => {
        seen.push(read());
      }, [read]);
      return <button onClick={() => seen.push(read())}>{n}</button>;
    }
    const { getByRole } = render(<Probe />);
    act(() => bump());
    act(() => bump());
    act(() => getByRole("button").click());
    expect(identities.size).toBe(1);
    expect(seen).toEqual([0, 2]);
  });
});

describe("useLabelsFit", () => {
  // jsdom has no layout: the bar's width is `box`; its content is each
  // child's `data-w` plus its `data-label` while labels show. With
  // `data-overflow` set, `data-inline` children hide and `data-more` ones show.
  let box = 0;
  let resized: (() => void) | null = null;
  beforeEach(() => {
    box = 0;
    resized = null;
    Object.defineProperty(HTMLElement.prototype, "clientWidth", {
      configurable: true,
      get(this: HTMLElement) {
        return this.dataset.testid === "bar" ? box : 0;
      },
    });
    Object.defineProperty(HTMLElement.prototype, "scrollWidth", {
      configurable: true,
      get(this: HTMLElement) {
        if (this.dataset.testid !== "bar") return 0;
        const labels = this.dataset.compact === undefined;
        const more = this.dataset.overflow !== undefined;
        return [...this.children].reduce((sum, c) => {
          const d = (c as HTMLElement).dataset;
          if ((d.more !== undefined && !more) || (d.inline !== undefined && more)) return sum;
          return sum + Number(d.w ?? 0) + (labels ? Number(d.label ?? 0) : 0);
        }, 0);
      },
    });
    vi.stubGlobal(
      "ResizeObserver",
      class {
        constructor(cb: () => void) {
          resized = cb;
        }
        observe() {}
        unobserve() {}
        disconnect() {
          resized = null;
        }
      },
    );
  });
  afterEach(() => {
    // jsdom defines both on Element: dropping ours brings its own back.
    Reflect.deleteProperty(HTMLElement.prototype, "clientWidth");
    Reflect.deleteProperty(HTMLElement.prototype, "scrollWidth");
    vi.unstubAllGlobals();
  });

  function Bar({ buttons }: { buttons: number }) {
    const ref = useLabelsFit<HTMLDivElement>();
    return (
      <div ref={ref} data-testid="bar" className="group">
        {Array.from({ length: buttons }, (_, i) => (
          <button key={i} data-w="30" data-label="50">
            <span className="group-data-compact:hidden">Label {i}</span>
          </button>
        ))}
      </div>
    );
  }
  const compact = (el: HTMLElement) => el.dataset.compact !== undefined;
  const resize = (w: number) =>
    act(() => {
      box = w;
      resized?.();
    });

  it("keeps the labels when they fit, exactly or with room", () => {
    box = 400;
    const { getByTestId, rerender } = render(<Bar buttons={5} />);
    expect(compact(getByTestId("bar"))).toBe(false);
    rerender(<Bar buttons={4} />);
    expect(compact(getByTestId("bar"))).toBe(false);
  });

  it("drops the labels when they don't fit, though the icons alone would", () => {
    box = 399;
    const { getByTestId } = render(<Bar buttons={5} />);
    expect(compact(getByTestId("bar"))).toBe(true);
  });

  it("follows the width both ways: narrower drops them, wider brings them back", () => {
    box = 600;
    const { getByTestId } = render(<Bar buttons={5} />);
    const bar = getByTestId("bar");
    expect(compact(bar)).toBe(false);
    resize(200);
    expect(compact(bar)).toBe(true);
    // Measured with the labels shown, not from the compact width.
    resize(399);
    expect(compact(bar)).toBe(true);
    resize(400);
    expect(compact(bar)).toBe(false);
  });

  it("checks again when a button comes or goes at the same width", () => {
    box = 400;
    const { getByTestId, rerender } = render(<Bar buttons={5} />);
    rerender(<Bar buttons={6} />);
    expect(compact(getByTestId("bar"))).toBe(true);
    rerender(<Bar buttons={5} />);
    expect(compact(getByTestId("bar"))).toBe(false);
  });

  it("keeps its last state while hidden (measures 0)", () => {
    box = 200;
    const { getByTestId } = render(<Bar buttons={5} />);
    const bar = getByTestId("bar");
    expect(compact(bar)).toBe(true);
    resize(0);
    expect(compact(bar)).toBe(true);
    resize(900);
    expect(compact(bar)).toBe(false);
    resize(0);
    expect(compact(bar)).toBe(false);
  });

  it("stops watching once unmounted", () => {
    box = 400;
    const { unmount } = render(<Bar buttons={5} />);
    expect(resized).not.toBeNull();
    unmount();
    expect(resized).toBeNull();
  });

  it("still measures on render without ResizeObserver", () => {
    vi.stubGlobal("ResizeObserver", undefined);
    box = 200;
    const { getByTestId, rerender } = render(<Bar buttons={5} />);
    expect(compact(getByTestId("bar"))).toBe(true);
    box = 400;
    rerender(<Bar buttons={5} />);
    expect(compact(getByTestId("bar"))).toBe(false);
  });

  const STAGES = ["compact", "overflow"] as const;
  /** Two buttons that stay, three that go into More, and More (80 px a button with its label, 30 without). */
  function Staged() {
    const ref = useLabelsFit<HTMLDivElement>(STAGES);
    return (
      <div ref={ref} data-testid="bar" className="group">
        <button data-w="30" data-label="50" />
        <button data-w="30" data-label="50" />
        {[0, 1, 2].map((i) => (
          <button key={i} data-inline data-w="30" data-label="50" />
        ))}
        <button data-more data-w="30" />
      </div>
    );
  }
  const stages = (el: HTMLElement) => STAGES.filter((s) => el.dataset[s] !== undefined);

  it("takes the stages one after the other, each only while the content still doesn't fit", () => {
    box = 400;
    const { getByTestId } = render(<Staged />);
    const bar = getByTestId("bar");
    expect(stages(bar)).toEqual([]);
    resize(399);
    expect(stages(bar)).toEqual(["compact"]);
    resize(150);
    expect(stages(bar)).toEqual(["compact"]);
    resize(149);
    expect(stages(bar)).toEqual(["compact", "overflow"]);
    // Still too narrow: the last stage stays (the row scrolls).
    resize(60);
    expect(stages(bar)).toEqual(["compact", "overflow"]);
  });

  it("starts again from none on each check: wider brings every stage back", () => {
    box = 100;
    const { getByTestId } = render(<Staged />);
    const bar = getByTestId("bar");
    expect(stages(bar)).toEqual(["compact", "overflow"]);
    resize(200);
    expect(stages(bar)).toEqual(["compact"]);
    resize(400);
    expect(stages(bar)).toEqual([]);
  });
});
