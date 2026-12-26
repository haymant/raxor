import { describe, expect, it } from "vitest";
import { computeTooltipPosition } from "./tooltip.js";

const viewport = { width: 1280, height: 800 };
const tip = { width: 160, height: 24 };

describe("computeTooltipPosition", () => {
  it("centres below a ribbon button", () => {
    const pos = computeTooltipPosition(
      { top: 40, bottom: 88, left: 200, width: 52 }, tip, viewport);
    expect(pos.placement).toBe("below");
    expect(pos.top).toBe(94);
    expect(pos.left).toBe(200 + 26 - 80);
  });

  it("clamps at the left and right viewport edges", () => {
    const left = computeTooltipPosition(
      { top: 40, bottom: 88, left: 0, width: 28 }, tip, viewport);
    expect(left.left).toBe(8);
    const right = computeTooltipPosition(
      { top: 40, bottom: 88, left: 1252, width: 28 }, tip, viewport);
    expect(right.left + tip.width).toBe(viewport.width - 8);
  });

  it("flips above when there is no room below", () => {
    const pos = computeTooltipPosition(
      { top: 760, bottom: 788, left: 200, width: 52 }, tip, viewport);
    expect(pos.placement).toBe("above");
    expect(pos.top).toBe(760 - 6 - 24);
  });

  it("keeps a wider-than-viewport tooltip at the margin", () => {
    const pos = computeTooltipPosition(
      { top: 40, bottom: 88, left: 100, width: 52 },
      { width: 2000, height: 24 }, viewport);
    expect(pos.left).toBe(8);
  });
});
