import React, { useEffect, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { Info } from "lucide-react";
import { computeTooltipPosition, type TooltipPosition } from "./tooltip";

/**
 * Info-icon convention (LI 2026-12-28): explanations needed once
 * live behind a consistent Info icon immediately right of the
 * heading/label; labels, status, errors and empty-state next
 * actions stay visible. Hover/focus previews, click pins the
 * popover (touch + long text), Escape/outside click closes.
 * Portal + fixed positioning so dialog/dock overflow never clips
 * it (same lesson as TooltipHost).
 */
export function InfoTip({ label, children }: {
  label: string;
  children: React.ReactNode;
}) {
  const [open, setOpen] = useState(false);
  const [pinned, setPinned] = useState(false);
  const [pos, setPos] = useState<TooltipPosition | null>(null);
  const btnRef = useRef<HTMLButtonElement | null>(null);
  const popRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") { e.stopPropagation(); setOpen(false); setPinned(false); }
    };
    const onDown = (e: PointerEvent) => {
      const t = e.target as Node;
      if (!btnRef.current?.contains(t) && !popRef.current?.contains(t)) {
        setOpen(false); setPinned(false);
      }
    };
    document.addEventListener("keydown", onKey, true);
    document.addEventListener("pointerdown", onDown, true);
    return () => {
      document.removeEventListener("keydown", onKey, true);
      document.removeEventListener("pointerdown", onDown, true);
    };
  }, [open]);

  useLayoutEffect(() => {
    if (!open || !btnRef.current || !popRef.current) return;
    const rect = btnRef.current.getBoundingClientRect();
    const pop = popRef.current.getBoundingClientRect();
    setPos(computeTooltipPosition(
      rect, { width: pop.width, height: pop.height },
      { width: window.innerWidth, height: window.innerHeight }, 6, 8,
    ));
  }, [open]);

  const theme = btnRef.current?.closest("[data-theme]")
    ?.getAttribute("data-theme") ?? undefined;
  return (
    <span className="rx-info-tip">
      <button
        ref={btnRef}
        type="button"
        className="rx-info-btn"
        data-slot="rx-info-btn"
        aria-label={`About ${label}`}
        aria-expanded={open}
        onMouseEnter={() => setOpen(true)}
        onMouseLeave={() => { if (!pinned) setOpen(false); }}
        onFocus={() => setOpen(true)}
        onBlur={() => { if (!pinned) setOpen(false); }}
        onClick={(e) => {
          e.preventDefault(); e.stopPropagation();
          if (pinned) { setPinned(false); setOpen(false); }
          else { setPinned(true); setOpen(true); }
        }}
      >
        <Info size={14} aria-hidden />
      </button>
      {open ? createPortal(
        <div
          ref={popRef}
          role="note"
          data-slot="rx-info-popover"
          data-placement={pos?.placement ?? "below"}
          className="rx-root rx-info-popover"
          data-theme={theme}
          style={{
            left: pos?.left ?? 0, top: pos?.top ?? 0,
            visibility: pos ? "visible" : "hidden",
          }}
        >
          {children}
        </div>,
        document.body,
      ) : null}
    </span>
  );
}

/** Section title per assistant-ui element 150 (Software purchase):
 *  small semibold title, muted, with optional info icon right. */
export function SectionTitle({ title, info, as: Tag = "h3" }: {
  title: React.ReactNode;
  info?: React.ReactNode;
  as?: "h2" | "h3" | "h4";
}) {
  return (
    <Tag className="rx-section-title">
      <span>{title}</span>
      {info ? (
        <InfoTip label={typeof title === "string" ? title : "this section"}>
          {info}
        </InfoTip>
      ) : null}
    </Tag>
  );
}
