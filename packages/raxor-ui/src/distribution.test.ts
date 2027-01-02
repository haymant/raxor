import { describe, expect, it } from "vitest";
import {
  DISTRIBUTION_KINDS, planActionLabel, shortHash, summarizePlan,
} from "./distribution.js";

describe("distribution helpers", () => {
  it("summarises plan counts incl. conflicts", () => {
    expect(summarizePlan({ counts: { new: 2, conflict: 1, removed: 1 } }))
      .toBe("2 new · 0 changed · 1 conflict · 0 unchanged · 1 removed");
    expect(summarizePlan(null)).toContain("0 new");
  });
  it("labels actions and shortens hashes", () => {
    expect(planActionLabel("conflict")).toBe("Conflict");
    expect(planActionLabel("changed")).toBe("Changed");
    expect(shortHash("abcdef0123456789")).toBe("abcdef012345");
    expect(shortHash(undefined)).toBe("—");
    expect(DISTRIBUTION_KINDS).toEqual(
      ["skill", "handler", "mcp", "workflow", "preset"]);
  });
});
