import { describe, expect, it } from "vitest";
import {
  diagnosticRange, dslCompletions, dslHoverText, findStepLine,
  spanForTransition, stepAtLine, type DslCompletionContextData,
} from "./workflowDsl.js";

const ctx: DslCompletionContextData = {
  handlers: [
    { handler_key: "builtin.map", effect_class: "pure",
      description: "Map fields" },
    { handler_key: "ai.raxor.nip.extract_claims",
      effect_class: "pure", namespace: "ai.raxor.nip",
      version: "1", commit_sha: "abcdef1234567890" },
  ],
  params: [{ name: "topic", type: "string" },
    { name: "publish", type: "boolean" }],
  places: ["start", "after_extract", "done"],
};

const complete = (src: string) =>
  dslCompletions(src, src.length, ctx)!;
const labels = (src: string) => complete(src).options.map((o) => o.label);

describe("DSL completion", () => {
  it("offers registry handler keys after `handler`", () => {
    const src = "    step a = handler ai.raxor";
    const result = complete(src);
    expect(labels(src)).toEqual(
      ["builtin.map", "ai.raxor.nip.extract_claims"]);
    expect(src.slice(result.from)).toBe("ai.raxor");
    expect(result.options[1].detail).toContain("ai.raxor.nip");
  });

  it("offers remaining effect atoms inside effects []", () => {
    const got = labels("      effects [pure, ");
    expect(got).not.toContain("pure");
    expect(got).toContain("network");
    expect(got).toContain("fs.read");
  });

  it("offers param names after params. and places after tokens.", () => {
    expect(labels("      requires params.")).toEqual(["topic", "publish"]);
    expect(labels("      requires tokens.")).toEqual(
      ["start", "after_extract", "done"]);
  });

  it("offers contract roots by clause (output only in ensures)", () => {
    expect(labels("      ensures ")).toEqual(
      ["exists(", "output.", "params."]);
    expect(labels("      requires ")).toEqual(
      ["exists(", "params.", "tokens."]);
  });

  it("offers leaf kinds after step key = and clauses after leaf", () => {
    expect(labels("    step a = ")).toEqual(
      ["handler", "agent_task", "subworkflow"]);
    const clauses = labels("    step a = handler builtin.map() ");
    expect(clauses).toContain("requires");
    expect(clauses).toContain("ensures");
    expect(clauses).toContain("effects");
  });

  it("offers structure keywords at line start and param types", () => {
    expect(labels("  ")).toContain("seq");
    expect(labels("  param topic: ")).toContain("secret_ref");
  });
});

describe("DSL hover", () => {
  it("summarises a registry handler with pin metadata", () => {
    const text = dslHoverText("ai.raxor.nip.extract_claims", ctx)!;
    expect(text).toContain("effects: pure");
    expect(text).toContain("namespace: ai.raxor.nip");
    expect(text).toContain("commit: abcdef123456");
  });

  it("documents contract clauses and params, null otherwise", () => {
    expect(dslHoverText("ensures", ctx)).toContain("postcondition");
    expect(dslHoverText("requires", ctx)).toContain("precondition");
    expect(dslHoverText("topic", ctx)).toBe("param topic: string");
    expect(dslHoverText("nope", ctx)).toBeNull();
  });
});

describe("DSL diagnostic ranges and spans", () => {
  const doc = "workflow demo {\n  seq {\n    step a = handler nope();\n  }\n}\n";
  it("ranges the word at line/col and clamps out-of-bounds", () => {
    const range = diagnosticRange(doc, { line: 3, col: 22 });
    expect(doc.slice(range.from, range.to)).toBe("nope");
    const clamped = diagnosticRange(doc, { line: 99, col: 99 });
    expect(clamped.from).toBeLessThanOrEqual(doc.length);
    expect(clamped.to).toBeGreaterThan(clamped.from);
  });

  it("maps cursor line to step and step to span/line", () => {
    const spans = [
      { transition: "a", line: 3, col: 5 },
      { transition: "b", line: 7, col: 5 },
    ];
    expect(stepAtLine(spans, 2)).toBeNull();
    expect(stepAtLine(spans, 5)).toBe("a");
    expect(stepAtLine(spans, 7)).toBe("b");
    expect(spanForTransition(spans, "b")?.line).toBe(7);
    expect(spanForTransition(spans, "zz")).toBeNull();
    expect(findStepLine(doc, "a")).toBe(3);
    expect(findStepLine(
      "net {\n  transition join = handler builtin.join();\n}", "join"))
      .toBe(2);
    expect(findStepLine(doc, "missing")).toBeNull();
  });
});
