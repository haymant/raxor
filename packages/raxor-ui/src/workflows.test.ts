import { describe, expect, it } from "vitest";
import {
  SAMPLE_TEMPLATE, buildExecutableNet, coerceParams,
  formatWorkflowError, parseTemplateImport,
} from "./workflows.js";

describe("executable workflow UI helpers", () => {
  it("parses template import JSON and rejects non-objects", () => {
    expect(parseTemplateImport(JSON.stringify(SAMPLE_TEMPLATE)).ok).toBe(true);
    expect(parseTemplateImport("[1,2]").ok).toBe(false);
    expect(parseTemplateImport("{nope").ok).toBe(false);
  });

  it("coerces typed params; secrets become references only", () => {
    const specs = [
      { name: "name", type: "string" as const, required: true },
      { name: "count", type: "integer" as const },
      { name: "api", type: "secret_ref" as const },
    ];
    const ok = coerceParams(specs, { name: "li", count: "3", api: "vault://k" });
    expect(ok).toEqual({
      ok: true,
      params: { name: "li", count: 3, api: { secret_ref: "vault://k" } },
    });
    expect(coerceParams(specs, { count: "3" }).ok).toBe(false);
    expect(coerceParams(specs, { name: "x", count: "1.5" }).ok).toBe(false);
  });

  it("formats typed server validation errors", () => {
    const body = {
      error: "validation failed: " + JSON.stringify([
        { code: "non_bipartite_arc", path: "/arcs/3", message: "arcs must connect" },
      ]),
    };
    expect(formatWorkflowError(body, "fallback")).toContain("non_bipartite_arc");
    expect(formatWorkflowError({ error: "plain" }, "fallback")).toBe("plain");
    expect(formatWorkflowError(null, "fallback")).toBe("fallback");
  });

  it("builds a readonly net with token + execution state", () => {
    const { nodes, edges } = buildExecutableNet(
      SAMPLE_TEMPLATE,
      [
        { place_key: "done", state: "active" },
        { place_key: "checked", state: "done" },
      ],
      [
        { transition_key: "validate", status: "completed" },
        { transition_key: "map", status: "completed" },
      ],
    );
    expect(nodes).toHaveLength(5);
    expect(edges).toHaveLength(4);
    const done = nodes.find((n) => n.id === "done");
    expect(String(done?.data.label)).toContain("●1");
    const map = nodes.find((n) => n.id === "map");
    expect(String(map?.data.label)).toContain("builtin.map · completed");
    // Layered left-to-right: start before validate before done.
    const x = (id: string) => nodes.find((n) => n.id === id)!.position.x;
    expect(x("start")).toBeLessThan(x("validate"));
    expect(x("validate")).toBeLessThan(x("done"));
  });
});
