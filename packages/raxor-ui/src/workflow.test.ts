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

  it("version = writes only; readonly enrich/observe keep version", () => {
    const built = buildToolNet(parts, approvals)!;
    const names = built.net.places.map((p) => p.name);
    expect(names).toContain("context v0");
    expect(names).toContain("context v1"); // only the side-effect bumps
    expect(names).not.toContain("context v2");
    expect(built.tokens[0].payload.version).toBe(1);
    expect(built.tokens[0].payload.incorporated.length).toBeGreaterThan(0);
    const labels = built.net.arcs!.map((a) => a.label ?? "");
    expect(labels.some((l) => l.startsWith("readonly · enrich")
      && l.includes("unchanged"))).toBe(true);
    expect(labels.some((l) => l.startsWith("readonly · observe"))).toBe(true);
    expect(labels.some((l) => /v\d+→v\d+/.test(l)
      && l.includes("enrich"))).toBe(false);
    // Readonly transition returns to the same context place.
    const enrich = built.net.transitions
      .find((tr) => tr.tool_class === "enrich-context")!;
    expect(enrich.outputs).toEqual(enrich.inputs);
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
    expect(built.net.places.filter((pl) => !pl.source)).toHaveLength(1);
    expect(built.net.places.some((pl) => pl.source === "worktree")).toBe(true);
    expect(built.net.places[0].name).toBe("context v0…v6"); // 5 edits + 1 exec writes; 12 reads readonly
    expect(built.net.places[0].detail?.versions).toBe(6);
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
    expect(nodes).toBeLessThanOrEqual(8 + 2 * MAX_CONCISE_GROUPS);
    const total = built.net.transitions
      .reduce((n, t) => n + (t.detail?.count ?? 0), 0);
    expect(total).toBe(600);
  });

  it("observe does not bump the collapsed version count", () => {
    const built = buildConciseToolNet(
      [mk(1, "other", "Check status"), mk(2, "other", "List sessions")], [])!;
    expect(built.net.places[0].name).toBe("context v0");
  });

  it("20 readonly reads keep context v0; provenance lists incorporated", () => {
    const parts = [
      ...Array.from({ length: 18 }, (_, i) =>
        mk(i, "read", `Viewing file-${i}.md`)),
      mk(30, "search", "Finding files"), mk(31, "search", "Finding tests"),
    ];
    const built = buildConciseToolNet(parts, [])!;
    expect(built.net.places[0].name).toBe("context v0");
    expect(built.net.places[0].detail?.versions).toBe(0);
    expect(built.tokens[0].payload.version).toBe(0);
    expect(built.tokens[0].payload.incorporated).toHaveLength(20);
    const labels = built.net.arcs!.map((a) => a.label ?? "");
    expect(labels.some((l) => l.includes("readonly · enrich")
      && l.includes("version unchanged"))).toBe(true);
    expect(labels.some((l) => /v0→v/.test(l))).toBe(false);
    expect(built.net.places[0].detail?.provenance?.join(" "))
      .toContain("incorporated");
  });
});

import { classifyToolSource, deriveWorktreeToken } from "./workflow";

describe("classified source places + readonly arcs", () => {
  const opts = { workspaceRoot: "/Users/x/repo", workspaceName: "repo" };
  const mk = (title: string, kind: string, input?: any, result?: any) => ({
    type: "tool-call", toolCallId: title,
    args: { title, kind, status: "completed", input }, result,
  });

  it("classifies source by target", () => {
    expect(classifyToolSource(mk("Read README.md", "read", { path: "README.md" }), opts).source)
      .toBe("worktree");
    expect(classifyToolSource(mk("Read /Users/x/repo/src/a.ts", "read",
      { path: "/Users/x/repo/src/a.ts" }), opts).source).toBe("worktree");
    expect(classifyToolSource(mk("Read /etc/hosts", "read",
      { path: "/etc/hosts" }), opts).source).toBe("external");
    expect(classifyToolSource(mk("Fetch https://example.com/docs", "fetch"), opts).source)
      .toBe("web");
    expect(classifyToolSource(mk("Load artifact abc", "read"), opts).source)
      .toBe("lake");
    expect(classifyToolSource(mk("Recall memory of prior chat", "other"), opts).source)
      .toBe("session");
  });

  it("readonly dashed arcs from source places; observe not incorporated", () => {
    const parts = [
      mk("Read README.md", "read", { path: "README.md" }),
      mk("Fetch https://example.com", "fetch"),
      mk("Check status", "other"),
    ];
    const built = buildToolNet(parts, [], opts)!;
    const srcs = built.net.places.filter((pl) => pl.source).map((pl) => pl.source);
    expect(srcs).toContain("worktree");
    expect(srcs).toContain("web");
    const ro = built.net.arcs!.filter((a) => a.arc_kind === "readonly");
    expect(ro).toHaveLength(3);
    expect(ro.some((a) => a.from === "source:worktree")).toBe(true);
    const observe = ro.find((a) => a.label?.includes("observe"))!;
    expect(observe.detail?.bound).toContainEqual(["incorporated", "no"]);
    // source tokens present, never consumed: one per source place
    expect(built.tokens.some((t) => t.placeKey === "source:worktree")).toBe(true);
  });

  it("worktree token versions on writes; commits are provenance", () => {
    const parts = [
      mk("Read README.md", "read", { path: "README.md" }),
      mk("Write summary.md", "edit", { path: "summary.md" }),
      mk("Run git commit", "execute", { command: "git commit -m x" },
        "[main abc1234] x"),
      mk("Write notes.md", "edit", { path: "notes.md" }),
    ];
    const wt = deriveWorktreeToken(parts, opts);
    expect(wt.version).toBe(2); // two writes; commit is not a write bump
    expect(wt.head).toBe("abc1234");
    expect(wt.branch).toBe("main");
    expect(wt.commits).toHaveLength(1);
    expect(wt.dirtyWrites).toBe(1); // one write since commit
    const built = buildConciseToolNet(parts, [], opts)!;
    const place = built.net.places.find((pl) => pl.source === "worktree")!;
    expect(place.sublabel).toContain("main");
    expect(place.sublabel).toContain("abc1234");
    expect(place.detail?.provenance?.some((t) => t.includes("commit abc1234")))
      .toBe(true);
    // aggregation is by source+class: Read and Write stay separate
    const names = built.net.transitions.map((t) => t.name);
    expect(names.some((n) => n.startsWith("Read"))).toBe(true);
    expect(names.some((n) => n.startsWith("Write"))).toBe(true);
  });
});

import { parseNodePositions } from "./workflow";

describe("dragged node position persistence", () => {
  it("round-trips valid positions", () => {
    const pos = { "p:done": { x: 120.5, y: -40 }, "t:prompt": { x: 0, y: 88 } };
    expect(parseNodePositions(JSON.stringify(pos))).toEqual(pos);
  });
  it("rejects corrupt or non-numeric entries", () => {
    expect(parseNodePositions(null)).toEqual({});
    expect(parseNodePositions("not json")).toEqual({});
    expect(parseNodePositions("[1,2]")).toEqual({});
    expect(parseNodePositions(JSON.stringify({
      "p:done": { x: "10", y: 5 },
      "t:prompt": { x: 10 },
      "p:input": { x: 1, y: 2 },
    }))).toEqual({ "p:input": { x: 1, y: 2 } });
  });
});

import { anchorsForDetail, toolAnchor } from "./workflow";
describe("diagram scroll-to-element anchors", () => {
  it("qualifies tool anchors with message id (tool ids repeat)", () => {
    expect(toolAnchor({ toolCallId: "tc-1", __messageId: "m1" }))
      .toBe("tool:m1:tc-1");
    expect(toolAnchor({ toolCallId: "tc-1" })).toBe("tool:tc-1");
  });
  it("concise aggregated node carries every grouped anchor", () => {
    const parts = Array.from({ length: 3 }, (_, i) => ({
      type: "tool-call", toolCallId: `tc-${i}`, __messageId: "m1",
      args: { title: `Read f${i}`, kind: "read", status: "completed" },
    }));
    const built = buildConciseToolNet(parts, [{
      id: "ap1", tool_call_id: "tc-0", capability: "fs.read",
      status: "approved", target_json: "{}",
    }])!;
    const read = built.net.transitions.find((t) => t.name === "Read ×3")!;
    expect(anchorsForDetail(read.detail)).toEqual(
      ["tool:m1:tc-0", "tool:m1:tc-1", "tool:m1:tc-2", "approval:ap1"]);
    const guard = built.net.transitions.find((t) => t.action === "hitl")!;
    expect(anchorsForDetail(guard.detail)).toEqual(["approval:ap1"]);
    const ctx = built.net.places.find((pl) => pl.id === "context")!;
    expect(anchorsForDetail(ctx.detail)).toContain("approval:ap1");
    const ro = built.net.arcs!.find((a) => a.arc_kind === "readonly")!;
    expect(anchorsForDetail(ro.detail)).toHaveLength(3);
  });
});

import {
  anchorsForDetail as anchors2, buildForestToolNet, derivePromptUnits,
} from "./workflow";

describe("prompt completeness: prompt/reasoning/final mapped", () => {
  const messages = [
    { id: "u1", role: "user", sequence: 1, text: "Summarize this workspace" },
    { id: "a1", role: "assistant", sequence: 2, run_id: "run1", text: "Done summary" },
    { id: "u2", role: "user", sequence: 3, text: "Now run tests" },
    { id: "a2", role: "assistant", sequence: 4, run_id: "run2", text: "Tests pass" },
  ];
  const parts = [
    { type: "reasoning", text: "Plan reads", __messageId: "a1", __partIndex: 0 },
    { type: "tool-call", toolCallId: "tc-1", __messageId: "a1", __partIndex: 1,
      args: { title: "Viewing README.md", kind: "read", status: "completed",
        input: { path: "README.md" } } },
    { type: "tool-call", toolCallId: "tc-2", __messageId: "a1", __partIndex: 2,
      args: { title: "Finding files", kind: "search", status: "completed" } },
    { type: "text", text: "Done summary", __messageId: "a1", __partIndex: 3 },
    { type: "reasoning", text: "Plan tests", __messageId: "a2", __partIndex: 0 },
    { type: "tool-call", toolCallId: "tc-1", __messageId: "a2", __partIndex: 1,
      args: { title: "Run shell command", kind: "execute", status: "completed" } },
    { type: "text", text: "Tests pass", __messageId: "a2", __partIndex: 2 },
  ];
  const approvals = [{
    id: "ap2", tool_call_id: "tc-1", run_id: "run2", capability: "shell.exec",
    status: "approved", target_json: "{}",
  }];

  it("segments units; approval allocated to second tc-1 occurrence", () => {
    const units = derivePromptUnits(messages, parts, approvals);
    expect(units).toHaveLength(2);
    expect(units[0].label).toBe("Summarize this workspace");
    expect(units[0].approvals).toHaveLength(0);
    expect(units[1].approvals).toHaveLength(1);
    expect(units[1].parts[0].__reasoningOrdinal).toBe(1);
  });

  it("detailed: prompt start, reasoning fan-out plan arcs, final answer token", () => {
    const [unit] = derivePromptUnits(messages, parts, approvals);
    const built = buildToolNet(unit.parts, unit.approvals,
      { promptUnit: unit, workspaceRoot: "/ws" })!;
    const names = built.net.transitions.map((t) => t.name);
    expect(names[0]).toContain("Prompt: Summarize");
    expect(names).toContain("Reasoning");
    expect(names).toContain("Final response");
    // Human-after stub: a next prompt exists in this fixture.
    expect(names[names.length - 1]).toContain("Human thinking");
    expect(built.net.places.some((pl) => pl.id === "done"
      && pl.name.includes("answer"))).toBe(true);
    expect(built.tokens[0].placeKey).toBe("done");
    expect(built.tokens[0].state).toBe("done");
    const plan = built.net.arcs!.filter((a) =>
      a.arc_kind === "plan" || a.arc_kind === "fork");
    expect(plan).toHaveLength(2); // reasoning fans out to both tools
    expect(plan.every((a) => a.arc_kind === "fork")).toBe(true);
    const prompt = built.net.transitions.find((t) => t.id === "prompt")!;
    expect(anchors2(prompt.detail)).toContain("message:u1");
    const reasoning = built.net.transitions
      .find((t) => t.action === "reasoning")!;
    expect(anchors2(reasoning.detail))
      .toContain("part:a1:reasoning:0");
    const final = built.net.transitions
      .find((t) => t.action === "complete")!;
    expect(anchors2(final.detail)).toContain("part:a1:text:3");
    expect(anchors2(final.detail)).toContain("message:a1");
  });

  it("concise: prompt/reasoning/final aggregated, still bounded", () => {
    const [unit] = derivePromptUnits(messages, parts, approvals);
    const built = buildConciseToolNet(unit.parts, unit.approvals,
      { promptUnit: unit, workspaceRoot: "/ws" })!;
    const names = built.net.transitions.map((t) => t.name);
    expect(names[0]).toContain("Prompt:");
    expect(names).toContain("Reasoning");
    expect(names).toContain("Final response");
    // Human-after stub: a next prompt exists in this fixture.
    expect(names[names.length - 1]).toContain("Human thinking");
    expect(built.net.arcs!.some((a) =>
      a.arc_kind === "plan" || a.arc_kind === "fork")).toBe(true);
    expect(built.tokens[0].placeKey).toBe("done");
    const nodes = built.net.places.length + built.net.transitions.length;
    expect(nodes).toBeLessThanOrEqual(9 + 2 * MAX_CONCISE_GROUPS + 4);
  });

  it("no-tool prompt still maps prompt -> reasoning -> final", () => {
    const units = derivePromptUnits(
      [{ id: "u", role: "user", sequence: 1, text: "hi" },
       { id: "a", role: "assistant", sequence: 2, text: "hello" }],
      [{ type: "reasoning", text: "think", __messageId: "a", __partIndex: 0 },
       { type: "text", text: "hello", __messageId: "a", __partIndex: 1 }],
      []);
    const built = buildConciseToolNet(units[0].parts, [],
      { promptUnit: units[0] })!;
    expect(built.net.transitions.map((t) => t.action))
      .toEqual(["prompt", "reasoning", "complete"]);
  });

  it("forest: shared sources, per-prompt subnets, capped", () => {
    const units = derivePromptUnits(messages, parts, approvals);
    const built = buildForestToolNet(units, { workspaceRoot: "/ws" })!;
    expect(built.net.forest).toBe(true);
    expect(built.net.subnets).toHaveLength(2);
    expect(built.net.places.filter((pl) => pl.source === "worktree"))
      .toHaveLength(1);
    expect(built.net.places.filter((pl) => pl.id.endsWith(":context")))
      .toHaveLength(2);
    expect(built.net.transitions.filter((t) => t.action === "prompt"))
      .toHaveLength(2);
    expect(built.net.transitions.filter((t) => t.action === "complete"))
      .toHaveLength(2);
    expect(built.tokens.filter((t) => t.placeKey.endsWith(":done")))
      .toHaveLength(2);
    const many = derivePromptUnits(
      Array.from({ length: 20 }, (_, i) => ([
        { id: `u${i}`, role: "user", sequence: i * 2 + 1, text: `p${i}` },
        { id: `a${i}`, role: "assistant", sequence: i * 2 + 2, text: "ok" },
      ])).flat(),
      Array.from({ length: 20 }, (_, i) => ({
        type: "text", text: "ok", __messageId: `a${i}`, __partIndex: 0,
      })), []);
    const capped = buildForestToolNet(many)!;
    expect(capped.net.subnets).toHaveLength(6);
    expect(capped.net.forestNote).toContain("latest 6 of 20");
  });
});

import { deriveCausalBatches, fmtGap } from "./workflow";

describe("causal order, concurrency, human thinking", () => {
  const messages = [
    { id: "u1", role: "user", sequence: 1, text: "first parallel",
      created_at: "2026-12-24T00:00:00Z" },
    { id: "a1", role: "assistant", sequence: 2, run_id: "r1",
      text: "done one", created_at: "2026-12-24T00:01:00Z" },
    { id: "u2", role: "user", sequence: 3, text: "second please",
      created_at: "2026-12-24T00:03:30Z" },
    { id: "a2", role: "assistant", sequence: 4, run_id: "r2",
      text: "done two", created_at: "2026-12-24T00:04:00Z" },
  ];
  const tool = (id: string, title: string, mid: string, i: number) => ({
    type: "tool-call", toolCallId: id, __messageId: mid, __partIndex: i,
    args: { title, kind: "read", status: "completed",
      input: { path: "README.md" } },
  });
  const parts = [
    { type: "reasoning", text: "fan out", __messageId: "a1", __partIndex: 0 },
    tool("t1", "Viewing alpha.md", "a1", 1),
    tool("t2", "Viewing beta.md", "a1", 2),
    tool("t3", "Finding gamma", "a1", 3),
    { type: "reasoning", text: "results in", __messageId: "a1", __partIndex: 4 },
    tool("t4", "Viewing delta.md", "a1", 5),
    { type: "text", text: "done one", __messageId: "a1", __partIndex: 6 },
    { type: "reasoning", text: "again", __messageId: "a2", __partIndex: 0 },
    tool("t5", "Viewing epsilon.md", "a2", 1),
    { type: "text", text: "done two", __messageId: "a2", __partIndex: 2 },
  ];

  it("batches: consecutive tools concurrent, reasoning-separated sequential", () => {
    const units = derivePromptUnits(messages, parts, []);
    const batches = deriveCausalBatches(units[0].parts);
    expect(batches).toHaveLength(2);
    expect(batches[0].concurrent).toBe(true);
    expect(batches[0].parts).toHaveLength(3);
    expect(batches[1].concurrent).toBe(false);
  });

  it("human gap derived from message timestamps", () => {
    const units = derivePromptUnits(messages, parts, []);
    expect(units[1].humanGapBeforeMs).toBe(150_000);
    expect(units[0].humanGapAfterMs).toBe(150_000);
    expect(units[0].hasNextPrompt).toBe(true);
    expect(fmtGap(150_000)).toBe("3m");
    expect(fmtGap(undefined)).toBeNull();
  });

  it("detailed: seq badges, fork/join, result->reasoning causal arc", () => {
    const units = derivePromptUnits(messages, parts, []);
    const built = buildToolNet(units[0].parts, [],
      { promptUnit: units[0], workspaceRoot: "/ws" })!;
    const ts = built.net.transitions;
    expect(ts.find((t) => t.action === "prompt")!.seq).toBe(1);
    const tools = ts.filter((t) => t.action === "tool");
    expect(tools.map((t) => t.seq)).toEqual([3, 4, 5, 7]);
    expect(tools.slice(0, 3).every((t) => t.concurrent)).toBe(true);
    expect(tools[3].concurrent).toBe(false);
    const arcs = built.net.arcs!;
    expect(arcs.filter((a) => a.arc_kind === "fork")).toHaveLength(3);
    expect(arcs.filter((a) => a.arc_kind === "join")).toHaveLength(3);
    const causal = arcs.filter((a) => a.arc_kind === "causal");
    // batch1 result -> reasoning2, batch2 result -> final
    expect(causal.some((a) => a.label?.includes("result ∥ join"))).toBe(true);
    expect(built.net.places.some((pl) => pl.name === "result ∥×3")).toBe(true);
    // human-after stub (next prompt exists), no human-before on #1
    expect(ts.some((t) => t.action === "human"
      && t.name.includes("Human thinking"))).toBe(true);
    expect(built.net.places.some((pl) => pl.id === "prev-answer"))
      .toBe(false);
  });

  it("second prompt single view: human-before stub with duration", () => {
    const units = derivePromptUnits(messages, parts, []);
    const built = buildConciseToolNet(units[1].parts, [],
      { promptUnit: units[1], workspaceRoot: "/ws" })!;
    const human = built.net.transitions.find((t) => t.action === "human")!;
    expect(human.name).toContain("Human thinking");
    expect(human.delay_ms).toBe(150_000);
    expect(built.net.places.some((pl) => pl.id === "prev-answer")).toBe(true);
    const prompt = built.net.transitions.find((t) => t.action === "prompt")!;
    expect(prompt.inputs).toEqual(["prompt-ready"]);
  });

  it("forest: subnets linked by human transition, concise concurrent", () => {
    const units = derivePromptUnits(messages, parts, []);
    const built = buildForestToolNet(units, { workspaceRoot: "/ws" })!;
    const human = built.net.transitions
      .filter((t) => t.action === "human");
    expect(human).toHaveLength(1);
    expect(human[0].inputs).toContain("u0:done");
    expect(built.net.arcs!.some((a) => a.arc_kind === "human"
      && a.from === "u0:done")).toBe(true);
    const prompt2 = built.net.transitions.find((t) => t.id === "u1:prompt")!;
    expect(prompt2.inputs).toEqual(["u1:prompt-ready"]);
    // concise group carries concurrency + order annotation
    const viewing = built.net.transitions.find((t) =>
      t.id === "u0:tool0")!;
    expect(viewing.concurrent).toBe(true);
    expect(viewing.description).toContain("∥ concurrent (inferred)");
    expect(built.net.arcs!.some((a) => a.arc_kind === "fork")).toBe(true);
    expect(built.net.arcs!.some((a) => a.arc_kind === "join")).toBe(true);
  });
});

describe("D4 git-status preference", () => {
  const opts = { workspaceRoot: "/Users/x/repo", workspaceName: "repo" };
  const parts = [{
    type: "tool-call", toolCallId: "tc-git",
    args: { title: "Run git commit", kind: "execute",
      status: "completed", input: { command: "git commit -m x" } },
    result: "[old-branch abc1234] x",
  }];
  it("host git-status wins for branch/HEAD/dirty", () => {
    const wt = deriveWorktreeToken(parts, {
      ...opts,
      gitStatus: {
        is_git: true, branch: "feature-x",
        head: "1234567890abcdef1234567890abcdef12345678",
        dirty: true, staged: 1, unstaged: 2, untracked: 3,
        checked_at: "2026-12-24T00:00:00Z",
      },
    });
    expect(wt.gitSource).toBe("git-status");
    expect(wt.branch).toBe("feature-x");
    expect(wt.head).toBe("1234567890abcdef1234567890abcdef12345678");
    expect(wt.dirty).toBe(true);
    expect(wt.untracked).toBe(3);
    // Derived provenance is retained, not replaced.
    expect(wt.commits).toHaveLength(1);
  });
  it("absent/non-git git-status falls back to derived", () => {
    for (const gitStatus of [undefined, { is_git: false }]) {
      const wt = deriveWorktreeToken(parts, { ...opts, gitStatus });
      expect(wt.gitSource).toBe("derived");
      expect(wt.branch).toBe("old-branch");
      expect(wt.head).toBe("abc1234");
      expect(wt.dirty).toBeUndefined();
    }
  });
});

import {
  embeddedDetailItems, mergeRunNets, normalizeSubagents,
} from "./workflow";
import {
  buildPetriExport, parsePetriExport, serializePetriExport,
} from "./petriExport";

describe("D5 subagent substitution transitions", () => {
  const parts = [
    { type: "reasoning", text: "plan", __messageId: "a1", __partIndex: 0 },
    { type: "tool-call", toolCallId: "tc-1", __messageId: "a1",
      args: { title: "Fetch https://example.com/spec", kind: "fetch", status: "completed" } },
    { type: "tool-call", toolCallId: "tc-2", __messageId: "a1",
      args: { title: "Read /outside/secret.md", kind: "read", status: "completed" } },
    { type: "text", text: "done", __messageId: "a1", __partIndex: 3 },
  ];
  const subagents = [{
    sessionId: "fake-child-1", title: "Research helper",
    description: "Reads files in parallel", status: "working",
    transcript: [{ role: "assistant", text: "Child: scanned 3 files" }],
  }];
  const approvals = [{
    id: "ap-1", tool_call_id: "tc-9", capability: "shell.exec",
    status: "approved", scope: "allow_once",
    target_json: JSON.stringify({ subagentSessionId: "fake-child-1" }),
  }];

  it("concise: substitution + fusion ports + subagent colour set", () => {
    const built = buildConciseToolNet(parts, approvals, { subagents })!;
    const sub = built.net.transitions.find((t) => t.substitution)!;
    expect(sub.action).toBe("sub_workflow");
    expect(sub.sub_workflow).toBe("fake-child-1");
    expect(sub.substitution?.socketPlace).toBe("context");
    expect(sub.substitution?.fusionPlaces).toHaveLength(2);
    expect(sub.guard).toContain("nested approval");
    expect(sub.detail?.anchors).toContain("subagent:fake-child-1");
    const ports = built.net.places.filter((pl) => pl.fusion);
    expect(ports).toHaveLength(2);
    expect(ports.map((pl) => pl.color_set).sort())
      .toEqual(["context", "subagent"]);
    expect(built.net.color_sets).toContain("subagent");
    // Fusion arcs socket<->ports; context version unchanged.
    const fusion = built.net.arcs!.filter((a) => a.arc_kind === "fusion");
    expect(fusion).toHaveLength(3);
    expect(fusion.some((a) => a.from === "context")).toBe(true);
    expect(fusion.some((a) => a.to === "context")).toBe(true);
    // Subagent token on port-in while working.
    const tok = built.tokens.find((t) => t.id === "subagent:fake-child-1")!;
    expect(tok.placeKey).toContain("port-in");
    expect(tok.state).toBe("active");
    // web vs external remain distinct classified sources.
    const sources = built.net.places.filter((pl) => pl.source)
      .map((pl) => pl.source);
    expect(sources).toContain("web");
    expect(sources).toContain("external");
  });

  it("detailed: substitution fused with terminal context socket", () => {
    const built = buildToolNet(parts, approvals, { subagents })!;
    const sub = built.net.transitions.find((t) => t.substitution)!;
    expect(sub.substitution?.socketPlace).toMatch(/^ctx/);
    expect(built.net.color_sets).toContain("subagent");
    // No version bump from the substitution itself (readonly parts).
    expect(built.tokens[0].payload.version).toBe(0);
  });

  it("done subagent token lands on port-out; normalize dedupes/caps", () => {
    const built = buildConciseToolNet(parts, [], {
      subagents: [{ sessionId: "c1", title: "Helper", status: "completed" }],
    })!;
    const tok = built.tokens.find((t) => t.id === "subagent:c1")!;
    expect(tok.placeKey).toContain("port-out");
    expect(tok.state).toBe("done");
    expect(normalizeSubagents({
      a: { title: "A", state: { status: "done" } },
      b: { title: "B" },
    }).map((x) => x.sessionId)).toEqual(["a", "b"]);
    expect(normalizeSubagents(null)).toEqual([]);
  });

  it("forest: substitution only on latest prompt subnet", () => {
    const messages = [
      { id: "u1", role: "user", sequence: 1, text: "first" },
      { id: "a1", role: "assistant", sequence: 2, text: "done" },
      { id: "u2", role: "user", sequence: 3, text: "second" },
      { id: "a2", role: "assistant", sequence: 4, text: "done" },
    ];
    const units = derivePromptUnits(messages, parts, []);
    const built = buildForestToolNet(units, { subagents })!;
    const subs = built.net.transitions.filter((t) => t.substitution);
    expect(subs).toHaveLength(1);
    expect(subs[0].subnet).toBe(`prompt-${units.length - 1}`);
    expect(built.net.color_sets).toContain("subagent");
  });

  it("run-level net gains no source or substitution places", () => {
    const net = {
      id: "run", revision: 1,
      places: [{ id: "input", name: "input", color_set: "run" },
        { id: "done", name: "done", color_set: "run" }],
      transitions: [{ id: "prompt", name: "prompt", class: "semantic",
        inputs: ["input"], outputs: ["done"] }],
      color_sets: ["run"],
    };
    const merged = mergeRunNets([{ net: net as any, tokens: [], enabled: [] }])!;
    expect(merged.net.places.some((pl: any) => pl.source)).toBe(false);
    expect(merged.net.places.some((pl: any) => pl.fusion)).toBe(false);
    expect(merged.net.transitions.some((t: any) => t.substitution)).toBe(false);
    expect(merged.net.color_sets).toEqual(["run"]);
  });

  it("export/import round-trips substitution + subagent history", () => {
    const built = buildConciseToolNet(parts, approvals, { subagents })!;
    const exp = buildPetriExport({
      title: "D5", view: { mode: "petri", granularity: "tool",
        density: "concise", promptSelection: "latest" },
      net: built.net, tokens: built.tokens, enabled: [],
      positions: { "t:sub:fake-child-1": { x: 640, y: 208 } },
      history: { messages: [], parts, approvals, subagents },
    });
    const parsed = parsePetriExport(serializePetriExport(exp));
    expect(parsed.ok).toBe(true);
    if (!parsed.ok) return;
    const sub = parsed.value.net.transitions
      .find((t: any) => t.substitution);
    expect(sub.substitution.sessionId).toBe("fake-child-1");
    expect(parsed.value.positions["t:sub:fake-child-1"])
      .toEqual({ x: 640, y: 208 });
    const items = embeddedDetailItems(
      ["subagent:fake-child-1"], parsed.value.history);
    expect(items[0].title).toContain("Research helper");
    expect(items[0].body).toContain("scanned 3 files");
  });
});
