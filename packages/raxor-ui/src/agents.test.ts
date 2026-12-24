import { describe, expect, it } from "vitest";
import { diffStats, extractApprovalDiffs, unifiedDiffText } from "./agents";

describe("C6 approval diffs", () => {
  it("extracts ACP content diff blocks per file", () => {
    const diffs = extractApprovalDiffs({ content: [
      { type: "diff", path: "a.txt", oldText: "x\n", newText: "y\n" },
      { type: "content", content: { type: "text", text: "note" } },
      { type: "diff", path: "b.md", oldText: null, newText: "# B\n" },
    ] });
    expect(diffs.map((d) => d.path)).toEqual(["a.txt", "b.md"]);
  });
  it("no diffs, no expansion; rawInput unified fallback splits files", () => {
    expect(extractApprovalDiffs({ rawInput: { command: "ls" } })).toEqual([]);
    expect(extractApprovalDiffs(undefined)).toEqual([]);
    const diffs = extractApprovalDiffs({ rawInput: { diff:
      "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n-x\n+y\n"
      + "diff --git a/b.txt b/b.txt\n--- a/b.txt\n+++ b/b.txt\n-p\n+q\n" } });
    expect(diffs.map((d) => d.path)).toEqual(["a.txt", "b.txt"]);
  });
  it("unified text + stats from old/new", () => {
    const d = { path: "g.txt", oldText: "hello\nsame\n",
      newText: "hello RAXOR\nsame\nextra\n" };
    const text = unifiedDiffText(d);
    expect(text).toContain("-hello");
    expect(text).toContain("+hello RAXOR");
    expect(text).toContain(" same");
    expect(diffStats(d)).toEqual({ added: 2, removed: 1 });
    expect(diffStats({ path: "n", oldText: null, newText: "a\nb" }))
      .toEqual({ added: 2, removed: 0 });
  });
});
