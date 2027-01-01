import { describe, expect, it } from "vitest";
import {
  clampGeometry, clampPanelSize, dialogGeometryKey,
  effectivePlacement, isDockingAvailable, parseDockLayout,
  resizeSectionWeights, resolveWindowControls,
} from "./dialogs";

describe("container-relative dialog geometry (B4)", () => {
  it("clamps drag/resize into a half-width container", () => {
    const bounds = { w: 640, h: 800 };
    const g = clampGeometry({ x: 900, y: 900, w: 780, h: 600 }, bounds);
    expect(g.x + g.w).toBeLessThanOrEqual(640);
    expect(g.y + g.h).toBeLessThanOrEqual(800);
    expect(g.x).toBeGreaterThanOrEqual(4);
    expect(g.y).toBeGreaterThanOrEqual(40);
  });
  it("geometry keys bucket by container size", () => {
    expect(dialogGeometryKey("workflow", { w: 1280, h: 900 }))
      .toBe("workflow@1300x900");
    expect(dialogGeometryKey("workflow", { w: 640, h: 900 }))
      .toBe("workflow@600x900");
    expect(dialogGeometryKey("workflow")).toBe("workflow");
  });
});

describe("window controls platform style", () => {
  it("auto detects macOS traffic lights, standard elsewhere", () => {
    expect(resolveWindowControls("auto", "MacIntel")).toBe("mac");
    expect(resolveWindowControls("auto", "macOS")).toBe("mac");
    expect(resolveWindowControls("auto", "Win32")).toBe("standard");
    expect(resolveWindowControls("auto", "Linux x86_64")).toBe("standard");
  });
  it("explicit preference wins over platform", () => {
    expect(resolveWindowControls("standard", "MacIntel")).toBe("standard");
    expect(resolveWindowControls("mac", "Win32")).toBe("mac");
  });
});


describe("dock layout (LI 2026-12-28)", () => {
  it("parses persisted layout and drops junk", () => {
    const layout = parseDockLayout({
      placements: { conversations: "right", agent: "sideways", ops: "bottom" },
      panelSizes: { right: 512, left: -4 },
      sectionWeights: { conversations: 2, agent: "x" },
      order: { right: ["conversations", "conversations", 7] },
    });
    expect(layout.placements).toEqual(
      { conversations: "right", ops: "bottom" });
    expect(layout.panelSizes.right).toBe(512);
    expect(layout.panelSizes.left).toBe(340);
    expect(layout.sectionWeights).toEqual(
      { conversations: 2, agent: 1 });
    expect(layout.order.right).toEqual(["conversations"]);
    expect(parseDockLayout(null).panelSizes.bottom).toBe(280);
    expect(parseDockLayout("junk").placements).toEqual({});
  });

  it("docking needs a wide container; narrow falls back to popup", () => {
    expect(isDockingAvailable({ w: 1920, h: 1080 })).toBe(true);
    expect(isDockingAvailable({ w: 1024, h: 800 })).toBe(true);
    expect(isDockingAvailable({ w: 800, h: 800 })).toBe(false);
    expect(effectivePlacement("right", { w: 1920, h: 1080 }))
      .toBe("right");
    expect(effectivePlacement("right", { w: 700, h: 900 }))
      .toBe("popup");
    expect(effectivePlacement("popup", { w: 1920, h: 1080 }))
      .toBe("popup");
    // Maximised stays maximised even in narrow containers.
    expect(effectivePlacement("max", { w: 700, h: 900 })).toBe("max");
    const maxLayout = parseDockLayout({
      placements: { editor: "max", prompts: "max" },
      maxActive: "prompts",
      restorePlacements: { editor: "right", prompts: "max", ops: "junk" },
    });
    expect(maxLayout.placements).toEqual(
      { editor: "max", prompts: "max" });
    expect(maxLayout.maxActive).toBe("prompts");
    expect(maxLayout.restorePlacements).toEqual({ editor: "right" });
  });

  it("panel size clamps keep a usable chat column", () => {
    const bounds = { w: 1600, h: 1000 };
    expect(clampPanelSize("right", 100, bounds)).toBe(240);
    expect(clampPanelSize("right", 400, bounds)).toBe(400);
    // 1600 - 340 (left) - 420 (chat min) = 840, capped at 680.
    expect(clampPanelSize("right", 2000, bounds, 340)).toBe(680);
    expect(clampPanelSize("bottom", 2000, bounds)).toBe(600);
    expect(clampPanelSize("bottom", 100, bounds)).toBe(160);
  });

  it("section divider moves space between neighbours with a floor", () => {
    const ids = ["conversations", "workspace"] as const;
    const next = resizeSectionWeights({}, [...ids], 0, 100, 800);
    // 400/400 -> 500/300 of 800px.
    expect(next.conversations).toBeCloseTo(1.25);
    expect(next.workspace).toBeCloseTo(0.75);
    // Floor: second section keeps at least 120px.
    const floored = resizeSectionWeights({}, [...ids], 0, 1000, 800);
    expect(floored.workspace).toBeCloseTo(0.3);
    expect(floored.conversations).toBeCloseTo(1.7);
    // No neighbour / no panel: unchanged.
    expect(resizeSectionWeights({}, [...ids], 1, 100, 800)).toEqual({});
    expect(resizeSectionWeights({}, [...ids], 0, 100, 0)).toEqual({});
  });
});
