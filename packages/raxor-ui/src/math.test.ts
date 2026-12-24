import { describe, expect, it } from "vitest";
import { hasMath } from "./math";

describe("B3 math detection", () => {
  it("inline and block math", () => {
    expect(hasMath("Inline $E = mc^2$ done")).toBe(true);
    expect(hasMath("$$\\int_0^1 x^2 dx$$")).toBe(true);
    expect(hasMath("multi\n$$\na+b\n$$\nline")).toBe(true);
  });
  it("no math, no lazy load", () => {
    expect(hasMath("plain text, no dollars")).toBe(false);
    expect(hasMath("one lone $ sign")).toBe(false);
    expect(hasMath("")).toBe(false);
  });
});

import { fenceDisplayMath } from "./math";
describe("B3 display fence rewrite", () => {
  it("single-line $$…$$ paragraph becomes fence form", () => {
    expect(fenceDisplayMath("a\n\n$$x^2$$\n\nb"))
      .toBe("a\n\n$$\nx^2\n$$\n\nb");
  });
  it("inline math and code fences untouched", () => {
    expect(fenceDisplayMath("inline $x$ and $$y$$ mid-line")).toContain("$$y$$");
    const code = "```\n$$x$$\n```";
    expect(fenceDisplayMath(code)).toBe(code);
  });
});
