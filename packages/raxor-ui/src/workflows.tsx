import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  Background, Controls, MarkerType, ReactFlow,
  type Edge, type Node,
} from "@xyflow/react";
import "@xyflow/react/dist/style.css";
import { type RestFn } from "./elements.js";
import { handlerPinLabel, isScriptHandlerKey } from "./handlers.js";

/**
 * Executable workflows (WORKFLOW-ADR Slice 1 + Pilot agent tasks). This is
 * the launch surface: list published templates, import + publish a
 * template from JSON, fill the typed parameter form, start a run
 * (server-validated, idempotent), and watch the readonly xyflow
 * viewer. It is deliberately distinct from the projection panel in
 * workflow.tsx: this graph is the pinned executable template with
 * authoritative scheduler state, not an inferred history projection.
 * The UI never fires transitions; it sends commands and renders the
 * server's accepted state (poll + SSE event cursor).
 */

export interface WorkflowParamSpec {
  name: string;
  type: "string" | "number" | "integer" | "boolean" | "object" | "array" | "secret_ref";
  required?: boolean;
  default?: unknown;
  description?: string;
}

export interface WorkflowTemplate {
  id: string;
  name: string;
  description?: string | null;
  latest_published_revision?: {
    id: string;
    revision: number;
    content_hash: string;
    definition_json?: any;
  } | null;
  revisions?: any[];
}

export const SAMPLE_TEMPLATE = {
  schema_version: "raxor.workflow-template.v1",
  params: [{ name: "name", type: "string", required: true }],
  places: [
    { key: "start", is_start: true },
    { key: "checked" },
    { key: "done", is_end: true },
  ],
  transitions: [
    {
      key: "validate",
      handler_key: "builtin.validate",
      args: { required_pointers: ["/params/name"] },
    },
    {
      key: "map",
      handler_key: "builtin.map",
      output_mappings: [
        { to: "/greeting", from: "/params/name" },
        { to: "/kind", literal: "demo" },
      ],
    },
  ],
  arcs: [
    { from: "start", to: "validate" },
    { from: "validate", to: "checked" },
    { from: "checked", to: "map" },
    { from: "map", to: "done" },
  ],
};

/** Parse the JSON-import textarea; server re-validates everything. */
export function parseTemplateImport(text: string):
  | { ok: true; value: any }
  | { ok: false; error: string } {
  try {
    const value = JSON.parse(text);
    if (!value || typeof value !== "object" || Array.isArray(value)) {
      return { ok: false, error: "Template JSON must be an object" };
    }
    return { ok: true, value };
  } catch (e: any) {
    return { ok: false, error: `Invalid JSON: ${e?.message ?? e}` };
  }
}

/** Coerce param-form string values to the declared types. Secret
 * params become {"secret_ref": "..."} references, never plaintext. */
export function coerceParams(
  specs: WorkflowParamSpec[],
  values: Record<string, string>,
): { ok: true; params: Record<string, unknown> } | { ok: false; error: string } {
  const params: Record<string, unknown> = {};
  for (const spec of specs) {
    const raw = (values[spec.name] ?? "").trim();
    if (!raw) {
      if (spec.required && spec.default === undefined) {
        return { ok: false, error: `Parameter ${spec.name} is required` };
      }
      continue;
    }
    switch (spec.type) {
      case "string":
        params[spec.name] = raw;
        break;
      case "secret_ref":
        params[spec.name] = { secret_ref: raw };
        break;
      case "integer": {
        const n = Number(raw);
        if (!Number.isInteger(n)) {
          return { ok: false, error: `Parameter ${spec.name} must be an integer` };
        }
        params[spec.name] = n;
        break;
      }
      case "number": {
        const n = Number(raw);
        if (!Number.isFinite(n)) {
          return { ok: false, error: `Parameter ${spec.name} must be a number` };
        }
        params[spec.name] = n;
        break;
      }
      case "boolean":
        if (raw !== "true" && raw !== "false") {
          return { ok: false, error: `Parameter ${spec.name} must be true or false` };
        }
        params[spec.name] = raw === "true";
        break;
      case "object":
      case "array": {
        try {
          params[spec.name] = JSON.parse(raw);
        } catch {
          return { ok: false, error: `Parameter ${spec.name} must be valid JSON` };
        }
        break;
      }
    }
  }
  return { ok: true, params };
}

/** Param-form initial values from declared defaults (quick-convert
 *  Run-now + workflow-profile composer form prefill). Secret refs
 *  are never prefilled from a default. */
export function paramDefaultValues(
  specs: WorkflowParamSpec[],
): Record<string, string> {
  const out: Record<string, string> = {};
  for (const spec of specs) {
    if (spec.default === undefined || spec.type === "secret_ref") continue;
    out[spec.name] = typeof spec.default === "string"
      ? spec.default
      : typeof spec.default === "object"
        ? JSON.stringify(spec.default)
        : String(spec.default);
  }
  return out;
}

/** Params the user must supply: required, no default, and not the
 *  `prompt` param the composer text fills server-side. */
export function requiredParamSpecs(
  specs: WorkflowParamSpec[],
): WorkflowParamSpec[] {
  return specs.filter((s) => s.required && s.default === undefined
    && s.name !== "prompt");
}

const parseMaybeJson = (v: any): any => {
  if (typeof v !== "string") return v;
  try { return JSON.parse(v); } catch { return v; }
};

/** Final output of a workflow run snapshot: active token payload at
 *  an end place (definition `is_end`, else `done`), else the last
 *  completed transition's output. Null while nothing has landed. */
export function workflowRunOutput(run: any): any {
  if (!run) return null;
  const endKeys = new Set<string>(
    (run.definition?.places ?? [])
      .filter((p: any) => p.is_end).map((p: any) => p.key));
  if (!endKeys.size) endKeys.add("done");
  const token = [...(run.tokens ?? [])].reverse().find(
    (t: any) => endKeys.has(t.place_key) && t.state === "active"
      && t.payload_json != null);
  if (token) return parseMaybeJson(token.payload_json);
  const exec = [...(run.transition_executions ?? [])].reverse().find(
    (e: any) => e.status === "completed" && e.output_json != null);
  return exec ? parseMaybeJson(exec.output_json) : null;
}

/** Human result text for a run snapshot (mirrors the bridge's
 *  AG-UI rendering: latest-file shape readable, else text/JSON —
 *  never a fabricated summary). Null = no output yet. */
export function workflowRunResultText(run: any): string | null {
  const output = workflowRunOutput(run);
  if (output == null) return null;
  if (typeof output === "string") return output;
  if (typeof output.path === "string"
      && typeof output.first_line === "string") {
    return `Latest file: ${output.path}\nFirst line: ${output.first_line}`
      + (output.truncated ? "\n(first line truncated)" : "");
  }
  if (typeof output.text === "string" && output.text) return output.text;
  return JSON.stringify(output, null, 2);
}

/** Latest user prompt message (quick convert's source: the most
 *  recent prompt unit, no scope picking). */
export function latestPromptMessage(messages: any[]): any | null {
  const users = (messages ?? []).filter((m) => m?.role === "user");
  if (!users.length) return null;
  return [...users].sort((a, b) =>
    (a.sequence ?? 0) - (b.sequence ?? 0)
    || String(a.created_at ?? "").localeCompare(String(b.created_at ?? "")))
    .at(-1) ?? null;
}

/** Server typed validation errors ride in the error string as JSON. */
export function formatWorkflowError(body: any, fallback: string): string {
  const message = body?.error;
  if (typeof message !== "string") return fallback;
  const marker = "validation failed: ";
  if (message.startsWith(marker)) {
    try {
      const details = JSON.parse(message.slice(marker.length));
      if (Array.isArray(details)) {
        return details
          .map((d) => `${d.path}: ${d.message} (${d.code})`)
          .join("; ");
      }
    } catch { /* fall through */ }
  }
  return message;
}

export interface ExecutableNet {
  nodes: Node[];
  edges: Edge[];
}

/** Build the readonly xyflow graph for a pinned template + run
 * marking. Places are circles with token counts; transitions are
 * rectangles colored by their latest execution status. */
export function buildExecutableNet(
  definition: any,
  tokens: any[] = [],
  executions: any[] = [],
): ExecutableNet {
  const places: any[] = definition?.places ?? [];
  const transitions: any[] = definition?.transitions ?? [];
  const arcs: any[] = definition?.arcs ?? [];
  const keys = [
    ...places.map((p) => p.key),
    ...transitions.map((t) => t.key),
  ];
  // Layered layout by longest path from any source.
  const layer = new Map<string, number>(keys.map((k) => [k, 0]));
  for (let iter = 0; iter <= keys.length; iter++) {
    let grew = false;
    for (const arc of arcs) {
      const want = (layer.get(arc.from) ?? 0) + 1;
      if (want > (layer.get(arc.to) ?? 0) && want <= keys.length) {
        layer.set(arc.to, want);
        grew = true;
      }
    }
    if (!grew) break;
  }
  const perLayer = new Map<number, number>();
  const position = (key: string) => {
    const l = layer.get(key) ?? 0;
    const index = perLayer.get(l) ?? 0;
    perLayer.set(l, index + 1);
    return { x: l * 220, y: index * 110 };
  };
  const tokenCount = (placeKey: string) =>
    tokens.filter((t) => t.place_key === placeKey && t.state === "active").length;
  const failedCount = (placeKey: string) =>
    tokens.filter((t) => t.place_key === placeKey && t.state === "failed").length;
  const latestExecution = (transitionKey: string) =>
    [...executions].reverse().find((e) => e.transition_key === transitionKey);

  const nodes: Node[] = [
    ...places.map((place) => {
      const active = tokenCount(place.key);
      const failed = failedCount(place.key);
      return {
        id: place.key,
        position: position(place.key),
        data: {
          label: `${place.label ?? place.key}${active ? ` ●${active}` : ""}${failed ? ` ✕${failed}` : ""}`,
        },
        style: {
          borderRadius: 999,
          width: 110,
          height: 56,
          display: "flex",
          alignItems: "center",
          justifyContent: "center",
          border: `2px solid ${failed ? "#c0392b" : active ? "#2e7d32" : "#888"}`,
          background: active ? "rgba(46,125,50,0.15)" : "transparent",
          fontSize: 12,
        },
      } satisfies Node;
    }),
    ...transitions.map((transition) => {
      const exec = latestExecution(transition.key);
      const status = exec?.status ?? "pending";
      const color =
        status === "completed" ? "#2e7d32"
        : status === "failed" || status === "skipped" || status === "unknown"
          ? "#c0392b"
        : status === "claimed" || status === "waiting_gate" ? "#b8860b"
        : status === "cancelled" ? "#666"
        : "#888";
      return {
        id: transition.key,
        position: position(transition.key),
        data: {
          label: `${transition.label ?? transition.key}\n${transition.handler_key} · ${status}`,
        },
        style: {
          borderRadius: 6,
          width: 170,
          border: `2px solid ${color}`,
          background: status === "completed"
            ? "rgba(46,125,50,0.12)"
            : status === "failed"
              ? "rgba(192,57,43,0.12)"
              : "transparent",
          fontSize: 12,
          whiteSpace: "pre-line" as const,
          textAlign: "center" as const,
        },
      } satisfies Node;
    }),
  ];
  const edges: Edge[] = arcs.map((arc, i) => ({
    id: `arc-${i}-${arc.from}-${arc.to}`,
    source: arc.from,
    target: arc.to,
    label: arc.read ? "read" : undefined,
    style: arc.read ? { strokeDasharray: "4 4" } : undefined,
    markerEnd: { type: MarkerType.ArrowClosed },
  }));
  return { nodes, edges };
}

export function ExecutableWorkflowView({ definition, tokens, executions, status }: {
  definition: any;
  tokens?: any[];
  executions?: any[];
  status?: string;
}) {
  const { nodes, edges } = useMemo(
    () => buildExecutableNet(definition, tokens ?? [], executions ?? []),
    [definition, tokens, executions],
  );
  return (
    <div data-slot="executable-workflow-viewer">
      <p className="hint" role="status">
        Executable workflow{status ? ` · ${status}` : ""} — pinned template,
        authoritative scheduler state (not a history projection). Readonly:
        the server fires transitions.
      </p>
      <div style={{ height: 320 }} aria-label="Executable workflow diagram">
        <ReactFlow
          nodes={nodes}
          edges={edges}
          fitView
          nodesDraggable={false}
          nodesConnectable={false}
          elementsSelectable={false}
          proOptions={{ hideAttribution: true }}
        >
          <Background />
          <Controls showInteractive={false} />
        </ReactFlow>
      </div>
    </div>
  );
}


/** Pilot (§15.8-12) snapshot helpers: agent tasks, gates, and the
 * requested-vs-confirmed cancellation distinction. */
export function agentTasks(snapshot: any): any[] {
  return (snapshot?.tasks ?? []).filter((t: any) => t.kind === "agent_task");
}

/** R2 (§15.15) navigation anchors: stable DOM ids cross-linking
 * child task ↔ tool-call part ↔ Petri transition execution ↔
 * gate/artifact, projected from the same normalized records the
 * server snapshot carries (no duplicated execution state).
 * `workflowAnchorId` must match `raxor_agent::anchor_id`. */
export function workflowAnchorId(kind: string, id: string): string {
  return `workflow-${kind}-${String(id).replace(/[^A-Za-z0-9_-]/g, "-")}`;
}

export interface WorkflowAnchor {
  kind: string;
  id: string;
  anchor_id: string;
  label: string;
  task_id?: string | null;
  transition_execution_id?: string | null;
  transition_key?: string | null;
}

export function workflowAnchors(snapshot: any): WorkflowAnchor[] {
  if (Array.isArray(snapshot?.anchors) && snapshot.anchors.length) {
    return snapshot.anchors;
  }
  // Derive client-side for older snapshots without server anchors.
  const executions: any[] = snapshot?.transition_executions ?? [];
  const transitionKey = (execId: any) =>
    executions.find((e) => e.id === execId)?.transition_key ?? null;
  const anchors: WorkflowAnchor[] = [];
  for (const t of snapshot?.tasks ?? []) {
    anchors.push({
      kind: "task", id: t.id, anchor_id: workflowAnchorId("task", t.id),
      label: `${t.kind ?? "task"} task (${t.status ?? "?"})`,
      task_id: t.id,
      transition_execution_id: t.transition_execution_id ?? null,
      transition_key: transitionKey(t.transition_execution_id),
    });
  }
  for (const c of snapshot?.tool_calls ?? []) {
    anchors.push({
      kind: "tool_call", id: c.id,
      anchor_id: workflowAnchorId("tool-call", c.id),
      label: `tool ${c.tool_name ?? "tool"} (${c.status ?? "?"})`,
      task_id: c.task_id ?? null,
      transition_execution_id: c.transition_execution_id ?? null,
      transition_key: transitionKey(c.transition_execution_id),
    });
  }
  for (const e of executions) {
    anchors.push({
      kind: "transition", id: e.id,
      anchor_id: workflowAnchorId("transition", e.id),
      label: `transition ${e.transition_key ?? "?"} attempt ${e.attempt ?? 0} (${e.status ?? "?"})`,
      transition_execution_id: e.id,
      transition_key: e.transition_key ?? null,
    });
  }
  for (const g of pendingGates(snapshot)) {
    anchors.push({
      kind: "gate", id: g.id, anchor_id: workflowAnchorId("gate", g.id),
      label: `${g.kind ?? "gate"} gate`,
      task_id: g.task_id ?? null,
      transition_execution_id: g.transition_execution_id ?? null,
      transition_key: transitionKey(g.transition_execution_id),
    });
  }
  for (const a of snapshot?.artifacts ?? []) {
    anchors.push({
      kind: "artifact", id: a.id,
      anchor_id: workflowAnchorId("artifact", a.id),
      label: `artifact ${a.name ?? a.id}`,
      task_id: a.task_id ?? null,
      transition_execution_id: a.transition_execution_id ?? null,
      transition_key: transitionKey(a.transition_execution_id),
    });
  }
  return anchors;
}

/** Child tasks of a subagent-dispatch parent task. */
export function childTasks(snapshot: any, parentTaskId: string): any[] {
  return (snapshot?.tasks ?? []).filter(
    (t: any) => t.parent_task_id === parentTaskId,
  );
}

export function pendingGates(snapshot: any): any[] {
  if (Array.isArray(snapshot?.pending_gates)) return snapshot.pending_gates;
  const approvals = (snapshot?.approvals ?? [])
    .filter((a: any) => a.status === "pending")
    .map((a: any) => ({ kind: "approval", id: a.id, capability: a.capability }));
  const elicitations = (snapshot?.elicitations ?? [])
    .filter((e: any) => e.status === "pending")
    .map((e: any) => ({ kind: "elicitation", id: e.id, message: e.message }));
  return [...approvals, ...elicitations];
}

export function cancelState(run: any): "none" | "requested" | "confirmed" {
  const state = run?.cancellation?.state;
  if (state === "requested" || state === "confirmed") return state;
  if (run?.cancel_confirmed_at || run?.status === "cancelled") return "confirmed";
  if (run?.cancel_requested_at || run?.status === "cancel_requested") {
    return "requested";
  }
  return "none";
}

export function unknownExecutions(snapshot: any): any[] {
  return (snapshot?.transition_executions ?? []).filter(
    (e: any) => e.status === "unknown",
  );
}

const shortId = (id: unknown) =>
  typeof id === "string" && id.length > 12 ? `${id.slice(0, 8)}…` : String(id ?? "—");

/**
 * Agent-task status/gates panel for the executable viewer: pinned
 * profile revision + session record, provider run, bounded-context
 * hash/policy, tool calls, artifacts, expansion overlays, pending
 * approval/elicitation gates (decision resumes the same attempt),
 * unknown-effect resolution, and cancellation requested vs
 * confirmed. Commands only — the server fires transitions.
 */
export function AgentTaskPanel({ rest, run, onChanged }: {
  rest: RestFn;
  run: any;
  onChanged?: () => void;
}) {
  const [busy, setBusy] = useState("");
  const [error, setError] = useState("");
  const tasks = [
    ...(run?.tasks ?? []).filter((t: any) => t.kind === "subagent_dispatch"),
    ...agentTasks(run),
  ];
  const anchors = workflowAnchors(run);
  const executions: any[] = run?.transition_executions ?? [];
  const gates = pendingGates(run);
  const unknowns = unknownExecutions(run);
  const overlays: any[] = run?.expansion_overlays ?? [];
  const toolCalls: any[] = run?.tool_calls ?? [];
  const artifacts: any[] = run?.artifacts ?? [];
  const cancel = cancelState(run);
  if (!tasks.length && !gates.length && !unknowns.length && !overlays.length
      && cancel === "none") {
    return null;
  }
  const act = async (key: string, path: string, body: any) => {
    setBusy(key);
    setError("");
    try {
      const res = await rest(path, {
        method: "POST",
        body: JSON.stringify(body),
      });
      if (!res.ok) {
        setError(formatWorkflowError(await res.json().catch(() => null),
          `Command failed (${res.status})`));
        return;
      }
      onChanged?.();
    } catch (e: any) {
      setError(`Command failed: ${e?.message ?? e}`);
    } finally {
      setBusy("");
    }
  };
  return (
    <div data-slot="workflow-agent-tasks" aria-label="Agent tasks">
      <p className="hint" role="status" data-slot="workflow-cancel-state">
        Cancellation: {cancel}
        {cancel === "requested"
          ? " — waiting for executors to confirm termination"
          : cancel === "confirmed"
            ? " — executors terminated or recorded unknown"
            : ""}
        {run?.status === "waiting_gate" ? " · waiting on a gate decision" : ""}
        {run?.status === "needs_reconciliation"
          ? " · unknown external effect needs reconciliation"
          : ""}
      </p>
      {tasks.map((task: any) => (
        <div key={task.id} id={workflowAnchorId("task", task.id)}
          data-slot="workflow-agent-task">
          <p className="hint">
            {task.kind === "subagent_dispatch" ? "Subagent dispatch" : "Agent task"}{" "}
            {shortId(task.id)} · {task.status}
            {task.parent_task_id ? (
              <>
                {" · parent "}
                <a href={`#${workflowAnchorId("task", task.parent_task_id)}`}>
                  {shortId(task.parent_task_id)}
                </a>
              </>
            ) : null}
            {task.transition_execution_id ? (
              <>
                {" · "}
                <a href={`#${workflowAnchorId("transition", task.transition_execution_id)}`}>
                  transition
                </a>
              </>
            ) : null}
            {" · "}profile {task.profile_id ?? "—"} rev {task.profile_revision ?? "—"}
            {" · "}agent {task.agent_id ?? "—"}
            {" · "}session {shortId(task.session_record_id)}
            {" · "}provider run {shortId(task.run_id)}
            {task.context_package_hash
              ? ` · context ${String(task.context_package_hash).slice(0, 12)}…`
              : ""}
          </p>
          {task.context_policy_json ? (
            <p className="hint">
              Context policy: {JSON.stringify(task.context_policy_json)}
            </p>
          ) : null}
        </div>
      ))}
      {toolCalls.length ? (
        <div data-slot="workflow-tool-calls">
          {toolCalls.map((t: any) => (
            <p key={t.id} className="hint"
              id={workflowAnchorId("tool-call", t.id)}>
              Tool call {t.tool_name} ({t.status})
              {t.task_id ? (
                <>
                  {" · "}
                  <a href={`#${workflowAnchorId("task", t.task_id)}`}>task</a>
                </>
              ) : null}
              {t.transition_execution_id ? (
                <>
                  {" · "}
                  <a href={`#${workflowAnchorId("transition", t.transition_execution_id)}`}>
                    transition
                  </a>
                </>
              ) : null}
              {t.approval_id ? (
                <>
                  {" · "}
                  <a href={`#${workflowAnchorId("gate", t.approval_id)}`}>gate</a>
                </>
              ) : null}
            </p>
          ))}
        </div>
      ) : null}
      {executions.length ? (
        <div data-slot="workflow-transition-anchors">
          {executions.map((e: any) => (
            <p key={e.id} className="hint"
              id={workflowAnchorId("transition", e.id)}>
              Transition {e.transition_key} attempt {e.attempt} ({e.status})
              {anchors
                .filter((a) => a.transition_execution_id === e.id
                  && a.kind === "task")
                .map((a) => (
                  <span key={a.anchor_id}>
                    {" · "}
                    <a href={`#${a.anchor_id}`}>{a.label}</a>
                  </span>
                ))}
            </p>
          ))}
        </div>
      ) : null}
      {artifacts.length ? (
        <p className="hint" data-slot="workflow-artifacts">
          Artifacts: {artifacts.map((a: any) => (
            <span key={a.id} id={workflowAnchorId("artifact", a.id)}>
              {a.name ?? shortId(a.id)}{" "}
            </span>
          ))}
        </p>
      ) : null}
      {overlays.length ? (
        <p className="hint" data-slot="workflow-expansions">
          Graph expanded: {overlays.map((o: any) =>
            `${o.expansion_id} (+${o.overlay_json?.added_nodes ?? "?"} nodes)`)
            .join(", ")} — overlay replayed with the pinned revision
        </p>
      ) : null}
      {gates.map((gate: any) => (
        <div key={`${gate.kind}-${gate.id}`}
          id={workflowAnchorId("gate", gate.id)} data-slot="workflow-gate">
          <p className="hint" role="status">
            {gate.kind === "approval"
              ? `Approval required: ${gate.capability ?? "tool call"}`
              : `Question: ${gate.message ?? "elicitation"}`}
            {" "}({shortId(gate.id)}) — decision resumes the same attempt
          </p>
          <div style={{ display: "flex", gap: 8 }}>
            {gate.kind === "approval" ? (
              <>
                <button type="button" className="btn btn-primary"
                  disabled={busy === gate.id}
                  onClick={() => void act(gate.id,
                    `/approvals/${gate.id}/decision`,
                    { decision: "allow_once" })}>
                  Approve
                </button>
                <button type="button" className="btn btn-ghost"
                  disabled={busy === gate.id}
                  onClick={() => void act(gate.id,
                    `/approvals/${gate.id}/decision`,
                    { decision: "deny" })}>
                  Deny
                </button>
              </>
            ) : (
              <>
                <button type="button" className="btn btn-primary"
                  disabled={busy === gate.id}
                  onClick={() => void act(gate.id,
                    `/elicitations/${gate.id}/answer`,
                    { action: "accept", content: {} })}>
                  Accept
                </button>
                <button type="button" className="btn btn-ghost"
                  disabled={busy === gate.id}
                  onClick={() => void act(gate.id,
                    `/elicitations/${gate.id}/answer`,
                    { action: "decline" })}>
                  Decline
                </button>
              </>
            )}
          </div>
        </div>
      ))}
      {unknowns.map((exec: any) => (
        <div key={exec.id} data-slot="workflow-unknown-effect">
          <p className="hint" role="alert">
            Unknown external effect on {exec.transition_key} attempt{" "}
            {exec.attempt} — not replayed automatically. Resolve explicitly:
          </p>
          <div style={{ display: "flex", gap: 8 }}>
            <button type="button" className="btn btn-ghost"
              disabled={busy === exec.id}
              onClick={() => void act(exec.id,
                `/workflow-runs/${run.workflow_run_id}/executions/${exec.id}/resolve`,
                { resolution: "mark_failed" })}>
              Mark failed
            </button>
            <button type="button" className="btn btn-ghost"
              disabled={busy === exec.id}
              onClick={() => void act(exec.id,
                `/workflow-runs/${run.workflow_run_id}/executions/${exec.id}/resolve`,
                { resolution: "retry" })}>
              Retry as new attempt
            </button>
          </div>
        </div>
      ))}
      {error ? <p className="rx-error" role="alert">{error}</p> : null}
    </div>
  );
}



/** Conversation conversion (§6.2/§15.13): explicit source scope ->
 * non-executable proposal -> readonly review (graph, params,
 * executors, permissions, per-transition side-effect
 * classification, validation errors) -> explicit publish. */

export type ConversionScopeKind = "prompt_unit" | "branch" | "selected";

export function buildConversionScope(
  kind: ConversionScopeKind,
  selection: {
    promptMessageId?: string;
    branchId?: string;
    messageIds?: string[];
    parts?: { message_id: string; part_index: number }[];
  },
): { ok: true; scope: any } | { ok: false; error: string } {
  if (kind === "prompt_unit") {
    if (!selection.promptMessageId) {
      return { ok: false, error: "Select a user prompt for the prompt unit" };
    }
    return { ok: true, scope: { kind, message_id: selection.promptMessageId } };
  }
  if (kind === "branch") {
    return {
      ok: true,
      scope: { kind, branch_id: selection.branchId ? selection.branchId : null },
    };
  }
  const messageIds = selection.messageIds ?? [];
  if (!messageIds.length) {
    return { ok: false, error: "Select at least one message" };
  }
  const scope: any = { kind, message_ids: messageIds };
  if (selection.parts?.length) scope.parts = selection.parts;
  return { ok: true, scope };
}

export function proposalReviewFlags(proposal: any): any[] {
  return (proposal?.classifications ?? []).filter(
    (c: any) => c.requires_user_review);
}

export function classificationSummary(c: any): string {
  const policy = c.idempotency_policy
    ? `policy: ${c.idempotency_policy}`
    : "no retry/idempotency policy declared";
  const review = c.requires_user_review
    ? ` · REQUIRES REVIEW${c.review_reasons?.length
      ? `: ${c.review_reasons.join("; ")}` : ""}`
    : "";
  return `${c.transition_key} (${c.handler_key}) — ${c.effect_class}, `
    + `max ${c.max_attempts} attempt(s), ${policy}${review}`;
}

export function proposalScopeSummary(proposal: any): string {
  const scope = proposal?.source_scope ?? {};
  const messages = scope.message_ids?.length ?? 0;
  const parts = scope.part_refs?.length ?? 0;
  return `${proposal?.scope_kind ?? scope.kind ?? "?"} scope · `
    + `${messages} message(s), ${parts} part(s) · branch `
    + `${scope.branch_id ?? "main"} · source hash `
    + `${String(proposal?.source_hash ?? "").slice(0, 12)}…`;
}

const messageExcerpt = (m: any) => {
  const text = m?.content_json?.text ?? m?.content?.text ?? "";
  const flat = String(text).replace(/\s+/g, " ").trim();
  return flat ? flat.slice(0, 80) : "(no text)";
};

export function ProposalReview({ proposal }: { proposal: any }) {
  if (!proposal) return null;
  const errors: any[] = proposal.validation_errors ?? [];
  const flags = proposalReviewFlags(proposal);
  return (
    <div data-slot="workflow-proposal-review" aria-label="Workflow proposal review">
      <p className="hint" role="status" data-slot="workflow-proposal-status">
        Proposal {shortId(proposal.id)} · {proposal.status} ·{" "}
        {proposal.source_kind} · NOT executable until explicitly published
      </p>
      <p className="hint" data-slot="workflow-proposal-scope">
        Source: {proposalScopeSummary(proposal)}
      </p>
      {errors.length ? (
        <div data-slot="workflow-proposal-errors">
          <p className="rx-error" role="alert">
            Validation failed — proposal rejected, nothing can run:
          </p>
          <ul>
            {errors.map((e: any, i: number) => (
              <li key={i} className="hint">
                {e.path}: {e.message} ({e.code})
              </li>
            ))}
          </ul>
        </div>
      ) : null}
      {(proposal.warnings ?? []).map((w: string, i: number) => (
        <p key={i} className="hint" role="note">Warning: {w}</p>
      ))}
      {proposal.definition ? (
        <ExecutableWorkflowView
          definition={proposal.definition}
          status={`proposal ${proposal.status} — readonly review, not executable`}
        />
      ) : null}
      {(proposal.definition?.params ?? []).length ? (
        <p className="hint" data-slot="workflow-proposal-params">
          Parameters: {(proposal.definition.params as any[]).map((p) =>
            `${p.name} (${p.type}${p.required ? ", required" : ""}`
            + `${p.default !== undefined
              ? `, default ${JSON.stringify(p.default).slice(0, 60)}` : ""})`,
          ).join("; ")}
        </p>
      ) : null}
      <p className="hint" data-slot="workflow-proposal-executors">
        Executors: {(proposal.executors ?? []).join(", ") || "none"}
        {" · "}Permissions: {(proposal.permissions ?? []).join(", ") || "none"}
      </p>
      <div data-slot="workflow-proposal-classifications">
        {(proposal.classifications ?? []).map((c: any) => (
          <p key={c.transition_key} className="hint"
            data-slot="workflow-proposal-classification">
            {classificationSummary(c)}
            {isScriptHandlerKey(c.handler_key) ? (
              <span className="rx-handler-pill rx-handler-registered"
                data-slot="workflow-registered-handler">
                registered handler
                {handlerPinLabel((proposal.definition?.transitions ?? [])
                  .find((t: any) => t.key === c.transition_key)
                  ?.handler_pin)
                  ? ` @ ${handlerPinLabel(
                    (proposal.definition?.transitions ?? [])
                      .find((t: any) => t.key === c.transition_key)
                      ?.handler_pin)}`
                  : ""}
              </span>) : null}
            {(c.source_refs ?? []).length
              ? ` · source: ${(c.source_refs as any[]).map((r) =>
                `${shortId(r.message_id)}`
                + `${r.part_index !== undefined ? `#${r.part_index}` : ""}`
                + `${r.tool_call_id ? ` (${r.tool_call_id})` : ""}`).join(", ")}`
              : ""}
          </p>
        ))}
      </div>
      {!(proposal.classifications ?? []).length
        && (proposal.definition?.transitions ?? [])
          .some((t: any) => isScriptHandlerKey(t.handler_key)) ? (
        <div data-slot="workflow-proposal-handlers">
          {(proposal.definition.transitions as any[])
            .filter((t) => isScriptHandlerKey(t.handler_key))
            .map((t) => (
              <p key={t.key} className="hint">
                {t.key} ({t.handler_key}){" "}
                <span className="rx-handler-pill rx-handler-registered"
                  data-slot="workflow-registered-handler">
                  registered handler
                  {handlerPinLabel(t.handler_pin)
                    ? ` @ ${handlerPinLabel(t.handler_pin)}` : ""}
                </span>
              </p>
            ))}
        </div>
      ) : null}
      {flags.length ? (
        <p className="hint" role="alert" data-slot="workflow-proposal-review-flags">
          {flags.length} transition(s) require explicit review before publish.
        </p>
      ) : null}
      {proposal.status === "published" ? (
        <p className="hint" role="status" data-slot="workflow-proposal-published">
          Published as immutable revision{" "}
          {shortId(proposal.workflow_template_revision_id)} of template{" "}
          {shortId(proposal.workflow_template_id)} (hash{" "}
          {String(proposal.definition_hash ?? "").slice(0, 12)}…) — run it
          now below, or later from the Run workflow tab.
        </p>
      ) : null}
    </div>
  );
}

export function WorkflowConvertPanel({ rest, conversationId, workspaceId,
  quick = false, onPublished }: {
  rest: RestFn;
  conversationId: string;
  /** Bound workspace for Run-now (conversation binding is the
   *  server-side default when omitted). */
  workspaceId?: string;
  /** One-click quick convert: auto-propose from the LATEST prompt
   *  unit (no scope picking), review, Publish, then Run now. The
   *  manual scope picker stays one toggle away. */
  quick?: boolean;
  onPublished?: () => void;
}) {
  const [messages, setMessages] = useState<any[]>([]);
  const [kind, setKind] = useState<ConversionScopeKind>("prompt_unit");
  const [promptMessageId, setPromptMessageId] = useState("");
  const [branchId, setBranchId] = useState("");
  const [selectedMessages, setSelectedMessages] = useState<string[]>([]);
  const [selectedParts, setSelectedParts] = useState<string[]>([]);
  const [name, setName] = useState("");
  const [llmDraftText, setLlmDraftText] = useState("");
  const [proposal, setProposal] = useState<any>(null);
  const [ack, setAck] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  // Quick mode hides the scope picker until asked; manual mode is
  // the original explicit-scope flow, unchanged.
  const [manual, setManual] = useState(!quick);
  const [quickPrompt, setQuickPrompt] = useState<any>(null);
  const [runParamValues, setRunParamValues] =
    useState<Record<string, string>>({});
  const [run, setRun] = useState<any>(null);
  const [runBusy, setRunBusy] = useState(false);
  const watchRef = useRef(0);
  useEffect(() => () => { watchRef.current += 1; }, []);

  useEffect(() => {
    let live = true;
    void (async () => {
      try {
        const res = await rest(
          `/messages?conversation_id=${encodeURIComponent(conversationId)}`);
        if (!res.ok || !live) return;
        const body = await res.json();
        const items = [...(body.items ?? [])].sort(
          (a: any, b: any) => (a.sequence ?? 0) - (b.sequence ?? 0));
        setMessages(items);
        const firstUser = items.find((m: any) => m.role === "user");
        if (firstUser) setPromptMessageId(firstUser.id);
        if (quick) {
          const latest = latestPromptMessage(items);
          if (!latest) {
            setError("No user prompt in this conversation yet — send a "
              + "prompt first, then convert it to a workflow.");
            return;
          }
          setQuickPrompt(latest);
          setPromptMessageId(latest.id);
          void proposeScope(
            { kind: "prompt_unit", message_id: latest.id },
            `Workflow: ${messageExcerpt(latest)}`.slice(0, 120));
        }
      } catch { /* scope picker stays empty; server validates */ }
    })();
    return () => { live = false; };
    // proposeScope is stable enough for the one-shot auto-propose;
    // re-running on its identity would re-propose.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [rest, conversationId, quick]);

  const branches = useMemo(() => {
    const seen = new Set<string>();
    for (const m of messages) seen.add(m.branch_id ?? "main");
    return [...seen];
  }, [messages]);

  const toggle = (list: string[], set: (v: string[]) => void, value: string) =>
    set(list.includes(value) ? list.filter((v) => v !== value) : [...list, value]);

  const proposeScope = useCallback(async (
    scope: any, nameOverride?: string, revise = false,
  ) => {
    let llmDraft: any;
    if (!nameOverride && llmDraftText.trim()) {
      const parsed = parseTemplateImport(llmDraftText);
      if (!parsed.ok) {
        setError(`LLM draft JSON: ${parsed.error}`);
        return;
      }
      llmDraft = parsed.value;
    }
    setBusy(true);
    setError("");
    setNotice("");
    setAck(false);
    setRun(null);
    try {
      const path = revise && proposal?.id
        ? `/workflow-proposals/${proposal.id}/revise`
        : "/workflow-proposals";
      const workflowName = (nameOverride ?? name).trim();
      const res = await rest(path, {
        method: "POST",
        body: JSON.stringify({
          conversation_id: conversationId,
          ...(workflowName ? { name: workflowName } : {}),
          scope,
          ...(llmDraft ? { llm_draft: llmDraft } : {}),
        }),
      });
      const body = await res.json().catch(() => null);
      if (!res.ok) {
        setError(formatWorkflowError(body, `Proposal failed (${res.status})`));
        return;
      }
      setProposal(body);
      setNotice(body.status === "validated"
        ? "Proposal validated — review classifications, then publish explicitly."
        : "Proposal rejected — validation errors are listed below.");
    } catch (e: any) {
      setError(`Proposal failed: ${e?.message ?? e}`);
    } finally {
      setBusy(false);
    }
  }, [llmDraftText, name, conversationId, proposal, rest]);

  const propose = useCallback(async (revise: boolean) => {
    const built = buildConversionScope(kind, {
      promptMessageId,
      branchId,
      messageIds: selectedMessages,
      parts: selectedParts.map((key) => {
        const [message_id, index] = key.split("#");
        return { message_id, part_index: Number(index) };
      }),
    });
    if (!built.ok) {
      setError(built.error);
      return;
    }
    await proposeScope(built.scope, undefined, revise);
  }, [kind, promptMessageId, branchId, selectedMessages, selectedParts,
    proposeScope]);

  const publish = useCallback(async () => {
    if (!proposal?.id) return;
    setBusy(true);
    setError("");
    try {
      const res = await rest(`/workflow-proposals/${proposal.id}/publish`, {
        method: "POST",
        body: JSON.stringify({ acknowledge_review_flags: ack }),
      });
      const body = await res.json().catch(() => null);
      if (!res.ok) {
        setError(formatWorkflowError(body, `Publish failed (${res.status})`));
        return;
      }
      setProposal(body);
      setRunParamValues(paramDefaultValues(body.definition?.params ?? []));
      setNotice("Published immutable revision — the proposal itself never ran. "
        + "Run it now below, or later from the Run workflow tab.");
      onPublished?.();
    } catch (e: any) {
      setError(`Publish failed: ${e?.message ?? e}`);
    } finally {
      setBusy(false);
    }
  }, [proposal, ack, rest, onPublished]);

  // Run now: launch the just-published revision with the prefilled
  // params form, bound to the conversation's workspace, and watch
  // the snapshot until it settles (viewer + result below).
  const runNow = useCallback(async () => {
    if (!proposal?.workflow_template_id) return;
    const specs: WorkflowParamSpec[] = proposal.definition?.params ?? [];
    const coerced = coerceParams(specs, runParamValues);
    if (!coerced.ok) {
      setError(coerced.error);
      return;
    }
    setRunBusy(true);
    setError("");
    try {
      const res = await rest("/workflow-runs", {
        method: "POST",
        headers: { "idempotency-key": crypto.randomUUID() },
        body: JSON.stringify({
          conversation_id: conversationId,
          template_id: proposal.workflow_template_id,
          ...(proposal.workflow_template_revision_id
            ? { template_revision_id: proposal.workflow_template_revision_id }
            : {}),
          params: coerced.params,
          ...(workspaceId ? { workspace_id: workspaceId } : {}),
        }),
      });
      const body = await res.json().catch(() => null);
      if (!res.ok) {
        setError(formatWorkflowError(body,
          `Workflow launch failed (${res.status})`));
        return;
      }
      const runId = body.workflow_run_id;
      const generation = ++watchRef.current;
      for (;;) {
        const snapRes = await rest(`/workflow-runs/${runId}`);
        if (!snapRes.ok) {
          setError(formatWorkflowError(
            await snapRes.json().catch(() => null),
            `Run status failed (${snapRes.status})`));
          return;
        }
        const snapshot = await snapRes.json();
        if (watchRef.current !== generation) return;
        setRun(snapshot);
        if (["completed", "failed", "cancelled", "needs_reconciliation"]
            .includes(snapshot.status)) return;
        await new Promise((resolve) => setTimeout(resolve, 400));
      }
    } catch (e: any) {
      setError(`Workflow launch failed: ${e?.message ?? e}`);
    } finally {
      setRunBusy(false);
    }
  }, [proposal, runParamValues, rest, conversationId, workspaceId]);

  const flags = proposalReviewFlags(proposal);
  const runSpecs: WorkflowParamSpec[] = proposal?.definition?.params ?? [];
  const resultText = workflowRunResultText(run);
  return (
    <div data-slot="workflow-convert" aria-label="Create workflow from this conversation">
      {quick && !manual ? (
        <div data-slot="workflow-quick-convert">
          <p className="hint">
            <strong>Convert to workflow</strong> — one click proposed a
            workflow from your latest prompt
            {quickPrompt ? <>: “{messageExcerpt(quickPrompt)}”</> : null}.
            Review the graph, inferred parameters and side-effect
            classifications, then Publish and Run now. Nothing runs
            until you publish.
          </p>
          {busy && !proposal ? (
            <p className="hint" role="status">Proposing workflow…</p>
          ) : null}
          <button type="button" className="btn btn-ghost"
            onClick={() => setManual(true)}>
            Choose scope manually…
          </button>
        </div>
      ) : (
        <p className="hint">
          Convert an explicit slice of this conversation into a reviewed,
          non-executable proposal. Tool calls become agent transitions with
          provenance; nothing runs until you publish an immutable revision.
        </p>
      )}
      {manual ? (<>
      <label className="field">
        <span>Source scope</span>
        <select value={kind} aria-label="Conversion scope"
          onChange={(e) => setKind(e.target.value as ConversionScopeKind)}>
          <option value="prompt_unit">Prompt unit (one prompt + its replies)</option>
          <option value="branch">Branch (all messages on a branch)</option>
          <option value="selected">Selected messages / parts</option>
        </select>
      </label>
      {kind === "prompt_unit" ? (
        <label className="field">
          <span>User prompt</span>
          <select value={promptMessageId} aria-label="Prompt message"
            onChange={(e) => setPromptMessageId(e.target.value)}>
            {messages.filter((m) => m.role === "user").map((m) => (
              <option key={m.id} value={m.id}>
                #{m.sequence} {messageExcerpt(m)}
              </option>
            ))}
          </select>
        </label>
      ) : null}
      {kind === "branch" ? (
        <label className="field">
          <span>Branch</span>
          <select value={branchId} aria-label="Branch"
            onChange={(e) => setBranchId(e.target.value)}>
            <option value="">Active / main</option>
            {branches.map((b) => (
              <option key={b} value={b}>{b}</option>
            ))}
          </select>
        </label>
      ) : null}
      {kind === "selected" ? (
        <div data-slot="workflow-convert-selection">
          {messages.map((m) => (
            <div key={m.id}>
              <label className="hint">
                <input type="checkbox"
                  aria-label={`Select message ${m.id}`}
                  checked={selectedMessages.includes(m.id)}
                  onChange={() => toggle(selectedMessages, setSelectedMessages, m.id)} />
                {" "}#{m.sequence} {m.role}: {messageExcerpt(m)}
              </label>
              {selectedMessages.includes(m.id)
                ? (m.parts_json ?? []).map((part: any, index: number) => (
                  <label key={index} className="hint" style={{ display: "block", marginLeft: 24 }}>
                    <input type="checkbox"
                      aria-label={`Select part ${index} of ${m.id}`}
                      checked={selectedParts.includes(`${m.id}#${index}`)}
                      onChange={() => toggle(selectedParts, setSelectedParts, `${m.id}#${index}`)} />
                    {" "}part {index}: {part.type}
                    {part.toolName ? ` (${part.toolName})` : ""}
                  </label>
                ))
                : null}
            </div>
          ))}
          <p className="hint">
            With no parts checked, whole messages are converted; checking
            parts converts exactly those parts.
          </p>
        </div>
      ) : null}
      <label className="field">
        <span>Workflow name</span>
        <input value={name} aria-label="Converted workflow name"
          onChange={(e) => setName(e.target.value)}
          placeholder="Workflow from conversation" />
      </label>
      <label className="field">
        <span>LLM draft JSON (optional, untrusted — validated server-side)</span>
        <textarea value={llmDraftText} aria-label="LLM draft JSON" rows={6}
          onChange={(e) => setLlmDraftText(e.target.value)}
          placeholder='{"definition": {...}, "transition_provenance": [...]}'
          style={{ fontFamily: "monospace", fontSize: 12 }} />
      </label>
      <div style={{ display: "flex", gap: 8 }}>
        <button type="button" className="btn btn-primary" disabled={busy}
          onClick={() => void propose(false)}>
          Propose workflow
        </button>
        {proposal && proposal.status !== "published" ? (
          <button type="button" className="btn btn-ghost" disabled={busy}
            onClick={() => void propose(true)}>
            Revise proposal
          </button>
        ) : null}
      </div>
      </>) : null}
      <ProposalReview proposal={proposal} />
      {proposal?.status === "validated" ? (
        <>
          {flags.length ? (
            <label className="hint">
              <input type="checkbox" aria-label="Acknowledge review flags"
                checked={ack} onChange={(e) => setAck(e.target.checked)} />
              {" "}I reviewed the flagged transitions and their
              side-effect classifications
            </label>
          ) : null}
          <button type="button" className="btn btn-primary"
            disabled={busy || (flags.length > 0 && !ack)}
            onClick={() => void publish()}>
            {quick && !manual ? "Publish" : "Publish immutable revision"}
          </button>
        </>
      ) : null}
      {proposal?.status === "published" ? (
        <div data-slot="workflow-run-now">
          <p className="hint">
            <strong>Run now</strong> — parameters prefilled from the
            inferred defaults; the run is bound to{" "}
            {workspaceId
              ? <>workspace <code>{workspaceId}</code></>
              : "this conversation's bound workspace (server default if none)"}.
          </p>
          {runSpecs.map((spec) => (
            <label className="field" key={spec.name}>
              <span>
                {spec.name} ({spec.type}{spec.required ? ", required" : ""})
                {spec.description ? ` — ${spec.description}` : ""}
              </span>
              <input
                value={runParamValues[spec.name] ?? ""}
                aria-label={`Run parameter ${spec.name}`}
                placeholder={spec.type === "secret_ref"
                  ? "secret reference (never plaintext)"
                  : spec.default !== undefined
                    ? `default: ${JSON.stringify(spec.default)}`
                    : ""}
                onChange={(e) => setRunParamValues((prev) => ({
                  ...prev, [spec.name]: e.target.value,
                }))}
              />
            </label>
          ))}
          <button type="button" className="btn btn-primary"
            disabled={runBusy} onClick={() => void runNow()}>
            {runBusy ? "Running…" : "Run now"}
          </button>
          {run ? (
            <>
              <ExecutableWorkflowView
                definition={run.definition ?? proposal.definition}
                tokens={run.tokens}
                executions={run.transition_executions}
                status={run.status}
              />
              <p className="hint" role="status"
                data-slot="workflow-run-now-status">
                Run {run.workflow_run_id} · {run.status}
                {run.failure
                  ? ` · failure ${JSON.stringify(run.failure)}` : ""}
              </p>
              {resultText ? (
                <pre className="rx-workflow-result" role="status"
                  data-slot="workflow-run-result">{resultText}</pre>
              ) : null}
            </>
          ) : null}
        </div>
      ) : null}
      {notice ? <p className="hint" role="status">{notice}</p> : null}
      {error ? <p className="rx-error" role="alert">{error}</p> : null}
    </div>
  );
}

const TERMINAL = ["completed", "failed", "cancelled"];


/** Unknown measurements render as "unknown", never zero (R3-R5). */
export function fmtUnknown(value: unknown, suffix = ""): string {
  return value === null || value === undefined ? "unknown" : `${value}${suffix}`;
}

export function fmtBytes(value: unknown): string {
  if (typeof value !== "number") return "unknown";
  if (value >= 1024 ** 3) return `${(value / 1024 ** 3).toFixed(2)} GiB`;
  if (value >= 1024 ** 2) return `${(value / 1024 ** 2).toFixed(1)} MiB`;
  if (value >= 1024) return `${(value / 1024).toFixed(1)} KiB`;
  return `${value} B`;
}

export function fmtMs(value: unknown): string {
  if (typeof value !== "number") return "unknown";
  return value >= 1000 ? `${(value / 1000).toFixed(2)} s` : `${value} ms`;
}

/** One-line admission summary for a persisted decision row. */
export function admissionSummary(decision: any): string {
  const reasons = (decision?.reasons_json ?? [])
    .map((r: any) => r.code)
    .join(", ");
  const override = decision?.override_reason
    ? ` · override: ${decision.override_reason}`
    : "";
  return `${decision?.transition_key ?? "preflight"}: ${decision?.outcome}`
    + (reasons ? ` (${reasons})` : "") + override;
}

/**
 * Usage / timing / resource / admission telemetry for one run
 * (Waves R3-R5). Snapshot records are shown as latest occupancy,
 * never summed; unknown values stay "unknown".
 */
export function WorkflowTelemetryPanel({ rest, run, onChanged }: {
  rest: RestFn;
  run: any;
  onChanged?: () => void;
}) {
  const [error, setError] = useState("");
  const usage = run?.usage?.stats ?? run?.usage ?? {};
  const snapshot = usage.latest_snapshot ?? null;
  const timing = run?.timing ?? {};
  const resources = run?.resources ?? {};
  const scope = (name: string) =>
    (resources.scopes ?? []).find((entry: any) => entry.scope === name);
  const decisions: any[] = run?.admission_decisions ?? [];

  const override = async (decision: any) => {
    const reason = window.prompt(
      "Override reason (recorded in the audit trail):", "");
    if (!reason?.trim()) return;
    const res = await rest(
      `/workflow-runs/${run.workflow_run_id}/admission/${decision.id}/override`,
      { method: "POST", body: JSON.stringify({ reason: reason.trim() }) });
    if (!res.ok) {
      setError(formatWorkflowError(await res.json().catch(() => null),
        `Override failed (${res.status})`));
      return;
    }
    onChanged?.();
  };

  const exportRun = async () => {
    const res = await rest(`/workflow-runs/${run.workflow_run_id}/export`);
    if (!res.ok) {
      setError(formatWorkflowError(await res.json().catch(() => null),
        `Export failed (${res.status})`));
      return;
    }
    const blob = new Blob([JSON.stringify(await res.json(), null, 2)],
      { type: "application/json" });
    const url = URL.createObjectURL(blob);
    const link = document.createElement("a");
    link.href = url;
    link.download = `raxor-workflow-run-${run.workflow_run_id}.json`;
    link.click();
    URL.revokeObjectURL(url);
  };

  return (
    <section aria-label="Workflow telemetry" data-slot="workflow-telemetry"
      style={{ display: "grid", gap: 6, fontSize: 13 }}>
      <h4 style={{ margin: 0 }}>Usage · timing · resources · admission</h4>
      <p className="hint" data-slot="workflow-usage" style={{ margin: 0 }}>
        Usage: input {fmtUnknown(usage.input_tokens)} · output{" "}
        {fmtUnknown(usage.output_tokens)} · cached{" "}
        {fmtUnknown(usage.cached_tokens)} · delta records{" "}
        {fmtUnknown(usage.delta_request_count)} · snapshots{" "}
        {fmtUnknown(usage.snapshot_count)} · completeness{" "}
        {usage.completeness ?? "unknown"}
        {snapshot
          ? ` · latest context ${fmtUnknown(snapshot.context_used_tokens)}`
            + `/${fmtUnknown(snapshot.context_size_tokens)}`
            + ` (${snapshot.provider_id ?? "unknown provider"}`
            + `/${snapshot.model ?? "unknown model"})`
          : " · no context snapshot"}
      </p>
      <p className="hint" data-slot="workflow-timing" style={{ margin: 0 }}>
        Timing: queue {fmtMs(timing.queue_wait_ms)} · approval{" "}
        {fmtMs(timing.approval_wait_ms)} · retry{" "}
        {fmtMs(timing.retry_delay_ms)} · wall {fmtMs(timing.wall_ms)}
        {" "}· active (overlap-aware) {fmtMs(timing.active_execution_ms)}
        {" "}· total work {fmtMs(timing.total_work_ms)}
        {" "}· critical path {fmtMs(timing.critical_path_ms)}
        {timing.critical_path_estimated ? " (estimated)" : ""}
        {" "}· {timing.provenance ?? "unknown provenance"}
        {timing.quality ? ` · ${timing.quality}` : ""}
      </p>
      <p className="hint" data-slot="workflow-resources" style={{ margin: 0 }}>
        Resources: child task peak RSS{" "}
        {fmtBytes(scope("child_pid_tree")?.peak_rss_bytes)}
        {" "}· server peak RSS {fmtBytes(scope("server_process")?.peak_rss_bytes)}
        {" "}· host available{" "}
        {fmtBytes(scope("host_system")?.latest_system_available_memory_bytes)}
        {" "}· GPU/VRAM unknown · samples {fmtUnknown(resources.raw_samples)}
      </p>
      {decisions.length ? (
        <ul data-slot="workflow-admission"
          style={{ margin: 0, paddingLeft: 18 }}>
          {decisions.map((decision) => (
            <li key={decision.id}>
              Admission {admissionSummary(decision)}
              {decision.outcome === "require_user_decision"
                && decision.overridable && !decision.override_reason ? (
                  <button type="button" className="btn btn-ghost"
                    style={{ marginLeft: 8 }}
                    onClick={() => void override(decision)}>
                    Override…
                  </button>
                ) : null}
            </li>
          ))}
        </ul>
      ) : (
        <p className="hint" style={{ margin: 0 }}>
          Admission: no resource declarations on this template.
        </p>
      )}
      <div>
        <button type="button" className="btn btn-ghost"
          onClick={() => void exportRun()}>
          Export run JSON
        </button>
      </div>
      {error ? <p className="rx-error" role="alert">{error}</p> : null}
    </section>
  );
}

export function WorkflowLaunchPanel({ rest, conversationId, workspaceId,
  initialTab = "run", quickConvert = false }: {
  rest: RestFn;
  conversationId: string;
  workspaceId?: string;
  initialTab?: "run" | "create" | "convert";
  /** Open the convert tab in one-click quick mode (latest prompt). */
  quickConvert?: boolean;
}) {
  const [tab, setTab] = useState<"run" | "create" | "convert">(initialTab);
  const [templates, setTemplates] = useState<WorkflowTemplate[]>([]);
  const [selectedId, setSelectedId] = useState("");
  const [paramValues, setParamValues] = useState<Record<string, string>>({});
  const [importName, setImportName] = useState("");
  const [importText, setImportText] = useState(
    () => JSON.stringify(SAMPLE_TEMPLATE, null, 2));
  const [run, setRun] = useState<any>(null);
  const [events, setEvents] = useState<string[]>([]);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [busy, setBusy] = useState(false);
  const watchRef = useRef(0);

  const selected = templates.find((t) => t.id === selectedId)
    ?? templates.find((t) => t.latest_published_revision)
    ?? templates[0];
  const published = selected?.latest_published_revision ?? null;
  const definition = published?.definition_json ?? null;
  const paramSpecs: WorkflowParamSpec[] = definition?.params ?? [];

  const refreshTemplates = useCallback(async () => {
    try {
      const res = await rest("/workflow-templates");
      if (!res.ok) {
        setError(formatWorkflowError(await res.json().catch(() => null),
          `Template list failed (${res.status})`));
        return;
      }
      const body = await res.json();
      const items: WorkflowTemplate[] = body.items ?? [];
      setTemplates(items);
      setSelectedId((current) =>
        items.some((t) => t.id === current)
          ? current
          : (items.find((t) => t.latest_published_revision)?.id ?? items[0]?.id ?? ""));
    } catch (e: any) {
      setError(`Template list failed: ${e?.message ?? e}`);
    }
  }, [rest]);

  useEffect(() => {
    void refreshTemplates();
  }, [refreshTemplates]);

  useEffect(() => () => {
    watchRef.current += 1;
  }, []);

  const watchRun = useCallback(async (runId: string) => {
    const generation = ++watchRef.current;
    setEvents([]);
    // SSE event cursor for the live event log; polling the snapshot
    // remains the status source of truth if SSE drops.
    void (async () => {
      try {
        const res = await rest(`/workflow-runs/${runId}/events?after=0`);
        if (!res.ok || !res.body) return;
        const reader = res.body.getReader();
        const decoder = new TextDecoder();
        let buffer = "";
        for (;;) {
          const { done, value } = await reader.read();
          if (done || watchRef.current !== generation) break;
          buffer += decoder.decode(value, { stream: true });
          const chunks = buffer.split("\n\n");
          buffer = chunks.pop() ?? "";
          for (const chunk of chunks) {
            const kind = chunk.match(/^event: (.+)$/m)?.[1];
            if (kind && kind !== "snapshot") {
              setEvents((prev) => [...prev.slice(-49), kind]);
            }
          }
        }
      } catch { /* polling below still drives status */ }
    })();
    for (;;) {
      const res = await rest(`/workflow-runs/${runId}`);
      if (!res.ok) {
        setError(formatWorkflowError(await res.json().catch(() => null),
          `Run status failed (${res.status})`));
        return;
      }
      const snapshot = await res.json();
      if (watchRef.current !== generation) return;
      setRun(snapshot);
      if (TERMINAL.includes(snapshot.status)) return;
      // Parked for explicit reconciliation; the resolve command
      // restarts watching. Waiting gates keep polling.
      if (snapshot.status === "needs_reconciliation") return;
      await new Promise((resolve) => setTimeout(resolve, 500));
    }
  }, [rest]);

  const startRun = useCallback(async () => {
    if (!selected || !published) {
      setError("Select a template with a published revision first");
      return;
    }
    const coerced = coerceParams(paramSpecs, paramValues);
    if (!coerced.ok) {
      setError(coerced.error);
      return;
    }
    setBusy(true);
    setError("");
    setNotice("");
    try {
      const res = await rest("/workflow-runs", {
        method: "POST",
        headers: { "idempotency-key": crypto.randomUUID() },
        body: JSON.stringify({
          conversation_id: conversationId,
          template_id: selected.id,
          params: coerced.params,
          ...(workspaceId ? { workspace_id: workspaceId } : {}),
        }),
      });
      const body = await res.json().catch(() => null);
      if (!res.ok) {
        setError(formatWorkflowError(body, `Workflow launch failed (${res.status})`));
        return;
      }
      setNotice(`Workflow run ${body.workflow_run_id} ${body.status} `
        + `(revision ${body.template_revision}, hash ${String(body.template_hash).slice(0, 12)}…)`);
      await watchRun(body.workflow_run_id);
    } catch (e: any) {
      setError(`Workflow launch failed: ${e?.message ?? e}`);
    } finally {
      setBusy(false);
    }
  }, [selected, published, paramSpecs, paramValues, rest, conversationId, workspaceId, watchRun]);

  const cancelRun = useCallback(async () => {
    if (!run?.workflow_run_id) return;
    const res = await rest(`/workflow-runs/${run.workflow_run_id}/cancel`, {
      method: "POST",
      body: "{}",
    });
    if (!res.ok) {
      setError(formatWorkflowError(await res.json().catch(() => null),
        `Cancel failed (${res.status})`));
      return;
    }
    void watchRun(run.workflow_run_id);
  }, [rest, run, watchRun]);

  const importAndPublish = useCallback(async () => {
    const parsed = parseTemplateImport(importText);
    if (!parsed.ok) {
      setError(parsed.error);
      return;
    }
    const exportSchema = typeof parsed.value.schema === "string"
      ? parsed.value.schema : "";
    if (!importName.trim() && !exportSchema.startsWith("raxor.workflow-")) {
      setError("Template name is required");
      return;
    }
    setBusy(true);
    setError("");
    setNotice("");
    try {
      const res = exportSchema === "raxor.workflow-run-export/v1"
        ? await rest("/workflow-runs/import", {
            method: "POST",
            body: JSON.stringify({
              export: parsed.value,
              conversation_id: conversationId,
            }),
          })
        : exportSchema === "raxor.workflow-template-export/v1"
          ? await rest("/workflow-templates/import", {
              method: "POST",
              body: JSON.stringify({ export: parsed.value }),
            })
          : await rest("/workflow-templates", {
              method: "POST",
              body: JSON.stringify({
                name: importName.trim(),
                definition: parsed.value,
                publish: true,
              }),
            });
      const body = await res.json().catch(() => null);
      if (!res.ok) {
        setError(formatWorkflowError(body, `Publish failed (${res.status})`));
        return;
      }
      if (exportSchema === "raxor.workflow-run-export/v1") {
        setNotice(`Imported run ${body.workflow_run_id} (${body.status}, `
          + `${body.import_outcome ?? "imported"}) as read-only history`);
        setRun(body);
      } else {
        setNotice(`Published ${body.name} revision ${body.revision?.revision} `
          + `(hash ${String(body.revision?.content_hash ?? "").slice(0, 12)}…)`);
        setSelectedId(body.id);
      }
      await refreshTemplates();
      setTab("run");
    } catch (e: any) {
      setError(`Publish failed: ${e?.message ?? e}`);
    } finally {
      setBusy(false);
    }
  }, [importText, importName, rest, refreshTemplates, conversationId]);

  return (
    <div className="rx-dialog-content" aria-label="Run workflow">
      <div className="rx-seg" role="group" aria-label="Workflow mode">
        <button type="button" aria-pressed={tab === "run"}
          onClick={() => setTab("run")}>Run workflow</button>
        <button type="button" aria-pressed={tab === "create"}
          onClick={() => setTab("create")}>Create workflow</button>
        <button type="button" aria-pressed={tab === "convert"}
          onClick={() => setTab("convert")}>From conversation</button>
      </div>
      {tab === "convert" ? (
        <WorkflowConvertPanel rest={rest} conversationId={conversationId}
          workspaceId={workspaceId} quick={quickConvert}
          onPublished={() => void refreshTemplates()} />
      ) : tab === "create" ? (
        <>
          <label className="field">
            <span>Template name</span>
            <input value={importName} aria-label="Template name"
              onChange={(e) => setImportName(e.target.value)}
              placeholder="My workflow" />
          </label>
          <label className="field">
            <span>Template JSON or workflow export (validated + published as an immutable revision; run exports import as read-only history)</span>
            <textarea value={importText} aria-label="Template JSON" rows={16}
              onChange={(e) => setImportText(e.target.value)}
              style={{ fontFamily: "monospace", fontSize: 12 }} />
          </label>
          <button type="button" className="btn btn-primary" disabled={busy}
            onClick={() => void importAndPublish()}>
            Import and publish
          </button>
        </>
      ) : (
        <>
          <label className="field">
            <span>Published template</span>
            <select value={selected?.id ?? ""} aria-label="Workflow template"
              onChange={(e) => {
                setSelectedId(e.target.value);
                setParamValues({});
              }}>
              {templates.map((t) => (
                <option key={t.id} value={t.id}>
                  {t.name}
                  {t.latest_published_revision
                    ? ` · rev ${t.latest_published_revision.revision}`
                    : " · no published revision"}
                </option>
              ))}
            </select>
          </label>
          {!templates.length ? (
            <p className="hint">No workflow templates yet — create one from JSON.</p>
          ) : null}
          {paramSpecs.map((spec) => (
            <label className="field" key={spec.name}>
              <span>
                {spec.name} ({spec.type}{spec.required ? ", required" : ""})
                {spec.description ? ` — ${spec.description}` : ""}
              </span>
              <input
                value={paramValues[spec.name] ?? ""}
                aria-label={`Parameter ${spec.name}`}
                placeholder={spec.type === "secret_ref"
                  ? "secret reference (never plaintext)"
                  : spec.default !== undefined
                    ? `default: ${JSON.stringify(spec.default)}`
                    : ""}
                onChange={(e) => setParamValues((prev) => ({
                  ...prev,
                  [spec.name]: e.target.value,
                }))}
              />
            </label>
          ))}
          <div style={{ display: "flex", gap: 8 }}>
            <button type="button" className="btn btn-primary"
              disabled={busy || !published}
              onClick={() => void startRun()}>
              Start run
            </button>
            {run && !TERMINAL.includes(run.status) ? (
              <button type="button" className="btn btn-ghost"
                onClick={() => void cancelRun()}>
                Cancel run
              </button>
            ) : null}
          </div>
          {definition ? (
            <ExecutableWorkflowView
              definition={run?.definition ?? definition}
              tokens={run?.tokens}
              executions={run?.transition_executions}
              status={run?.status}
            />
          ) : null}
          {run ? (
            <AgentTaskPanel
              rest={rest}
              run={run}
              onChanged={() => void watchRun(run.workflow_run_id)}
            />
          ) : null}
          {run ? (
            <WorkflowTelemetryPanel rest={rest} run={run}
              onChanged={() => void watchRun(run.workflow_run_id)} />
          ) : null}
          {run ? (
            <p className="hint" role="status" data-slot="workflow-run-status">
              Run {run.workflow_run_id} · {run.status} · revision{" "}
              {run.template_revision} · hash {String(run.template_hash).slice(0, 12)}…
              {cancelState(run) !== "none"
                ? ` · cancellation ${cancelState(run)}`
                : ""}
              {run.failure ? ` · failure ${JSON.stringify(run.failure)}` : ""}
            </p>
          ) : null}
          {run && workflowRunResultText(run) ? (
            <pre className="rx-workflow-result" role="status"
              data-slot="workflow-run-result">
              {workflowRunResultText(run)}
            </pre>
          ) : null}
          {events.length ? (
            <p className="hint" data-slot="workflow-run-events">
              Events: {events.join(" → ")}
            </p>
          ) : null}
        </>
      )}
      {notice ? <p className="hint" role="status">{notice}</p> : null}
      {error ? <p className="rx-error" role="alert">{error}</p> : null}
    </div>
  );
}
