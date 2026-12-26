import { describe, expect, it } from "vitest";
import {
  adaptationSummary, enhancementDiffSummary, patternSummary, signalSummary,
} from "./r3.js";

describe("RSI R3 panel summaries", () => {
  it("summarises a mined pattern with frequency and success stats", () => {
    const text = patternSummary({
      sequence: ["grep", "read", "edit"],
      stats: {
        occurrences: 3, conversations: 2, workflow_runs: 1,
        step_outcomes: { success_rate: 0.778 },
      },
    });
    expect(text).toContain("grep → read → edit");
    expect(text).toContain("3×");
    expect(text).toContain("78% step success");
    expect(patternSummary({ sequence: ["a"], stats: {} }))
      .toContain("outcome unknown");
  });

  it("summarises outcome signals and enhancement diffs", () => {
    expect(signalSummary({
      kind: "run_failed", occurrences: 2, status: "open",
      summary: "2 failed run(s)",
    })).toBe("[run_failed ×2] 2 failed run(s) (open)");
    expect(enhancementDiffSummary({ identical: true }))
      .toContain("identical");
    expect(enhancementDiffSummary({ summary: "1 transition change(s)" }))
      .toBe("1 transition change(s)");
    expect(enhancementDiffSummary(null)).toBe("no diff recorded");
  });

  it("adaptation summary never claims a push", () => {
    expect(adaptationSummary({
      handler_key: "local.adapted.greet", language: "python",
      status: "tested", committed: false,
    })).toContain("not pushed");
    expect(adaptationSummary({
      handler_key: "local.adapted.greet", language: "python",
      committed: true, pinned: true, commit_sha: "abcdef123456",
    })).toContain("committed + pinned abcdef12");
  });
});
