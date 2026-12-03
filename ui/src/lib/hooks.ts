import { useCallback, useLayoutEffect, useRef, type RefObject } from "react";

/**
 * A stable function that always calls the latest `fn` (React's planned
 * `useEffectEvent`). For effects that should re-run when a key changes but
 * read everything else fresh: list the key in the deps, call this inside.
 * Don't call it during render.
 */
export function useEvent<A extends unknown[], R>(fn: (...args: A) => R): (...args: A) => R {
  const ref = useRef(fn);
  useLayoutEffect(() => {
    ref.current = fn;
  });
  return useCallback((...args: A) => ref.current(...args), []);
}

/** Within this many pixels of the bottom counts as "at the bottom". */
export const STICK_SLOP_PX = 40;

/**
 * Keep a scroll container at the bottom as content grows (a chat), but only
 * while the user is there: scrolling up to read stops it, scrolling back
 * down (or `pin()`, e.g. on sending a message) starts it again.
 * `content` is what grows (the chat's items).
 */
export function useStickToBottom(ref: RefObject<HTMLElement | null>, content: unknown): { pin: () => void; onScroll: () => void } {
  const pinned = useRef(true);
  const onScroll = useCallback(() => {
    const el = ref.current;
    if (el) pinned.current = el.scrollHeight - el.scrollTop - el.clientHeight <= STICK_SLOP_PX;
  }, [ref]);
  const pin = useCallback(() => {
    pinned.current = true;
    const el = ref.current;
    el?.scrollTo({ top: el.scrollHeight });
  }, [ref]);
  useLayoutEffect(() => {
    const el = ref.current;
    if (el && pinned.current) el.scrollTo({ top: el.scrollHeight });
  }, [ref, content]);
  return { pin, onScroll };
}

/** The one stage of a toolbar that only drops its labels. */
const LABELS_ONLY = ["compact"] as const;

/**
 * Labels drop first (`data-compact`); then names and titles that keep a
 * minimum width while labels show give it up (`data-tight`, e.g.
 * `min-w-16 group-data-tight:min-w-0`).
 */
export const LABELS_THEN_NAMES = ["compact", "tight"] as const;

/**
 * Drop a toolbar's button labels only when they don't fit. The returned ref
 * goes on the toolbar (with the `group` class); labels hide with
 * `group-data-compact:hidden`. Each check shows the labels, measures, and sets
 * `data-compact` if the content is then wider than the toolbar, all before the
 * browser paints. A width breakpoint goes stale as buttons are added (Keep and
 * Compare made the result toolbar wider than its old one); measuring doesn't.
 * Checks again on resize and after every render (a button may have come or
 * gone). A hidden tab (display: none) measures 0 and keeps its last state.
 * A child that changes the row on its own (its own store subscription) isn't
 * seen: read that state in the host and pass it down. Each check lays the row
 * out up to once per stage, so a host that renders on every keystroke keeps
 * its toolbar in a memoized child.
 *
 * `stages` are the steps taken one after the other while the content
 * doesn't fit (by default only `compact`), each kept with those before it: `["compact",
 * "overflow"]` sets `data-compact`, then also `data-overflow` (e.g. buttons
 * moving into a More menu). Each check starts again from none. A list of
 * fixed names: pass a module constant, so the ref stays the same.
 */
export function useLabelsFit<T extends HTMLElement>(stages: readonly string[] = LABELS_ONLY): (el: T | null) => void {
  const node = useRef<T | null>(null);
  const ro = useRef<ResizeObserver | null>(null);
  const check = useCallback(() => {
    const el = node.current;
    if (!el || el.clientWidth === 0) return;
    for (const s of stages) delete el.dataset[s];
    for (const s of stages) {
      if (el.scrollWidth <= el.clientWidth) break;
      el.dataset[s] = "";
    }
  }, [stages]);
  const ref = useCallback(
    (el: T | null) => {
      ro.current?.disconnect();
      ro.current = null;
      node.current = el;
      if (!el) return;
      check();
      if (typeof ResizeObserver === "undefined") return;
      ro.current = new ResizeObserver(check);
      ro.current.observe(el);
    },
    [check],
  );
  useLayoutEffect(check);
  return ref;
}
