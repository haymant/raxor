import React, { useEffect, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";

/**
 * Portal tooltip host (LI 2026-12-26).
 *
 * The old `[data-tooltip]:hover::after` CSS tooltip was clipped
 * invisible inside the ribbon: `.rx-ribbon` has
 * `overflow-x: auto; overflow-y: hidden` (horizontal scroll), and
 * any overflow ancestor clips a positioned pseudo-element no
 * matter its z-index — the tooltip below a ribbon button never
 * painted. The same clipping hit dialog title bars
 * (`overflow: hidden` popups).
 *
 * Fix: one delegated host per RaxorChat. On hover/focus of any
 * `[data-tooltip]` element it renders the tooltip through a
 * portal to `document.body`, `position: fixed`, with a z-index
 * above popup dialogs (60+) and the header overflow menu (210),
 * clamped inside the viewport and flipped above the anchor when
 * there is no room below. Long text wraps instead of running off
 * screen, so the full tooltip is always visible.
 *
 * The native `title` attribute (kept on the same elements as a
 * no-JS / standalone fallback) is stashed and removed while the
 * portal tooltip shows, so the two never double up.
 */

export interface TooltipAnchorRect {
  top: number;
  bottom: number;
  left: number;
  width: number;
}

export interface TooltipPosition {
  left: number;
  top: number;
  placement: "below" | "above";
}

/** Pure placement: centred under the anchor, clamped to the
 *  viewport with an 8px margin, flipped above when the space
 *  below cannot fit the tooltip but the space above can. */
export function computeTooltipPosition(
  anchor: TooltipAnchorRect,
  tip: { width: number; height: number },
  viewport: { width: number; height: number },
  gap = 6,
  margin = 8,
): TooltipPosition {
  const maxLeft = Math.max(margin, viewport.width - margin - tip.width);
  const left = Math.min(
    Math.max(anchor.left + anchor.width / 2 - tip.width / 2, margin),
    maxLeft,
  );
  const belowTop = anchor.bottom + gap;
  const fitsBelow = belowTop + tip.height <= viewport.height - margin;
  const aboveTop = anchor.top - gap - tip.height;
  if (!fitsBelow && aboveTop >= margin) {
    return { left, top: aboveTop, placement: "above" };
  }
  return {
    left,
    top: Math.min(belowTop, Math.max(margin, viewport.height - margin - tip.height)),
    placement: "below",
  };
}

interface ShownTooltip {
  text: string;
  anchor: HTMLElement;
  theme: string | null;
}

const SHOW_DELAY_MS = 250;

export function TooltipHost() {
  const [shown, setShown] = useState<ShownTooltip | null>(null);
  const [pos, setPos] = useState<TooltipPosition | null>(null);
  const tipRef = useRef<HTMLDivElement | null>(null);
  const timer = useRef<number | undefined>(undefined);
  const stashedTitle = useRef<{ el: HTMLElement; title: string } | null>(null);

  useEffect(() => {
    const restoreTitle = () => {
      if (stashedTitle.current) {
        stashedTitle.current.el.setAttribute("title", stashedTitle.current.title);
        stashedTitle.current = null;
      }
    };
    const hide = () => {
      window.clearTimeout(timer.current);
      restoreTitle();
      setShown(null);
      setPos(null);
    };
    const anchorOf = (target: EventTarget | null): HTMLElement | null => {
      if (!(target instanceof Element)) return null;
      const el = target.closest<HTMLElement>("[data-tooltip]");
      if (!el || !el.closest(".rx-root")) return null;
      return el.getAttribute("data-tooltip") ? el : null;
    };
    const schedule = (el: HTMLElement) => {
      window.clearTimeout(timer.current);
      timer.current = window.setTimeout(() => {
        const title = el.getAttribute("title");
        if (title) {
          stashedTitle.current = { el, title };
          el.removeAttribute("title");
        }
        setPos(null);
        setShown({
          text: el.getAttribute("data-tooltip") ?? "",
          anchor: el,
          theme: el.closest("[data-theme]")?.getAttribute("data-theme") ?? null,
        });
      }, SHOW_DELAY_MS);
    };
    const onOver = (e: MouseEvent) => {
      const el = anchorOf(e.target);
      if (el) schedule(el);
    };
    const onOut = (e: MouseEvent) => {
      const el = anchorOf(e.target);
      if (el && !(e.relatedTarget instanceof Node && el.contains(e.relatedTarget))) {
        hide();
      }
    };
    const onFocusIn = (e: FocusEvent) => {
      const el = anchorOf(e.target);
      if (el) schedule(el);
    };
    const onFocusOut = (e: FocusEvent) => {
      if (anchorOf(e.target)) hide();
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") hide();
    };
    document.addEventListener("mouseover", onOver);
    document.addEventListener("mouseout", onOut);
    document.addEventListener("focusin", onFocusIn);
    document.addEventListener("focusout", onFocusOut);
    document.addEventListener("keydown", onKey);
    document.addEventListener("pointerdown", hide, true);
    // Any scroll (ribbon horizontal scroll included) or resize
    // invalidates the fixed position: hide rather than drift.
    document.addEventListener("scroll", hide, true);
    window.addEventListener("resize", hide);
    return () => {
      window.clearTimeout(timer.current);
      restoreTitle();
      document.removeEventListener("mouseover", onOver);
      document.removeEventListener("mouseout", onOut);
      document.removeEventListener("focusin", onFocusIn);
      document.removeEventListener("focusout", onFocusOut);
      document.removeEventListener("keydown", onKey);
      document.removeEventListener("pointerdown", hide, true);
      document.removeEventListener("scroll", hide, true);
      window.removeEventListener("resize", hide);
    };
  }, []);

  // Measure after first paint (hidden until positioned, so it
  // never flashes at the wrong place or clipped).
  useLayoutEffect(() => {
    if (!shown || !tipRef.current) return;
    if (!shown.anchor.isConnected) {
      setShown(null);
      return;
    }
    const rect = shown.anchor.getBoundingClientRect();
    // Ribbon buttons: drop the tooltip below the whole ribbon so
    // it does not cover the group-label strip.
    const ribbon = shown.anchor.closest(".rx-ribbon");
    const anchorRect = ribbon
      ? { top: rect.top, left: rect.left, width: rect.width,
          bottom: ribbon.getBoundingClientRect().bottom }
      : rect;
    const tip = tipRef.current.getBoundingClientRect();
    setPos(computeTooltipPosition(
      anchorRect,
      { width: tip.width, height: tip.height },
      { width: window.innerWidth, height: window.innerHeight },
    ));
  }, [shown]);

  if (!shown) return null;
  return createPortal(
    <div
      ref={tipRef}
      role="tooltip"
      data-slot="rx-tooltip"
      data-placement={pos?.placement ?? "below"}
      className="rx-root rx-tooltip"
      data-theme={shown.theme ?? undefined}
      style={{
        left: pos?.left ?? 0,
        top: pos?.top ?? 0,
        visibility: pos ? "visible" : "hidden",
      }}
    >
      {shown.text}
    </div>,
    document.body,
  );
}
