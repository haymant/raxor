import React, { useCallback, useEffect, useRef, useState } from "react";
import { Maximize2, Minimize2, Minus, Plus, X } from "lucide-react";

/** Popup card dialogs (LI 2026-12-24): no left sidebar — each former
 *  panel card is an independent draggable/resizable dialog invoked
 *  from a header icon button. Multiple may be open; z-order is the
 *  open-order array in RaxorChat (last = topmost). */

export type RaxorDialogId =
  | "connection" | "conversations" | "workspace" | "agent"
  | "grants" | "runs" | "workflow" | "workflows" | "handlers" | "improve" | "packages" | "services" | "marketplace" | "artifacts" | "activity" | "approvals" | "ops" | "prompts";

export interface DialogGeometry { x: number; y: number; w: number; h: number }

const GEOMETRY_KEY = "raxor-dialog-geometry";

export function loadDialogGeometry(): Record<string, DialogGeometry> {
  try {
    const raw = localStorage.getItem(GEOMETRY_KEY);
    const parsed = raw ? JSON.parse(raw) : {};
    return parsed && typeof parsed === "object" ? parsed : {};
  } catch { return {}; }
}

export function saveDialogGeometry(all: Record<string, DialogGeometry>) {
  try { localStorage.setItem(GEOMETRY_KEY, JSON.stringify(all)); } catch { /* private mode */ }
}

export interface DialogBounds { w: number; h: number }

/** Popup window controls follow the host platform (LI 2026-12-25):
 *  macOS gets traffic lights on the left; everywhere else gets the
 *  same borderless Lucide icon buttons as the rest of the shell, on
 *  the right. "auto" (default) detects from the browser platform. */
export type WindowControlsStyle = "mac" | "standard";
export type WindowControlsPreference = WindowControlsStyle | "auto";

export function resolveWindowControls(
  preference: WindowControlsPreference = "auto",
  platformHint?: string,
): WindowControlsStyle {
  if (preference === "mac" || preference === "standard") return preference;
  const hint = platformHint ?? [
    (navigator as any).userAgentData?.platform,
    navigator.platform,
    navigator.userAgent,
  ].filter(Boolean).join(" ");
  return /mac|iphone|ipad|ipod/i.test(hint) ? "mac" : "standard";
}

/** Clamp a geometry into its container (B4: the <RaxorChat/> root,
 *  not the viewport, so embedded sub-regions contain their dialogs).
 *  Without bounds, falls back to the viewport (standalone use). */
export function clampGeometry(
  g: DialogGeometry, bounds?: DialogBounds,
): DialogGeometry {
  const vw = bounds?.w ?? window.innerWidth;
  const vh = bounds?.h ?? window.innerHeight;
  const w = Math.max(Math.min(240, vw - 12), Math.min(g.w, vw - 12));
  const h = Math.max(Math.min(180, vh - 44), Math.min(g.h, vh - 44));
  return {
    w, h,
    x: Math.max(4, Math.min(g.x, Math.max(4, vw - w - 4))),
    y: Math.max(40, Math.min(g.y, Math.max(40, vh - h - 4))),
  };
}

/** Persisted geometry is bucketed by container size (100px cells)
 *  so a half-width embed and a full-page host keep separate,
 *  sane geometries instead of fighting over one record. */
export function dialogGeometryKey(
  id: RaxorDialogId, bounds?: DialogBounds,
): string {
  if (!bounds) return id;
  const cell = (n: number) => Math.round(n / 100) * 100;
  return `${id}@${cell(bounds.w)}x${cell(bounds.h)}`;
}

export function PopupDialog({ id, title, icon, geometry, zIndex, onGeometry,
  onClose, onFocus, titleBarControls, titleTooltip, bounds,
  windowControls = "auto", children }: {
  id: RaxorDialogId;
  title: string;
  icon?: React.ReactNode;
  geometry: DialogGeometry;
  /** Container size: dialog positions absolute inside it and
   *  clamps drag/resize/maximise to it (B4). */
  bounds?: DialogBounds;
  zIndex: number;
  onGeometry: (id: RaxorDialogId, g: DialogGeometry) => void;
  onClose: (id: RaxorDialogId) => void;
  onFocus: (id: RaxorDialogId) => void;
  /** Compact controls rendered in the title bar, left of the
   *  maximise/close buttons (e.g. workflow mode toggles) so the
   *  dialog body doesn't waste rows on chrome. */
  titleBarControls?: React.ReactNode;
  /** Extra detail for the title tooltip (e.g. net rev / color sets). */
  titleTooltip?: string;
  /** Window-control style; "auto" detects macOS vs standard. */
  windowControls?: WindowControlsPreference;
  children: React.ReactNode;
}) {
  const controlsStyle = resolveWindowControls(windowControls);
  const geoRef = useRef(geometry);
  geoRef.current = geometry;
  const boundsRef = useRef(bounds);
  boundsRef.current = bounds;
  // Maximised is a view state only: the persisted geometry is left
  // untouched so restore returns exactly where the dialog was.
  const [maximised, setMaximised] = useState(false);
  const maximisedRef = useRef(maximised);
  maximisedRef.current = maximised;
  // Minimised (LI scroll-to-element refinement): collapse to the
  // title bar so the highlighted history element is visible without
  // closing/moving the dialog. View state only, like maximised —
  // persisted geometry is untouched. Diagram clicks deliberately do
  // NOT auto-shrink: the user is navigating from the diagram and
  // may click several nodes; minimise/move is one click/drag.
  const [minimised, setMinimised] = useState(false);

  const startDrag = useCallback((e: React.PointerEvent) => {
    if (maximisedRef.current) return;
    if ((e.target as HTMLElement)
      .closest("button, select, input, [data-no-drag]")) return;
    e.preventDefault();
    onFocus(id);
    const startX = e.clientX, startY = e.clientY;
    const start = geoRef.current;
    const move = (ev: PointerEvent) => {
      onGeometry(id, clampGeometry({
        ...start,
        x: start.x + ev.clientX - startX,
        y: start.y + ev.clientY - startY,
      }, boundsRef.current));
    };
    const up = () => {
      removeEventListener("pointermove", move);
      removeEventListener("pointerup", up);
    };
    addEventListener("pointermove", move);
    addEventListener("pointerup", up);
  }, [id, onFocus, onGeometry]);

  const startResize = useCallback((e: React.PointerEvent) => {
    if (maximisedRef.current) return;
    e.preventDefault();
    e.stopPropagation();
    onFocus(id);
    const startX = e.clientX, startY = e.clientY;
    const start = geoRef.current;
    const move = (ev: PointerEvent) => {
      onGeometry(id, clampGeometry({
        ...start,
        w: start.w + ev.clientX - startX,
        h: start.h + ev.clientY - startY,
      }, boundsRef.current));
    };
    const up = () => {
      removeEventListener("pointermove", move);
      removeEventListener("pointerup", up);
    };
    addEventListener("pointermove", move);
    addEventListener("pointerup", up);
  }, [id, onFocus, onGeometry]);

  // Keep the dialog inside its container when it (or the window)
  // shrinks; geometry restore is bucketed per container size by
  // the host, this clamp is the safety net for in-between sizes.
  useEffect(() => {
    if (!maximisedRef.current && bounds) {
      const clamped = clampGeometry(geoRef.current, bounds);
      if (JSON.stringify(clamped) !== JSON.stringify(geoRef.current)) {
        onGeometry(id, clamped);
      }
    }
    const onResize = () => {
      if (!maximisedRef.current) {
        onGeometry(id, clampGeometry(geoRef.current, boundsRef.current));
      }
    };
    addEventListener("resize", onResize);
    return () => removeEventListener("resize", onResize);
  }, [id, onGeometry, bounds?.w, bounds?.h]);

  const toggleMaximised = useCallback(() => {
    onFocus(id);
    setMaximised((m) => !m);
  }, [id, onFocus]);

  // One control set, two platform presentations. Standard: borderless
  // Lucide icon buttons identical to header/ribbon icons (15px,
  // stroke 2), minimise/maximise/close on the right. Mac: traffic
  // lights close/minimise/maximise on the left, glyphs revealed on
  // group hover/focus like native macOS. Labels/tooltips unchanged.
  const glyph = (node: React.ReactNode) => controlsStyle === "mac"
    ? <span className="rx-traffic-dot" aria-hidden>{node}</span>
    : node;
  const iconSize = controlsStyle === "mac" ? 9 : 15;
  const iconStroke = controlsStyle === "mac" ? 2.5 : 2;
  const closeBtn = (
    <button key="close" type="button"
      className="rx-icon-btn rx-popup-control rx-popup-close"
      aria-label={`Close ${title}`} title={`Close ${title}`}
      data-tooltip={`Close ${title}`}
      onClick={() => onClose(id)}>
      {glyph(<X size={iconSize} strokeWidth={iconStroke} />)}
    </button>
  );
  const minimiseBtn = (
    <button key="minimise" type="button"
      className="rx-icon-btn rx-popup-control rx-popup-minimise"
      aria-label={minimised ? `Expand ${title}` : `Minimise ${title}`}
      title={minimised ? `Expand ${title}` : `Minimise ${title} (see chat history)`}
      data-tooltip={minimised ? "Expand" : "Minimise"}
      aria-pressed={minimised}
      onClick={() => { onFocus(id); setMinimised((m) => !m); }}>
      {glyph(minimised
        ? <Plus size={iconSize} strokeWidth={iconStroke} />
        : <Minus size={iconSize} strokeWidth={iconStroke} />)}
    </button>
  );
  const maximiseBtn = (
    <button key="maximise" type="button"
      className="rx-icon-btn rx-popup-control rx-popup-maximise"
      aria-label={maximised ? `Restore ${title}` : `Maximise ${title}`}
      title={maximised ? `Restore ${title}` : `Maximise ${title}`}
      data-tooltip={maximised ? "Restore" : "Maximise"}
      aria-pressed={maximised}
      onClick={toggleMaximised}>
      {glyph(maximised
        ? <Minimize2 size={iconSize} strokeWidth={iconStroke} />
        : <Maximize2 size={iconSize} strokeWidth={iconStroke} />)}
    </button>
  );
  const windowControlsEl = (
    <div className="rx-popup-window-controls" data-no-drag
      data-window-controls={controlsStyle}>
      {controlsStyle === "mac"
        ? [closeBtn, minimiseBtn, maximiseBtn]
        : [minimiseBtn, maximiseBtn, closeBtn]}
    </div>
  );

  return (
    <section
      className={`rx-popup-dialog${maximised ? " rx-popup-maximised" : ""}`}
      role="dialog"
      aria-label={title}
      data-dialog={id}
      data-maximised={maximised || undefined}
      data-minimised={minimised || undefined}
      data-window-controls={controlsStyle}
      style={maximised && !minimised
        ? { position: bounds ? "absolute" : "fixed",
            left: 6, top: 42, right: 6, bottom: 6, zIndex }
        : {
          position: bounds ? "absolute" : "fixed",
          left: geometry.x, top: geometry.y,
          width: geometry.w,
          height: minimised ? undefined : geometry.h, zIndex,
        }}
      onPointerDown={() => onFocus(id)}
    >
      <div className="rx-popup-titlebar" onPointerDown={startDrag}
        onDoubleClick={(e) => {
          if (!(e.target as HTMLElement)
            .closest("button, select, input, [data-no-drag]")) {
            toggleMaximised();
          }
        }}
        title={maximised
          ? "Double-click to restore"
          : "Drag to move · double-click to maximise"}>
        {controlsStyle === "mac" ? windowControlsEl : null}
        {icon}
        <span className="rx-popup-title"
          title={titleTooltip ? `${title} — ${titleTooltip}` : title}>
          {title}
        </span>
        {titleBarControls ? (
          <div className="rx-popup-title-controls" data-no-drag>
            {titleBarControls}
          </div>
        ) : null}
        {controlsStyle === "standard" ? windowControlsEl : null}
      </div>
      {minimised ? null : (
        <div className="rx-popup-body">{children}</div>
      )}
      {maximised || minimised ? null : (
        <div className="rx-popup-resize" role="separator"
          aria-label={`Resize ${title}`} title="Drag to resize"
          onPointerDown={startResize} />
      )}
    </section>
  );
}
