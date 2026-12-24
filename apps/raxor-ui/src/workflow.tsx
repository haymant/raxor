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
}
interface NetArc {
  from: string; to: string;
  expression?: string; label?: string; is_error?: boolean;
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
  for (const n of nodes) {
    const l = layer.get(n.id) ?? 0;
    const slot = perLayer.get(l) ?? 0;
    perLayer.set(l, slot + 1);
    pos.set(n.id, { x: l * 190, y: slot * 110 });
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
  if (t.description) rows.push(["description", t.description]);
  if (t.guard) rows.push(["guard", t.guard]);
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
            label: t.name, cls: t.class, action: t.action ?? "auto",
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
      className: e.arc?.is_error ? "rx-wf-edge-error" : "rx-wf-edge",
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
  const [snap, setSnap] = useState<any>(null);
  const [expanded, setExpanded] = useState(false);
  useEffect(() => {
    if (!open) return;
    let live = true;
    const load = async () => {
      const r = await rest(
        `/runs?conversation_id=${encodeURIComponent(conversationId)}`);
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
          </div>
          {net ? (
            <>
              <WorkflowDiagram net={net} tokens={tokens} mode={mode} enabled={enabled} />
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
                    <WorkflowDiagram net={net} tokens={tokens} mode={mode}
                      enabled={enabled} tall />
                  </div>
                </div>
              ) : null}
            </>
          ) : (
            <p className="hint">No workflow yet — send a message; each run
              projects onto the canonical Petri net.</p>
          )}
        </>
      ) : (
        <p className="hint">Petri-net / DAG view of the latest run, with
          live token marking.</p>
      )}
    </section>
  );
}
