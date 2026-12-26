import { describe, expect, it } from "vitest";
import {
  SAMPLE_TEMPLATE, agentTasks, buildConversionScope, buildExecutableNet,
  cancelState, classificationSummary, coerceParams, formatWorkflowError,
  childTasks, parseTemplateImport, pendingGates, proposalReviewFlags,
  workflowAnchorId, workflowAnchors,
  proposalScopeSummary, unknownExecutions,
  admissionSummary, fmtBytes, fmtMs, fmtUnknown,
  latestPromptMessage, paramDefaultValues, requiredParamSpecs,
  proposalDraftJson, workflowRunFailureText, workflowRunOutput, workflowRunResultText,
  editorAddPlace, editorAddTransition, editorConnect,
  editorDeleteSelection, editorRenameNode, editorRenameColorSet,
  colorSetsOf, colorSetHue, workflowVariables, handlerIconKind,
  splitHandlerKey, emptyDefinition, editedLlmDraft, isPrefilledDraftText, truncateNodeLabel,
  transitionInstructionText, dryRunSummary, mockedTransitionKeys,
  autonomousSummary,
  draftOriginOf, isArchivedTemplate, isSystemTemplate, publishPlan,
  visibleTemplates, type WorkflowTemplate,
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

  it("anchors cross-link task, tool call, transition, gate (§15.15)", () => {
    const snapshot = {
      tasks: [
        { id: "parent", kind: "subagent_dispatch", status: "completed",
          transition_execution_id: "e1" },
        { id: "child/1", kind: "agent_task", status: "completed",
          parent_task_id: "parent", transition_execution_id: "e1" },
      ],
      tool_calls: [
        { id: "tc1", task_id: "child/1", transition_execution_id: "e1",
          tool_name: "write", status: "completed", approval_id: "g1" },
      ],
      transition_executions: [
        { id: "e1", transition_key: "fanout", attempt: 1, status: "completed" },
      ],
      pending_gates: [
        { kind: "approval", id: "g1", task_id: "child/1",
          transition_execution_id: "e1" },
      ],
      artifacts: [{ id: "a1", name: "out.txt", task_id: "child/1",
                    transition_execution_id: "e1" }],
    };
    const anchors = workflowAnchors(snapshot);
    expect(anchors.map((a) => a.kind)).toEqual(
      ["task", "task", "tool_call", "transition", "gate", "artifact"]);
    const tool = anchors.find((a) => a.kind === "tool_call")!;
    expect(tool.anchor_id).toBe("workflow-tool-call-tc1");
    expect(tool.task_id).toBe("child/1");
    expect(tool.transition_key).toBe("fanout");
    expect(workflowAnchorId("task", "child/1")).toBe("workflow-task-child-1");
    expect(childTasks(snapshot, "parent").map((t: any) => t.id))
      .toEqual(["child/1"]);
    // Server-provided anchors win over client derivation.
    const server = { anchors: [{ kind: "task", id: "x",
      anchor_id: "workflow-task-x", label: "task x" }] };
    expect(workflowAnchors(server)).toHaveLength(1);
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

  it("builds explicit conversion scopes and rejects empty selections", () => {
    expect(buildConversionScope("prompt_unit", { promptMessageId: "m1" }))
      .toEqual({ ok: true, scope: { kind: "prompt_unit", message_id: "m1" } });
    expect(buildConversionScope("prompt_unit", {}).ok).toBe(false);
    expect(buildConversionScope("branch", { branchId: "fork-1" }))
      .toEqual({ ok: true, scope: { kind: "branch", branch_id: "fork-1" } });
    expect(buildConversionScope("branch", {}))
      .toEqual({ ok: true, scope: { kind: "branch", branch_id: null } });
    expect(buildConversionScope("selected", {
      messageIds: ["m1", "m2"],
      parts: [{ message_id: "m2", part_index: 1 }],
    })).toEqual({ ok: true, scope: {
      kind: "selected", message_ids: ["m1", "m2"],
      parts: [{ message_id: "m2", part_index: 1 }],
    } });
    expect(buildConversionScope("selected", { messageIds: [] }).ok).toBe(false);
  });

  it("summarizes proposal classifications, review flags, and scope", () => {
    const proposal = {
      scope_kind: "prompt_unit",
      source_hash: "abcdef0123456789",
      source_scope: {
        kind: "prompt_unit", branch_id: "main",
        message_ids: ["m1", "m2"], part_refs: [{}, {}, {}],
      },
      classifications: [
        { transition_key: "tool_1", handler_key: "raxor.agent_task",
          effect_class: "local_idempotent", max_attempts: 2,
          idempotency_policy: "read-only: idempotent",
          requires_user_review: false },
        { transition_key: "tool_2", handler_key: "raxor.agent_task",
          effect_class: "external_non_idempotent", max_attempts: 1,
          idempotency_policy: null, requires_user_review: true,
          review_reasons: ["unknown tool"] },
      ],
    };
    expect(proposalReviewFlags(proposal)).toHaveLength(1);
    expect(classificationSummary(proposal.classifications[1]))
      .toContain("REQUIRES REVIEW: unknown tool");
    expect(classificationSummary(proposal.classifications[0]))
      .toContain("local_idempotent");
    expect(proposalScopeSummary(proposal))
      .toContain("2 message(s), 3 part(s)");
    expect(proposalScopeSummary(proposal)).toContain("abcdef012345");
  });

});

describe("quick convert + workflow profile helpers", () => {
  it("latest prompt is the most recent user message", () => {
    const msgs = [
      { id: "u1", role: "user", sequence: 1 },
      { id: "a1", role: "assistant", sequence: 2 },
      { id: "u2", role: "user", sequence: 3 },
      { id: "a2", role: "assistant", sequence: 4 },
    ];
    expect(latestPromptMessage(msgs)?.id).toBe("u2");
    expect(latestPromptMessage([{ id: "a", role: "assistant" }])).toBeNull();
    expect(latestPromptMessage([])).toBeNull();
  });

  it("param defaults prefill; required-without-default needs a form", () => {
    const specs = [
      { name: "prompt", type: "string" as const, required: true,
        default: "find last file" },
      { name: "directory", type: "string" as const, default: "." },
      { name: "recursive", type: "boolean" as const, default: false },
      { name: "count", type: "integer" as const, required: true },
      { name: "api", type: "secret_ref" as const, default: "vault://x" },
    ];
    expect(paramDefaultValues(specs)).toEqual({
      prompt: "find last file", directory: ".", recursive: "false",
    });
    // prompt is filled by composer text; count must be supplied.
    expect(requiredParamSpecs(specs).map((s) => s.name)).toEqual(["count"]);
    expect(requiredParamSpecs(specs.slice(0, 3))).toEqual([]);
  });

  it("run result reads the end token, latest-file shape readable", () => {
    const run = {
      definition: { places: [
        { key: "start", is_start: true }, { key: "done", is_end: true },
      ] },
      tokens: [
        { place_key: "start", state: "done", payload_json: {} },
        { place_key: "done", state: "active",
          payload_json: { path: "new.csv", first_line: "new-header,cols" } },
      ],
      transition_executions: [],
    };
    expect(workflowRunOutput(run)).toEqual(
      { path: "new.csv", first_line: "new-header,cols" });
    expect(workflowRunResultText(run))
      .toBe("Latest file: new.csv\nFirst line: new-header,cols");
    expect(workflowRunResultText({ tokens: [] })).toBeNull();
    expect(workflowRunResultText(null)).toBeNull();
    // Fallback: last completed execution output (JSON string parsed).
    expect(workflowRunResultText({
      tokens: [],
      transition_executions: [
        { status: "completed", output_json: "{\"text\":\"hi\"}" },
      ],
    })).toBe("hi");
  });

  it("failure text is human, never the raw reason code", () => {
    expect(workflowRunFailureText({
      status: "failed",
      failure: { reason: "transition_failed",
        message: "workflow run has no workspace/worktree bound",
        transition_key: "latest_file" },
      transition_executions: [],
    })).toBe("Workflow failed at step “latest_file”: "
      + "workflow run has no workspace/worktree bound");
    expect(workflowRunFailureText({ status: "completed" })).toBeNull();
    const draft = JSON.parse(proposalDraftJson({
      definition: { places: [], transitions: [{ key: "a" }] },
      classifications: [{ transition_key: "a", effect_class: "pure",
        source_refs: [{ message_id: "m1" }] }],
    }));
    expect(draft.definition.transitions[0].key).toBe("a");
    expect(draft.transition_provenance[0].source_refs[0].message_id)
      .toBe("m1");
    expect(proposalDraftJson(null)).toBe("");
  });
});

describe("telemetry formatting (R3-R5)", () => {
  it("unknown stays unknown, never zero", () => {
    expect(fmtUnknown(null)).toBe("unknown");
    expect(fmtUnknown(undefined)).toBe("unknown");
    expect(fmtUnknown(0)).toBe("0");
    expect(fmtBytes(null)).toBe("unknown");
    expect(fmtBytes(1536 * 1024)).toBe("1.5 MiB");
    expect(fmtMs(null)).toBe("unknown");
    expect(fmtMs(2500)).toBe("2.50 s");
  });

  it("admission summary carries outcome, reasons, override", () => {
    expect(admissionSummary({
      transition_key: "map",
      outcome: "require_user_decision",
      reasons_json: [{ code: "unknown_telemetry" }],
      override_reason: "known host",
    })).toBe("map: require_user_decision (unknown_telemetry) · override: known host");
    expect(admissionSummary({ outcome: "admit", reasons_json: [] }))
      .toBe("preflight: admit");
  });
});

describe("diagram-centric editor helpers", () => {
  it("adds uniquely-keyed places/transitions without mutating", () => {
    const def = emptyDefinition();
    const a = editorAddPlace(def);
    const b = editorAddPlace(a.def);
    expect(a.key).toBe("place");
    expect(b.key).toBe("place_2");
    expect(def.places).toHaveLength(2);
    const t = editorAddTransition(def);
    expect(t.key).toBe("transition");
    expect(t.def.transitions.at(-1).handler_key).toBe("builtin.map");
  });

  it("connects only bipartite, non-duplicate arcs", () => {
    const def = emptyDefinition();
    expect(editorConnect(def, "start", "done").ok).toBe(false);
    expect(editorConnect(def, "start", "step").ok).toBe(false);
    const added = editorAddPlace(def);
    const ok = editorConnect(added.def, "step", added.key);
    expect(ok.ok).toBe(true);
    if (ok.ok) expect(ok.def.arcs).toHaveLength(3);
  });

  it("deletes nodes with their arcs, and single arcs", () => {
    const def = emptyDefinition();
    const noStep = editorDeleteSelection(def,
      { kind: "transition", key: "step" });
    expect(noStep.transitions).toHaveLength(0);
    expect(noStep.arcs).toHaveLength(0);
    const noArc = editorDeleteSelection(def,
      { kind: "arc", from: "start", to: "step" });
    expect(noArc.arcs).toHaveLength(1);
    expect(editorDeleteSelection(def, null)).toBe(def);
  });

  it("renames nodes rewriting arcs; rejects taken keys", () => {
    const def = emptyDefinition();
    const ok = editorRenameNode(def, "place", "done", "finished");
    expect(ok.ok).toBe(true);
    if (ok.ok) {
      expect(ok.def.arcs).toContainEqual({ from: "step", to: "finished" });
    }
    expect(editorRenameNode(def, "place", "done", "step").ok).toBe(false);
    expect(editorRenameNode(def, "place", "done", "  ").ok).toBe(false);
  });

  it("derives + renames color sets from places", () => {
    const def = {
      places: [
        { key: "a", color_set: "order" },
        { key: "b", color_set: "order" },
        { key: "c", color_set: "invoice" },
        { key: "d" },
      ],
    };
    expect(colorSetsOf(def, ["draft"])).toEqual([
      { name: "draft", places: [] },
      { name: "invoice", places: ["c"] },
      { name: "order", places: ["a", "b"] },
    ]);
    const renamed = editorRenameColorSet(def, "order", "purchase");
    expect(renamed.places.map((p: any) => p.color_set))
      .toEqual(["purchase", "purchase", "invoice", undefined]);
    expect(colorSetHue("order")).toBe(colorSetHue("order"));
    expect(colorSetHue("order")).not.toBe(colorSetHue("invoice"));
  });

  it("derives variables from params, args, guards, mappings", () => {
    const vars = workflowVariables(SAMPLE_TEMPLATE);
    const pointers = vars.map((v) => v.pointer);
    expect(pointers).toContain("/params/name");
    expect(pointers).toContain("/greeting");
    expect(pointers).toContain("/kind");
    expect(vars.find((v) => v.pointer === "/params/name")?.origin)
      .toBe("parameter");
    const guarded = workflowVariables({
      params: [],
      transitions: [{
        key: "t", handler_key: "builtin.map",
        guard: { op: "gt", path: "/total", value: 3 },
      }],
    });
    expect(guarded).toEqual([{ pointer: "/total", origin: "t guard" }]);
  });

  it("classifies handler icons; splits script handler keys", () => {
    expect(handlerIconKind("builtin.map")).toBe("builtin");
    expect(handlerIconKind("raxor.agent_task")).toBe("agent");
    expect(handlerIconKind("demo.echo")).toBe("script");
    expect(splitHandlerKey("com.example.text.word_count")).toEqual({
      namespace: "com.example.text", name: "word_count",
    });
    expect(splitHandlerKey("nodot")).toBeNull();
  });
});

describe("conversion proposal mode helpers", () => {
  it("revise/propose sends llm_draft only when the user edited it", () => {
    // Prefilled converted JSON, unedited: re-propose
    // deterministically, never send the server its own proposal
    // back as an llm_draft (self-rejection, silent no-op revise).
    const prefilled = proposalDraftJson({
      definition: { places: [], transitions: [{ key: "a" }] },
      classifications: [],
    });
    expect(editedLlmDraft(false, prefilled)).toEqual({ ok: true });
    expect(editedLlmDraft(false, "")).toEqual({ ok: true });
    expect(editedLlmDraft(true, "  ")).toEqual({ ok: true });
    const edited = editedLlmDraft(true, '{"definition":{"places":[]}}');
    expect(edited.ok && edited.draft.definition.places).toEqual([]);
    // CodeMirror prefill sync fires onChange with exactly the
    // prefilled text: that is not a user edit.
    const proposal = {
      definition: { places: [], transitions: [{ key: "a" }] },
      classifications: [],
    };
    expect(isPrefilledDraftText(proposal, prefilled)).toBe(true);
    expect(isPrefilledDraftText(proposal, prefilled + " ")).toBe(false);
    expect(isPrefilledDraftText(null, "")).toBe(false);
    const bad = editedLlmDraft(true, "{nope");
    expect(bad.ok).toBe(false);
    if (!bad.ok) expect(bad.error).toContain("LLM draft JSON");
  });

  it("node labels ellipsize; instruction text surfaces for inspector", () => {
    const script = "find the smallest file ".repeat(20);
    expect(truncateNodeLabel(script, 28)).toHaveLength(28);
    expect(truncateNodeLabel(script, 28).endsWith("…")).toBe(true);
    expect(truncateNodeLabel("  a\n b  ")).toBe("a b");
    expect(transitionInstructionText({
      key: "t", handler_key: "raxor.agent_task",
      args: { profile_id: "default", instruction: "do the thing" },
    })).toBe("do the thing");
    expect(transitionInstructionText({
      key: "t", handler_key: "demo.echo", label: script, args: {},
    })).toBe(script.trim());
    expect(transitionInstructionText({
      key: "t", handler_key: "builtin.map", label: "Map", args: {},
    })).toBe("");
    // buildExecutableNet boxes are key + handler only, truncated.
    const { nodes } = buildExecutableNet({
      places: [{ key: "start", is_start: true }],
      transitions: [{ key: "step", handler_key: "raxor.agent_task",
        label: script, args: { instruction: script } }],
      arcs: [{ from: "start", to: "step" }],
    });
    const label = String(nodes.find((n) => n.id === "step")?.data.label);
    expect(label).toContain("step");
    expect(label).toContain("raxor.agent_task");
    expect(label).not.toContain("smallest");
  });

  it("dry-run summary names mocks, approval, policy and diff", () => {
    const dry = {
      status: "completed",
      agent_task_policy: "mock",
      mocked_transitions: ["send", "agent"],
      transitions: [
        { transition_key: "send", mocked: true },
        { transition_key: "read", mocked: false },
      ],
      diff: { counts: { added: 1, modified: 2, deleted: 0 } },
    };
    expect(mockedTransitionKeys(dry)).toEqual(["send", "agent"]);
    expect(mockedTransitionKeys({ transitions: dry.transitions }))
      .toEqual(["send"]);
    const summary = dryRunSummary(dry);
    expect(summary).toContain("Dry run completed");
    expect(summary).toContain("agent policy mock");
    expect(summary).toContain("2 mocked/recorded (send, agent)");
    expect(summary).toContain("approval needed");
    expect(summary).toContain("sandbox diff +1 ~2 -0");
    expect(dryRunSummary({
      status: "running", agent_task_policy: "readonly",
      mocked_transitions: [], transitions: [],
    })).toContain("nothing mocked");
    expect(dryRunSummary(null)).toBe("");
  });

  it("autonomous summary never claims mocks proven or fail published", () => {
    const inconclusive = autonomousSummary({
      status: "inconclusive",
      iterations: [{ compare: { verdict: "inconclusive",
        not_proven: ["tool_1"] } }],
    });
    expect(inconclusive).toContain("equivalence inconclusive");
    expect(inconclusive).toContain("not proven: tool_1 (mocked/recorded)");
    expect(inconclusive).toContain("proposal NOT published");
    const published = autonomousSummary({
      status: "published",
      iterations: [{ compare: { verdict: "pass", not_proven: [] } }],
    });
    expect(published).toContain("published only on equivalence pass");
    expect(autonomousSummary(null)).toBe("");
  });
});

describe("publish-as-revision + rename/archive helpers", () => {
  const mine: WorkflowTemplate = {
    id: "tpl-mine", name: "Greet", owner_id: "owner-1",
    latest_published_revision: {
      id: "rev-2", revision: 2, content_hash: "abc" },
  };
  const system: WorkflowTemplate = {
    id: "tpl-system", name: "Latest file · first row",
    owner_id: "system",
    latest_published_revision: {
      id: "rev-1", revision: 1, content_hash: "def" },
  };
  const archived: WorkflowTemplate = {
    id: "tpl-old", name: "Old greet", owner_id: "owner-1",
    archived_at: "2026-12-26T00:00:00Z",
    latest_published_revision: {
      id: "rev-9", revision: 9, content_hash: "ghi" },
  };

  it("owner draft publishes as a revision, never a duplicate", () => {
    expect(publishPlan(draftOriginOf(mine), "Greet", [mine, system]))
      .toEqual({
        kind: "revision", templateId: "tpl-mine",
        templateName: "Greet", ownerId: "owner-1",
      });
    // Name edited in the publish dialog: revision + rename.
    expect(publishPlan(draftOriginOf(mine), "Greet v2", [mine]))
      .toMatchObject({ kind: "revision", renameTo: "Greet v2" });
  });

  it("system draft publishes as the owner's copy (same name ok)", () => {
    expect(publishPlan(
      draftOriginOf(system), "Latest file · first row", [system]))
      .toEqual({
        kind: "create",
        copyOfSystemName: "Latest file · first row",
      });
    // Once the owner copy exists, re-publishing revises the copy.
    const copy: WorkflowTemplate = {
      ...system, id: "tpl-copy", owner_id: "owner-1",
    };
    expect(publishPlan(
      draftOriginOf(system), system.name, [system, copy]))
      .toMatchObject({ kind: "revision", templateId: "tpl-copy" });
  });

  it("no-origin draft under an owned name revises that template", () => {
    expect(publishPlan(null, "Greet", [mine, system]))
      .toMatchObject({ kind: "revision", templateId: "tpl-mine" });
    expect(publishPlan(null, "Brand new", [mine, system]))
      .toEqual({ kind: "create" });
    // An archived same-name template does not block a fresh one.
    expect(publishPlan(null, "Old greet", [archived]))
      .toEqual({ kind: "create" });
  });

  it("archived templates are hidden; system is not the caller's", () => {
    expect(visibleTemplates([mine, system, archived])
      .map((t) => t.id)).toEqual(["tpl-mine", "tpl-system"]);
    expect(isArchivedTemplate(archived)).toBe(true);
    expect(isArchivedTemplate(mine)).toBe(false);
    expect(isSystemTemplate(system)).toBe(true);
    expect(isSystemTemplate(mine)).toBe(false);
  });
});
