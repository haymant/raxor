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

import { normalizeMathDelimiters } from "./math";
describe("TeX delimiters \\( \\) \\[ \\] (Copilot shape)", () => {
  const formula = String.raw`\[ \text{speed}=\frac{\Delta d}{\Delta t} =\frac{d_2-d_1}{t_2-t_1} \]` + "\n\n"
    + String.raw`where \(\Delta d\) is distance and \(\Delta t\) is time.`;
  it("hasMath detects TeX delimiters", () => {
    expect(hasMath(formula)).toBe(true);
  });
  it("converts display + inline to $$ / $", () => {
    const out = normalizeMathDelimiters(formula);
    expect(out).toContain("$$\n\\text{speed}=\\frac{\\Delta d}{\\Delta t}");
    expect(out).toContain("$\\Delta d$");
    expect(out).toContain("$\\Delta t$");
    expect(out).not.toContain("\\[");
    expect(out).not.toContain("\\(");
  });
  it("code fences and inline code untouched", () => {
    const code = "```\n\\(x\\) \\[y\\]\n```\n`\\(z\\)` and \\(w\\)";
    const out = normalizeMathDelimiters(code);
    expect(out).toContain("```\n\\(x\\) \\[y\\]\n```");
    expect(out).toContain("`\\(z\\)`");
    expect(out).toContain("$w$");
  });
});

import { normalizeInlineTable } from "./math";
describe("GFM table normalization (Copilot shape)", () => {
  it("single-line table splits into rows", () => {
    const out = normalizeInlineTable(
      "| Item | Qty | Price | | --- | ---: | ---: | | Apples | 12 | $1.50 | | Bananas | 6 | $0.75 |");
    expect(out).toBe([
      "| Item | Qty | Price |",
      "| --- | ---: | ---: |",
      "| Apples | 12 | $1.50 |",
      "| Bananas | 6 | $0.75 |",
    ].join("\n"));
  });
  it("multi-line tables and non-tables untouched", () => {
    const table = "| Item | Qty |\n| --- | ---: |\n| Apples | 12 |";
    expect(normalizeInlineTable(table)).toBe(table);
    expect(normalizeInlineTable("a | b | c")).toBe("a | b | c");
    expect(normalizeInlineTable("```\n| a | | --- |\n```"))
      .toBe("```\n| a | | --- |\n```");
  });
});
describe("inline table with prose prefix", () => {
  it("keeps prose, splits rows", () => {
    expect(normalizeInlineTable(
      "Hello from agent. | Item | Qty | | --- | ---: | | Apples | 12 |"))
      .toBe("Hello from agent.\n\n| Item | Qty |\n| --- | ---: |\n| Apples | 12 |");
  });
});

import { insertRoundBreaks } from "./math";
describe("reasoning round breaks (LI 2026-12-29)", () => {
  it("legacy merged rounds become separate paragraphs", () => {
    expect(insertRoundBreaks(
      "Wire everything together.The missing pieces are App.tsx."
      + "First, let me check the config:"))
      .toBe("Wire everything together.\n\n"
        + "The missing pieces are App.tsx.\n\n"
        + "First, let me check the config:");
  });
  it("already-broken, code and filenames untouched", () => {
    const broken = "Round one.\n\nRound two.";
    expect(insertRoundBreaks(broken)).toBe(broken);
    expect(insertRoundBreaks("```\na.B\n``` and `c.D` in App.tsx"))
      .toBe("```\na.B\n``` and `c.D` in App.tsx");
    expect(insertRoundBreaks("Version 1.2 is out. Done"))
      .toBe("Version 1.2 is out. Done");
  });
});
