import React, { useCallback, useEffect, useRef } from "react";
import { X } from "lucide-react";

/** Popup card dialogs (LI 2026-12-24): no left sidebar — each former
 *  panel card is an independent draggable/resizable dialog invoked
 *  from a header icon button. Multiple may be open; z-order is the
 *  open-order array in RaxorChat (last = topmost). */

export type RaxorDialogId =
  | "connection" | "conversations" | "workspace" | "agent"
  | "grants" | "runs" | "workflow" | "artifacts" | "activity";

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
  onClose, onFocus, children }: {
  id: RaxorDialogId;
  title: string;
  icon?: React.ReactNode;
  geometry: DialogGeometry;
  zIndex: number;
  onGeometry: (id: RaxorDialogId, g: DialogGeometry) => void;
  onClose: (id: RaxorDialogId) => void;
  onFocus: (id: RaxorDialogId) => void;
  children: React.ReactNode;
}) {
  const geoRef = useRef(geometry);
  geoRef.current = geometry;

  const startDrag = useCallback((e: React.PointerEvent) => {
    if ((e.target as HTMLElement).closest("button")) return;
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
    const onResize = () => onGeometry(id, clampGeometry(geoRef.current));
    addEventListener("resize", onResize);
    return () => removeEventListener("resize", onResize);
  }, [id, onGeometry]);

  return (
    <section
      className="rx-popup-dialog"
      role="dialog"
      aria-label={title}
      data-dialog={id}
      style={{
        left: geometry.x, top: geometry.y,
        width: geometry.w, height: geometry.h, zIndex,
      }}
      onPointerDown={() => onFocus(id)}
    >
      <div className="rx-popup-titlebar" onPointerDown={startDrag}
        title="Drag to move">
        {icon}
        <span className="rx-popup-title">{title}</span>
        <button type="button" className="rx-icon-btn rx-popup-close"
          aria-label={`Close ${title}`} title={`Close ${title}`}
          data-tooltip={`Close ${title}`}
          onClick={() => onClose(id)}>
          <X size={15} />
        </button>
      </div>
      <div className="rx-popup-body">{children}</div>
      <div className="rx-popup-resize" role="separator"
        aria-label={`Resize ${title}`} title="Drag to resize"
        onPointerDown={startResize} />
    </section>
  );
}
