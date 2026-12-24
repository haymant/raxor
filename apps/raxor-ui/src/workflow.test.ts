import { describe, expect, it } from "vitest";
import { buildToolNet, classifyToolCall } from "./workflow";

describe("tool-call classification taxonomy", () => {
  it("maps ACP kinds", () => {
    expect(classifyToolCall("read", "Read README.md")).toBe("enrich-context");
    expect(classifyToolCall("search", "Finding files matching *"))
      .toBe("enrich-context");
    expect(classifyToolCall("fetch", "Fetch URL")).toBe("enrich-context");
    expect(classifyToolCall("edit", "Write summary.md")).toBe("transform-token");
    expect(classifyToolCall("execute", "Run shell command")).toBe("side-effect");
    expect(classifyToolCall("delete", "Delete file")).toBe("side-effect");
    expect(classifyToolCall("other", "Check status")).toBe("observe");
    expect(classifyToolCall("other", "List sessions")).toBe("observe");
  });
});

describe("tool-level projection net", () => {
  const parts = [
    { type: "tool-call", toolCallId: "tc-1",
      args: { title: "Read README.md", kind: "read", status: "completed" } },
    { type: "tool-call", toolCallId: "tc-2",
      args: { title: "Run shell command", kind: "execute", status: "completed" } },
    { type: "tool-call", toolCallId: "tc-3",
      args: { title: "Check status", kind: "other", status: "completed" } },
  ];
  const approvals = [{
    tool_call_id: "tc-2", capability: "shell.exec", status: "approved",
    scope: "always_allow", policy_revision: 1, decided_by: "api",
    decided_at: "2026-12-24T00:00:00Z",
    target_json: JSON.stringify({ path: "/tmp/ws" }),
  }];

  it("versions the context token; observe does not bump", () => {
    const built = buildToolNet(parts, approvals)!;
    const names = built.net.places.map((p) => p.name);
    expect(names).toContain("context v0");
    expect(names).toContain("context v2"); // enrich + side-effect bump
    expect(built.tokens[0].payload.version).toBe(2);
    const labels = built.net.arcs!.map((a) => a.label);
    expect(labels.some((l) => l?.startsWith("read+enrich"))).toBe(true);
    expect(labels.some((l) => l?.startsWith("observe"))).toBe(true);
  });

  it("HITL approval is a guard transition with predicate detail", () => {
    const built = buildToolNet(parts, approvals)!;
    const guard = built.net.transitions.find((t) => t.action === "hitl")!;
    expect(guard.guard).toContain("shell.exec");
    expect(guard.guard).toContain("/tmp/ws");
    expect(guard.guard_detail).toContainEqual(
      ["decision", "approved (always_allow)"]);
    expect(built.net.arcs!.some((a) => a.arc_kind === "guard")).toBe(true);
  });

  it("no tools -> no net", () => {
    expect(buildToolNet([], [])).toBeNull();
  });
});
