import React, { useEffect, useMemo, useRef, useState } from "react";
import { Maximize2, Minus, Plus, Workflow as WorkflowIcon } from "lucide-react";
import type { RestFn } from "./elements";

/**
 * DAG / Petri-net workflow diagram (extension beyond the assistant-ui
 * catalog; precedent: Flow graph + Diagram elements — caller-owned
 * layout + zoom chrome). Data: GET /workflows/{id}/snapshot
 * (revision graph_json = raxor-workflow WorkflowNet, tokens = marking).
 * Petri mode: places (circles, token dots) + transitions (rects) +
 * arcs. DAG mode: transitions as nodes, edges via shared places.
 * Layout is layered longest-path; pan by drag, zoom buttons/fit,
 * click a node for detail. Polls while open so tokens move live.
 */

interface NetPlace { id: string; name: string }
interface NetTransition {
  id: string; name: string; class: string;
  inputs: string[]; outputs: string[];
  join?: string; failure?: string; max_attempts?: number;
}
interface Net { id: string; revision: number; places: NetPlace[]; transitions: NetTransition[] }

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
    pos.set(n.id, { x: 90 + l * 170, y: 60 + slot * 96 });
  }
  return pos;
}

export function WorkflowDiagram({ net, tokens, mode }: {
  net: Net;
  tokens: { placeKey: string; state: string }[];
  mode: "petri" | "dag";
}) {
  const [zoom, setZoom] = useState(1);
  const [pan, setPan] = useState({ x: 0, y: 0 });
  const [selected, setSelected] = useState<string>("");
  const drag = useRef<{ x: number; y: number } | null>(null);

  const tokenPlaces = new Set(tokens.map((t) => t.placeKey));
  const tokenState = (place: string) =>
    tokens.find((t) => t.placeKey === place)?.state;

  const { nodes, edges } = useMemo(() => {
    if (mode === "petri") {
      const ns = [
        ...net.places.map((p) => ({ id: `p:${p.id}`, label: p.name, kind: "place" })),
        ...net.transitions.map((t) => ({ id: `t:${t.id}`, label: t.name, kind: t.class })),
      ];
      const es = net.transitions.flatMap((t) => [
        ...t.inputs.map((i) => ({ from: `p:${i}`, to: `t:${t.id}` })),
        ...t.outputs.map((o) => ({ from: `t:${t.id}`, to: `p:${o}` })),
      ]);
      return { nodes: ns, edges: es };
    }
    const ns = net.transitions.map((t) => ({ id: `t:${t.id}`, label: t.name, kind: t.class }));
    const es: { from: string; to: string }[] = [];
    for (const a of net.transitions) {
      for (const b of net.transitions) {
        if (a.id !== b.id && a.outputs.some((o) => b.inputs.includes(o))) {
          es.push({ from: `t:${a.id}`, to: `t:${b.id}` });
        }
      }
    }
    return { nodes: ns, edges: es };
  }, [net, mode]);

  const pos = useMemo(() => layoutLayers(nodes, edges), [nodes, edges]);
  const width = Math.max(480, ...[...pos.values()].map((p) => p.x + 110));
  const height = Math.max(240, ...[...pos.values()].map((p) => p.y + 70));

  const nodeState = (id: string): string => {
    if (id.startsWith("p:")) {
      const st = tokenState(id.slice(2));
      return st ? `token-${st}` : "empty";
    }
    const t = net.transitions.find((x) => `t:${x.id}` === id);
    if (!t) return "";
    if (t.outputs.some((o) => tokenPlaces.has(o))) return "done";
    if (t.inputs.some((i) => tokenPlaces.has(i))) return "active";
    return "pending";
  };

  const detail = (() => {
    if (!selected) return null;
    if (selected.startsWith("p:")) {
      const key = selected.slice(2);
      const here = tokens.filter((t) => t.placeKey === key);
      return `Place ${key} — ${here.length
        ? here.map((t) => `token (${t.state})`).join(", ")
        : "no token"}`;
    }
    const t = net.transitions.find((x) => `t:${x.id}` === selected);
    return t
      ? `Transition ${t.name} (${t.class}) · ${t.inputs.join(", ") || "∅"} → `
        + `${t.outputs.join(", ") || "∅"} · join ${t.join ?? "all"}`
        + `${t.max_attempts ? ` · max ${t.max_attempts} attempts` : ""}`
      : null;
  })();

  return (
    <div className="rx-workflow" data-slot="workflow-diagram">
      <div className="rx-workflow-bar">
        <span className="muted">{mode === "petri" ? "Petri net" : "DAG"} · rev {net.revision}</span>
        <span className="rx-composer-spacer" />
        <button type="button" className="rx-icon-btn" aria-label="Zoom out"
          onClick={() => setZoom((z) => Math.max(0.3, z - 0.15))}>
          <Minus size={14} />
        </button>
        <span className="rx-workflow-zoom">{Math.round(zoom * 100)}%</span>
        <button type="button" className="rx-icon-btn" aria-label="Zoom in"
          onClick={() => setZoom((z) => Math.min(2.5, z + 0.15))}>
          <Plus size={14} />
        </button>
        <button type="button" className="rx-icon-btn" aria-label="Fit diagram"
          onClick={() => { setZoom(1); setPan({ x: 0, y: 0 }); }}>
          <Maximize2 size={14} />
        </button>
      </div>
      <svg className="rx-workflow-svg" role="img"
        aria-label={`${mode} workflow diagram with ${nodes.length} nodes`}
        viewBox={`0 0 ${width} ${height}`}
        onPointerDown={(e) => { drag.current = { x: e.clientX - pan.x, y: e.clientY - pan.y }; }}
        onPointerMove={(e) => {
          if (drag.current) {
            setPan({ x: e.clientX - drag.current.x, y: e.clientY - drag.current.y });
          }
        }}
        onPointerUp={() => { drag.current = null; }}
        onPointerLeave={() => { drag.current = null; }}>
        <defs>
          <marker id="rx-arrow" viewBox="0 0 10 10" refX="9" refY="5"
            markerWidth="7" markerHeight="7" orient="auto-start-reverse">
            <path d="M 0 0 L 10 5 L 0 10 z" className="rx-workflow-arrow" />
          </marker>
        </defs>
        <g transform={`translate(${pan.x} ${pan.y}) scale(${zoom})`}>
          {edges.map((e, i) => {
            const a = pos.get(e.from); const b = pos.get(e.to);
            if (!a || !b) return null;
            const mx = (a.x + b.x) / 2;
            return (
              <path key={i} className="rx-workflow-edge" markerEnd="url(#rx-arrow)"
                d={`M ${a.x} ${a.y} C ${mx} ${a.y}, ${mx} ${b.y}, ${b.x} ${b.y}`} />
            );
          })}
          {nodes.map((n) => {
            const p = pos.get(n.id)!;
            const state = nodeState(n.id);
            const isPlace = n.kind === "place";
            return (
              <g key={n.id} className={`rx-workflow-node rx-wf-${state}`}
                data-node={n.id} data-state={state}
                onClick={() => setSelected(n.id)} role="button"
                aria-label={`${isPlace ? "Place" : "Transition"} ${n.label}, ${state}`}>
                {isPlace ? (
                  <circle cx={p.x} cy={p.y} r={26} className="rx-workflow-place" />
                ) : (
                  <rect x={p.x - 52} y={p.y - 20} width={104} height={40} rx={8}
                    className={`rx-workflow-transition rx-wf-class-${n.kind}`} />
                )}
                {isPlace && tokenPlaces.has(n.id.slice(2)) ? (
                  <circle cx={p.x} cy={p.y - 12} r={6} className="rx-workflow-token" />
                ) : null}
                <text x={p.x} y={p.y + (isPlace ? 14 : 4)} textAnchor="middle"
                  className="rx-workflow-label">{n.label}</text>
              </g>
            );
          })}
        </g>
      </svg>
      <div className="rx-workflow-legend muted">
        <span><i className="rx-wf-dot rx-wf-dot-active" /> token / active</span>
        <span><i className="rx-wf-dot rx-wf-dot-done" /> done</span>
        <span><i className="rx-wf-dot rx-wf-dot-pending" /> pending</span>
        <span>○ place · ▭ transition · drag to pan · click node for detail</span>
      </div>
      {detail ? <div className="rx-workflow-detail" role="status">{detail}</div> : null}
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
  const tokens = useMemo(() => {
    const placeKey = new Map<string, string>(
      (snap?.places ?? []).map((p: any) => [p.id, p.place_key]));
    return (snap?.tokens ?? []).map((t: any) => ({
      placeKey: placeKey.get(t.place_id) ?? t.place_id,
      state: t.state ?? "active",
    }));
  }, [snap]);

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
              <WorkflowDiagram net={net} tokens={tokens} mode={mode} />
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
                    <WorkflowDiagram net={net} tokens={tokens} mode={mode} />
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
