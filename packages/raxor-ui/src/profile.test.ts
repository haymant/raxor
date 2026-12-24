import { describe, expect, it } from "vitest";
import { normalizeRules } from "./profile";

describe("D6 policy rules normalization", () => {
  it("complete valid rules pass through", () => {
    expect(normalizeRules({
      readOnly: "allow", mutating: "deny", shell: "deny",
      network: "approval", extraDir: "deny",
    })).toEqual({
      readOnly: "allow", mutating: "deny", shell: "deny",
      network: "approval", extraDir: "deny",
    });
  });
  it("missing/invalid values fall back to seeded defaults", () => {
    expect(normalizeRules({ shell: "sometimes" })).toEqual({
      readOnly: "allow", mutating: "approval", shell: "approval",
      network: "approval", extraDir: "approval",
    });
    expect(normalizeRules('{"shell":"deny"}').shell).toBe("deny");
    expect(normalizeRules("not json").readOnly).toBe("allow");
    expect(normalizeRules(null).mutating).toBe("approval");
  });
});
