import { describe, expect, it } from "vitest";
import { clampGeometry, dialogGeometryKey, resolveWindowControls } from "./dialogs";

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
