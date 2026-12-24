import { describe, expect, it } from "vitest";
import { linkifyCitations, parseSources } from "./dataparts";

describe("B8 raxor.sources parsing", () => {
  it("valid v1 payload parses with positional ids", () => {
    const out = parseSources({ version: 1, sources: [
      { title: "Spec", url: "https://example.com/spec", publisher: "Example" },
      { id: "rfc", title: "RFC" },
    ] });
    expect(out).toHaveLength(2);
    expect(out?.[0]).toMatchObject({ id: "1", title: "Spec" });
    expect(out?.[1].id).toBe("rfc");
  });
  it("malformed payloads are state-only (null)", () => {
    expect(parseSources(null)).toBeNull();
    expect(parseSources([])).toBeNull();
    expect(parseSources({ version: 2, sources: [{ title: "x" }] })).toBeNull();
    expect(parseSources({ sources: [] })).toBeNull();
    expect(parseSources({ sources: [{ url: "https://example.com" }] })).toBeNull();
    expect(parseSources({ sources: [
      { title: "x", url: "javascript:alert(1)" }] })).toBeNull();
    expect(parseSources({ sources: [
      { id: "a", title: "x" }, { id: "a", title: "y" }] })).toBeNull();
  });
});

describe("B8 inline citation linkify", () => {
  it("rewrites resolvable [n] markers only", () => {
    expect(linkifyCitations("Spec [1] and summary [2], missing [3].", 2))
      .toBe("Spec [[1]](raxor-source:1) and summary [[2]](raxor-source:2), missing [3].");
  });
  it("no sources part -> brackets stay literal (never fabricated)", () => {
    expect(linkifyCitations("Array [1] access.", 0)).toBe("Array [1] access.");
  });
  it("code and markdown links untouched", () => {
    const text = "`a[1]` [link](https://example.com) ![img][1] [ref][1]\n\n```\nx[1]\n```\n\nCite [1].";
    const out = linkifyCitations(text, 1);
    expect(out).toContain("`a[1]`");
    expect(out).toContain("[link](https://example.com)");
    expect(out).toContain("![img][1]");
    expect(out).toContain("[ref][1]");
    expect(out).toContain("x[1]");
    expect(out).toContain("Cite [[1]](raxor-source:1).");
  });
});

import { parseGenerative } from "./dataparts";
describe("C3 raxor.generative allowlist parsing", () => {
  it("table/spec-sheet/bar-chart parse", () => {
    expect(parseGenerative({ version: 1, kind: "bar-chart", title: "Runs",
      series: [{ label: "Mon", value: 3 }] })?.kind).toBe("bar-chart");
    expect(parseGenerative({ kind: "table", columns: ["A"],
      rows: [[1], [null]] })?.kind).toBe("table");
    expect(parseGenerative({ kind: "spec-sheet",
      entries: [{ label: "Model", value: "fake-1" }] })?.kind)
      .toBe("spec-sheet");
  });
  it("unknown kind / arbitrary component / oversize are state-only", () => {
    expect(parseGenerative({ kind: "pie-chart",
      series: [{ label: "a", value: 1 }] })).toBeNull();
    expect(parseGenerative({ kind: "custom-html", html: "<b>x</b>" }))
      .toBeNull();
    expect(parseGenerative({ kind: "bar-chart", series: [] })).toBeNull();
    expect(parseGenerative({ kind: "table", columns: ["a", "b"],
      rows: [["one"]] })).toBeNull();
    expect(parseGenerative({ kind: "table", columns: ["a"],
      rows: Array.from({ length: 101 }, () => [1]) })).toBeNull();
  });
});
