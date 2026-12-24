import React, { useCallback, useEffect, useRef, useState } from "react";
import { Maximize2, Minimize2, X } from "lucide-react";

/** Popup card dialogs (LI 2026-12-24): no left sidebar — each former
 *  panel card is an independent draggable/resizable dialog invoked
 *  from a header icon button. Multiple may be open; z-order is the
 *  open-order array in RaxorChat (last = topmost). */

export type RaxorDialogId =
  | "connection" | "conversations" | "workspace" | "agent"
  | "grants" | "runs" | "workflow" | "artifacts" | "activity" | "approvals";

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

/** Clamp a geometry into the viewport (near-fullscreen sheet on narrow). */
export function clampGeometry(g: DialogGeometry): DialogGeometry {
  const vw = window.innerWidth, vh = window.innerHeight;
  const w = Math.max(240, Math.min(g.w, vw - 12));
  const h = Math.max(180, Math.min(g.h, vh - 44));
  return {
    w, h,
    x: Math.max(4, Math.min(g.x, vw - w - 4)),
    y: Math.max(40, Math.min(g.y, vh - h - 4)),
  };
}

export function PopupDialog({ id, title, icon, geometry, zIndex, onGeometry,
  onClose, onFocus, titleBarControls, titleTooltip, children }: {
  id: RaxorDialogId;
  title: string;
  icon?: React.ReactNode;
  geometry: DialogGeometry;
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
  children: React.ReactNode;
}) {
  const geoRef = useRef(geometry);
  geoRef.current = geometry;
  // Maximised is a view state only: the persisted geometry is left
  // untouched so restore returns exactly where the dialog was.
  const [maximised, setMaximised] = useState(false);
  const maximisedRef = useRef(maximised);
  maximisedRef.current = maximised;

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
      }));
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
      }));
    };
    const up = () => {
      removeEventListener("pointermove", move);
      removeEventListener("pointerup", up);
    };
    addEventListener("pointermove", move);
    addEventListener("pointerup", up);
  }, [id, onFocus, onGeometry]);

  // Keep the dialog inside the viewport when the window shrinks.
  useEffect(() => {
    const onResize = () => {
      if (!maximisedRef.current) {
        onGeometry(id, clampGeometry(geoRef.current));
      }
    };
    addEventListener("resize", onResize);
    return () => removeEventListener("resize", onResize);
  }, [id, onGeometry]);

  const toggleMaximised = useCallback(() => {
    onFocus(id);
    setMaximised((m) => !m);
  }, [id, onFocus]);

  return (
    <section
      className={`rx-popup-dialog${maximised ? " rx-popup-maximised" : ""}`}
      role="dialog"
      aria-label={title}
      data-dialog={id}
      data-maximised={maximised || undefined}
      style={maximised
        ? { left: 6, top: 42, right: 6, bottom: 6, zIndex }
        : {
          left: geometry.x, top: geometry.y,
          width: geometry.w, height: geometry.h, zIndex,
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
        <button type="button" className="rx-icon-btn rx-popup-maximise"
          aria-label={maximised ? `Restore ${title}` : `Maximise ${title}`}
          title={maximised ? `Restore ${title}` : `Maximise ${title}`}
          data-tooltip={maximised ? "Restore" : "Maximise"}
          aria-pressed={maximised}
          onClick={toggleMaximised}>
          {maximised
            ? <Minimize2 size={16} strokeWidth={2.25} />
            : <Maximize2 size={16} strokeWidth={2.25} />}
        </button>
        <button type="button" className="rx-icon-btn rx-popup-close"
          aria-label={`Close ${title}`} title={`Close ${title}`}
          data-tooltip={`Close ${title}`}
          onClick={() => onClose(id)}>
          <X size={18} strokeWidth={2.5} />
        </button>
      </div>
      <div className="rx-popup-body">{children}</div>
      {maximised ? null : (
        <div className="rx-popup-resize" role="separator"
          aria-label={`Resize ${title}`} title="Drag to resize"
          onPointerDown={startResize} />
      )}
    </section>
  );
}
