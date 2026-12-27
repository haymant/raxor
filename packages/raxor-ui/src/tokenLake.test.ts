import { describe, expect, it } from "vitest";
import { lakeQueryPath, tokenSummary } from "./tokenLake.js";

describe("token lake panel helpers", () => {
  it("builds point-in-time query paths", () => {
    expect(lakeQueryPath("Claim", "2026-12-02"))
      .toBe("/token-lake/tokens?limit=50&color=Claim&as_of=2026-12-02");
    expect(lakeQueryPath("", "")).toBe("/token-lake/tokens?limit=50");
  });

  it("summarises tokens with tier and feature value", () => {
    expect(tokenSummary({
      color: "Claim", tier: "tier1_onnx",
      known_at: "2026-12-01T00:00:00Z",
      payload: { claim_id: "c1" },
    })).toContain("Claim c1 · tier1_onnx");
    expect(tokenSummary({
      color: "FeatureRow", tier: "tier2_llm",
      known_at: "2026-12-02T00:00:00Z",
      payload: { entity_id: "NVDA", feature: "sent", value: null },
    })).toContain("sent=∅");
  });
});
