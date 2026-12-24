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

import { buildConciseToolNet, MAX_CONCISE_GROUPS } from "./workflow";

describe("concise tool net (diagram as index over history)", () => {
  const mk = (i: number, kind: string, title: string) => ({
    type: "tool-call", toolCallId: `tc-${i}`,
    args: { title, kind, status: "completed" },
  });

  it("aggregates repeats, collapses context chain to one place", () => {
    const parts = [
      ...Array.from({ length: 12 }, (_, i) => mk(i, "read", `Read file-${i}.md`)),
      ...Array.from({ length: 5 }, (_, i) => mk(20 + i, "edit", `Write out-${i}.md`)),
      mk(30, "execute", "Run shell command"),
    ];
    const approvals = [{
      tool_call_id: "tc-30", capability: "shell.exec", status: "approved",
      scope: "allow_once", target_json: JSON.stringify({ path: "/tmp/ws" }),
    }];
    const built = buildConciseToolNet(parts, approvals)!;
    const names = built.net.transitions.map((t) => t.name);
    expect(names).toContain("Read ×12");
    expect(names).toContain("Write ×5");
    expect(built.net.places).toHaveLength(1);
    expect(built.net.places[0].name).toBe("context v0…v18");
    expect(built.net.places[0].detail?.versions).toBe(18);
    const guard = built.net.transitions.find((t) => t.action === "hitl")!;
    expect(guard.detail?.approvals).toHaveLength(1);
    const read = built.net.transitions.find((t) => t.name === "Read ×12")!;
    expect(read.detail?.parts).toHaveLength(12);
    expect(read.tool_class).toBe("enrich-context");
  });

  it("node count bounded regardless of history length", () => {
    const kinds: [string, string][] = [
      ["read", "Read a"], ["edit", "Write b"], ["execute", "Run c"],
      ["search", "Finding d"], ["fetch", "Fetch e"], ["other", "Check f"],
      ["delete", "Delete g"], ["move", "Move h"], ["other", "List i"],
      ["read", "Open j"], ["edit", "Patch k"], ["execute", "Deploy l"],
    ];
    const parts = Array.from({ length: 600 }, (_, i) => {
      const [kind, title] = kinds[i % kinds.length];
      return mk(i, kind, `${title} ${i}`);
    });
    const built = buildConciseToolNet(parts, [])!;
    const nodes = built.net.places.length + built.net.transitions.length;
    expect(nodes).toBeLessThanOrEqual(2 + 2 * MAX_CONCISE_GROUPS);
    const total = built.net.transitions
      .reduce((n, t) => n + (t.detail?.count ?? 0), 0);
    expect(total).toBe(600);
  });

  it("observe does not bump the collapsed version count", () => {
    const built = buildConciseToolNet(
      [mk(1, "other", "Check status"), mk(2, "other", "List sessions")], [])!;
    expect(built.net.places[0].name).toBe("context v0…v0");
  });
});
