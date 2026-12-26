import { describe, expect, it } from "vitest";
import {
  analysisSummaryText, findingNodes, type AnalysisReport,
} from "./analysis.js";

const report = (over: Partial<AnalysisReport["summary"]>): AnalysisReport => ({
  findings: [],
  summary: {
    errors: 0, warnings: 0, infos: 0, publishable: true,
    places: 3, transitions: 2, markings_explored: 4,
    exploration_truncated: false, completion_reachable: true,
    effect_classes: [["pure", 2]], approval_transitions: [],
    ...over,
  },
});

describe("workflow analysis panel helpers", () => {
  it("finding nodes combine places and transitions for highlighting", () => {
    expect(findingNodes({
      code: "deadlock", severity: "error", message: "x",
      places: ["a", "b"], transitions: ["t_join"],
    })).toEqual(["a", "b", "t_join"]);
    expect(findingNodes({
      code: "no_start_place", severity: "error", message: "x",
    })).toEqual([]);
  });

  it("summary text states publish gate and exploration", () => {
    expect(analysisSummaryText(report({})))
      .toContain("no findings — publishable");
    const blocked = analysisSummaryText(report({
      errors: 1, warnings: 2, publishable: false,
      completion_reachable: false,
    }));
    expect(blocked).toContain("1 error · 2 warnings");
    expect(blocked).toContain("publish blocked");
    expect(blocked).toContain("completion unreachable");
  });
});
