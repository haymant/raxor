import { describe, expect, it } from "vitest";
import { insertPromptText } from "./prompts";

describe("B7 prompt insert", () => {
  it("empty composer takes the body verbatim", () => {
    expect(insertPromptText("", "Review this")).toBe("Review this");
    expect(insertPromptText("   ", "Review this")).toBe("Review this");
  });
  it("non-empty composer appends on a new line", () => {
    expect(insertPromptText("Context:", "Review this"))
      .toBe("Context:\nReview this");
    expect(insertPromptText("Context:\n\n", "Review this"))
      .toBe("Context:\nReview this");
  });
});
