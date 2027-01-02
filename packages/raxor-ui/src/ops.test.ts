import { describe, expect, it } from "vitest";
import { buildTraceSpans, replayEvents } from "./ops";

const ev = (seq: number, at: string, payload: any) => ({
  sequence: seq, kind: payload.type, created_at: at,
  payload_json: JSON.stringify(payload),
});
const T = (s: number) => `2026-12-24T00:00:${String(s).padStart(2, "0")}.000Z`;
const events = [
  ev(1, T(0), { type: "RUN_STARTED", runId: "r1" }),
  ev(2, T(1), { type: "REASONING_MESSAGE_START" }),
  ev(3, T(3), { type: "REASONING_MESSAGE_CONTENT", delta: "thinking" }),
  ev(4, T(4), { type: "REASONING_MESSAGE_END" }),
  ev(5, T(4), { type: "TOOL_CALL_START", toolCallId: "tc-1", toolCallName: "shell" }),
  ev(6, T(4), { type: "TOOL_CALL_ARGS", toolCallId: "tc-1",
    delta: JSON.stringify({ title: "Run shell command", kind: "execute" }) }),
  ev(7, T(5), { type: "CUSTOM", name: "raxor.approval.requested",
    value: { approvalId: "ap1", capability: "shell.exec" } }),
  ev(8, T(9), { type: "CUSTOM", name: "raxor.approval.decided",
    value: { approvalId: "ap1", decision: "allow_once" } }),
  ev(9, T(10), { type: "TOOL_CALL_RESULT", toolCallId: "tc-1", content: "hello" }),
  ev(10, T(10), { type: "TEXT_MESSAGE_START" }),
  ev(11, T(11), { type: "TEXT_MESSAGE_CONTENT", delta: "Done." }),
  ev(12, T(12), { type: "TEXT_MESSAGE_END" }),
  ev(13, T(12), { type: "RUN_FINISHED" }),
];
const run = { id: "r1", status: "completed", started_at: T(0), completed_at: T(12) };

describe("D1 trace waterfall", () => {
  it("spans ordered with fixture durations, approval wait distinct", () => {
    const spans = buildTraceSpans(events, [], run);
    expect(spans[0].kind).toBe("run");
    expect(spans[0].durationMs).toBe(12000);
    const by = (k: string) => spans.find((s) => s.kind === k)!;
    expect(by("reasoning").durationMs).toBe(3000);
    expect(by("tool").durationMs).toBe(6000);
    expect(by("approval-wait").durationMs).toBe(4000);
    expect(by("approval-wait").label).toContain("shell.exec");
    expect(by("text").durationMs).toBe(2000);
    const starts = spans.slice(1).map((s) => s.startMs);
    expect([...starts].sort((a, b) => a - b)).toEqual(starts);
  });
});

describe("D2 replay", () => {
  it("reconstructs parts identical to live render inputs", () => {
    const parts = replayEvents(events);
    expect(parts.map((p) => p.type)).toEqual(
      ["reasoning", "tool-call", "data", "data", "text"]);
    expect(parts[1].args.title).toBe("Run shell command");
    expect(parts[1].result).toBe("hello");
    expect(parts[4].text).toBe("Done.");
  });
  it("cursor limits replay (no side effects, pure)", () => {
    const parts = replayEvents(events, 6);
    expect(parts.map((p) => p.type)).toEqual(["reasoning", "tool-call"]);
    expect(parts[1].result).toBeUndefined();
  });
});

import { formatRollupLine } from "./ops";
describe("task metrics rollup line", () => {
  it("unknown stays dash, coverage shown", () => {
    const line = formatRollupLine({
      leaves: 2, completed: 1, failed: 1, duration_ms: 1500,
      duration_reported: 1, input_tokens: 100, output_tokens: null,
      tokens_reported: 1, cost_by_currency: { USD: 0.5 },
      quota_used_by_unit: { requests: 1 }, quality_mean: 0.9,
      quality_reported: 1, qa_passed: 1, qa_failed: 0,
      retries: 1, errors: 2, cpu_ms: null, peak_rss_bytes: null,
    });
    expect(line).toContain("2 leaves (1 ok / 1 failed)");
    expect(line).toContain("out —");
    expect(line).toContain("USD 0.5000");
    expect(line).toContain("quality 0.90 (1 reported)");
  });
});
