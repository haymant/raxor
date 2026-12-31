import { describe, expect, it } from "vitest";
import { isMutatingName, withCsp, withTheme } from "./mcpApp.js";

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

describe("mcp app theme injection", () => {
  it("injects data-theme + vars, strips unsafe values", () => {
    const out = withTheme('<html lang="en"><head></head></html>',
      "dark", { "--rx-bg": "#14161a", "--rx-text": "x}</style><script>" });
    expect(out).toContain('data-theme="dark"');
    expect(out).toContain("--rx-bg:#14161a");
    expect(out).toContain("color-scheme:dark");
    expect(out).not.toContain("<script>");
  });
});
