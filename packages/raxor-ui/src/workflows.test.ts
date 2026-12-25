import { describe, expect, it } from "vitest";
import {
  SAMPLE_TEMPLATE, agentTasks, buildExecutableNet, cancelState,
  coerceParams, formatWorkflowError, parseTemplateImport,
  pendingGates, unknownExecutions,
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
  it("pilot snapshot helpers: agent tasks, gates, cancel states", () => {
    const snapshot = {
      status: "waiting_gate",
      cancellation: { state: "requested" },
      tasks: [
        { id: "t1", kind: "deterministic_handler", status: "completed" },
        { id: "t2", kind: "agent_task", status: "waiting_gate" },
      ],
      pending_gates: [{ kind: "approval", id: "a1", capability: "shell.exec" }],
      transition_executions: [
        { id: "e1", status: "waiting_gate" },
        { id: "e2", status: "unknown" },
      ],
    };
    expect(agentTasks(snapshot).map((t) => t.id)).toEqual(["t2"]);
    expect(pendingGates(snapshot)).toHaveLength(1);
    expect(unknownExecutions(snapshot).map((e) => e.id)).toEqual(["e2"]);
    expect(cancelState(snapshot)).toBe("requested");
    expect(cancelState({ status: "cancelled" })).toBe("confirmed");
    expect(cancelState({ status: "running" })).toBe("none");
    expect(cancelState({
      cancel_requested_at: "2026-12-25T00:00:00Z",
      cancel_confirmed_at: "2026-12-25T00:00:01Z",
    })).toBe("confirmed");
  });

  it("colors waiting_gate and unknown executions in the net", () => {
    const def = {
      places: [
        { key: "start", is_start: true },
        { key: "done", is_end: true },
      ],
      transitions: [
        { key: "agent", handler_key: "raxor.agent_task" },
      ],
      arcs: [
        { from: "start", to: "agent" },
        { from: "agent", to: "done" },
      ],
    };
    const waiting = buildExecutableNet(def, [], [
      { transition_key: "agent", status: "waiting_gate" },
    ]);
    const node = waiting.nodes.find((n) => n.id === "agent");
    expect(String(node?.data.label)).toContain("waiting_gate");
    expect((node?.style as any)?.border).toContain("#b8860b");
    const unknown = buildExecutableNet(def, [], [
      { transition_key: "agent", status: "unknown" },
    ]);
    expect((unknown.nodes.find((n) => n.id === "agent")?.style as any)?.border)
      .toContain("#c0392b");
  });

});
