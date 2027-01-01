import React, { useCallback, useEffect, useRef, useState } from "react";
import {
  Check, Maximize2, Minus, PanelBottom, PanelLeft,
  PanelRight, PictureInPicture2, Plus, X, GripVertical,
  ChevronDown, ChevronRight,
} from "lucide-react";

/** Popup card dialogs (LI 2026-12-24): no left sidebar — each former
 *  panel card is an independent draggable/resizable dialog invoked
 *  from a header icon button. Multiple may be open; z-order is the
 *  open-order array in RaxorChat (last = topmost). */

export type RaxorDialogId =
  | "connection" | "conversations" | "workspace" | "agent"
  | "grants" | "runs" | "monitor" | "editor" | "explorer" | "sourcecontrol" | "workflow" | "workflows" | "handlers" | "improve" | "packages" | "services" | "marketplace" | "artifacts" | "activity" | "approvals" | "ops" | "prompts" | "mcpapp" | "distribution" | "handoff";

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

/** Dockable panels (LI 2026-12-28): in desktop/wide mode the chat
 *  column keeps its readable width and dialogs may dock into
 *  left/right/bottom panels instead of floating over the unused
 *  side space. Placement, panel sizes, section order and section
 *  weights persist; narrow containers fall back to popups without
 *  losing the remembered dock placement. */
export type DockSide = "left" | "right" | "bottom";
export type DialogPlacement = "popup" | DockSide | "max";

export interface DockLayout {
  placements: Partial<Record<RaxorDialogId, DialogPlacement>>;
  /** Panel thickness in px: width for left/right, height for bottom. */
  panelSizes: Record<DockSide, number>;
  /** Flex weights of docked sections within their panel. */
  sectionWeights: Partial<Record<RaxorDialogId, number>>;
  /** Section order per panel (ids not listed append in open order). */
  order: Partial<Record<DockSide, RaxorDialogId[]>>;
  /** Active maximised card (header tab); others stay maximised. */
  maxActive?: RaxorDialogId;
  /** Placement to return to when a maximised card is restored. */
  restorePlacements: Partial<Record<RaxorDialogId, DialogPlacement>>;
}

export const DOCK_MIN_CONTAINER_WIDTH = 1024;
/** Cards dock by default (LI 2026-12-30); popup is opt-in via
 *  the placement menu. Sections mirror the cards menu. */
export const DEFAULT_PLACEMENTS: Record<RaxorDialogId, DialogPlacement> = {
  connection: "right", conversations: "left", workspace: "left",
  agent: "right", grants: "right", runs: "right", workflow: "right",
  workflows: "right", handlers: "bottom", improve: "bottom",
  packages: "bottom", services: "bottom", marketplace: "bottom",
  artifacts: "right", activity: "right", approvals: "right",
  ops: "bottom", prompts: "left",
  explorer: "left", sourcecontrol: "left", monitor: "right",
  editor: "right", mcpapp: "right", distribution: "right",
  handoff: "right",
};
export const DEFAULT_DOCK_LAYOUT: DockLayout = {
  placements: {},
  panelSizes: { left: 340, right: 380, bottom: 280 },
  sectionWeights: {},
  order: {},
  restorePlacements: {},
};

const DOCK_LAYOUT_KEY = "raxor-dialog-dock-layout";
const DOCK_SIDES: DockSide[] = ["left", "right", "bottom"];
const isPlacement = (v: unknown): v is DialogPlacement =>
  v === "popup" || v === "left" || v === "right" || v === "bottom"
  || v === "max";
const positive = (v: unknown, fallback: number) =>
  typeof v === "number" && Number.isFinite(v) && v > 0 ? v : fallback;

/** Parse/sanitise a persisted dock layout; unknown ids/values are
 *  dropped rather than breaking the shell. */
export function parseDockLayout(raw: unknown): DockLayout {
  const layout: DockLayout = {
    placements: {},
    panelSizes: { ...DEFAULT_DOCK_LAYOUT.panelSizes },
    sectionWeights: {},
    order: {},
    restorePlacements: {},
  };
  if (!raw || typeof raw !== "object") return layout;
  const src = raw as Record<string, any>;
  if (src.placements && typeof src.placements === "object") {
    for (const [id, placement] of Object.entries(src.placements)) {
      if (isPlacement(placement)) {
        layout.placements[id as RaxorDialogId] = placement;
      }
    }
  }
  if (src.panelSizes && typeof src.panelSizes === "object") {
    for (const side of DOCK_SIDES) {
      layout.panelSizes[side] = positive(
        src.panelSizes[side], DEFAULT_DOCK_LAYOUT.panelSizes[side]);
    }
  }
  if (src.sectionWeights && typeof src.sectionWeights === "object") {
    for (const [id, weight] of Object.entries(src.sectionWeights)) {
      layout.sectionWeights[id as RaxorDialogId] = positive(weight, 1);
    }
  }
  if (typeof src.maxActive === "string") {
    layout.maxActive = src.maxActive as RaxorDialogId;
  }
  if (src.restorePlacements && typeof src.restorePlacements === "object") {
    for (const [id, placement] of Object.entries(src.restorePlacements)) {
      if (isPlacement(placement) && placement !== "max") {
        layout.restorePlacements[id as RaxorDialogId] = placement;
      }
    }
  }
  if (src.order && typeof src.order === "object") {
    for (const side of DOCK_SIDES) {
      if (Array.isArray(src.order[side])) {
        layout.order[side] = [...new Set(src.order[side]
          .filter((id: unknown) => typeof id === "string"))] as
          RaxorDialogId[];
      }
    }
  }
  return layout;
}

export function loadDockLayout(): DockLayout {
  try {
    const raw = localStorage.getItem(DOCK_LAYOUT_KEY);
    return parseDockLayout(raw ? JSON.parse(raw) : null);
  } catch { return parseDockLayout(null); }
}

export function saveDockLayout(layout: DockLayout) {
  try { localStorage.setItem(DOCK_LAYOUT_KEY, JSON.stringify(layout)); }
  catch { /* private mode */ }
}

/** Docking only pays off when the container is wide enough to keep
 *  a readable chat column beside a panel; below that, docked
 *  dialogs render as popups (placement is remembered). */
export function isDockingAvailable(bounds?: DialogBounds): boolean {
  return (bounds?.w ?? window.innerWidth) >= DOCK_MIN_CONTAINER_WIDTH;
}

export function effectivePlacement(
  desired: DialogPlacement, bounds?: DialogBounds,
): DialogPlacement {
  if (desired === "max" || desired === "popup") return desired;
  return !isDockingAvailable(bounds) ? "popup" : desired;
}

/** Clamp a panel thickness so the chat column keeps a usable
 *  minimum beside it (otherSide = opposite panel thickness, 0 if
 *  absent) and the panel itself stays usable. */
export function clampPanelSize(
  side: DockSide, size: number, bounds?: DialogBounds, otherSide = 0,
): number {
  if (side === "bottom") {
    const max = Math.max(180,
      Math.min(600, (bounds?.h ?? window.innerHeight) * 0.6));
    return Math.round(Math.max(160, Math.min(size, max)));
  }
  const width = bounds?.w ?? window.innerWidth;
  const max = Math.max(260, Math.min(680, width - otherSide - 420));
  return Math.round(Math.max(240, Math.min(size, max)));
}

/** Resize two adjacent docked sections: move `deltaPx` of panel
 *  space from section index+1 to section index, keeping each at
 *  least `minPx`. Weights are flex-grow values; returns a new
 *  weights record for the two sections. */
export function resizeSectionWeights(
  weights: Partial<Record<RaxorDialogId, number>>,
  ids: RaxorDialogId[], index: number, deltaPx: number,
  panelPx: number, minPx = 120,
): Partial<Record<RaxorDialogId, number>> {
  const a = ids[index], b = ids[index + 1];
  if (!a || !b || panelPx <= 0) return weights;
  const totalWeight = ids.reduce((sum, id) => sum + positive(weights[id], 1), 0);
  const pxPerWeight = panelPx / totalWeight;
  const aPx = positive(weights[a], 1) * pxPerWeight;
  const bPx = positive(weights[b], 1) * pxPerWeight;
  const moved = Math.max(minPx - aPx, Math.min(deltaPx, bPx - minPx));
  if (!moved) return weights;
  return {
    ...weights,
    [a]: (aPx + moved) / pxPerWeight,
    [b]: (bPx - moved) / pxPerWeight,
  };
}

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
  windowControls = "auto", placement = "popup", dockPlacement,
  dockAvailable = true, sectionWeight = 1, onPlacementChange,
  onCardDrop, maxActive = true, children }: {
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
  /** Effective placement: "popup" floats; a side renders as a
   *  section of that dock panel (in-flow, flex-sized). */
  placement?: DialogPlacement;
  /** Remembered placement; differs from `placement` when a docked
   *  dialog falls back to popup in a narrow container. */
  dockPlacement?: DialogPlacement;
  /** False in narrow containers: dock options disable, popup stays. */
  dockAvailable?: boolean;
  /** Flex weight of this section within its dock panel. */
  sectionWeight?: number;
  onPlacementChange?: (id: RaxorDialogId, p: DialogPlacement) => void;
  /** Drag-to-reorder across panels (LI 2026-12-30). */
  onCardDrop?: (draggedId: RaxorDialogId, targetId: RaxorDialogId) => void;
  /** Maximised but not the header-tab-active card: stay mounted
   *  (state preserved), hidden. */
  maxActive?: boolean;
  children: React.ReactNode;
}) {
  const maximised = placement === "max";
  const docked = placement !== "popup" && !maximised;
  const desired = dockPlacement ?? placement;
  const controlsStyle = resolveWindowControls(windowControls);
  const geoRef = useRef(geometry);
  geoRef.current = geometry;
  const boundsRef = useRef(bounds);
  boundsRef.current = bounds;
  // Maximised is a placement (LI 2027-01-01): persisted like dock
  // placements, header tab switches between maximised cards, and
  // restore returns to the remembered placement/geometry.
  const maximisedRef = useRef(maximised);
  maximisedRef.current = maximised;
  // Minimised (LI scroll-to-element refinement): collapse to the
  // title bar so the highlighted history element is visible without
  // closing/moving the dialog. View state only, like maximised —
  // persisted geometry is untouched. Diagram clicks deliberately do
  // NOT auto-shrink: the user is navigating from the diagram and
  // may click several nodes; minimise/move is one click/drag.
  const [minimised, setMinimised] = useState(false);
  const [dockMenuOpen, setDockMenuOpen] = useState(false);
  const dockMenuRef = useRef<HTMLDivElement | null>(null);
  useEffect(() => {
    if (!dockMenuOpen) return;
    const onDown = (e: PointerEvent) => {
      if (!dockMenuRef.current?.contains(e.target as Node)) {
        setDockMenuOpen(false);
      }
    };
    addEventListener("pointerdown", onDown);
    return () => removeEventListener("pointerdown", onDown);
  }, [dockMenuOpen]);

  const startDrag = useCallback((e: React.PointerEvent) => {
    if (docked || maximisedRef.current) return;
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
  }, [id, onFocus, onGeometry, docked]);

  const startResize = useCallback((e: React.PointerEvent) => {
    if (docked || maximisedRef.current) return;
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
  }, [id, onFocus, onGeometry, docked]);

  // Keep the dialog inside its container when it (or the window)
  // shrinks; geometry restore is bucketed per container size by
  // the host, this clamp is the safety net for in-between sizes.
  useEffect(() => {
    if (docked) return;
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
  }, [id, onGeometry, bounds?.w, bounds?.h, docked]);

  const toggleMaximised = useCallback(() => {
    onFocus(id);
    onPlacementChange?.(id, "max");
  }, [id, onFocus, onPlacementChange]);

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
      aria-label={`Maximise ${title}`}
      title={`Maximise ${title}`}
      data-tooltip="Maximise"
      aria-pressed={maximised}
      onClick={toggleMaximised}>
      {glyph(<Maximize2 size={iconSize} strokeWidth={iconStroke} />)}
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

  // Dock toggle (LI 2026-12-28): one icon button in the title bar
  // opening a placement menu — popup, or dock left/right/bottom.
  // Icon reflects the remembered placement; in a narrow container
  // dock options disable (the dialog is already popup-fallback).
  const placementIcon = (p: DialogPlacement) => p === "max"
    ? <Maximize2 size={15} />
    : p === "left"
    ? <PanelLeft size={15} />
    : p === "right" ? <PanelRight size={15} />
    : p === "bottom" ? <PanelBottom size={15} />
    : <PictureInPicture2 size={15} />;
  const placementOptions: { value: DialogPlacement; label: string }[] = [
    { value: "popup", label: `Show ${title} as popup` },
    { value: "left", label: `Dock ${title} left` },
    { value: "right", label: `Dock ${title} right` },
    { value: "bottom", label: `Dock ${title} bottom` },
    { value: "max", label: `Max ${title}` },
  ];
  const dockToggle = onPlacementChange ? (
    <div className="rx-dock-toggle" data-no-drag ref={dockMenuRef}>
      <button type="button"
        className="rx-icon-btn rx-popup-control rx-dock-toggle-btn"
        aria-label={`Change placement for ${title}`}
        title={docked
          ? `Docked ${placement} — change placement`
          : desired === "max" ? "Maximised — change placement"
            : desired !== "popup"
            ? `Docked ${desired} (popup in narrow window) — change placement`
            : "Dock to side panel"}
        data-tooltip={docked ? `Docked ${placement}` : "Dock / popup"}
        aria-haspopup="menu" aria-expanded={dockMenuOpen}
        aria-pressed={desired !== "popup"}
        onClick={() => { onFocus(id); setDockMenuOpen((o) => !o); }}>
        {placementIcon(desired)}
      </button>
      {dockMenuOpen ? (
        <div className="rx-dock-menu" role="menu"
          aria-label={`Placement for ${title}`}
          onKeyDown={(e) => {
            if (e.key === "Escape") {
              e.stopPropagation();
              setDockMenuOpen(false);
            }
          }}>
          {placementOptions.map((option) => {
            const disabled = option.value !== "popup"
              && option.value !== "max" && !dockAvailable;
            return (
              <button key={option.value} type="button" role="menuitemradio"
                className="rx-dock-menu-item"
                aria-label={option.label}
                aria-checked={desired === option.value}
                disabled={disabled}
                title={disabled
                  ? "Docking needs a wider window" : option.label}
                onClick={() => {
                  setDockMenuOpen(false);
                  onPlacementChange(id, option.value);
                }}>
                {placementIcon(option.value)}
                <span>{option.value === "popup" ? "Popup"
                  : option.value === "max" ? "Max"
                  : `Dock ${option.value}`}</span>
                {desired === option.value
                  ? <Check size={13} aria-hidden /> : null}
              </button>
            );
          })}
          {!dockAvailable ? (
            <p className="rx-dock-menu-note">
              Docking needs a wider window; showing as popup.
            </p>
          ) : null}
        </div>
      ) : null}
    </div>
  ) : null;

  return (
    <section
      className={`rx-popup-dialog${maximised
        ? " rx-popup-maximised rx-card-max" : ""}${docked ? " rx-docked-section" : ""}${
        dockMenuOpen ? " rx-dock-menu-open" : ""}`}
      role="dialog"
      aria-label={title}
      data-dialog={id}
      data-placement={placement}
      data-dock-placement={desired}
      data-maximised={maximised || undefined}
      data-max-active={maximised ? maxActive : undefined}
      data-minimised={minimised || undefined}
      data-window-controls={controlsStyle}
      style={maximised
        ? { position: "relative", flex: "1 1 auto",
            minWidth: 0, minHeight: 0,
            display: maxActive ? undefined : "none" }
        : docked
        ? { position: "relative",
            flex: minimised ? "0 0 auto" : `${sectionWeight} 1 0`,
            minWidth: 0, minHeight: 0 }
        : {
          position: bounds ? "absolute" : "fixed",
          left: geometry.x, top: geometry.y,
          width: geometry.w,
          height: minimised ? undefined : geometry.h, zIndex,
        }}
      onPointerDown={() => onFocus(id)}
      onDragOver={docked && onCardDrop ? (e) => {
        e.preventDefault();
        e.dataTransfer.dropEffect = "move";
      } : undefined}
      onDrop={docked && onCardDrop ? (e) => {
        e.preventDefault();
        const dragged = e.dataTransfer.getData(
          "application/x-raxor-card") as RaxorDialogId;
        if (dragged && dragged !== id) onCardDrop(dragged, id);
      } : undefined}
    >
      {maximised ? null : (
      <div className="rx-popup-titlebar" onPointerDown={startDrag}
        onDoubleClick={(e) => {
          if (!docked && !(e.target as HTMLElement)
            .closest("button, select, input, [data-no-drag]")) {
            toggleMaximised();
          }
        }}
        title={docked
          ? `Docked ${placement} panel`
          : "Drag to move · double-click to maximise"}>
        {controlsStyle === "mac" ? windowControlsEl : null}
        {docked ? (
          <span className="rx-card-drag-handle" data-no-drag
            draggable role="button" tabIndex={0}
            aria-label={`Drag ${title} to reorder or move panel`}
            title="Drag to reorder / move to another panel"
            data-slot="card-drag-handle"
            onDragStart={(e) => {
              e.dataTransfer.setData("application/x-raxor-card", id);
              e.dataTransfer.effectAllowed = "move";
            }}>
            <GripVertical size={14} aria-hidden />
          </span>
        ) : null}
        <button type="button" className="rx-icon-btn rx-popup-control"
          data-no-drag data-slot="card-fold-toggle"
          aria-label={minimised ? `Unfold ${title}` : `Fold ${title}`}
          aria-expanded={!minimised}
          title={minimised ? "Expand" : "Fold"}
          onClick={() => { onFocus(id); setMinimised((m) => !m); }}>
          {minimised ? <ChevronRight size={14} aria-hidden />
            : <ChevronDown size={14} aria-hidden />}
        </button>
        {icon ? <span className="rx-card-icon" aria-hidden>{icon}</span> : null}
        <span className="rx-card-heading">
          <span className="rx-card-mono">{placement === "popup" ? "Card" : `Docked · ${placement}`}</span>
        </span>
        <span className="rx-popup-title" data-slot="card-title"
          title={titleTooltip ? `${title} — ${titleTooltip}` : title}>
          {title}
        </span>
        {titleBarControls ? (
          <div className="rx-popup-title-controls" data-no-drag>
            {titleBarControls}
          </div>
        ) : null}
        {dockToggle}
        {controlsStyle === "standard" ? windowControlsEl : null}
      </div>
      )}
      {minimised && !maximised ? null : (
        <div className="rx-popup-body">{children}</div>
      )}
      {docked || maximised || minimised ? null : (
        <div className="rx-popup-resize" role="separator"
          aria-label={`Resize ${title}`} title="Drag to resize"
          onPointerDown={startResize} />
      )}
    </section>
  );
}

/** Resizable divider handle: between a dock panel and the chat
 *  column, and between sections inside a panel. Pointer drag
 *  reports total delta from drag start (parent snapshots its start
 *  size/weights in onResizeStart); arrow keys resize by 16px. */
export function DockDivider({ orientation, label, onResizeStart,
  onResize }: {
  /** "vertical" = a vertical strip dragged horizontally. */
  orientation: "vertical" | "horizontal";
  label: string;
  onResizeStart: () => void;
  onResize: (deltaPx: number) => void;
}) {
  const startRef = useRef<number | null>(null);
  return (
    <div className={`rx-dock-divider rx-dock-divider-${orientation}`}
      role="separator" aria-label={label} title="Drag to resize"
      aria-orientation={orientation} tabIndex={0}
      data-slot="dock-divider"
      onPointerDown={(e) => {
        e.preventDefault();
        (e.target as HTMLElement).setPointerCapture?.(e.pointerId);
        startRef.current = orientation === "vertical"
          ? e.clientX : e.clientY;
        onResizeStart();
      }}
      onPointerMove={(e) => {
        if (startRef.current == null) return;
        const pos = orientation === "vertical" ? e.clientX : e.clientY;
        onResize(pos - startRef.current);
      }}
      onPointerUp={() => { startRef.current = null; }}
      onPointerCancel={() => { startRef.current = null; }}
      onKeyDown={(e) => {
        const step = e.shiftKey ? 48 : 16;
        const delta = orientation === "vertical"
          ? (e.key === "ArrowRight" ? step
            : e.key === "ArrowLeft" ? -step : 0)
          : (e.key === "ArrowDown" ? step
            : e.key === "ArrowUp" ? -step : 0);
        if (!delta) return;
        e.preventDefault();
        onResizeStart();
        onResize(delta);
      }} />
  );
}
