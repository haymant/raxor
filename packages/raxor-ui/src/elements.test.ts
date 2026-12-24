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

import { effortOption, isEffortOption, isGuardrailNotice } from "./elements";
describe("C5 effort + guardrail", () => {
  it("effort recognized by id/category, absent means no control", () => {
    expect(isEffortOption({ id: "effort" })).toBe(true);
    expect(isEffortOption({ id: "x", category: "thought_level" })).toBe(true);
    expect(isEffortOption({ id: "model", category: "model" })).toBe(false);
    expect(effortOption([{ id: "model" }])).toBeUndefined();
    expect(effortOption([{ id: "effort" }])?.id).toBe("effort");
  });
  it("diagnostics spell out model/effort exposure + categories", () => {
    const summary = acpShapeSummary({
      modes: { currentModeId: "agent",
        availableModes: [{ id: "agent", name: "Agent" }] },
      configOptions: [
        { id: "permissions", category: "permissions",
          kind: { type: "select", currentValue: "allow-all",
            options: [{ value: "allow-all" }] } },
      ],
    });
    expect(summary).toContain("categories=permissions");
    expect(summary).toContain("model=NOT exposed");
    expect(summary).toContain("effort=NOT exposed");
  });
  it("guardrail only when agent says so", () => {
    expect(isGuardrailNotice({ severity: "guardrail" })).toBe(true);
    expect(isGuardrailNotice({ severity: "content_filter" })).toBe(true);
    expect(isGuardrailNotice({ severity: "info", title: "hi" })).toBe(false);
    expect(isGuardrailNotice(undefined)).toBe(false);
  });
});

import { formatCost } from "./elements";
describe("B6 usage totals formatting", () => {
  it("cost exactly as reported, absent cost is empty", () => {
    expect(formatCost({ amount: 0.0123, currency: "USD" })).toBe("USD 0.0123");
    expect(formatCost({ amount: 1.5 })).toBe("1.5000");
    expect(formatCost(null)).toBe("");
    expect(formatCost({ currency: "USD" })).toBe("");
  });
});

import { configOptionParts, normalizeConfigOptions, normalizeModes } from "./elements";
describe("config option shape normalization", () => {
  it("flat, nested kind, grouped, string choices", () => {
    expect(configOptionParts({ id: "model", type: "select", currentValue: "a",
      options: [{ value: "a", name: "A" }] }).options)
      .toEqual([{ value: "a", name: "A", description: undefined }]);
    expect(configOptionParts({ id: "permissions",
      kind: { type: "select", currentValue: "manual",
        options: [{ group: "g", options: ["manual", "auto"] }] } }))
      .toMatchObject({ current: "manual",
        options: [{ value: "manual" }, { value: "auto" }] });
    expect(configOptionParts({ id: "x", kind: "boolean", currentValue: true })
      .isBoolean).toBe(true);
  });
  it("modes object/array and config map", () => {
    expect(normalizeModes({ modes: { availableModes: [{ id: "agent" }] } }))
      .toEqual([{ id: "agent", name: "agent" }]);
    expect(normalizeModes({ availableModes: [{ id: "ask", label: "Ask" }] }))
      .toEqual([{ id: "ask", label: "Ask", name: "Ask" }]);
    expect(normalizeConfigOptions({ configOptions: {
      model: { currentValue: "a", options: ["a"] } } }))
      .toEqual([{ id: "model", currentValue: "a", options: ["a"] }]);
  });
});

import { acpShapeSummary } from "./elements";
describe("acp shape diagnostics", () => {
  it("summarizes modes/configs, sanitized", () => {
    const s = acpShapeSummary({
      modes: { availableModes: [{ id: "agent" }], currentModeId: "agent" },
      configOptions: [{ id: "permissions", category: "permissions",
        currentValue: "manual", options: ["manual", "auto"] }],
      secretThing: "should-not-appear-value",
    });
    expect(s).toContain("modes (1): agent");
    expect(s).toContain("id=permissions category=permissions");
    expect(s).not.toContain("should-not-appear-value");
    // Copilot-like: modes present, no model -> summary shows absence
    expect(s).not.toContain("id=model");
  });
});
