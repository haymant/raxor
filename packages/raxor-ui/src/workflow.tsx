import React, { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { LayoutGrid, Workflow as WorkflowIcon } from "lucide-react";
import {
  Background, ControlButton, Controls, Handle, MarkerType, MiniMap,
  Position, ReactFlow,
  type Edge, type Node, type NodeChangeset, type NodeProps,
} from "@xyflow/react";
import "@xyflow/react/dist/style.css";
import { type RestFn } from "./elements.js";

/**
 * DAG / Petri-net workflow diagram on xyflow (@xyflow/react, app-only).
 * Places = circles with token dots/count; transitions = rectangles
 * (semantic solid, deterministic dashed, status-colored, enabled
 * highlighted); arcs = edges with arrowheads + expression labels
 * (error arcs red dashed). Hover = tooltip card (token values/
 * timestamps, transition guard/action/retry/timeout/HITL/agent);
 * click = scroll chat history to the mapped element(s) + highlight
 * (LI refinement; no bottom detail panel). Data: GET /workflows/{id}/snapshot
 * (graph_json = raxor-workflow WorkflowNet, tokens = marking,
 * enabled_transitions + marking computed server-side).
 * See docs/WORKFLOW-PETRI-MAP.md for the goflow feature mapping.
 */

/** Chat-history items backing a net item: the diagram is a concise
 *  index over the linear history (duality, docs/WORKFLOW-PETRI-MAP.md).
 *  Clicking a node/token/arc scrolls the chat body to the mapped
 *  assistant-ui element(s) via stable `data-rx-anchor` ids and
 *  highlights them; there is no bottom detail panel duplicating
 *  history. `anchors` are the source ids for that navigation. */
interface NetDetail {
  parts?: any[]; approvals?: any[]; artifacts?: any[];
  provenance?: string[]; versions?: number; count?: number;
  source?: SourceKind; targets?: string[];
  workspace?: { root?: string; name?: string; branch?: string };
  anchors?: string[];
}

/** Stable history anchor ids (rendered as data-rx-anchor in chat).
 *  Tool ids repeat across runs (fake agent tc-1), so qualify with
 *  the owning message id when known. */
export function toolAnchor(part: any): string | null {
  const tc = part?.toolCallId ?? part?.tool_call_id;
  if (!tc) return null;
  return part?.__messageId ? `tool:${part.__messageId}:${tc}` : `tool:${tc}`;
}
export function approvalAnchor(a: any): string | null {
  const id = a?.id ?? a?.approvalId;
  return id ? `approval:${id}` : null;
}
export function artifactAnchor(a: any): string | null {
  const id = a?.artifactId ?? a?.id;
  return id ? `artifact:${id}` : null;
}
export function anchorsForDetail(d?: NetDetail | null): string[] {
  if (!d) return [];
  const out = [
    ...(d.anchors ?? []),
    ...(d.parts ?? []).map(toolAnchor),
    ...(d.approvals ?? []).map(approvalAnchor),
    ...(d.artifacts ?? []).map(artifactAnchor),
  ].filter((x): x is string => !!x);
  return [...new Set(out)];
}

/** Scroll the chat viewport to the first mapped history element and
 *  flash-highlight all of them (aggregated concise nodes highlight
 *  every grouped item). Returns how many elements were found.
 *  Search is scoped to the chat viewport inside the same .rx-root
 *  so dialog/queue copies never win. */
export function scrollToHistoryAnchors(
  anchors: string[], from?: Element | null,
): number {
  if (typeof document === "undefined" || !anchors.length) return 0;
  const root = from?.closest(".rx-root") ?? document;
  const viewport = root.querySelector(".rx-viewport") ?? root;
  const found: HTMLElement[] = [];
  const missingTools: string[] = [];
  for (const anchor of anchors) {
    // All exact matches: an approval has both a timeline note and
    // the live card with the same anchor — highlight both.
    const els = viewport.querySelectorAll<HTMLElement>(
      `[data-rx-anchor="${CSS.escape(anchor)}"]`);
    if (els.length) {
      els.forEach((el) => { if (!found.includes(el)) found.push(el); });
    }
    else if (anchor.startsWith("tool:")) missingTools.push(anchor);
  }
  // Live assistant message ids can differ from persisted row ids
  // (tool-first streams, resumed runs), so qualified anchors may
  // miss. Fall back by tool id + occurrence order: the missing
  // anchors for a tool id map to the last matching steps in DOM
  // order, distinct per anchor (aggregated groups highlight all).
  const byTool = new Map<string, number>();
  for (const a of missingTools) {
    const tc = a.split(":").pop()!;
    byTool.set(tc, (byTool.get(tc) ?? 0) + 1);
  }
  for (const [tc, count] of byTool) {
    const all = [...viewport.querySelectorAll<HTMLElement>(
      `[data-rx-anchor^="tool:"][data-rx-anchor$=":${CSS.escape(tc)}"]`)]
      .filter((el) => !found.includes(el));
    for (const el of all.slice(-count)) found.push(el);
  }
  // Keep history (DOM) order so we scroll to the first grouped item.
  found.sort((a, b) => a.compareDocumentPosition(b)
    & Node.DOCUMENT_POSITION_FOLLOWING ? -1 : 1);
  if (!found.length) return 0;
  for (const el of found) {
    el.classList.remove("rx-anchor-highlight");
    // Restart the flash animation on repeat clicks.
    void el.offsetWidth;
    el.classList.add("rx-anchor-highlight");
    window.setTimeout(
      () => el.classList.remove("rx-anchor-highlight"), 4000);
  }
  found[0].scrollIntoView({ behavior: "smooth", block: "center" });
  return found.length;
}
interface NetPlace {
  id: string; name: string;
  color_set?: string; is_start?: boolean; is_end?: boolean;
  /** Classified source (fusion/read) place, rendered dashed. */
  source?: SourceKind; sublabel?: string;
  detail?: NetDetail;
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
  source?: SourceKind;
  guard_detail?: [string, string][];
  detail?: NetDetail;
}
interface NetArc {
  from: string; to: string;
  expression?: string; label?: string; is_error?: boolean;
  /** read = test arc (context inspected, version advances by enrichment);
   *  readonly = dashed source arc (no token consumed from the source
   *  place); guard = HITL predicate arc. */
  arc_kind?: "read" | "readonly" | "guard" | "consume" | "produce";
  detail?: NetDetail & { bound?: [string, string][] };
}
interface Net {
  id: string; revision: number;
  places: NetPlace[]; transitions: NetTransition[];
  arcs?: NetArc[]; color_sets?: string[];
  /** Concise hub layout: one context place, aggregated transitions. */
  hub?: boolean; concise?: boolean;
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
 * Classified source places (LI proposal, docs/WORKFLOW-PETRI-MAP.md
 * §Source places): non-side-effect tool calls draw a dashed readonly
 * arc from the place their data came from. Source places are fusion/
 * read places — one shared place per source per conversation, token
 * never consumed by a read. The transition node is kept (not a direct
 * source→context edge) because it carries identity, status, guard,
 * aggregation and element detail; the arc carries the readonly
 * semantics.
 */
export type SourceKind =
  | "worktree" | "lake" | "web" | "external" | "session" | "user";

export const SOURCE_LABEL: Record<SourceKind, string> = {
  worktree: "worktree", lake: "artifact lake", web: "web",
  external: "external fs", session: "session/memory", user: "user input",
};

export interface ProjectionOptions {
  workspaceRoot?: string; workspaceName?: string; branch?: string;
}

const READONLY_CLASSES: ToolClass[] = ["enrich-context", "observe"];

function collectStrings(v: any, out: string[], depth = 0): void {
  if (depth > 4 || out.length > 40) return;
  if (typeof v === "string") { out.push(v); return; }
  if (Array.isArray(v)) { v.forEach((x) => collectStrings(x, out, depth + 1)); return; }
  if (v && typeof v === "object") {
    Object.values(v).forEach((x) => collectStrings(x, out, depth + 1));
  }
}

/** Target strings a tool call acted on (locations, raw input, title). */
export function toolTargets(part: any): string[] {
  const args = part?.args ?? {};
  const out: string[] = [];
  collectStrings(args.locations, out);
  collectStrings(args.input, out);
  if (args.title) out.push(String(args.title));
  return [...new Set(out)].slice(0, 12);
}

const URL_RE = /https?:\/\/[^\s"')\]]+/;
const ABS_PATH_RE = /(?:\/[\w.@-]+)+\/?/;
const REL_PATH_RE = /(?:[\w.@-]+\/)+[\w.@-]+|[\w-]+\.[A-Za-z]{1,8}\b/;

export function classifyToolSource(
  part: any, opts: ProjectionOptions = {},
): { source: SourceKind; target?: string } {
  const args = part?.args ?? {};
  const kind = String(args.kind ?? "other").toLowerCase();
  const title = String(args.title ?? part?.toolName ?? "");
  const targets = toolTargets(part);
  const hay = `${title} ${targets.join(" ")}`;
  const url = hay.match(URL_RE)?.[0];
  if (url || kind === "fetch") return { source: "web", target: url ?? title };
  if (/\b(artifact|lake)\b/i.test(hay)) {
    return { source: "lake", target: targets.find((t) => /artifact/i.test(t)) ?? title };
  }
  if (/\b(memory|recall|conversation history|session history|prior (chat|conversation))\b/i.test(hay)) {
    return { source: "session", target: title };
  }
  if (/\b(user (input|attachment|upload)|uploaded|attachment)\b/i.test(hay)) {
    return { source: "user", target: title };
  }
  const abs = targets.map((t) => t.match(ABS_PATH_RE)?.[0]).find(Boolean)
    ?? title.match(ABS_PATH_RE)?.[0];
  const root = opts.workspaceRoot?.replace(/\/$/, "");
  if (abs) {
    const inside = root ? abs === root || abs.startsWith(`${root}/`) : false;
    // Without a known root an absolute path cannot be proven inside
    // the worktree; label it external rather than guessing.
    return { source: inside ? "worktree" : "external", target: abs };
  }
  const rel = targets.map((t) => t.match(REL_PATH_RE)?.[0]).find(Boolean);
  if (rel || ["read", "search", "edit", "delete", "move"].includes(kind)
    || /\b(files?|grep|glob|git|cargo|npm|pnpm|test|build)\b/i.test(title)) {
    // Relative paths resolve against the agent cwd = bound worktree.
    return { source: "worktree", target: rel ?? title };
  }
  if (kind === "execute") return { source: "worktree", target: title };
  return { source: "session", target: title };
}

export interface WorktreeToken {
  root?: string; name?: string; branch?: string; head?: string;
  /** Projection version: +1 per transform/side-effect write to the
   *  worktree. Not a git object — see docs for limits. */
  version: number;
  /** Writes since last observed commit (derived, not `git status`). */
  dirtyWrites: number;
  writes: string[];
  commits: { hash: string; branch?: string; at: number }[];
}

/** Worktree state as one colored token; commits are token versions in
 *  its provenance, not separate places. Branch/HEAD are parsed from
 *  tool titles/results when present — the projection has no git API. */
export function deriveWorktreeToken(
  tools: any[], opts: ProjectionOptions = {},
): WorktreeToken {
  const wt: WorktreeToken = {
    root: opts.workspaceRoot, name: opts.workspaceName,
    branch: opts.branch, version: 0, dirtyWrites: 0, writes: [], commits: [],
  };
  tools.forEach((p, i) => {
    const args = p.args ?? {};
    const title = String(args.title ?? p.toolName ?? "Tool call");
    const cls = classifyToolCall(String(args.kind ?? "other"), title);
    const { source } = classifyToolSource(p, opts);
    const text = `${title} ${typeof p.result === "string" ? p.result : JSON.stringify(p.result ?? "")}`;
    const bracket = text.match(/\[([\w./-]+)\s+([0-9a-f]{7,40})\]/);
    const committed = text.match(/\bcommit(?:ted)?\s+([0-9a-f]{7,40})\b/i);
    if (bracket || committed) {
      const hash = (bracket?.[2] ?? committed?.[1])!;
      if (!wt.commits.some((c) => c.hash === hash)) {
        wt.commits.push({ hash, branch: bracket?.[1] ?? wt.branch, at: i });
      }
      wt.head = hash;
      if (bracket?.[1]) wt.branch = bracket[1];
      wt.dirtyWrites = 0;
    }
    const branchM = text.match(/\bbranch[:\s]+([\w./-]+)/i);
    if (branchM && !wt.branch) wt.branch = branchM[1];
    if (source === "worktree"
      && (cls === "transform-token" || cls === "side-effect")
      && !(bracket || committed)) {
      wt.version += 1;
      wt.dirtyWrites += 1;
      wt.writes.push(title.slice(0, 60));
    }
  });
  return wt;
}

interface SourceAcc {
  parts: any[]; targets: string[]; artifacts: any[];
}

function sourcePlace(
  source: SourceKind, acc: SourceAcc, opts: ProjectionOptions,
  worktree: WorktreeToken,
): { place: NetPlace; token: WfToken } {
  const targets = [...new Set(acc.targets)].slice(0, 24);
  const payload: any = source === "worktree"
    ? { ...worktree, writes: worktree.writes.slice(-12) }
    : source === "lake"
      ? { artifacts: acc.artifacts.map((a) => a?.artifactId ?? a?.id ?? "artifact") }
      : source === "web"
        ? { urls: targets.filter((t) => URL_RE.test(t)) }
        : { targets: targets.slice(0, 8) };
  const sublabel = source === "worktree"
    ? [worktree.branch, worktree.head?.slice(0, 7),
       `wt v${worktree.version}`].filter(Boolean).join(" · ")
    : `${acc.parts.length} read${acc.parts.length === 1 ? "" : "s"}`;
  return {
    place: {
      id: `source:${source}`, name: SOURCE_LABEL[source],
      color_set: source, source, sublabel,
      detail: {
        source, parts: acc.parts, targets, artifacts: acc.artifacts,
        anchors: anchorsForDetail({ parts: acc.parts, artifacts: acc.artifacts }),
        count: acc.parts.length,
        workspace: source === "worktree"
          ? { root: opts.workspaceRoot, name: opts.workspaceName,
              branch: worktree.branch } : undefined,
        provenance: source === "worktree"
          ? [
              ...worktree.commits.map((c) =>
                `commit ${c.hash.slice(0, 7)}${c.branch ? ` on ${c.branch}` : ""}`),
              ...worktree.writes.slice(-8).map((w) => `write: ${w}`),
            ]
          : targets.slice(0, 12),
      },
    },
    token: {
      placeKey: `source:${source}`, state: "active",
      id: source, payload,
    },
  };
}

/**
 * Tool-level projection net derived from persisted message parts +
 * approval rows. Conversation context is one colored token whose color
 * is versioned (ctx v0 -> v1 -> ...); each tool call is a transition;
 * an approval is a HITL guard transition whose guard annotation is the
 * predicate a human evaluated (capability + target + policy + decision).
 * Projection only — nothing here executes.
 */
/** Artifact data parts belong to the preceding tool call (65 card). */
function artifactsByTool(parts: any[]): Map<string, any[]> {
  const map = new Map<string, any[]>();
  let lastTool = "";
  for (const part of parts) {
    if (part?.type === "tool-call") lastTool = String(part.toolCallId ?? "");
    if (part?.type === "data" && part.name === "raxor.artifact" && lastTool) {
      map.set(lastTool, [...(map.get(lastTool) ?? []), part.data]);
    }
  }
  return map;
}
const approvalTarget = (a: any): string => {
  try {
    const tj = typeof a?.target_json === "string"
      ? JSON.parse(a.target_json) : a?.target_json;
    return tj?.path ?? tj?.toolCall?.title ?? "";
  } catch { return ""; }
};

export function buildToolNet(parts: any[], approvals: any[],
  opts: ProjectionOptions = {}):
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
  const sources = new Map<SourceKind, SourceAcc>();
  const worktree = deriveWorktreeToken(tools, opts);
  let version = 0;
  let cur = "ctx0";
  places.push({ id: cur, name: "context v0", color_set: "context", is_start: true });
  tools.forEach((p, i) => {
    const args = p.args ?? {};
    const title = String(args.title ?? p.toolName ?? "Tool call");
    const kind = String(args.kind ?? "other");
    const cls = classifyToolCall(kind, title);
    const { source, target } = classifyToolSource(p, opts);
    const acc = sources.get(source)
      ?? { parts: [], targets: [], artifacts: [] };
    acc.parts.push(p);
    if (target) acc.targets.push(target);
    acc.artifacts.push(
      ...(artifactsByTool(parts).get(String(p.toolCallId ?? "")) ?? []));
    sources.set(source, acc);
    const status = String(args.status ?? (p.isError ? "failed" : "completed"));
    const approval = byTool.get(String(p.toolCallId ?? ""));
    let input = cur;
    if (approval) {
      const gid = `guard${i}`;
      const approved = `approved${i}`;
      const target = approvalTarget(approval);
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
        detail: { approvals: [approval], count: 1 },
      });
      arcs.push({ from: cur, to: gid, label: "guard?", arc_kind: "guard",
        detail: { anchors: anchorsForDetail({ approvals: [approval] }) } });
      arcs.push({ from: gid, to: approved, label: "decision", arc_kind: "produce",
        detail: { anchors: anchorsForDetail({ approvals: [approval] }) } });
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
      tool_class: cls, source, inputs: [input], outputs: [next],
      description: `${cls} · source=${SOURCE_LABEL[source]}`
        + `${target ? ` · ${target}` : ""} · ACP kind=${kind} · status=${status}`,
      guard: cls === "side-effect"
        ? "side effect: capability policy / HITL guard applies" : undefined,
      error_place: status === "failed" ? "tool_failed" : undefined,
      detail: {
        parts: [p], count: 1,
        artifacts: artifactsByTool(parts).get(String(p.toolCallId ?? "")) ?? [],
        approvals: approval ? [approval] : [],
      },
    });
    arcs.push({
      from: input, to: tid, arc_kind: CLASS_ARC[cls].kind,
      label: `${CLASS_ARC[cls].label} v${bump ? version - 1 : version}→v${version}`,
      detail: { anchors: anchorsForDetail({ parts: [p] }) },
    });
    arcs.push({ from: tid, to: next, label: "OUT context", arc_kind: "produce",
      detail: { anchors: anchorsForDetail({ parts: [p] }) } });
    if (READONLY_CLASSES.includes(cls)) {
      // Dashed readonly arc: source token inspected, never consumed.
      // Observe = result not incorporated (no context version bump);
      // enrich = result incorporated into the next context color.
      arcs.push({
        from: `source:${source}`, to: tid, arc_kind: "readonly",
        label: cls === "observe" ? "readonly · observe" : "readonly",
        detail: { anchors: anchorsForDetail({ parts: [p] }),
          bound: [["source", SOURCE_LABEL[source]],
          ...(target ? [["target", target] as [string, string]] : []),
          ["incorporated", cls === "observe" ? "no" : "yes"]] },
      });
    } else if (source === "worktree" || source === "lake" || source === "external") {
      arcs.push({
        from: tid, to: `source:${source}`, arc_kind: "produce",
        label: source === "worktree" ? "write · wt version+1" : "write",
        detail: { anchors: anchorsForDetail({ parts: [p] }),
          bound: [["source", SOURCE_LABEL[source]],
          ...(target ? [["target", target] as [string, string]] : [])] },
      });
    }
    if (status === "failed") {
      arcs.push({ from: tid, to: "tool_failed", label: "error", is_error: true,
        detail: { anchors: anchorsForDetail({ parts: [p] }) } });
    }
    cur = next;
  });
  if (transitions.some((t) => t.error_place)) {
    places.push({ id: "tool_failed", name: "tool_failed", color_set: "context", is_end: true });
  }
  const lastFailed = tools.some((p) => p.isError || p.args?.status === "failed");
  const sourceTokens: WfToken[] = [];
  for (const [source, acc] of sources) {
    const built = sourcePlace(source, acc, opts, worktree);
    places.push(built.place);
    sourceTokens.push(built.token);
  }
  return {
    net: {
      id: "tool-projection", revision: 1, places, transitions, arcs,
      color_sets: ["context", ...sources.keys()],
    },
    tokens: [{
      placeKey: cur, state: lastFailed ? "failed" : "done",
      id: "context", payload: { version, tools: tools.length },
    }, ...sourceTokens],
  };
}

/**
 * Concise tool net (default): the diagram is an index over chat
 * history, not a second copy of it. Repeated tool transitions are
 * aggregated by class+kind+verb ("Read ×12 ENRICH-CONTEXT"), guard
 * transitions grouped, and the whole context version chain collapses
 * to ONE place ("context v0…v{n}"). Node count is bounded
 * (<= 8 places incl. classified sources + 2*MAX_CONCISE_GROUPS
 * transitions) regardless of
 * history length; detail panes render the grouped history items with
 * the same assistant-ui elements as chat. Detailed mode = buildToolNet.
 */
export const MAX_CONCISE_GROUPS = 8;

interface ToolGroup {
  key: string; cls?: ToolClass; kind: string; verb: string;
  source?: SourceKind; targets: string[];
  parts: any[]; approvals: any[]; artifacts: any[];
  versionFrom: number; versionTo: number; failed: number;
}

export function buildConciseToolNet(parts: any[], approvals: any[],
  opts: ProjectionOptions = {}):
  { net: Net; tokens: WfToken[] } | null {
  const tools = parts.filter((p) => p?.type === "tool-call"
    && !String(p.toolName ?? "").startsWith("acp."));
  if (!tools.length) return null;
  const byTool = new Map<string, any>();
  for (const a of approvals) {
    if (a?.tool_call_id) byTool.set(String(a.tool_call_id), a);
  }
  const artifacts = artifactsByTool(parts);
  let version = 0;
  let groups: ToolGroup[] = [];
  for (const p of tools) {
    const args = p.args ?? {};
    const title = String(args.title ?? p.toolName ?? "Tool call");
    const kind = String(args.kind ?? "other");
    const cls = classifyToolCall(kind, title);
    const { source, target } = classifyToolSource(p, opts);
    const verb = (title.match(/[A-Za-z]+/)?.[0] ?? "Tool")
      .replace(/^./, (c) => c.toUpperCase());
    const key = `${source}|${cls}|${kind}|${verb}`;
    const from = version;
    if (cls !== "observe") version += 1;
    const approval = byTool.get(String(p.toolCallId ?? ""));
    const last = groups[groups.length - 1];
    const group: ToolGroup = last?.key === key ? last : {
      key, cls, kind, verb, source, targets: [],
      parts: [], approvals: [], artifacts: [],
      versionFrom: from, versionTo: version, failed: 0,
    };
    if (group !== last) groups.push(group);
    group.parts.push(p);
    if (target) group.targets.push(target);
    group.versionTo = version;
    if (approval) group.approvals.push(approval);
    group.artifacts.push(...(artifacts.get(String(p.toolCallId ?? "")) ?? []));
    if (p.isError || args.status === "failed") group.failed += 1;
  }
  {
    // Concise index: merge globally by key, first-seen order (the
    // interleaving order lives in chat history / Detailed mode).
    const merged = new Map<string, ToolGroup>();
    for (const g of groups) {
      const m = merged.get(g.key);
      if (!m) { merged.set(g.key, { ...g }); continue; }
      m.parts.push(...g.parts);
      m.targets.push(...g.targets);
      m.approvals.push(...g.approvals);
      m.artifacts.push(...g.artifacts);
      m.failed += g.failed;
      m.versionTo = Math.max(m.versionTo, g.versionTo);
    }
    groups = [...merged.values()];
  }
  if (groups.length > MAX_CONCISE_GROUPS) {
    const sorted = [...groups].sort((a, b) => b.parts.length - a.parts.length);
    const keep = sorted.slice(0, MAX_CONCISE_GROUPS - 1);
    const rest = sorted.slice(MAX_CONCISE_GROUPS - 1);
    const other: ToolGroup = {
      key: "other", kind: "other", verb: "Other", targets: [],
      parts: rest.flatMap((g) => g.parts),
      approvals: rest.flatMap((g) => g.approvals),
      artifacts: rest.flatMap((g) => g.artifacts),
      versionFrom: Math.min(...rest.map((g) => g.versionFrom)),
      versionTo: Math.max(...rest.map((g) => g.versionTo)),
      failed: rest.reduce((n, g) => n + g.failed, 0),
    };
    groups = [...keep, other];
  }
  const anyFailed = groups.some((g) => g.failed > 0);
  const places: NetPlace[] = [{
    id: "context", name: `context v0…v${version}`, color_set: "context",
    is_start: true, is_end: true,
    detail: {
      versions: version, count: tools.length,
      anchors: anchorsForDetail({ parts: tools, approvals }),
      provenance: groups.map((g) =>
        `${g.verb} ×${g.parts.length} (${g.cls ?? "mixed"}) `
        + `v${g.versionFrom}→v${g.versionTo}`),
    },
  }];
  if (anyFailed) {
    places.push({ id: "tool_failed", name: "tool_failed",
      color_set: "context", is_end: true });
  }
  // Classified source places: at most one per SourceKind (6), so the
  // concise bound becomes <= 8 places + 2*MAX_CONCISE_GROUPS transitions.
  const worktree = deriveWorktreeToken(tools, opts);
  const sourceTokens: WfToken[] = [];
  {
    const accs = new Map<SourceKind, SourceAcc>();
    for (const g of groups) {
      if (!g.source) continue;
      const acc = accs.get(g.source)
        ?? { parts: [], targets: [], artifacts: [] };
      acc.parts.push(...g.parts);
      acc.targets.push(...g.targets);
      acc.artifacts.push(...g.artifacts);
      accs.set(g.source, acc);
    }
    for (const [source, acc] of accs) {
      const built = sourcePlace(source, acc, opts, worktree);
      places.push(built.place);
      sourceTokens.push(built.token);
    }
  }
  const transitions: NetTransition[] = [];
  const arcs: NetArc[] = [];
  groups.forEach((g, i) => {
    const n = g.parts.length;
    if (g.approvals.length) {
      const caps = [...new Set(g.approvals.map((a) => a.capability ?? "tool"))];
      const decisions = [...new Set(g.approvals.map((a) =>
        `${a.status ?? "pending"}${a.scope ? ` (${a.scope})` : ""}`))];
      transitions.push({
        id: `guard${i}`,
        name: caps.length === 1
          ? `approve: ${caps[0]}${g.approvals.length > 1 ? ` ×${g.approvals.length}` : ""}`
          : `approve ×${g.approvals.length}`,
        class: "semantic", action: "hitl",
        inputs: ["context"], outputs: ["context"],
        guard: `human evaluates: ${caps.join(", ")}`,
        guard_detail: [
          ["predicate", caps.join(", ")],
          ["decision", decisions.join(", ")],
          ["count", String(g.approvals.length)],
        ],
        description: "Grouped HITL guards: each approval is a guard "
          + "predicate a human evaluated; detail shows the approval cards.",
        detail: { approvals: g.approvals, count: g.approvals.length },
      });
      arcs.push({ from: "context", to: `guard${i}`, label: "guard?",
        arc_kind: "guard",
        detail: { anchors: anchorsForDetail({ approvals: g.approvals }),
          bound: [["capability", caps.join(", ")],
          ["approvals", String(g.approvals.length)]] } });
      arcs.push({ from: `guard${i}`, to: "context",
        arc_kind: "produce",
        detail: { anchors: anchorsForDetail({ approvals: g.approvals }),
          bound: [["decision", decisions.join(", ")]] } });
    }
    const firstTitle = String(g.parts[0]?.args?.title ?? g.verb);
    transitions.push({
      id: `tool${i}`,
      name: n > 1 ? `${g.verb} ×${n}` : firstTitle.slice(0, 42),
      class: "semantic", action: "tool", tool_class: g.cls, source: g.source,
      inputs: ["context"], outputs: ["context"],
      description: `${g.cls ?? "mixed"}`
        + `${g.source ? ` · source=${SOURCE_LABEL[g.source]}` : ""}`
        + ` · ACP kind=${g.kind} · ${n} call${n === 1 ? "" : "s"}`
        + (g.failed ? ` · ${g.failed} failed` : ""),
      guard: g.cls === "side-effect"
        ? "side effect: capability policy / HITL guard applies" : undefined,
      error_place: g.failed ? "tool_failed" : undefined,
      detail: { parts: g.parts, approvals: g.approvals,
        artifacts: g.artifacts, count: n },
    });
    arcs.push({
      from: "context", to: `tool${i}`,
      arc_kind: g.cls ? CLASS_ARC[g.cls].kind : "consume",
      label: g.cls ? CLASS_ARC[g.cls].label : "tool",
      detail: { anchors: anchorsForDetail({ parts: g.parts }),
        bound: [["context", `v${g.versionFrom}→v${g.versionTo}`],
        ["calls", String(n)]] },
    });
    arcs.push({ from: `tool${i}`, to: "context",
      arc_kind: "produce",
      detail: { anchors: anchorsForDetail({ parts: g.parts }),
        bound: [["context", `v${g.versionTo}`]] } });
    if (g.source && g.cls && READONLY_CLASSES.includes(g.cls)) {
      arcs.push({
        from: `source:${g.source}`, to: `tool${i}`, arc_kind: "readonly",
        label: g.cls === "observe" ? "readonly · observe" : "readonly",
        detail: { anchors: anchorsForDetail({ parts: g.parts }),
          bound: [["source", SOURCE_LABEL[g.source]],
          ["calls", String(n)],
          ["incorporated", g.cls === "observe" ? "no" : "yes"],
          ...(g.targets.length
            ? [["targets", [...new Set(g.targets)].slice(0, 4).join(", ")] as [string, string]]
            : [])] },
      });
    } else if (g.source
      && ["worktree", "lake", "external"].includes(g.source)) {
      arcs.push({
        from: `tool${i}`, to: `source:${g.source}`, arc_kind: "produce",
        label: g.source === "worktree" ? "write · wt version+1" : "write",
        detail: { anchors: anchorsForDetail({ parts: g.parts }),
          bound: [["source", SOURCE_LABEL[g.source]],
          ["calls", String(n)]] },
      });
    }
    if (g.failed) {
      arcs.push({ from: `tool${i}`, to: "tool_failed", label: "error",
        is_error: true,
        detail: { anchors: anchorsForDetail({
            parts: g.parts.filter((part) => part.isError
              || part.args?.status === "failed") }),
          bound: [["failed", String(g.failed)]] } });
    }
  });
  return {
    net: {
      id: "tool-projection-concise", revision: 1, places, transitions,
      arcs, hub: true, concise: true,
      color_sets: ["context",
        ...places.filter((pl) => pl.source).map((pl) => pl.source!)],
    },
    tokens: [{
      placeKey: "context", state: anyFailed ? "failed" : "done",
      id: "context", payload: { version, tools: tools.length },
    }, ...sourceTokens],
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
  source?: SourceKind; sublabel?: string;
};
type TransitionData = {
  label: string; state: string; cls: string; action: string;
  enabled: boolean; transition: NetTransition;
};

function PlaceNode({ data, selected }: NodeProps<Node<PlaceData>>) {
  const count = data.tokens.length;
  return (
    <div className={`rx-wf-place rx-wf-${data.state}`
        + `${data.source ? " rx-wf-source-place" : ""}`
        + `${selected ? " rx-wf-selected" : ""}`}
      data-node={`p:${data.label}`} data-state={data.state}
      data-source={data.source}
      role="img" aria-label={`${data.source ? "Source place" : "Place"} ${data.label}, ${data.state}, ${count} token${count === 1 ? "" : "s"}`}>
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
      {data.sublabel
        ? <span className="rx-wf-place-sublabel">{data.sublabel}</span> : null}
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

// Memoized: a drag re-renders the diagram per pointer move, but only
// the dragged node's wrapper should repaint.
const nodeTypes = { place: memo(PlaceNode), transition: memo(TransitionNode) };

/** Stable identity: an inline fitViewOptions object would be pushed
 *  into the xyflow store on every render. fitView itself is initial
 *  (or reset-remount) only — it never refires during a drag. */
const FIT_VIEW_OPTIONS = { padding: 0.15 };
const NO_ENABLED: string[] = [];
const NO_TOKENS: WfToken[] = [];

/**
 * Drag bounds. xyflow defaults are autoPanOnNodeDrag with
 * autoPanSpeed 15 (px/frame, ~900px/s, node flow displacement
 * divided by zoom) and infinite node/translate extents: holding a
 * node a bit past the border panned the viewport + node thousands
 * of px away, and the runaway position was persisted. Nodes may be
 * arranged a generous margin beyond the auto-layout bounds, no
 * further; the viewport may pan a bit beyond that, never lose the
 * diagram. Extents derive from auto-layout only, so they are stable
 * while dragging (and a previously persisted runaway position is
 * clamped back into reach on load).
 */
export type WfExtent = [[number, number], [number, number]];
export function workflowExtent(
  nodes: { position: { x: number; y: number } }[],
): WfExtent {
  if (!nodes.length) return [[-800, -600], [800, 600]];
  const xs = nodes.map((n) => n.position.x);
  const ys = nodes.map((n) => n.position.y);
  // +160/+110 on the max side: nodeExtent clamps the node box, and
  // the widest node (transition, <=140px + padding/border) must fit.
  return [
    [Math.min(...xs) - 480, Math.min(...ys) - 400],
    [Math.max(...xs) + 480 + 160, Math.max(...ys) + 400 + 110],
  ];
}
export function clampToExtent(
  pos: { x: number; y: number }, extent: WfExtent,
): { x: number; y: number } {
  return {
    x: Math.min(Math.max(pos.x, extent[0][0]), extent[1][0] - 80),
    y: Math.min(Math.max(pos.y, extent[0][1]), extent[1][1] - 60),
  };
}

/** Semantic equality of node data for identity reuse. xyflow only
 *  preserves measured size/handle bounds for the identical node
 *  object; a fresh object without `measured` resets both, hiding
 *  the node (visibility:hidden) and unrouting its edges until a
 *  ResizeObserver re-measure — the blank/flicker during drags and
 *  4s polls. Detail panes read the net directly, so reusing a
 *  semantically-equal data object is safe. */
function sameNodeData(a: any, b: any): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  const tokenSig = (d: any) => (d.tokens ?? [])
    .map((t: WfToken) => t.state).join(",");
  return a.label === b.label && a.state === b.state
    && a.cls === b.cls && a.action === b.action
    && a.enabled === b.enabled && a.source === b.source
    && a.sublabel === b.sublabel && a.isStart === b.isStart
    && a.isEnd === b.isEnd && a.colorSet === b.colorSet
    && tokenSig(a) === tokenSig(b);
}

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
  if (t.source) rows.push(["source", SOURCE_LABEL[t.source]]);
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

/** User-dragged node positions, persisted per net/mode/conversation
 *  (layoutKey) in localStorage; auto-layout is the fallback and
 *  "Auto-layout" clears the overrides. */
export type NodePositions = Record<string, { x: number; y: number }>;

export function parseNodePositions(raw: string | null): NodePositions {
  if (!raw) return {};
  try {
    const parsed = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
      return {};
    }
    const out: NodePositions = {};
    for (const [id, pos] of Object.entries(parsed as Record<string, any>)) {
      if (pos && Number.isFinite(pos.x) && Number.isFinite(pos.y)) {
        out[id] = { x: pos.x, y: pos.y };
      }
    }
    return out;
  } catch { return {}; }
}

const layoutStorageKey = (layoutKey: string) => `rx-wf-layout:v1:${layoutKey}`;
const LAYOUT_EVENT = "rx-wf-layout";

function loadNodePositions(layoutKey: string): NodePositions {
  try {
    return parseNodePositions(localStorage.getItem(layoutStorageKey(layoutKey)));
  } catch { return {}; }
}

function storeNodePositions(layoutKey: string, pos: NodePositions | null) {
  try {
    if (pos && Object.keys(pos).length) {
      localStorage.setItem(layoutStorageKey(layoutKey), JSON.stringify(pos));
    } else {
      localStorage.removeItem(layoutStorageKey(layoutKey));
    }
  } catch { /* storage unavailable: drag still works for the session */ }
  // Keep the inline and expanded instances of the same net in sync.
  window.dispatchEvent(new CustomEvent(LAYOUT_EVENT, { detail: { layoutKey } }));
}

export function WorkflowDiagram({ net, tokens, mode, enabled = [], tall = false,
  detailContext, layoutKey, onDraggingChange }: {
  net: Net;
  tokens: WfToken[];
  mode: "petri" | "dag";
  enabled?: string[];
  tall?: boolean;
  /** Chat-history items for run-level detail (same elements as chat). */
  detailContext?: { parts: any[]; approvals: any[]; messages?: any[] };
  /** Persistence scope for dragged positions (conversation + net +
   *  granularity + mode, supplied by WorkflowPanel). */
  layoutKey?: string;
  /** Drag start/stop, so the host can pause its live poll: a poll
   *  landing mid-drag must not rebuild the net under the pointer. */
  onDraggingChange?: (dragging: boolean) => void;
}) {
  const [hover, setHover] = useState<string>("");
  const [selected, setSelected] = useState<string>("");
  const [selectedEdge, setSelectedEdge] = useState<string>("");
  const dark = typeof document !== "undefined"
    && document.documentElement.dataset.theme === "dark";
  const scope = layoutKey ?? `net:${net.id}:${net.revision}:${mode}`;
  const [overrides, setOverrides] = useState<NodePositions>(
    () => loadNodePositions(scope));
  const overridesRef = useRef(overrides);
  overridesRef.current = overrides;
  const [dragging, setDragging] = useState<string>("");
  const draggingRef = useRef(false);
  const onDraggingChangeRef = useRef(onDraggingChange);
  onDraggingChangeRef.current = onDraggingChange;
  const setDragActive = useCallback((active: boolean, id = "") => {
    draggingRef.current = active;
    setDragging(active ? id : "");
    onDraggingChangeRef.current?.(active);
  }, []);
  // Never leave the host poll paused if we unmount mid-drag.
  useEffect(() => () => {
    if (draggingRef.current) onDraggingChangeRef.current?.(false);
  }, []);
  const dragStart = useRef<{ id: string; x: number; y: number } | null>(null);
  const suppressClickUntil = useRef(0);
  const [flowEpoch, setFlowEpoch] = useState(0);
  // Measured node sizes, fed back into the controlled nodes.
  // Discarding xyflow's dimension changes (the old handler) meant
  // user nodes never carried `measured`, so every fresh node object
  // reset size/handle bounds and blanked until re-measure.
  const [measured, setMeasured] = useState<
    Record<string, { width: number; height: number }>>({});
  const nodeCache = useRef(new Map<string, Node>());
  const edgeCache = useRef(new Map<string, Edge>());
  const extentRef = useRef<WfExtent>(workflowExtent([]));

  // Reload overrides when the scope changes (mode/granularity/
  // conversation switch) or another instance of this net saves.
  useEffect(() => {
    setOverrides(loadNodePositions(scope));
    const sync = (e: Event) => {
      // Another instance saving must not move nodes under our drag.
      if (draggingRef.current) return;
      if ((e as CustomEvent).detail?.layoutKey !== scope) return;
      const next = loadNodePositions(scope);
      if (JSON.stringify(next) !== JSON.stringify(overridesRef.current)) {
        setOverrides(next);
      }
    };
    const storage = (e: StorageEvent) => {
      if (e.key === layoutStorageKey(scope)) {
        setOverrides(parseNodePositions(e.newValue));
      }
    };
    window.addEventListener(LAYOUT_EVENT, sync);
    window.addEventListener("storage", storage);
    return () => {
      window.removeEventListener(LAYOUT_EVENT, sync);
      window.removeEventListener("storage", storage);
    };
  }, [scope]);

  const persist = useCallback((pos: NodePositions) => {
    storeNodePositions(scope, pos);
  }, [scope]);

  const onNodesChange = useCallback((changes: NodeChangeset) => {
    // Dimension changes: keep measured sizes on the controlled
    // nodes (see `measured` above). Guarded so a same-size
    // re-measure cannot loop renders.
    const dims = changes.getByType("dimensions")
      .filter((c) => c.dimensions);
    if (dims.length) {
      setMeasured((prev) => {
        let next: typeof prev | null = null;
        for (const c of dims) {
          const d = c.dimensions!;
          if (prev[c.id]?.width !== d.width
            || prev[c.id]?.height !== d.height) {
            next = { ...(next ?? prev), [c.id]: { ...d } };
          }
        }
        return next ?? prev;
      });
    }
    let next: NodePositions | null = null;
    let finished = false;
    for (const change of changes.getByType("position")) {
      if (change.position) {
        next = { ...(next ?? overridesRef.current),
          [change.id]: clampToExtent(change.position, extentRef.current) };
        if (!change.dragging) finished = true;
      }
    }
    if (next) {
      overridesRef.current = next;
      setOverrides(next);
      if (finished) persist(next);
    }
  }, [persist]);

  const resetLayout = useCallback(() => {
    overridesRef.current = {};
    setOverrides({});
    storeNodePositions(scope, null);
    // Remount so fitView reframes the restored auto-layout.
    setFlowEpoch((n) => n + 1);
  }, [scope]);

  const layout = useMemo(() => {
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
            // Approx CSS size so first paint/fitView need not wait
            // for measurement (place 76px, source place 88px, +border).
            initialWidth: p.source ? 92 : 80,
            initialHeight: p.source ? 92 : 80,
            data: {
              label: p.name, tokens: here, colorSet: p.color_set,
              isStart: p.is_start, isEnd: p.is_end,
              source: p.source, sublabel: p.sublabel,
              state: here.length ? `token-${here[0].state}` : "empty",
            } satisfies PlaceData,
          };
        }),
        ...net.transitions.map((t): Node => ({
          id: `t:${t.id}`, type: "transition", position: { x: 0, y: 0 },
          initialWidth: 128, initialHeight: 54,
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
        initialWidth: 128, initialHeight: 54,
        data: {
          label: t.name, cls: t.class, action: t.action ?? "auto",
          state: tState(t), enabled: enabled.includes(t.id), transition: t,
        } satisfies TransitionData,
      }));
      rawEdges = [];
      if (net.concise) {
        // Aggregated transitions in history order (shared context
        // place would make a complete graph — not concise).
        for (let i = 0; i + 1 < net.transitions.length; i++) {
          rawEdges.push({ from: `t:${net.transitions[i].id}`,
            to: `t:${net.transitions[i + 1].id}` });
        }
      }
      for (const a of net.concise ? [] : net.transitions) {
        for (const b of net.transitions) {
          if (a.id !== b.id && a.outputs.some((o) => b.inputs.includes(o))) {
            rawEdges.push({ from: `t:${a.id}`, to: `t:${b.id}` });
          }
        }
      }
    }
    const pos = layoutLayers(rawNodes, rawEdges);
    if (net.hub && mode === "petri") {
      // One collapsed context place (left, centered), aggregated
      // transitions stacked right; arcs read left->right and produce
      // back into the same place (versioned token color).
      const ts = rawNodes.filter((n) => n.type === "transition");
      ts.forEach((n, i) => pos.set(n.id, { x: 640, y: i * 104 }));
      const midY = Math.max(0, (ts.length - 1) * 52);
      const srcs = rawNodes.filter((n) => n.type === "place"
        && (n.data as PlaceData).source);
      srcs.forEach((n, i) => pos.set(n.id,
        { x: 0, y: midY + (i - (srcs.length - 1) / 2) * 118 }));
      for (const n of rawNodes) {
        if (n.type === "place" && !(n.data as PlaceData).source) {
          pos.set(n.id, n.id === "p:tool_failed"
            ? { x: 940, y: midY } : { x: 320, y: midY });
        }
      }
    }
    const ns = rawNodes.map((n) => ({ ...n, position: pos.get(n.id) ?? { x: 0, y: 0 } }));
    const es: Edge[] = rawEdges.map((e, i) => ({
      id: `e${i}-${e.from}-${e.to}`,
      source: e.from, target: e.to,
      label: e.arc?.label ?? e.arc?.expression,
      animated: e.arc?.is_error ? false : undefined,
      className: e.arc?.is_error ? "rx-wf-edge-error"
        : e.arc?.arc_kind === "readonly" ? "rx-wf-edge-readonly"
        : e.arc?.arc_kind === "read" ? "rx-wf-edge-read"
        : e.arc?.arc_kind === "guard" ? "rx-wf-edge-guard" : "rx-wf-edge",
      markerEnd: { type: MarkerType.ArrowClosed, width: 16, height: 16 },
      data: { arc: e.arc },
    }));
    return { nodes: ns, edges: es };
  }, [net, tokens, mode, enabled]);

  // Freeze the layout for the whole drag: even if a poll (or a mode
  // toggle) lands mid-drag, node set/edges/extents under the pointer
  // do not change; the fresh layout applies on drag stop. The host
  // poll is paused too (onDraggingChange) — this is belt and braces.
  const frozenLayout = useRef<typeof layout | null>(null);
  if (!dragging) frozenLayout.current = layout;
  const { nodes: layoutNodes, edges: layoutEdges } =
    dragging && frozenLayout.current ? frozenLayout.current : layout;

  const extent = useMemo(() => workflowExtent(layoutNodes), [layoutNodes]);
  extentRef.current = extent;
  const translateExtent = useMemo<WfExtent>(() => [
    [extent[0][0] - 1000, extent[0][1] - 800],
    [extent[1][0] + 1000, extent[1][1] + 800],
  ], [extent]);

  // Dragged positions win over auto-layout (clamped to the extent,
  // which also self-heals a runaway position persisted before the
  // bounds existed); edges follow their nodes. Node/edge objects
  // are identity-cached: unchanged nodes keep the identical object
  // (xyflow preserves measured/handle bounds only then), and the
  // dragged node carries its measured size, so no frame blanks.
  const nodes = useMemo(() => {
    const cache = new Map<string, Node>();
    const ns = layoutNodes.map((n) => {
      const position = clampToExtent(overrides[n.id] ?? n.position, extent);
      const isSelected = n.id === selected;
      const m = measured[n.id];
      const prev = nodeCache.current.get(n.id);
      if (prev && prev.type === n.type && prev.selected === isSelected
        && prev.position.x === position.x && prev.position.y === position.y
        && prev.measured?.width === m?.width
        && prev.measured?.height === m?.height
        && sameNodeData(prev.data, n.data)) {
        cache.set(n.id, prev);
        return prev;
      }
      const node: Node = {
        ...n, position, selected: isSelected, draggable: true,
        ...(m ? { measured: m } : {}),
      };
      cache.set(n.id, node);
      return node;
    });
    nodeCache.current = cache;
    return ns;
  }, [layoutNodes, overrides, selected, measured, extent]);

  const edges = useMemo(() => {
    const cache = new Map<string, Edge>();
    const es = layoutEdges.map((e) => {
      const prev = edgeCache.current.get(e.id);
      const arcSig = (x: Edge) => {
        const a = (x.data as any)?.arc as NetArc | undefined;
        return a ? `${a.arc_kind ?? ""}|${a.is_error ?? ""}|`
          + JSON.stringify(a.detail?.bound ?? [])
          + JSON.stringify(a.detail?.anchors ?? []) : "";
      };
      if (prev && prev.source === e.source && prev.target === e.target
        && prev.label === e.label && prev.className === e.className
        && prev.animated === e.animated && arcSig(prev) === arcSig(e)) {
        cache.set(e.id, prev);
        return prev;
      }
      cache.set(e.id, e);
      return e;
    });
    edgeCache.current = cache;
    return es;
  }, [layoutEdges]);

  // Click = navigate the linear history (LI refinement): resolve
  // the net item to its source history anchors, scroll the chat
  // body to the first, flash-highlight all. No bottom detail panel
  // duplicating history; hover keeps the compact formal card
  // (guard/token/arc annotations that have no history element).
  const diagramRef = useRef<HTMLDivElement>(null);
  const [navStatus, setNavStatus] = useState("");
  const resolveNodeAnchors = (id: string): string[] => {
    const ctxParts = detailContext?.parts ?? [];
    const ctxApprovals = detailContext?.approvals ?? [];
    const messages = detailContext?.messages ?? [];
    const toolParts = ctxParts.filter((part) => part?.type === "tool-call"
      && !String(part.toolName ?? "").startsWith("acp."));
    const msgAnchors = (role: string) => messages
      .filter((m: any) => m.role === role && m.id)
      .map((m: any) => `message:${m.id}`);
    if (id.startsWith("p:")) {
      const key = id.slice(2);
      const place = net.places.find((pl) => pl.id === key);
      const own = anchorsForDetail(place?.detail);
      if (own.length) return own;
      // Run-level places map to the run's history slice.
      if (key === "input") return msgAnchors("user").slice(-1);
      if (key === "waiting_approval")
        return anchorsForDetail({ approvals: ctxApprovals });
      if (key === "failed" || key === "tool_failed")
        return anchorsForDetail({ parts: toolParts.filter(
          (part) => part.isError || part.args?.status === "failed") });
      if (key === "done" || key === "cancelled")
        return msgAnchors("assistant").slice(-1);
      return anchorsForDetail({ parts: toolParts });
    }
    const t = net.transitions.find((x) => `t:${x.id}` === id);
    if (!t) return [];
    const own = anchorsForDetail(t.detail);
    if (own.length) return own;
    if (t.action === "hitl" || t.id === "approval")
      return anchorsForDetail({ approvals: ctxApprovals });
    if (t.id === "fail")
      return anchorsForDetail({ parts: toolParts.filter(
        (part) => part.isError || part.args?.status === "failed") });
    if (t.id === "prompt")
      return [...msgAnchors("user").slice(-1),
        ...anchorsForDetail({ parts: toolParts })];
    if (t.id === "complete")
      return [...anchorsForDetail({ parts: toolParts }),
        ...msgAnchors("assistant").slice(-1)];
    return anchorsForDetail({ parts: toolParts, approvals: ctxApprovals });
  };
  const navigate = (anchors: string[], label: string) => {
    const found = scrollToHistoryAnchors(anchors, diagramRef.current);
    setNavStatus(found
      ? `${label}: highlighted ${found} history item${found === 1 ? "" : "s"}`
      : `${label}: no matching item in current chat history`);
  };

  const card = (id: string) => {
    if (!id) return null;
    if (id.startsWith("p:")) {
      const key = id.slice(2);
      const place = net.places.find((p) => p.id === key);
      const here = tokens.filter((t) => t.placeKey === key);
      return (
        <div className="rx-wf-card" data-slot="workflow-tooltip" role="status">
          <strong>{place?.source ? "Source place" : "Place"} {place?.name ?? key}</strong>
          {place?.source
            ? <div>source: {SOURCE_LABEL[place.source]} · readonly fusion place</div>
            : null}
          {place?.sublabel ? <div>{place.sublabel}</div> : null}
          {place?.color_set ? <div>color set: {place.color_set}</div> : null}
          {place?.detail?.versions != null
            ? <div>context token · {place.detail.versions} versions · {place.detail.count ?? 0} tool calls</div>
            : null}
          {place?.detail?.provenance?.length
            ? <div className="muted">{place.detail.provenance.slice(-4).join(" · ")}</div>
            : null}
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
          <div className="muted">click to scroll history to it</div>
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
        <div className="muted">click to scroll history to it</div>
      </div>
    );
  };

  return (
    <div className="rx-workflow" data-slot="workflow-diagram" ref={diagramRef}>
      <div className={`rx-workflow-flow${tall ? " rx-workflow-tall" : ""}${dark ? " dark" : ""}`}
        aria-label={`${mode} workflow diagram with ${nodes.length} nodes`}>
        <ReactFlow
          key={flowEpoch}
          nodes={nodes} edges={edges} nodeTypes={nodeTypes}
          fitView fitViewOptions={FIT_VIEW_OPTIONS}
          minZoom={0.2} maxZoom={2.5}
          nodesDraggable panOnDrag nodesConnectable={false}
          elementsSelectable
          // Bounded, gentle edge auto-pan (xyflow default speed 15
          // px/frame with infinite extents ran away thousands of
          // px): 3 px/frame max, and node/translate extents stop
          // both node and viewport near the auto-layout bounds.
          // Viewport transform is otherwise preserved — no refit
          // on poll, resize, or drag.
          autoPanOnNodeDrag autoPanSpeed={3} autoPanOnConnect={false}
          nodeExtent={extent} translateExtent={translateExtent}
          onNodesChange={onNodesChange}
          onNodeDragStart={(_, n) => {
            dragStart.current = { id: n.id, x: n.position.x, y: n.position.y };
            setDragActive(true, n.id);
            setHover("");
          }}
          onNodeDragStop={(_, n) => {
            setDragActive(false);
            const start = dragStart.current;
            dragStart.current = null;
            // A real drag must not also pin the detail card.
            if (start && start.id === n.id
              && Math.hypot(n.position.x - start.x, n.position.y - start.y) > 4) {
              suppressClickUntil.current = Date.now() + 300;
            }
            const next = { ...overridesRef.current,
              [n.id]: clampToExtent(n.position, extentRef.current) };
            overridesRef.current = next;
            setOverrides(next);
            persist(next);
          }}
          onNodeMouseEnter={(_, n) => { if (!dragging) setHover(n.id); }}
          onNodeMouseLeave={() => setHover("")}
          onNodeClick={(_, n) => {
            if (Date.now() < suppressClickUntil.current) return;
            setSelected(n.id); setSelectedEdge("");
            const label = n.id.startsWith("p:")
              ? net.places.find((pl) => `p:${pl.id}` === n.id)?.name ?? n.id
              : net.transitions.find((x) => `t:${x.id}` === n.id)?.name ?? n.id;
            navigate(resolveNodeAnchors(n.id), label);
          }}
          onEdgeClick={(_, e) => {
            setSelectedEdge(e.id); setSelected("");
            const arc = (e.data as any)?.arc as NetArc | undefined;
            const anchors = anchorsForDetail(arc?.detail).length
              ? anchorsForDetail(arc?.detail)
              : resolveNodeAnchors(e.target);
            navigate(anchors, arc?.label ?? "Arc");
          }}
          onPaneClick={() => { setSelected(""); setSelectedEdge(""); }}
          proOptions={{ hideAttribution: true }}
        >
          <Background gap={18} size={1} />
          <Controls showInteractive={false}>
            <ControlButton className="rx-wf-auto-layout"
              aria-label="Auto-layout"
              title="Auto-layout (clear dragged node positions and refit)"
              onClick={resetLayout}>
              <LayoutGrid size={14} />
            </ControlButton>
          </Controls>
          {tall ? <MiniMap pannable zoomable /> : null}
        </ReactFlow>
        {hover && hover !== selected && !dragging ? (
          <div className="rx-wf-tooltip">{card(hover)}</div>
        ) : null}
      </div>
      <div className="rx-workflow-legend muted">
        <span><i className="rx-wf-dot rx-wf-dot-active" /> token / active</span>
        <span><i className="rx-wf-dot rx-wf-dot-done" /> done</span>
        <span><i className="rx-wf-dot rx-wf-dot-pending" /> pending</span>
        <span>○ place · ╌○ source (readonly) · ▭ transition · drag nodes · hover for formal card · click scrolls history</span>
      </div>
      {navStatus ? (
        <div className="rx-wf-nav-status muted" role="status"
          data-slot="workflow-nav-status">{navStatus}</div>
      ) : null}
    </div>
  );
}

export type WorkflowMode = "petri" | "dag";
export type WorkflowGranularity = "run" | "tool";
export type WorkflowDensity = "concise" | "detailed";

export interface WorkflowViewState {
  mode: WorkflowMode;
  granularity: WorkflowGranularity;
  density: WorkflowDensity;
}

/** Compact segmented toggles for the dialog title bar (left of the
 *  maximise/close buttons) so the diagram body wastes no rows on
 *  chrome. Labels stay short; full names ride aria-label/tooltip. */
export function WorkflowTitleControls({ view, onChange }: {
  view: WorkflowViewState;
  onChange: (patch: Partial<WorkflowViewState>) => void;
}) {
  const seg = <T extends string>(
    label: string,
    options: { value: T; label: string; title: string }[],
    current: T,
    apply: (v: T) => void,
  ) => (
    <span className="rx-seg" role="group" aria-label={label}>
      {options.map((o) => (
        <button key={o.value} type="button"
          className={current === o.value ? "rx-seg-active" : undefined}
          aria-label={o.title} title={o.title}
          aria-pressed={current === o.value}
          onClick={() => apply(o.value)}>
          {o.label}
        </button>
      ))}
    </span>
  );
  return (
    <span className="rx-wf-title-controls">
      {seg("Diagram mode", [
        { value: "petri" as const, label: "Petri", title: "Petri net" },
        { value: "dag" as const, label: "DAG", title: "DAG" },
      ], view.mode, (mode) => onChange({ mode }))}
      {seg("Granularity", [
        { value: "run" as const, label: "Run", title: "Run level" },
        { value: "tool" as const, label: "Tool", title: "Tool level" },
      ], view.granularity, (granularity) => onChange({ granularity }))}
      {view.granularity === "tool" ? seg("Density", [
        { value: "concise" as const, label: "Concise", title: "Concise" },
        { value: "detailed" as const, label: "Detailed", title: "Detailed" },
      ], view.density, (density) => onChange({ density })) : null}
    </span>
  );
}

/** Latest run's workflow diagram, live poll. In its popup dialog
 *  (`bare`) the host renders WorkflowTitleControls in the dialog
 *  title bar and the panel is pure diagram; standalone it renders
 *  one compact control row itself. View state may be controlled by
 *  the host (dialog title bar) or internal. */
export function WorkflowPanel({ rest, conversationId, bare = false,
  view: controlledView, onViewChange, onMetaChange }: {
  rest: RestFn; conversationId: string; bare?: boolean;
  view?: WorkflowViewState;
  onViewChange?: (patch: Partial<WorkflowViewState>) => void;
  /** Net meta (mode · rev · color sets · enabled) for the host's
   *  dialog-title tooltip, replacing the old meta row. */
  onMetaChange?: (meta: string) => void;
}) {
  const [internalView, setInternalView] = useState<WorkflowViewState>({
    mode: "petri", granularity: "run",
    // Concise by default: aggregated index; Detailed expands the
    // full version chain (bounded to the last 24 tool calls).
    density: "concise",
  });
  const view = controlledView ?? internalView;
  const { mode, granularity, density } = view;
  const patchView = useCallback((patch: Partial<WorkflowViewState>) => {
    if (onViewChange) onViewChange(patch);
    else setInternalView((v) => ({ ...v, ...patch }));
  }, [onViewChange]);
  const [snap, setSnap] = useState<any>(null);
  const [toolData, setToolData] = useState<{
    parts: any[]; approvals: any[]; messages: any[];
  }>({ parts: [], approvals: [], messages: [] });
  const [projOpts, setProjOpts] = useState<ProjectionOptions>({});
  // Poll discipline (drag stability): (1) paused while a node drag
  // is active — results landing mid-drag are dropped, the next
  // tick after drag-stop refreshes; (2) unchanged payloads are not
  // re-installed, so an idle 4s poll no longer rebuilds the net
  // and every node/edge object (which blanked the diagram until
  // xyflow re-measured). Signatures are the JSON payloads.
  const draggingRef = useRef(false);
  const onDraggingChange = useCallback((d: boolean) => {
    draggingRef.current = d;
  }, []);
  const sigRef = useRef({ tool: "", proj: "", snap: "" });
  useEffect(() => {
    sigRef.current = { tool: "", proj: "", snap: "" };
    let live = true;
    const apply = () => live && !draggingRef.current;
    const load = async () => {
      if (draggingRef.current) return;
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
          // Qualify parts with their owning message id so diagram
          // anchors match the history elements exactly (tool ids
          // repeat across runs).
          return Array.isArray(arr)
            ? arr.map((part: any) => ({ ...part, __messageId: r.id }))
            : [];
        });
        const nextTool = {
          parts,
          messages: rows.map((r: any) => ({ id: r.id, role: r.role })),
          approvals: ar.ok ? items(await ar.json()) : [],
        };
        const sig = JSON.stringify(nextTool);
        if (apply() && sig !== sigRef.current.tool) {
          sigRef.current.tool = sig;
          setToolData(nextTool);
        }
      }
      // Bound workspace/worktree root for source classification +
      // worktree token (branch from the worktree row when present).
      try {
        const cr = await rest(`/conversations/${cid}`);
        if (cr.ok) {
          const conv = await cr.json();
          let opts: ProjectionOptions = {};
          if (conv?.primary_worktree_id) {
            const wr = await rest(
              `/workspace_worktrees/${conv.primary_worktree_id}`);
            if (wr.ok) {
              const wt = await wr.json();
              opts = { workspaceRoot: wt.root_path, branch: wt.branch,
                workspaceName: wt.branch };
            }
          }
          if (!opts.workspaceRoot && conv?.primary_workspace_id) {
            const wr = await rest(`/workspaces/${conv.primary_workspace_id}`);
            if (wr.ok) {
              const ws = await wr.json();
              opts = { workspaceRoot: ws.root_path, workspaceName: ws.name };
            }
          }
          const sig = JSON.stringify(opts);
          if (apply() && sig !== sigRef.current.proj) {
            sigRef.current.proj = sig;
            setProjOpts(opts);
          }
        }
      } catch { /* projection degrades to relative-path heuristics */ }
      const r = await rest(`/runs?conversation_id=${cid}`);
      if (!r.ok) return;
      const runs = items(await r.json());
      const wfId = runs.find((x: any) => x.workflow_id)?.workflow_id;
      if (!wfId) {
        if (apply() && sigRef.current.snap !== "null") {
          sigRef.current.snap = "null";
          setSnap(null);
        }
        return;
      }
      const s = await rest(`/workflows/${wfId}/snapshot`);
      if (s.ok) {
        const nextSnap = await s.json();
        const sig = JSON.stringify(nextSnap);
        if (apply() && sig !== sigRef.current.snap) {
          sigRef.current.snap = sig;
          setSnap(nextSnap);
        }
      }
    };
    void load();
    const t = setInterval(load, 4000);
    return () => { live = false; clearInterval(t); };
  }, [rest, conversationId]);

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
  // Memoized: a fresh []/array identity here would rebuild the
  // layout (and every node object) on each poll render.
  const enabled: string[] = useMemo(
    () => snap?.enabled_transitions ?? [], [snap]);
  const toolNet = useMemo(
    () => density === "concise"
      ? buildConciseToolNet(toolData.parts, toolData.approvals, projOpts)
      : buildToolNet(toolData.parts, toolData.approvals, projOpts),
    [toolData, density, projOpts]);
  const shownNet = granularity === "tool" ? toolNet?.net ?? null : net;
  const shownTokens = granularity === "tool"
    ? toolNet?.tokens ?? NO_TOKENS : tokens;
  const shownEnabled = granularity === "tool" ? NO_ENABLED : enabled;
  // Dragged positions persist per conversation + net + granularity
  // (+ density at tool level) + Petri/DAG mode.
  const layoutKey = shownNet
    ? [conversationId, granularity,
      granularity === "tool" ? density : "run", mode,
      shownNet.id, shownNet.revision].join("|")
    : undefined;

  // Net meta for the dialog-title tooltip (was a wasted body row).
  const meta = shownNet
    ? `${mode === "petri" ? "Petri net" : "DAG"} · rev ${shownNet.revision}`
      + (shownNet.color_sets?.length
        ? ` · color sets: ${shownNet.color_sets.join(", ")}` : "")
      + (shownEnabled.length ? ` · enabled: ${shownEnabled.join(", ")}` : "")
    : "";
  const metaRef = useRef("");
  useEffect(() => {
    if (metaRef.current !== meta) {
      metaRef.current = meta;
      onMetaChange?.(meta);
    }
  }, [meta, onMetaChange]);

  return (
    <section className={bare ? "rx-dialog-content rx-workflow-panel" : "card"}
      aria-label={bare ? undefined : "Workflow"}>
      {bare ? null : (
        <div className="rx-panel-head">
          <h2><WorkflowIcon size={14} aria-hidden /> Workflow</h2>
          <WorkflowTitleControls view={view} onChange={patchView} />
        </div>
      )}
      {shownNet ? (
        <WorkflowDiagram net={shownNet} tokens={shownTokens} mode={mode}
          enabled={shownEnabled} detailContext={toolData}
          layoutKey={layoutKey} onDraggingChange={onDraggingChange} />
      ) : (
        <p className="hint">{granularity === "tool"
          ? "No tool calls yet — the tool-level net projects persisted "
            + "tool parts onto a versioned context token."
          : "No workflow yet — send a message; each run "
            + "projects onto the canonical Petri net."}</p>
      )}
    </section>
  );
}
