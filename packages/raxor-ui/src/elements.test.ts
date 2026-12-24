import { describe, expect, it } from "vitest";
import {
  daySeparatorLabel, formatElapsed, modelSelectorState, sameDay,
} from "./elements";

describe("B9 timestamps", () => {
  const now = new Date(2026, 11, 24, 12, 0);
  it("labels today/yesterday/older", () => {
    expect(daySeparatorLabel(new Date(2026, 11, 24, 9), now)).toBe("Today");
    expect(daySeparatorLabel(new Date(2026, 11, 23, 23), now)).toBe("Yesterday");
    expect(daySeparatorLabel(new Date(2026, 11, 20, 9), now)).toContain("Dec 20");
  });
  it("sameDay + elapsed formatting", () => {
    expect(sameDay(new Date(2026, 0, 1, 23), new Date(2026, 0, 1, 1))).toBe(true);
    expect(sameDay(new Date(2026, 0, 1), new Date(2026, 0, 2))).toBe(false);
    expect(formatElapsed(450)).toBe("450ms");
    expect(formatElapsed(2500)).toBe("2.5s");
    expect(formatElapsed(65000)).toBe("1m 5s");
  });
});

describe("B5 model selector state", () => {
  it("agent model option wins", () => {
    const opt = { id: "model", category: "model" };
    expect(modelSelectorState([opt], "profile-model"))
      .toEqual({ kind: "select", option: opt });
  });
  it("profile model read-only fallback, else none", () => {
    expect(modelSelectorState([], "gpt-x"))
      .toEqual({ kind: "readonly", model: "gpt-x" });
    expect(modelSelectorState([])).toEqual({ kind: "none" });
  });
});
