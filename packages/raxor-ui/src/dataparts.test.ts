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

import {
  parsePrefillStatus, prefillStatusLabel, visiblePrefillIndex,
} from "./dataparts";
describe("raxor.prefill transient heartbeat", () => {
  const hb = (elapsedSecs: number) => ({ type: "data",
    name: "raxor.prefill",
    data: { phase: "prefill", elapsedSecs,
      estimatedInputTokens: 38000, turn: 2 } });
  it("parses the contracted payload, rejects malformed", () => {
    expect(parsePrefillStatus({ detail: "Prefilling…", phase: "prefill",
      elapsedSecs: 12.4, estimatedInputTokens: 38000.2, turn: 2 }))
      .toEqual({ detail: "Prefilling…", phase: "prefill",
        elapsedSecs: 12.4, estimatedInputTokens: 38000, turn: 2 });
    expect(parsePrefillStatus({ phase: "connecting" }))
      .toEqual({ phase: "connecting" });
    expect(parsePrefillStatus({ phase: "bogus" })).toBeNull();
    expect(parsePrefillStatus(null)).toBeNull();
    expect(parsePrefillStatus("prefill")).toBeNull();
    // Negative/non-numeric fields drop instead of rendering junk.
    expect(parsePrefillStatus({ phase: "generating", elapsedSecs: -1,
      estimatedInputTokens: "many", turn: 0 }))
      .toEqual({ phase: "generating" });
  });
  it("labels phase/detail + elapsed + estimated tokens + turn", () => {
    expect(prefillStatusLabel(parsePrefillStatus(hb(12).data)!))
      .toBe("Prefilling prompt on local model… · 12s elapsed · "
        + "~38,000 input tokens (est.) · turn 2");
    expect(prefillStatusLabel({ phase: "connecting" }))
      .toBe("Connecting to local model…");
    expect(prefillStatusLabel({ detail: "Server detail", phase: "prefill",
      elapsedSecs: 3, turn: 1 })).toBe("Server detail · 3s elapsed");
    // LI 2026-12-29 duplicate: server detail embedded elapsed
    // AND structured field appended it again.
    expect(prefillStatusLabel({ detail:
      "Connecting to http://127.0.0.1:8888/v1… 0s elapsed",
      phase: "connecting", elapsedSecs: 0, turn: 69 }))
      .toBe("Connecting to http://127.0.0.1:8888/v1… · 0s elapsed"
        + " · turn 69");
    // Locally ticked display elapsed overrides the frozen value.
    expect(prefillStatusLabel({ phase: "connecting", elapsedSecs: 0 }, 42))
      .toBe("Connecting to local model… · 42s elapsed");
  });
  it("only the latest heartbeat shows, only while streaming pre-output", () => {
    const parts = [hb(1), hb(2)];
    expect(visiblePrefillIndex(parts, true)).toBe(1);
    expect(visiblePrefillIndex(parts, false)).toBe(-1); // finished
    expect(visiblePrefillIndex(
      [...parts, { type: "text", text: "Hello" }], true)).toBe(-1);
    expect(visiblePrefillIndex(
      [...parts, { type: "tool-call", toolName: "read" }], true)).toBe(-1);
    expect(visiblePrefillIndex(
      [...parts, { type: "reasoning", text: "hm" }], true)).toBe(-1);
    // Empty text placeholder does not clear it; no heartbeat -> -1.
    expect(visiblePrefillIndex(
      [...parts, { type: "text", text: "" }], true)).toBe(1);
    expect(visiblePrefillIndex([{ type: "text", text: "hi" }], true))
      .toBe(-1);
    expect(visiblePrefillIndex(undefined, true)).toBe(-1);
  });
});
