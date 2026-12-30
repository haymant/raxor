import React, { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  Download, LayoutGrid, Upload, Workflow as WorkflowIcon, X,
} from "lucide-react";
import {
  Background, ControlButton, Controls, Handle, MarkerType, MiniMap,
  Position, ReactFlow,
  type Edge, type Node, type NodeChangeset, type NodeProps,
} from "@xyflow/react";
import "@xyflow/react/dist/style.css";
import { type RestFn } from "./elements.js";
import { SectionTitle } from "./info.js";
import {
  buildPetriExport, parsePetriExport, serializePetriExport,
  type PetriExport,
} from "./petriExport.js";
export {
  PETRI_EXPORT_SCHEMA, buildPetriExport, parsePetriExport,
  serializePetriExport, type PetriExport, type PetriExportView,
} from "./petriExport.js";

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
export function messageAnchor(m: any): string | null {
  return m?.id ? `message:${m.id}` : null;
}
export function partAnchor(part: any): string | null {
  if (!part?.__messageId || !["reasoning", "text"].includes(part?.type)) {
    return null;
  }
  return `part:${part.__messageId}:${part.type}:${part.__partIndex ?? ""}`;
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
  anchors: string[], from?: Element | null, retried = false,
  groupRetried = false,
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
    else if (anchor.startsWith("message-role:")) {
      // Live runtime message ids can differ from persisted row ids;
      // fall back to the nth bubble of that role in history order.
      const [, role, ord] = anchor.split(":");
      const bubbles = viewport.querySelectorAll<HTMLElement>(
        role === "user" ? ".rx-bubble-user" : ".rx-bubble-assistant");
      const el = bubbles[Number(ord)];
      if (el && !found.includes(el)) found.push(el);
    } else if (anchor.startsWith("part-role:")) {
      const [, kind, ord] = anchor.split(":");
      const els = viewport.querySelectorAll<HTMLElement>(
        `[data-rx-anchor*=":${kind}:"]`);
      const el = els[Number(ord)];
      if (el && !found.includes(el)) found.push(el);
    }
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
  if (!found.length) {
    // Folded groups mount children on first open and advertise
    // their tool anchors; open the containing drawer(s), let
    // React mount, then retry before assuming unloaded history.
    if (!groupRetried && typeof window !== "undefined") {
      const groups = missingTools
        .map((a) => viewport.querySelector<HTMLElement>(
          `[data-rx-group-anchors~="${CSS.escape(a)}"]`))
        .filter((el): el is HTMLElement => !!el);
      if (groups.length) {
        for (const g of groups) {
          let anc: HTMLElement | null = g;
          while (anc) {
            if (anc instanceof HTMLDetailsElement) anc.open = true;
            anc = anc.parentElement;
          }
        }
        window.setTimeout(
          () => scrollToHistoryAnchors(anchors, from, retried, true), 120);
        return 0;
      }
    }
    // Server-paginated history: the anchor may sit in an unloaded
    // older page. Ask the chat to load every remaining page
    // (LoadEarlierBar), then retry once. Explicit user click, so
    // the full-history render cost is opt-in, never on reload.
    if (!retried && typeof window !== "undefined") {
      let done = false;
      const retry = () => {
        if (done) return;
        done = true;
        window.removeEventListener("raxor:history-expanded", retry);
        scrollToHistoryAnchors(anchors, from, true);
      };
      window.addEventListener("raxor:history-expanded", retry);
      window.setTimeout(retry, 5000);
      window.dispatchEvent(new CustomEvent("raxor:expand-history"));
    }
    return 0;
  }
  for (const el of found) {
    // Reasoning/tool detail may sit inside a collapsed <details>;
    // open ancestors so the highlight is actually visible.
    let anc: HTMLElement | null = el;
    while (anc) {
      if (anc instanceof HTMLDetailsElement) anc.open = true;
      anc = anc.parentElement;
    }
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
  /** D5 fusion port place of a subagent substitution transition:
   *  the port is fused with the parent context socket place. */
  fusion?: boolean; socket_for?: string;
  subnet?: string;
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
  /** Observed stream order (1-based) + concurrent-batch annotation.
   *  Order is reliable (persisted parts order); causality between
   *  adjacent segments is inferred, not proven — see map doc. */
  seq?: number; batch?: number; concurrent?: boolean; lane?: number;
  subnet?: string;
  /** D5 hierarchical substitution: this transition stands for a
   *  whole subagent subnet (observability only — nothing executes);
   *  port places fuse with the parent context socket. */
  substitution?: {
    sessionId: string; title: string; status: string;
    model?: string; description?: string; transcriptCount: number;
    fusionPlaces: string[]; socketPlace: string;
  };
  detail?: NetDetail;
}
interface NetArc {
  from: string; to: string;
  expression?: string; label?: string; is_error?: boolean;
  /** read = test arc pair (context inspected/enriched by provenance
   *  append, version unchanged — LI correction 2026-12-24);
   *  readonly = dashed source arc (no token consumed from the source
   *  place); guard = HITL predicate arc. */
  arc_kind?: "read" | "readonly" | "guard" | "consume" | "produce" | "plan"
    | "causal" | "fork" | "join" | "human" | "fusion";
  detail?: NetDetail & { bound?: [string, string][] };
}
interface Net {
  id: string; revision: number;
  places: NetPlace[]; transitions: NetTransition[];
  arcs?: NetArc[]; color_sets?: string[];
  /** Concise hub layout: one context place, aggregated transitions. */
  hub?: boolean; concise?: boolean;
  /** Forest of per-prompt subnets (shared source places). */
  forest?: boolean; forestNote?: string;
  subnets?: { id: string; label: string }[];
}
export interface WfToken {
  placeKey: string; state: string; id?: string;
  payload?: any; created_at?: string; updated_at?: string;
}

const items = (d: any): any[] => (Array.isArray(d) ? d : (d?.items ?? []));

/**
 * Tool-call classification taxonomy for the tool-level projection
 * (observability only; see docs/WORKFLOW-PETRI-MAP.md):
 * - enrich-context: reads/searches/fetches; readonly test-arc pair
 *   to/from the SAME context place/version; incorporated sources are
 *   appended to token provenance, never a version bump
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
  "enrich-context": { label: "readonly · enrich", kind: "read" },
  "transform-token": { label: "transform", kind: "consume" },
  "side-effect": { label: "effect", kind: "consume" },
  "observe": { label: "readonly · observe", kind: "read" },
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

/** D4 host git state (GET /workspaces/{id}/git-status). When
 *  present and is_git, the projection prefers it for branch/HEAD/
 *  dirty; absent or non-git falls back to history-derived state. */
export interface GitStatusInfo {
  is_git?: boolean; branch?: string | null; head?: string | null;
  dirty?: boolean | null; staged?: number; unstaged?: number;
  untracked?: number; conflicted?: number; entries?: number;
  checked_at?: string; cached?: boolean;
}

/** D5 subagent as observed in folded ACP state (subagent_update +
 *  session_message transcript). Conversation-level latest state:
 *  ACP fold carries no run linkage, so the panel attaches these to
 *  the latest prompt unit only, never fabricating per-run timing. */
export interface SubagentInfo {
  sessionId: string; title?: string; description?: string;
  model?: string; status?: string;
  transcript?: { role?: string; text?: string }[];
}

/** Normalize folded-state subagents (map or array, state.status or
 *  flat status) into a bounded, deduped list. */
export function normalizeSubagents(input: any): SubagentInfo[] {
  const list: any[] = Array.isArray(input)
    ? input
    : input && typeof input === "object"
      ? Object.entries(input).map(([sessionId, v]: [string, any]) =>
          ({ sessionId, ...(v ?? {}) }))
      : [];
  const seen = new Set<string>();
  const out: SubagentInfo[] = [];
  for (const raw of list) {
    const sessionId = String(raw?.sessionId ?? raw?.id ?? "");
    if (!sessionId || seen.has(sessionId)) continue;
    seen.add(sessionId);
    out.push({
      sessionId,
      title: raw.title ? String(raw.title) : undefined,
      description: raw.description ? String(raw.description) : undefined,
      model: raw.model ? String(raw.model) : undefined,
      status: String(raw.state?.status ?? raw.status ?? "working"),
      transcript: Array.isArray(raw.transcript) ? raw.transcript : [],
    });
    if (out.length >= 8) break;
  }
  return out;
}

export interface ProjectionOptions {
  workspaceRoot?: string; workspaceName?: string; branch?: string;
  gitStatus?: GitStatusInfo;
  /** D5 subagents projected as substitution transitions (tool-level
   *  nets only; run-level nets never gain source/subagent places). */
  subagents?: SubagentInfo[];
  /** Prompt unit being projected (prompt/reasoning/final mapping).
   *  Absent = legacy parts-only projection (unit tests, standalone). */
  promptUnit?: PromptUnit;
  /** Forest builder adds inter-prompt Human-thinking links itself;
   *  per-unit builders otherwise render start/end stubs. */
  suppressHumanStubs?: boolean;
}

/** One user prompt + the assistant turn(s) answering it: the unit a
 *  per-prompt Petri subnet projects. Multi-prompt conversations are
 *  a forest of these subnets (shared source places), filterable to
 *  latest / all / one prompt in the workflow title bar. */
export interface PromptMessage {
  id: string; role: string; text?: string;
  sequence?: number; run_id?: string; created_at?: string;
}
export interface PromptUnit {
  id: string; index: number; label: string;
  userMessage?: PromptMessage;
  assistantMessages: PromptMessage[];
  parts: any[]; approvals: any[];
  userOrdinal: number; assistantOrdinal: number;
  /** Human-thinking gap before this prompt: prev assistant message
   *  created_at -> this user message created_at (ms, if known). */
  humanGapBeforeMs?: number;
  humanGapAfterMs?: number;
  hasNextPrompt?: boolean;
}

const truncateLabel = (s: string, n = 42) =>
  s.length > n ? `${s.slice(0, n - 1)}…` : s;

/** Segment linear history into prompt units. Parts are annotated
 *  with __partIndex (anchor identity) and global reasoning/text
 *  ordinals (live-id fallback anchors); approvals are allocated to
 *  the tool occurrence that raised them (tool ids repeat per run,
 *  so allocation is by occurrence order, never shared across units).
 *  Assistant text with no persisted parts (pre-parts rows) becomes a
 *  synthetic final-text part so the answer still maps. */
export function derivePromptUnits(
  messages: PromptMessage[], parts: any[], approvals: any[],
): PromptUnit[] {
  const sorted = [...messages].sort((a, b) =>
    (a.sequence ?? 0) - (b.sequence ?? 0));
  const partsByMessage = new Map<string, any[]>();
  const orphanParts: any[] = [];
  for (const part of parts) {
    if (part?.__messageId) {
      const arr = partsByMessage.get(part.__messageId) ?? [];
      arr.push(part);
      partsByMessage.set(part.__messageId, arr);
    } else orphanParts.push(part);
  }
  const units: PromptUnit[] = [];
  let userOrdinal = -1;
  let assistantOrdinal = -1;
  let reasoningOrdinal = -1;
  let textOrdinal = -1;
  const annotate = (unit: PromptUnit, msg: PromptMessage) => {
    let raw = partsByMessage.get(msg.id) ?? [];
    if (!raw.length && msg.role === "assistant" && msg.text?.trim()) {
      raw = [{ type: "text", text: msg.text, __syntheticText: true }];
    }
    raw.forEach((part, i) => {
      const copy = { ...part, __messageId: msg.id,
        __partIndex: part.__partIndex ?? i };
      if (copy.type === "reasoning") copy.__reasoningOrdinal = ++reasoningOrdinal;
      if (copy.type === "text") copy.__textOrdinal = ++textOrdinal;
      unit.parts.push(copy);
    });
  };
  for (const msg of sorted) {
    if (msg.role === "user") {
      userOrdinal += 1;
      const unit: PromptUnit = {
        id: msg.id, index: units.length,
        label: truncateLabel((msg.text ?? "").trim().replace(/\s+/g, " "))
          || `Prompt ${units.length + 1}`,
        userMessage: msg, assistantMessages: [], parts: [], approvals: [],
        userOrdinal, assistantOrdinal: assistantOrdinal + 1,
      };
      units.push(unit);
      // User parts are the prompt itself (mapped via userMessage);
      // annotating them would render the prompt as a Response segment.
      if (msg.role !== "user") annotate(unit, msg);
    } else if (msg.role === "assistant") {
      assistantOrdinal += 1;
      if (!units.length) {
        units.push({
          id: msg.id, index: 0, label: "Prompt 1",
          assistantMessages: [], parts: [], approvals: [],
          userOrdinal: 0, assistantOrdinal,
        });
      }
      const unit = units[units.length - 1];
      if (!unit.assistantMessages.length) unit.assistantOrdinal = assistantOrdinal;
      unit.assistantMessages.push(msg);
      annotate(unit, msg);
    }
  }
  if (!units.length && orphanParts.length) {
    units.push({
      id: "prompt-1", index: 0, label: "Prompt 1",
      assistantMessages: [], parts: [], approvals: [],
      userOrdinal: 0, assistantOrdinal: 0,
    });
  }
  if (orphanParts.length && units.length) {
    const unit = units[units.length - 1];
    orphanParts.forEach((part, i) => {
      const copy = { ...part, __partIndex: part.__partIndex ?? i };
      if (copy.type === "reasoning") copy.__reasoningOrdinal = ++reasoningOrdinal;
      if (copy.type === "text") copy.__textOrdinal = ++textOrdinal;
      unit.parts.push(copy);
    });
  }
  // Allocate approvals to their tool occurrence: prefer the unit
  // whose assistant run_id matches the approval row (tool ids repeat
  // across runs), else occurrence order.
  const pool = [...approvals];
  for (const unit of units) {
    const runIds = new Set(unit.assistantMessages
      .map((m) => m.run_id).filter(Boolean));
    for (const part of unit.parts) {
      if (part?.type !== "tool-call") continue;
      let i = pool.findIndex((a) =>
        String(a?.tool_call_id ?? "") === String(part.toolCallId ?? "")
        && a?.run_id && runIds.has(a.run_id));
      if (i < 0 && !runIds.size) {
        i = pool.findIndex((a) =>
          String(a?.tool_call_id ?? "") === String(part.toolCallId ?? "")
          && !a?.run_id);
      }
      if (i >= 0) unit.approvals.push(pool.splice(i, 1)[0]);
    }
  }
  // Approvals whose run is unknown to history (legacy rows) fall
  // back to occurrence order across remaining tool calls.
  for (const unit of units) {
    for (const part of unit.parts) {
      if (part?.type !== "tool-call") continue;
      if (unit.approvals.some((a) =>
        String(a?.tool_call_id ?? "") === String(part.toolCallId ?? ""))) {
        continue;
      }
      const i = pool.findIndex((a) =>
        String(a?.tool_call_id ?? "") === String(part.toolCallId ?? ""));
      if (i >= 0) unit.approvals.push(pool.splice(i, 1)[0]);
    }
  }
  const ts = (m?: PromptMessage) => {
    const t = m?.created_at ? Date.parse(m.created_at) : NaN;
    return Number.isFinite(t) ? t : null;
  };
  units.forEach((unit, i) => {
    const prev = units[i - 1];
    const next = units[i + 1];
    unit.hasNextPrompt = !!next;
    const prevEnd = prev ? ts(prev.assistantMessages[
      prev.assistantMessages.length - 1]) : null;
    const start = ts(unit.userMessage);
    if (prevEnd != null && start != null && start >= prevEnd) {
      unit.humanGapBeforeMs = start - prevEnd;
    }
    const end = ts(unit.assistantMessages[
      unit.assistantMessages.length - 1]);
    const nextStart = next ? ts(next.userMessage) : null;
    if (end != null && nextStart != null && nextStart >= end) {
      unit.humanGapAfterMs = nextStart - end;
    }
  });
  return units;
}

/** Prompt/reasoning/final anchors for a unit (primary persisted id +
 *  live-runtime fallback by role/part ordinal). */
export function promptAnchors(unit?: PromptUnit | null): string[] {
  if (!unit?.userMessage) return [];
  return [messageAnchor(unit.userMessage)!,
    `message-role:user:${unit.userOrdinal}`];
}
export function reasoningAnchors(parts: any[]): string[] {
  return parts.flatMap((part) => [
    partAnchor(part),
    part.__reasoningOrdinal != null
      ? `part-role:reasoning:${part.__reasoningOrdinal}` : null,
  ].filter((x): x is string => !!x));
}
export function textAnchors(part: any, unit?: PromptUnit | null): string[] {
  const out = [partAnchor(part),
    part?.__textOrdinal != null ? `part-role:text:${part.__textOrdinal}` : null,
  ].filter((x): x is string => !!x);
  const msg = unit?.assistantMessages.find((m) => m.id === part?.__messageId)
    ?? unit?.assistantMessages[unit.assistantMessages.length - 1];
  if (msg) {
    out.push(messageAnchor(msg)!);
    if (unit) {
      const ord = unit.assistantOrdinal
        + Math.max(0, unit.assistantMessages.indexOf(msg));
      out.push(`message-role:assistant:${ord}`);
    }
  }
  return [...new Set(out)];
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
  /** D4: host git-status when available (preferred over derived
   *  branch/HEAD/dirty); gitSource says which one the token shows. */
  gitSource: "git-status" | "derived";
  dirty?: boolean;
  staged?: number; unstaged?: number; untracked?: number;
  conflicted?: number; gitCheckedAt?: string;
}

/** Worktree state as one colored token; commits are token versions in
 *  its provenance, not separate places. Branch/HEAD/dirty prefer the
 *  D4 host git-status endpoint; history-derived parsing (tool
 *  titles/results) is the fallback when it is absent/non-git. */
export function deriveWorktreeToken(
  tools: any[], opts: ProjectionOptions = {},
): WorktreeToken {
  const wt: WorktreeToken = {
    root: opts.workspaceRoot, name: opts.workspaceName,
    branch: opts.branch, version: 0, dirtyWrites: 0, writes: [], commits: [],
    gitSource: "derived",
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
  const gs = opts.gitStatus;
  if (gs?.is_git) {
    // Host truth wins for branch/HEAD/dirty; derived version/writes/
    // commits stay as projection provenance.
    wt.gitSource = "git-status";
    if (gs.branch) wt.branch = gs.branch;
    if (gs.head) wt.head = gs.head;
    wt.dirty = !!gs.dirty;
    wt.staged = gs.staged; wt.unstaged = gs.unstaged;
    wt.untracked = gs.untracked; wt.conflicted = gs.conflicted;
    wt.gitCheckedAt = gs.checked_at;
  }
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
       `wt v${worktree.version}`,
       worktree.gitSource === "git-status"
         ? (worktree.dirty
             ? `dirty ${(worktree.staged ?? 0) + (worktree.unstaged ?? 0) + (worktree.untracked ?? 0) + (worktree.conflicted ?? 0)}` : "clean")
         : null,
      ].filter(Boolean).join(" · ")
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
              ...(worktree.gitSource === "git-status"
                ? [`git status: ${worktree.branch ?? "detached"} @ ${worktree.head?.slice(0, 7) ?? "?"}`
                   + ` · staged ${worktree.staged ?? 0} unstaged ${worktree.unstaged ?? 0}`
                   + ` untracked ${worktree.untracked ?? 0}`
                   + (worktree.gitCheckedAt ? ` · checked ${worktree.gitCheckedAt}` : "")]
                : ["branch/HEAD derived from history (no git-status)"]),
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

/** Ordered history segments of a prompt unit: reasoning / text /
 *  tool-call parts in stream order (data parts ride with tools).
 *  The last non-empty text segment is the final response. */
export interface HistorySegment {
  kind: "reasoning" | "text" | "tool" | "compaction" | "steer";
  part: any; final?: boolean;
}
export function historySegments(parts: any[]): HistorySegment[] {
  const segs: HistorySegment[] = [];
  for (const part of parts) {
    if (part?.type === "reasoning" && String(part.text ?? "").trim()) {
      segs.push({ kind: "reasoning", part });
    } else if (part?.type === "text" && String(part.text ?? "").trim()) {
      segs.push({ kind: "text", part });
    } else if (part?.type === "tool-call"
      && !String(part.toolName ?? "").startsWith("acp.")) {
      segs.push({ kind: "tool", part });
    } else if (part?.type === "data" && part.name === "raxor.compaction") {
      segs.push({ kind: "compaction", part });
    } else if (part?.type === "data" && part.name === "raxor.steer"
        && part.data?.applied !== false) {
      segs.push({ kind: "steer", part });
    }
  }
  for (let i = segs.length - 1; i >= 0; i--) {
    if (segs[i].kind === "text") { segs[i].final = true; break; }
  }
  return segs;
}

/** Causal batches: maximal consecutive tool segments between
 *  reasoning/text segments. A batch of >1 is annotated concurrent
 *  (AND-split fork from the preceding reasoning, AND-join into a
 *  result place feeding the next reasoning/response/final).
 *  Reliability: persisted part order is exact, so sequence and
 *  batch adjacency are reliable; that the agent truly executed
 *  them in parallel, or that the next reasoning causally used a
 *  given result, is inferred from adjacency — ACP parts carry no
 *  per-tool timestamps or dependency ids to prove either. */
export interface CausalBatch {
  index: number; segmentIndexes: number[]; parts: any[];
  concurrent: boolean;
}
export function deriveCausalBatches(parts: any[]): CausalBatch[] {
  return causalBatchesOf(historySegments(parts));
}
function causalBatchesOf(segments: HistorySegment[]): CausalBatch[] {
  const batches: CausalBatch[] = [];
  segments.forEach((seg, i) => {
    if (seg.kind !== "tool") return;
    const last = batches[batches.length - 1];
    if (last && last.segmentIndexes[last.segmentIndexes.length - 1] === i - 1) {
      last.segmentIndexes.push(i);
      last.parts.push(seg.part);
      last.concurrent = last.parts.length > 1;
    } else {
      batches.push({ index: batches.length, segmentIndexes: [i],
        parts: [seg.part], concurrent: false });
    }
  });
  return batches;
}

export const fmtGap = (ms?: number): string | null => {
  if (ms == null || !Number.isFinite(ms) || ms < 0) return null;
  if (ms < 1000) return `${Math.round(ms)}ms`;
  if (ms < 60_000) return `${(ms / 1000).toFixed(ms < 10_000 ? 1 : 0)}s`;
  if (ms < 3_600_000) return `${Math.round(ms / 60_000)}m`;
  return `${(ms / 3_600_000).toFixed(1)}h`;
};

/** Human-thinking transition between prompts: previous answer
 *  token + user intent -> human -> next prompt token. Approval /
 *  elicitation waits are already human (guard) transitions; this
 *  is the between-prompt gap. Duration is observed wall-clock
 *  (message timestamps), not proof the human spent it thinking. */
function humanTransition(
  id: string, inputs: string[], outputs: string[],
  gapMs: number | undefined, anchors: string[],
): NetTransition {
  const gap = fmtGap(gapMs);
  return {
    id, name: gap ? `Human thinking · ${gap}` : "Human thinking",
    class: "semantic", action: "human", inputs, outputs,
    assignee: "human",
    delay_ms: gapMs,
    description: "between-prompt human transition: previous answer "
      + "token is read by the human, who produces the next prompt"
      + (gap ? ` · observed gap ${gap} (message timestamps)` : "")
      + " · duration is wall-clock, not proven thinking time",
    detail: { anchors, count: 1 },
  };
}

/**
 * D5 subagent substitution transitions (hierarchical CPN,
 * observability only): each observed subagent is ONE substitution
 * transition standing for its whole child subnet. Its in/out port
 * places are fusion places fused with the parent context socket
 * place — the child reads the shared context (readonly fusion arc,
 * context version unchanged) and its result returns as provenance
 * append to the same context version (no observed write in the
 * parent parts, so no version bump; child tool calls that did
 * appear in parts already bumped separately). The subagent token
 * carries the `subagent` colour set (clean addition beyond
 * run/context/sources; web/external source places stay distinct
 * and tool-level only). Nested approvals raised by the child are
 * guard detail on the substitution, anchored to the task card.
 */
export function appendSubagentSubstitutions(
  places: NetPlace[], transitions: NetTransition[], arcs: NetArc[],
  contextPlace: string, subagents: SubagentInfo[] | undefined,
  approvals: any[], seqBase?: number,
): WfToken[] {
  const tokens: WfToken[] = [];
  const subs = normalizeSubagents(subagents ?? []);
  subs.forEach((sub, i) => {
    const safe = sub.sessionId.replace(/[^\w.-]+/g, "_");
    const tid = `sub:${safe}`;
    const portIn = `sub:${safe}:port-in`;
    const portOut = `sub:${safe}:port-out`;
    const title = sub.title ?? sub.sessionId;
    const status = sub.status ?? "working";
    const done = ["done", "completed", "complete"].includes(status);
    const failed = ["failed", "error", "cancelled"].includes(status);
    const anchors = [`subagent:${sub.sessionId}`];
    const nested = approvals.filter((a) => {
      try {
        const tj = typeof a?.target_json === "string"
          ? JSON.parse(a.target_json) : a?.target_json;
        return tj?.subagentSessionId === sub.sessionId;
      } catch { return false; }
    });
    places.push({
      id: portIn, name: "port in · context", color_set: "context",
      fusion: true, socket_for: tid, sublabel: "fusion socket",
      detail: { anchors, count: 1,
        provenance: [`fused with ${contextPlace} (shared context)`] },
    });
    places.push({
      id: portOut, name: "port out · result", color_set: "subagent",
      fusion: true, socket_for: tid, sublabel: status,
      detail: { anchors, count: 1,
        provenance: [`subagent ${title} · ${status}`,
          ...(sub.transcript ?? []).slice(-3)
            .map((t) => `${t.role ?? "assistant"}: ${String(t.text ?? "").slice(0, 120)}`)] },
    });
    transitions.push({
      id: tid,
      name: `Subagent: ${title}`.slice(0, 42),
      class: "semantic", action: "sub_workflow",
      sub_workflow: sub.sessionId,
      seq: seqBase != null ? seqBase + i : undefined,
      inputs: [portIn], outputs: [portOut],
      assignee: sub.model ?? "subagent",
      guard: nested.length
        ? `nested approval: ${nested.map((a) => a.capability ?? "tool").join(", ")}`
        : undefined,
      guard_detail: nested.length ? [
        ["nested approvals", String(nested.length)],
        ["decision", nested.map((a) =>
          `${a.status ?? "pending"}${a.scope ? ` (${a.scope})` : ""}`).join(", ")],
      ] : undefined,
      description: `substitution transition for subagent subnet `
        + `${sub.sessionId} (${status})`
        + `${sub.description ? ` · ${sub.description}` : ""}`
        + ` · port places fused with context socket ${contextPlace}`
        + ` · observability only, child subnet not executed here`
        + ` · transcript ${(sub.transcript ?? []).length} message(s)`,
      substitution: {
        sessionId: sub.sessionId, title, status,
        model: sub.model, description: sub.description,
        transcriptCount: (sub.transcript ?? []).length,
        fusionPlaces: [portIn, portOut], socketPlace: contextPlace,
      },
      detail: { anchors, approvals: nested, count: 1 },
    });
    arcs.push({ from: contextPlace, to: portIn, arc_kind: "fusion",
      label: "fusion socket · context (readonly)",
      detail: { anchors, bound: [["fusion", `${portIn} ≡ ${contextPlace}`],
        ["context", "version unchanged (readonly)"]] } });
    arcs.push({ from: portIn, to: tid, arc_kind: "fusion",
      label: "port in", detail: { anchors } });
    arcs.push({ from: tid, to: portOut, arc_kind: "produce",
      label: `OUT subagent result · ${status}`,
      detail: { anchors, bound: [["subagent", sub.sessionId],
        ["status", status]] } });
    arcs.push({ from: portOut, to: contextPlace, arc_kind: "fusion",
      label: "fusion · result → context provenance",
      detail: { anchors, bound: [["fusion", `${portOut} ≡ ${contextPlace}`],
        ["context", "provenance append, version unchanged"]] } });
    tokens.push({
      placeKey: done || failed ? portOut : portIn,
      state: failed ? "failed" : done ? "done" : "active",
      id: `subagent:${sub.sessionId}`,
      payload: { sessionId: sub.sessionId, title, status,
        transcript: (sub.transcript ?? []).length },
    });
  });
  return tokens;
}

export function buildToolNet(parts: any[], approvals: any[],
  opts: ProjectionOptions = {}):
  { net: Net; tokens: WfToken[] } | null {
  const unit = opts.promptUnit;
  const allSegments = historySegments(parts);
  const allTools = allSegments.filter((s) => s.kind === "tool")
    .map((s) => s.part);
  if (!allSegments.length && !unit?.userMessage) return null;
  // Detailed chain is bounded to the last 24 tool calls; prompt,
  // reasoning and final response always map (LI completeness).
  const keptTools = new Set(allTools.slice(-24));
  const segments = allSegments.filter((s) =>
    s.kind !== "tool" || keptTools.has(s.part));
  const tools = segments.filter((s) => s.kind === "tool").map((s) => s.part);
  const byTool = new Map<string, any>();
  for (const a of approvals) {
    if (a?.tool_call_id) byTool.set(String(a.tool_call_id), a);
  }
  const artifacts = artifactsByTool(parts);
  const places: NetPlace[] = [];
  const transitions: NetTransition[] = [];
  const arcs: NetArc[] = [];
  const sources = new Map<SourceKind, SourceAcc>();
  const worktree = deriveWorktreeToken(tools, opts);
  const accFor = (source: SourceKind) => {
    const acc = sources.get(source)
      ?? { parts: [], targets: [], artifacts: [] };
    sources.set(source, acc);
    return acc;
  };
  let version = 0;
  let cur = "ctx0";
  // Provenance appends (readonly incorporation, reasoning, response)
  // never bump version; writes snapshot it into the new place.
  const provenance: string[] = unit?.userMessage
    ? [`prompt: ${unit.label}`] : [];
  const incorporated: string[] = [];
  places.push({ id: cur, name: "context v0", color_set: "context",
    is_start: !unit?.userMessage,
    detail: { anchors: promptAnchors(unit), count: tools.length,
      versions: 0, provenance: [...provenance] } });
  // Initial prompt = start transition: user source place -> prompt
  // transition -> context v0 token.
  if (unit?.userMessage) {
    const acc = accFor("user");
    acc.targets.push(unit.label);
    let promptInput = "source:user";
    if (unit.index > 0 && !opts.suppressHumanStubs) {
      places.push({ id: "prev-answer", name: "prev answer",
        color_set: "answer", is_start: true,
        detail: { anchors: promptAnchors(unit), count: 1,
          provenance: ["previous prompt's final response"] } });
      places.push({ id: "prompt-ready", name: "prompt ready",
        color_set: "context" });
      transitions.push(humanTransition("human-before",
        ["prev-answer", "source:user"], ["prompt-ready"],
        unit.humanGapBeforeMs, promptAnchors(unit)));
      arcs.push({ from: "prev-answer", to: "human-before",
        label: "answer read", arc_kind: "human",
        detail: { anchors: promptAnchors(unit) } });
      arcs.push({ from: "source:user", to: "human-before",
        label: "intent", arc_kind: "human",
        detail: { anchors: promptAnchors(unit) } });
      arcs.push({ from: "human-before", to: "prompt-ready",
        label: "next prompt", arc_kind: "human",
        detail: { anchors: promptAnchors(unit) } });
      promptInput = "prompt-ready";
    }
    transitions.push({
      id: "prompt", name: `Prompt: ${unit.label}`.slice(0, 48),
      class: "semantic", action: "prompt", seq: 1,
      inputs: [promptInput], outputs: [cur],
      description: `initial prompt · ${(unit.userMessage.text ?? "").slice(0, 160)}`,
      detail: { anchors: promptAnchors(unit), count: 1 },
    });
    arcs.push({ from: promptInput, to: "prompt", label: "prompt",
      arc_kind: promptInput === "source:user" ? "readonly" : "human",
      detail: { anchors: promptAnchors(unit),
        bound: [["prompt", unit.label]] } });
    arcs.push({ from: "prompt", to: cur, label: "OUT context v0",
      arc_kind: "produce",
      detail: { anchors: promptAnchors(unit) } });
  }
  // Reasoning fan-out: plan arcs to every tool transition until the
  // next reasoning/text segment (token flow itself stays a chain).
  const toolTid = new Map<any, string>();
  segments.forEach((s, i) => {
    if (s.kind === "tool") toolTid.set(s.part, `tool${i}`);
  });
  let finalPlace: string | null = null;
  let finalPart: any = null;
  // Causal order: batches of consecutive tools; each batch joins
  // into a result place that causally feeds the next reasoning /
  // response / final transition (observed order, inferred cause).
  const batches = causalBatchesOf(segments);
  const batchOf = new Map<number, { batch: CausalBatch; lane: number }>();
  for (const b of batches) {
    b.segmentIndexes.forEach((si, lane) => batchOf.set(si, { batch: b, lane }));
  }
  let pendingResult: { place: string; batch: CausalBatch } | null = null;
  const causalArc = (toTid: string, anchors: string[]) => {
    if (!pendingResult) return;
    arcs.push({ from: pendingResult.place, to: toTid,
      label: pendingResult.batch.concurrent
        ? `result ∥ join → next (observed order)`
        : "result → next (observed order)",
      arc_kind: "causal",
      detail: { anchors,
        bound: [["batch", `#${pendingResult.batch.index + 1}`
          + (pendingResult.batch.concurrent
            ? ` ∥ ×${pendingResult.batch.parts.length} concurrent (inferred)`
            : " sequential")],
          ["causality", "observed order; inferred, not proven"]] } });
    pendingResult = null;
  };
  segments.forEach((seg, i) => {
    const part = seg.part;
    if (seg.kind === "reasoning") {
      // Reasoning appends plan provenance; version unchanged.
      provenance.push(`reasoning: ${String(part.text).slice(0, 80)}`);
      const tid = `reasoning${i}`;
      transitions.push({
        id: tid, name: "Reasoning", class: "semantic", action: "reasoning",
        seq: i + 2,
        inputs: [cur], outputs: [cur],
        description: `reasoning plans tools, provenance append `
          + `(context v${version} unchanged) · ${String(part.text).slice(0, 160)}`,
        detail: { anchors: reasoningAnchors([part]), count: 1 },
      });
      arcs.push({ from: cur, to: tid,
        label: `think · v${version} unchanged`, arc_kind: "read",
        detail: { anchors: reasoningAnchors([part]),
          bound: [["context", `v${version} unchanged`],
            ["provenance", "+plan"]] } });
      arcs.push({ from: tid, to: cur,
        label: `OUT context v${version} · provenance +plan`,
        arc_kind: "read",
        detail: { anchors: reasoningAnchors([part]) } });
      causalArc(tid, reasoningAnchors([part]));
      for (let j = i + 1; j < segments.length; j++) {
        if (segments[j].kind !== "tool") break;
        const tb = batchOf.get(j)?.batch;
        arcs.push({ from: tid, to: toolTid.get(segments[j].part)!,
          label: tb?.concurrent ? "plan ∥ fork" : "plan",
          arc_kind: tb?.concurrent ? "fork" : "plan",
          detail: { anchors: reasoningAnchors([part]),
            bound: [["plans", String(
              segments[j].part.args?.title ?? "tool call")]] } });
      }
      return;
    }
    if (seg.kind === "steer") {
      // Steer = mid-run user input: state-changing, so it bumps
      // the context version (unlike readonly provenance appends).
      const steerText = String(part.data?.text ?? "");
      version += 1;
      provenance.push(`steer v${version}: ${steerText.slice(0, 80)}`);
      accFor("user").targets.push(`steer: ${steerText.slice(0, 40)}`);
      const tid = `steer${i}`;
      const next = `ctx-steer${i}`;
      const anchors = [`message:${part.__messageId ?? ""}`];
      places.push({ id: next, name: `context v${version}`,
        color_set: "context",
        detail: { anchors, count: 1, versions: version,
          provenance: [...provenance] } });
      transitions.push({
        id: tid,
        name: `Steer: ${steerText}`.slice(0, 48),
        class: "semantic", action: "steer", seq: i + 2,
        inputs: [cur, "source:user"], outputs: [next],
        assignee: "human",
        description: `steering message injected at turn boundary`
          + `${part.data?.turn ? ` (turn ${part.data.turn})` : ""}`
          + ` · context v${version - 1} -> v${version}`
          + ` · ${steerText.slice(0, 160)}`,
        detail: { anchors, count: 1 },
      });
      arcs.push({ from: cur, to: tid,
        label: `steer · v${version - 1} -> v${version}`,
        arc_kind: "human",
        detail: { anchors,
          bound: [["context", `v${version - 1} -> v${version}`],
            ["steer", steerText.slice(0, 80)]] } });
      arcs.push({ from: "source:user", to: tid, label: "steering intent",
        arc_kind: "human", detail: { anchors } });
      arcs.push({ from: tid, to: next,
        label: `OUT context v${version}`, arc_kind: "produce",
        detail: { anchors } });
      causalArc(tid, anchors);
      cur = next;
      return;
    }
    if (seg.kind === "compaction") {
      // Compaction transforms context representation, not its
      // semantic version: provenance append, version unchanged.
      const detail = String(part.data?.detail ?? "context compacted");
      provenance.push(`compaction: ${detail}`);
      const tid = `compaction${i}`;
      const anchors = [`message:${part.__messageId ?? ""}`];
      transitions.push({
        id: tid, name: "Context compaction", class: "semantic",
        action: "compaction", seq: i + 2,
        inputs: [cur], outputs: [cur],
        description: `${detail} · method=${part.data?.method ?? "?"} · `
          + `context v${version} unchanged, structured summary in provenance`,
        detail: { anchors, count: 1,
          provenance: [String(part.data?.summary ?? detail).slice(0, 2000)] },
      });
      arcs.push({ from: cur, to: tid,
        label: `compact · v${version} unchanged`, arc_kind: "read",
        detail: { anchors, bound: [["context", `v${version} unchanged`],
          ["method", String(part.data?.method ?? "?")]] } });
      arcs.push({ from: tid, to: cur,
        label: `OUT context v${version} · provenance +summary`,
        arc_kind: "read", detail: { anchors } });
      causalArc(tid, anchors);
      return;
    }
    if (seg.kind === "text") {
      const anchors = textAnchors(part, unit);
      if (seg.final) {
        provenance.push("final response → answer token");
        finalPlace = "done";
        finalPart = part;
        places.push({ id: "done", name: "done · answer",
          color_set: "answer", is_end: true,
          detail: { anchors, count: 1,
            provenance: [String(part.text).slice(0, 160)] } });
        transitions.push({
          id: `final${i}`, name: "Final response", class: "semantic",
          action: "complete", seq: i + 2, inputs: [cur], outputs: ["done"],
          description: `complete token · ${String(part.text).slice(0, 160)}`,
          detail: { anchors, count: 1 },
        });
        arcs.push({ from: cur, to: `final${i}`, label: "complete",
          arc_kind: "consume", detail: { anchors } });
        arcs.push({ from: `final${i}`, to: "done", label: "OUT answer",
          arc_kind: "produce", detail: { anchors } });
        causalArc(`final${i}`, anchors);
        cur = "done";
      } else {
        provenance.push(`response: ${String(part.text).slice(0, 80)}`);
        transitions.push({
          id: `response${i}`, name: "Response", class: "semantic",
          action: "response", seq: i + 2, inputs: [cur], outputs: [cur],
          description: `intermediate response, provenance append `
            + `(context v${version} unchanged) · ${String(part.text).slice(0, 160)}`,
          detail: { anchors, count: 1 },
        });
        arcs.push({ from: cur, to: `response${i}`,
          label: `respond · v${version} unchanged`, arc_kind: "read",
          detail: { anchors,
            bound: [["context", `v${version} unchanged`]] } });
        arcs.push({ from: `response${i}`, to: cur,
          label: `OUT context v${version} · provenance +response`,
          arc_kind: "read", detail: { anchors } });
        causalArc(`response${i}`, anchors);
      }
      return;
    }
    // Tool segment (existing mapping, unchanged semantics).
    const p = part;
    const args = p.args ?? {};
    const title = String(args.title ?? p.toolName ?? "Tool call");
    const kind = String(args.kind ?? "other");
    const cls = classifyToolCall(kind, title);
    const { source, target } = classifyToolSource(p, opts);
    const acc = accFor(source);
    acc.parts.push(p);
    if (target) acc.targets.push(target);
    acc.artifacts.push(...(artifacts.get(String(p.toolCallId ?? "")) ?? []));
    const status = String(args.status ?? (p.isError ? "failed" : "completed"));
    const approval = byTool.get(String(p.toolCallId ?? ""));
    let input = cur;
    if (approval) {
      const gid = `guard${i}`;
      const approved = `approved${i}`;
      const atarget = approvalTarget(approval);
      places.push({ id: approved, name: "guard ✓", color_set: "context" });
      transitions.push({
        id: gid, name: `approve: ${approval.capability ?? "tool"}`,
        class: "semantic", action: "hitl", seq: i + 2,
        inputs: [cur], outputs: [approved],
        assignee: approval.decided_by ?? "human",
        guard: `human evaluates: ${approval.capability ?? "?"}`
          + (atarget ? ` on ${atarget}` : ""),
        guard_detail: [
          ["predicate", `${approval.capability ?? "?"}${atarget ? ` on ${atarget}` : ""}`],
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
    // LI correction: readonly (enrich/observe) returns to the SAME
    // context place/version (test-arc pair); enrichment is a
    // provenance append. Only transform/side-effect writes bump.
    const readonly = READONLY_CLASSES.includes(cls);
    const bump = !readonly;
    if (cls === "enrich-context") {
      const inc = target || title;
      incorporated.push(inc);
      provenance.push(`incorporated: ${inc}`);
    } else if (cls === "observe") {
      provenance.push(`inspected: ${target || title}`);
    }
    if (bump) {
      version += 1;
      provenance.push(`write v${version}: ${target || title}`);
    }
    const next = bump ? `ctx${i + 1}` : cur;
    if (bump) {
      places.push({
        id: next, name: `context v${version}`, color_set: "context",
        detail: { versions: version, provenance: [...provenance] },
      });
    }
    const tid = toolTid.get(p)!;
    const tb = batchOf.get(i);
    transitions.push({
      id: tid, name: title.slice(0, 42), class: "semantic", action: "tool",
      seq: i + 2, batch: tb?.batch.index, concurrent: tb?.batch.concurrent,
      lane: tb?.lane,
      tool_class: cls, source, inputs: [input], outputs: [next],
      description: `${cls} · source=${SOURCE_LABEL[source]}`
        + `${target ? ` · ${target}` : ""} · ACP kind=${kind} · status=${status}`
        + (tb ? ` · batch #${tb.batch.index + 1}`
          + (tb.batch.concurrent
            ? ` ∥ concurrent lane ${tb.lane + 1}/${tb.batch.parts.length} (inferred)`
            : " sequential") : "")
        + (readonly
          ? ` · readonly: context v${version} unchanged, `
            + (cls === "observe" ? "inspected only"
              : "source incorporated into provenance")
          : ` · write: context v${version - 1}→v${version}`),
      guard: cls === "side-effect"
        ? "side effect: capability policy / HITL guard applies" : undefined,
      error_place: status === "failed" ? "tool_failed" : undefined,
      detail: {
        parts: [p], count: 1,
        artifacts: artifacts.get(String(p.toolCallId ?? "")) ?? [],
        approvals: approval ? [approval] : [],
      },
    });
    arcs.push({
      from: input, to: tid, arc_kind: CLASS_ARC[cls].kind,
      label: readonly
        ? `${CLASS_ARC[cls].label} · v${version} unchanged`
        : `${CLASS_ARC[cls].label} v${version - 1}→v${version}`,
      detail: { anchors: anchorsForDetail({ parts: [p] }),
        bound: [["context", readonly
          ? `v${version} unchanged (readonly)`
          : `v${version - 1}→v${version} (write)`],
          ...(cls === "enrich-context"
            ? [["incorporated", target || title] as [string, string]] : [])] },
    });
    arcs.push({ from: tid, to: next,
      label: readonly
        ? `OUT context v${version} · `
          + (cls === "observe" ? "inspected" : "provenance +source")
        : `OUT context v${version}`,
      arc_kind: readonly ? "read" : "produce",
      detail: { anchors: anchorsForDetail({ parts: [p] }) } });
    if (READONLY_CLASSES.includes(cls)) {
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
    if (tb && tb.lane === tb.batch.parts.length - 1) {
      const rp = `result${tb.batch.index}`;
      places.push({ id: rp,
        name: tb.batch.concurrent
          ? `result ∥×${tb.batch.parts.length}` : "result",
        color_set: "result",
        detail: { anchors: anchorsForDetail({ parts: tb.batch.parts }),
          count: tb.batch.parts.length,
          provenance: [`batch #${tb.batch.index + 1}`
            + (tb.batch.concurrent
              ? " concurrent fork/join (inferred from adjacency)"
              : " sequential")] } });
      for (const si of tb.batch.segmentIndexes) {
        arcs.push({ from: toolTid.get(segments[si].part)!, to: rp,
          label: tb.batch.concurrent ? "result ∥ join" : "result",
          arc_kind: tb.batch.concurrent ? "join" : "causal",
          detail: { anchors: anchorsForDetail(
            { parts: [segments[si].part] }) } });
      }
      pendingResult = { place: rp, batch: tb.batch };
    }
  });
  if (unit?.hasNextPrompt && !opts.suppressHumanStubs) {
    const from = finalPlace ?? cur;
    places.push({ id: "next-prompt", name: "next prompt …",
      color_set: "context", is_end: true,
      detail: { anchors: promptAnchors(unit), count: 1,
        provenance: ["next user prompt (outside this subnet)"] } });
    transitions.push(humanTransition("human-after",
      [from], ["next-prompt"], unit.humanGapAfterMs,
      promptAnchors(unit)));
    arcs.push({ from, to: "human-after", label: "answer read",
      arc_kind: "human", detail: { anchors: promptAnchors(unit) } });
    arcs.push({ from: "human-after", to: "next-prompt",
      label: "next prompt", arc_kind: "human",
      detail: { anchors: promptAnchors(unit) } });
  }
  // Refresh the terminal context place with full provenance (readonly
  // appends after the last write live here, version unchanged).
  {
    const ctxPlace = [...places].reverse()
      .find((pl) => pl.color_set === "context" && pl.id.startsWith("ctx"));
    if (ctxPlace) {
      ctxPlace.detail = { ...ctxPlace.detail, versions: version,
        count: tools.length, provenance: [...provenance] };
      if (!finalPlace) ctxPlace.is_end = true;
    }
  }
  if (transitions.some((t) => t.error_place)) {
    places.push({ id: "tool_failed", name: "tool_failed", color_set: "context", is_end: true });
  }
  const anyFailed = tools.some((p) => p.isError || p.args?.status === "failed");
  // D5: subagent substitution transitions fused with the terminal
  // context socket (observability only).
  const socketPlace = [...places].reverse()
    .find((pl) => pl.color_set === "context" && pl.id.startsWith("ctx"))?.id
    ?? "ctx0";
  const subTokens = appendSubagentSubstitutions(
    places, transitions, arcs, socketPlace, opts.subagents, approvals,
    segments.length + 2);
  const sourceTokens: WfToken[] = [];
  for (const [source, acc] of sources) {
    const built = sourcePlace(source, acc, opts, worktree);
    if (source === "user" && unit) {
      built.place.detail = { ...built.place.detail,
        anchors: promptAnchors(unit), count: 1,
        provenance: [unit.label] };
      built.place.sublabel = unit.label.slice(0, 28);
    }
    places.push(built.place);
    sourceTokens.push(built.token);
  }
  return {
    net: {
      id: "tool-projection", revision: 1, places, transitions, arcs,
      color_sets: ["context", ...(finalPlace ? ["answer"] : []),
        ...(subTokens.length ? ["subagent"] : []),
        ...sources.keys()],
    },
    tokens: [{
      placeKey: finalPlace ?? cur,
      state: finalPlace ? "done" : anyFailed ? "failed" : "active",
      id: finalPlace ? "answer" : "context",
      payload: { version, writes: version, tools: tools.length,
        incorporated: [...incorporated],
        provenance: [...provenance],
        ...(finalPart ? { answer: String(finalPart.text).slice(0, 160) } : {}) },
    }, ...sourceTokens, ...subTokens],
  };
}

/**
 * Concise tool net (default): the diagram is an index over chat
 * history, not a second copy of it. Repeated tool transitions are
 * aggregated by class+kind+verb ("Read ×12 ENRICH-CONTEXT"), guard
 * transitions grouped, and the whole context version chain collapses
 * to ONE place ("context v0" when no writes, else "context
 * v0…v{n}" where n = state-changing writes only), plus prompt / aggregated
 * reasoning / final-response transitions. Node count is bounded
 * (<= 9 places incl. classified sources + done/failed, and
 * <= 2*MAX_CONCISE_GROUPS + 4 transitions) regardless of
 * history length; detail panes render the grouped history items with
 * the same assistant-ui elements as chat. Detailed mode = buildToolNet.
 */
export const MAX_CONCISE_GROUPS = 8;

interface ToolGroup {
  key: string; cls?: ToolClass; kind: string; verb: string;
  source?: SourceKind; targets: string[];
  parts: any[]; approvals: any[]; artifacts: any[];
  versionFrom: number; versionTo: number; failed: number;
  writes: number; incorporated: string[];
  firstSeg: number; seqs: number[]; batches: number[];
  concurrent: boolean;
}

export function buildConciseToolNet(parts: any[], approvals: any[],
  opts: ProjectionOptions = {}):
  { net: Net; tokens: WfToken[] } | null {
  const unit = opts.promptUnit;
  const segments = historySegments(parts);
  const tools = segments.filter((s) => s.kind === "tool").map((s) => s.part);
  const reasoningParts = segments.filter((s) => s.kind === "reasoning")
    .map((s) => s.part);
  const responseParts = segments.filter((s) => s.kind === "text" && !s.final)
    .map((s) => s.part);
  const finalPart = segments.find((s) => s.final)?.part ?? null;
  if (!segments.length && !unit?.userMessage) return null;
  const byTool = new Map<string, any>();
  for (const a of approvals) {
    if (a?.tool_call_id) byTool.set(String(a.tool_call_id), a);
  }
  const artifacts = artifactsByTool(parts);
  // VERSION = state-changing writes only (LI correction): prompt
  // initializes v0; readonly enrich/observe, reasoning, intermediate
  // response append provenance; final produces the answer token.
  // Only transform/side-effect tool writes bump the version.
  let version = 0;
  const incorporated: string[] = [];
  let groups: ToolGroup[] = [];
  const batches = causalBatchesOf(segments);
  const batchOf = new Map<number, CausalBatch>();
  for (const b of batches) for (const si of b.segmentIndexes) batchOf.set(si, b);
  segments.forEach((seg, segIdx) => {
    if (seg.kind !== "tool") return;
    const p = seg.part;
    const args = p.args ?? {};
    const title = String(args.title ?? p.toolName ?? "Tool call");
    const kind = String(args.kind ?? "other");
    const cls = classifyToolCall(kind, title);
    const { source, target } = classifyToolSource(p, opts);
    const verb = (title.match(/[A-Za-z]+/)?.[0] ?? "Tool")
      .replace(/^./, (c) => c.toUpperCase());
    const key = `${source}|${cls}|${kind}|${verb}`;
    const readonly = READONLY_CLASSES.includes(cls);
    const from = version;
    if (!readonly) version += 1;
    const approval = byTool.get(String(p.toolCallId ?? ""));
    const last = groups[groups.length - 1];
    const group: ToolGroup = last?.key === key ? last : {
      key, cls, kind, verb, source, targets: [],
      parts: [], approvals: [], artifacts: [],
      versionFrom: from, versionTo: version, failed: 0,
      writes: 0, incorporated: [],
      firstSeg: segIdx, seqs: [], batches: [], concurrent: false,
    };
    group.seqs.push(segIdx + 2);
    const tb = batchOf.get(segIdx);
    if (tb && !group.batches.includes(tb.index)) group.batches.push(tb.index);
    if (tb?.concurrent) group.concurrent = true;
    if (group !== last) groups.push(group);
    group.parts.push(p);
    if (target) group.targets.push(target);
    group.versionTo = version;
    if (!readonly) group.writes += 1;
    if (cls === "enrich-context") {
      const inc = target || title;
      group.incorporated.push(inc);
      incorporated.push(inc);
    }
    if (approval) group.approvals.push(approval);
    group.artifacts.push(...(artifacts.get(String(p.toolCallId ?? "")) ?? []));
    if (p.isError || args.status === "failed") group.failed += 1;
  });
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
      m.writes += g.writes;
      m.incorporated.push(...g.incorporated);
      m.versionFrom = Math.min(m.versionFrom, g.versionFrom);
      m.versionTo = Math.max(m.versionTo, g.versionTo);
      m.firstSeg = Math.min(m.firstSeg, g.firstSeg);
      m.seqs.push(...g.seqs);
      for (const b of g.batches) if (!m.batches.includes(b)) m.batches.push(b);
      m.concurrent = m.concurrent || g.concurrent;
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
      writes: rest.reduce((n, g) => n + g.writes, 0),
      incorporated: rest.flatMap((g) => g.incorporated),
      firstSeg: Math.min(...rest.map((g) => g.firstSeg)),
      seqs: rest.flatMap((g) => g.seqs),
      batches: [...new Set(rest.flatMap((g) => g.batches))],
      concurrent: rest.some((g) => g.concurrent),
    };
    groups = [...keep, other];
  }
  const anyFailed = groups.some((g) => g.failed > 0);
  const places: NetPlace[] = [{
    id: "context",
    name: version === 0 ? "context v0" : `context v0…v${version}`,
    sublabel: version === 0
      ? `${incorporated.length} incorporated · 0 writes`
      : `${version} write${version === 1 ? "" : "s"} · `
        + `${incorporated.length} incorporated`,
    color_set: "context",
    is_start: true, is_end: true,
    detail: {
      versions: version, count: tools.length,
      anchors: [...promptAnchors(unit), ...reasoningAnchors(reasoningParts),
        ...anchorsForDetail({ parts: tools, approvals }),
        ...(finalPart ? textAnchors(finalPart, unit) : [])],
      provenance: [
        ...(unit?.userMessage ? [`prompt: ${unit.label}`] : []),
        ...(reasoningParts.length
          ? [`Reasoning ×${reasoningParts.length} (plan fan-out)`] : []),
        ...groups.map((g) =>
          `${g.verb} ×${g.parts.length} (${g.cls ?? "mixed"}) `
          + (g.cls && READONLY_CLASSES.includes(g.cls)
            ? `readonly · version unchanged`
              + (g.incorporated.length
                ? ` · incorporated: ${[...new Set(g.incorporated)]
                    .slice(0, 6).join(", ")}` : "")
            : `v${g.versionFrom}→v${g.versionTo} (${g.writes} writes)`)),
        ...(finalPart ? ["final response → answer token"] : []),
      ],
    },
  }];
  if (finalPart) {
    places.push({ id: "done", name: "done · answer", color_set: "answer",
      is_end: true,
      detail: { anchors: textAnchors(finalPart, unit), count: 1,
        provenance: [String(finalPart.text).slice(0, 160)] } });
  }
  if (anyFailed) {
    places.push({ id: "tool_failed", name: "tool_failed",
      color_set: "context", is_end: true });
  }
  // Classified source places: at most one per SourceKind (6).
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
    if (unit?.userMessage && !accs.has("user")) {
      accs.set("user", { parts: [], targets: [unit.label], artifacts: [] });
    }
    for (const [source, acc] of accs) {
      const built = sourcePlace(source, acc, opts, worktree);
      if (source === "user" && unit) {
        built.place.detail = { ...built.place.detail,
          anchors: promptAnchors(unit), count: 1,
          provenance: [unit.label] };
        built.place.sublabel = unit.label.slice(0, 28);
      }
      places.push(built.place);
      sourceTokens.push(built.token);
    }
  }
  const transitions: NetTransition[] = [];
  const arcs: NetArc[] = [];
  // Prompt start, aggregated reasoning (plan fan-out to tool groups),
  // aggregated intermediate response — concise index, same anchors.
  let promptInput = "source:user";
  if (unit?.userMessage && unit.index > 0 && !opts.suppressHumanStubs) {
    places.push({ id: "prev-answer", name: "prev answer",
      color_set: "answer", is_start: true,
      detail: { anchors: promptAnchors(unit), count: 1,
        provenance: ["previous prompt's final response"] } });
    places.push({ id: "prompt-ready", name: "prompt ready",
      color_set: "context" });
    transitions.push(humanTransition("human-before",
      ["prev-answer", "source:user"], ["prompt-ready"],
      unit.humanGapBeforeMs, promptAnchors(unit)));
    arcs.push({ from: "prev-answer", to: "human-before",
      label: "answer read", arc_kind: "human",
      detail: { anchors: promptAnchors(unit) } });
    arcs.push({ from: "source:user", to: "human-before",
      label: "intent", arc_kind: "human",
      detail: { anchors: promptAnchors(unit) } });
    arcs.push({ from: "human-before", to: "prompt-ready",
      label: "next prompt", arc_kind: "human",
      detail: { anchors: promptAnchors(unit) } });
    promptInput = "prompt-ready";
  }
  if (unit?.userMessage) {
    transitions.push({
      id: "prompt", name: `Prompt: ${unit.label}`.slice(0, 48),
      class: "semantic", action: "prompt", seq: 1,
      inputs: [promptInput], outputs: ["context"],
      description: `initial prompt · ${(unit.userMessage.text ?? "").slice(0, 160)}`,
      detail: { anchors: promptAnchors(unit), count: 1 },
    });
    arcs.push({ from: promptInput, to: "prompt", label: "prompt",
      arc_kind: promptInput === "source:user" ? "readonly" : "human",
      detail: { anchors: promptAnchors(unit),
        bound: [["prompt", unit.label]] } });
    arcs.push({ from: "prompt", to: "context", label: "OUT context v0",
      arc_kind: "produce", detail: { anchors: promptAnchors(unit) } });
  }
  if (reasoningParts.length) {
    const anchors = reasoningAnchors(reasoningParts);
    transitions.push({
      id: "reasoning",
      name: reasoningParts.length > 1
        ? `Reasoning ×${reasoningParts.length}` : "Reasoning",
      class: "semantic", action: "reasoning",
      seq: Math.min(...segments.map((sg, i) =>
        sg.kind === "reasoning" ? i + 2 : Infinity)),
      inputs: ["context"], outputs: ["context"],
      description: "reasoning appends plan provenance (context version "
        + "unchanged) and plans the tool transitions it fans out to; "
        + "tool results return via context/result arcs (observed "
        + "order, inferred causality)",
      detail: { anchors, count: reasoningParts.length },
    });
    arcs.push({ from: "context", to: "reasoning",
      label: "results inform reasoning (observed order)",
      arc_kind: "causal", detail: { anchors,
        bound: [["segments", String(reasoningParts.length)],
          ["context", "version unchanged (provenance +plan)"],
          ["causality", "observed order; inferred, not proven"]] } });
    arcs.push({ from: "reasoning", to: "context",
      label: "OUT context · provenance +plan",
      arc_kind: "read", detail: { anchors } });
  }
  if (responseParts.length) {
    const anchors = responseParts.flatMap((part) => textAnchors(part, unit));
    transitions.push({
      id: "response",
      name: responseParts.length > 1
        ? `Response ×${responseParts.length}` : "Response",
      class: "semantic", action: "response",
      inputs: ["context"], outputs: ["context"],
      description: "intermediate response segments append provenance (version unchanged)",
      detail: { anchors, count: responseParts.length },
    });
    arcs.push({ from: "context", to: "response",
      label: "respond · version unchanged",
      arc_kind: "read", detail: { anchors } });
    arcs.push({ from: "response", to: "context",
      label: "OUT context · provenance +response",
      arc_kind: "read", detail: { anchors } });
  }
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
      seq: Math.min(...g.seqs), concurrent: g.concurrent,
      inputs: ["context"], outputs: ["context"],
      description: `${g.cls ?? "mixed"}`
        + `${g.source ? ` · source=${SOURCE_LABEL[g.source]}` : ""}`
        + ` · ACP kind=${g.kind} · ${n} call${n === 1 ? "" : "s"}`
        + ` · order #${[...g.seqs].sort((a, b) => a - b).join(",#")}`
        + ` · batch ${g.batches.map((b) => `#${b + 1}`).join(",")}`
        + (g.concurrent ? " ∥ concurrent (inferred)" : " sequential")
        + (g.failed ? ` · ${g.failed} failed` : "")
        + (g.cls && READONLY_CLASSES.includes(g.cls)
          ? " · readonly: context version unchanged, "
            + (g.cls === "observe" ? "inspected only"
              : `${g.incorporated.length} source(s) incorporated `
                + "into provenance")
          : ` · ${g.writes} write(s): context `
            + `v${g.versionFrom}→v${g.versionTo}`),
      guard: g.cls === "side-effect"
        ? "side effect: capability policy / HITL guard applies" : undefined,
      error_place: g.failed ? "tool_failed" : undefined,
      detail: { parts: g.parts, approvals: g.approvals,
        artifacts: g.artifacts, count: n },
    });
    const gReadonly = !!g.cls && READONLY_CLASSES.includes(g.cls);
    arcs.push({
      from: "context", to: `tool${i}`,
      arc_kind: g.cls ? CLASS_ARC[g.cls].kind : "consume",
      label: g.cls
        ? gReadonly ? `${CLASS_ARC[g.cls].label} · version unchanged`
          : `${CLASS_ARC[g.cls].label} v${g.versionFrom}→v${g.versionTo}`
        : "tool",
      detail: { anchors: anchorsForDetail({ parts: g.parts }),
        bound: [["context", gReadonly
          ? "version unchanged (readonly)"
          : `v${g.versionFrom}→v${g.versionTo} (${g.writes} writes)`],
        ["calls", String(n)],
        ...(g.incorporated.length
          ? [["incorporated", [...new Set(g.incorporated)]
              .slice(0, 6).join(", ")] as [string, string]] : [])] },
    });
    arcs.push({ from: `tool${i}`, to: "context",
      arc_kind: g.concurrent ? "join" : "causal",
      label: (g.concurrent ? "result ∥ join → context · " : "result → context · ")
        + (gReadonly
          ? (g.cls === "observe" ? "inspected" : "provenance +sources")
          : `OUT context v${g.versionTo}`),
      detail: { anchors: anchorsForDetail({ parts: g.parts }),
        bound: [["context", gReadonly
          ? "same version (readonly)" : `v${g.versionTo}`]] } });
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
  if (reasoningParts.length) {
    const anchors = reasoningAnchors(reasoningParts);
    groups.forEach((g, i) => {
      arcs.push({ from: "reasoning", to: `tool${i}`,
        label: g.concurrent ? "plan ∥ fork" : "plan",
        arc_kind: g.concurrent ? "fork" : "plan",
        detail: { anchors,
          bound: [["plans", `${g.verb} ×${g.parts.length}`]] } });
    });
  }
  if (finalPart) {
    const anchors = textAnchors(finalPart, unit);
    transitions.push({
      id: "final", name: "Final response", class: "semantic",
      action: "complete",
      seq: segments.findIndex((sg) => sg.final) + 2,
      inputs: ["context"], outputs: ["done"],
      description: `complete token · ${String(finalPart.text).slice(0, 160)}`,
      detail: { anchors, count: 1 },
    });
    arcs.push({ from: "context", to: "final", label: "complete",
      arc_kind: "consume", detail: { anchors } });
    arcs.push({ from: "final", to: "done", label: "OUT answer",
      arc_kind: "produce", detail: { anchors } });
  }
  if (unit?.hasNextPrompt && !opts.suppressHumanStubs) {
    const from = finalPart ? "done" : "context";
    places.push({ id: "next-prompt", name: "next prompt …",
      color_set: "context", is_end: true,
      detail: { anchors: promptAnchors(unit), count: 1,
        provenance: ["next user prompt (outside this subnet)"] } });
    transitions.push(humanTransition("human-after",
      [from], ["next-prompt"], unit.humanGapAfterMs, promptAnchors(unit)));
    arcs.push({ from, to: "human-after", label: "answer read",
      arc_kind: "human", detail: { anchors: promptAnchors(unit) } });
    arcs.push({ from: "human-after", to: "next-prompt",
      label: "next prompt", arc_kind: "human",
      detail: { anchors: promptAnchors(unit) } });
  }
  // D5 substitution transitions fused with the collapsed context
  // socket (tool-level only; run-level nets stay source-free).
  const subTokens = appendSubagentSubstitutions(
    places, transitions, arcs, "context", opts.subagents, approvals);
  return {
    net: {
      id: "tool-projection-concise", revision: 1, places, transitions,
      arcs, hub: true, concise: true,
      color_sets: ["context", ...(finalPart ? ["answer"] : []),
        ...(subTokens.length ? ["subagent"] : []),
        ...places.filter((pl) => pl.source).map((pl) => pl.source!)],
    },
    tokens: [{
      placeKey: finalPart ? "done" : "context",
      state: finalPart ? "done" : anyFailed ? "failed" : "active",
      id: finalPart ? "answer" : "context",
      payload: { version, writes: version, tools: tools.length,
        incorporated: [...incorporated],
        ...(finalPart
          ? { answer: String(finalPart.text).slice(0, 160) } : {}) },
    }, ...sourceTokens, ...subTokens],
  };
}


/** Forest cap: latest N prompt subnets; older prompts remain
 *  reachable via the prompt filter dropdown (bounded node count). */
export const MAX_FOREST_PROMPTS = 6;

/** Merge per-prompt concise nets into one forest: subnets are
 *  id-prefixed, classified source places are shared (fusion places),
 *  context/done/prompt/reasoning/final stay per-prompt. */
export function buildForestToolNet(
  units: PromptUnit[], opts: ProjectionOptions = {},
): { net: Net; tokens: WfToken[] } | null {
  const shown = units.slice(-MAX_FOREST_PROMPTS);
  if (!shown.length) return null;
  const places: NetPlace[] = [];
  const transitions: NetTransition[] = [];
  const arcs: NetArc[] = [];
  const tokens: WfToken[] = [];
  const seenSources = new Set<string>();
  const subnets: { id: string; label: string }[] = [];
  for (const unit of shown) {
    // D5: folded subagent state is conversation-latest with no run
    // linkage; attach substitution transitions to the latest shown
    // prompt subnet only.
    const built = buildConciseToolNet(unit.parts, unit.approvals,
      { ...opts, promptUnit: unit, suppressHumanStubs: true,
        subagents: unit === shown[shown.length - 1]
          ? opts.subagents : undefined });
    if (!built) continue;
    const prefix = `u${unit.index}:`;
    const subnet = `prompt-${unit.index}`;
    subnets.push({ id: subnet, label: `#${unit.index + 1} ${unit.label}` });
    const mapId = (id: string) =>
      id.startsWith("source:") ? id : `${prefix}${id}`;
    for (const pl of built.net.places) {
      if (pl.source) {
        if (seenSources.has(pl.id)) continue;
        seenSources.add(pl.id);
        places.push(pl);
      } else {
        places.push({ ...pl, id: mapId(pl.id), subnet });
      }
    }
    for (const tr of built.net.transitions) {
      transitions.push({ ...tr, id: mapId(tr.id), subnet,
        inputs: tr.inputs.map(mapId), outputs: tr.outputs.map(mapId),
        error_place: tr.error_place ? mapId(tr.error_place) : undefined });
    }
    for (const arc of built.net.arcs ?? []) {
      arcs.push({ ...arc, from: mapId(arc.from), to: mapId(arc.to) });
    }
    for (const tok of built.tokens) {
      if (tok.placeKey.startsWith("source:")) {
        if (!tokens.some((x) => x.placeKey === tok.placeKey)) tokens.push(tok);
      } else {
        tokens.push({ ...tok, placeKey: mapId(tok.placeKey) });
      }
    }
  }
  if (!subnets.length) return null;
  // Inter-prompt Human-thinking links: prev done -> human ->
  // prompt-ready -> next Prompt (answer read + user intent).
  for (let i = 1; i < shown.length; i++) {
    const prev = shown[i - 1];
    const unit = shown[i];
    if (unit.index !== prev.index + 1) continue;
    const prevDone = `u${prev.index}:done`;
    const nextPrompt = `u${unit.index}:prompt`;
    if (!places.some((pl) => pl.id === prevDone)
      || !transitions.some((t) => t.id === nextPrompt)) continue;
    const ready = `u${unit.index}:prompt-ready`;
    const human = `u${unit.index}:human-before`;
    places.push({ id: ready, name: "prompt ready", color_set: "context",
      subnet: `prompt-${unit.index}` });
    transitions.push({ ...humanTransition(human,
      [prevDone, "source:user"], [ready], unit.humanGapBeforeMs,
      promptAnchors(unit)), subnet: `prompt-${unit.index}` });
    // Rewire next prompt input from shared user source to ready.
    for (let j = arcs.length - 1; j >= 0; j--) {
      if (arcs[j].from === "source:user" && arcs[j].to === nextPrompt) {
        arcs.splice(j, 1);
      }
    }
    const pt = transitions.find((t) => t.id === nextPrompt)!;
    pt.inputs = [ready];
    arcs.push({ from: prevDone, to: human, label: "answer read",
      arc_kind: "human", detail: { anchors: promptAnchors(unit) } });
    arcs.push({ from: "source:user", to: human, label: "intent",
      arc_kind: "human", detail: { anchors: promptAnchors(unit) } });
    arcs.push({ from: human, to: ready, label: "next prompt",
      arc_kind: "human", detail: { anchors: promptAnchors(unit) } });
    arcs.push({ from: ready, to: nextPrompt, label: "prompt",
      arc_kind: "human", detail: { anchors: promptAnchors(unit),
        bound: [["prompt", unit.label]] } });
  }
  return {
    net: {
      id: "tool-projection-forest", revision: 1, places, transitions, arcs,
      hub: true, concise: true, forest: true, subnets,
      forestNote: units.length > shown.length
        ? `latest ${shown.length} of ${units.length} prompts`
        : `${shown.length} prompt${shown.length === 1 ? "" : "s"}`,
      color_sets: [...new Set(places.map((pl) =>
        pl.source ?? pl.color_set ?? "context"))],
    },
    tokens,
  };
}

/** Annotate a server run-projection net with the prompt unit it
 *  answers, so prompt/complete/approval nodes click through to the
 *  exact history elements (not just the latest slice). */
export function annotateRunNet(net: Net, unit?: PromptUnit | null): Net {
  if (!unit) return net;
  const tools = unit.parts.filter((part) => part?.type === "tool-call");
  const reasoning = unit.parts.filter((part) => part?.type === "reasoning");
  const final = [...unit.parts].reverse()
    .find((part) => part?.type === "text" && String(part.text ?? "").trim());
  const byId: Record<string, string[]> = {
    input: promptAnchors(unit),
    prompt: [...promptAnchors(unit), ...reasoningAnchors(reasoning)],
    approval: anchorsForDetail({ approvals: unit.approvals }),
    waiting_approval: anchorsForDetail({ approvals: unit.approvals }),
    complete: final ? textAnchors(final, unit) : [],
    done: final ? textAnchors(final, unit) : [],
    fail: anchorsForDetail({ parts: tools.filter(
      (part) => part.isError || part.args?.status === "failed") }),
    failed: anchorsForDetail({ parts: tools.filter(
      (part) => part.isError || part.args?.status === "failed") }),
    running: anchorsForDetail({ parts: tools }),
  };
  const withAnchors = <T extends { id: string; detail?: NetDetail }>(x: T): T =>
    byId[x.id]?.length
      ? { ...x, detail: { ...x.detail, anchors: byId[x.id] } } : x;
  return { ...net,
    places: net.places.map(withAnchors),
    transitions: net.transitions.map(withAnchors) };
}

/** Forest of server run-projection nets (one subnet per prompt run).
 *  D5: source places and subagent substitution transitions are
 *  tool-level only — the run-level net deliberately gains neither
 *  (web/external stay distinct classified sources at tool level). */
export function mergeRunNets(
  entries: { net: Net; tokens: WfToken[]; enabled: string[];
    unit?: PromptUnit | null }[],
): { net: Net; tokens: WfToken[]; enabled: string[] } | null {
  const shown = entries.slice(-MAX_FOREST_PROMPTS);
  if (!shown.length) return null;
  if (shown.length === 1) {
    return { net: annotateRunNet(shown[0].net, shown[0].unit),
      tokens: shown[0].tokens, enabled: shown[0].enabled };
  }
  const places: NetPlace[] = [];
  const transitions: NetTransition[] = [];
  const arcs: NetArc[] = [];
  const tokens: WfToken[] = [];
  const enabled: string[] = [];
  const subnets: { id: string; label: string }[] = [];
  shown.forEach((entry, i) => {
    const unit = entry.unit;
    const idx = unit?.index ?? i;
    const prefix = `u${idx}:`;
    const subnet = `prompt-${idx}`;
    subnets.push({ id: subnet,
      label: `#${idx + 1} ${unit?.label ?? "run"}` });
    const net = annotateRunNet(entry.net, unit);
    const mapId = (id: string) => `${prefix}${id}`;
    for (const pl of net.places) {
      places.push({ ...pl, id: mapId(pl.id), subnet });
    }
    for (const tr of net.transitions) {
      transitions.push({ ...tr, id: mapId(tr.id), subnet,
        inputs: tr.inputs.map(mapId), outputs: tr.outputs.map(mapId),
        error_place: tr.error_place ? mapId(tr.error_place) : undefined });
    }
    const rawArcs: NetArc[] = net.arcs?.length ? net.arcs
      : net.transitions.flatMap((tr) => [
        ...tr.inputs.map((input) => ({ from: input, to: tr.id })),
        ...tr.outputs.map((output) => ({ from: tr.id, to: output })),
        ...(tr.error_place
          ? [{ from: tr.id, to: tr.error_place, label: "error",
              is_error: true }] : []),
      ]);
    for (const arc of rawArcs) {
      arcs.push({ ...arc, from: mapId(arc.from), to: mapId(arc.to) });
    }
    for (const tok of entry.tokens) {
      tokens.push({ ...tok, placeKey: mapId(tok.placeKey) });
    }
    enabled.push(...entry.enabled.map(mapId));
  });
  for (let i = 1; i < shown.length; i++) {
    const prevIdx = shown[i - 1].unit?.index ?? i - 1;
    const idx = shown[i].unit?.index ?? i;
    const prevDone = `u${prevIdx}:done`;
    const nextPrompt = `u${idx}:prompt`;
    if (!places.some((pl) => pl.id === prevDone)
      || !transitions.some((t) => t.id === nextPrompt)) continue;
    const ready = `u${idx}:prompt-ready`;
    const human = `u${idx}:human-before`;
    places.push({ id: ready, name: "prompt ready", color_set: "run",
      subnet: `prompt-${idx}` });
    transitions.push({ ...humanTransition(human, [prevDone], [ready],
      shown[i].unit?.humanGapBeforeMs,
      promptAnchors(shown[i].unit)), subnet: `prompt-${idx}` });
    const pt = transitions.find((t) => t.id === nextPrompt)!;
    pt.inputs = [...pt.inputs, ready];
    arcs.push({ from: prevDone, to: human, label: "answer read",
      arc_kind: "human",
      detail: { anchors: promptAnchors(shown[i].unit) } });
    arcs.push({ from: human, to: ready, label: "next prompt",
      arc_kind: "human",
      detail: { anchors: promptAnchors(shown[i].unit) } });
    arcs.push({ from: ready, to: nextPrompt, label: "prompt",
      arc_kind: "human",
      detail: { anchors: promptAnchors(shown[i].unit) } });
  }
  return {
    net: {
      id: "run-projection-forest", revision: 1, places, transitions, arcs,
      forest: true, subnets,
      forestNote: entries.length > shown.length
        ? `latest ${shown.length} of ${entries.length} prompts`
        : `${shown.length} prompts`,
      color_sets: ["run"],
    },
    tokens, enabled,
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
  source?: SourceKind; sublabel?: string; fusion?: boolean;
};
type TransitionData = {
  label: string; state: string; cls: string; action: string;
  enabled: boolean; transition: NetTransition;
  seq?: number; concurrent?: boolean; substitution?: boolean;
};

function PlaceNode({ data, selected }: NodeProps<Node<PlaceData>>) {
  const count = data.tokens.length;
  return (
    <div className={`rx-wf-place rx-wf-${data.state}`
        + `${data.source ? " rx-wf-source-place" : ""}`
        + `${data.fusion ? " rx-wf-fusion-place" : ""}`
        + `${selected ? " rx-wf-selected" : ""}`}
      data-node={`p:${data.label}`} data-state={data.state}
      data-source={data.source}
      data-fusion={data.fusion || undefined}
      role="img" aria-label={`${data.fusion ? "Fusion port place" : data.source ? "Source place" : "Place"} ${data.label}, ${data.state}, ${count} token${count === 1 ? "" : "s"}`}>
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
      + `${data.substitution ? " rx-wf-substitution" : ""}`
      + `${data.enabled ? " rx-wf-enabled" : ""}${selected ? " rx-wf-selected" : ""}`}
      data-node={`t:${data.label}`} data-state={data.state}
      data-substitution={data.substitution || undefined}
      role="img" aria-label={`${data.substitution ? "Substitution transition" : "Transition"} ${data.label}, ${data.action}, ${data.state}${data.enabled ? ", enabled" : ""}`}>
      <Handle type="target" position={Position.Left} className="rx-wf-handle" />
      {data.seq != null
        ? <span className="rx-wf-seq" aria-hidden>#{data.seq}</span> : null}
      {data.concurrent
        ? <span className="rx-wf-concurrent" aria-hidden>∥</span> : null}
      <span className="rx-wf-transition-label">{data.label}</span>
      <span className="rx-wf-transition-action">
        {data.substitution ? "substitution · subagent" : data.action}
      </span>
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
    && a.fusion === b.fusion && a.substitution === b.substitution
    && a.seq === b.seq && a.concurrent === b.concurrent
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
  if (t.seq != null) rows.push(["order", `#${t.seq} (observed stream order)`]);
  if (t.batch != null) rows.push(["batch",
    `#${t.batch + 1}${t.concurrent
      ? ` ∥ concurrent lane ${(t.lane ?? 0) + 1} (inferred)` : " sequential"}`]);
  if (t.tool_class) rows.push(["tool class", t.tool_class]);
  if (t.source) rows.push(["source", SOURCE_LABEL[t.source]]);
  if (t.description) rows.push(["description", t.description]);
  if (t.guard) rows.push(["guard", t.guard]);
  for (const [k, v] of t.guard_detail ?? []) rows.push([`guard.${k}`, v]);
  if (t.assignee) rows.push(["assignee (HITL)", t.assignee]);
  if (t.sub_workflow) rows.push(["sub-workflow", t.sub_workflow]);
  if (t.substitution) {
    rows.push(["substitution",
      `subagent ${t.substitution.sessionId} · ${t.substitution.status}`]);
    rows.push(["fusion places",
      `${t.substitution.fusionPlaces.join(", ")} ≡ socket ${t.substitution.socketPlace}`]);
    rows.push(["transcript", `${t.substitution.transcriptCount} message(s)`]);
  }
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

/** Resolve history anchors against embedded export history for
 *  imported-snapshot detail (chat may be deleted). */
export function embeddedDetailItems(
  anchors: string[],
  ctx?: { parts: any[]; approvals: any[]; messages?: any[];
    subagents?: any[] },
): { key: string; title: string; body: string }[] {
  const parts = ctx?.parts ?? [];
  const approvals = ctx?.approvals ?? [];
  const messages = ctx?.messages ?? [];
  const textOf = (v: any): string => {
    if (v == null) return "";
    if (typeof v === "string") return v;
    return String(v.text ?? v.content ?? JSON.stringify(v));
  };
  const out: { key: string; title: string; body: string }[] = [];
  const seen = new Set<string>();
  const push = (key: string, title: string, body: string) => {
    if (seen.has(key)) return;
    seen.add(key);
    out.push({ key, title, body: body.slice(0, 600) });
  };
  for (const anchor of anchors) {
    if (anchor.startsWith("message:")) {
      const m = messages.find((x: any) => `message:${x.id}` === anchor);
      if (m) push(anchor, `${m.role ?? "message"} message`
        + (m.created_at ? ` · ${m.created_at}` : ""), textOf(m.text ?? m));
    } else if (anchor.startsWith("message-role:")) {
      const [, role, ord] = anchor.split(":");
      const m = messages.filter((x: any) => x.role === role)[Number(ord)];
      if (m) push(anchor, `${role} message`, textOf(m.text ?? m));
    } else if (anchor.startsWith("tool:")) {
      const tc = anchor.split(":").pop();
      const part = parts.find((p: any) => toolAnchor(p) === anchor)
        ?? parts.find((p: any) => p?.type === "tool-call"
          && String(p.toolCallId ?? p.tool_call_id) === tc);
      if (part) {
        push(anchor, part.args?.title ?? part.toolName ?? "Tool call",
          [part.args?.kind, part.args?.status,
            textOf(part.result ?? part.output ?? part.args)]
            .filter(Boolean).join(" · "));
      }
    } else if (anchor.startsWith("approval:")) {
      const a = approvals.find((x: any) => approvalAnchor(x) === anchor);
      if (a) push(anchor, `Approval ${a.capability ?? ""}`.trim(),
        [a.status, a.scope, a.decided_by, a.decided_at]
          .filter(Boolean).join(" · "));
    } else if (anchor.startsWith("part:")) {
      const part = parts.find((p: any) => partAnchor(p) === anchor);
      if (part) push(anchor, part.type, textOf(part));
    } else if (anchor.startsWith("part-role:")) {
      const [, kind, ord] = anchor.split(":");
      const part = parts.filter((p: any) => p?.type === kind)[Number(ord)];
      if (part) push(anchor, kind, textOf(part));
    } else if (anchor.startsWith("subagent:")) {
      const sub = (ctx?.subagents ?? []).find((x: any) =>
        `subagent:${x.sessionId}` === anchor);
      if (sub) push(anchor,
        `Subagent ${sub.title ?? sub.sessionId} · ${sub.status ?? sub.state?.status ?? "working"}`,
        [sub.description,
          ...(sub.transcript ?? []).map((t: any) =>
            `${t.role ?? "assistant"}: ${t.text ?? ""}`)]
          .filter(Boolean).join("\n"));
    } else if (anchor.startsWith("artifact:")) {
      const part = parts.find((p: any) =>
        JSON.stringify(p).includes(anchor.slice("artifact:".length)));
      if (part) push(anchor, "Artifact", textOf(part.data ?? part));
    }
  }
  return out;
}

export function WorkflowDiagram({ net, tokens, mode, enabled = [], tall = false,
  detailContext, layoutKey, onDraggingChange,
  initialPositions, snapshot = false,
  onExport, onImportRequest, onImportFile }: {
  net: Net;
  tokens: WfToken[];
  mode: "petri" | "dag";
  enabled?: string[];
  tall?: boolean;
  /** Chat-history items for run-level detail (same elements as chat). */
  detailContext?: { parts: any[]; approvals: any[]; messages?: any[]; subagents?: any[] };
  /** Persistence scope for dragged positions (conversation + net +
   *  granularity + mode, supplied by WorkflowPanel). */
  layoutKey?: string;
  /** Drag start/stop, so the host can pause its live poll: a poll
   *  landing mid-drag must not rebuild the net under the pointer. */
  onDraggingChange?: (dragging: boolean) => void;
  /** Imported snapshot positions (win over auto-layout; locally
   *  dragged/persisted positions for the scope win over these). */
  initialPositions?: NodePositions;
  /** Imported read-only snapshot: click detail resolves against
   *  the embedded history list, not the (possibly deleted) chat. */
  snapshot?: boolean;
  /** Export button: host downloads self-contained JSON; receives
   *  the effective node positions currently rendered. */
  onExport?: (positions: NodePositions) => void;
  /** Import button: host opens its file picker. */
  onImportRequest?: () => void;
  /** Drag-dropped import file onto the diagram. */
  onImportFile?: (file: File) => void;
}) {
  const [hover, setHover] = useState<string>("");
  const [selected, setSelected] = useState<string>("");
  const [selectedEdge, setSelectedEdge] = useState<string>("");
  const dark = typeof document !== "undefined"
    && document.documentElement.dataset.theme === "dark";
  const scope = layoutKey ?? `net:${net.id}:${net.revision}:${mode}`;
  const initialPositionsRef = useRef(initialPositions);
  initialPositionsRef.current = initialPositions;
  const [overrides, setOverrides] = useState<NodePositions>(
    () => ({ ...(initialPositions ?? {}), ...loadNodePositions(scope) }));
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
    setOverrides({ ...(initialPositionsRef.current ?? {}),
      ...loadNodePositions(scope) });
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
              source: p.source, sublabel: p.sublabel, fusion: p.fusion,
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
            seq: t.seq, concurrent: t.concurrent,
            substitution: !!t.substitution,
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
          seq: t.seq, concurrent: t.concurrent,
          substitution: !!t.substitution,
        } satisfies TransitionData,
      }));
      rawEdges = [];
      if (net.concise) {
        // Aggregated transitions in history order (shared context
        // place would make a complete graph — not concise). Forest
        // subnets chain only within themselves.
        for (let i = 0; i + 1 < net.transitions.length; i++) {
          if (net.transitions[i].subnet !== net.transitions[i + 1].subnet) {
            continue;
          }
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
    let pos = layoutLayers(rawNodes, rawEdges);
    if (mode === "petri" && !net.hub && !net.forest
      && net.transitions.some((t) => t.seq != null)) {
      // Detailed causal layout: columns by observed order (concurrent
      // batch members share a column, stacked in parallel lanes),
      // places between the transitions they connect. Longest-path
      // layering over read/causal cycles snakes unreadably here.
      const colOf = new Map<string, number>();
      const keys = [...new Set(net.transitions.map((t) =>
        (t.seq ?? 0) - (t.concurrent ? (t.lane ?? 0) : 0)))].sort((a, b) => a - b);
      const colIndex = new Map(keys.map((k, i) => [k, i]));
      for (const t of net.transitions) {
        colOf.set(`t:${t.id}`,
          colIndex.get((t.seq ?? 0) - (t.concurrent ? (t.lane ?? 0) : 0)) ?? 0);
      }
      const COLS = 7;
      const xy = (col: number, lane = 0, dy = 0) => {
        const row = Math.floor(col / COLS);
        const c = row % 2 === 0 ? col % COLS : COLS - 1 - (col % COLS);
        return { x: c * 210, y: row * 300 + lane * 76 + dy };
      };
      pos = new Map();
      for (const t of net.transitions) {
        pos.set(`t:${t.id}`, xy(colOf.get(`t:${t.id}`) ?? 0,
          t.concurrent ? (t.lane ?? 0) - 1 : 0));
      }
      let srcSlot = 0;
      for (const pl of net.places) {
        if (pl.source) {
          pos.set(`p:${pl.id}`, { x: -260, y: srcSlot++ * 130 });
          continue;
        }
        const cols = net.transitions
          .filter((t) => t.inputs.includes(pl.id)
            || t.outputs.includes(pl.id))
          .map((t) => colOf.get(`t:${t.id}`) ?? 0);
        const col = cols.length
          ? Math.round(cols.reduce((a, b) => a + b, 0) / cols.length) : 0;
        const base = xy(col, 0, 120);
        pos.set(`p:${pl.id}`, { x: base.x + 20, y: base.y });
      }
    }
    if (net.forest && net.subnets?.length) {
      // Forest: one row per prompt subnet, shared source places in
      // the left column. Tool subnets are hub-shaped (context ->
      // stacked transitions -> done); run subnets keep their local
      // layered layout, offset per row.
      const subnetOf = new Map<string, string>();
      for (const pl of net.places) {
        if (pl.subnet) subnetOf.set(`p:${pl.id}`, pl.subnet);
      }
      for (const tr of net.transitions) {
        if (tr.subnet) subnetOf.set(`t:${tr.id}`, tr.subnet);
      }
      let rowY = 0;
      const rowCenters: number[] = [];
      for (const subnet of net.subnets) {
        const nodesHere = rawNodes.filter(
          (n) => subnetOf.get(n.id) === subnet.id);
        const ts = nodesHere.filter((n) => n.type === "transition");
        if (net.hub && mode === "petri") {
          const rowH = Math.max(240, ts.length * 88 + 32);
          ts.forEach((n, i) => pos.set(n.id, { x: 640, y: rowY + i * 88 }));
          for (const n of nodesHere) {
            if (n.type !== "place") continue;
            if ((n.data as PlaceData).fusion) {
              // Fusion port places sit between context socket and
              // their substitution transition row.
              const tid = n.id.replace(/^p:/, "t:")
                .replace(/:port-(in|out)$/, "");
              const idx = Math.max(0, ts.findIndex((t) => t.id === tid));
              pos.set(n.id, { x: 470,
                y: rowY + idx * 88 + (n.id.endsWith("port-out") ? 44 : -6) });
              continue;
            }
            const isDone = n.id.endsWith(":done")
              || n.id.endsWith(":tool_failed")
              || n.id.endsWith(":next-prompt");
            pos.set(n.id, { x: isDone ? 940
                : n.id.endsWith(":prev-answer") ? 150 : 320,
              y: rowY + rowH / 2 - 40
                + (n.id.endsWith(":tool_failed")
                  || n.id.endsWith(":next-prompt") ? 110 : 0)
                + (n.id.endsWith(":prompt-ready")
                  || n.id.endsWith(":prev-answer") ? 130 : 0) });
          }
          rowCenters.push(rowY + rowH / 2);
          rowY += rowH + 44;
        } else {
          const local = layoutLayers(nodesHere,
            rawEdges.filter((e) => subnetOf.get(e.from) === subnet.id
              && subnetOf.get(e.to) === subnet.id));
          const maxY = Math.max(0,
            ...[...local.values()].map((v) => v.y));
          for (const n of nodesHere) {
            const lp = local.get(n.id) ?? { x: 0, y: 0 };
            pos.set(n.id, { x: lp.x + (mode === "petri" ? 160 : 0),
              y: lp.y + rowY });
          }
          rowCenters.push(rowY + maxY / 2);
          rowY += maxY + 220;
        }
      }
      const midY = rowCenters.length
        ? rowCenters.reduce((a, b) => a + b, 0) / rowCenters.length : 0;
      const srcs = rawNodes.filter((n) => n.type === "place"
        && (n.data as PlaceData).source);
      srcs.forEach((n, i) => pos.set(n.id,
        { x: 0, y: midY + (i - (srcs.length - 1) / 2) * 118 - 44 }));
    } else if (net.hub && mode === "petri") {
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
        if (n.type === "place" && (n.data as PlaceData).fusion) {
          const tid = n.id.replace(/^p:/, "t:")
            .replace(/:port-(in|out)$/, "");
          const idx = Math.max(0, ts.findIndex((t) => t.id === tid));
          pos.set(n.id, { x: 470,
            y: idx * 104 + (n.id.endsWith("port-out") ? 52 : -8) });
        } else if (n.type === "place" && !(n.data as PlaceData).source) {
          pos.set(n.id, n.id === "p:tool_failed" || n.id === "p:next-prompt"
            ? { x: 940, y: midY + 110 }
            : n.id === "p:done" ? { x: 940, y: midY }
            : n.id === "p:prev-answer" ? { x: 150, y: midY + 130 }
            : n.id === "p:prompt-ready" ? { x: 320, y: midY + 130 }
            : { x: 320, y: midY });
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
        : e.arc?.arc_kind === "fusion" ? "rx-wf-edge-fusion"
        : e.arc?.arc_kind === "guard" ? "rx-wf-edge-guard"
        : e.arc?.arc_kind === "plan" ? "rx-wf-edge-plan"
        : e.arc?.arc_kind === "causal" ? "rx-wf-edge-causal"
        : e.arc?.arc_kind === "fork" ? "rx-wf-edge-fork"
        : e.arc?.arc_kind === "join" ? "rx-wf-edge-join"
        : e.arc?.arc_kind === "human" ? "rx-wf-edge-human" : "rx-wf-edge",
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

  // D5: nodes can arrive after first paint via poll (subagent
  // substitution + fusion ports). Refit only when the node SET
  // changes and the user has not dragged anything — otherwise new
  // nodes land off-pane/under the zoom controls, while a user's
  // viewport/layout is never disturbed.
  const flowInstanceRef = useRef<any>(null);
  const nodeSigRef = useRef<string>("");
  useEffect(() => {
    const sig = nodes.map((n) => n.id).sort().join("|");
    const prev = nodeSigRef.current;
    nodeSigRef.current = sig;
    if (prev && prev !== sig && !draggingRef.current
      && Object.keys(overridesRef.current).length === 0) {
      flowInstanceRef.current?.fitView(FIT_VIEW_OPTIONS);
    }
  }, [nodes]);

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
  const [snapshotDetail, setSnapshotDetail] = useState<
    { label: string; items: { key: string; title: string; body: string }[] }
    | null>(null);
  const navigate = (anchors: string[], label: string) => {
    if (snapshot) {
      // Conversation may be deleted: resolve against the history
      // embedded in the export and list it under the diagram.
      const items = embeddedDetailItems(anchors, detailContext);
      setSnapshotDetail({ label, items });
      setNavStatus(items.length
        ? `${label}: ${items.length} embedded history item`
          + `${items.length === 1 ? "" : "s"}`
        : `${label}: no embedded history item in this snapshot`);
      return;
    }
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
            ? <div>context token · v{place.detail.versions} ({place.detail.versions} state-changing writes; readonly/reasoning append provenance) · {place.detail.count ?? 0} tool calls</div>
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
        aria-label={`${mode} workflow diagram with ${nodes.length} nodes`}
        onDragOver={onImportFile ? (e) => e.preventDefault() : undefined}
        onDrop={onImportFile ? (e) => {
          e.preventDefault();
          const file = e.dataTransfer.files?.[0];
          if (file) onImportFile(file);
        } : undefined}>
        <ReactFlow
          key={flowEpoch}
          nodes={nodes} edges={edges} nodeTypes={nodeTypes}
          fitView fitViewOptions={FIT_VIEW_OPTIONS}
          onInit={(instance) => { flowInstanceRef.current = instance; }}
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
          {onExport || onImportRequest ? (
            <Controls position="top-right" showZoom={false}
              showFitView={false} showInteractive={false}>
              {onExport ? (
                <ControlButton className="rx-wf-export"
                  aria-label="Export diagram JSON"
                  title="Export diagram as self-contained JSON"
                  onClick={() => onExport(Object.fromEntries(
                    nodes.map((n) => [n.id, { ...n.position }])))} >
                  <Download size={14} />
                </ControlButton>
              ) : null}
              {onImportRequest ? (
                <ControlButton className="rx-wf-import"
                  aria-label="Import diagram JSON"
                  title="Import diagram JSON (or drop the file on the diagram)"
                  onClick={onImportRequest}>
                  <Upload size={14} />
                </ControlButton>
              ) : null}
            </Controls>
          ) : null}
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
        <span>○ place · ╌○ source (readonly) · ▭ transition · ▭▭ substitution (subagent, fusion ports) · #n observed order · ∥ concurrent batch (inferred) · result→reasoning causal arc · version = writes only · drag nodes · click scrolls history</span>
      </div>
      {navStatus ? (
        <div className="rx-wf-nav-status muted" role="status"
          data-slot="workflow-nav-status">{navStatus}</div>
      ) : null}
      {snapshot && snapshotDetail ? (
        <div className="rx-wf-imported-detail"
          data-slot="workflow-imported-detail">
          <div className="rx-wf-imported-detail-head">
            <strong>{snapshotDetail.label}</strong>
            <button type="button" className="rx-icon-btn"
              aria-label="Close imported detail"
              onClick={() => setSnapshotDetail(null)}>
              <X size={13} />
            </button>
          </div>
          {snapshotDetail.items.length
            ? snapshotDetail.items.map((item) => (
              <div key={item.key} className="rx-wf-imported-item">
                <div>{item.title}</div>
                {item.body ? <div className="muted">{item.body}</div> : null}
              </div>
            ))
            : <div className="muted">No embedded history item.</div>}
        </div>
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
  /** "latest" (default) | "all" (forest) | prompt unit id. */
  promptSelection: string;
}
export interface WorkflowPromptOption { value: string; label: string; }

/** Compact segmented toggles for the dialog title bar (left of the
 *  maximise/close buttons) so the diagram body wastes no rows on
 *  chrome. Labels stay short; full names ride aria-label/tooltip. */
export function WorkflowTitleControls({ view, onChange, prompts = [] }: {
  view: WorkflowViewState;
  onChange: (patch: Partial<WorkflowViewState>) => void;
  prompts?: WorkflowPromptOption[];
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
      <select className="rx-wf-prompt-select" aria-label="Prompt filter"
        title="Prompt filter: latest, all prompts (forest), or one prompt"
        value={view.promptSelection ?? "latest"}
        onChange={(e) => onChange({ promptSelection: e.target.value })}>
        <option value="latest">Latest prompt</option>
        <option value="all">All prompts (forest)</option>
        {prompts.map((o) => (
          <option key={o.value} value={o.value}>{o.label}</option>
        ))}
      </select>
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
  view: controlledView, onViewChange, onMetaChange,
  onPromptOptionsChange }: {
  rest: RestFn; conversationId: string; bare?: boolean;
  view?: WorkflowViewState;
  onViewChange?: (patch: Partial<WorkflowViewState>) => void;
  /** Net meta (mode · rev · color sets · enabled) for the host's
   *  dialog-title tooltip, replacing the old meta row. */
  onMetaChange?: (meta: string) => void;
  /** Prompt units for the host's title-bar filter dropdown. */
  onPromptOptionsChange?: (prompts: WorkflowPromptOption[]) => void;
}) {
  const [internalView, setInternalView] = useState<WorkflowViewState>({
    mode: "petri", granularity: "run",
    // Concise by default: aggregated index; Detailed expands the
    // full version chain (bounded to the last 24 tool calls).
    density: "concise",
    promptSelection: "latest",
  });
  const view = controlledView ?? internalView;
  const { mode, granularity, density } = view;
  const promptSelection = view.promptSelection ?? "latest";
  const patchView = useCallback((patch: Partial<WorkflowViewState>) => {
    if (patch.promptSelection != null) {
      try {
        localStorage.setItem(
          `rx-wf-prompt:${conversationId}`, patch.promptSelection);
      } catch { /* selection still applies for the session */ }
    }
    if (onViewChange) onViewChange(patch);
    else setInternalView((v) => ({ ...v, ...patch }));
  }, [onViewChange, conversationId]);
  // Restore persisted prompt selection per conversation (standalone
  // panel; controlled hosts do the same in RaxorChat).
  useEffect(() => {
    if (controlledView) return;
    try {
      const saved = localStorage.getItem(`rx-wf-prompt:${conversationId}`);
      if (saved) {
        setInternalView((v) => ({ ...v, promptSelection: saved }));
      }
    } catch { /* default latest */ }
  }, [conversationId, controlledView]);
  const [snaps, setSnaps] = useState<any[]>([]);
  const [toolData, setToolData] = useState<{
    parts: any[]; approvals: any[]; messages: any[];
    subagents: SubagentInfo[];
  }>({ parts: [], approvals: [], messages: [], subagents: [] });
  const [projOpts, setProjOpts] = useState<ProjectionOptions>({});
  // Imported self-contained snapshot (export/import JSON): renders
  // without the original conversation; live poll keeps running
  // underneath and Exit import returns to it.
  const [imported, setImported] = useState<PetriExport | null>(null);
  const [importError, setImportError] = useState("");
  const [exportStatus, setExportStatus] = useState("");
  const importInputRef = useRef<HTMLInputElement>(null);
  const importFile = useCallback(async (file: File) => {
    const result = parsePetriExport(await file.text());
    if (!result.ok) {
      setImportError(result.error);
      return;
    }
    setImportError("");
    setImported(result.value);
    patchView(result.value.view);
  }, [patchView]);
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
  const toolDataRef = useRef(toolData);
  toolDataRef.current = toolData;
  const sigRef = useRef({ tool: "", proj: "", snap: "" });
  useEffect(() => {
    sigRef.current = { tool: "", proj: "", snap: "" };
    let live = true;
    const apply = () => live && !draggingRef.current;
    const load = async () => {
      if (draggingRef.current) return;
      const cid = encodeURIComponent(conversationId);
      const [mr, ar, sr] = await Promise.all([
        rest(`/messages?conversation_id=${cid}`),
        rest(`/approvals?conversation_id=${cid}`),
        // D5: folded ACP state (subagents) lives on session rows.
        rest(`/sessions?conversation_id=${cid}`).catch(() => null),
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
            ? arr.map((part: any, i: number) => (
              { ...part, __messageId: r.id, __partIndex: i }))
            : [];
        });
        // Merge subagents across branch session rows (latest row
        // wins per session id); conversation-latest state only.
        const subMap: Record<string, any> = {};
        if (sr?.ok) {
          for (const row of items(await sr.json())) {
            const state = typeof row.state_json === "string"
              ? (() => { try { return JSON.parse(row.state_json); }
                  catch { return {}; } })()
              : row.state_json ?? {};
            const acp = state.acp ?? state;
            for (const [id, sub] of Object.entries(acp.subagents ?? {})) {
              subMap[id] = { ...(subMap[id] ?? {}), ...(sub as any) };
            }
            const latest = acp.subagentUpdate;
            if (latest?.sessionId) {
              subMap[latest.sessionId] = {
                ...(subMap[latest.sessionId] ?? {}), ...latest };
            }
          }
        }
        const nextTool = {
          subagents: normalizeSubagents(subMap),
          parts,
          messages: rows.map((r: any) => ({
            id: r.id, role: r.role, sequence: r.sequence,
            run_id: r.run_id, created_at: r.created_at,
            text: String((r.content_json ?? r.content)?.text ?? ""),
          })),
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
              `/worktrees/${conv.primary_worktree_id}`);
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
          // D4: prefer host git-status for branch/HEAD/dirty;
          // any failure leaves the derived projection as fallback.
          if (conv?.primary_workspace_id) {
            const q = conv.primary_worktree_id
              ? `?worktree_id=${encodeURIComponent(conv.primary_worktree_id)}`
              : "";
            const gr = await rest(
              `/workspaces/${conv.primary_workspace_id}/git-status${q}`)
              .catch(() => null);
            if (gr?.ok) opts = { ...opts, gitStatus: await gr.json() };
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
      // Runs list is newest-first; prompt units are chronological.
      // Selection maps to run(s): latest / forest (latest N) / the
      // run answering the selected prompt unit.
      const runs = items(await r.json())
        .filter((x: any) => x.workflow_id).reverse();
      let chosen = runs.slice(-1);
      if (promptSelection === "all") {
        chosen = runs.slice(-MAX_FOREST_PROMPTS);
      } else if (promptSelection !== "latest") {
        // Unit index from freshly fetched history (toolData state
        // may lag this load); runs align with prompts by order.
        const rows = toolDataRef.current.messages;
        const idx = derivePromptUnits(rows, [], [])
          .find((u) => u.id === promptSelection)?.index;
        if (idx != null && runs[idx]) chosen = [runs[idx]];
      }
      if (!chosen.length) {
        if (apply() && sigRef.current.snap !== "null") {
          sigRef.current.snap = "null";
          setSnaps([]);
        }
        return;
      }
      const fetched = await Promise.all(chosen.map(async (run: any) => {
        const s = await rest(`/workflows/${run.workflow_id}/snapshot`);
        return s.ok ? { ...(await s.json()), __runId: run.id } : null;
      }));
      const nextSnaps = fetched.filter(Boolean);
      const sig = JSON.stringify(nextSnaps);
      if (apply() && sig !== sigRef.current.snap) {
        sigRef.current.snap = sig;
        setSnaps(nextSnaps);
      }
    };
    void load();
    const t = setInterval(load, 4000);
    return () => { live = false; clearInterval(t); };
  }, [rest, conversationId, promptSelection]);

  const units = useMemo(
    () => derivePromptUnits(toolData.messages, toolData.parts,
      toolData.approvals),
    [toolData]);
  const promptOptions = useMemo<WorkflowPromptOption[]>(() =>
    units.map((u) => ({ value: u.id, label: `#${u.index + 1} ${u.label}` })),
  [units]);
  const promptOptionsRef = useRef("");
  useEffect(() => {
    const sig = JSON.stringify(promptOptions);
    if (promptOptionsRef.current !== sig) {
      promptOptionsRef.current = sig;
      onPromptOptionsChange?.(promptOptions);
    }
  }, [promptOptions, onPromptOptionsChange]);
  const selectedUnit = promptSelection === "latest"
    ? units[units.length - 1]
    : promptSelection === "all" ? null
    : units.find((u) => u.id === promptSelection) ?? units[units.length - 1];
  // Stale persisted selection (other conversation / deleted prompt)
  // resets to latest once history is known.
  useEffect(() => {
    if (!imported && units.length && promptSelection !== "latest"
      && promptSelection !== "all"
      && !units.some((u) => u.id === promptSelection)) {
      patchView({ promptSelection: "latest" });
    }
  }, [units, promptSelection, patchView, imported]);

  const runNet = useMemo(() => {
    const entries = snaps.map((snap: any, i: number) => {
      let net: Net | null = null;
      try {
        const g = snap?.revision?.graph_json;
        net = g ? (typeof g === "string" ? JSON.parse(g) : g) : null;
      } catch { net = null; }
      if (!net) return null;
      const placeKey = new Map<string, string>(
        (snap?.places ?? []).map((pl: any) => [pl.id, pl.place_key]));
      const unit = promptSelection === "all"
        ? units[units.length - snaps.length + i]
        : selectedUnit ?? undefined;
      return {
        net,
        tokens: (snap?.tokens ?? []).map((tok: any) => ({
          placeKey: placeKey.get(tok.place_id) ?? tok.place_id,
          state: tok.state ?? "active", id: tok.token_key,
          payload: tok.provenance_json,
          created_at: tok.created_at, updated_at: tok.updated_at,
        })) as WfToken[],
        enabled: (snap?.enabled_transitions ?? []) as string[],
        unit: unit ?? null,
      };
    }).filter(Boolean) as any[];
    return mergeRunNets(entries);
  }, [snaps, units, promptSelection, selectedUnit]);
  const toolNet = useMemo(() => {
    if (promptSelection === "all") {
      // Forest subnets are concise per prompt (bounded); Detailed
      // applies to a single selected/latest prompt.
      return buildForestToolNet(units,
        { ...projOpts, subagents: toolData.subagents });
    }
    if (!selectedUnit) return null;
    // D5: subagent state is conversation-latest (no run linkage);
    // only the latest prompt unit carries substitution transitions.
    const isLatest = selectedUnit === units[units.length - 1];
    const opts = { ...projOpts, promptUnit: selectedUnit,
      subagents: isLatest ? toolData.subagents : undefined };
    return density === "concise"
      ? buildConciseToolNet(selectedUnit.parts, selectedUnit.approvals, opts)
      : buildToolNet(selectedUnit.parts, selectedUnit.approvals, opts);
  }, [units, selectedUnit, promptSelection, density, projOpts, toolData.subagents]);
  const liveNet = granularity === "tool" ? toolNet?.net ?? null
    : runNet?.net ?? null;
  const shownNet = imported ? imported.net as Net : liveNet;
  const shownTokens = imported ? imported.tokens as WfToken[]
    : granularity === "tool"
      ? toolNet?.tokens ?? NO_TOKENS : runNet?.tokens ?? NO_TOKENS;
  const shownEnabled = imported ? imported.enabled
    : granularity === "tool"
      ? NO_ENABLED : runNet?.enabled ?? NO_ENABLED;
  // Dragged positions persist per conversation + prompt selection +
  // net + granularity (+ density at tool level) + Petri/DAG mode.
  // Imported snapshots get their own scope so dragging one never
  // moves the live conversation's nodes (and vice versa).
  const layoutKey = shownNet
    ? imported
      ? ["imported", imported.exportedAt, promptSelection, granularity,
        granularity === "tool" ? density : "run", mode,
        shownNet.id, shownNet.revision].join("|")
      : [conversationId, promptSelection, granularity,
        granularity === "tool" ? density : "run", mode,
        shownNet.id, shownNet.revision].join("|")
    : undefined;
  const importedPositions = imported
    && imported.view.mode === mode
    && imported.view.granularity === granularity
    && imported.view.density === density
    && imported.view.promptSelection === promptSelection
    ? imported.positions : undefined;

  const exportDiagram = useCallback((positions: NodePositions) => {
    if (!shownNet) return;
    const exp = buildPetriExport({
      title: imported?.title
        ?? (selectedUnit
          ? `#${selectedUnit.index + 1} ${selectedUnit.label}`
          : "RAXOR Petri net"),
      meta: imported?.meta,
      view: { mode, granularity, density, promptSelection },
      net: shownNet,
      tokens: shownTokens,
      enabled: shownEnabled,
      positions,
      history: imported ? imported.history : toolData,
      projection: imported?.projection ?? (projOpts as any),
    });
    const text = serializePetriExport(exp);
    const blob = new Blob([text], { type: "application/json" });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = `raxor-petri-${shownNet.id}-rev${shownNet.revision}.json`;
    a.click();
    window.setTimeout(() => URL.revokeObjectURL(url), 1000);
    // No clipboard copy: the export embeds the full history, so it
    // should not land on the clipboard (and from there into whatever
    // the user pastes next) as a side effect of downloading it.
    setExportStatus(`Exported ${exp.net.places.length} places, `
      + `${exp.net.transitions.length} transitions, `
      + `${exp.history.parts.length} history parts `
      + `(${Math.max(1, Math.round(text.length / 1024))} KB JSON).`);
  }, [shownNet, shownTokens, shownEnabled, imported, selectedUnit,
    mode, granularity, density, promptSelection, toolData, projOpts]);

  // Net meta for the dialog-title tooltip (was a wasted body row).
  const meta = shownNet
    ? (imported ? `Imported snapshot · ${imported.title} · ` : "")
      + `${mode === "petri" ? "Petri net" : "DAG"} · rev ${shownNet.revision}`
      + (shownNet.color_sets?.length
        ? ` · color sets: ${shownNet.color_sets.join(", ")}` : "")
      + (shownEnabled.length ? ` · enabled: ${shownEnabled.join(", ")}` : "")
      + (shownNet.forestNote ? ` · forest: ${shownNet.forestNote}` : "")
      + ` · prompt: ${promptSelection === "all" ? "all (forest)"
        : selectedUnit ? `#${selectedUnit.index + 1} ${selectedUnit.label}`
        : promptSelection}`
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
          <WorkflowTitleControls view={view} onChange={patchView} prompts={promptOptions} />
        </div>
      )}
      <input ref={importInputRef} type="file" accept=".json,application/json"
        aria-label="Import diagram JSON file" hidden
        onChange={(e) => {
          const file = e.target.files?.[0];
          e.target.value = "";
          if (file) void importFile(file);
        }} />
      <SectionTitle title="Projection" info={<span data-slot="workflow-kind-projection">
        Observability — Petri net inferred from conversation history;
        executable workflow runs live in Run workflow… when enabled.</span>} />
      {imported ? (
        <div className="rx-wf-import-banner" role="status"
          data-slot="workflow-import-banner">
          <span>Imported snapshot — conversation not attached
            {" · "}{imported.title}
            {" · exported "}{imported.exportedAt}</span>
          <button type="button" onClick={() => setImported(null)}>
            Exit import
          </button>
        </div>
      ) : null}
      {importError ? (
        <div className="rx-wf-import-error" role="alert"
          data-slot="workflow-import-error">
          <span>Import failed: {importError}</span>
          <button type="button" className="rx-icon-btn"
            aria-label="Dismiss import error"
            onClick={() => setImportError("")}>
            <X size={13} />
          </button>
        </div>
      ) : null}
      {exportStatus ? (
        <div className="rx-wf-export-status muted" role="status"
          data-slot="workflow-export-status">{exportStatus}</div>
      ) : null}
      {shownNet ? (
        <WorkflowDiagram key={imported ? layoutKey : "live"}
          net={shownNet} tokens={shownTokens} mode={mode}
          enabled={shownEnabled}
          detailContext={imported ? imported.history : toolData}
          layoutKey={layoutKey} onDraggingChange={onDraggingChange}
          initialPositions={importedPositions} snapshot={!!imported}
          onExport={exportDiagram}
          onImportRequest={() => importInputRef.current?.click()}
          onImportFile={(file) => void importFile(file)} />
      ) : (
        <div className="rx-wf-empty"
          onDragOver={(e) => e.preventDefault()}
          onDrop={(e) => {
            e.preventDefault();
            const file = e.dataTransfer.files?.[0];
            if (file) void importFile(file);
          }}>
          <p className="hint">{granularity === "tool"
            ? "No prompt yet — the tool-level net projects the prompt, "
              + "reasoning, tool parts and final response onto a "
              + "versioned context token."
            : "No workflow yet — send a message; each run "
              + "projects onto the canonical Petri net."}</p>
          <button type="button"
            onClick={() => importInputRef.current?.click()}>
            <Upload size={14} /> Import diagram JSON
          </button>
          <p className="hint">…or drop an exported diagram JSON here.</p>
        </div>
      )}
    </section>
  );
}
