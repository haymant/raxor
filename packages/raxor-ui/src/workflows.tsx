import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  Background, Controls, MarkerType, ReactFlow,
  type Edge, type Node,
} from "@xyflow/react";
import "@xyflow/react/dist/style.css";
import { type RestFn } from "./elements.js";

/**
 * Executable deterministic workflows (WORKFLOW-ADR Slice 1). This is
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
        : status === "failed" || status === "skipped" ? "#c0392b"
        : status === "claimed" ? "#b8860b"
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

const TERMINAL = ["completed", "failed", "cancelled"];

export function WorkflowLaunchPanel({ rest, conversationId, workspaceId, initialTab = "run" }: {
  rest: RestFn;
  conversationId: string;
  workspaceId?: string;
  initialTab?: "run" | "create";
}) {
  const [tab, setTab] = useState<"run" | "create">(initialTab);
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
    if (!importName.trim()) {
      setError("Template name is required");
      return;
    }
    setBusy(true);
    setError("");
    setNotice("");
    try {
      const res = await rest("/workflow-templates", {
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
      setNotice(`Published ${body.name} revision ${body.revision?.revision} `
        + `(hash ${String(body.revision?.content_hash ?? "").slice(0, 12)}…)`);
      await refreshTemplates();
      setSelectedId(body.id);
      setTab("run");
    } catch (e: any) {
      setError(`Publish failed: ${e?.message ?? e}`);
    } finally {
      setBusy(false);
    }
  }, [importText, importName, rest, refreshTemplates]);

  return (
    <div className="rx-dialog-content" aria-label="Run workflow">
      <div className="rx-seg" role="group" aria-label="Workflow mode">
        <button type="button" aria-pressed={tab === "run"}
          onClick={() => setTab("run")}>Run workflow</button>
        <button type="button" aria-pressed={tab === "create"}
          onClick={() => setTab("create")}>Create workflow</button>
      </div>
      {tab === "create" ? (
        <>
          <label className="field">
            <span>Template name</span>
            <input value={importName} aria-label="Template name"
              onChange={(e) => setImportName(e.target.value)}
              placeholder="My workflow" />
          </label>
          <label className="field">
            <span>Template JSON (validated + published as an immutable revision)</span>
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
            <p className="hint" role="status" data-slot="workflow-run-status">
              Run {run.workflow_run_id} · {run.status} · revision{" "}
              {run.template_revision} · hash {String(run.template_hash).slice(0, 12)}…
              {run.failure ? ` · failure ${JSON.stringify(run.failure)}` : ""}
            </p>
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
