import { useEffect, useId, useLayoutEffect, useRef, useState, type KeyboardEvent as ReactKeyboardEvent, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { AlertTriangle, CheckCircle2, ChevronDown, ChevronRight, Info, X, XCircle } from "lucide-react";
import { useStore } from "../store";
import { comboMatches, placeComboList } from "../lib/util";

const FOCUSABLE = 'a[href], button:not([disabled]), input:not([disabled]):not([type="hidden"]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"]), [contenteditable]:not([contenteditable="false"])';

/** Tab and Shift+Tab cycle inside `root` (a dialog), never out of it. */
export function trapTab(e: ReactKeyboardEvent, root: HTMLElement | null) {
  if (e.key !== "Tab" || !root) return;
  const items = Array.from(root.querySelectorAll<HTMLElement>(FOCUSABLE)).filter((el) => !el.closest("[inert], [aria-hidden='true']"));
  if (items.length === 0) {
    e.preventDefault();
    return;
  }
  const first = items[0];
  const last = items[items.length - 1];
  const at = document.activeElement;
  if (e.shiftKey && (at === first || !root.contains(at))) {
    e.preventDefault();
    last.focus();
  } else if (!e.shiftKey && (at === last || !root.contains(at))) {
    e.preventDefault();
    first.focus();
  }
}

/** The dialogs open now, the last on top. */
const openModals: object[] = [];

export function Modal({
  title,
  onClose,
  children,
  footer,
  width = 520,
}: {
  title: ReactNode;
  onClose: () => void;
  children: ReactNode;
  footer?: ReactNode;
  width?: number;
}) {
  const ref = useRef<HTMLDivElement>(null);
  const titleId = useId();
  // Latest onClose without re-running the effects: callers pass a new
  // function on every render, which used to re-focus the first field on each
  // keystroke (typing in a search box lost the cursor).
  const closeRef = useRef(onClose);
  closeRef.current = onClose;
  useEffect(() => {
    // Escape closes the dialog on top only (one opened from Settings closes, Settings stays).
    const me = {};
    openModals.push(me);
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        if (openModals[openModals.length - 1] !== me) return;
        // An open suggestion list (ComboInput) closes first, not the dialog.
        const t = e.target as HTMLElement | null;
        if (t?.getAttribute?.("role") === "combobox" && t.getAttribute("aria-expanded") === "true") return;
        e.stopPropagation();
        closeRef.current();
      }
    };
    window.addEventListener("keydown", onKey, true);
    return () => {
      window.removeEventListener("keydown", onKey, true);
      openModals.splice(openModals.indexOf(me), 1);
    };
  }, []);
  // Focus once when opened: an autoFocus field, else the first field in the body.
  // Closing gives focus back to what had it (the button that opened the dialog).
  useEffect(() => {
    const root = ref.current;
    const before = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    if (root && !root.contains(document.activeElement)) {
      // In this order: one selector list would return whichever comes first in the
      // document, i.e. the header's Close button.
      const first = ["[autofocus]", ".modal-body input, .modal-body select, .modal-body textarea", "input, select, textarea", "button"]
        .map((q) => root.querySelector<HTMLElement>(q))
        .find((el) => el);
      first?.focus();
    }
    return () => {
      if (before?.isConnected) before.focus();
    };
  }, []);

  return createPortal(
    <div
      className="fixed inset-0 z-50 flex items-start justify-center bg-black/40 pt-[10vh] backdrop-blur-[2px]"
      onMouseDown={(e) => e.target === e.currentTarget && onClose()}
    >
      <div
        ref={ref}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        onKeyDown={(e) => trapTab(e, ref.current)}
        className="flex max-h-[80vh] flex-col rounded-xl border border-line bg-panel shadow-2xl"
        style={{ width }}
      >
        <div className="flex items-center justify-between border-b border-line px-4 py-3">
          <div id={titleId} className="text-[14px] font-semibold">
            {title}
          </div>
          <button className="icon-btn" onClick={onClose} aria-label="Close">
            <X size={15} />
          </button>
        </div>
        <div className="modal-body min-h-0 flex-1 overflow-auto p-4">{children}</div>
        {footer && (
          <div className="flex items-center justify-end gap-2 border-t border-line px-4 py-3">
            {footer}
          </div>
        )}
      </div>
    </div>,
    document.body,
  );
}

/** Margin kept between a popover and the window's edges. */
const EDGE = 8;

/**
 * Where a panel of `width` × `height` opened at (`x`, `y`) fits in a window
 * of `vw` × `vh`: moved left or up as far as needed, never past the top-left
 * corner. `tall`: it is taller than the window (it scrolls).
 */
export function placePopover(x: number, y: number, width: number, height: number, vw: number, vh: number, capped = false) {
  return {
    x: Math.max(4, Math.min(x, vw - width - EDGE)),
    y: Math.max(4, Math.min(y, vh - height - EDGE)),
    // Already capped, measured in whole pixels where the uncapped height had
    // a fraction (788.25 reads 788): a pixel's grace keeps it from flickering.
    tall: height > vh - 4 - EDGE - (capped ? 1 : 0),
  };
}

/**
 * Floating panel anchored to a screen point; closes on outside click / Escape.
 * Placed again whenever its size changes (entries that load after it opens)
 * or the window is resized; taller than the window, it scrolls.
 */
export function Popover({
  x,
  y,
  onClose,
  children,
  className = "",
}: {
  x: number;
  y: number;
  onClose: () => void;
  children: ReactNode;
  className?: string;
}) {
  const ref = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState({ x, y, tall: false });
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    let placed = false;
    const place = () => {
      // Capped by us (taller than the window): its natural height is the
      // content's plus the border, which `scrollHeight` leaves out (measured
      // without the border it would fit, lose the cap, and flicker).
      const r = el.getBoundingClientRect();
      const capped = !!el.style.maxHeight;
      const height = capped ? el.scrollHeight + el.offsetHeight - el.clientHeight : r.height;
      const next = placePopover(x, y, r.width, height, window.innerWidth, window.innerHeight, capped);
      const first = !placed;
      placed = true;
      setPos((p) => {
        // Once placed, only up or left: a list that shrinks while the user
        // types in the popover's field doesn't pull it back under the caret.
        const n = first ? next : { ...next, x: Math.min(p.x, next.x), y: Math.min(p.y, next.y) };
        return p.x === n.x && p.y === n.y && p.tall === n.tall ? p : n;
      });
    };
    place();
    const ro = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(place);
    ro?.observe(el);
    window.addEventListener("resize", place);
    return () => {
      ro?.disconnect();
      window.removeEventListener("resize", place);
    };
  }, [x, y]);
  useEffect(() => {
    const onDown = (e: MouseEvent) => {
      if (ref.current && !ref.current.contains(e.target as Node)) onClose();
    };
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && onClose();
    const t = setTimeout(() => window.addEventListener("mousedown", onDown), 0);
    window.addEventListener("keydown", onKey);
    return () => {
      clearTimeout(t);
      window.removeEventListener("mousedown", onDown);
      window.removeEventListener("keydown", onKey);
    };
  }, [onClose]);
  return createPortal(
    <div
      ref={ref}
      data-popover
      className={`fixed z-50 rounded-lg border border-line bg-panel p-1 shadow-xl ${className}`}
      style={{ left: pos.x, top: pos.y, ...(pos.tall ? { maxHeight: `calc(100vh - ${4 + EDGE}px)`, overflowY: "auto" as const } : {}) }}
    >
      {children}
    </div>,
    document.body,
  );
}

/**
 * Menu entry that opens more entries beside the menu: on hover, on click, or
 * with → (← or Escape closes). Its panel is a child of the menu, so a click
 * in it is not an outside click; it is placed to the right of the entry, or
 * to the left where the window ends.
 */
export function SubMenu({ icon, label, hint, children }: { icon?: ReactNode; label: string; hint?: string; children: ReactNode }) {
  const [open, setOpen] = useState(false);
  const [pos, setPos] = useState<{ x: number; y: number } | null>(null);
  const btn = useRef<HTMLButtonElement>(null);
  const panel = useRef<HTMLDivElement>(null);
  const closing = useRef<ReturnType<typeof setTimeout>>(undefined);
  const id = useId();
  useEffect(() => () => clearTimeout(closing.current), []);
  useLayoutEffect(() => {
    if (!open) {
      setPos(null);
      return;
    }
    const place = () => {
      const b = btn.current?.getBoundingClientRect();
      const p = panel.current?.getBoundingClientRect();
      if (!b || !p) return;
      const right = b.right + 2;
      const x = right + p.width <= window.innerWidth - EDGE ? right : Math.max(4, b.left - p.width - 2);
      const y = placePopover(0, b.top - 5, 0, p.height, window.innerWidth, window.innerHeight).y;
      setPos((q) => (q?.x === x && q.y === y ? q : { x, y }));
    };
    place();
    // Beside its entry while the menu moves (entries arriving), resizes or
    // scrolls, the window is resized, and while its own entries change.
    const menu = btn.current?.closest("[data-popover]");
    const moved = typeof MutationObserver === "undefined" || !menu ? null : new MutationObserver(place);
    if (menu) moved?.observe(menu, { attributes: true, attributeFilter: ["style"] });
    const ro = typeof ResizeObserver === "undefined" || !panel.current ? null : new ResizeObserver(place);
    if (panel.current) ro?.observe(panel.current);
    if (menu) ro?.observe(menu);
    window.addEventListener("resize", place);
    window.addEventListener("scroll", place, true);
    return () => {
      moved?.disconnect();
      ro?.disconnect();
      window.removeEventListener("resize", place);
      window.removeEventListener("scroll", place, true);
    };
  }, [open]);
  const show = () => {
    clearTimeout(closing.current);
    setOpen(true);
  };
  // A moment's grace: the pointer crosses the gap to the panel.
  const hide = () => {
    clearTimeout(closing.current);
    closing.current = setTimeout(() => setOpen(false), 150);
  };
  const focusFirst = () => requestAnimationFrame(() => panel.current?.querySelector<HTMLElement>("button:not([disabled])")?.focus());
  return (
    <div onMouseEnter={show} onMouseLeave={hide}>
      <button
        ref={btn}
        type="button"
        aria-haspopup="true"
        aria-expanded={open}
        aria-controls={open ? id : undefined}
        onClick={() => (show(), focusFirst())}
        onKeyDown={(e) => {
          if (e.key === "ArrowRight") {
            e.preventDefault();
            show();
            focusFirst();
          }
        }}
        className={`flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-[13px] text-fg hover:bg-hover ${open ? "bg-hover" : ""}`}
      >
        <span className="flex w-4 justify-center text-muted">{icon}</span>
        <span className="flex-1">{label}</span>
        {hint && <span className="text-[11px] text-muted">{hint}</span>}
        <ChevronRight size={13} className="text-muted" aria-hidden />
      </button>
      {open && (
        <div
          ref={panel}
          id={id}
          className="fixed z-50 w-60 rounded-lg border border-line bg-panel p-1 shadow-xl"
          style={pos ? { left: pos.x, top: pos.y, maxHeight: `calc(100vh - ${4 + EDGE}px)`, overflowY: "auto" } : { left: 0, top: 0, visibility: "hidden" }}
          onKeyDown={(e) => {
            if (e.key === "ArrowLeft" || e.key === "Escape") {
              // Escape closes only this panel, not the whole menu.
              e.preventDefault();
              e.stopPropagation();
              e.nativeEvent.stopImmediatePropagation();
              setOpen(false);
              btn.current?.focus();
            }
          }}
        >
          {children}
        </div>
      )}
    </div>
  );
}

export function MenuItem({
  icon,
  label,
  hint,
  onClick,
  danger,
  disabled,
}: {
  icon?: ReactNode;
  label: string;
  hint?: string;
  onClick: () => void;
  danger?: boolean;
  disabled?: boolean;
}) {
  return (
    <button
      disabled={disabled}
      onClick={onClick}
      className={`flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-[13px] hover:bg-hover disabled:opacity-40 ${
        danger ? "text-danger" : "text-fg"
      }`}
    >
      <span className="flex w-4 justify-center text-muted">{icon}</span>
      <span className="flex-1">{label}</span>
      {hint && <span className="text-[11px] text-muted">{hint}</span>}
    </button>
  );
}

export function MenuSeparator() {
  return <div className="my-1 h-px bg-line" />;
}

/**
 * Text input with a themed list of suggestions (replaces `<datalist>`, whose
 * native popup in the macOS WebView ignores the app theme: dark text on a
 * dark list once the field has a value). Free text is still allowed.
 */
export function ComboInput({
  value,
  options,
  onChange,
  className = "",
  listMinWidth = 220,
  ...rest
}: {
  value: string;
  options: string[];
  onChange: (v: string) => void;
  className?: string;
  listMinWidth?: number;
  placeholder?: string;
  "aria-label"?: string;
  id?: string;
  disabled?: boolean;
}) {
  const ref = useRef<HTMLInputElement>(null);
  const listRef = useRef<HTMLUListElement>(null);
  const [open, setOpen] = useState(false);
  const [active, setActive] = useState(-1);
  const [pos, setPos] = useState<{ left: number; top?: number; bottom?: number; width: number; maxHeight: number } | null>(null);
  const items = open ? comboMatches(options, value) : [];
  const listId = useRef(`combo-${Math.random().toString(36).slice(2)}`).current;
  const shown = open && items.length > 0;

  // Place the list under the field, or above it when there is no room below (AI panel footer).
  useLayoutEffect(() => {
    if (!shown || !ref.current) return;
    const place = () => {
      const r = ref.current!.getBoundingClientRect();
      setPos(placeComboList(r, { width: window.innerWidth, height: window.innerHeight }, listMinWidth));
    };
    place();
    window.addEventListener("resize", place);
    window.addEventListener("scroll", place, true);
    return () => {
      window.removeEventListener("resize", place);
      window.removeEventListener("scroll", place, true);
    };
  }, [shown, listMinWidth]);
  useEffect(() => {
    if (active >= 0) listRef.current?.children[active]?.scrollIntoView({ block: "nearest" });
  }, [active]);

  const pick = (v: string) => {
    onChange(v);
    setOpen(false);
    setActive(-1);
  };

  return (
    <>
      <input
        {...rest}
        ref={ref}
        className={className}
        value={value}
        role="combobox"
        aria-autocomplete="list"
        aria-expanded={shown}
        aria-controls={listId}
        aria-activedescendant={shown && active >= 0 ? `${listId}-${active}` : undefined}
        autoComplete="off"
        spellCheck={false}
        onChange={(e) => {
          onChange(e.target.value);
          setOpen(true);
          setActive(-1);
        }}
        onFocus={() => setOpen(true)}
        onClick={() => setOpen(true)}
        onBlur={() => setOpen(false)}
        onKeyDown={(e) => {
          if (e.key === "ArrowDown" || e.key === "ArrowUp") {
            e.preventDefault();
            if (!shown) return setOpen(true);
            const n = items.length;
            setActive((a) => (e.key === "ArrowDown" ? (a + 1) % n : a <= 0 ? n - 1 : a - 1));
          } else if (e.key === "Enter" && shown && active >= 0) {
            e.preventDefault();
            pick(items[active]);
          } else if (e.key === "Escape" && shown) {
            // Close the list only, not the dialog around it.
            e.preventDefault();
            e.stopPropagation();
            setOpen(false);
          }
        }}
      />
      {shown &&
        pos &&
        createPortal(
          <ul
            ref={listRef}
            id={listId}
            role="listbox"
            className="fixed z-[70] overflow-auto rounded-md border border-line bg-panel py-0.5 text-fg shadow-lg"
            style={{ left: pos.left, top: pos.top, bottom: pos.bottom, width: pos.width, maxHeight: pos.maxHeight }}
          >
            {items.map((o, i) => (
              <li
                key={o}
                id={`${listId}-${i}`}
                role="option"
                aria-selected={i === active}
                className={`cursor-pointer truncate px-2 py-1 font-mono text-[11.5px] ${i === active ? "bg-hover" : ""} ${o === value ? "text-accent" : ""}`}
                title={o}
                // mousedown, so the field doesn't blur (and close the list) first
                onMouseDown={(e) => {
                  e.preventDefault();
                  pick(o);
                }}
                onMouseEnter={() => setActive(i)}
              >
                {o}
              </li>
            ))}
          </ul>,
          document.body,
        )}
    </>
  );
}

/** A button that opens a list attached to it, like ComboInput's: under the
 *  button, or above it when there is no room below (the AI panel footer),
 *  never covering it. Single choice; ↑/↓, Enter, Esc, type to filter. */
export function ListPicker({
  value,
  options,
  onChange,
  className = "",
  listMinWidth = 200,
  placeholder = "Choose…",
  "aria-label": ariaLabel,
}: {
  value: string | null;
  options: { value: string; label: string; hint?: string }[];
  onChange: (v: string) => void;
  className?: string;
  listMinWidth?: number;
  placeholder?: string;
  "aria-label"?: string;
}) {
  const btn = useRef<HTMLButtonElement>(null);
  const listRef = useRef<HTMLUListElement>(null);
  const [open, setOpen] = useState(false);
  const [filter, setFilter] = useState("");
  const [active, setActive] = useState(0);
  const [pos, setPos] = useState<ReturnType<typeof placeComboList> | null>(null);
  const listId = useRef(`picker-${Math.random().toString(36).slice(2)}`).current;
  const q = filter.trim().toLowerCase();
  const items = q ? options.filter((o) => o.label.toLowerCase().includes(q) || o.hint?.toLowerCase().includes(q)) : options;
  const current = options.find((o) => o.value === value);
  const close = (focus = true) => {
    setOpen(false);
    setFilter("");
    if (focus) btn.current?.focus();
  };
  const show = () => {
    setActive(Math.max(0, options.findIndex((o) => o.value === value)));
    setOpen(true);
  };
  const pick = (v: string) => {
    onChange(v);
    close();
  };

  useLayoutEffect(() => {
    if (!open || !btn.current) return;
    const place = () => setPos(placeComboList(btn.current!.getBoundingClientRect(), { width: window.innerWidth, height: window.innerHeight }, listMinWidth));
    place();
    window.addEventListener("resize", place);
    window.addEventListener("scroll", place, true);
    return () => {
      window.removeEventListener("resize", place);
      window.removeEventListener("scroll", place, true);
    };
  }, [open, listMinWidth]);
  useEffect(() => {
    if (!open) return;
    const onDown = (e: MouseEvent) => {
      if (!listRef.current?.contains(e.target as Node) && !btn.current?.contains(e.target as Node)) close(false);
    };
    window.addEventListener("mousedown", onDown);
    return () => window.removeEventListener("mousedown", onDown);
  }, [open]);
  useEffect(() => {
    if (open) listRef.current?.children[active]?.scrollIntoView({ block: "nearest" });
  }, [active, open]);

  return (
    <>
      <button
        ref={btn}
        type="button"
        className={`flex items-center gap-1 text-left ${className}`}
        role="combobox"
        aria-label={ariaLabel}
        aria-haspopup="listbox"
        aria-expanded={open}
        aria-controls={listId}
        aria-activedescendant={open && items[active] ? `${listId}-${active}` : undefined}
        title={current?.label}
        onClick={() => (open ? close() : show())}
        onKeyDown={(e) => {
          if (!open) {
            if (e.key === "ArrowDown" || e.key === "ArrowUp" || e.key === "Enter" || e.key === " ") {
              e.preventDefault();
              show();
            }
            return;
          }
          const n = items.length;
          if (e.key === "ArrowDown" || e.key === "ArrowUp") {
            e.preventDefault();
            if (n) setActive((a) => (e.key === "ArrowDown" ? (a + 1) % n : a <= 0 ? n - 1 : a - 1));
          } else if (e.key === "Enter") {
            e.preventDefault();
            if (items[active]) pick(items[active].value);
          } else if (e.key === "Escape") {
            e.preventDefault();
            e.stopPropagation();
            close();
          } else if (e.key === "Backspace") {
            setFilter((f) => f.slice(0, -1));
            setActive(0);
          } else if (e.key.length === 1 && !e.metaKey && !e.ctrlKey) {
            setFilter((f) => f + e.key);
            setActive(0);
          }
        }}
      >
        <span className={`min-w-0 flex-1 truncate ${current ? "" : "text-muted"}`}>{current?.label ?? placeholder}</span>
        <ChevronDown size={10} className={`shrink-0 text-muted transition-transform ${open ? "rotate-180" : ""}`} />
      </button>
      {open &&
        pos &&
        createPortal(
          <ul
            ref={listRef}
            id={listId}
            role="listbox"
            aria-label={ariaLabel}
            className="fixed z-[70] overflow-auto rounded-md border border-line bg-panel py-0.5 text-fg shadow-lg"
            style={{ left: pos.left, top: pos.top, bottom: pos.bottom, width: pos.width, maxHeight: pos.maxHeight }}
          >
            {filter && <li className="px-2 py-0.5 text-[10.5px] text-muted">Filter: {filter}</li>}
            {items.length === 0 && <li className="px-2 py-1 text-[11.5px] text-muted">No match</li>}
            {items.map((o, i) => (
              <li
                key={o.value}
                id={`${listId}-${i}`}
                role="option"
                aria-selected={o.value === value}
                className={`flex cursor-pointer items-center gap-2 px-2 py-1 text-[11.5px] ${i === active ? "bg-hover" : ""} ${o.value === value ? "text-accent" : ""}`}
                title={o.label}
                // mousedown, so the button doesn't lose focus (and close the list) first
                onMouseDown={(e) => {
                  e.preventDefault();
                  pick(o.value);
                }}
                onMouseEnter={() => setActive(i)}
              >
                <span className="min-w-0 flex-1 truncate">{o.label}</span>
                {o.hint && <span className="shrink-0 text-[10px] text-muted">{o.hint}</span>}
              </li>
            ))}
          </ul>,
          document.body,
        )}
    </>
  );
}

/** The toasts' column in the window's bottom-right corner (px): its width, and its distance from the edges. */
export const TOAST_WIDTH = 360;
export const TOAST_MARGIN = 16;

/**
 * Messages in the window's bottom-right corner. The session bot sits there
 * too: while it does, it sets `--bot-avoid` (SessionBot.tsx) and the
 * toasts keep to its left.
 */
export function Toasts() {
  const toasts = useStore((s) => s.toasts);
  const dismiss = useStore((s) => s.dismissToast);
  return (
    <div
      className="pointer-events-none fixed z-[60] flex flex-col gap-2 transition-[right] duration-200"
      style={{ bottom: TOAST_MARGIN, right: `var(--bot-avoid, ${TOAST_MARGIN}px)`, width: TOAST_WIDTH }}
      aria-live="polite"
    >
      {toasts.map((t) => (
        <div
          key={t.id}
          role={t.kind === "error" ? "alert" : "status"}
          className="pointer-events-auto flex items-start gap-2 rounded-lg border border-line bg-panel px-3 py-2.5 shadow-lg"
        >
          {t.kind === "error" ? (
            <XCircle size={16} className="mt-px shrink-0 text-danger" />
          ) : t.kind === "success" ? (
            <CheckCircle2 size={16} className="mt-px shrink-0 text-success" />
          ) : (
            <Info size={16} className="mt-px shrink-0 text-accent" />
          )}
          <div className="flex-1 whitespace-pre-wrap break-words text-[12.5px]">{t.message}</div>
          <button className="text-muted hover:text-fg" onClick={() => dismiss(t.id)} aria-label="Dismiss">
            <X size={14} />
          </button>
        </div>
      ))}
    </div>
  );
}

export function ConfirmDialog() {
  const confirm = useStore((s) => s.confirm);
  const dismiss = () => useStore.getState().askConfirm(null);
  const close = () => {
    dismiss();
    confirm?.onCancel?.();
  };
  if (!confirm) return null;
  return (
    <Modal
      title={
        <span className="flex items-center gap-2">
          <AlertTriangle size={16} className="text-warning" />
          {confirm.title}
        </span>
      }
      onClose={close}
      footer={
        <>
          <button className="btn-ghost" onClick={close}>
            Cancel
          </button>
          {confirm.alt && (
            <button
              className="btn-danger"
              onClick={() => {
                dismiss();
                confirm.alt!.onConfirm();
              }}
            >
              {confirm.alt.label}
            </button>
          )}
          <button
            className="btn-danger"
            onClick={() => {
              dismiss();
              confirm.onConfirm();
            }}
          >
            {confirm.confirmLabel}
          </button>
        </>
      }
    >
      <ul className="list-disc space-y-1.5 pl-5 text-[13px]">
        {confirm.reasons.map((r, i) => (
          <li key={i}>{r}</li>
        ))}
      </ul>
    </Modal>
  );
}

export function EnvBadge({ env }: { env: string }) {
  if (env === "none") return null;
  const cls =
    env === "prod"
      ? "bg-danger/15 text-danger"
      : env === "staging"
        ? "bg-warning/15 text-warning"
        : "bg-success/15 text-success";
  return (
    <span className={`rounded px-1 py-px text-[9.5px] font-semibold uppercase tracking-wide ${cls}`}>
      {env}
    </span>
  );
}

export function ConnDot({ color, connected }: { color?: string | null; connected?: boolean }) {
  return (
    <span
      className="inline-block h-2 w-2 shrink-0 rounded-full"
      style={{
        background: color || "var(--muted)",
        boxShadow: connected ? `0 0 0 2px color-mix(in srgb, ${color || "var(--success)"} 30%, transparent)` : undefined,
      }}
    />
  );
}
