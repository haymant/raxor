import { describe, expect, it } from "vitest";
import { isMutatingName, withCsp } from "./mcpApp.js";

describe("mcp app host helpers", () => {
  it("injects deny-by-default CSP", () => {
    const out = withCsp("<html><head><title>x</title></head></html>");
    expect(out).toContain("Content-Security-Policy");
    expect(out).toContain("connect-src 'none'");
  });
  it("classifies mutating tools fail-closed", () => {
    expect(isMutatingName("list_claims")).toBe(false);
    expect(isMutatingName("status")).toBe(false);
    expect(isMutatingName("review_claim")).toBe(true);
    expect(isMutatingName("frobnicate")).toBe(true);
  });
});
