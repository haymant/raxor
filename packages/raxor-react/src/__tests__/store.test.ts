import { describe, expect, it } from "vitest";
import { applyJsonPatch, initialState, reduce } from "../store";
import { renderMarkdown } from "../components";

describe("event reducer", () => {
  it("streams text and tool calls", () => {
    let s = reduce(initialState, { type: "RUN_STARTED", runId: "r1" });
    s = reduce(s, { type: "TEXT_MESSAGE_START", messageId: "m1", role: "assistant" });
    s = reduce(s, { type: "TEXT_MESSAGE_CONTENT", messageId: "m1", delta: "Hel" });
    s = reduce(s, { type: "TEXT_MESSAGE_CONTENT", messageId: "m1", delta: "lo" });
    s = reduce(s, { type: "TOOL_CALL_START", toolCallId: "t1", toolCallName: "shell" });
    s = reduce(s, { type: "TOOL_CALL_ARGS", toolCallId: "t1", delta: '{"cmd":"ls"}' });
    s = reduce(s, { type: "TOOL_CALL_RESULT", toolCallId: "t1", content: "ok" });
    s = reduce(s, { type: "RUN_FINISHED", outcome: { type: "success" } });
    expect(s.messages[0].content).toBe("Hello");
    expect(s.toolCalls.t1.args).toEqual({ cmd: "ls" });
    expect(s.toolCalls.t1.status).toBe("complete");
    expect(s.runStatus).toBe("idle");
  });
  it("interrupt outcome surfaces approvals", () => {
    let s = reduce(initialState, { type: "CUSTOM", name: "raxor.approval.requested",
      value: { approvalId: "a1", capability: "shell.exec" } });
    s = reduce(s, { type: "RUN_FINISHED",
      outcome: { type: "interrupt", interrupts: [{ id: "a1", reason: "approval" }] } });
    expect(s.runStatus).toBe("waiting_approval");
    expect(s.interrupts[0].capability).toBe("shell.exec");
  });
  it("state snapshot + delta", () => {
    let s = reduce(initialState, { type: "STATE_SNAPSHOT", snapshot: { plan: [] } });
    s = reduce(s, { type: "STATE_DELTA", delta: [{ op: "replace", path: "/plan", value: [{ content: "x" }] }] });
    expect((s.sharedState.plan as any[])[0].content).toBe("x");
  });
  it("json patch add/remove", () => {
    expect(applyJsonPatch({ a: [1] }, [{ op: "add", path: "/a/-", value: 2 }])).toEqual({ a: [1, 2] });
    expect(applyJsonPatch({ a: 1, b: 2 }, [{ op: "remove", path: "/b" }])).toEqual({ a: 1 });
  });
  it("markdown escapes html", () => {
    expect(renderMarkdown("<script>x</script> **b**")).not.toContain("<script>");
    expect(renderMarkdown("**b**")).toContain("<strong>b</strong>");
  });
});
