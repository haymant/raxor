import React, { useEffect, useRef, useState } from "react";
import { AlertTriangle, Bot, Brain, Check, ChevronDown, Circle, Download, Eye, FileSearch, FileText, FolderInput, Globe, Info, ListTodo, Paperclip, PenLine, Search, ShieldAlert, Square, LoaderCircle, ShieldCheck, SlidersHorizontal, Terminal, ThumbsDown, Trash2, Wrench, X } from "lucide-react";
import { useAgUiState } from "@assistant-ui/react-ag-ui";
import {
  SelectionToolbarPrimitive,
  useAui,
  useAuiState,
} from "@assistant-ui/react";
import { CodeBlock, guessCodeLanguage } from "./highlight.js";
import { GenerativeView, SourcesView } from "./dataparts.js";
import { threadCharCount } from "./historyPage.js";
import { profileIcon } from "./profile.js";
import { ReasoningMarkdown } from "./math.js";

/**
 * RAXOR exploitation of assistant-ui /elements patterns (see
 * docs/ASSISTANT-UI-ELEMENTS.md). Hand-styled with --rx-* variables;
 * assistant-ui deps stay in this app, @raxor.ai/react stays headless.
 */

export type RestFn = (path: string, init?: RequestInit) => Promise<Response>;
/** REST access for inline step actions (background-process Stop). */
export const RestContext = React.createContext<RestFn | null>(null);

/** Parse a detached background-process result line. */
export function backgroundProcessInfo(text: string):
  { pid: number; url?: string; log?: string } | null {
  const m = text.match(/\[background process\] pid=(\d+) running log=(\S+)(?: url=(\S+))?/);
  if (!m) return null;
  return { pid: Number(m[1]), log: m[2], url: m[3] };
}

function BackgroundProcessBar({ text }: { text: string }) {
  const rest = React.useContext(RestContext);
  const info = backgroundProcessInfo(text);
  const [state, setState] = useState<"running" | "stopping" | "stopped" | "error">("running");
  if (!info) return null;
  const stop = async () => {
    if (!rest) return;
    setState("stopping");
    try {
      const r = await rest(`/background-processes/${info.pid}/kill`,
        { method: "POST", body: "{}" });
      setState(r.ok ? "stopped" : "error");
    } catch { setState("error"); }
  };
  return (
    <div className="rx-bg-process" data-slot="background-process"
      role="status">
      <span className={`rx-status-dot ${state === "running" ? "rx-status-dot-working" : ""}`}
        aria-hidden />
      <span>
        {state === "stopped" ? "Background process stopped"
          : state === "error" ? "Background process (stop failed — may have exited)"
          : "Background process running"}
        {" "}· pid {info.pid}
        {info.url ? <> · <a href={info.url} target="_blank"
          rel="noreferrer">{info.url}</a></> : null}
        {info.log ? <> · log <code>{info.log}</code></> : null}
      </span>
      {state === "running" || state === "stopping" ? (
        <button type="button" className="btn btn-ghost"
          disabled={state === "stopping" || !rest}
          aria-label={`Stop background process ${info.pid}`}
          onClick={(e) => { e.preventDefault(); void stop(); }}>
          <Square size={13} aria-hidden />
          {state === "stopping" ? "Stopping…" : "Stop"}
        </button>
      ) : null}
    </div>
  );
}

// ---------- B9 timestamps / day separators / timing ----------
export function daySeparatorLabel(d: Date, now = new Date()): string {
  const start = (x: Date) => new Date(x.getFullYear(), x.getMonth(), x.getDate()).getTime();
  const diff = Math.round((start(now) - start(d)) / 86400000);
  if (diff === 0) return "Today";
  if (diff === 1) return "Yesterday";
  return d.toLocaleDateString([], { weekday: "short", month: "short", day: "numeric",
    ...(d.getFullYear() !== now.getFullYear() ? { year: "numeric" } : {}) });
}
export function sameDay(a: Date, b: Date): boolean {
  return a.getFullYear() === b.getFullYear() && a.getMonth() === b.getMonth()
    && a.getDate() === b.getDate();
}
export function formatMessageTime(d: Date): string {
  return d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
}
export function formatElapsed(ms: number): string {
  if (ms < 1000) return `${Math.round(ms)}ms`;
  if (ms < 60000) return `${(ms / 1000).toFixed(ms < 10000 ? 1 : 0)}s`;
  return `${Math.floor(ms / 60000)}m ${Math.round((ms % 60000) / 1000)}s`;
}
const items = (d: any): any[] => (Array.isArray(d) ? d : (d?.items ?? []));

// ---------- tool use: code diff / terminal block ----------
export function looksLikeDiff(text: string): boolean {
  return /^diff --git /m.test(text) || (/^@@ /m.test(text) && /^[+-]/m.test(text));
}
export function DiffView({ text }: { text: string }) {
  // hljs diff grammar: addition/deletion/hunk token classes styled
  // in styles.css; plain fallback keeps the text readable.
  return (
    <div aria-label="Code diff">
      <CodeBlock code={text} language="diff" className="rx-diff" />
    </div>
  );
}
export function TerminalView({ text, status }: { text: string; status?: string }) {
  return (
    <div className="rx-terminal">
      <CodeBlock code={text} language="bash" className="rx-terminal-code" />
      {status ? <div className="rx-terminal-status">exit · {status}</div> : null}
    </div>
  );
}

/** Approval CUSTOM/data parts -> muted shield note in the timeline
 *  (auto-granted / requested / decided), never a spec-sheet card. */
export function ApprovalNote({ name, data }: { name?: string; data: any }) {
  const capability = data?.capability ? <code>{data.capability}</code> : null;
  const label = name === "raxor.approval.auto_granted"
    ? <>{capability} auto-granted by policy</>
    : name === "raxor.approval.decided"
      ? <>Approval {String(data?.decision ?? "decided").replace("_", " ")}
          {capability ? <> · {capability}</> : null}</>
      : <>Approval requested{capability ? <> · {capability}</> : null}</>;
  return (
    <div className="rx-approval-note" role="note"
      data-rx-anchor={data?.approvalId ? `approval:${data.approvalId}` : undefined}
      aria-label={`Approval note: ${name ?? ""}`}>
      <ShieldCheck size={13} aria-hidden />
      <span>{label}
        {data?.toolTitle ? <span className="muted"> · {data.toolTitle}</span> : null}
      </span>
    </div>
  );
}

// ---------- structured output: data table / spec sheet / chart ----------
export function DataPartView({ name, data }: { name?: string; data: any }) {
  if (String(name ?? "").startsWith("raxor.approval."))
    return <ApprovalNote name={name} data={data} />;
  // B8 citations (malformed -> SourcesView renders null, state-only).
  if (name === "raxor.sources") return <SourcesView data={data} />;
  if (name === "raxor.generative") return <GenerativeView data={data} />;
  // Unknown raxor.* parts are state-only, never spec-sheet cards.
  if (String(name ?? "").startsWith("raxor.")) return null;
  if (Array.isArray(data) && data.length && data.every((r) => r && typeof r === "object")) {
    const cols = [...new Set(data.flatMap((r) => Object.keys(r)))];
    return (
      <div className="rx-data-card">
        {name ? <div className="rx-data-title">{name}</div> : null}
        <table className="rx-table">
          <thead><tr>{cols.map((c) => <th key={c}>{c}</th>)}</tr></thead>
          <tbody>{data.map((r, i) => (
            <tr key={i}>{cols.map((c) => <td key={c}>{String(r[c] ?? "—")}</td>)}</tr>
          ))}</tbody>
        </table>
      </div>
    );
  }
  const series = Array.isArray(data) && data.every((n) => typeof n === "number") ? data
    : Array.isArray(data?.points) ? data.points : null;
  if (series?.length) {
    const max = Math.max(...series.map((n: number) => Math.abs(n)), 1);
    return (
      <div className="rx-data-card" role="img" aria-label={`${name ?? "chart"}: ${series.join(", ")}`}>
        {name ? <div className="rx-data-title">{name}</div> : null}
        <div className="rx-chart">
          {series.map((n: number, i: number) => (
            <span key={i} className={i === series.length - 1 ? "rx-bar rx-bar-last" : "rx-bar"}
              style={{ height: `${Math.max(4, (Math.abs(n) / max) * 100)}%` }} title={String(n)} />
          ))}
        </div>
      </div>
    );
  }
  if (data && typeof data === "object") {
    return (
      <div className="rx-data-card">
        {name ? <div className="rx-data-title">{name}</div> : null}
        <dl className="rx-spec">
          {Object.entries(data).map(([k, v]) => (
            <React.Fragment key={k}>
              <dt>{k}</dt>
              <dd>{typeof v === "object" ? JSON.stringify(v) : String(v)}</dd>
            </React.Fragment>
          ))}
        </dl>
      </div>
    );
  }
  return <pre className="rx-code">{String(data)}</pre>;
}

// ---------- tool timeline step + reasoning (elements 19/21, Reasoning) ----------
// Shared by chat AND Petri diagram detail: the diagram is a concise
// index over chat history; its detail panes render these same elements.
const KIND_ICONS: Record<string, any> = {
  execute: Terminal, read: FileSearch, edit: PenLine, search: Search,
  fetch: Globe, delete: Trash2, move: FolderInput, think: Brain,
};

export type ToolStepStatus = "running" | "complete" | "failed" | "action";

/** Plain-English tool label (LI 2026-12-29): raw function names
 *  (fetch_user_db_v2, grep, bash) become verb phrases, tensed by
 *  status. An agent-supplied human title ("Read README.md") wins. */
export function humanToolLabel(input: {
  toolName?: string; title?: string; kind?: string;
  status?: ToolStepStatus;
}): string {
  const running = input.status === "running" || input.status === "action";
  const title = String(input.title ?? "").trim();
  if (title && title !== input.toolName && /\s/.test(title)) return title;
  const raw = String(input.toolName ?? title ?? input.kind ?? "tool")
    .split("__").pop()!.split(":").pop()!.split(".").pop()!;
  const words = raw.replace(/([a-z0-9])([A-Z])/g, "$1 $2")
    .toLowerCase().split(/[\s_-]+/)
    .filter((w) => w && !/^v\d+$/.test(w));
  const key = words.join("_");
  const known: Record<string, [string, string]> = {
    read: ["Reading file", "Read file"],
    write: ["Writing file", "Wrote file"],
    edit: ["Editing file", "Edited file"],
    patch: ["Editing files", "Edited files"],
    grep: ["Searching code", "Searched code"],
    search: ["Searching", "Searched"],
    glob: ["Finding files", "Found files"],
    bash: ["Running command", "Ran command"],
    shell: ["Running command", "Ran command"],
    execute: ["Running command", "Ran command"],
    fetch: ["Fetching page", "Fetched page"],
    recall: ["Recalling saved result", "Recalled saved result"],
    delegate: ["Delegating sub-task", "Delegated sub-task"],
    delete: ["Deleting", "Deleted"],
    move: ["Moving", "Moved"],
    think: ["Thinking", "Thought"],
  };
  if (known[key]) return known[key][running ? 0 : 1];
  if (words.includes("db") || words.includes("database")
      || words.includes("records"))
    return running ? "Searching records" : "Searched records";
  const verbs: Record<string, [string, string]> = {
    fetch: ["Fetching", "Fetched"], search: ["Searching", "Searched"],
    find: ["Finding", "Found"], list: ["Listing", "Listed"],
    get: ["Loading", "Loaded"], load: ["Loading", "Loaded"],
    run: ["Running", "Ran"], create: ["Creating", "Created"],
    update: ["Updating", "Updated"], delete: ["Deleting", "Deleted"],
    edit: ["Editing", "Edited"], write: ["Writing", "Wrote"],
    read: ["Reading", "Read"], check: ["Checking", "Checked"],
    validate: ["Validating", "Validated"], build: ["Building", "Built"],
    test: ["Testing", "Tested"],
  };
  const [first, ...rest] = words.length ? words : ["tool"];
  const verb = verbs[first];
  const label = verb
    ? [verb[running ? 0 : 1], ...rest].join(" ")
    : words.join(" ");
  return label.charAt(0).toUpperCase() + label.slice(1);
}

export function toolGroupAttention(counts: any, status: any): boolean {
  return (counts?.requiresAction ?? 0) > 0
    || (status?.type === "incomplete" && status?.reason === "error");
}

/** Auto-granted approval notes fold INTO the tool group (LI
 *  2026-12-29 live/reload parity): live, the AG-UI runtime appends
 *  the CUSTOM notes after the tool calls, so they formed a second
 *  long list under the folded group; after reload the persisted
 *  parts interleave note/tool/note/tool, so each note broke the
 *  group and every call rendered as a separate row. Assigning the
 *  notes the group-tool path makes both orders coalesce into the
 *  same drawer, summarised as one auto-granted badge/count instead
 *  of N shield lines. Requested/decided notes stay standalone:
 *  a human decision point is a real segment boundary. The full
 *  notes remain in Session activity / Petri detail (audit). */
export function isAutoGrantedApprovalPart(part: any): boolean {
  return part?.type === "data"
    && part?.name === "raxor.approval.auto_granted";
}

/** Persisted system/status notices (adaptive-context prefill
 *  notices ride raxor.retry; compaction likewise) stack the same
 *  way (LI 2026-12-29): they fold into the adjacent tool group
 *  as a notices badge with the latest notice visible, expanding
 *  to the full notice history, instead of a long list live or
 *  group-breaking rows after reload. Transient raxor.prefill
 *  heartbeats are grouping glue only: the latest heartbeat line
 *  renders separately while running and is never persisted, so
 *  it must not break live grouping either. */
export function isStatusNoticePart(part: any): boolean {
  return part?.type === "data"
    && (part?.name === "raxor.retry"
      || part?.name === "raxor.compaction");
}
export function isPrefillHeartbeatPart(part: any): boolean {
  return part?.type === "data" && part?.name === "raxor.prefill";
}
export function statusNoticeLabel(part: any): string {
  const detail = part?.data?.detail;
  if (typeof detail === "string" && detail.trim()) return detail.trim();
  return part?.name === "raxor.compaction"
    ? "Context compacted" : "Retrying provider request";
}

/** Group path for one part: auto-granted notes, status notices
 *  and prefill heartbeats join group-tool; everything else keeps
 *  its groupPartByType path. */
export function toolGroupPath<T extends string>(
  part: any, basePath: readonly T[],
): readonly T[] {
  return isAutoGrantedApprovalPart(part) || isStatusNoticePart(part)
    || isPrefillHeartbeatPart(part)
    ? ["group-segment" as T, "group-tool" as T] : basePath;
}

/** Compact per-part kind signature (T tool-call, A auto-granted
 *  note, N status notice, P prefill heartbeat, . other) so a
 *  group can report counts from its indices: GroupedParts counts
 *  every index, notes included, which would double the
 *  displayed call count. */
// Selector encoders run on every store update for every mounted
// message. Settled messages keep a stable parts array (cache by
// array identity); the streaming message gets a new array per
// event but unchanged part objects keep identity, so per-part
// facts (kind/notice/reasoning line) cache by part object —
// otherwise every replay/live event re-splits all reasoning
// text in the message (O(events x reasoning size)).
const encodeCache = new WeakMap<object, Map<string, string>>();
function cachedEncode(
  parts: readonly any[] | undefined, key: string, compute: () => string,
): string {
  if (!parts) return compute();
  let byKey = encodeCache.get(parts);
  if (!byKey) {
    byKey = new Map();
    encodeCache.set(parts, byKey);
  }
  const hit = byKey.get(key);
  if (hit !== undefined) return hit;
  const value = compute();
  byKey.set(key, value);
  return value;
}

interface PartFacts { kind: string; notice: string; reasoning: string }
const partFactsCache = new WeakMap<object, PartFacts>();
function partFacts(part: any): PartFacts {
  if (!part || typeof part !== "object")
    return { kind: ".", notice: "", reasoning: "" };
  const hit = partFactsCache.get(part);
  if (hit) return hit;
  let reasoning = "";
  if (part.type === "reasoning") {
    const lines = String(part.text ?? "")
      .split(/\n+|(?<=[.!?]["'”’)\]]?)\s*(?=[A-Z])/)
      .map((l: string) => l.trim()).filter(Boolean);
    reasoning = (lines[lines.length - 1] ?? "").slice(0, 160);
  }
  const facts: PartFacts = {
    kind: part.type === "tool-call" ? "T"
      : part.type === "reasoning" ? "R"
      : isAutoGrantedApprovalPart(part) ? "A"
      : isStatusNoticePart(part) ? "N"
      : isPrefillHeartbeatPart(part) ? "P" : ".",
    notice: isStatusNoticePart(part) ? statusNoticeLabel(part) : "",
    reasoning,
  };
  partFactsCache.set(part, facts);
  return facts;
}

export function encodePartKinds(parts: readonly any[] | undefined): string {
  return cachedEncode(parts, "kinds", () =>
    (parts ?? []).map((part) => partFacts(part).kind).join(""));
}

/** Tool anchors aligned with part indices ("" elsewhere), so a
 *  folded group can advertise which anchors it contains without
 *  mounting its children (Petri anchor scroll opens it first). */
export function encodeToolAnchors(
  parts: readonly any[] | undefined, messageId?: string,
): string {
  return cachedEncode(parts, `anchors:${messageId ?? ""}`, () =>
    JSON.stringify((parts ?? []).map((part) =>
      part?.type === "tool-call" && part.toolCallId
        ? `tool:${messageId ? `${messageId}:` : ""}${part.toolCallId}`
        : "")));
}

/** Notice labels aligned with part indices ("" elsewhere), so a
 *  folded group can show its latest notice in the summary. */
export function encodeNoticeLabels(
  parts: readonly any[] | undefined,
): string {
  return cachedEncode(parts, "notices", () =>
    JSON.stringify((parts ?? []).map((part) => partFacts(part).notice)));
}

/** Latest non-empty reasoning line per part index ("" elsewhere),
 *  so a folded segment can show the current thought in its
 *  summary without mounting every round's reasoning markdown
 *  (LI 2026-12-29: accumulated reasoning filled the chat). */
export function encodeReasoningLines(
  parts: readonly any[] | undefined,
): string {
  return cachedEncode(parts, "reasoning", () =>
    JSON.stringify((parts ?? []).map((part) => partFacts(part).reasoning)));
}

export function summarizeSegmentIndices(
  partKinds: string, indices: readonly number[],
  reasoningLines?: readonly string[],
): { reasoning: number; tools: number; latestReasoning: string } {
  let reasoning = 0;
  let tools = 0;
  let latestReasoning = "";
  for (const index of indices) {
    if (partKinds[index] === "R") {
      reasoning += 1;
      if (reasoningLines?.[index])
        latestReasoning = reasoningLines[index];
    } else if (partKinds[index] === "T") tools += 1;
  }
  return { reasoning, tools, latestReasoning };
}

/** Folded reasoning+tools segment summary: state, step/tool
 *  counts, and only the latest thought line. */
export function segmentSummaryLabel(summary: {
  reasoning: number; tools: number; latestReasoning: string;
}, streaming: boolean): string {
  const bits = [streaming ? "Thinking…" : "Thought"];
  if (summary.reasoning > 1)
    bits.push(`${summary.reasoning} steps`);
  if (summary.tools > 0)
    bits.push(`${summary.tools} tool call${summary.tools === 1 ? "" : "s"}`);
  if (summary.latestReasoning) bits.push(summary.latestReasoning);
  return bits.join(" · ");
}

export function summarizeToolGroupIndices(
  partKinds: string, indices: readonly number[],
  noticeLabels?: readonly string[],
): { tools: number; autoGranted: number; notices: number;
     heartbeats: number; latestNotice: string } {
  let tools = 0;
  let autoGranted = 0;
  let notices = 0;
  let heartbeats = 0;
  let latestNotice = "";
  for (const index of indices) {
    if (partKinds[index] === "T") tools += 1;
    else if (partKinds[index] === "A") autoGranted += 1;
    else if (partKinds[index] === "N") {
      notices += 1;
      if (noticeLabels?.[index]) latestNotice = noticeLabels[index];
    } else if (partKinds[index] === "P") heartbeats += 1;
  }
  // Signature unavailable/misaligned (should not happen): fall
  // back to counting every index as a call, as before.
  if (tools === 0 && autoGranted === 0 && notices === 0
      && heartbeats === 0 && indices.length > 0)
    return { tools: indices.length, autoGranted: 0, notices: 0,
      heartbeats: 0, latestNotice: "" };
  return { tools, autoGranted, notices, heartbeats, latestNotice };
}

/** ToolGroup / TaskGroup drawer (assistant-ui elements, LI
 *  2026-12-29): consecutive calls fold into one collapsible group,
 *  closed by default, auto-opening only on error / approval.
 *  Children mount on first open (LI 2026-12-29 reload: hundreds
 *  of mounted step rows behind closed drawers); the drawer
 *  advertises its tool anchors so Petri anchor scroll opens it
 *  and retries. Expanded body scrolls internally so 20+ steps
 *  never push the composer off-screen. */
export function ToolCallGroup({ count, counts, status, task,
  autoGranted = 0, notices = 0, latestNotice = "", anchors, children }: {
  count: number; counts?: any; status?: any; task?: boolean;
  /** Auto-granted approval notes folded into this group. */
  autoGranted?: number;
  /** Status notices (adaptive/retry/compaction) folded in. */
  notices?: number;
  /** Latest folded notice, visible in the group summary. */
  latestNotice?: string;
  /** Tool anchors inside this group, for anchor-scroll open. */
  anchors?: string[];
  children: React.ReactNode;
}) {
  const attention = toolGroupAttention(counts, status);
  const [open, setOpen] = useState(attention);
  const [mounted, setMounted] = useState(attention);
  const prevAttention = useRef(attention);
  useEffect(() => {
    if (attention && !prevAttention.current) {
      setOpen(true);
      setMounted(true);
    }
    prevAttention.current = attention;
  }, [attention]);
  // 1-3 calls stay visible compact rows (workflow runs show their
  // 2 steps as primary progress); longer lists fold. Folded
  // auto-granted notes collapse to ONE summary line here (and to
  // a badge on the folded drawer below), never one line per call.
  // A notes-only segment (count 0, e.g. beside a TaskGroup) is
  // just that line.
  // A stack of notices folds even beside few/no calls, with the
  // latest notice as the visible summary (below).
  if (count <= 3 && notices <= 1)
    return (
      <div className="rx-tool-timeline" aria-label="Tool timeline">
        {children}
        {autoGranted ? (
          <div className="rx-approval-note" role="note"
            data-slot="auto-granted-summary"
            data-count={autoGranted}>
            <ShieldCheck size={13} aria-hidden />
            <span>{autoGranted} auto-granted by policy</span>
          </div>
        ) : null}
      </div>
    );
  const running = (counts?.running ?? 0) > 0 || status?.type === "running";
  const failed = status?.type === "incomplete" && status?.reason === "error"
    ? Math.max(1, counts?.incomplete ?? 0) : 0;
  const action = counts?.requiresAction ?? 0;
  const noun = task ? "sub-agent tasks" : "tool calls";
  const noticesOnly = count === 0 && notices > 0;
  return (
    <div className="rx-tool-group-wrap">
    <details className="rx-tool-group" data-slot={task ? "task-group" : "tool-group"}
      data-count={count} data-auto-granted={autoGranted || undefined}
      data-notices={notices || undefined}
      data-slot-notices={noticesOnly ? "status-group" : undefined}
      data-rx-group-anchors={anchors?.length ? anchors.join(" ") : undefined}
      data-status={running ? "running" : failed ? "failed" : "complete"}
      open={open}
      onToggle={(e) => {
        const next = (e.currentTarget as HTMLDetailsElement).open;
        setOpen(next);
        if (next) setMounted(true);
      }}>
      <summary className="rx-tool-group-summary"
        aria-label={`${count} ${noun}${running ? ", running" : ""}${failed ? `, ${failed} failed` : ""}${action ? `, ${action} need approval` : ""}${autoGranted ? `, ${autoGranted} auto-granted by policy` : ""}`}>
        {running
          ? <LoaderCircle className="rx-tool-group-spin" size={14} aria-hidden />
          : noticesOnly ? <Info size={14} aria-hidden />
          : task ? <Bot size={14} aria-hidden /> : <Wrench size={14} aria-hidden />}
        <span className={running ? "rx-shimmer" : undefined}>
          {noticesOnly
            ? (latestNotice || `${notices} status notices`)
            : running ? `Running ${count} ${noun}…` : `${count} ${noun}`}
        </span>
        {action ? <span className="rx-tool-badge rx-tool-badge-action">{action} need approval</span> : null}
        {failed ? <span className="rx-tool-badge rx-tool-badge-failed">{failed} failed</span> : null}
        {!running && !failed && !action && count > 0
          ? <span className="rx-tool-badge">{counts?.complete ?? count} done</span> : null}
        {autoGranted ? (
          <span className="rx-tool-badge" data-slot="auto-granted-badge">
            <ShieldCheck size={12} aria-hidden /> {autoGranted} auto-granted
          </span>
        ) : null}
        {notices ? (
          <span className="rx-tool-badge" data-slot="notices-badge">
            {notices} {notices === 1 ? "notice" : "notices"}
          </span>
        ) : null}
        <ChevronDown className="rx-tool-chevron" size={14} aria-hidden />
      </summary>
      {mounted ? (
      <div className="rx-tool-group-body">
        <div className="rx-tool-timeline" aria-label="Tool timeline">{children}</div>
      </div>
      ) : null}
    </details>
    {!noticesOnly && latestNotice ? (
      <div className="rx-approval-note rx-latest-notice" role="note"
        data-slot="latest-notice">
        <Info size={13} aria-hidden />
        <span>{latestNotice}</span>
      </div>
    ) : null}
    </div>
  );
}

function toolMeta(props: any) {
  let args = props.args;
  if (!args && props.argsText) {
    try { args = JSON.parse(props.argsText); } catch { args = undefined; }
  }
  const kind = args?.kind ?? "other";
  const input = args?.input ?? args;
  const chip = [input?.command, input?.path, input?.query, input?.url,
    input?.file, args?.locations?.[0]?.path]
    .find((v) => typeof v === "string" && v) as string | undefined;
  const failed = props.isError === true || args?.status === "failed"
    || (props.status?.type === "incomplete" && props.status?.reason === "error");
  const action = !failed && props.status?.type === "requires-action";
  const running = !failed && !action && props.result === undefined
    && props.status?.type !== "complete";
  const status: ToolStepStatus = failed ? "failed" : action ? "action"
    : running ? "running" : "complete";
  const title = humanToolLabel({
    toolName: props.toolName, title: args?.title, kind, status });
  return { args, title, kind, chip, failed, running, action, status };
}

/** One timeline step: status dot on the rail, kind icon, verb/title,
 *  primary-argument chip, check/cross when settled; one-line disclosure
 *  expanding to request + result (elements 19/21). */
export function ToolTimelineStep(props: any) {
  const { args, title, kind, chip, failed, running, action, status } = toolMeta(props);
  const Icon = KIND_ICONS[kind] ?? Wrench;
  // Lazy detail (LI 2026-12-28 reload freeze): a closed <details>
  // still mounts its children in React, so hundreds of tool steps
  // each rendered request+result CodeBlocks (JSON.stringify +
  // highlight.js) on history load. Detail mounts only on first
  // open; the summary line (chip/status/anchor) always renders.
  // Find-in-page therefore covers opened details only.
  // Auto-open only on error / approval; normal rows stay one line.
  const attention = failed || action;
  const [detailOpen, setDetailOpen] = useState(attention);
  const [detailMounted, setDetailMounted] = useState(attention);
  const prevAttention = useRef(attention);
  useEffect(() => {
    if (attention && !prevAttention.current) {
      setDetailOpen(true);
      setDetailMounted(true);
    }
    prevAttention.current = attention;
  }, [attention]);
  // Summary-first history: a settled step may arrive stubbed
  // (no result/argsText). Fetch the full part on first open;
  // live steps (no persisted row) simply miss and render as-is.
  const [fullPart, setFullPart] = useState<any>(null);
  const [fullState, setFullState] = useState<"idle" | "loading" | "done">("idle");
  const needsFull = props.result === undefined && status === "complete"
    && typeof props.fetchFullPart === "function";
  useEffect(() => {
    if (!detailMounted || !needsFull || fullState !== "idle") return;
    setFullState("loading");
    let live = true;
    props.fetchFullPart()
      .then((part: any) => { if (live) setFullPart(part ?? null); })
      .catch(() => { if (live) setFullPart(null); })
      .finally(() => { if (live) setFullState("done"); });
    return () => { live = false; };
  }, [detailMounted, needsFull, fullState]); // eslint-disable-line
  const result = fullPart?.result ?? props.result;
  const fullArgs = fullPart?.args ?? args;
  const request = detailMounted
    ? (fullArgs?.input !== undefined
      ? JSON.stringify(fullArgs.input, null, 2)
      : fullPart?.argsText ?? props.argsText)
    : undefined;
  return (
    <details className="rx-tool-step" data-status={status} data-slot="tool-timeline-step"
      open={detailOpen}
      onToggle={(e) => {
        const open = (e.currentTarget as HTMLDetailsElement).open;
        setDetailOpen(open);
        if (open) setDetailMounted(true);
      }}
      data-rx-anchor={props.anchor ?? (props.toolCallId
        ? `tool:${props.__messageId ? `${props.__messageId}:` : ""}${props.toolCallId}`
        : undefined)}>
      <summary className="rx-tool-summary">
        <span className={`rx-tool-dot rx-tool-dot-${status}`} aria-hidden />
        <Icon className="rx-tool-kind" size={14} aria-hidden />
        <span className={`rx-tool-title${running ? " rx-shimmer" : ""}`}>{title}</span>
        {chip ? <code className="rx-tool-chip">{chip}</code> : null}
        <span className="rx-tool-state" aria-label={status}>
          <span className="rx-tool-state-text">
            {failed ? "Failed" : action ? "Needs approval"
              : running ? "Running" : "Done"}
          </span>
          {failed ? <X size={14} /> : running || action ? null : <Check size={14} />}
        </span>
        <ChevronDown className="rx-tool-chevron" size={14} aria-hidden />
      </summary>
      {detailMounted ? (
      <div className="rx-tool-detail">
        {fullState === "loading"
          ? <div className="muted" role="status">Loading detail…</div>
          : null}
        {request ? (looksLikeDiff(request)
          ? <DiffView text={request} />
          : <CodeBlock code={request}
              language={guessCodeLanguage(request)} />) : null}
        {result !== undefined ? (() => {
          const text = typeof result === "string" ? result
            : JSON.stringify(result, null, 2);
          if (!text) return null;
          if (failed) {
            // Human-readable error first; raw payload collapsed.
            let message = text;
            try {
              const parsed = JSON.parse(text);
              if (parsed?.message) message = String(parsed.message);
            } catch { /* plain text error */ }
            const hint = /host policy|trusted director|permission denied/i.test(message)
              ? "The agent was denied access outside its trusted workspace. " +
                "Register/select that directory as the Workspace (left panel), " +
                "then retry — or approve the request when the approval card appears."
              : null;
            return (
              <div className="rx-tool-error" role="alert">
                <div>{message}</div>
                {hint ? <div className="muted">{hint}</div> : null}
                {message !== text ? (
                  <details><summary>Details</summary>
                    <CodeBlock code={text}
                      language={guessCodeLanguage(text)} /></details>
                ) : null}
              </div>
            );
          }
          if (backgroundProcessInfo(text)) {
            return (<>
              <BackgroundProcessBar text={text} />
              <TerminalView text={text} status={status} />
            </>);
          }
          if (looksLikeDiff(text)) return <DiffView text={text} />;
          if (kind === "execute") return <TerminalView text={text} status={status} />;
          return <CodeBlock code={text}
            language={guessCodeLanguage(text)} />;
        })() : null}
      </div>
      ) : null}
    </details>
  );
}

export function ReasoningText(props: any) {
  // Summary-first history stubs long reasoning to a snippet;
  // this only mounts inside an opened segment, so fetch the
  // full text then (live reasoning misses and keeps its text).
  const [fullText, setFullText] = useState<string | null>(null);
  useEffect(() => {
    if (typeof props.fetchFullPart !== "function") return;
    let live = true;
    props.fetchFullPart()
      .then((part: any) => {
        if (live && typeof part?.text === "string"
            && part.text.length > String(props.text ?? "").length)
          setFullText(part.text);
      })
      .catch(() => { /* snippet stands */ });
    return () => { live = false; };
  }, []); // eslint-disable-line
  return (
    <div className="rx-reasoning-text" data-slot="reasoning-text">
      <ReasoningMarkdown text={fullText ?? String(props.text ?? "")} />
    </div>
  );
}


// ---------- agents: agent status pill + thinking indicator ----------
export function AgentStatusPill() {
  const isRunning = useAuiState((s: any) => !!s.thread?.isRunning);
  const toolName = useAuiState((s: any) => {
    const msgs = s.thread?.messages ?? [];
    for (let i = msgs.length - 1; i >= 0; i--) {
      const parts = msgs[i]?.content ?? [];
      for (let j = parts.length - 1; j >= 0; j--) {
        // Only an unsettled tool call is "Running …": a settled
        // last tool while the model thinks next is Thinking,
        // not a command running for the whole elapsed time.
        if (parts[j]?.type === "tool-call"
            && parts[j].result === undefined
            && !parts[j].isError)
          return parts[j].toolName ?? "tool";
      }
    }
    return "";
  });
  const [elapsed, setElapsed] = useState(0);
  const started = useRef(0);
  useEffect(() => {
    if (!isRunning) { setElapsed(0); return; }
    started.current = Date.now();
    const t = setInterval(() => setElapsed(Math.floor((Date.now() - started.current) / 1000)), 500);
    return () => clearInterval(t);
  }, [isRunning]);
  if (!isRunning) return null;
  // 60 Agent status: one pill answering what + how long; blue pulsing
  // dot while working (shape/motion, not color alone), mono elapsed.
  return (
    <div className="rx-agent-status" role="status" aria-label="Agent status"
      data-slot="agent-status" data-state="working">
      <span className="rx-status-dot rx-status-dot-working" aria-hidden />
      <span>{toolName ? humanToolLabel({ toolName, status: "running" }) : "Thinking"}</span>
      <span className="rx-agent-elapsed">{elapsed}s</span>
    </div>
  );
}

// ---------- composer: ContextDisplay (usage_update -> ring + label) ----------
const fmtTokens = (n: number) =>
  n >= 1000 ? `${(n / 1000).toFixed(n >= 10000 ? 0 : 1)}k` : String(n);
/** Pure ContextDisplay element (ring + label + breakdown), shared by
 *  the composer (live usage) and Petri context-token detail. */
export function ContextDisplayView({ tokens, limit, real, cost, limitSource, sourceLabel, trigger }: {
  tokens: number; limit: number; real?: boolean; cost?: string;
  /** Where the limit came from when not agent-reported:
   *  profile context_window_tokens / provider model metadata /
   *  server default. Shown so a wrong-looking limit is traceable. */
  limitSource?: string;
  /** Where the token count came from (provider-reported /
   *  provider-projected / estimate incl. tool schemas / thread
   *  estimate). Shown in the breakdown, never hidden. */
  sourceLabel?: string;
  /** Compaction trigger in tokens, same number the server
   *  compares the live count against. */
  trigger?: number;
}) {
  const [open, setOpen] = useState(false);
  const frac = Math.min(1, limit > 0 ? tokens / limit : 0);
  const pct = Math.round(frac * 100);
  const r = 9, c = 2 * Math.PI * r;
  const label = real
    ? `Context ${tokens} of ${limit} tokens (${pct}%)`
    : `Context approximately ${tokens} tokens`;
  return (
    <span className="rx-context-wrap" data-slot="context-display">
      <button type="button" className="rx-context-ring" aria-label={label}
        aria-expanded={open} onClick={() => setOpen(!open)}
        title={real
          ? `Context: ${tokens.toLocaleString()} / ${limit.toLocaleString()} tokens (${pct}%, agent-reported)${cost ? ` · ${cost}` : ""} — click for breakdown`
          : `Context: ~${tokens.toLocaleString()} tokens in thread (estimate; agent has not reported usage, it owns the real context window) — click for breakdown`}>
        <svg width="22" height="22" viewBox="0 0 22 22" aria-hidden>
          <circle cx="11" cy="11" r={r} className="rx-ring-track" />
          <circle cx="11" cy="11" r={r} className={frac > 0.8 ? "rx-ring-fill rx-ring-warn" : "rx-ring-fill"}
            strokeDasharray={c} strokeDashoffset={c * (1 - frac)} />
        </svg>
        <span className="rx-context-label">
          Context {real
            ? <>{pct}%<span className="rx-context-counts"> · {fmtTokens(tokens)}/{fmtTokens(limit)}</span></>
            : `~${fmtTokens(tokens)}`}
        </span>
      </button>
      {open ? (
        <span className="rx-context-breakdown" role="dialog" aria-label="Context breakdown">
          <strong>Context window</strong>
          <span>{tokens.toLocaleString()} / {limit.toLocaleString()} tokens ({pct}%)</span>
          <span className="muted">{sourceLabel
            ?? (real
              ? "Agent-reported via usage_update."
              : `Estimate from thread text; limit from ${limitSource ?? "the agent's real window"}.`)}</span>
          {trigger ? <span className="muted">
            Compaction triggers at {trigger.toLocaleString()} tokens
            ({Math.round((trigger / Math.max(1, limit)) * 100)}% of window).
          </span> : null}
          {cost ? <span>Session cost: {cost}</span> : null}
        </span>
      ) : null}
    </span>
  );
}
/** Ring values: an explicit resolved limit (direct-LLM profile /
 *  provider / default) wins over ACP usage_update — that usage may
 *  be stale state from an earlier ACP agent in the same
 *  conversation (LI 2026-12-27: profile 65536, ring showed the old
 *  agent's 128,000). ACP usage only drives the ring when no
 *  explicit limit is supplied. */
export interface LiveContext {
  tokens: number; limitTokens?: number; triggerTokens?: number;
  source?: string; turn?: number; conversationId?: string;
}
/** Persisted last provider count (`last_context` on
 *  GET /conversations/{id}/usage, from the latest provider-reported
 *  usage_records row). The live /context state above is transient
 *  AG-UI state, so after reload / conversation switch this is the
 *  only provider-known count; without it the ring fell back to a
 *  thread-text estimate far below the real prefill
 *  (LI 2026-12-28: 4,643/32,000 shown vs 13,311 prefilled). */
export interface PersistedContext {
  tokens: number; source?: string; model?: string | null;
  timestamp_ms?: number; request_order?: number;
}
export const LIVE_CONTEXT_SOURCE_LABEL: Record<string, string> = {
  provider_reported: "Provider-reported input_tokens (last turn).",
  provider_projected:
    "Projected from provider-reported input_tokens + message/tool-result delta since.",
  estimate_incl_schemas:
    "Server estimate incl. system prompt, tool schemas and tool results (no provider report yet).",
};
export function resolveContextRing(input: {
  limit?: number; usage?: any; estimatedTokens: number;
  /** Live server context state (/context): wins over every
   *  client-side estimate during and after a direct-LLM run,
   *  and over the persisted count below. */
  live?: LiveContext | null;
  /** Persisted last provider count: the live fallback after
   *  reload, so the ring is never a thread estimate when a
   *  provider count is known. Only provider_reported counts
   *  qualify — anything else is not relabelled as real. */
  persisted?: PersistedContext | null;
}): { tokens: number; limit: number; real: boolean;
       sourceLabel?: string; trigger?: number } {
  const live = input.live;
  if (live && typeof live.tokens === "number" && live.tokens >= 0) {
    // Explicit profile limit (already the memory-aware effective
    // window, resolved client-side) wins over the live limit:
    // live state can be stale from a run before the profile was
    // edited (LI 2026-12-29: both windows 128k, ring stuck at
    // the previous run's 64,000). Without an explicit profile
    // limit the server live effective window wins over default.
    const limit = (input.limit && input.limit > 0)
      ? input.limit
      : (live.limitTokens && live.limitTokens > 0
        ? live.limitTokens : 64_000);
    return {
      tokens: Math.round(live.tokens), limit,
      real: live.source === "provider_reported"
        || live.source === "provider_projected",
      sourceLabel: (live.source
        ? LIVE_CONTEXT_SOURCE_LABEL[live.source] : undefined)
        ?? "Live server context count.",
      ...(live.triggerTokens ? { trigger: live.triggerTokens } : {}),
    };
  }
  const persisted = input.persisted;
  const persistedKnown = !!persisted
    && typeof persisted.tokens === "number" && persisted.tokens >= 0
    && persisted.source === "provider_reported";
  const usage = input.usage;
  const acpKnown = !!usage && typeof usage.used === "number"
    && usage.size > 0;
  // With an explicit direct-LLM limit, ACP usage may be stale
  // state from an earlier agent (see above), so the persisted
  // provider count wins there. Without a limit the ACP
  // usage_update is the live agent's own count and stays ahead
  // of a persisted direct-LLM count from an earlier profile.
  if (persistedKnown && ((input.limit && input.limit > 0) || !acpKnown)) {
    return {
      tokens: Math.round(persisted.tokens),
      limit: (input.limit && input.limit > 0) ? input.limit : 64_000,
      real: true,
      sourceLabel: "Provider-reported input_tokens from the last "
        + "completed provider request (persisted; the live count "
        + "takes over during a run)."
        + (persisted.model ? ` Model: ${persisted.model}.` : ""),
    };
  }
  if (input.limit && input.limit > 0) {
    return { tokens: input.estimatedTokens, limit: input.limit, real: false };
  }
  if (acpKnown) {
    return { tokens: usage.used, limit: usage.size, real: true };
  }
  return { tokens: input.estimatedTokens, limit: 64_000, real: false };
}

export function ContextRing({ limit, limitSource, conversationId,
  persisted: persistedProp }: {
  /** Resolved context-window limit for direct-LLM profiles
   *  (profile/provider/default); wins over stale ACP usage. */
  limit?: number; limitSource?: string;
  /** Live /context state from another conversation is ignored. */
  conversationId?: string;
  /** Persisted last provider count, when the host already has
   *  it. Undefined (the normal case) fetches `last_context` from
   *  GET /conversations/{id}/usage via RestContext on mount and
   *  on conversation change; explicit null disables the fetch. */
  persisted?: PersistedContext | null;
} = {}) {
  const acp = useAcpState();
  const usage = acp?.usage;
  const rest = React.useContext(RestContext);
  // RestContext value is a fresh closure per host render, so it
  // must not be an effect dependency (that would refetch on every
  // render); read the latest through a ref instead.
  const restRef = useRef(rest);
  restRef.current = rest;
  const [fetched, setFetched] = useState<{
    conversationId: string; value: PersistedContext | null;
  } | null>(null);
  const fetchPersisted = persistedProp === undefined;
  useEffect(() => {
    if (!fetchPersisted || !conversationId) return;
    let cancelled = false;
    const load = async () => {
      try {
        const r = await restRef.current?.(
          `/conversations/${encodeURIComponent(conversationId)}/usage`);
        const data = r?.ok ? await r.json() : null;
        if (!cancelled) setFetched({
          conversationId, value: data?.last_context ?? null });
      } catch {
        if (!cancelled) setFetched({ conversationId, value: null });
      }
    };
    void load();
    return () => { cancelled = true; };
  }, [fetchPersisted, conversationId]);
  // A fetched count belongs to its conversation only: never show
  // the previous conversation's count while the next one loads.
  const persisted = persistedProp !== undefined ? persistedProp
    : fetched && fetched.conversationId === conversationId
      ? fetched.value : null;
  // Live server context state, updated before every provider
  // attempt and on every provider usage report — the ring moves
  // during the run instead of showing a stale thread estimate.
  const liveRaw = useAgUiState<any>()?.context as LiveContext | undefined;
  const live = liveRaw && (!conversationId
    || !liveRaw.conversationId
    || liveRaw.conversationId === conversationId) ? liveRaw : undefined;
  // Idle fallback only: count reasoning and tool calls/results
  // too, not just visible text. Per-part WeakMap cache — this
  // selector runs on every store update, and JSON.stringify-ing
  // every tool result each time froze long-chat reload/replay.
  const chars = useAuiState((s: any) => threadCharCount(
    s.thread?.messages ?? [],
    String(s.thread?.composer?.text ?? "")));
  const ring = resolveContextRing({
    limit, usage, estimatedTokens: Math.round(chars / 4), live,
    persisted,
  });
  // Session cost only when ACP usage actually drove the ring
  // (live/persisted counts carry a sourceLabel; ACP does not).
  const cost = ring.real && !ring.sourceLabel && usage?.cost
    ? `${usage.cost.currency ?? ""} ${Number(usage.cost.amount ?? 0).toFixed(4)}` : "";
  return <ContextDisplayView real={ring.real} cost={cost}
    limitSource={limitSource} sourceLabel={ring.sourceLabel}
    trigger={ring.trigger}
    tokens={ring.tokens} limit={ring.limit} />;
}

// ---------- composer: draft restore (per conversation) ----------
export function DraftRestore({ conversationId }: { conversationId: string }) {
  const aui = useAui();
  const text = useAuiState((s: any) => String(s.thread?.composer?.text ?? ""));
  const restored = useRef(false);
  const key = `raxor-draft:${conversationId}`;
  useEffect(() => {
    const saved = localStorage.getItem(key);
    if (saved) {
      try { (aui as any).thread.composer().setText(saved); } catch { /* runtime not ready */ }
    }
    restored.current = true;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key]);
  useEffect(() => {
    if (!restored.current) return;
    if (text) localStorage.setItem(key, text);
    else localStorage.removeItem(key);
  }, [text, key]);
  return null;
}

// ---------- quote (selection toolbar) ----------
export function QuoteToolbar() {
  return (
    <SelectionToolbarPrimitive.Root className="rx-quote-toolbar">
      <SelectionToolbarPrimitive.Quote className="rx-quote-btn">❝ Quote</SelectionToolbarPrimitive.Quote>
    </SelectionToolbarPrimitive.Root>
  );
}

// ---------- messages: feedback dialog (thumbs-down asks why) ----------
const FEEDBACK_REASONS = ["Incorrect", "Incomplete", "Unsafe", "Too slow", "Other"];
export function FeedbackDialogButton({ onSubmit }: {
  onSubmit: (comment: string, messageId: string) => void;
}) {
  const messageId = useAuiState((s: any) => String(s.message?.id ?? ""));
  const [open, setOpen] = useState(false);
  const [reason, setReason] = useState("");
  const [comment, setComment] = useState("");
  return (
    <>
      <button type="button" className="rx-action" aria-label="Bad response" title="Bad response"
        onClick={() => setOpen(true)}><ThumbsDown size={14} /></button>
      {open ? (
        <div className="rx-dialog-backdrop" onClick={() => setOpen(false)}>
          <div className="rx-dialog" role="dialog" aria-label="Feedback" onClick={(e) => e.stopPropagation()}>
            <div className="rx-dialog-title">What went wrong?</div>
            <div className="rx-chip-row">
              {FEEDBACK_REASONS.map((r) => (
                <button key={r} type="button"
                  className={`rx-chip${reason === r ? " rx-chip-active" : ""}`}
                  onClick={() => setReason(r)}>{r}</button>
              ))}
            </div>
            <textarea className="rx-dialog-input" aria-label="Feedback comment"
              placeholder="Optional detail…" value={comment}
              onChange={(e) => setComment(e.target.value)} rows={3} />
            <div className="rx-dialog-actions">
              <button type="button" className="btn btn-ghost" onClick={() => setOpen(false)}>Cancel</button>
              <button type="button" className="btn btn-primary" onClick={() => {
                onSubmit([reason, comment].filter(Boolean).join(": "), messageId);
                setOpen(false);
              }}>Send feedback</button>
            </div>
          </div>
        </div>
      ) : null}
    </>
  );
}

// ---------- composer: command palette (⌘K) ----------
export interface PaletteAction { id: string; label: string; hint?: string;
  icon?: React.ReactNode; run: () => void }
export function CommandPalette({ actions }: { actions: PaletteAction[] }) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        setOpen((o) => !o);
        setQuery("");
      }
      if (e.key === "Escape") setOpen(false);
    };
    addEventListener("keydown", onKey);
    return () => removeEventListener("keydown", onKey);
  }, []);
  if (!open) return null;
  const shown = actions.filter((a) =>
    `${a.label} ${a.hint ?? ""}`.toLowerCase()
      .includes(query.toLowerCase()));
  return (
    <div className="rx-dialog-backdrop" onClick={() => setOpen(false)}>
      <div className="rx-palette" role="dialog" aria-label="Command palette"
        onClick={(e) => e.stopPropagation()}>
        <input autoFocus className="rx-palette-input" aria-label="Command search"
          placeholder="Type a command…" value={query}
          onChange={(e) => setQuery(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter" && shown[0]) { shown[0].run(); setOpen(false); }
          }} />
        <div className="rx-palette-list">
          {shown.map((a) => (
            <button key={a.id} type="button" className="rx-palette-item"
              data-action-id={a.id}
              onClick={() => { a.run(); setOpen(false); }}>
              {a.icon ? <span className="rx-palette-icon" aria-hidden="true">{a.icon}</span> : null}
              {a.label}{a.hint ? <span className="muted"> · {a.hint}</span> : null}
            </button>
          ))}
          {!shown.length ? <p className="hint">No matching command.</p> : null}
        </div>
      </div>
    </div>
  );
}

// ---------- card panels (popup dialogs): permission grants / background runs / artifacts ----------
function usePoll<T>(fn: () => Promise<T>, deps: any[], ms = 8000): T | null {
  const [value, setValue] = useState<T | null>(null);
  useEffect(() => {
    let live = true;
    const load = () => fn().then((v) => { if (live) setValue(v); }).catch(() => undefined);
    void load();
    const t = setInterval(load, ms);
    return () => { live = false; clearInterval(t); };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, deps);
  return value;
}

/** Display model for one capability_grants row: scope, pattern
 *  and expiry, parsed from the server's storage encoding
 *  (bridge::resolve_grant_scope): target_pattern is
 *  "scope:<exact|directory|workspace|capability>[@<session|
 *  workspace|none>][:<shell pattern>]" and target_path the
 *  exact file / directory /
 *  workspace root. Legacy rows (no scope: prefix) keep their
 *  old meaning: target_path containment, or capability-wide
 *  when target_path is NULL. */
export interface GrantDisplay {
  scope: string;
  scopeLabel: string;
  pattern: string;
  /** Grant lifetime: session | workspace | none | legacy. */
  lifetime: string;
  expiryLabel: string;
  expired: boolean;
}

export function grantDisplay(g: any, now: Date = new Date()): GrantDisplay {
  const stored = typeof g?.target_pattern === "string"
    ? g.target_pattern : "";
  const targetPath = typeof g?.target_path === "string"
    && g.target_path ? g.target_path : null;
  let scope = "legacy";
  let lifetime = "legacy";
  let pattern: string;
  const m = stored.match(
    /^scope:(exact|directory|workspace|capability)(?:@(session|workspace|none))?(?::([\s\S]+))?$/);
  if (m) {
    scope = m[1];
    lifetime = m[2] ?? "none";
    const shellPattern = m[3];
    pattern = shellPattern
      ?? (scope === "capability" ? "*"
        : targetPath
          ? (scope === "exact" ? targetPath : `${targetPath}/*`)
          : "*");
  } else if (stored) {
    // Pre-scoped pattern grant (e.g. package grants).
    pattern = stored;
  } else {
    pattern = targetPath ?? "*";
  }
  const scopeLabel = {
    exact: "exact", directory: "directory",
    workspace: "workspace", capability: "capability-wide",
    legacy: targetPath ? "legacy (path)" : "legacy (capability-wide)",
  }[scope] ?? scope;
  const expires = g?.expires_at ? new Date(g.expires_at) : null;
  const expired = !!expires && !Number.isNaN(expires.getTime())
    && expires.getTime() <= now.getTime();
  const expiryLabel = expired
    ? `expired ${String(g.expires_at).slice(0, 10)}`
    : g?.expires_at
      ? `expires ${expires && !Number.isNaN(expires.getTime())
          ? expires.toLocaleString() : String(g.expires_at)}`
      : lifetime === "session" ? "expires with session"
      : lifetime === "workspace" ? "bound to workspace"
      : "no expiry";
  return { scope, scopeLabel, pattern, lifetime, expiryLabel, expired };
}

export function GrantsPanel({ rest, bare = false }: { rest: RestFn; bare?: boolean }) {
  const grants = usePoll(async () => {
    const r = await rest("/capability-grants");
    return r.ok ? items(await r.json()) : [];
  }, [rest]);
  const [revoked, setRevoked] = useState<Record<string, boolean>>({});
  const [busyId, setBusyId] = useState("");
  const [error, setError] = useState("");
  const active = (grants ?? []).filter((g) => !g.revoked_at
    && !revoked[g.id] && !grantDisplay(g).expired);
  const revoke = async (id: string) => {
    setBusyId(id);
    setError("");
    try {
      const r = await rest(`/capability-grants/${id}`, {
        method: "PATCH",
        body: JSON.stringify({ revoked_at: new Date().toISOString(), revoked_reason: "revoked in UI" }),
      });
      if (!r.ok) throw new Error(`revoke failed (${r.status})`);
      setRevoked((m) => ({ ...m, [id]: true }));
    } catch (e: any) {
      setError(e?.message ?? String(e));
    } finally {
      setBusyId("");
    }
  };
  return (
    <section className={bare ? "rx-dialog-content" : "card"} aria-label={bare ? undefined : "Capability grants"}>
      {bare ? null : <h2 className="rx-section-title">Capability grants</h2>}
      {active.length ? active.map((g) => {
        const d = grantDisplay(g);
        return (
          <div key={g.id} className="rx-panel-row rx-grant-row"
            data-slot="grant-row" data-scope={d.scope}>
            <span className="rx-grant-main">
              <code>{g.capability}</code>
              <span className="rx-approval-badge"
                data-slot="grant-scope">{d.scopeLabel}</span>
              <code className="rx-grant-pattern"
                data-slot="grant-pattern">{d.pattern}</code>
              <span className="muted" data-slot="grant-expiry">
                {d.expiryLabel}</span>
            </span>
            <button type="button" className="ghost-btn"
              disabled={busyId === g.id}
              onClick={() => void revoke(g.id)}
              aria-label={`Revoke ${g.capability} ${d.scopeLabel} ${d.pattern}`}>
              {busyId === g.id ? "Revoking…" : "Revoke"}</button>
          </div>
        );
      }) : <p className="hint">No active “Always Allow” grants. Scoped approvals you grant appear here with their scope, pattern and expiry, and can be revoked.</p>}
      {error ? <div className="rx-error" role="alert">{error}</div> : null}
    </section>
  );
}

export function RunsPanel({ rest, conversationId, bare = false,
  renderInspector, profiles }: {
  rest: RestFn; conversationId: string; bare?: boolean;
  profiles?: any[];
  /** D1/D2 run inspector (trace + replay), supplied by host. */
  renderInspector?: (run: any) => React.ReactNode;
}) {
  const [inspectId, setInspectId] = useState("");
  const runs = usePoll(async () => {
    const r = await rest(`/runs?conversation_id=${encodeURIComponent(conversationId)}`);
    return r.ok ? items(await r.json()).slice(0, 10) : [];
  }, [rest, conversationId]);
  if (!runs?.length) return bare
    ? <p className="hint">No runs yet for this conversation.</p> : null;
  return (
    <section className={bare ? "rx-dialog-content" : "card"} aria-label={bare ? undefined : "Runs"}>
      {bare ? null : <h2 className="rx-section-title">Runs</h2>}
      {runs.map((r) => (
        <div key={r.id}>
          <div className="rx-panel-row">
            <span className="muted">{String(r.created_at ?? "").slice(5, 16).replace("T", " ")}</span>
            <span className={`rx-status-chip rx-status-${r.status}`}>{r.status}</span>
            {(() => {
              const prof = profiles?.find((p) => p.id === r.profile_id);
              return (
                <span className="rx-task-profile" data-slot="task-profile"
                  title={`Profile: ${prof?.name ?? r.profile_id ?? "?"}`}>
                  {prof ? profileIcon(prof) : "🤖"}{" "}
                  <code>{r.profile_id ?? ""}</code>
                  {prof?.name && prof.name !== r.profile_id
                    ? ` · ${prof.name}` : ""}
                </span>
              );
            })()}
            {renderInspector ? (
              <button type="button" className="ghost-btn"
                aria-label={`Inspect run ${String(r.id).slice(0, 8)}`}
                aria-expanded={inspectId === r.id}
                onClick={() => setInspectId(inspectId === r.id ? "" : r.id)}>
                {inspectId === r.id ? "Hide" : "Inspect"}
              </button>
            ) : null}
            {r.status === "running" ? (
              <button type="button" className="ghost-btn" aria-label="Cancel run"
                onClick={() => void rest(`/runs/${r.id}/cancel`, { method: "POST", body: "{}" })}>
                Cancel
              </button>
            ) : null}
          </div>
          {renderInspector && inspectId === r.id ? renderInspector(r) : null}
        </div>
      ))}
    </section>
  );
}

export type ArtifactKind =
  "image" | "audio" | "video" | "pdf" | "text" | "archive" | "file";

export function artifactKind(data: any): ArtifactKind {
  if (data?.kind) return data.kind;
  const mime = String(data?.mimeType ?? data?.mime_type ?? "");
  if (mime.startsWith("image/")) return "image";
  if (mime.startsWith("audio/")) return "audio";
  if (mime.startsWith("video/")) return "video";
  if (mime === "application/pdf") return "pdf";
  if (mime === "application/zip" || mime === "application/gzip")
    return "archive";
  if (mime.startsWith("text/")) return "text";
  const ext = String(data?.name ?? "").split(".").pop() ?? "";
  const byExt: Record<string, ArtifactKind> = {
    png: "image", jpg: "image", jpeg: "image", gif: "image",
    webp: "image", svg: "image", mp3: "audio", wav: "audio",
    m4a: "audio", ogg: "audio", flac: "audio", mp4: "video",
    mov: "video", webm: "video", pdf: "pdf", zip: "archive",
    md: "text", txt: "text", log: "text", csv: "text", json: "text",
  };
  return byExt[String(ext).toLowerCase()] ?? "file";
}

export function fmtBytes(n?: number): string {
  if (typeof n !== "number") return "";
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / 1024 / 1024).toFixed(1)} MB`;
}

/** Media artifact card: image/audio/video/pdf/text/zip preview
 *  inline (blob fetched with auth, revoked on unmount), download
 *  always. Images load eagerly; heavier media loads on expand
 *  so a long chat with recordings stays light. SVG renders via
 *  <img> (no script execution); HTML previews as text. */
export function ArtifactCard({ data, onDownload, onPreview, fetchBlob, fetchEntries }: {
  data: any;
  onDownload?: (artifactId: string, name: string) => void;
  onPreview?: (artifactId: string, name: string) => void;
  fetchBlob?: (artifactId: string) => Promise<Blob | null>;
  fetchEntries?: (artifactId: string) => Promise<any[]>;
}) {
  const name = data?.name ?? "artifact";
  const kind = artifactKind(data);
  const id = data?.artifactId ?? data?.id;
  const [open, setOpen] = useState(kind === "image");
  const [url, setUrl] = useState<string>("");
  const [text, setText] = useState<string>("");
  const [entries, setEntries] = useState<any[] | null>(null);
  const [error, setError] = useState("");
  useEffect(() => {
    if (!open || !id || !fetchBlob || url || text || entries) return;
    let live = true;
    void (async () => {
      try {
        if (kind === "archive" && fetchEntries) {
          const items = await fetchEntries(id);
          if (live) setEntries(items);
          return;
        }
        const blob = await fetchBlob(id);
        if (!live || !blob) return;
        if (kind === "text") setText((await blob.text()).slice(0, 20_000));
        else setUrl(URL.createObjectURL(blob));
      } catch {
        if (live) setError("preview failed to load");
      }
    })();
    return () => { live = false; };
  }, [open, id, kind, fetchBlob, fetchEntries, url, text, entries]);
  useEffect(() => () => { if (url) URL.revokeObjectURL(url); }, [url]);
  const meta = [
    data?.title || null,
    kind !== "file" ? kind : null,
    data?.words ? `${data.words} words` : null,
    fmtBytes(data?.byteSize ?? data?.byte_size) || null,
    data?.path && data.path !== name ? data.path : null,
  ].filter(Boolean).join(" · ");
  const canPreview = !!fetchBlob && kind !== "file";
  return (
    <div className="rx-artifact-card" data-slot="artifact-card"
      data-kind={kind}
      data-rx-anchor={id ? `artifact:${id}` : undefined}
      aria-label={`Artifact ${name}`}>
      <div className="rx-artifact-head">
        <FileText size={18} aria-hidden className="rx-artifact-icon" />
        <span className="rx-artifact-main">
          <span className="rx-artifact-title">{name}</span>
          <span className="rx-artifact-meta">{meta || "artifact"}</span>
        </span>
        {canPreview && id ? (
          <button type="button" className="ghost-btn"
            aria-label={`${open ? "Hide" : "Preview"} ${name}`}
            aria-expanded={open}
            onClick={() => setOpen(!open)}>
            <Eye size={14} aria-hidden /> {open ? "Hide" : "Preview"}
          </button>
        ) : onPreview && id ? (
          <button type="button" className="ghost-btn"
            aria-label={`Preview ${name}`}
            onClick={() => onPreview(id, name)}>
            <Eye size={14} aria-hidden /> Preview
          </button>
        ) : null}
        {onDownload && id ? (
          <button type="button" className="ghost-btn"
            aria-label={`Download ${name}`}
            onClick={() => onDownload(id, name)}>
            <Download size={14} aria-hidden /> Download
          </button>
        ) : null}
      </div>
      {open && canPreview ? (
        <div className="rx-artifact-media">
          {error ? <p className="hint">{error}</p> : null}
          {kind === "image" && url
            ? <img src={url} alt={name} className="rx-artifact-img" /> : null}
          {kind === "audio" && url
            ? <audio controls src={url} aria-label={name} /> : null}
          {kind === "video" && url
            ? <video controls src={url} aria-label={name}
                className="rx-artifact-video" /> : null}
          {kind === "pdf" && url
            ? <iframe src={url} title={name}
                className="rx-artifact-pdf" /> : null}
          {kind === "text" && text
            ? <pre className="rx-artifact-text">{text}</pre> : null}
          {kind === "archive" && entries ? (
            <ul className="rx-artifact-entries">
              {entries.slice(0, 100).map((e, i) => (
                <li key={i}><span>{e.name}</span>
                  <span className="muted"> {fmtBytes(e.size)}</span></li>
              ))}
              {entries.length > 100
                ? <li className="muted">… {entries.length - 100} more</li>
                : null}
            </ul>
          ) : null}
          {!url && !text && !entries && !error
            ? <p className="hint">Loading preview…</p> : null}
        </div>
      ) : null}
    </div>
  );
}


export function ArtifactsPanel({ rest, conversationId, bare = false }: { rest: RestFn; conversationId: string; bare?: boolean }) {
  const [kindFilter, setKindFilter] = useState<string>("all");
  const [limit, setLimit] = useState(20);
  const artifacts = usePoll(async () => {
    const r = await rest("/artifacts");
    return r.ok ? items(await r.json())
      .filter((a) => !a.conversation_id || a.conversation_id === conversationId) : [];
  }, [rest, conversationId]);
  if (!artifacts?.length) return bare
    ? <p className="hint">No artifacts yet — attachments and agent-produced files appear here.</p> : null;
  const download = async (a: any) => {
    const r = await rest(`/artifacts/${a.id}/download`);
    if (!r.ok) return;
    const url = URL.createObjectURL(await r.blob());
    const link = document.createElement("a");
    link.href = url;
    link.download = a.name ?? a.id;
    link.click();
    URL.revokeObjectURL(url);
  };
  const kinds = ["all", ...Array.from(new Set(
    artifacts.map((a) => artifactKind(a))))];
  const shown = artifacts
    .filter((a) => kindFilter === "all" || artifactKind(a) === kindFilter)
    .slice(0, limit);
  return (
    <section className={bare ? "rx-dialog-content" : "card"} aria-label={bare ? undefined : "Artifacts"}>
      {bare ? null : <h2 className="rx-section-title">Artifacts</h2>}
      <div className="rx-artifact-filter" role="group" aria-label="Filter artifacts by kind">
        {kinds.map((k) => (
          <button key={k} type="button" className="ghost-btn"
            aria-pressed={kindFilter === k}
            onClick={() => setKindFilter(k)}>{k}</button>
        ))}
      </div>
      {shown.map((a) => (
        <ArtifactCard key={a.id} data={a}
          onDownload={() => void download(a)}
          fetchBlob={async (id) => {
            const r = await rest(`/artifacts/${id}/download`);
            return r.ok ? r.blob() : null;
          }}
          fetchEntries={async (id) => {
            const r = await rest(`/artifacts/${id}/entries`);
            return r.ok ? items(await r.json()) : [];
          }} />
      ))}
      {artifacts.length > limit ? (
        <button type="button" className="ghost-btn"
          onClick={() => setLimit(limit + 20)}>
          Show more ({artifacts.length - limit} remaining)
        </button>
      ) : null}
    </section>
  );
}

// ---------- ACP session/update -> elements (docs/ASSISTANT-UI-ELEMENTS.md) ----------

/** Folded ACP state seeded via REST (durable acp_sessions.state_json)
 *  before the first run of a page load. Without this merge, plan /
 *  usage / subagents / notices vanished on reload until the next run's
 *  STATE_SNAPSHOT — session updates must stay visible (LI mapping). */
export const AcpSeedContext = React.createContext<any>(undefined);

function useSeedState(): any {
  const seed = React.useContext(AcpSeedContext);
  return seed?.state ?? seed ?? undefined;
}

/** Monotonic merge of folded ACP state: a partial/empty live update
 *  must never blank previously known title/usage/mode/commands/plan/
 *  activity (session updates "disappearing", LI 2026-12-24). */
export function mergeAcpState(prev: any, next: any): any {
  if (!next || typeof next !== "object") return prev;
  if (!prev || typeof prev !== "object") return next;
  const out: any = { ...prev };
  for (const [k, v] of Object.entries(next)) {
    if (v === null || v === undefined || v === "") continue;
    if (Array.isArray(v) && v.length === 0 && Array.isArray(prev[k]) && prev[k].length) continue;
    if (k === "activity" && Array.isArray(v) && Array.isArray(prev[k])) {
      const seen = new Set(prev[k].map((e: any) => `${e.seq}|${e.at}|${e.text}`));
      out[k] = [...prev[k], ...v.filter((e: any) => !seen.has(`${e.seq}|${e.at}|${e.text}`))]
        .slice(-100);
      continue;
    }
    if (k === "subagents" && v && typeof v === "object" && prev[k]) {
      out[k] = { ...prev[k] };
      for (const [id, sub] of Object.entries(v as any))
        out[k][id] = { ...(prev[k][id] ?? {}), ...(sub as any) };
      continue;
    }
    if (v && typeof v === "object" && !Array.isArray(v)
        && prev[k] && typeof prev[k] === "object" && !Array.isArray(prev[k])) {
      out[k] = mergeAcpState(prev[k], v);
      continue;
    }
    out[k] = v;
  }
  return out;
}

/** Merge whole folded states ({plan, acp}) monotonically. */
export function mergeSessionState(prev: any, next: any): any {
  if (!next) return prev;
  if (!prev) return next;
  return {
    ...prev, ...next,
    plan: Array.isArray(next.plan) && next.plan.length ? next.plan : prev.plan,
    acp: mergeAcpState(prev.acp ?? {}, next.acp ?? {}),
  };
}

/** Folded ACP state: REST seed merged under live AG-UI state (/acp),
 *  monotonically — partial live state never blanks the seed. */
export function useAcpState(): any {
  const state = useAgUiState<any>();
  const seed = useSeedState();
  // Memoized: mergeAcpState allocates a fresh object per call, so
  // unmemoized consumers re-rendered on every AG-UI state delta
  // (context/prefill updates included), not just ACP changes.
  const merged = React.useMemo(
    () => mergeAcpState(seed?.acp ?? {}, state?.acp ?? {}),
    [seed, state?.acp]);
  return merged && Object.keys(merged).length ? merged : undefined;
}

/** Persistent session-activity record: every mapped session/update
 *  (title/commands/usage/mode/config/notice/compaction) as a compact
 *  timestamped log — visible in addition to its mapped element, never
 *  a spec-sheet card, never vanished into state only (LI 2026-12-24). */
export function SessionActivity() {
  const acp = useAcpState();
  return <SessionActivityView log={Array.isArray(acp?.activity) ? acp.activity : []} />;
}
export function SessionActivityView({ log }: { log: any[] }) {
  if (!log.length) return null;
  return (
    <details className="rx-session-activity" aria-label="Session activity log" data-slot="session-activity">
      <summary>Session activity · {log.length}</summary>
      <ol className="rx-session-activity-list">
        {[...log].reverse().map((e, i) => (
          <li key={`${e.seq ?? i}-${e.at ?? ""}`}>
            <time>{e.at ? new Date(e.at).toLocaleTimeString() : ""}</time>
            <span>{e.text}</span>
          </li>
        ))}
      </ol>
    </details>
  );
}
/** B6 usage ledger totals for the session dialog: run + conversation
 *  totals exactly as the agent reported them (record-only; RAXOR has
 *  no pricing table). Latest used/size is context occupancy, cost
 *  total is the sum of per-run reported-cost deltas.
 *
 *  Two ledgers, never summed together:
 *  - ACP `usage_events`: cumulative snapshots from the agent; the
 *    latest used/size is context occupancy, not consumption.
 *  - `request_usage` (usage_records): per-request deltas written by
 *    the direct-LLM loop, autonomous conversion and workflow
 *    agent_task transitions. Token totals sum delta records only;
 *    snapshot records contribute `latest_snapshot` only. An
 *    LLM-only conversation has no ACP events, so gating the panel
 *    on `events` alone hid its usage forever. */
export function formatCost(cost: any): string {
  if (!cost || typeof cost.amount !== "number") return "";
  return `${cost.currency ?? ""} ${cost.amount.toFixed(4)}`.trim();
}

/** True when either ledger has anything to show. */
export function hasReportedUsage(totals: any): boolean {
  if (!totals) return false;
  if (typeof totals.events === "number" && totals.events > 0) return true;
  const stats = totals.request_usage?.stats;
  return !!stats && typeof stats.request_count === "number"
    && stats.request_count > 0;
}

function tokenField(value: any, complete: any): string {
  if (typeof value !== "number") return "unknown";
  // Incomplete = some delta records did not report the field, so
  // the sum is a floor, not the total.
  return `${complete === false ? "≥" : ""}${value.toLocaleString()}`;
}

/** Human lines for `totals.request_usage` (the
 *  `usage_summary_json` shape: `{stats, by_task, reconciles,
 *  discrepancies}`; stats is raxor-execution `UsageStats`).
 *  Empty when there are no request records. */
export function requestUsageLines(requestUsage: any): string[] {
  const stats = requestUsage?.stats;
  if (!stats || typeof stats.request_count !== "number"
      || stats.request_count === 0) return [];
  const lines: string[] = [];
  const deltas = typeof stats.delta_request_count === "number"
    ? stats.delta_request_count : 0;
  const snapshots = typeof stats.snapshot_count === "number"
    ? stats.snapshot_count : 0;
  if (deltas > 0) {
    const cached = typeof stats.cached_tokens === "number"
      ? ` · cached ${tokenField(stats.cached_tokens, stats.cached_complete)}`
      : "";
    lines.push(
      `Input ${tokenField(stats.input_tokens, stats.input_complete)}`
      + ` · output ${tokenField(stats.output_tokens, stats.output_complete)}`
      + `${cached} tokens over ${deltas} request`
      + `${deltas === 1 ? "" : "s"} (per-request deltas, summed)`);
    const costs: any[] = Array.isArray(stats.cost_delta_totals)
      ? stats.cost_delta_totals : [];
    const costText = costs.map(formatCost).filter(Boolean).join(" + ");
    if (costText) lines.push(`Reported cost delta: ${costText}`);
    const sources = [
      ["provider-reported", stats.provider_reported_requests],
      ["tokenizer-counted", stats.tokenizer_counted_requests],
      ["estimated", stats.estimated_requests],
    ].filter(([, n]) => typeof n === "number" && n > 0)
      .map(([label, n]) => `${label} ${n}`);
    if (sources.length) lines.push(`Accounting: ${sources.join(" · ")}`);
    const byModel: any[] = Array.isArray(stats.by_provider_model)
      ? stats.by_provider_model : [];
    for (const entry of byModel.slice(0, 5)) {
      const who = [entry.provider_id, entry.model].filter(Boolean)
        .join("/") || "unknown provider/model";
      lines.push(
        `${who}: ${entry.request_count} request`
        + `${entry.request_count === 1 ? "" : "s"}`
        + ` · in ${tokenField(entry.input_tokens, true)}`
        + ` · out ${tokenField(entry.output_tokens, true)}`);
    }
    if (byModel.length > 5) {
      lines.push(`…and ${byModel.length - 5} more provider/model(s)`);
    }
  }
  if (snapshots > 0) {
    const snap = stats.latest_snapshot;
    const occupancy = snap && typeof snap.context_used_tokens === "number"
      ? `: ${snap.context_used_tokens.toLocaleString()}`
        + (typeof snap.context_size_tokens === "number"
          ? ` / ${snap.context_size_tokens.toLocaleString()}` : "")
        + " tokens"
      : "";
    const snapCost = snap && typeof snap.cost_amount === "number"
      ? ` · ${formatCost({
          amount: snap.cost_amount, currency: snap.cost_currency })}`
      : "";
    lines.push(
      `${snapshots} snapshot${snapshots === 1 ? "" : "s"}`
      + ` (cumulative, latest only — not summed)${occupancy}${snapCost}`);
  }
  if (requestUsage.reconciles === false) {
    lines.push("Per-task totals do not reconcile with the "
      + "conversation total (see usage records).");
  }
  return lines;
}
export function UsageTotalsPanel({ rest, conversationId }: {
  rest: RestFn; conversationId: string;
}) {
  const totals = usePoll(async () => {
    const r = await rest(
      `/conversations/${encodeURIComponent(conversationId)}/usage`);
    return r.ok ? await r.json() : null;
  }, [rest, conversationId], 4000);
  if (!totals) return null;
  const latest = totals.latest ?? {};
  const runs: any[] = Array.isArray(totals.runs) ? totals.runs : [];
  const costTotals: any[] = Array.isArray(totals.cost_totals)
    ? totals.cost_totals : [];
  const requestLines = requestUsageLines(totals.request_usage);
  return (
    <section className="rx-usage-totals" data-slot="usage-totals"
      aria-label="Usage totals">
      <h3 className="rx-section-title">Usage (as reported)</h3>
      {requestLines.length ? (
        <div data-slot="usage-request-deltas">
          <p className="rx-usage-line">
            <strong>Request deltas</strong>{" "}
            <span className="muted">(direct LLM / workflow requests)</span>
          </p>
          <ul className="rx-usage-runs">
            {requestLines.map((line, i) => <li key={i}>{line}</li>)}
          </ul>
        </div>
      ) : null}
      {totals.events ? (
        <div data-slot="usage-acp-snapshots">
          <p className="rx-usage-line">
            <strong>ACP snapshots</strong>{" "}
            <span className="muted">(agent-reported context occupancy,
              latest only)</span>
          </p>
          <p className="rx-usage-line">
            Conversation:{" "}
            {typeof latest.used === "number" ? (
              <strong>{latest.used.toLocaleString()}
                {typeof latest.size === "number"
                  ? ` / ${latest.size.toLocaleString()}` : ""} tokens</strong>
            ) : <strong>no token count reported</strong>}
            {costTotals.length
              ? <> · {costTotals.map(formatCost).join(" + ")}</> : null}
            <span className="muted"> · {totals.run_count} run
              {totals.run_count === 1 ? "" : "s"} · {totals.events} usage
              event{totals.events === 1 ? "" : "s"}</span>
          </p>
          <ul className="rx-usage-runs">
            {[...runs].reverse().slice(0, 5).map((r) => (
              <li key={r.run_id}>
                <span className="muted">run {String(r.run_id).slice(0, 8)}</span>{" "}
                {typeof r.used === "number"
                  ? `${r.used.toLocaleString()}${typeof r.size === "number"
                      ? ` / ${r.size.toLocaleString()}` : ""} tokens`
                  : "—"}
                {r.cost_delta ? <> · +{formatCost(r.cost_delta)}</> : null}
                <span className="muted"> · {r.events} event
                  {r.events === 1 ? "" : "s"}</span>
              </li>
            ))}
          </ul>
        </div>
      ) : null}
      {!hasReportedUsage(totals) ? (
        <p className="hint">No usage reported yet for this conversation.</p>
      ) : null}
    </section>
  );
}
export function usePlanState(): any[] {
  const state = useAgUiState<any>();
  const seed = useSeedState();
  if (Array.isArray(state?.plan) && state.plan.length) return state.plan;
  return Array.isArray(seed?.plan) ? seed.plan : [];
}

/** Compact session status strip: session_info title, mode, model,
 *  usage and plan progress — the mapped session updates, visible at a
 *  glance above the composer (not a debug dump). The profile
 *  explanation (workflow/direct-LLM profiles send somewhere other
 *  than an ACP agent) rides as a brain icon right after the session
 *  name, tooltip on hover/focus — not a paragraph over the composer. */
export function SessionStatusStrip({ fallbackTitle, profileNote }: {
  fallbackTitle?: string;
  profileNote?: string;
}) {
  const acp = useAcpState();
  const plan = usePlanState();
  const title = acp?.sessionInfo?.title ?? fallbackTitle;
  const modes: any[] = Array.isArray(acp?.modes) ? acp.modes : [];
  const modeName = modes.find((m) => m.id === acp?.currentModeId)?.name
    ?? acp?.currentModeId;
  const configs: any[] = Array.isArray(acp?.configOptions) ? acp.configOptions : [];
  const modelOpt = configs.find((o) => o.id === "model" || o.category === "model");
  const modelValue = modelOpt?.kind?.currentValue ?? modelOpt?.currentValue;
  const modelName = (modelOpt?.kind?.options ?? modelOpt?.options ?? [])
    .flatMap((o: any) => Array.isArray(o.options) ? o.options : [o])
    .find((o: any) => o.value === modelValue)?.name ?? modelValue;
  const usage = acp?.usage;
  const hasUsage = usage && typeof usage.used === "number" && usage.size > 0;
  const planDone = plan.filter((e) => e.status === "completed").length;
  if (!title && !profileNote && !modeName && !hasUsage && !plan.length)
    return null;
  return (
    <div className="rx-session-strip" aria-label="Session status">
      {title || profileNote ? (
        <span className="rx-session-title-wrap">
          {title
            ? <span className="rx-session-title" title={title}>{title}</span>
            : null}
          {profileNote ? (
            <span className="rx-session-profile-note"
              data-slot="profile-note" tabIndex={0} role="img"
              aria-label={profileNote} title={profileNote}
              data-tooltip={profileNote}>
              <Brain size={14} aria-hidden />
            </span>
          ) : null}
        </span>
      ) : null}
      {modeName ? <span className="rx-session-item">Mode <strong>{modeName}</strong></span> : null}
      {modelName ? <span className="rx-session-item">Model <strong>{modelName}</strong></span> : null}
      {hasUsage ? (
        <span className="rx-session-item">
          Context <strong>{Math.round((usage.used / usage.size) * 100)}%</strong>
          {" "}{fmtTokens(usage.used)}/{fmtTokens(usage.size)}
          {usage.cost
            ? <> · {usage.cost.currency ?? ""} {Number(usage.cost.amount ?? 0).toFixed(4)}</>
            : null}
        </span>
      ) : null}
      {plan.length ? (
        <span className="rx-session-item">Plan <strong>{planDone}/{plan.length}</strong></span>
      ) : null}
    </div>
  );
}

/** 57 Agent plan: checklist with progress bar; collapses to the
 *  header once every step is done. Only the active step expands. */
export function PlanList() {
  return <PlanListView plan={usePlanState()} />;
}
export function PlanListView({ plan }: { plan: any[] }) {
  const [open, setOpen] = useState<boolean | null>(null);
  if (!plan.length) return null;
  const done = plan.filter((e) => e.status === "completed").length;
  const allDone = done === plan.length;
  const expanded = open ?? !allDone;
  const pct = Math.round((done / plan.length) * 100);
  return (
    <section className="rx-plan" aria-label="Agent plan" data-slot="agent-plan">
      <button type="button" className="rx-plan-head" aria-expanded={expanded}
        onClick={() => setOpen(!expanded)}>
        <ListTodo size={14} aria-hidden /> Plan
        <span className="muted">{done} of {plan.length}</span>
        <ChevronDown size={14} aria-hidden
          className={expanded ? "rx-chevron-open" : undefined} />
      </button>
      <div className="rx-progress" role="progressbar" aria-valuenow={pct}
        aria-valuemin={0} aria-valuemax={100}
        aria-label={`Plan ${pct}% complete, ${done} of ${plan.length} steps`}>
        <i style={{ width: `${pct}%` }} />
      </div>
      {expanded ? (
        <ol className="rx-plan-list">
          {plan.map((e, i) => (
            <li key={i} className="rx-plan-step" data-status={e.status ?? "pending"}>
              {e.status === "completed"
                ? <Check size={14} className="rx-plan-done" aria-hidden />
                : e.status === "in_progress"
                  ? <span className="rx-tool-dot rx-tool-dot-running rx-plan-dot" aria-hidden />
                  : <Circle size={12} className="rx-plan-pending" aria-hidden />}
              <span className={e.status === "completed" ? "rx-plan-text-done" : undefined}>
                {e.content}
                <span className="rx-sr-only">
                  {e.status === "completed" ? " (done)"
                    : e.status === "in_progress" ? " (active)" : " (upcoming)"}
                </span>
                {e.status === "in_progress" && e.description
                  ? <span className="muted"> — {e.description}</span> : null}
              </span>
              {e.priority && e.priority !== "medium"
                ? <span className="rx-tool-chip">{e.priority}</span> : null}
            </li>
          ))}
        </ol>
      ) : null}
    </section>
  );
}

/** 58 Subagent list + 59 Task card: worker cards with status/model,
 *  expandable to the child transcript (session_message) when present. */
export function SubagentList({ renderApproval }: {
  /** A7: approval card rendered standalone by the task group. */
  renderApproval?: (sessionId: string) => React.ReactNode;
} = {}) {
  const acp = useAcpState();
  // Live deltas carry only the latest subagentUpdate; accumulate
  // by sessionId so sibling sub-agents form a TaskGroup instead
  // of each replacing the previous card.
  const [liveSubs, setLiveSubs] = useState<Record<string, any>>({});
  const latest = acp?.subagentUpdate;
  const latestKey = latest?.sessionId
    ? `${latest.sessionId}|${JSON.stringify(latest)}` : "";
  useEffect(() => {
    if (!latest?.sessionId) return;
    setLiveSubs((prev) => ({
      ...prev,
      [latest.sessionId]: { ...(prev[latest.sessionId] ?? {}), ...latest },
    }));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [latestKey]);
  const map: Record<string, any> = { ...(acp?.subagents ?? {}), ...liveSubs };
  if (latest?.sessionId) {
    map[latest.sessionId] = { ...(map[latest.sessionId] ?? {}), ...latest };
  }
  const msg = acp?.sessionMessage;
  const msgSession = msg?.senderSessionId ?? msg?.sessionId;
  if (msgSession && map[msgSession]) {
    const text = Array.isArray(msg.content)
      ? msg.content.map((b: any) => b?.text ?? "").join("")
      : msg.message?.content?.text ?? msg.content?.text ?? msg.text;
    const tr = map[msgSession].transcript ?? [];
    if (text && !tr.some((t: any) => t.text === text)) {
      map[msgSession] = { ...map[msgSession],
        transcript: [...tr, { role: msg.message?.role ?? "assistant", text }] };
    }
  }
  return <SubagentListView subs={Object.values(map)} renderApproval={renderApproval} />;
}
export function SubagentListView({ subs, renderApproval }: {
  subs: any[];
  renderApproval?: (sessionId: string) => React.ReactNode;
}) {
  const [openId, setOpenId] = useState<string>("");
  const failedCount = subs.filter((x: any) =>
    ["failed", "error", "cancelled"].includes(String(x.state?.status ?? ""))).length;
  const [groupOpen, setGroupOpen] = useState(failedCount > 0);
  const prevFailed = useRef(failedCount);
  useEffect(() => {
    if (failedCount > prevFailed.current) setGroupOpen(true);
    prevFailed.current = failedCount;
  }, [failedCount]);
  if (!subs.length) return null;
  const doneCount = subs.filter((x: any) =>
    ["done", "completed", "complete"].includes(String(x.state?.status ?? ""))).length;
  const working = subs.length - doneCount - failedCount;
  const cards = subs.map((sub: any) => {
    const status = String(sub.state?.status ?? "working");
    const isDone = ["done", "completed", "complete"].includes(status);
    const isFailed = ["failed", "error", "cancelled"].includes(status);
    const transcript: any[] = Array.isArray(sub.transcript) ? sub.transcript : [];
    const open = openId === sub.sessionId;
    return (
      <div key={sub.sessionId} className="rx-subagent-card"
        data-slot="task-card" data-state={status}
        data-rx-anchor={`subagent:${sub.sessionId}`}>
        <button type="button" className="rx-task-head"
          aria-expanded={transcript.length ? open : undefined}
          disabled={!transcript.length}
          onClick={() => setOpenId(open ? "" : sub.sessionId)}>
          {isDone
            ? <Check size={14} className="rx-plan-done" aria-hidden />
            : isFailed
              ? <X size={14} className="rx-task-failed" aria-hidden />
              : <span className="rx-status-dot rx-status-dot-working" aria-hidden />}
          <Bot size={14} aria-hidden />
          <span className="rx-subagent-title">{sub.title ?? sub.sessionId}</span>
          {sub.model ? <span className="rx-tool-chip">{sub.model}</span> : null}
          {sub.description ? <span className="muted">{sub.description}</span> : null}
          <span className="rx-status-chip">{status}</span>
          {transcript.length
            ? <ChevronDown size={14} aria-hidden
                className={open ? "rx-chevron-open" : undefined} /> : null}
        </button>
        {open && transcript.length ? (
          <div className="rx-task-transcript" aria-label="Subagent transcript">
            {transcript.map((t: any, i: number) => (
              <div key={i} className="rx-task-msg">
                <span className="muted">{t.role ?? "assistant"}</span>
                <span>{t.text}</span>
              </div>
            ))}
          </div>
        ) : null}
      </div>
    );
  });
  // Approvals are standalone: always visible below the folded
  // TaskGroup, never hidden inside a collapsed drawer.
  const approvals = renderApproval
    ? subs.map((sub: any) => (
        <React.Fragment key={`approval:${sub.sessionId}`}>
          {renderApproval(sub.sessionId)}
        </React.Fragment>))
    : null;
  if (subs.length === 1) {
    return (
      <section className="rx-subagents" aria-label="Subagents"
        data-slot="subagent-list">
        {cards}
        {approvals}
      </section>
    );
  }
  return (
    <section className="rx-subagents" aria-label="Subagents"
      data-slot="subagent-list">
      <details className="rx-task-group" data-slot="task-group"
        data-count={subs.length} open={groupOpen}
        onToggle={(e) => setGroupOpen((e.currentTarget as HTMLDetailsElement).open)}>
        <summary className="rx-tool-group-summary">
          {working > 0
            ? <LoaderCircle className="rx-tool-group-spin" size={14} aria-hidden />
            : <Bot size={14} aria-hidden />}
          <span className={working > 0 ? "rx-shimmer" : undefined}>
            {subs.length} sub-agents
            {doneCount ? ` · ${doneCount} done` : ""}
            {working > 0 ? ` · ${working} working` : ""}
          </span>
          {failedCount
            ? <span className="rx-tool-badge rx-tool-badge-failed">{failedCount} failed</span>
            : null}
          <ChevronDown className="rx-tool-chevron" size={14} aria-hidden />
        </summary>
        <div className="rx-tool-group-body rx-task-group-body">{cards}</div>
      </details>
      {approvals}
    </section>
  );
}

/** notice/compaction -> Callout/Toast outside the message flow.
 *  Live deltas toast (they carry `key`); the persisted last notice
 *  reappears as a dismissible callout after reload. */
/** C5: a notice is a guardrail/content-filter notice when the agent
 *  says so (severity/kind/category) — RAXOR invents no filter status
 *  of its own; absent such a notice nothing renders. */
export function isGuardrailNotice(notice: any): boolean {
  const tag = String(notice?.severity ?? notice?.kind
    ?? notice?.category ?? "").toLowerCase();
  return tag === "guardrail" || tag === "content_filter"
    || tag === "content-filter" || tag === "content filter";
}

export function NoticeToasts() {
  const acp = useAcpState();
  const notice = acp?.notice;
  const guardrail = isGuardrailNotice(notice);
  const compaction = acp?.compaction;
  const [dismissed, setDismissed] = useState<string>("");
  const key = notice?.key ?? (notice?.title
    ? `persisted:${notice.seq ?? ""}|${notice.title}` : "");
  const persisted = !notice?.key && !!notice?.title;
  useEffect(() => {
    // Guardrail notices stay until dismissed (content was filtered;
    // the user should not miss why), unlike transient info toasts.
    if (!key || persisted || guardrail) return;
    const t = setTimeout(() => setDismissed(key), 9000);
    return () => clearTimeout(t);
  }, [key, persisted, guardrail]);
  const showNotice = notice?.title && key && dismissed !== key
    && !(persisted && sessionStorage.getItem(`raxor-notice-dismissed:${key}`));
  const showCompaction = compaction
    && ["in_progress", "completed", "failed"].includes(compaction.status);
  if (!showNotice && !showCompaction) return null;
  return (
    <div className="rx-toasts" aria-live="polite">
      {showNotice ? (
        <div className={`rx-toast rx-toast-${guardrail ? "guardrail" : notice.severity ?? "info"}`}
          role={guardrail ? "alert" : "status"}
          data-slot={guardrail ? "guardrail-notice" : undefined}>
          {guardrail
            ? <ShieldAlert size={15} aria-hidden />
            : notice.severity === "warning" || notice.severity === "error"
              ? <AlertTriangle size={15} aria-hidden />
              : <Info size={15} aria-hidden />}
          <span>
            <strong>{notice.title}</strong>
            {notice.description ? <span className="muted"> {notice.description}</span> : null}
          </span>
          <button type="button" className="rx-toast-close" aria-label="Dismiss notice"
            onClick={() => {
              if (persisted)
                sessionStorage.setItem(`raxor-notice-dismissed:${key}`, "1");
              setDismissed(key);
            }}><X size={13} /></button>
        </div>
      ) : null}
      {showCompaction ? (
        <div className="rx-toast" role="status">
          <Info size={15} aria-hidden />
          <span>Context compaction {String(compaction.status).replace("_", " ")}
            {compaction.error ? <span className="muted"> — {String(compaction.error)}</span> : null}
          </span>
        </div>
      ) : null}
    </div>
  );
}

/** current_mode_update/config_option_update -> labelled Selects in the
 *  composer bar (assistant-ui ModelSelector pattern). Every control
 *  carries a VISIBLE label (Mode / Model / Permissions / …) — values
 *  alone ("Agent / Agent / Manual", LI 2026-12-24) are mystery meat.
 *  A config option that merely mirrors session modes (category or id
 *  "mode", which agents send for clients without mode support) is
 *  dropped when real modes exist, so mode never renders twice.
 *  Inline budget is two labelled selects (mode + model first); the
 *  rest go into a "More settings" popover to keep the composer compact. */
/** B5: first-class model selector state. Agent config option
 *  (category/id "model") wins and round-trips set_config_option;
 *  else profile model_id shows read-only; else no dead control. */
/** C5: reasoning effort exists only as an agent config option
 *  (category/id effort|thought_level|reasoning_effort) round-tripping
 *  set_config_option via the B5 mechanism — no RAXOR-invented effort
 *  parameter, and no control at all when the agent exposes none. */
export function isEffortOption(opt: any): boolean {
  const ids = ["effort", "thought_level", "reasoning_effort"];
  return ids.includes(opt?.category) || ids.includes(opt?.id);
}
export function effortOption(configs: any[]): any | undefined {
  return configs.find(isEffortOption);
}

export function modelSelectorState(configs: any[], fallbackModel?: string):
  { kind: "select"; option: any } | { kind: "readonly"; model: string }
  | { kind: "none" } {
  const option = configs.find((o) => o?.category === "model" || o?.id === "model");
  if (option) return { kind: "select", option };
  if (fallbackModel) return { kind: "readonly", model: fallbackModel };
  return { kind: "none" };
}

/** ACP agents vary config-option shape: flat {type,currentValue,
 *  options}, nested {kind:{type,currentValue,options}}, grouped
 *  options, string choices. Normalize so pills never silently
 *  vanish on a shape the filter didn't expect (LI 2026-12-25:
 *  MODE/MODEL/PERMISSIONS missing on Copilot). */
export function configOptionParts(opt: any): {
  options: { value: string; name?: string; description?: string }[];
  current: any; isBoolean: boolean;
} {
  const kind = (opt?.kind && typeof opt.kind === "object") ? opt.kind : {};
  const raw = kind.options ?? opt?.options ?? opt?.choices
    ?? kind.choices ?? opt?.select?.options ?? [];
  const flat = (Array.isArray(raw) ? raw : [])
    .flatMap((o: any) => Array.isArray(o?.options) ? o.options : [o])
    .map((o: any) => typeof o === "string"
      ? { value: o }
      : { value: String(o?.value ?? o?.id ?? o?.name ?? ""),
          name: o?.name ?? o?.label, description: o?.description })
    .filter((o: any) => o.value !== "");
  const current = kind.currentValue ?? opt?.currentValue
    ?? opt?.value ?? kind.value;
  const type = kind.type ?? opt?.type
    ?? (typeof opt?.kind === "string" ? opt.kind : undefined);
  return { options: flat, current,
    isBoolean: type === "boolean" || typeof current === "boolean" };
}
export function normalizeModes(acp: any): any[] {
  const raw = Array.isArray(acp?.modes) ? acp.modes
    : Array.isArray(acp?.modes?.availableModes) ? acp.modes.availableModes
    : Array.isArray(acp?.availableModes) ? acp.availableModes : [];
  return raw.filter((m: any) => m?.id)
    .map((m: any) => ({ ...m, name: m.name ?? m.label ?? m.id }));
}
/** Sanitized shape summary of raw ACP mode/config state for
 *  diagnostics (LI 2026-12-25: Copilot model pill missing — a
 *  screenshot of this reveals the agent's actual shape). Keys, ids,
 *  categories and option counts only; no free-text values. */
export function acpShapeSummary(acp: any): string {
  // Effort/model presence spelled out: LI 2026-12-25 asked what
  // the missing pill right of Model was — it is Effort, present
  // only when the agent exposes an effort config option.
  if (!acp || typeof acp !== "object") return "acp state: (none)";
  const modes = normalizeModes(acp);
  const configs = normalizeConfigOptions(acp);
  const lines = [
    `acp keys: ${Object.keys(acp).sort().join(", ") || "(none)"}`,
    `modes (${modes.length}): ${modes.map((m: any) => m.id).join(", ") || "(none)"}`
      + ` current=${acp.currentModeId ?? acp.modes?.currentModeId ?? "(none)"}`,
    `configOptions (${configs.length}): categories=${
      [...new Set(configs.map((o: any) => o.category ?? "(none)"))].join(",") || "(none)"}`
      + ` model=${configs.some((o: any) => o.category === "model" || o.id === "model") ? "exposed" : "NOT exposed"}`
      + ` effort=${effortOption(configs) ? "exposed" : "NOT exposed"}`, 
    ...configs.map((o: any) => {
      const { options, current, isBoolean } = configOptionParts(o);
      return `  id=${o.id} category=${o.category ?? "(none)"}`
        + ` type=${isBoolean ? "boolean" : "select"} options=${options.length}`
        + ` current=${typeof current === "string" ? current.slice(0, 40) : typeof current}`;
    }),
  ];
  return lines.join("\n");
}
export function normalizeConfigOptions(acp: any): any[] {
  const raw = Array.isArray(acp?.configOptions) ? acp.configOptions
    : Array.isArray(acp?.config_options) ? acp.config_options
    : acp?.configOptions && typeof acp.configOptions === "object"
      ? Object.entries(acp.configOptions).map(([id, v]: any) =>
          ({ id, ...(v && typeof v === "object" ? v : { currentValue: v }) }))
      : [];
  return raw.filter((o: any) => o?.id);
}

export function ModeConfigSelects({ seed, onSetMode, onSetConfig,
  fallbackModel, modelPersistKey }: {
  seed?: any;
  onSetMode: (modeId: string) => void;
  onSetConfig: (configId: string, value: any) => void;
  /** Profile model_id, shown read-only when agent exposes no model option. */
  fallbackModel?: string;
  /** Persist model choice per conversation+profile (localStorage). */
  modelPersistKey?: string;
}) {
  const live = useAcpState();
  const [moreOpen, setMoreOpen] = useState(false);
  const moreRef = useRef<HTMLSpanElement>(null);
  useEffect(() => {
    if (!moreOpen) return;
    const onDoc = (e: MouseEvent) => {
      if (!moreRef.current?.contains(e.target as Node)) setMoreOpen(false);
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setMoreOpen(false);
    };
    document.addEventListener("mousedown", onDoc);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("mousedown", onDoc);
      document.removeEventListener("keydown", onKey);
    };
  }, [moreOpen]);
  const acp = { ...(seed ?? {}), ...(live ?? {}) };
  const modes: any[] = normalizeModes(acp);
  const currentModeId = acp.currentModeId ?? acp.modes?.currentModeId;
  const seen = new Set<string>();
  const configs: any[] = normalizeConfigOptions(acp)
    .filter((opt: any) => {
      if (!opt?.id || seen.has(opt.id)) return false;
      seen.add(opt.id);
      // Mode mirror: same semantics as session modes, don't render twice.
      if (modes.length && (opt.category === "mode" || opt.id === "mode"))
        return false;
      const { options, isBoolean } = configOptionParts(opt);
      return isBoolean || options.length > 0;
    })
    // Model first (ModelSelector), effort next (C5), then agent order.
    .sort((a: any, b: any) => {
      const rank = (o: any) => o.category === "model" || o.id === "model" ? 0
        : isEffortOption(o) ? 1 : 2;
      return rank(a) - rank(b);
    });
  const modelState = modelSelectorState(configs, fallbackModel);
  // Restore persisted model choice once per conversation+profile
  // when the agent's model option appears and differs.
  const appliedModelRef = useRef("");
  useEffect(() => {
    if (!modelPersistKey || modelState.kind !== "select") return;
    const saved = localStorage.getItem(`raxor-model:${modelPersistKey}`);
    const opt = modelState.option;
    const { options, current } = configOptionParts(opt);
    const values = options.map((o: any) => o.value);
    const stamp = `${modelPersistKey}:${saved}`;
    if (saved && saved !== current && values.includes(saved)
        && appliedModelRef.current !== stamp) {
      appliedModelRef.current = stamp;
      onSetConfig(opt.id, saved);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [modelPersistKey, JSON.stringify(modelState)]);
  // Model pill/fallback ALWAYS renders (LI 2026-12-25: Copilot
  // exposes modes but no model config, and the old fallback only
  // showed when modes AND configs were both empty — so no model
  // pill at all). Same for Mode when absent.
  // Inline: Mode + Model + Effort (three labelled selects max);
  // the rest (permissions, …) overflow into "More settings".
  const inlineBudget = Math.max(0, 3 - 1
    - (modelState.kind === "select" ? 0 : 1));
  const inline = configs.slice(0, inlineBudget);
  const overflow = configs.slice(inlineBudget);

  const configControl = (opt: any) => {
    const { options, current, isBoolean } = configOptionParts(opt);
    const label = opt.name ?? opt.id;
    if (isBoolean) {
      return (
        <label key={opt.id} className="rx-select-wrap" title={opt.description}>
          <span className="rx-select-label">{label}</span>
          <input type="checkbox" aria-label={label} checked={!!current}
            onChange={(e) => onSetConfig(opt.id, e.target.checked)} />
        </label>
      );
    }
    const flat = options;
    const isModel = opt.category === "model" || opt.id === "model";
    const isEffort = isEffortOption(opt);
    const shownLabel = isModel ? "Model" : isEffort ? "Effort" : label;
    return (
      <label key={opt.id} className="rx-select-wrap" title={opt.description ?? label}
        data-slot={isModel ? "model-selector"
          : isEffort ? "effort-selector" : undefined}>
        <span className="rx-select-label">{shownLabel}</span>
        <select className="rx-mode-select" aria-label={shownLabel}
          value={current ?? flat[0]?.value}
          onChange={(e) => {
            if (isModel && modelPersistKey) {
              localStorage.setItem(
                `raxor-model:${modelPersistKey}`, e.target.value);
            }
            onSetConfig(opt.id, e.target.value);
          }}>
          {flat.map((o: any) => (
            <option key={o.value} value={o.value} title={o.description}>
              {o.name ?? o.value}
            </option>
          ))}
        </select>
      </label>
    );
  };

  return (
    <span className="rx-mode-selects">
      {modes.length ? (
        <label className="rx-select-wrap" title="Agent mode">
          <span className="rx-select-label">Mode</span>
          <select className="rx-mode-select" aria-label="Agent mode"
            value={currentModeId ?? modes[0]?.id}
            onChange={(e) => onSetMode(e.target.value)}>
            {modes.map((m) => (
              <option key={m.id} value={m.id} title={m.description}>{m.name ?? m.id}</option>
            ))}
          </select>
        </label>
      ) : currentModeId ? (
        <span className="rx-select-wrap" title="Agent mode">
          <span className="rx-select-label">Mode</span>
          <span className="rx-select-value">{currentModeId}</span>
        </span>
      ) : (
        <span className="rx-select-wrap" data-slot="mode-fallback"
          title="This agent session has not exposed modes to RAXOR. See Session activity → ACP shape diagnostics.">
          <span className="rx-select-label">Mode</span>
          <span className="rx-select-value">N/A</span>
        </span>
      )}
      {modelState.kind === "readonly" ? (
        <span className="rx-select-wrap" title="Model from profile (agent exposes no model selector)"
          data-slot="model-selector-readonly">
          <span className="rx-select-label">Model</span>
          <span className="rx-select-value">{modelState.model}</span>
        </span>
      ) : modelState.kind === "none" ? (
        <span className="rx-select-wrap" data-slot="model-fallback"
          title="This agent session has not exposed a model selector to RAXOR, and the profile sets no model_id. See Session activity → ACP shape diagnostics for what the agent sent.">
          <span className="rx-select-label">Model</span>
          <span className="rx-select-value">N/A</span>
        </span>
      ) : null}
      {inline.filter((o: any) =>
        o.category === "model" || o.id === "model").map(configControl)}
      {!effortOption(configs) ? (
        <span className="rx-select-wrap" data-slot="effort-fallback"
          title="Reasoning effort is an agent config option (category thought_level / id effort). This agent session has not exposed one to RAXOR, so there is nothing to select — see Session activity → ACP shape diagnostics. OpenCode/Copilot builds vary.">
          <span className="rx-select-label">Effort</span>
          <span className="rx-select-value">N/A</span>
        </span>
      ) : null}
      {inline.filter((o: any) =>
        !(o.category === "model" || o.id === "model")).map(configControl)}
      {overflow.length ? (
        <span className="rx-more-settings" ref={moreRef}>
          <button type="button" className="rx-more-settings-btn"
            aria-label="More session settings" aria-expanded={moreOpen}
            title={`More session settings: ${overflow.map((o: any) => o.name ?? o.id).join(", ")}`}
            onClick={() => setMoreOpen((v) => !v)}>
            <SlidersHorizontal size={13} aria-hidden />
            <span>+{overflow.length}</span>
          </button>
          {moreOpen ? (
            <span className="rx-more-settings-pop" role="group"
              aria-label="More session settings">
              {overflow.map(configControl)}
            </span>
          ) : null}
        </span>
      ) : null}
    </span>
  );
}
