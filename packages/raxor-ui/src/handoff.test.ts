import { describe, expect, it } from "vitest";
import {
  canAccept, createHandoffBody, embeddedPacketText, handoffId,
  normalizeHandoffList, parseInputRefs, previewText, resultBody,
  statusLabel, summarizeValidation, unwrapHandoff,
} from "./handoff.js";

describe("handoff helpers", () => {
  it("resolves id/task_id and unwraps envelopes", () => {
    expect(handoffId({ id: "a" })).toBe("a");
    expect(handoffId({ task_id: "b" })).toBe("b");
    expect(handoffId({ packet: { task_id: "c" } })).toBe("c");
    expect(handoffId(null)).toBe("");
    expect(unwrapHandoff({ handoff: { id: "a" } })).toEqual({ id: "a" });
    expect(unwrapHandoff({ id: "a" })).toEqual({ id: "a" });
  });
  it("normalises list shapes", () => {
    expect(normalizeHandoffList([{ id: 1 }])).toHaveLength(1);
    expect(normalizeHandoffList({ handoffs: [{ id: 1 }] })).toHaveLength(1);
    expect(normalizeHandoffList({ items: [] })).toEqual([]);
    expect(normalizeHandoffList(null)).toEqual([]);
  });
  it("builds create body, omitting empty optionals", () => {
    expect(createHandoffBody({
      kind: " nip_extract ", instructions: " extract claims ",
      transcript: "hello", inputRefs: "lake:a, lake:b\nlake:c",
    })).toEqual({
      kind: "nip_extract", instructions: "extract claims",
      input_content: "hello",
      input_refs: ["lake:a", "lake:b", "lake:c"],
    });
    expect(createHandoffBody({ kind: "", instructions: "x" }))
      .toEqual({ kind: "generic", instructions: "x" });
    expect(parseInputRefs(" , \n")).toEqual([]);
  });
  it("builds result body with provenance + date", () => {
    const body = resultBody("{}", " Muse ", "Muse Spark",
      new Date("2027-01-01T00:00:00Z")) as any;
    expect(body.result_text).toBe("{}");
    expect(body.provenance).toEqual({
      agent: "Muse", model: "Muse Spark",
      date: "2027-01-01T00:00:00.000Z",
    });
  });
  it("summarises validation counts and errors", () => {
    expect(summarizeValidation({
      valid: true, errors: [], counts: { claims: 3, entities: 2 },
    })).toBe("Valid · 3 claims · 2 entities");
    expect(summarizeValidation({
      valid: false, errors: [{ path: "$.claims[0]", message: "bad" }],
      counts: { claims: 0 },
    })).toBe("Invalid · 1 error · 0 claims");
    expect(summarizeValidation(null)).toBe("Not validated yet");
  });
  it("gates accept on validity and terminal status", () => {
    expect(canAccept({ id: "a", status: "created" },
      { valid: true })).toBe(true);
    expect(canAccept({ id: "a", status: "result_received" },
      { valid: false })).toBe(false);
    expect(canAccept({ id: "a", status: "accepted" },
      { valid: true })).toBe(false);
    expect(canAccept({ id: "a", status: "created" }, null)).toBe(false);
    expect(canAccept({ id: "a", status: "pending_review" }, null))
      .toBe(true);
    expect(statusLabel("result_received")).toBe("result received");
  });
  it("renders preview and embedded packet fallbacks", () => {
    expect(previewText("text")).toBe("text");
    expect(previewText({ claims: 1 })).toContain('"claims": 1');
    expect(previewText(null)).toBe("");
    expect(embeddedPacketText({ packet: "# packet" })).toBe("# packet");
    expect(embeddedPacketText({ packet: { id: "a" } }))
      .toContain('"id": "a"');
    expect(embeddedPacketText({})).toBe("");
  });
});
