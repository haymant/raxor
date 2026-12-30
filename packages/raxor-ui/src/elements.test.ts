import { describe, expect, it } from "vitest";
import {
  daySeparatorLabel, formatElapsed, modelSelectorState,
  resolveContextRing, sameDay,
} from "./elements";

describe("context ring limit resolution", () => {
  it("explicit LLM profile limit wins over stale ACP usage", () => {
    expect(resolveContextRing({
      limit: 65536, estimatedTokens: 5671,
      usage: { used: 5671, size: 128000 },
    })).toEqual({ tokens: 5671, limit: 65536, real: false });
  });
  it("live server context wins over thread estimate (LI 2026-12-28)", () => {
    // Ring showed 4,641 thread-text estimate while ~9,435 tokens
    // prefilled: live provider-projected count must drive it.
    expect(resolveContextRing({
      limit: 32000, estimatedTokens: 4641,
      live: { tokens: 9435, limitTokens: 32000, triggerTokens: 22323,
        source: "provider_projected", turn: 27 },
    })).toEqual({ tokens: 9435, limit: 32000, real: true,
      sourceLabel: "Projected from provider-reported input_tokens "
        + "+ message/tool-result delta since.",
      trigger: 22323 });
    expect(resolveContextRing({
      limit: 32000, estimatedTokens: 4641,
      live: { tokens: 7000, source: "estimate_incl_schemas" },
    }).real).toBe(false);
  });
  it("persisted provider count survives reload, live wins over it", () => {
    // LI 2026-12-28 screenshot: ring 4,643/32,000 thread estimate
    // while 13,311 prefilled. After reload there is no live
    // /context state, so last_context must drive the ring.
    const persisted = { tokens: 13311, source: "provider_reported",
      model: "fake-llm-1", timestamp_ms: 1000, request_order: 3 };
    expect(resolveContextRing({
      limit: 32000, estimatedTokens: 4643, persisted,
    })).toEqual({ tokens: 13311, limit: 32000, real: true,
      sourceLabel: "Provider-reported input_tokens from the last "
        + "completed provider request (persisted; the live count "
        + "takes over during a run). Model: fake-llm-1." });
    // Live state during the next run wins over the persisted count.
    expect(resolveContextRing({
      limit: 32000, estimatedTokens: 4643, persisted,
      live: { tokens: 14000, limitTokens: 32000,
        source: "provider_projected", turn: 4 },
    }).tokens).toBe(14000);
    // A non-provider-reported persisted value is never relabelled.
    expect(resolveContextRing({
      limit: 32000, estimatedTokens: 4643,
      persisted: { tokens: 13311, source: "estimated" },
    })).toEqual({ tokens: 4643, limit: 32000, real: false });
    // Without an explicit limit, live ACP usage stays ahead of a
    // persisted direct-LLM count; with no ACP usage it is used.
    expect(resolveContextRing({
      estimatedTokens: 10, persisted,
      usage: { used: 900, size: 128000 },
    })).toEqual({ tokens: 900, limit: 128000, real: true });
    expect(resolveContextRing({ estimatedTokens: 10, persisted }))
      .toMatchObject({ tokens: 13311, limit: 64000, real: true });
  });
  it("ACP usage drives the ring without an explicit limit", () => {
    expect(resolveContextRing({
      estimatedTokens: 10, usage: { used: 900, size: 128000 },
    })).toEqual({ tokens: 900, limit: 128000, real: true });
    expect(resolveContextRing({ estimatedTokens: 10 }))
      .toEqual({ tokens: 10, limit: 64000, real: false });
  });
});

describe("B9 timestamps", () => {
  const now = new Date(2026, 11, 24, 12, 0);
  it("labels today/yesterday/older", () => {
    expect(daySeparatorLabel(new Date(2026, 11, 24, 9), now)).toBe("Today");
    expect(daySeparatorLabel(new Date(2026, 11, 23, 23), now)).toBe("Yesterday");
    expect(daySeparatorLabel(new Date(2026, 11, 20, 9), now)).toContain("Dec 20");
  });
  it("sameDay + elapsed formatting", () => {
    expect(sameDay(new Date(2026, 0, 1, 23), new Date(2026, 0, 1, 1))).toBe(true);
    expect(sameDay(new Date(2026, 0, 1), new Date(2026, 0, 2))).toBe(false);
    expect(formatElapsed(450)).toBe("450ms");
    expect(formatElapsed(2500)).toBe("2.5s");
    expect(formatElapsed(65000)).toBe("1m 5s");
  });
});

describe("B5 model selector state", () => {
  it("agent model option wins", () => {
    const opt = { id: "model", category: "model" };
    expect(modelSelectorState([opt], "profile-model"))
      .toEqual({ kind: "select", option: opt });
  });
  it("profile model read-only fallback, else none", () => {
    expect(modelSelectorState([], "gpt-x"))
      .toEqual({ kind: "readonly", model: "gpt-x" });
    expect(modelSelectorState([])).toEqual({ kind: "none" });
  });
});

import { effortOption, isEffortOption, isGuardrailNotice } from "./elements";
describe("C5 effort + guardrail", () => {
  it("effort recognized by id/category, absent means no control", () => {
    expect(isEffortOption({ id: "effort" })).toBe(true);
    expect(isEffortOption({ id: "x", category: "thought_level" })).toBe(true);
    expect(isEffortOption({ id: "model", category: "model" })).toBe(false);
    expect(effortOption([{ id: "model" }])).toBeUndefined();
    expect(effortOption([{ id: "effort" }])?.id).toBe("effort");
  });
  it("diagnostics spell out model/effort exposure + categories", () => {
    const summary = acpShapeSummary({
      modes: { currentModeId: "agent",
        availableModes: [{ id: "agent", name: "Agent" }] },
      configOptions: [
        { id: "permissions", category: "permissions",
          kind: { type: "select", currentValue: "allow-all",
            options: [{ value: "allow-all" }] } },
      ],
    });
    expect(summary).toContain("categories=permissions");
    expect(summary).toContain("model=NOT exposed");
    expect(summary).toContain("effort=NOT exposed");
  });
  it("guardrail only when agent says so", () => {
    expect(isGuardrailNotice({ severity: "guardrail" })).toBe(true);
    expect(isGuardrailNotice({ severity: "content_filter" })).toBe(true);
    expect(isGuardrailNotice({ severity: "info", title: "hi" })).toBe(false);
    expect(isGuardrailNotice(undefined)).toBe(false);
  });
});

import { formatCost } from "./elements";
describe("B6 usage totals formatting", () => {
  it("cost exactly as reported, absent cost is empty", () => {
    expect(formatCost({ amount: 0.0123, currency: "USD" })).toBe("USD 0.0123");
    expect(formatCost({ amount: 1.5 })).toBe("1.5000");
    expect(formatCost(null)).toBe("");
    expect(formatCost({ currency: "USD" })).toBe("");
  });
});

import { configOptionParts, normalizeConfigOptions, normalizeModes } from "./elements";
describe("config option shape normalization", () => {
  it("flat, nested kind, grouped, string choices", () => {
    expect(configOptionParts({ id: "model", type: "select", currentValue: "a",
      options: [{ value: "a", name: "A" }] }).options)
      .toEqual([{ value: "a", name: "A", description: undefined }]);
    expect(configOptionParts({ id: "permissions",
      kind: { type: "select", currentValue: "manual",
        options: [{ group: "g", options: ["manual", "auto"] }] } }))
      .toMatchObject({ current: "manual",
        options: [{ value: "manual" }, { value: "auto" }] });
    expect(configOptionParts({ id: "x", kind: "boolean", currentValue: true })
      .isBoolean).toBe(true);
  });
  it("modes object/array and config map", () => {
    expect(normalizeModes({ modes: { availableModes: [{ id: "agent" }] } }))
      .toEqual([{ id: "agent", name: "agent" }]);
    expect(normalizeModes({ availableModes: [{ id: "ask", label: "Ask" }] }))
      .toEqual([{ id: "ask", label: "Ask", name: "Ask" }]);
    expect(normalizeConfigOptions({ configOptions: {
      model: { currentValue: "a", options: ["a"] } } }))
      .toEqual([{ id: "model", currentValue: "a", options: ["a"] }]);
  });
});

import { acpShapeSummary } from "./elements";
describe("acp shape diagnostics", () => {
  it("summarizes modes/configs, sanitized", () => {
    const s = acpShapeSummary({
      modes: { availableModes: [{ id: "agent" }], currentModeId: "agent" },
      configOptions: [{ id: "permissions", category: "permissions",
        currentValue: "manual", options: ["manual", "auto"] }],
      secretThing: "should-not-appear-value",
    });
    expect(s).toContain("modes (1): agent");
    expect(s).toContain("id=permissions category=permissions");
    expect(s).not.toContain("should-not-appear-value");
    // Copilot-like: modes present, no model -> summary shows absence
    expect(s).not.toContain("id=model");
  });
});

import { hasReportedUsage, requestUsageLines } from "./elements";
describe("request-delta usage (direct LLM, no ACP events)", () => {
  // Shape of GET /conversations/{id}/usage for an LLM-only
  // conversation: zero ACP usage_events, request_usage populated
  // (usage_summary_json over usage_records).
  const llmOnly = {
    events: 0, run_count: 0, runs: [], cost_totals: [],
    latest: { used: null, size: null, cost: null },
    request_usage: {
      reconciles: true, discrepancies: [], by_task: {},
      stats: {
        request_count: 3, delta_request_count: 3, snapshot_count: 0,
        input_tokens: 1200, output_tokens: 300, cached_tokens: 50,
        input_complete: true, output_complete: false,
        cached_complete: true, completeness: "partial",
        provider_reported_requests: 2, tokenizer_counted_requests: 0,
        estimated_requests: 1,
        cost_delta_totals: [{ amount: 0.0123, currency: "USD" }],
        latest_snapshot: null,
        by_provider_model: [{
          provider_id: "openai", model: "gpt-x", request_count: 3,
          input_tokens: 1200, output_tokens: 300, cached_tokens: 50,
        }],
      },
    },
  };

  it("LLM-only conversation has usage; lines label deltas", () => {
    expect(hasReportedUsage(llmOnly)).toBe(true);
    const lines = requestUsageLines(llmOnly.request_usage);
    expect(lines[0]).toBe(
      "Input 1,200 · output ≥300 · cached 50 tokens over "
      + "3 requests (per-request deltas, summed)");
    expect(lines).toContain("Reported cost delta: USD 0.0123");
    expect(lines).toContain(
      "Accounting: provider-reported 2 · estimated 1");
    expect(lines).toContain(
      "openai/gpt-x: 3 requests · in 1,200 · out 300");
  });

  it("snapshots are latest-only, never summed into deltas", () => {
    const lines = requestUsageLines({
      reconciles: true,
      stats: {
        request_count: 2, delta_request_count: 0, snapshot_count: 2,
        input_tokens: null, output_tokens: null, cached_tokens: null,
        cost_delta_totals: [], by_provider_model: [],
        latest_snapshot: {
          context_used_tokens: 900, context_size_tokens: 128000,
          cost_amount: 2.5, cost_currency: "USD",
        },
      },
    });
    expect(lines).toEqual([
      "2 snapshots (cumulative, latest only — not summed)"
      + ": 900 / 128,000 tokens · USD 2.5000",
    ]);
  });

  it("empty ledgers stay empty (panel shows 'no usage yet')", () => {
    expect(hasReportedUsage({ events: 0 })).toBe(false);
    expect(hasReportedUsage(null)).toBe(false);
    expect(hasReportedUsage({ events: 2 })).toBe(true);
    expect(requestUsageLines(undefined)).toEqual([]);
    expect(requestUsageLines({ stats: { request_count: 0 } }))
      .toEqual([]);
    // Unknown token fields are unknown, never zero.
    const lines = requestUsageLines({
      stats: {
        request_count: 1, delta_request_count: 1, snapshot_count: 0,
        input_tokens: null, output_tokens: 10,
        input_complete: false, output_complete: true,
        cost_delta_totals: [], by_provider_model: [],
      },
    });
    expect(lines[0]).toContain("Input unknown · output 10");
  });
});

import { backgroundProcessInfo } from "./elements";
describe("background process result parsing", () => {
  it("extracts pid/log/url from detached bash result", () => {
    expect(backgroundProcessInfo(
      "[background process] pid=4242 running log=.raxor/logs/bash-1.log url=http://127.0.0.1:5173/ ready=yes"))
      .toEqual({ pid: 4242, log: ".raxor/logs/bash-1.log",
        url: "http://127.0.0.1:5173/" });
    expect(backgroundProcessInfo("plain output")).toBeNull();
  });
});

import { grantDisplay } from "./elements";

describe("grants dialog scope/pattern/expiry", () => {
  const now = new Date("2026-12-27T12:00:00Z");
  it("parses scoped storage encoding", () => {
    expect(grantDisplay({ capability: "fs.write",
      target_pattern: "scope:directory@session", target_path: "/ws/src" }, now))
      .toMatchObject({ scope: "directory", scopeLabel: "directory",
        pattern: "/ws/src/*", lifetime: "session",
        expiryLabel: "expires with session",
        expired: false });
    expect(grantDisplay({ capability: "fs.write",
      target_pattern: "scope:exact@session", target_path: "/ws/src/a.rs" }, now)
      .pattern).toBe("/ws/src/a.rs");
    expect(grantDisplay({ capability: "fs.read",
      target_pattern: "scope:workspace@workspace", target_path: "/ws" }, now))
      .toMatchObject({ pattern: "/ws/*", lifetime: "workspace",
        expiryLabel: "bound to workspace" });
    expect(grantDisplay({ capability: "shell.exec",
      target_pattern: "scope:directory@workspace:npm run *",
      target_path: "/ws" }, now))
      .toMatchObject({ scope: "directory",
        pattern: "npm run *" });
    expect(grantDisplay({ capability: "shell.exec",
      target_pattern: "scope:exact@session:npm run build",
      target_path: "/ws" }, now).pattern).toBe("npm run build");
    expect(grantDisplay({ capability: "net.access",
      target_pattern: "scope:capability@none", target_path: null }, now))
      .toMatchObject({ scope: "capability",
        scopeLabel: "capability-wide", pattern: "*" });
  });
  it("legacy rows + expiry", () => {
    expect(grantDisplay({ capability: "fs.write",
      target_pattern: null, target_path: "/ws" }, now))
      .toMatchObject({ scope: "legacy", pattern: "/ws" });
    expect(grantDisplay({ capability: "fs.write",
      target_pattern: null, target_path: null }, now))
      .toMatchObject({ scopeLabel: "legacy (capability-wide)",
        pattern: "*" });
    const future = grantDisplay({ capability: "fs.read",
      target_pattern: "scope:workspace", target_path: "/ws",
      expires_at: "2027-01-15T00:00:00Z" }, now);
    expect(future.expired).toBe(false);
    expect(future.expiryLabel).toContain("expires");
    const past = grantDisplay({ capability: "fs.read",
      target_pattern: "scope:workspace", target_path: "/ws",
      expires_at: "2026-01-01T00:00:00Z" }, now);
    expect(past).toMatchObject({ expired: true,
      expiryLabel: "expired 2026-01-01" });
  });
});

describe("effective window ring", () => {
  it("live effective limit wins when no explicit profile limit", () => {
    expect(resolveContextRing({
      estimatedTokens: 53000,
      live: { tokens: 53000, limitTokens: 65536, triggerTokens: 31744,
        source: "provider_reported", turn: 9 },
    })).toMatchObject({ tokens: 53000, limit: 65536, trigger: 31744 });
  });
  it("explicit profile limit wins over stale live limit (LI 2026-12-29)", () => {
    // Both windows edited to 128k after a run whose live state
    // still carries limitTokens 64000: ring must show 128k.
    expect(resolveContextRing({
      limit: 128000, estimatedTokens: 1000,
      live: { tokens: 53000, limitTokens: 64000,
        source: "provider_reported", turn: 9 },
    })).toMatchObject({ tokens: 53000, limit: 128000 });
    expect(resolveContextRing({
      limit: 128000, estimatedTokens: 1000,
      persisted: { tokens: 53000, source: "provider_reported" },
    })).toMatchObject({ tokens: 53000, limit: 128000 });
  });
});

import {
  encodeNoticeLabels, encodePartKinds, encodeReasoningLines,
  encodeToolAnchors,
  humanToolLabel, isAutoGrantedApprovalPart, isStatusNoticePart,
  segmentSummaryLabel, summarizeSegmentIndices,
  summarizeToolGroupIndices, toolGroupAttention, toolGroupPath,
} from "./elements";
describe("tool group labels + auto-open (LI 2026-12-29)", () => {
  it("plain-English tensed labels, human title wins", () => {
    expect(humanToolLabel({ toolName: "fetch_user_db_v2", status: "running" }))
      .toBe("Searching records");
    expect(humanToolLabel({ toolName: "fetch_user_db_v2", status: "complete" }))
      .toBe("Searched records");
    expect(humanToolLabel({ toolName: "grep", status: "running" }))
      .toBe("Searching code");
    expect(humanToolLabel({ toolName: "bash", status: "complete" }))
      .toBe("Ran command");
    expect(humanToolLabel({ toolName: "delegate", status: "running" }))
      .toBe("Delegating sub-task");
    expect(humanToolLabel({ toolName: "read", title: "Read README.md",
      status: "complete" })).toBe("Read README.md");
    expect(humanToolLabel({ toolName: "validate_schema", status: "running" }))
      .toBe("Validating schema");
  });
  it("auto-open only on error or approval", () => {
    expect(toolGroupAttention({ requiresAction: 1 }, { type: "running" })).toBe(true);
    expect(toolGroupAttention({ incomplete: 1 },
      { type: "incomplete", reason: "error" })).toBe(true);
    expect(toolGroupAttention({ running: 3 }, { type: "running" })).toBe(false);
    expect(toolGroupAttention({ complete: 9 }, { type: "complete" })).toBe(false);
    expect(toolGroupAttention({ incomplete: 1 },
      { type: "incomplete", reason: "cancelled" })).toBe(false);
  });
  it("auto-granted notes fold into group-tool, live and reload alike", () => {
    const tool = { type: "tool-call", toolName: "bash" };
    const note = { type: "data", name: "raxor.approval.auto_granted",
      data: { capability: "shell.exec", toolTitle: "bash" } };
    // Live order (notes appended after calls) and reload order
    // (notes interleaved) must summarise identically.
    const live = [tool, tool, tool, tool, note, note, note, note];
    const reload = [note, tool, note, tool, note, tool, note, tool];
    for (const parts of [live, reload]) {
      expect(parts.map((p) => toolGroupPath(p,
        p.type === "tool-call" ? ["group-segment", "group-tool"] : [])))
        .toEqual(parts.map(() => ["group-segment", "group-tool"]));
      expect(summarizeToolGroupIndices(encodePartKinds(parts),
        parts.map((_, i) => i)))
        .toMatchObject({ tools: 4, autoGranted: 4, notices: 0 });
    }
    // Human decision points stay standalone segment boundaries.
    for (const name of ["raxor.approval.requested",
      "raxor.approval.decided"]) {
      const part = { type: "data", name };
      expect(isAutoGrantedApprovalPart(part)).toBe(false);
      expect(toolGroupPath(part, [])).toEqual([]);
    }
    expect(isAutoGrantedApprovalPart(note)).toBe(true);
    expect(encodePartKinds([tool, note, { type: "text" }])).toBe("TA.");
    expect(summarizeToolGroupIndices("", [0, 1]))
      .toMatchObject({ tools: 2, autoGranted: 0 });
    // Status notices (adaptive prefill / compaction) + transient
    // prefill heartbeats fold the same way, latest notice wins
    // the summary, in live (appended) and reload (interleaved)
    // order alike.
    const adaptive = { type: "data", name: "raxor.retry", data: {
      detail: "prefill took 88.0s; trigger 50% -> 40%" } };
    const compacted = { type: "data", name: "raxor.compaction",
      data: { detail: "Context compacted" } };
    const heartbeat = { type: "data", name: "raxor.prefill",
      data: { phase: "prefill" } };
    const liveN = [tool, tool, adaptive, compacted, heartbeat];
    const reloadN = [adaptive, tool, heartbeat, compacted, tool];
    for (const parts of [liveN, reloadN]) {
      expect(parts.map((p) => toolGroupPath(p,
        p.type === "tool-call" ? ["group-segment", "group-tool"] : [])))
        .toEqual(parts.map(() => ["group-segment", "group-tool"]));
      const summary = summarizeToolGroupIndices(
        encodePartKinds(parts), parts.map((_, i) => i),
        JSON.parse(encodeNoticeLabels(parts)));
      expect(summary).toMatchObject({ tools: 2, notices: 2,
        heartbeats: 1 });
    }
    expect(summarizeToolGroupIndices(encodePartKinds(reloadN),
      reloadN.map((_, i) => i),
      JSON.parse(encodeNoticeLabels(reloadN))).latestNotice)
      .toBe("Context compacted");
    expect(isStatusNoticePart(adaptive)).toBe(true);
    expect(isStatusNoticePart(heartbeat)).toBe(false);
  });
});

describe("reasoning segment fold (LI 2026-12-29)", () => {
  it("reasoning+tools summarise as one segment, latest line only", () => {
    const parts = [
      { type: "reasoning", text: "Check store first.\nNow chart actions:" },
      { type: "tool-call", toolName: "grep" },
      { type: "reasoning", text: "All APIs confirmed. Writing files." },
      { type: "tool-call", toolName: "write" },
      { type: "tool-call", toolName: "bash" },
    ];
    const seg = summarizeSegmentIndices(encodePartKinds(parts),
      parts.map((_, i) => i), JSON.parse(encodeReasoningLines(parts)));
    expect(seg).toEqual({ reasoning: 2, tools: 3,
      latestReasoning: "Writing files." });
    expect(segmentSummaryLabel(seg, true)).toBe(
      "Thinking… · 2 steps · 3 tool calls · "
      + "Writing files.");
    expect(segmentSummaryLabel(seg, false)).toContain("Thought ·");
    expect(encodePartKinds(parts)).toBe("RTRTT");
    // Tool-only segment: no reasoning, caller renders drawer direct.
    expect(summarizeSegmentIndices("TT", [0, 1]).reasoning).toBe(0);
  });
  it("merged legacy rounds: summary is latest sentence only", () => {
    // One live-merged reasoning part, rounds concatenated with
    // no separator (LI 2026-12-29 example shape).
    const parts = [{ type: "reasoning",
      text: "Wire everything together.The missing pieces are App.tsx."
        + "First, let me check the Tailwind config:" }];
    expect(JSON.parse(encodeReasoningLines(parts)))
      .toEqual(["First, let me check the Tailwind config:"]);
    const broken = [{ type: "reasoning",
      text: "Round one.\n\nAll APIs confirmed. Writing files." }];
    expect(JSON.parse(encodeReasoningLines(broken)))
      .toEqual(["Writing files."]);
  });
});

describe("folded group anchors (mount-on-open)", () => {
  it("encodes tool anchors aligned with part indices", () => {
    const parts = [
      { type: "reasoning", text: "hmm" },
      { type: "tool-call", toolCallId: "tc1" },
      { type: "text", text: "done" },
      { type: "tool-call", toolCallId: "tc2" },
    ];
    expect(JSON.parse(encodeToolAnchors(parts, "m9")))
      .toEqual(["", "tool:m9:tc1", "", "tool:m9:tc2"]);
    // Cached by parts identity: same result, no rescan needed.
    expect(encodeToolAnchors(parts, "m9"))
      .toBe(encodeToolAnchors(parts, "m9"));
  });
});
