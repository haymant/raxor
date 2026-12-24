import { describe, expect, it } from "vitest";
import {
  PETRI_EXPORT_SCHEMA, buildPetriExport, parsePetriExport,
  serializePetriExport,
} from "./petriExport";
import { buildToolNet, embeddedDetailItems } from "./workflow";

const parts = [
  { type: "reasoning", text: "plan reads", __messageId: "m2", __partIndex: 0 },
  { type: "tool-call", toolCallId: "tc-1", __messageId: "m2", __partIndex: 1,
    args: { title: "Read README.md", kind: "read", status: "completed" },
    result: "readme body" },
  { type: "text", text: "final answer", __messageId: "m2", __partIndex: 2 },
];
const approvals = [{
  id: "ap-1", tool_call_id: "tc-1", capability: "fs.read",
  status: "approved", scope: "allow_once", decided_by: "api",
  decided_at: "2026-12-24T00:00:00Z",
}];
const messages = [
  { id: "m1", role: "user", text: "summarize", created_at: "2026-12-24T00:00:00Z" },
  { id: "m2", role: "assistant", text: "final answer",
    created_at: "2026-12-24T00:00:05Z" },
];

function sample() {
  const built = buildToolNet(parts, approvals)!;
  return buildPetriExport({
    title: "#1 summarize",
    view: { mode: "petri", granularity: "tool", density: "detailed",
      promptSelection: "latest" },
    net: built.net,
    tokens: built.tokens,
    enabled: [],
    positions: { "p:context": { x: 10, y: 20 }, "t:tool-0": { x: 300, y: 40 } },
    history: { messages, parts, approvals },
    projection: { workspaceRoot: "/tmp/ws", apiKey: "should-not-export" },
  });
}

describe("petri export/import schema", () => {
  it("round-trips net, view, positions and embedded history", () => {
    const exp = sample();
    expect(exp.schema).toBe(PETRI_EXPORT_SCHEMA);
    const parsed = parsePetriExport(serializePetriExport(exp));
    expect(parsed.ok).toBe(true);
    if (!parsed.ok) return;
    expect(parsed.value.net.places.map((p: any) => p.name))
      .toEqual(exp.net.places.map((p: any) => p.name));
    expect(parsed.value.net.transitions.map((t: any) => t.name))
      .toEqual(exp.net.transitions.map((t: any) => t.name));
    expect(parsed.value.net.arcs).toEqual(exp.net.arcs);
    expect(parsed.value.tokens).toEqual(exp.tokens);
    expect(parsed.value.view).toEqual(exp.view);
    expect(parsed.value.positions).toEqual(exp.positions);
    expect(parsed.value.history.messages).toEqual(messages);
    expect(parsed.value.history.parts).toHaveLength(parts.length);
    expect(parsed.value.history.approvals).toEqual(approvals);
  });

  it("strips credential-shaped fields at any depth", () => {
    const text = serializePetriExport(sample());
    expect(text).not.toContain("should-not-export");
    expect(text).not.toContain("apiKey");
  });

  it("embedded detail resolves without the conversation", () => {
    const exp = sample();
    const items = embeddedDetailItems(
      ["tool:m2:tc-1", "approval:ap-1", "message:m1", "part:m2:reasoning:0"],
      exp.history);
    expect(items.map((i) => i.title)).toEqual([
      "Read README.md", "Approval fs.read",
      "user message · 2026-12-24T00:00:00Z", "reasoning",
    ]);
    expect(items[0].body).toContain("readme body");
  });

  it("rejects invalid files with human-readable errors", () => {
    expect(parsePetriExport("not json")).toMatchObject({ ok: false });
    const wrong = parsePetriExport(JSON.stringify({ schema: "other/v9" }));
    expect(wrong.ok).toBe(false);
    if (!wrong.ok) expect(wrong.error).toContain(PETRI_EXPORT_SCHEMA);
    const badArc = sample() as any;
    badArc.net = { ...badArc.net,
      arcs: [{ from: "nope", to: badArc.net.places[0].id }] };
    const r = parsePetriExport(JSON.stringify(badArc));
    expect(r.ok).toBe(false);
    if (!r.ok) expect(r.error).toContain("unknown place/transition");
    const badPos = { ...sample(), positions: { "p:x": { x: "1", y: 2 } } };
    expect(parsePetriExport(JSON.stringify(badPos)).ok).toBe(false);
  });
});
