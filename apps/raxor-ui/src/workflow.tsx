import React, { useEffect, useMemo, useState } from "react";
import { Workflow as WorkflowIcon } from "lucide-react";
import {
  Background, Controls, Handle, MarkerType, MiniMap, Position, ReactFlow,
  type Edge, type Node, type NodeProps,
} from "@xyflow/react";
import "@xyflow/react/dist/style.css";
import type { RestFn } from "./elements";

/**
 * DAG / Petri-net workflow diagram on xyflow (@xyflow/react, app-only).
 * Places = circles with token dots/count; transitions = rectangles
 * (semantic solid, deterministic dashed, status-colored, enabled
 * highlighted); arcs = edges with arrowheads + expression labels
 * (error arcs red dashed). Hover = tooltip card (token values/
 * timestamps, transition guard/action/retry/timeout/HITL/agent);
 * click = detail panel. Data: GET /workflows/{id}/snapshot
 * (graph_json = raxor-workflow WorkflowNet, tokens = marking,
 * enabled_transitions + marking computed server-side).
 * See docs/WORKFLOW-PETRI-MAP.md for the goflow feature mapping.
 */

interface NetPlace {
  id: string; name: string;
  color_set?: string; is_start?: boolean; is_end?: boolean;
}
interface NetTransition {
  id: string; name: string; class: string;
  inputs: string[]; outputs: string[];
  join?: string; failure?: string; max_attempts?: number;
  action?: string; guard?: string; description?: string;
  delay_ms?: number; timeout_ms?: number;
  retry?: { max_attempts?: number; backoff_ms?: number; retry_on_error?: boolean };
  error_place?: string; assignee?: string; sub_workflow?: string;
  input_mapping?: Record<string, string>;
  output_mapping?: Record<string, string>;
  /** Tool-level projection (docs/WORKFLOW-PETRI-MAP.md §CPN refinement). */
  tool_class?: ToolClass;
  guard_detail?: [string, string][];
}
interface NetArc {
  from: string; to: string;
  expression?: string; label?: string; is_error?: boolean;
  /** read = test arc (context inspected, version advances by enrichment);
   *  guard = HITL predicate arc. */
  arc_kind?: "read" | "guard" | "consume" | "produce";
}
interface Net {
  id: string; revision: number;
  places: NetPlace[]; transitions: NetTransition[];
  arcs?: NetArc[]; color_sets?: string[];
}
export interface WfToken {
  placeKey: string; state: string; id?: string;
  payload?: any; created_at?: string; updated_at?: string;
}

const items = (d: any): any[] => (Array.isArray(d) ? d : (d?.items ?? []));

/**
 * Tool-call classification taxonomy for the tool-level projection
 * (observability only; see docs/WORKFLOW-PETRI-MAP.md):
 * - enrich-context: reads/searches/fetches; read arc from the context
 *   place, produces a new context-token version (append-only provenance)
 * - transform-token: edit/generate/compute; consume/produce
 * - side-effect: shell/write/network; guard + error arc
 * - observe: status/list; read arc only, no version bump
 * ACP kind first, title heuristics as fallback (agents vary).
 */
export type ToolClass =
  | "enrich-context" | "transform-token" | "side-effect" | "observe";

export function classifyToolCall(kind: string, title: string): ToolClass {
  const k = (kind || "").toLowerCase();
  const t = (title || "").toLowerCase();
  if (["execute", "delete", "move"].includes(k)) return "side-effect";
  if (k === "edit") return "transform-token";
  if (["read", "search", "fetch"].includes(k)) {
    return /\b(status|list|show|check|inspect|view)\b/.test(t)
      && !/\b(read|search|find|fetch|grep|scan)\b/.test(t)
      ? "observe" : "enrich-context";
  }
  if (/\b(run|shell|exec|command|install|deploy|send|post|delete|remove|mkdir|chmod|kill)\b/.test(t)) {
    return "side-effect";
  }
  if (/\b(edit|write|create|generate|refactor|format|compute|calculate|transform|convert|patch)\b/.test(t)) {
    return "transform-token";
  }
  if (/\b(status|list|show|check|inspect|view|ping|health)\b/.test(t)) return "observe";
  if (/\b(read|search|find|fetch|grep|scan|load|open|get|query|lookup)\b/.test(t)) {
    return "enrich-context";
  }
  return "transform-token";
}

const CLASS_ARC: Record<ToolClass, { label: string; kind: NetArc["arc_kind"] }> = {
  "enrich-context": { label: "read+enrich", kind: "read" },
  "transform-token": { label: "transform", kind: "consume" },
  "side-effect": { label: "effect", kind: "consume" },
  "observe": { label: "observe", kind: "read" },
};

/**
 * Tool-level projection net derived from persisted message parts +
 * approval rows. Conversation context is one colored token whose color
 * is versioned (ctx v0 -> v1 -> ...); each tool call is a transition;
 * an approval is a HITL guard transition whose guard annotation is the
 * predicate a human evaluated (capability + target + policy + decision).
 * Projection only — nothing here executes.
 */
export function buildToolNet(parts: any[], approvals: any[]):
  { net: Net; tokens: WfToken[] } | null {
  const tools = parts.filter((p) => p?.type === "tool-call"
    && !String(p.toolName ?? "").startsWith("acp.")).slice(-24);
  if (!tools.length) return null;
  const byTool = new Map<string, any>();
  for (const a of approvals) {
    if (a?.tool_call_id) byTool.set(String(a.tool_call_id), a);
  }
  const places: NetPlace[] = [];
  const transitions: NetTransition[] = [];
  const arcs: NetArc[] = [];
  let version = 0;
  let cur = "ctx0";
  places.push({ id: cur, name: "context v0", color_set: "context", is_start: true });
  tools.forEach((p, i) => {
    const args = p.args ?? {};
    const title = String(args.title ?? p.toolName ?? "Tool call");
    const kind = String(args.kind ?? "other");
    const cls = classifyToolCall(kind, title);
    const status = String(args.status ?? (p.isError ? "failed" : "completed"));
    const approval = byTool.get(String(p.toolCallId ?? ""));
    let input = cur;
    if (approval) {
      const gid = `guard${i}`;
      const approved = `approved${i}`;
      const target = (() => {
        try {
          const tj = typeof approval.target_json === "string"
            ? JSON.parse(approval.target_json) : approval.target_json;
          return tj?.path ?? tj?.toolCall?.title ?? "";
        } catch { return ""; }
      })();
      places.push({ id: approved, name: "guard ✓", color_set: "context" });
      transitions.push({
        id: gid, name: `approve: ${approval.capability ?? "tool"}`,
        class: "semantic", action: "hitl", inputs: [cur], outputs: [approved],
        assignee: approval.decided_by ?? "human",
        guard: `human evaluates: ${approval.capability ?? "?"}`
          + (target ? ` on ${target}` : ""),
        guard_detail: [
          ["predicate", `${approval.capability ?? "?"}${target ? ` on ${target}` : ""}`],
          ["policy", `revision ${approval.policy_revision ?? 1}`],
          ["decision", String(approval.status ?? "pending")
            + (approval.scope ? ` (${approval.scope})` : "")],
          ["decided_by", String(approval.decided_by ?? "—")],
          ["decided_at", String(approval.decided_at ?? "—")],
        ],
        description: "HITL approval as guard script: the transition is "
          + "enabled only when a human makes the predicate true; the "
          + "decision is recorded in the token color.",
      });
      arcs.push({ from: cur, to: gid, label: "guard?", arc_kind: "guard" });
      arcs.push({ from: gid, to: approved, label: "decision", arc_kind: "produce" });
      input = approved;
    }
    const bump = cls !== "observe";
    if (bump) version += 1;
    const next = `ctx${i + 1}`;
    places.push({
      id: next, name: `context v${version}`, color_set: "context",
      is_end: i === tools.length - 1,
    });
    const tid = `tool${i}`;
    transitions.push({
      id: tid, name: title.slice(0, 42), class: "semantic", action: "tool",
      tool_class: cls, inputs: [input], outputs: [next],
      description: `${cls} · ACP kind=${kind} · status=${status}`,
      guard: cls === "side-effect"
        ? "side effect: capability policy / HITL guard applies" : undefined,
      error_place: status === "failed" ? "tool_failed" : undefined,
    });
    arcs.push({
      from: input, to: tid, arc_kind: CLASS_ARC[cls].kind,
      label: `${CLASS_ARC[cls].label} v${bump ? version - 1 : version}→v${version}`,
    });
    arcs.push({ from: tid, to: next, label: "OUT context", arc_kind: "produce" });
    if (status === "failed") {
      arcs.push({ from: tid, to: "tool_failed", label: "error", is_error: true });
    }
    cur = next;
  });
  if (transitions.some((t) => t.error_place)) {
    places.push({ id: "tool_failed", name: "tool_failed", color_set: "context", is_end: true });
  }
  const lastFailed = tools.some((p) => p.isError || p.args?.status === "failed");
  return {
    net: {
      id: "tool-projection", revision: 1, places, transitions, arcs,
      color_sets: ["context"],
    },
    tokens: [{
      placeKey: cur, state: lastFailed ? "failed" : "done",
      id: "context", payload: { version, tools: tools.length },
    }],
  };
}

/** Layered layout: x = longest path from a source, y = slot in layer. */
export function layoutLayers(
  nodes: { id: string }[], edges: { from: string; to: string }[],
): Map<string, { x: number; y: number }> {
  const layer = new Map<string, number>(nodes.map((n) => [n.id, 0]));
  for (let iter = 0; iter < nodes.length + 1; iter++) {
    let changed = false;
    for (const e of edges) {
      const want = (layer.get(e.from) ?? 0) + 1;
      if (want > (layer.get(e.to) ?? 0) && want <= nodes.length) {
        layer.set(e.to, want);
        changed = true;
      }
    }
    if (!changed) break;
  }
  const perLayer = new Map<number, number>();
  const pos = new Map<string, { x: number; y: number }>();
  // Snake-wrap deep chains (tool-level nets) into rows of 8 layers so
  // fitView stays readable instead of one long horizontal strip.
  const COLS = 8;
  for (const n of nodes) {
    const l = layer.get(n.id) ?? 0;
    const slot = perLayer.get(l) ?? 0;
    perLayer.set(l, slot + 1);
    const row = Math.floor(l / COLS);
    const col = row % 2 === 0 ? l % COLS : COLS - 1 - (l % COLS);
    pos.set(n.id, { x: col * 190, y: slot * 110 + row * 190 });
  }
  return pos;
}

type PlaceData = {
  label: string; state: string; tokens: WfToken[];
  colorSet?: string; isStart?: boolean; isEnd?: boolean;
};
type TransitionData = {
  label: string; state: string; cls: string; action: string;
  enabled: boolean; transition: NetTransition;
};

function PlaceNode({ data, selected }: NodeProps<Node<PlaceData>>) {
  const count = data.tokens.length;
  return (
    <div className={`rx-wf-place rx-wf-${data.state}${selected ? " rx-wf-selected" : ""}`}
      data-node={`p:${data.label}`} data-state={data.state}
      role="img" aria-label={`Place ${data.label}, ${data.state}, ${count} token${count === 1 ? "" : "s"}`}>
      <Handle type="target" position={Position.Left} className="rx-wf-handle" />
      {count > 0 ? (
        <span className="rx-wf-tokens" aria-hidden>
          {data.tokens.slice(0, 3).map((t, i) => (
            <i key={i} className={`rx-wf-token rx-wf-token-${t.state}`} />
          ))}
          {count > 1 ? <b>{count}</b> : null}
        </span>
      ) : null}
      <span className="rx-wf-place-label">{data.label}</span>
      {data.isEnd ? <span className="rx-wf-end" aria-hidden>■</span> : null}
      <Handle type="source" position={Position.Right} className="rx-wf-handle" />
    </div>
  );
}

function TransitionNode({ data, selected }: NodeProps<Node<TransitionData>>) {
  return (
    <div className={`rx-wf-transition rx-wf-class-${data.cls} rx-wf-${data.state}`
      + `${data.enabled ? " rx-wf-enabled" : ""}${selected ? " rx-wf-selected" : ""}`}
      data-node={`t:${data.label}`} data-state={data.state}
      role="img" aria-label={`Transition ${data.label}, ${data.action}, ${data.state}${data.enabled ? ", enabled" : ""}`}>
      <Handle type="target" position={Position.Left} className="rx-wf-handle" />
      <span className="rx-wf-transition-label">{data.label}</span>
      <span className="rx-wf-transition-action">{data.action}</span>
      <Handle type="source" position={Position.Right} className="rx-wf-handle" />
    </div>
  );
}

const nodeTypes = { place: PlaceNode, transition: TransitionNode };

const fmtMs = (ms?: number) =>
  ms == null ? null : ms >= 1000 ? `${(ms / 1000).toFixed(ms % 1000 ? 1 : 0)}s` : `${ms}ms`;

function transitionRows(t: NetTransition): [string, string][] {
  const rows: [string, string][] = [
    ["action", t.action ?? "auto"],
    ["class", t.class],
    ["inputs → outputs",
      `${t.inputs.join(", ") || "∅"} → ${t.outputs.join(", ") || "∅"}`],
    ["join / failure", `${t.join ?? "all"} / ${t.failure ?? "wait_for_all"}`],
  ];
  if (t.tool_class) rows.push(["tool class", t.tool_class]);
  if (t.description) rows.push(["description", t.description]);
  if (t.guard) rows.push(["guard", t.guard]);
  for (const [k, v] of t.guard_detail ?? []) rows.push([`guard.${k}`, v]);
  if (t.assignee) rows.push(["assignee (HITL)", t.assignee]);
  if (t.sub_workflow) rows.push(["sub-workflow", t.sub_workflow]);
  const retry = t.retry?.max_attempts ?? t.max_attempts;
  if (retry) {
    rows.push(["retry",
      `${retry} attempts${t.retry?.backoff_ms ? `, backoff ${fmtMs(t.retry.backoff_ms)}` : ""}`
      + `${t.retry?.retry_on_error ? ", on error" : ""}`]);
  }
  if (t.timeout_ms) rows.push(["timeout", fmtMs(t.timeout_ms)!]);
  if (t.delay_ms) rows.push(["delay", fmtMs(t.delay_ms)!]);
  if (t.error_place) rows.push(["error →", t.error_place]);
  const io = [
    ...Object.entries(t.input_mapping ?? {}).map(([k, v]) => `in ${k}=${v}`),
    ...Object.entries(t.output_mapping ?? {}).map(([k, v]) => `out ${k}=${v}`),
  ];
  if (io.length) rows.push(["io mapping", io.join("; ")]);
  return rows;
}

export function WorkflowDiagram({ net, tokens, mode, enabled = [], tall = false }: {
  net: Net;
  tokens: WfToken[];
  mode: "petri" | "dag";
  enabled?: string[];
  tall?: boolean;
}) {
  const [hover, setHover] = useState<string>("");
  const [selected, setSelected] = useState<string>("");
  const dark = typeof document !== "undefined"
    && document.documentElement.dataset.theme === "dark";

  const { nodes, edges } = useMemo(() => {
    const tokenPlaces = new Set(tokens.map((t) => t.placeKey));
    const tState = (t: NetTransition) =>
      t.outputs.some((o) => tokenPlaces.has(o)) ? "done"
        : t.inputs.some((i) => tokenPlaces.has(i)) ? "active" : "pending";
    const arcs: NetArc[] = net.arcs?.length ? net.arcs : net.transitions.flatMap((t) => [
      ...t.inputs.map((i) => ({ from: i, to: t.id })),
      ...t.outputs.map((o) => ({ from: t.id, to: o })),
      ...(t.error_place
        ? [{ from: t.id, to: t.error_place, label: "error", is_error: true }] : []),
    ]);
    const placeIds = new Set(net.places.map((p) => p.id));
    const nodeId = (id: string) => (placeIds.has(id) ? `p:${id}` : `t:${id}`);

    let rawNodes: Node[];
    let rawEdges: { from: string; to: string; arc?: NetArc }[];
    if (mode === "petri") {
      rawNodes = [
        ...net.places.map((p): Node => {
          const here = tokens.filter((t) => t.placeKey === p.id);
          return {
            id: `p:${p.id}`, type: "place", position: { x: 0, y: 0 },
            data: {
              label: p.name, tokens: here, colorSet: p.color_set,
              isStart: p.is_start, isEnd: p.is_end,
              state: here.length ? `token-${here[0].state}` : "empty",
            } satisfies PlaceData,
          };
        }),
        ...net.transitions.map((t): Node => ({
          id: `t:${t.id}`, type: "transition", position: { x: 0, y: 0 },
          data: {
            label: t.name, cls: t.class,
            action: t.tool_class ?? t.action ?? "auto",
            state: tState(t), enabled: enabled.includes(t.id), transition: t,
          } satisfies TransitionData,
        })),
      ];
      rawEdges = arcs.map((a) => ({ from: nodeId(a.from), to: nodeId(a.to), arc: a }));
    } else {
      rawNodes = net.transitions.map((t): Node => ({
        id: `t:${t.id}`, type: "transition", position: { x: 0, y: 0 },
        data: {
          label: t.name, cls: t.class, action: t.action ?? "auto",
          state: tState(t), enabled: enabled.includes(t.id), transition: t,
        } satisfies TransitionData,
      }));
      rawEdges = [];
      for (const a of net.transitions) {
        for (const b of net.transitions) {
          if (a.id !== b.id && a.outputs.some((o) => b.inputs.includes(o))) {
            rawEdges.push({ from: `t:${a.id}`, to: `t:${b.id}` });
          }
        }
      }
    }
    const pos = layoutLayers(rawNodes, rawEdges);
    const ns = rawNodes.map((n) => ({ ...n, position: pos.get(n.id) ?? { x: 0, y: 0 } }));
    const es: Edge[] = rawEdges.map((e, i) => ({
      id: `e${i}-${e.from}-${e.to}`,
      source: e.from, target: e.to,
      label: e.arc?.label ?? e.arc?.expression,
      animated: e.arc?.is_error ? false : undefined,
      className: e.arc?.is_error ? "rx-wf-edge-error"
        : e.arc?.arc_kind === "read" ? "rx-wf-edge-read"
        : e.arc?.arc_kind === "guard" ? "rx-wf-edge-guard" : "rx-wf-edge",
      markerEnd: { type: MarkerType.ArrowClosed, width: 16, height: 16 },
    }));
    return { nodes: ns, edges: es };
  }, [net, tokens, mode, enabled]);

  const card = (id: string, pinned: boolean) => {
    if (!id) return null;
    if (id.startsWith("p:")) {
      const key = id.slice(2);
      const place = net.places.find((p) => p.id === key);
      const here = tokens.filter((t) => t.placeKey === key);
      return (
        <div className="rx-wf-card" data-slot="workflow-tooltip" role="status">
          <strong>Place {key}</strong>
          {place?.color_set ? <div>color set: {place.color_set}</div> : null}
          {place?.is_start ? <div>start place</div> : null}
          {place?.is_end ? <div>end place</div> : null}
          {here.length ? here.map((t, i) => (
            <div key={i} className="rx-wf-card-token">
              token {t.id ?? ""} · {t.state}
              {t.created_at ? <div>created {t.created_at}</div> : null}
              {t.updated_at ? <div>updated {t.updated_at}</div> : null}
              {t.payload && t.payload !== "{}"
                ? <code>{typeof t.payload === "string" ? t.payload : JSON.stringify(t.payload)}</code>
                : null}
            </div>
          )) : <div>no token</div>}
          {pinned ? null : <div className="muted">click for detail</div>}
        </div>
      );
    }
    const t = net.transitions.find((x) => `t:${x.id}` === id);
    if (!t) return null;
    return (
      <div className="rx-wf-card" data-slot="workflow-tooltip" role="status">
        <strong>Transition {t.name}</strong>
        {enabled.includes(t.id) ? <span className="rx-wf-enabled-badge">enabled</span> : null}
        <dl>
          {transitionRows(t).map(([k, v]) => (
            <div key={k}><dt>{k}</dt><dd>{v}</dd></div>
          ))}
        </dl>
        {pinned ? null : <div className="muted">click for detail</div>}
      </div>
    );
  };

  return (
    <div className="rx-workflow" data-slot="workflow-diagram">
      <div className="rx-workflow-bar">
        <span className="muted">
          {mode === "petri" ? "Petri net" : "DAG"} · rev {net.revision}
          {net.color_sets?.length ? ` · color sets: ${net.color_sets.join(", ")}` : ""}
          {enabled.length ? ` · enabled: ${enabled.join(", ")}` : ""}
        </span>
      </div>
      <div className={`rx-workflow-flow${tall ? " rx-workflow-tall" : ""}${dark ? " dark" : ""}`}
        aria-label={`${mode} workflow diagram with ${nodes.length} nodes`}>
        <ReactFlow
          nodes={nodes} edges={edges} nodeTypes={nodeTypes}
          fitView fitViewOptions={{ padding: 0.15 }}
          minZoom={0.2} maxZoom={2.5}
          nodesDraggable={false} nodesConnectable={false}
          elementsSelectable
          onNodeMouseEnter={(_, n) => setHover(n.id)}
          onNodeMouseLeave={() => setHover("")}
          onNodeClick={(_, n) => setSelected(n.id)}
          onPaneClick={() => setSelected("")}
          proOptions={{ hideAttribution: true }}
        >
          <Background gap={18} size={1} />
          <Controls showInteractive={false} />
          {tall ? <MiniMap pannable zoomable /> : null}
        </ReactFlow>
        {hover && hover !== selected ? (
          <div className="rx-wf-tooltip">{card(hover, false)}</div>
        ) : null}
      </div>
      <div className="rx-workflow-legend muted">
        <span><i className="rx-wf-dot rx-wf-dot-active" /> token / active</span>
        <span><i className="rx-wf-dot rx-wf-dot-done" /> done</span>
        <span><i className="rx-wf-dot rx-wf-dot-pending" /> pending</span>
        <span>○ place · ▭ transition · hover for card · click for detail</span>
      </div>
      {selected ? (
        <div className="rx-workflow-detail">{card(selected, true)}</div>
      ) : null}
    </div>
  );
}

/** Sidebar panel: latest run's workflow, Petri/DAG toggle, live poll. */
export function WorkflowPanel({ rest, conversationId }: {
  rest: RestFn; conversationId: string;
}) {
  const [open, setOpen] = useState(false);
  const [mode, setMode] = useState<"petri" | "dag">("petri");
  const [granularity, setGranularity] = useState<"run" | "tool">("run");
  const [snap, setSnap] = useState<any>(null);
  const [toolData, setToolData] = useState<{ parts: any[]; approvals: any[] }>(
    { parts: [], approvals: [] });
  const [expanded, setExpanded] = useState(false);
  useEffect(() => {
    if (!open) return;
    let live = true;
    const load = async () => {
      const cid = encodeURIComponent(conversationId);
      const [mr, ar] = await Promise.all([
        rest(`/messages?conversation_id=${cid}`),
        rest(`/approvals?conversation_id=${cid}`),
      ]);
      if (live && mr.ok) {
        const rows = items(await mr.json())
          .sort((a: any, b: any) => (a.sequence ?? 0) - (b.sequence ?? 0));
        const parts = rows.flatMap((r: any) => {
          const raw = r.parts_json ?? r.parts;
          const arr = typeof raw === "string"
            ? (() => { try { return JSON.parse(raw); } catch { return []; } })()
            : raw;
          return Array.isArray(arr) ? arr : [];
        });
        setToolData({
          parts,
          approvals: ar.ok ? items(await ar.json()) : [],
        });
      }
      const r = await rest(`/runs?conversation_id=${cid}`);
      if (!r.ok) return;
      const runs = items(await r.json());
      const wfId = runs.find((x: any) => x.workflow_id)?.workflow_id;
      if (!wfId) { if (live) setSnap(null); return; }
      const s = await rest(`/workflows/${wfId}/snapshot`);
      if (s.ok && live) setSnap(await s.json());
    };
    void load();
    const t = setInterval(load, 4000);
    return () => { live = false; clearInterval(t); };
  }, [open, rest, conversationId]);

  const net: Net | null = useMemo(() => {
    try {
      const g = snap?.revision?.graph_json;
      return g ? (typeof g === "string" ? JSON.parse(g) : g) : null;
    } catch { return null; }
  }, [snap]);
  const tokens: WfToken[] = useMemo(() => {
    const placeKey = new Map<string, string>(
      (snap?.places ?? []).map((p: any) => [p.id, p.place_key]));
    return (snap?.tokens ?? []).map((t: any) => ({
      placeKey: placeKey.get(t.place_id) ?? t.place_id,
      state: t.state ?? "active",
      id: t.token_key,
      payload: t.provenance_json,
      created_at: t.created_at,
      updated_at: t.updated_at,
    }));
  }, [snap]);
  const enabled: string[] = snap?.enabled_transitions ?? [];
  const toolNet = useMemo(
    () => buildToolNet(toolData.parts, toolData.approvals), [toolData]);
  const shownNet = granularity === "tool" ? toolNet?.net ?? null : net;
  const shownTokens = granularity === "tool" ? toolNet?.tokens ?? [] : tokens;
  const shownEnabled = granularity === "tool" ? [] : enabled;

  return (
    <section className="card" aria-label="Workflow">
      <div className="rx-panel-head">
        <h2><WorkflowIcon size={14} aria-hidden /> Workflow</h2>
        <button type="button" className="ghost-btn" aria-expanded={open}
          onClick={() => setOpen(!open)}>
          {open ? "Hide diagram" : "Show diagram"}
        </button>
      </div>
      {open ? (
        <>
          <div className="rx-chip-row" role="group" aria-label="Diagram mode">
            {(["petri", "dag"] as const).map((m) => (
              <button key={m} type="button"
                className={`rx-chip${mode === m ? " rx-chip-active" : ""}`}
                aria-pressed={mode === m} onClick={() => setMode(m)}>
                {m === "petri" ? "Petri net" : "DAG"}
              </button>
            ))}
            {(["run", "tool"] as const).map((g) => (
              <button key={g} type="button"
                className={`rx-chip${granularity === g ? " rx-chip-active" : ""}`}
                aria-pressed={granularity === g}
                onClick={() => setGranularity(g)}>
                {g === "run" ? "Run level" : "Tool level"}
              </button>
            ))}
          </div>
          {shownNet ? (
            <>
              <WorkflowDiagram net={shownNet} tokens={shownTokens} mode={mode} enabled={shownEnabled} />
              <button type="button" className="ghost-btn"
                onClick={() => setExpanded(true)}>Expand diagram</button>
              {expanded ? (
                <div className="rx-dialog-backdrop" onClick={() => setExpanded(false)}>
                  <div className="rx-workflow-dialog" role="dialog"
                    aria-label="Workflow diagram expanded"
                    onClick={(e) => e.stopPropagation()}>
                    <div className="rx-panel-head">
                      <strong>Workflow — {mode === "petri" ? "Petri net" : "DAG"}</strong>
                      <button type="button" className="ghost-btn"
                        onClick={() => setExpanded(false)}>Close</button>
                    </div>
                    <WorkflowDiagram net={shownNet} tokens={shownTokens} mode={mode}
                      enabled={shownEnabled} tall />
                  </div>
                </div>
              ) : null}
            </>
          ) : (
            <p className="hint">{granularity === "tool"
              ? "No tool calls yet — the tool-level net projects persisted "
                + "tool parts onto a versioned context token."
              : "No workflow yet — send a message; each run "
                + "projects onto the canonical Petri net."}</p>
          )}
        </>
      ) : (
        <p className="hint">Petri-net / DAG view of the latest run, with
          live token marking.</p>
      )}
    </section>
  );
}
