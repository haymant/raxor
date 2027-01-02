import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  ActionBarPrimitive,
  AuiIf,
  AssistantRuntimeProvider,
  AttachmentPrimitive,
  BranchPickerPrimitive,
  ComposerPrimitive,
  ErrorPrimitive,
  ExportedMessageRepository,
  MessagePrimitive,
  QueueItemPrimitive,
  ThreadPrimitive,
  WebSpeechDictationAdapter,
  WebSpeechSynthesisAdapter,
  groupPartByType,
  unstable_useMentionAdapter,
  unstable_useSlashCommandAdapter,
} from "@assistant-ui/react";
import {
  useAgUiInterrupts,
  useAgUiRuntime,
  useAgUiState,
  useAgUiSubmitInterruptResponses,
} from "@assistant-ui/react-ag-ui";
import { useAui, useAuiState } from "@assistant-ui/react";
import { MarkdownTextPrimitive } from "@assistant-ui/react-markdown";
import {
  Activity, AlignLeft, Archive, Ban, ArrowDown, ArrowRightLeft, ArrowUp, Blocks, Bot, Check, ChevronLeft,
  ChevronRight, Compass, Copy, Download, Ellipsis, FolderGit2, GitBranch, History, ListPlus, ListTree, ChevronDown,
  BookMarked, BrainCircuit, FilePlay, FilePlus, Inbox, MessagesSquare, Mic, Moon, Package, Paperclip, PlugZap, Plus, RefreshCw,
  Columns2, Columns3, Minimize2, PanelBottom, PanelLeft, PanelRight, PenLine, PictureInPicture2, Search, ShieldCheck, Square, Sun, ThumbsUp, Volume2, WandSparkles,
  Server, Store, Workflow as WorkflowIcon, Wrench, X,
} from "lucide-react";
import { RaxorHttpAgent } from "@raxor.ai/react";
import { InfoTip, SectionTitle } from "./info.js";
import {
  AcpSeedContext, AgentStatusPill, ApprovalNote, ArtifactsPanel, CommandPalette,
  ContextRing, DataPartView, DraftRestore, FeedbackDialogButton,
  GrantsPanel, ModeConfigSelects, NoticeToasts, PlanList, QuoteToolbar,
  ReasoningText, RestContext, SessionActivityView, ToolCallGroup, ToolTimelineStep, mergeAcpState, mergeSessionState,
  acpShapeSummary, daySeparatorLabel, formatElapsed, formatMessageTime, sameDay,
  RunsPanel, SessionStatusStrip, SubagentList, UsageTotalsPanel,
  encodeNoticeLabels, encodePartKinds, encodeReasoningLines,
  encodeToolAnchors,
  isAutoGrantedApprovalPart, segmentSummaryLabel,
  summarizeSegmentIndices, summarizeToolGroupIndices,
  toolGroupAttention,
  toolGroupPath,
} from "./elements.js";
import {
  ApprovalDecisionProvider, ApprovalInterruptCards, ApprovalsQueue,
  ArtifactCard, ElicitationCards, LlmToolApprovalCard, RecommendationCards,
  SubagentApprovalCards, type ApprovalGrant,
} from "./agents.js";
import {
  WorkflowPanel, WorkflowTitleControls, type WorkflowPromptOption,
  type WorkflowViewState,
} from "./workflow.js";
import {
  DEFAULT_PLACEMENTS, DockDivider, PopupDialog, clampGeometry, clampPanelSize,
  dialogGeometryKey, effectivePlacement, isDockingAvailable,
  loadDialogGeometry, loadDockLayout, resizeSectionWeights,
  saveDialogGeometry, saveDockLayout,
  type DialogBounds, type DialogGeometry, type DialogPlacement,
  type DockLayout, type DockSide, type RaxorDialogId,
  type WindowControlsPreference,
} from "./dialogs.js";
import { MarkdownCodeHighlighter } from "./highlight.js";
import { ExplorerCard, SourceControlCard } from "./explorer.js";
import { EditorCard } from "./editor.js";
import { McpAppPanel } from "./mcpApp.js";
import { DistributionPanel } from "./distribution.js";
import { HandoffPanel } from "./handoff.js";
import { TooltipHost } from "./tooltip.js";
import { AssistantMarkdown } from "./math.js";
import { AssignmentTablePanel, EffectsLeasesPanel, RunInspector, TaskMetricsPanel } from "./ops.js";
import {
  SavedPromptsPanel, insertPromptText, type SavedPrompt,
} from "./prompts.js";
import {
  ProfilePolicyPanel, isLlmProfile, isWorkflowProfile,
  profileIcon, profileOptionLabel,
} from "./profile.js";
import {
  EMPTY_LLM_DRAFT, LlmFields, llmDraftError, llmPresetLabel,
  llmProfileCreatePayload, llmProfileId, normalizeLlmHealth,
  profileContextWindowTokens, resolveContextWindow, type LlmDraft,
} from "./llm.js";
import {
  WorkflowLaunchPanel, coerceParams, paramDefaultValues,
  requiredParamSpecs, type WorkflowParamSpec,
} from "./workflows.js";
import { HandlerRegistryPanel } from "./handlers.js";
import {
  AUTO_CONNECT_KEY, clearStoredToken, forgetRememberedToken,
  hasSavedSelection, loadRememberPref, loadSelection, loadStoredToken,
  persistToken, resolveRestoredSelection, saveSelection,
  shouldAutoConnect,
} from "./persistence.js";
import { R3Panel } from "./r3.js";
import { SandboxPanel } from "./sandbox.js";
import { PackagesPanel } from "./packages.js";
import { ServicesPanel } from "./services.js";
import { MarketplacePanel } from "./marketplace.js";
import {
  GenerativeView, PrefillStatusView, SourcesView, visiblePrefillIndex,
} from "./dataparts.js";
import {
  FrontendTools, useFrontendToolConfirms, type RaxorFrontendTool,
} from "./frontendTools.js";
import {
  branchSessionLabel,
} from "./branches.js";
import {
  SLASH_WORKFLOW_ENTRY, publishedSlashWorkflows,
  slashParamsPreview, slashWorkflowDescription, slashWorkflowInsertText,
  slashWorkflowLabel, type SlashWorkflowTemplate,
} from "./slashWorkflow.js";
import {
  HISTORY_PAGE_SIZE, buildHistoryItems, mergeHistoryRows,
  type HistoryPageInfo,
} from "./historyPage.js";
export type { RaxorFrontendTool } from "./frontendTools.js";
export type { RaxorDialogId } from "./dialogs.js";

/**
 * @raxor.ai/ui — the full RAXOR chat surface as a reusable component,
 * CopilotKit-style: <RaxorChat agentId="support" className="acme-chat" />.
 * assistant-ui/xyflow/lucide deps live in this package; @raxor.ai/react
 * stays headless. Import "@raxor.ai/ui/styles.css" once in the host app.
 */
export interface RaxorChatProps {
  /** Profile/agent id to select initially (CopilotKit agentId analogue). */
  agentId?: string;
  profileId?: string;
  serverUrl?: string;
  /** Host-supplied API key. Never persisted to web storage; when
   *  absent, the connection dialog's key is stored per the
   *  remember-connection choice (see persistence.ts). */
  apiKey?: string;
  className?: string;
  theme?: Theme;
  defaultTheme?: Theme;
  onThemeChange?: (theme: Theme) => void;
  /** Dialogs open initially. Default: ["connection"] until connected
   *  (it auto-closes on connect). There is no left sidebar: every
   *  former panel card is a popup dialog from a header icon. */
  defaultOpenDialogs?: RaxorDialogId[];
  /** @deprecated No sidebar anymore; false suppresses the default
   *  connection dialog. Use defaultOpenDialogs. */
  defaultPanelOpen?: boolean;
  /** C2 host-registered frontend tools: declared per run and
   *  exposed to the agent as a real MCP server (raxor-frontend in
   *  session/new mcpServers); executed client-side in the host
   *  handler, mutating tools require an approval-style confirm;
   *  results recorded as tool-call parts. No silent shared-state
   *  writes. */
  frontendTools?: RaxorFrontendTool[];
  /** Popup window controls: "auto" (default) = macOS traffic
   *  lights on Mac, standard Lucide icon buttons elsewhere. */
  windowControls?: WindowControlsPreference;
}
// Embedded/single-binary UI is served same-origin by raxor
// itself; only the Vite dev server (5173) needs the API port.
const DEFAULT_SERVER = typeof location !== "undefined"
  && /^https?:$/.test(location.protocol) && location.port !== "5173"
  ? location.origin : "http://127.0.0.1:8787";

type Theme = "dark" | "light";
type ConnStatus = "disconnected" | "connecting" | "connected" | "error";

interface Profile {
  id: string; name?: string; agent_id?: string; model_id?: string;
  description?: string; revision?: number;
  executor_kind?: string; workflow_template_id?: string | null;
  workflow_revision_policy?: string;
  workflow_template_revision_id?: string | null;
  llm_preset?: string | null; llm_base_url?: string | null;
  llm_model?: string | null; llm_api_key_secret_ref?: string | null;
  llm_temperature?: number | null; llm_max_tokens?: number | null;
  icon?: string | null; auto_role?: string | null;
  strength?: number | null;
  llm_tools_json?: any;
}
interface AgentInfo { id: string; name?: string; transport?: string }
interface ThreadInfo { id: string; title?: string; title_source?: string | null; archived_at?: string | null; created_at?: string; updated_at?: string; primary_workspace_id?: string | null }
interface WorkspaceInfo { id: string; name?: string; root_path?: string; vcs_kind?: string }

const items = (d: any): any[] => (Array.isArray(d) ? d : (d?.items ?? []));


/** Resumable-stop affordance: progress is in history, sending
 *  "continue" starts a fresh run that picks it up. */
function ResumeContinueButton({ detail }: { detail?: string }) {
  const aui = useAui();
  return (
    <div className="rx-approval-note" role="note" data-slot="resume-note">
      {detail ? <span>{detail} </span> : null}
      <button type="button" className="btn btn-ghost"
        data-slot="resume-continue"
        onClick={() => {
          try {
            (aui as any).thread.append({
              role: "user",
              content: [{ type: "text", text: "continue" }],
            });
          } catch { /* runtime not ready */ }
        }}>
        Continue
      </button>
    </div>
  );
}

function initialTheme(fallback?: Theme): Theme {
  if (fallback) return fallback;
  const q = new URLSearchParams(location.search).get("theme");
  if (q === "dark" || q === "light") return q;
  return matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";
}

// ---------- chat pieces (assistant-ui primitives, hand-styled) ----------

/** Element 09 catch-all: Ellipsis trigger, rounded-xl menu. */
function MoreActions() {
  const [open, setOpen] = useState(false);
  return (
    <span className="rx-more">
      <button type="button" className="rx-action" aria-label="More response actions"
        title="More" aria-expanded={open} onClick={() => setOpen(!open)}>
        <Ellipsis size={14} />
      </button>
      {open ? (
        <span className="rx-more-menu" role="menu">
          <ActionBarPrimitive.ExportMarkdown className="rx-more-item"
            aria-label="Export as markdown" onClick={() => setOpen(false)}>
            <Download size={16} /> Export as Markdown
          </ActionBarPrimitive.ExportMarkdown>
          <ActionBarPrimitive.Speak className="rx-more-item" aria-label="Read aloud">
            <Volume2 size={16} /> Read aloud
          </ActionBarPrimitive.Speak>
          <ActionBarPrimitive.StopSpeaking className="rx-more-item" aria-label="Stop reading">
            <Square size={16} /> Stop reading
          </ActionBarPrimitive.StopSpeaking>
        </span>
      ) : null}
    </span>
  );
}

const MessageCtx = React.createContext<{
  agent: RaxorHttpAgent; conversationId: string;
  /** Host tools kept outside the folded tool group. */
  standaloneTools?: Record<string, RaxorFrontendTool>;
} | null>(null);

/** Reasoning+tools segment (LI 2026-12-29): consecutive
 *  reasoning and tool calls fold into ONE collapsed drawer by
 *  default — live and after reload alike — summarised as
 *  "Thinking…/Thought · N steps · M tool calls · <latest
 *  thought line>". Previously the reasoning group opened while
 *  streaming, so every round's thinking accumulated expanded
 *  in the chat. Auto-opens only on error/approval attention.
 *  Children mount on first open (markdown cost); a segment
 *  with no reasoning renders its tool group directly. */
function SegmentGroup({ streaming, attention, summary, anchors, children }: {
  streaming: boolean; attention: boolean; summary: string;
  anchors?: string[];
  children: React.ReactNode;
}) {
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
  return (
    <details className="rx-reasoning-group rx-segment-group"
      data-slot="segment-group" open={open}
      data-rx-group-anchors={anchors?.length ? anchors.join(" ") : undefined}
      onToggle={(e) => {
        const next = (e.currentTarget as HTMLDetailsElement).open;
        setOpen(next);
        if (next) setMounted(true);
      }}>
      <summary className={streaming
        ? "rx-shimmer rx-segment-summary" : "rx-segment-summary"}>
        {summary}
      </summary>
      {mounted ? children : null}
    </details>
  );
}
// Message index lookup cached per messages-array identity:
// selectors run per mounted message per store update, and a
// findIndex each made reload hydration O(messages^2).
const messageIndexCache = new WeakMap<object, Map<string, number>>();
function messageIndex(messages: readonly any[], id: string): number {
  let byId = messageIndexCache.get(messages as object);
  if (!byId) {
    byId = new Map(messages.map((m: any, i: number) => [m?.id, i]));
    messageIndexCache.set(messages as object, byId);
  }
  return byId.get(id) ?? -1;
}

// Summary-first history: full parts for a persisted message,
// fetched once on first expand and shared by its steps.
const fullPartsCache = new Map<string, Promise<any[] | null>>();
function fetchFullParts(
  agent: RaxorHttpAgent, conversationId: string, messageId: string,
): Promise<any[] | null> {
  const key = `${conversationId}:${messageId}`;
  let pending = fullPartsCache.get(key);
  if (!pending) {
    pending = agent.rest(
      `/conversations/${encodeURIComponent(conversationId)}`
      + `/messages/${encodeURIComponent(messageId)}/parts`)
      .then(async (res: Response) => {
        if (!res.ok) return null;
        const body = await res.json().catch(() => null);
        const parts = body?.parts_json ?? body?.parts;
        return Array.isArray(parts) ? parts : null;
      })
      .catch(() => null);
    fullPartsCache.set(key, pending);
  }
  return pending;
}

/** Compaction note; summary body may be summary-stubbed in
 *  history and fetched on first open. */
function CompactionNote({ data, fetchFullPart }: {
  data: any;
  fetchFullPart: () => Promise<any | null>;
}) {
  const [summary, setSummary] = useState<string | null>(
    data?.summary ?? null);
  const stubbed = !data?.summary && data?._rx_stub;
  return (
    <div className="rx-approval-note" role="note"
      data-slot="compaction-note">
      {data?.detail ?? "Context compacted"}
      {summary || stubbed ? (
        <details data-slot="compaction-summary"
          onToggle={(e) => {
            if ((e.currentTarget as HTMLDetailsElement).open
                && !summary) {
              void fetchFullPart().then((part: any) => {
                if (part?.data?.summary) setSummary(part.data.summary);
              }).catch(() => { /* note stands */ });
            }
          }}>
          <summary>Structured summary</summary>
          <pre>{summary ?? "Loading…"}</pre>
        </details>
      ) : null}
    </div>
  );
}

function MessageView() {
  const { agent, conversationId, standaloneTools } = React.useContext(MessageCtx)!;
  const aui = useAui();
  const isRunning = useAuiState((st: any) => !!st.thread?.isRunning);
  const isLast = useAuiState((st: any) => {
    const msgs = st.thread?.messages ?? [];
    return msgs.length > 0
      && msgs[msgs.length - 1]?.id === st.message?.id;
  });
  const [editing, setEditing] = useState(false);
  const [editText, setEditText] = useState("");
  // C1: branch identity + visible-path parent + plain user text.
  const branchKey = useAuiState((st: any) => {
    const msgs = st.thread?.messages ?? [];
    const idx = messageIndex(msgs, st.message?.id);
    const mine = idx >= 0 ? msgs[idx] : st.message;
    const parentId = idx > 0 ? msgs[idx - 1].id : "";
    const custom = mine?.metadata?.custom ?? {};
    const text = (mine?.content ?? [])
      .filter((part: any) => part?.type === "text")
      .map((part: any) => part.text ?? "").join("\n");
    return [parentId, custom.branchId ?? "", custom.editedFromMessageId ?? "",
      custom.branchSessionMode ?? "", text].join("\u0001");
  });
  const [parentIdRaw, branchId, editedFrom, branchMode, userText] =
    branchKey.split("\u0001");
  const parentId = parentIdRaw || null;
  const messageId = useAuiState((st: any) => String(st.message?.id ?? ""));
  // Tool/auto-granted-note kind per part index, so a folded group
  // reports call count + auto-granted badge without counting the
  // folded notes as calls (live/reload parity, LI 2026-12-29).
  const partKinds = useAuiState((st: any) =>
    encodePartKinds(st.message?.parts));
  const noticeLabelsKey = useAuiState((st: any) =>
    encodeNoticeLabels(st.message?.parts));
  const reasoningLinesKey = useAuiState((st: any) =>
    encodeReasoningLines(st.message?.parts));
  const toolAnchorsKey = useAuiState((st: any) =>
    encodeToolAnchors(st.message?.parts, st.message?.id));
  const anchorsFor = (indices: readonly number[]): string[] => {
    try {
      const all: string[] = JSON.parse(toolAnchorsKey);
      return indices.map((i) => all[i]).filter(Boolean);
    } catch { return []; }
  };
  // Expand-time full part for summary-stubbed history parts,
  // matched by toolCallId (tool) or part index (reasoning/data).
  const fetchFullPartFor = (
    match: (p: any) => boolean, index?: number,
  ) => async () => {
    if (!messageId) return null;
    const parts = await fetchFullParts(agent, conversationId, messageId);
    if (!parts) return null;
    if (index !== undefined && parts[index] && match(parts[index]))
      return parts[index];
    return parts.find(match) ?? null;
  };
  // Transient raxor.prefill heartbeat (local-model KV prefill):
  // CUSTOM events fold into live data parts; show only the latest,
  // only while streaming and before any text/tool output follows.
  // Finish clears it (not running); it is never persisted.
  // Rendered once below the parts (data parts carry no index to
  // dedupe by), so identical heartbeats can never stack.
  // Cancelled/incomplete turn: animated dots must stop and show a
  // static cancelled icon instead (LI 2026-12-28 screenshot: the
  // three-dot indicator + prefill row kept moving after cancel).
  const messageStatus = useAuiState((st: any) => {
    const msgs = st.thread?.messages ?? [];
    const mine = msgs[messageIndex(msgs, st.message?.id)] ?? st.message;
    const status = mine?.status ?? st.message?.status ?? {};
    return `${status.type ?? ""}|${status.reason ?? ""}`;
  });
  const [statusType, statusReason] = messageStatus.split("|");
  const turnCancelled = statusType === "incomplete"
    && (statusReason === "cancelled" || statusReason === "canceled");
  const turnIncomplete = statusType === "incomplete";
  const visiblePrefillKey = useAuiState((st: any) => {
    const msgs = st.thread?.messages ?? [];
    const mine = msgs[messageIndex(msgs, st.message?.id)] ?? st.message;
    const status = mine?.status ?? {};
    const cancelled = status.type === "incomplete"
      && (status.reason === "cancelled" || status.reason === "canceled");
    const idx = visiblePrefillIndex(mine?.content,
      !!st.thread?.isRunning || cancelled);
    return idx >= 0 ? JSON.stringify(mine.content[idx]?.data ?? {}) : "";
  });
  const saveEdit = () => {
    const text = editText.trim();
    if (!text || isRunning) return;
    setEditing(false);
    if (text === userText.trim()) return;
    // Fork: edited message appends as a sibling of the original
    // (same parent); the transport declares the fork to the server
    // on this run only, which forks branch + ACP session semantics.
    const newBranchId = crypto.randomUUID();
    // No parentMessageId claim: the visible parent may carry a live
    // runtime id that differs from the persisted row id; the server
    // derives the fork parent from the edited message itself.
    agent.prepareBranchFork({
      editedFromMessageId: messageId,
      branchId: newBranchId,
    });
    (aui as any).thread.append({
      parentId,
      sourceId: messageId,
      role: "user",
      content: [{ type: "text", text }],
      metadata: { custom: {
        branchId: newBranchId,
        editedFromMessageId: messageId,
        parentMessageId: parentId,
      } },
    });
  };
  const msgAnchor = messageId ? `message:${messageId}` : undefined;
  // B9: persisted created_at (metadata.custom) or runtime createdAt;
  // day separator when the previous message is another day; elapsed
  // from run timing (history) or stream timing (live, set once).
  const metaKey = useAuiState((st: any) => {
    const msgs = st.thread?.messages ?? [];
    const idx = messageIndex(msgs, st.message?.id);
    const mine = idx >= 0 ? msgs[idx] : st.message;
    const prev = idx > 0 ? msgs[idx - 1] : null;
    const at = (m: any) => m?.metadata?.custom?.raxorCreatedAt
      ?? (m?.createdAt ? new Date(m.createdAt).toISOString() : "");
    const elapsed = mine?.metadata?.custom?.elapsedMs
      ?? mine?.metadata?.timing?.totalStreamTime ?? "";
    return `${at(mine)}|${prev ? at(prev) : ""}|${elapsed}`;
  });
  const [atIso, prevIso, elapsedRaw] = metaKey.split("|");
  const at = atIso ? new Date(atIso) : null;
  const prevAt = prevIso ? new Date(prevIso) : null;
  const showDay = !!at && (!prevAt || !sameDay(at, prevAt));
  const elapsedMs = elapsedRaw ? Number(elapsedRaw) : NaN;
  const timeLabel = at && !Number.isNaN(at.getTime())
    ? formatMessageTime(at) : "";
  // Grouping: groupPartByType for tool/reasoning/standalone, plus
  // auto-granted approval notes folded into group-tool so live
  // (notes appended after calls) and reload (notes interleaved
  // with calls) render the same drawer + badge, never a second
  // shield-note list. The base helper's memo fingerprint is
  // carried over so GroupedParts keeps its tree memo.
  const baseGroupBy = groupPartByType({
    reasoning: ["group-segment", "group-reasoning"],
    // Standalone display: registered standalone/human/
    // generative tools, plus host display:"standalone"
    // tools, stay outside the folded group. Delegate
    // (sub-agent) calls fold separately as tasks.
    "standalone-tool-call": [],
    ...Object.fromEntries(Object.keys(standaloneTools ?? {})
      .map((name) => [`tool-call:${name}`, []])),
    "tool-call:delegate": ["group-segment", "group-task"],
    "tool-call": ["group-segment", "group-tool"],
  } as any);
  const toolGroupBy = ((part: any, context: any) =>
    toolGroupPath(part, baseGroupBy(part, context))) as any;
  const groupByMemoKey = Symbol.for("@assistant-ui/groupBy.memoKey");
  if ((baseGroupBy as any)[groupByMemoKey] !== undefined)
    toolGroupBy[groupByMemoKey] =
      `${(baseGroupBy as any)[groupByMemoKey]}:fold-auto-granted`;
  return (
    <MessagePrimitive.Root className="rx-msg">
      {showDay ? (
        <div className="rx-day-separator" role="separator"
          aria-label={daySeparatorLabel(at!)}>
          <span>{daySeparatorLabel(at!)}</span>
        </div>
      ) : null}
      <MessagePrimitive.If user>
        <div className="rx-bubble rx-bubble-user" dir="auto" data-rx-anchor={msgAnchor}>
          {/* Live-sent attachments ride on message.attachments;
              after reload they return as image/file content parts. */}
          <MessagePrimitive.Attachments>
            {() => (
              <span className="rx-attachment rx-attachment-sent">
                <AttachmentPrimitive.unstable_Thumb className="rx-attachment-thumb" />
                <AttachmentPrimitive.Name />
              </span>
            )}
          </MessagePrimitive.Attachments>
          <MessagePrimitive.Parts components={{
            Text: () => <MarkdownTextPrimitive components={{ SyntaxHighlighter: MarkdownCodeHighlighter }} />,
            Image: (part: any) => part.image ? (
              <img className="rx-image-part" src={part.image}
                alt={part.filename ?? "attachment"} />
            ) : null,
            File: (part: any) => (
              <div className="rx-file-part">
                <Paperclip size={14} aria-hidden /> {part.filename ?? "file"}
                {part.data ? (
                  <a href={part.data} download={part.filename ?? "file"}> download</a>
                ) : null}
              </div>
            ),
          }} />
        </div>
        {editing ? (
          <div className="rx-edit-box">
            <textarea className="rx-edit-input" dir="auto" rows={3}
              aria-label="Edit message" value={editText}
              onChange={(e) => setEditText(e.target.value)} />
            <div className="rx-edit-actions">
              <span className="muted">Saving forks a new branch; the
                original is retained.</span>
              <button type="button" className="rx-action"
                onClick={() => setEditing(false)}>Cancel edit</button>
              <button type="button" className="rx-action rx-edit-save"
                disabled={!editText.trim() || isRunning}
                onClick={saveEdit}>Save &amp; branch</button>
            </div>
          </div>
        ) : null}
        <div className="rx-user-footer">
          {editedFrom ? (
            <span className="rx-branch-chip" data-slot="branch-chip"
              title={branchSessionLabel(branchMode) ?? undefined}>
              Edited · new branch
              {branchMode ? ` · ${branchMode}` : ""}
            </span>
          ) : branchId && branchId !== "main" ? (
            <span className="rx-branch-chip" data-slot="branch-chip">
              branch</span>
          ) : null}
          {timeLabel ? (
            <time className="rx-msg-time rx-msg-time-user"
              dateTime={atIso}>{timeLabel}</time>
          ) : null}
          <BranchPickerPrimitive.Root className="rx-branch" hideWhenSingleBranch>
            <BranchPickerPrimitive.Previous className="rx-action" aria-label="Previous branch"><ChevronLeft size={14} /></BranchPickerPrimitive.Previous>
            <BranchPickerPrimitive.Number />/<BranchPickerPrimitive.Count />
            <BranchPickerPrimitive.Next className="rx-action" aria-label="Next branch"><ChevronRight size={14} /></BranchPickerPrimitive.Next>
          </BranchPickerPrimitive.Root>
          {!editing ? (
            <button type="button" className="rx-action" aria-label="Edit message"
              title="Edit message (forks a new branch)"
              disabled={isRunning}
              onClick={() => { setEditText(userText); setEditing(true); }}>
              <PenLine size={14} />
            </button>
          ) : null}
        </div>
      </MessagePrimitive.If>
      <MessagePrimitive.If assistant>
        <div className="rx-bubble rx-bubble-assistant" dir="auto" data-rx-anchor={msgAnchor}>
          <MessagePrimitive.GroupedParts groupBy={toolGroupBy}>
            {({ part, children }: any) => {
              switch (part.type) {
                case "group-segment": {
                  let reasoningLines: string[] = [];
                  try { reasoningLines = JSON.parse(reasoningLinesKey); }
                  catch { reasoningLines = []; }
                  const seg = summarizeSegmentIndices(
                    partKinds, part.indices, reasoningLines);
                  // Tool-only segment: the tool drawer is the
                  // fold; no extra layer. Small segment (<=3
                  // calls, one thought): reasoning folds alone
                  // below, tool rows stay visible progress.
                  if (seg.reasoning === 0
                      || (seg.tools <= 3 && seg.reasoning === 1))
                    return <>{children}</>;
                  return (
                    <SegmentGroup streaming={isRunning && isLast}
                      attention={toolGroupAttention(part.counts, part.status)}
                      anchors={anchorsFor(part.indices)}
                      summary={segmentSummaryLabel(seg,
                        isRunning && isLast)}>
                      {children}
                    </SegmentGroup>
                  );
                }
                case "group-reasoning": {
                  let reasoningLines: string[] = [];
                  try { reasoningLines = JSON.parse(reasoningLinesKey); }
                  catch { reasoningLines = []; }
                  const seg = summarizeSegmentIndices(
                    partKinds, part.indices, reasoningLines);
                  return (
                    <SegmentGroup streaming={isRunning && isLast}
                      attention={false}
                      summary={segmentSummaryLabel(
                        { ...seg, tools: 0 }, isRunning && isLast)}>
                      {children}
                    </SegmentGroup>
                  );
                }
                case "group-tool":
                case "group-task": {
                  // Indices include folded auto-granted notes;
                  // count calls and notes separately and take
                  // the notes back out of the done tally.
                  let noticeLabels: string[] = [];
                  try { noticeLabels = JSON.parse(noticeLabelsKey); }
                  catch { noticeLabels = []; }
                  const summary = summarizeToolGroupIndices(
                    partKinds, part.indices, noticeLabels);
                  const counts = part.counts ? {
                    ...part.counts,
                    complete: Math.max(0,
                      (part.counts.complete ?? 0) - summary.autoGranted
                      - summary.notices - summary.heartbeats),
                  } : part.counts;
                  return (
                    <ToolCallGroup count={summary.tools}
                      counts={counts} status={part.status}
                      autoGranted={summary.autoGranted}
                      notices={summary.notices}
                      latestNotice={summary.latestNotice}
                      anchors={anchorsFor(part.indices)}
                      task={part.type === "group-task"}>
                      {children}
                    </ToolCallGroup>
                  );
                }
                case "text":
                  return (
                    <div data-rx-anchor={messageId
                      ? `part:${messageId}:text:${part.index ?? ""}` : undefined}>
                      <AssistantMarkdown />
                    </div>
                  );
                case "reasoning":
                  return (
                    <div data-rx-anchor={messageId
                      ? `part:${messageId}:reasoning:${part.index ?? ""}` : undefined}>
                      <ReasoningText {...part}
                        fetchFullPart={fetchFullPartFor(
                          (p: any) => p?.type === "reasoning",
                          part.index)} />
                    </div>
                  );
                case "tool-call":
                  // Legacy history: pre-fix CUSTOM acp.session_update
                  // parts must never render (spec-sheet spam).
                  if (String(part.toolName ?? "").startsWith("acp.")) return null;
                  if (part.toolUI) return part.toolUI;
                  const hostTool = standaloneTools?.[String(part.toolName ?? "")];
                  if (hostTool?.render) {
                    let hostArgs = part.args;
                    if (!hostArgs && part.argsText) {
                      try { hostArgs = JSON.parse(part.argsText); }
                      catch { hostArgs = undefined; }
                    }
                    return (
                      <div className="rx-tool-standalone"
                        data-slot="tool-standalone"
                        data-rx-anchor={messageId && part.toolCallId
                          ? `tool:${messageId}:${part.toolCallId}` : undefined}>
                        {hostTool.render({ args: hostArgs,
                          result: part.result, status: part.status })}
                      </div>
                    );
                  }
                  return (
                    <ToolTimelineStep {...part}
                      fetchFullPart={fetchFullPartFor((p: any) =>
                        p?.type === "tool-call"
                        && p.toolCallId === part.toolCallId, part.index)}
                      anchor={messageId && part.toolCallId
                        ? `tool:${messageId}:${part.toolCallId}` : undefined} />
                  );
                case "image":
                  return part.image ? (
                    <img className="rx-image-part" src={part.image} alt={part.filename ?? "image"} />
                  ) : null;
                case "file":
                  return (
                    <div className="rx-file-part">
                      <Paperclip size={14} aria-hidden /> {part.filename ?? "file"}
                      {part.data ? (
                        <a href={part.data} download={part.filename ?? "file"}> download</a>
                      ) : null}
                    </div>
                  );
                case "data":
                  if (String(part.name ?? "").startsWith("acp")) return null;
                  // Approval CUSTOM events -> muted shield note, never
                  // a spec-sheet card; unknown raxor.* stays state-only.
                  // Wave A LLM tool gate: live approval card deciding
                  // via REST while the loop stream stays open.
                  if (part.name === "raxor.approval.requested"
                      && part.data?.llmTool)
                    return <LlmToolApprovalCard agent={agent} data={part.data} />;
                  // Auto-granted notes are folded into the tool
                  // group badge/summary (groupBy above); the leaf
                  // itself renders nothing. Empty fragment, not
                  // null, so no registered data UI takes over.
                  if (isAutoGrantedApprovalPart(part)) return <></>;
                  if (String(part.name ?? "").startsWith("raxor.approval."))
                    return <ApprovalNote name={part.name} data={part.data} />;
                  if (part.name === "raxor.compaction")
                    return <CompactionNote data={part.data}
                      fetchFullPart={fetchFullPartFor((p: any) =>
                        p?.type === "data"
                        && p.name === "raxor.compaction", part.index)} />;
                  // Transient prefill heartbeat parts never render
                  // inline (they would stack); the latest one is
                  // shown once below the parts while streaming.
                  if (part.name === "raxor.prefill") return <></>;
                  if (part.name === "raxor.steer")
                    return <div className="rx-approval-note rx-steer-applied"
                      role="note" data-slot="steer-note">
                      {part.data?.applied === false
                        ? (part.data?.detail
                          ?? "Steering message was not applied")
                        : <>Steered{part.data?.turn
                            ? ` at turn ${part.data.turn}` : ""}:{" "}
                            <span dir="auto">{part.data?.text ?? ""}</span></>}
                    </div>;
                  if (part.name === "raxor.retry")
                    return <div className="rx-approval-note" role="note"
                      data-slot="retry-note">
                      {part.data?.detail ?? "Retrying provider request"}
                    </div>;
                  if (part.name === "raxor.resume")
                    return <ResumeContinueButton detail={part.data?.detail} />;
                  if (part.name === "raxor.notice")
                    return <div data-slot="run-notice">
                      <ResumeContinueButton
                        detail={part.data?.text} />
                    </div>;
                  // C1 labelled branch/session-mode note.
                  if (part.name === "raxor.branch")
                    return <div className="rx-branch-note" role="note"
                      data-slot="branch-note">
                      {part.data?.label ?? "branch"}
                    </div>;
                  // B8 citations: producer-sent, server-validated;
                  // malformed payloads render nothing (state-only).
                  if (part.name === "raxor.sources")
                    return <SourcesView data={part.data} />;
                  // C3 generative UI: static allowlist only
                  // (table/spec-sheet/bar-chart), server-validated;
                  // invalid payloads render nothing (state-only).
                  if (part.name === "raxor.generative")
                    return <GenerativeView data={part.data} />;
                  if (part.name === "raxor.artifact")
                    return <ArtifactCard data={part.data}
                      onDownload={(id, name) => void downloadArtifact(agent, id, name)}
                      fetchBlob={async (id) => {
                        const r = await agent.rest(`/artifacts/${id}/download`);
                        return r.ok ? r.blob() : null;
                      }}
                      fetchEntries={async (id) => {
                        const r = await agent.rest(`/artifacts/${id}/entries`);
                        return r.ok ? items(await r.json()) : [];
                      }} />;
                  if (String(part.name ?? "").startsWith("raxor.elicitation."))
                    return <div className="rx-approval-note" role="note">
                      Agent question{part.data?.action
                        ? `: ${part.data.action}` : " asked"}
                      {part.data?.content
                        ? <span className="muted"> · {JSON.stringify(part.data.content)}</span>
                        : null}
                    </div>;
                  if (String(part.name ?? "").startsWith("raxor.")) return null;
                  return <DataPartView name={part.name} data={part.data} />;
                case "indicator":
                  if (statusType === "complete") return null;
                  if (turnCancelled || turnIncomplete || !isRunning)
                    return <div className="rx-typing rx-cancelled-status"
                      role="status" data-slot="cancelled-indicator"
                      aria-label={turnCancelled
                        ? "Turn cancelled" : "Turn ended"}>
                      <Ban size={14} aria-hidden />
                      <span>{turnCancelled ? "Cancelled" : "Ended"}</span>
                    </div>;
                  return <div className="rx-typing" aria-label="Agent is working">
                    <span className="rx-typing-dots" aria-hidden><i /><i /><i /></span>
                  </div>;
                default:
                  return null;
              }
            }}
          </MessagePrimitive.GroupedParts>
          {visiblePrefillKey ? (
            <PrefillStatusView data={JSON.parse(visiblePrefillKey)}
              cancelled={turnCancelled} />
          ) : null}
          <MessagePrimitive.Error>
            <ErrorPrimitive.Root className="rx-error">
              <ErrorPrimitive.Message />
              <ActionBarPrimitive.Reload className="rx-error-retry">Retry</ActionBarPrimitive.Reload>
            </ErrorPrimitive.Root>
          </MessagePrimitive.Error>
          <div className="rx-msg-footer">
            <ActionBarPrimitive.Root className="rx-actions" hideWhenRunning autohide="not-last">
              <ActionBarPrimitive.Copy className="rx-action" aria-label="Copy message" title="Copy">
                <AuiIf condition={(st: any) => st.message.isCopied}>
                  <Check size={14} className="rx-copied" />
                </AuiIf>
                <AuiIf condition={(st: any) => !st.message.isCopied}>
                  <Copy size={14} />
                </AuiIf>
              </ActionBarPrimitive.Copy>
              <ActionBarPrimitive.FeedbackPositive className="rx-action" aria-label="Good response" title="Good response">
                <ThumbsUp size={14} />
              </ActionBarPrimitive.FeedbackPositive>
              <FeedbackDialogButton onSubmit={(comment, messageId) => {
                void agent.rest(`/messages/${messageId}/feedback`, {
                  method: "POST",
                  body: JSON.stringify({ type: "negative", comment, conversation_id: conversationId }),
                }).catch(() => undefined);
              }} />
              <ActionBarPrimitive.Reload className="rx-action" aria-label="Regenerate response" title="Regenerate">
                <RefreshCw size={14} />
              </ActionBarPrimitive.Reload>
              <MoreActions />
            </ActionBarPrimitive.Root>
            {timeLabel ? (
              <time className="rx-msg-time" dateTime={atIso}
                title={at?.toLocaleString()}>
                {timeLabel}
                {Number.isFinite(elapsedMs) && elapsedMs > 0
                  ? <span className="rx-msg-elapsed"> · {formatElapsed(elapsedMs)}</span>
                  : null}
              </time>
            ) : null}
            <BranchPickerPrimitive.Root className="rx-branch" hideWhenSingleBranch>
              <BranchPickerPrimitive.Previous className="rx-action" aria-label="Previous branch"><ChevronLeft size={14} /></BranchPickerPrimitive.Previous>
              <BranchPickerPrimitive.Number />/<BranchPickerPrimitive.Count />
              <BranchPickerPrimitive.Next className="rx-action" aria-label="Next branch"><ChevronRight size={14} /></BranchPickerPrimitive.Next>
            </BranchPickerPrimitive.Root>
          </div>
        </div>
      </MessagePrimitive.If>
    </MessagePrimitive.Root>
  );
}

// Static empty-state starter chips only — NOT generated follow-ups.
// C4 closed 2026-12-24: RAXOR generates no follow-up suggestions;
// suggestion cards render only agent-sent prompt_suggestions_update.
const SUGGESTIONS = ["Summarize this workspace", "Run the tests", "Explain the workflow"];

async function downloadArtifact(agent: RaxorHttpAgent, id: string, name: string) {
  const r = await agent.rest(`/artifacts/${id}/download`);
  if (!r.ok) return;
  const url = URL.createObjectURL(await r.blob());
  const link = document.createElement("a");
  link.href = url; link.download = name; link.click();
  URL.revokeObjectURL(url);
}

function humanizeError(raw: string): string {
  let msg = raw;
  for (let i = 0; i < 3; i++) {
    const m = msg.match(/\{[\s\S]*\}/);
    if (!m) break;
    try {
      const parsed = JSON.parse(m[0]);
      const inner = parsed.message ?? parsed.error;
      if (typeof inner !== "string" || inner === msg) break;
      msg = inner;
    } catch { break; }
  }
  if (/Directory path must be absolute/.test(msg))
    return "Agent session failed: workspace path must be absolute. " +
      "Register an absolute workspace root, or restart the server (current builds absolutize the lake dir).";
  return msg.replace(/^HTTP \d+:\s*/, "").replace(/^ACP [^:]+ error:\s*/, "Agent error: ");
}

interface ChatContext {
  conversationId: string;
  conversationTitle?: string;
  profileId: string;
  profiles: Profile[];
  agents: AgentInfo[];
  workspaceFiles: string[];
  /** Folded ACP state seeded via REST before the first run. */
  acpSeed?: any;
  onAcpSeed: (state: any) => void;
  onSessionInfo: (title: string) => void;
  onNewConversation: () => void;
  onSelectProfile?: (id: string) => void;
  onTheme: (t: Theme) => void;
  /** Bumped when the workflow dialog publishes/renames/archives a
   *  template, so the `/r` slash menu refetches instead of showing
   *  stale names until the conversation/profile changes. */
  templatesVersion?: number;
  liveAcp?: any;
  onLiveAcp: (acp: any) => void;
  /** A6: mounted runtime's approval decider, for the queue dialog. */
  onRegisterDecider: (decide: ((id: string, d: string,
    grant?: ApprovalGrant) => Promise<void>) | null) => void;
  /** B7: mounted composer's text setter, for prompt-library insert. */
  onRegisterComposer: (setText: ((text: string) => void) | null) => void;
  /** C2 host frontend tools. */
  frontendTools?: RaxorFrontendTool[];
  /** Selected profile is executor_kind=workflow: composer hint +
   *  template params form (null for ACP profiles). */
  workflowComposer?: {
    profileName: string;
    templateId: string;
    revisionPolicy: string;
    specs: WorkflowParamSpec[];
    values: Record<string, string>;
    error: string;
    onChange: (name: string, value: string) => void;
  } | null;
}

/** Inside the runtime provider: lift AG-UI state (/acp) to Chat for the
 *  slash palette, report session_info titles, expose composer setter. */
function AcpStateBridge({ onState, onSessionInfo, composerRef }: {
  onState: (acp: any) => void;
  onSessionInfo: (title: string) => void;
  composerRef: React.MutableRefObject<((text: string) => void) | null>;
}) {
  const state = useAgUiState<any>();
  const aui = useAui();
  const lastTitle = useRef("");
  const lastAcp = useRef<any>(undefined);
  useEffect(() => {
    composerRef.current = (text: string) => {
      try { (aui as any).thread.composer().setText(text); } catch { /* not ready */ }
    };
  }, [aui, composerRef]);
  useEffect(() => {
    // Only lift actual ACP changes: context/prefill STATE_DELTA
    // updates create a new state object with the same acp slice,
    // and lifting those re-rendered the whole shell per delta.
    if (state?.acp && state.acp !== lastAcp.current) {
      lastAcp.current = state.acp;
      onState(state.acp);
    }
    const title = state?.acp?.sessionInfo?.title;
    if (title && title !== lastTitle.current) {
      lastTitle.current = title;
      onSessionInfo(title);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [state]);
  return null;
}

/** C1: persist the visible branch head (debounced, only when not
 *  running) so BranchPicker navigation survives reload. Server runs
 *  also update active head; this covers pure navigation. */
function BranchHeadBridge({ agent, conversationId }: {
  agent: RaxorHttpAgent; conversationId: string;
}) {
  const headKey = useAuiState((st: any) => {
    const msgs = st.thread?.messages ?? [];
    const last = msgs[msgs.length - 1];
    // Live assistant ids are client-generated optimistic ids; the
    // persisted server id is the AG-UI wire id in metadata. PATCHing
    // the local id stored a head that matches no row, so reload
    // always fell back to the newest branch (navigator appeared
    // broken). Skip optimistic messages with no wire id yet.
    const wireId = last?.metadata?.custom?.agui?.messageId;
    const headId = wireId ?? (last?.metadata?.isOptimistic ? "" : last?.id ?? "");
    return `${st.thread?.isRunning ? "run" : "idle"}|${headId}`;
  });
  const lastSent = useRef("");
  useEffect(() => {
    const [state, headId] = headKey.split("|");
    if (state !== "idle" || !headId || headId === lastSent.current) return;
    const t = setTimeout(() => {
      lastSent.current = headId;
      void agent.rest(`/conversations/${encodeURIComponent(conversationId)}`, {
        method: "PATCH",
        body: JSON.stringify({ active_head_message_id: headId }),
      }).catch(() => undefined);
    }, 600);
    return () => clearTimeout(t);
  }, [headKey, agent, conversationId]);
  return null;
}

/** Attachment adapter backed by the artifact lake (ADR §8): files upload to
 *  POST /api/v1/artifacts on send; the prompt carries the artifact reference
 *  (plus inline text for small text files, data URL for images). */
class ArtifactAttachmentAdapter {
  accept = "*";
  constructor(private agent: RaxorHttpAgent, private conversationId: string) {}
  async add({ file }: { file: File }) {
    return {
      id: crypto.randomUUID(),
      type: file.type.startsWith("image/") ? "image" : "file",
      name: file.name,
      contentType: file.type,
      file,
      status: { type: "requires-action", reason: "composer-send" } as const,
    };
  }
  async remove() {}
  async send(attachment: any) {
    const file: File = attachment.file;
    const form = new FormData();
    form.append("file", file);
    form.append("conversation_id", this.conversationId);
    form.append("name", file.name);
    const res = await this.agent.rest("/artifacts", { method: "POST", body: form });
    if (!res.ok) throw new Error(`artifact upload failed (${res.status})`);
    const artifact = await res.json();
    const content: any[] = [{
      type: "text",
      text: `[attachment: ${file.name} -> artifact ${artifact.id} (${artifact.byte_size ?? file.size} bytes, ${file.type || "unknown type"})]`,
    }];
    if (file.type.startsWith("text/") && file.size < 65536) {
      content.push({ type: "text", text: await file.text() });
    }
    // A5: attachments travel as real content parts (image/file), not
    // just the text reference — the bridge maps them to ACP prompt
    // blocks. Inline cap keeps prompt payloads sane; larger files
    // stay lake-only via the text reference above.
    if (file.size < 1024 * 1024) {
      const dataUrl = await new Promise<string>((resolve) => {
        const r = new FileReader();
        r.onload = () => resolve(String(r.result));
        r.readAsDataURL(file);
      });
      if (file.type.startsWith("image/")) {
        content.push({ type: "image", image: dataUrl, filename: file.name });
      } else {
        content.push({ type: "file", data: dataUrl, filename: file.name,
          mimeType: file.type || "application/octet-stream" });
      }
    }
    return { ...attachment, status: { type: "complete" } as const, content };
  }
}

/** B1 discoverability: the placeholder itself advertises queueing
 *  while a run streams (LI 2026-12-25 couldn't find how to queue —
 *  the old control was an icon-only button with a tooltip). Must
 *  render inside AssistantRuntimeProvider to read thread state. */
function QueueAwareComposerInput({ workflow = false, llm = false,
  dispatchMode = "queue" }: {
  workflow?: boolean;
  llm?: boolean;
  dispatchMode?: DispatchMode;
}) {
  const isRunning = useAuiState((st: any) => !!st.thread?.isRunning);
  return (
    <ComposerPrimitive.Input
      className="rx-composer-input"
      dir="auto"
      onKeyDown={(e: any) => {
        // Enter must honour the selected mid-run dispatch mode.
        // assistant-ui's default Enter submits to its queue while
        // running, bypassing DispatchControls entirely — Parallel
        // (owner 2027-01-02) showed a QUEUED chip instead of
        // starting an independent run. Route Enter through the
        // same dispatch-send button the click path uses.
        // Shift+Enter = newline; IME composition and slash/@
        // trigger selection keep their Enter.
        if (!isRunning || dispatchMode === "queue") return;
        if (e.key !== "Enter" || e.shiftKey
            || e.nativeEvent?.isComposing) return;
        const value = String(e.currentTarget?.value ?? "");
        if (!value.trim() || value.trimStart().startsWith("/")) return;
        e.preventDefault();
        e.stopPropagation();
        document.querySelector<HTMLButtonElement>(
          '[data-slot="dispatch-send"]')?.click();
      }}
      placeholder={isRunning
        ? dispatchMode === "parallel"
          ? "Parallel follow-up… (independent run now)"
          : dispatchMode === "steer"
            ? "Steer the running loop… (applies at next turn boundary)"
            : dispatchMode === "auto"
              ? "Follow-up… (coordinator guesses queue/steer/parallel)"
              : llm
                ? "Queue or Steer a follow-up… (Steer injects at next turn boundary)"
                : "Queue a follow-up… (sends when run finishes)"
        : workflow
          ? "Send a prompt to run the workflow…"
          : llm
            ? "Send a message to the direct LLM…"
            : "Send a message…  (/ commands, /r[workflow] runs a workflow, @ mentions)"}
      aria-label="Message"
      rows={1}
    />
  );
}


/** Resolved-params preview for a `/r[workflow] prompt` invocation:
 *  explicit > prompt-inferred > declared defaults, shown in the
 *  composer before send (server re-resolves authoritatively). */
function SlashParamsPreview({ templates }: {
  templates: SlashWorkflowTemplate[];
}) {
  const text = useAuiState((st: any) =>
    String(st.composer?.text ?? st.thread?.composer?.text ?? ""));
  const resolved = slashParamsPreview(text, templates);
  if (!resolved) return null;
  return (
    <div className="rx-slash-params-preview" data-slot="slash-params-preview"
      role="status" aria-label="Resolved workflow parameters">
      {resolved.preview}
    </div>
  );
}

/** B1 cancel-drains-queue: upstream assistant-ui deliberately
 *  PAUSES the message queue on a user cancel instead of draining
 *  it — react-ag-ui's onCancel calls queue.notifyCancelled()
 *  before aborting, and @assistant-ui/core's queue then keeps the
 *  pending items visible but undispatched on the cancelled run's
 *  settle ("the next explicit send or run start re-arms
 *  draining"). RAXOR's contract is the opposite: Stop ends the
 *  current run and the next queued message sends, in order.
 *  There is no public resume/drain API on the queue (move/edit/
 *  remove/release do not clear the paused flag; only a fresh
 *  enqueue — push — or a run-start busy edge does), so on the
 *  running→idle edge with items still queued we re-arm with a
 *  sacrificial empty enqueue and remove it on the next render
 *  (composer queue state only refreshes through React, so a
 *  synchronous id diff reads stale state and misses it — the
 *  empty item then dispatches as a blank user bubble). Removal
 *  lands a render after enqueue, long before the sacrificial
 *  item could dispatch: it sits in the queue lane behind every
 *  real item, and dispatch needs a further idle edge. The real
 *  queued items
 *  are never touched, so their attachments, metadata and order
 *  survive exactly; dispatch itself still goes through the
 *  queue's own busy gate, so a settle parked on an approval/
 *  elicitation interrupt (queueBusy stays true, no idle edge)
 *  still holds the queue until the gate is decided. Watching
 *  the settle edge rather than the Stop button also covers
 *  Escape-to-cancel in the composer, which calls the same
 *  composer.cancel(). On a natural finish this is a no-op in
 *  effect: the queue was never paused and its idle edge drains
 *  the head as before. Must render inside
 *  AssistantRuntimeProvider. */
function QueueDrainOnSettle() {
  const aui = useAui();
  const settleKey = useAuiState((st: any) => {
    const queue = st.composer?.queue ?? st.thread?.composer?.queue ?? [];
    return `${st.thread?.isRunning ? "run" : "idle"}|${
      queue.map((q: any) => q.id).join(",")}`;
  });
  const wasRunning = useRef(false);
  // Queue ids present just before a sacrificial enqueue; the next
  // render's queue diff against this set identifies the empty
  // re-arm item to remove. Prompt must also be empty so a real
  // message queued in the same render window is never removed.
  const sacrificialBefore = useRef<Set<string> | null>(null);
  useEffect(() => {
    const [state, idsRaw] = settleKey.split("|");
    const running = state === "run";
    const fell = wasRunning.current && !running;
    wasRunning.current = running;
    const queuedIds = idsRaw ? idsRaw.split(",") : [];
    // A real queued item has a prompt or a non-empty part (an
    // attachment-only send has file parts and no prompt); the
    // sacrificial re-arm item has neither.
    const isReal = (item: any) => !!item.prompt
      || (item.parts ?? []).some((part: any) =>
        part.type !== "text" || !!part.text);
    if (sacrificialBefore.current) {
      const before = sacrificialBefore.current;
      try {
        const queue = (aui as any).composer.getState().queue ?? [];
        const extras = queue.filter((item: any) =>
          !before.has(item.id) && !isReal(item));
        for (const item of extras) {
          (aui as any).composer.queueItem({ id: item.id }).remove();
        }
        if (extras.length > 0) sacrificialBefore.current = null;
      } catch { sacrificialBefore.current = null; }
    }
    if (!fell || queuedIds.length === 0) return;
    // The settle key can lag the queue adapter: on a natural
    // settle the idle edge may already have dispatched the head
    // before this effect sees idle+queued, and re-arming then
    // would enqueue the sacrificial item into an empty, unpaused
    // queue, dispatching it as a blank user message. Only re-arm
    // when the composer's current queue still holds a real item.
    try {
      const queue = (aui as any).composer.getState().queue ?? [];
      if (!queue.some(isReal)) return;
    } catch { return; }
    sacrificialBefore.current = new Set(queuedIds);
    try {
      (aui as any).thread.append({
        role: "user",
        content: [{ type: "text", text: "" }],
        startRun: false,
      });
    } catch { sacrificialBefore.current = null; }
  }, [settleKey, aui]);
  return null;
}

export interface SteerChip {
  id: string;
  text: string;
  status: "pending" | "queued" | "error";
  detail?: string;
}

/** Steer: inject the composer text into the running LLM loop at
 *  its next turn boundary instead of queueing it as the next
 *  prompt. Never aborts a running tool/provider call. When the
 *  server reports no steer channel for the active run (202
 *  mode=queue: ACP/plain/autonomous loop, run started before a
 *  server restart, or just settled — LI 2026-12-28 STEER FAILED
 *  409), the message auto-queues as the next prompt with a
 *  labelled chip, never a dead-end failure. Old servers answering
 *  409 get the same fallback. */
/** Steer chip lifecycle: a pending chip clears when the server
 *  applies the steer at a turn boundary (raxor.steer data part
 *  in the stream, rendered as the in-body note — that note is
 *  the record). Previously chips only cleared when the whole
 *  run settled, so an applied steer stayed in the composer for
 *  the rest of a long run (LI 2026-12-30). Unapplied (arrived
 *  after last boundary) flips the chip to error with detail. */
function SteerChipWatcher({ chips, onResolve }: {
  chips: SteerChip[];
  onResolve: (notes: { text: string; applied: boolean;
    detail?: string }[]) => void;
}) {
  const notesKey = useAuiState((st: any) => {
    const msgs = st.thread?.messages ?? [];
    const notes: any[] = [];
    for (const m of msgs.slice(-4)) {
      for (const p of m?.content ?? []) {
        if (p?.type === "data" && p?.name === "raxor.steer"
            && p?.data?.text)
          notes.push({
            text: String(p.data.text),
            applied: p.data.applied !== false,
            detail: p.data.detail ?? "",
          });
      }
    }
    return JSON.stringify(notes);
  });
  useEffect(() => {
    if (!chips.some((c) => c.status === "pending")) return;
    try {
      const notes = JSON.parse(notesKey);
      if (notes.length) onResolve(notes);
    } catch { /* ignore */ }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [notesKey]);
  return null;
}

/** Overflow ("...") menu for toolbar items hidden by the
 *  responsive container queries (LI 2026-12-30): nothing
 *  hidden is unreachable — context ring, dictation and the
 *  model pill live here when the composer is narrow. */
function ComposerOverflow({ children, mode, onChooseMode }: {
  children: React.ReactNode;
  mode: DispatchMode;
  onChooseMode: (m: DispatchMode) => void;
}) {
  const [open, setOpen] = useState(false);
  const chooseMode = onChooseMode;
  return (
    <span className="rx-composer-overflow">
      <button type="button" className="rx-icon-btn"
        aria-haspopup="menu" aria-expanded={open}
        aria-label="More composer controls"
        data-slot="composer-overflow"
        title="More controls (hidden when composer is narrow)"
        onClick={() => setOpen((v) => !v)}>
        <Ellipsis size={16} aria-hidden />
      </button>
      {open ? (
        <span className="rx-composer-overflow-menu" role="menu"
          aria-label="More composer controls">
          <span className="rx-overflow-row">
            <span className="rx-overflow-label">Mid-run</span>
            <span className="rx-overflow-modes" role="group"
              aria-label="Mid-run dispatch mode (preselect)">
              {(["queue", "steer", "parallel", "auto"] as DispatchMode[])
                .map((m) => (
                  <button key={m} type="button"
                    className="rx-dispatch-mode"
                    aria-pressed={mode === m}
                    title={`When a run is working, send as ${m}`}
                    onClick={() => chooseMode(m)}>
                    {m[0].toUpperCase() + m.slice(1)}</button>
                ))}
            </span>
          </span>
          {children}
        </span>
      ) : null}
    </span>
  );
}

export type DispatchMode = "queue" | "steer" | "parallel" | "auto";
export interface ParallelChip {
  runId: string; text: string; status: string; note?: string;
}

/** Mid-run dispatch modes (LI 2026-12-30, Muse behaviour with
 *  explicit intent): Queue (default, next prompt), Steer
 *  (inject at turn boundary), Parallel (independent background
 *  run now), Auto (coordinator classifies — opt-in, a wrong
 *  guess is the user's risk, labelled on the chip). */
function DispatchControls({ agent, conversationId, profileId, isLlm,
  mode, onChooseMode, onChip, onParallel }: {
  agent: RaxorHttpAgent;
  conversationId: string;
  profileId?: string;
  isLlm: boolean;
  mode: DispatchMode;
  onChooseMode: (m: DispatchMode) => void;
  onChip: (chip: SteerChip) => void;
  onParallel: (chip: ParallelChip) => void;
}) {
  const aui = useAui();
  const composerText = useAuiState((st: any) =>
    String(st.composer?.text ?? st.thread?.composer?.text ?? ""));
  const [menuOpen, setMenuOpen] = useState(false);
  const choose = onChooseMode;
  const text = composerText.trim();
  const clear = () => {
    try { (aui as any).thread.composer().setText(""); } catch { /* noop */ }
  };
  const queueIt = () => {
    try {
      (aui as any).thread.append({
        role: "user", content: [{ type: "text", text }],
      });
    } catch { /* noop */ }
  };
  const send = () => {
    if (!text) return;
    clear();
    const chipId = `steer-${Date.now()}`;
    void (async () => {
      try {
        if (mode === "queue") { queueIt(); return; }
        if (mode === "steer") {
          onChip({ id: chipId, text, status: "pending" });
          const res = await agent.rest(
            `/conversations/${encodeURIComponent(conversationId)}/steer`,
            { method: "POST", body: JSON.stringify({ text }) });
          const body = await res.json().catch(() => ({}));
          if (!(res.ok && body?.mode !== "queue")) {
            queueIt();
            onChip({ id: chipId, text, status: "queued",
              detail: "steer unavailable — queued, sends when the current run finishes" });
          }
          return;
        }
        if (mode === "parallel") {
          const res = await agent.rest(
            `/conversations/${encodeURIComponent(conversationId)}/parallel`,
            { method: "POST",
              body: JSON.stringify({ text, profile_id: profileId }) });
          const body = await res.json().catch(() => ({}));
          if (res.ok && body?.run_id) {
            onParallel({ runId: body.run_id, text, status: "running" });
          } else {
            onChip({ id: chipId, text, status: "error",
              detail: body?.error ?? `parallel failed (${res.status}) — text not sent` });
          }
          return;
        }
        // Auto: coordinator decides; chip shows the guess.
        const res = await agent.rest(
          `/conversations/${encodeURIComponent(conversationId)}/dispatch`,
          { method: "POST",
            body: JSON.stringify({ text, profile_id: profileId }) });
        const body = await res.json().catch(() => ({}));
        if (body?.mode === "parallel" && body?.run_id) {
          onParallel({ runId: body.run_id, text, status: "running",
            note: `auto → parallel (${body.source ?? "coordinator"})` });
        } else if (body?.mode === "steer" && body?.accepted) {
          onChip({ id: chipId, text, status: "pending" });
        } else {
          queueIt();
          onChip({ id: chipId, text, status: "queued",
            detail: `auto → queue (${body?.reason ?? "coordinator"})` });
        }
      } catch {
        onChip({ id: chipId, text, status: "error",
          detail: "dispatch failed — text not sent" });
      }
    })();
  };
  const modes: { id: DispatchMode; label: string; title: string }[] = [
    { id: "queue", label: "Queue", title: "Queue: sends when the current run finishes (default)" },
    { id: "steer", label: "Steer", title: "Steer: inject into the running loop at the next turn boundary" },
    { id: "parallel", label: "Parallel", title: "Parallel: independent background run now, concurrent with the main run (direct-LLM)" },
    { id: "auto", label: "Auto", title: "Auto: coordinator guesses queue/steer/parallel — a wrong guess is your risk" },
  ];
  return (
    <>
      <span className="rx-dispatch-modes" role="group"
        aria-label="Mid-run dispatch mode" data-slot="dispatch-modes">
        {modes.map((m) => (
          <button key={m.id} type="button" className="rx-dispatch-mode"
            aria-pressed={mode === m.id} title={m.title}
            disabled={(m.id === "steer" || m.id === "parallel") && !isLlm}
            onClick={() => choose(m.id)}>{m.label}</button>
        ))}
      </span>
      {/* Narrow composer: segmented control collapses to a
          Models-style dropdown (assistant-ui element 79) so
          the full mode list stays reachable with descriptions. */}
      <span className="rx-dispatch-dropdown">
        <button type="button" className="rx-dispatch-dropdown-btn"
          aria-haspopup="listbox" aria-expanded={menuOpen}
          aria-label="Mid-run dispatch mode"
          data-slot="dispatch-mode-dropdown"
          onClick={() => setMenuOpen((v) => !v)}>
          {modes.find((m) => m.id === mode)?.label}
          <ChevronDown size={13} aria-hidden />
        </button>
        {menuOpen ? (
          <span className="rx-dispatch-menu" role="listbox"
            aria-label="Dispatch modes">
            {modes.map((m) => {
              const disabled =
                (m.id === "steer" || m.id === "parallel") && !isLlm;
              return (
                <button key={m.id} type="button" role="option"
                  aria-selected={mode === m.id} disabled={disabled}
                  className="rx-dispatch-menu-item"
                  onClick={() => { choose(m.id); setMenuOpen(false); }}>
                  <span className="rx-dispatch-menu-label">
                    {mode === m.id ? "✓ " : ""}{m.label}</span>
                  <span className="rx-dispatch-menu-desc">
                    {m.title.split(": ")[1] ?? m.title}</span>
                </button>
              );
            })}
          </span>
        ) : null}
      </span>
      <button type="button" className="rx-send rx-send-queue"
        data-slot="dispatch-send" disabled={!text}
        aria-label={`Send (${mode})`}
        title={modes.find((m) => m.id === mode)?.title}
        onClick={send}>
        <ListPlus size={15} /><span className="rx-dispatch-send-label">{mode[0].toUpperCase() + mode.slice(1)}</span>
      </button>
    </>
  );
}

/** Parallel run cards: poll status, cancel, reload to view the
 *  persisted result messages when done. */
function ParallelChips({ agent, chips, setChips }: {
  agent: RaxorHttpAgent;
  chips: ParallelChip[];
  setChips: React.Dispatch<React.SetStateAction<ParallelChip[]>>;
}) {
  useEffect(() => {
    if (!chips.some((c) => c.status === "running")) return;
    const t = setInterval(() => {
      void (async () => {
        for (const chip of chips.filter((c) => c.status === "running")) {
          try {
            const r = await agent.rest(`/runs/${chip.runId}`);
            if (!r.ok) continue;
            const run = await r.json();
            if (run?.status && run.status !== "running") {
              setChips((prev) => prev.map((c) =>
                c.runId === chip.runId ? { ...c, status: run.status } : c));
            }
          } catch { /* poll again */ }
        }
      })();
    }, 3000);
    return () => clearInterval(t);
  }, [agent, chips, setChips]);
  if (!chips.length) return null;
  return (
    <div className="rx-queued" aria-label="Parallel runs">
      {chips.map((chip) => (
        <span key={chip.runId} className="rx-queued-chip"
          data-slot="parallel-chip" data-status={chip.status}>
          <span className="rx-queued-label">Parallel · {chip.status}</span>
          <span className="rx-queued-text" dir="auto">{chip.text}</span>
          {chip.note ? <span className="muted">{chip.note}</span> : null}
          {chip.status === "running" ? (
            <button type="button" className="ghost-btn"
              aria-label="Cancel parallel run"
              onClick={() => void agent.rest(
                `/runs/${chip.runId}/cancel`,
                { method: "POST", body: "{}" })}>Cancel</button>
          ) : (
            <>
              <button type="button" className="ghost-btn"
                onClick={() => window.location.reload()}>View result</button>
              <button type="button" className="ghost-btn"
                aria-label="Dismiss parallel card"
                onClick={() => setChips((prev) =>
                  prev.filter((c) => c.runId !== chip.runId))}>Dismiss</button>
            </>
          )}
        </span>
      ))}
    </div>
  );
}

/** ACP/workflow while running: no steer channel, queue only. */
function SteerUnavailableNote() {
  const isRunning = useAuiState((st: any) => !!st.thread?.isRunning);
  if (!isRunning) return null;
  return (
    <div className="rx-steer-note" data-slot="steer-unavailable-note"
      role="note">
      Steer is direct-LLM only — ACP/workflow messages queue and
      send when the run finishes.
    </div>
  );
}

/** Loaded history pages for one conversation (server-paginated,
 *  latest first). Rows/cursor live in a ref shared between the
 *  history adapter load and the scroll-up loader; React state
 *  mirrors counts for the bar. */
interface HistoryStore {
  rows: any[];
  cursor: string | null;
  hasMore: boolean;
  total: number;
  runTiming: Map<string, number>;
  runBranchMode: Map<string, string>;
  activeHeadId: string | null;
  loading: boolean;
}

/** Scroll-up / button loading of older history pages. Merges the
 *  fetched page into the runtime repository (live messages
 *  preserved), preserving scroll position. Petri anchor clicks
 *  into unloaded history dispatch `raxor:expand-history`, which
 *  loads every remaining page in one merge, then the anchor
 *  scroll retries. */
function LoadEarlierBar({ agent, conversationId, storeRef, page, setPage }: {
  agent: RaxorHttpAgent;
  conversationId: string;
  storeRef: React.MutableRefObject<HistoryStore>;
  page: HistoryPageInfo;
  setPage: React.Dispatch<React.SetStateAction<HistoryPageInfo>>;
}) {
  const aui = useAui();
  const barRef = useRef<HTMLDivElement | null>(null);
  const armedRef = useRef(false);

  const loadOlder = useCallback(async (all: boolean) => {
    const store = storeRef.current;
    if (store.loading || !store.hasMore || !store.cursor) {
      if (all && !store.loading) {
        window.dispatchEvent(new CustomEvent("raxor:history-expanded"));
      }
      return;
    }
    store.loading = true;
    setPage((p) => ({ ...p, loading: true, error: "" }));
    const viewport = barRef.current?.closest(".rx-viewport") as
      HTMLElement | null;
    const prevHeight = viewport?.scrollHeight ?? 0;
    const prevTop = viewport?.scrollTop ?? 0;
    try {
      let rows = store.rows;
      let cursor: string | null = store.cursor;
      let hasMore: boolean = store.hasMore;
      let total = store.total;
      do {
        const res = await agent.rest(
          `/conversations/${encodeURIComponent(conversationId)}/messages`
          + `?limit=${HISTORY_PAGE_SIZE}&parts=summary`
          + `&before=${encodeURIComponent(cursor ?? "")}`);
        if (!res.ok) throw new Error(`history page failed (${res.status})`);
        const body = await res.json();
        rows = mergeHistoryRows(items(body), rows);
        cursor = body?.page?.next_before ?? null;
        hasMore = !!body?.page?.has_more && !!cursor;
        total = body?.page?.total ?? total;
      } while (all && hasMore && cursor);
      store.rows = rows;
      store.cursor = cursor;
      store.hasMore = hasMore;
      store.total = total;
      const exported = (aui as any).thread.export();
      const built = buildHistoryItems(
        rows, store.runTiming, store.runBranchMode, {
          activeHeadId: store.activeHeadId,
          liveItems: exported?.messages ?? [],
          headId: exported?.headId ?? null,
        });
      (aui as any).thread.import({
        messages: built.items, headId: built.headId,
      });
      setPage({
        hasMore, total, loaded: rows.length,
        loading: false, error: "",
      });
      // Keep the message the user was reading in place: content
      // prepended above shifts everything down by the height delta.
      if (viewport) {
        requestAnimationFrame(() => requestAnimationFrame(() => {
          viewport.scrollTop = prevTop
            + (viewport.scrollHeight - prevHeight);
        }));
      }
    } catch (e: any) {
      setPage((p) => ({
        ...p, loading: false,
        error: `Could not load earlier messages (${e?.message ?? e}).`,
      }));
    } finally {
      store.loading = false;
      if (all) {
        window.dispatchEvent(new CustomEvent("raxor:history-expanded"));
      }
    }
  }, [agent, aui, conversationId, setPage, storeRef]);

  // Scroll-up trigger, armed after mount so the initial
  // scroll-to-bottom cannot immediately pull older pages.
  useEffect(() => {
    const arm = setTimeout(() => { armedRef.current = true; }, 900);
    const viewport = barRef.current?.closest(".rx-viewport") as
      HTMLElement | null;
    if (!viewport) return () => clearTimeout(arm);
    const onScroll = () => {
      if (armedRef.current && viewport.scrollTop < 240) {
        void loadOlder(false);
      }
    };
    viewport.addEventListener("scroll", onScroll, { passive: true });
    return () => {
      clearTimeout(arm);
      viewport.removeEventListener("scroll", onScroll);
    };
  }, [loadOlder, page.hasMore]);

  useEffect(() => {
    const onExpand = () => { void loadOlder(true); };
    window.addEventListener("raxor:expand-history", onExpand);
    return () => window.removeEventListener(
      "raxor:expand-history", onExpand);
  }, [loadOlder]);

  if (!page.hasMore && page.total <= HISTORY_PAGE_SIZE && !page.error)
    return null;
  return (
    <div ref={barRef} className="rx-history-bar" role="note"
      data-slot="history-page-bar">
      {page.hasMore ? (
        <>
          <button type="button" className="btn btn-ghost"
            data-slot="load-earlier"
            disabled={page.loading}
            onClick={() => void loadOlder(false)}>
            {page.loading ? "Loading earlier…" : "Load earlier messages"}
          </button>
          <span className="muted">
            Showing latest {page.loaded} of {page.total} messages —
            scroll up for older. Older branch forks appear as
            earlier pages load.
          </span>
        </>
      ) : (
        <span className="muted">
          All {page.total} messages loaded.
        </span>
      )}
      {page.error ? (
        <span className="rx-history-error" role="alert">{page.error}</span>
      ) : null}
    </div>
  );
}

function Chat({ agent, ctx }: { agent: RaxorHttpAgent; ctx: ChatContext }) {
  const liveAcp = ctx.liveAcp;
  const { requestConfirm, confirmCard } = useFrontendToolConfirms();
  // Workflow params <details>: open by default only when required
  // params exist; user toggle wins (controlled, reset per profile).
  const [workflowParamsOpen, setWorkflowParamsOpen] =
    useState<boolean | null>(null);
  useEffect(() => { setWorkflowParamsOpen(null); }, [ctx.profileId]);
  const composerRef = useRef<((text: string) => void) | null>(null);
  const [steerChips, setSteerChips] = useState<SteerChip[]>([]);
  const [parallelChips, setParallelChips] = useState<ParallelChip[]>([]);
  // Single dispatch-mode state shared by the dropdown, overflow
  // preselect and composer Enter handling (previously each kept
  // its own localStorage-backed copy, so they could disagree).
  const [dispatchMode, setDispatchMode] = useState<DispatchMode>(() => {
    try {
      const saved = localStorage.getItem("raxor-dispatch-mode");
      return saved === "steer" || saved === "parallel" || saved === "auto"
        ? saved : "queue";
    } catch { return "queue"; }
  });
  const chooseDispatchMode = useCallback((m: DispatchMode) => {
    setDispatchMode(m);
    try { localStorage.setItem("raxor-dispatch-mode", m); } catch { /* noop */ }
  }, []);
  const upsertSteerChip = useCallback((chip: SteerChip) => {
    setSteerChips((prev) => {
      const i = prev.findIndex((c) => c.id === chip.id);
      if (i < 0) return [...prev, chip];
      const next = [...prev];
      next[i] = chip;
      return next;
    });
  }, []);
  const resolveSteerChips = useCallback((
    notes: { text: string; applied: boolean; detail?: string }[],
  ) => {
    setSteerChips((prev) => prev.flatMap((chip) => {
      if (chip.status !== "pending") return [chip];
      const note = notes.find((n) => n.text === chip.text);
      if (!note) return [chip];
      // Applied: in-body note is the record, chip goes away.
      // Unapplied: keep as error so the text isn't lost silently.
      return note.applied ? [] : [{
        ...chip, status: "error" as const,
        detail: note.detail
          || "steer arrived after the last turn boundary — not applied",
      }];
    }));
  }, []);
  // Server-paginated history: latest page on load, older pages on
  // scroll-up (LoadEarlierBar). Chat remounts per conversation.
  const historyStoreRef = useRef<HistoryStore>({
    rows: [], cursor: null, hasMore: false, total: 0,
    runTiming: new Map(), runBranchMode: new Map(),
    activeHeadId: null, loading: false,
  });
  const [historyPage, setHistoryPage] = useState<HistoryPageInfo>({
    hasMore: false, total: 0, loaded: 0, loading: false, error: "",
  });
  const registerComposer = ctx.onRegisterComposer;
  useEffect(() => {
    registerComposer((text) => composerRef.current?.(text));
    return () => registerComposer(null);
  }, [registerComposer]);
  const acp = mergeAcpState(ctx.acpSeed?.acp ?? ctx.acpSeed ?? {}, liveAcp ?? {});
  const selectedProfile = ctx.profiles.find((p) => p.id === ctx.profileId);
  const selectedIsLlm = isLlmProfile(selectedProfile);
  // Steer/Parallel are direct-LLM only; a saved mode must not
  // hijack Enter on an ACP/workflow profile (queue there).
  const effectiveDispatchMode: DispatchMode = !selectedIsLlm
    && (dispatchMode === "steer" || dispatchMode === "parallel")
    ? "queue" : dispatchMode;
  // Profile explanation: why it exists — workflow/direct-LLM
  // profiles send somewhere other than an ACP agent, which is not
  // obvious from the composer. Shown as a brain-icon tooltip after
  // the session name (SessionStatusStrip), not a paragraph over
  // the composer.
  const profileNote = ctx.workflowComposer
    ? `Workflow profile ${ctx.workflowComposer.profileName} — sending `
      + `a prompt runs template ${ctx.workflowComposer.templateId} `
      + `(${ctx.workflowComposer.revisionPolicy} revision) in the bound `
      + "workspace, instead of an ACP agent."
      + (ctx.workflowComposer.specs.some((s) => s.name === "prompt")
        ? " Your prompt fills the template's prompt parameter." : "")
      + (requiredParamSpecs(ctx.workflowComposer.specs).length
        ? " Fill the required parameters in the composer."
        : ctx.workflowComposer.specs.length
          ? " Template parameters use their defaults unless edited."
          : "")
    : selectedIsLlm && selectedProfile
      ? `Direct LLM profile ${selectedProfile.name ?? selectedProfile.id}`
        + ` — sending a prompt calls ${selectedProfile.llm_model ?? "(no model)"}`
        + ` (${llmPresetLabel(selectedProfile.llm_preset)}) directly from `
        + "raxor-server, instead of an ACP agent. No ACP mode/effort applies."
      : undefined;
  // Context-ring limit for direct-LLM profiles: explicit profile
  // context_window_tokens wins; otherwise provider model metadata
  // (oMLX /models "context": 65536) via the health endpoint;
  // otherwise the server default. Never hardcoded 128k
  // (LI 2026-12-27: Qwen 65536 shown as 128k).
  const [providerContextTokens, setProviderContextTokens] =
    useState<number | null>(null);
  const explicitContext = selectedIsLlm
    ? profileContextWindowTokens(selectedProfile) : null;
  useEffect(() => {
    setProviderContextTokens(null);
    if (!selectedIsLlm || explicitContext || !selectedProfile?.llm_base_url)
      return;
    let live = true;
    void (async () => {
      try {
        const res = await agent.rest("/llm-providers/health", {
          method: "POST",
          body: JSON.stringify({
            base_url: selectedProfile.llm_base_url,
            ...(selectedProfile.llm_api_key_secret_ref
              ? { api_key_secret_ref: selectedProfile.llm_api_key_secret_ref }
              : {}),
          }),
        });
        if (!live || !res.ok) return;
        const health = normalizeLlmHealth(await res.json());
        const model = selectedProfile.llm_model ?? "";
        // oMLX ids use "--" where profile model may use "/".
        const tokens = health.modelContextTokens[model]
          ?? health.modelContextTokens[model.replaceAll("/", "--")]
          ?? health.modelContextTokens[model.replaceAll("--", "/")]
          ?? null;
        if (live && tokens) setProviderContextTokens(tokens);
      } catch { /* ring falls back to server default, labelled */ }
    })();
    return () => { live = false; };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [agent, ctx.profileId, selectedIsLlm, explicitContext]);
  const contextWindow = selectedIsLlm
    ? resolveContextWindow(selectedProfile, providerContextTokens)
    : null;
  // A7: approvals from a known subagent render in its task card only.
  const knownSubagents = new Set<string>([
    ...Object.keys((acp as any)?.subagents ?? {}),
    ...((acp as any)?.subagentUpdate?.sessionId
      ? [(acp as any).subagentUpdate.sessionId] : []),
  ]);
  // RSI R1 `/r` slash workflows: published templates for the slash
  // menu (server parses/validates on send; selecting only inserts
  // template text into the composer, never sends). Refetched when
  // the conversation/profile changes and when the workflow dialog
  // changes templates (templatesVersion), so newly published or
  // renamed workflows appear without a reload. Workflows disabled -> 404 -> no
  // workflow entries, the generic /r entry still explains syntax.
  const [slashWorkflows, setSlashWorkflows] =
    useState<SlashWorkflowTemplate[]>([]);
  useEffect(() => {
    let live = true;
    void (async () => {
      try {
        const res = await agent.rest("/workflow-templates");
        if (!live || !res.ok) return;
        setSlashWorkflows(publishedSlashWorkflows(items(await res.json())));
      } catch { /* menu keeps local + agent commands */ }
    })();
    return () => { live = false; };
  }, [agent, ctx.conversationId, ctx.profileId, ctx.templatesVersion]);
  const insertComposerText = (text: string) => {
    // removeOnExecute strips the typed trigger first; insert on the
    // next tick like agent-command prefill does.
    setTimeout(() => composerRef.current?.(text), 0);
  };
  // available_commands_update -> SlashCommands: agent commands merged
  // with local ones; selecting inserts "/name " (hint shown in palette),
  // sending passes the text through to the agent as the prompt.
  const agentCommands: any[] = Array.isArray(acp.availableCommands)
    ? acp.availableCommands : [];
  const slash = unstable_useSlashCommandAdapter({
    removeOnExecute: true,
    commands: [
      { id: SLASH_WORKFLOW_ENTRY.id, label: SLASH_WORKFLOW_ENTRY.label,
        description: SLASH_WORKFLOW_ENTRY.description,
        execute: () => insertComposerText(SLASH_WORKFLOW_ENTRY.insertText) },
      ...slashWorkflows.map((t) => ({
        id: `workflow:${t.id}`,
        label: slashWorkflowLabel(t),
        description: slashWorkflowDescription(t),
        execute: () => insertComposerText(slashWorkflowInsertText(t)),
      })),
      { id: "new", label: "New conversation", description: "Start a fresh conversation",
        execute: () => ctx.onNewConversation() },
      { id: "dark", label: "Dark theme", execute: () => ctx.onTheme("dark") },
      { id: "light", label: "Light theme", execute: () => ctx.onTheme("light") },
      ...agentCommands
        .filter((c) => c?.name && !["new", "dark", "light", "r"].includes(c.name))
        .map((c) => ({
          id: `agent:${c.name}`,
          label: c.name,
          description: [c.description,
            c.input?.hint ? `<${c.input.hint}>` : ""].filter(Boolean).join(" · "),
          execute: () => {
            // B10: prefill the <hint> as a selected placeholder so
            // typing replaces it (composer setText + textarea
            // selection; the slash adapter itself cannot).
            const hint = c.input?.hint ? `<${c.input.hint}>` : "";
            setTimeout(() => {
              if (!hint) {
                composerRef.current?.(`/${c.name} `);
                return;
              }
              const ta = document.querySelector<HTMLTextAreaElement>(
                ".rx-composer-input");
              if (!ta) {
                composerRef.current?.(`/${c.name} ${hint}`);
                return;
              }
              // Install the interceptor before setText/selection so
              // even immediate typing cannot race it.
              setTimeout(() => {
                ta.focus();
                const start = ta.value.indexOf(hint);
                if (start >= 0 && value === null) {
                  ta.setSelectionRange(start, start + hint.length);
                }
              }, 30);
                // The composer tracks/restores its own cursor, so a
                // native selection replacement garbles/loses chars
                // on the first keystrokes. Intercept the typing
                // burst: replace the placeholder through setText
                // with a closure-tracked value until blur/Enter/
                // navigation hands editing back to the composer.
                let value: string | null = null;
                const cleanup = () => {
                  ta.removeEventListener("keydown", onKey, true);
                  ta.removeEventListener("blur", cleanup);
                };
                const onKey = (e: KeyboardEvent) => {
                  if (value === null) {
                    if (!ta.value.includes(hint)) { cleanup(); return; }
                    if (e.key === "Backspace" || e.key === "Delete") {
                      e.preventDefault(); cleanup();
                      composerRef.current?.(`/${c.name} `);
                      return;
                    }
                    if (!(e.key.length === 1
                        && !e.metaKey && !e.ctrlKey && !e.altKey)) return;
                    value = `/${c.name} `;
                  }
                  if (e.key === "Enter" || e.key === "Escape"
                      || e.key.startsWith("Arrow") || e.key === "Tab") {
                    cleanup(); return;
                  }
                  if (e.key === "Backspace") {
                    e.preventDefault();
                    value = value.slice(0, -1);
                  } else if (e.key.length === 1
                      && !e.metaKey && !e.ctrlKey && !e.altKey) {
                    e.preventDefault();
                    value += e.key;
                  } else return;
                  composerRef.current?.(value);
                  setTimeout(() => {
                    ta.focus();
                    ta.setSelectionRange(ta.value.length, ta.value.length);
                  }, 0);
                };
              ta.addEventListener("keydown", onKey, true);
              ta.addEventListener("blur", cleanup);
              composerRef.current?.(`/${c.name} ${hint}`);
            }, 0);
          },
        })),
    ],
  });
  const setMode = async (modeId: string) => {
    const res = await agent.rest(`/conversations/${ctx.conversationId}/acp-mode`, {
      method: "POST",
      body: JSON.stringify({ profileId: ctx.profileId, modeId }),
    }).catch(() => null);
    if (res?.ok) ctx.onAcpSeed((await res.json()).state);
  };
  const setConfig = async (configId: string, value: any) => {
    const res = await agent.rest(`/conversations/${ctx.conversationId}/acp-config`, {
      method: "POST",
      body: JSON.stringify({ profileId: ctx.profileId, configId, value }),
    }).catch(() => null);
    if (res?.ok) ctx.onAcpSeed((await res.json()).state);
  };
  const mention = unstable_useMentionAdapter({
    includeModelContextTools: false,
    categories: [
      { id: "profiles", label: "Profiles", items: ctx.profiles.map((p) => ({
        id: p.id, type: "profile", label: p.name ?? p.id,
        description: isWorkflowProfile(p)
          ? `workflow ${p.workflow_template_id ?? ""}`
          : isLlmProfile(p)
            ? `llm ${llmPresetLabel(p.llm_preset)}/${p.llm_model ?? ""}`
            : p.agent_id ? `agent ${p.agent_id}` : undefined })) },
      { id: "agents", label: "Agents", items: ctx.agents.map((a) => ({
        id: a.id, type: "agent", label: a.name ?? a.id, description: a.transport })) },
      ...(ctx.workspaceFiles.length ? [{ id: "files", label: "Workspace files",
        items: ctx.workspaceFiles.slice(0, 100).map((f) => ({
          id: f, type: "file", label: f })) }] : []),
    ],
  });
  const runtime = useAgUiRuntime({
    agent: agent as any,
    showThinking: true,
    // B1 queue-while-streaming: a message sent while a run is in
    // flight (or parked on an approval/elicitation interrupt) is
    // buffered by the runtime and auto-sent, in order, when the run
    // settles; chips below render it with a cancel. A user cancel
    // (Stop/Escape) settles too and drains the queue the same way —
    // upstream pauses it instead, so QueueDrainOnSettle re-arms it.
    // Steer v1 (2026-12-28): direct-LLM profiles additionally
    // offer Steer (inject at next turn boundary, SteerButton).
    // ACP as negotiated here advertises no steer capability, so
    // ACP/workflow keep queue only, with a visible note.
    unstable_enableMessageQueue: true,
    adapters: {
      attachments: new ArtifactAttachmentAdapter(agent, ctx.conversationId) as any,
      // C7 closed 2026-12-24: duplex voice out for v1. Dictation
      // (browser STT) and read-aloud (browser TTS) are separate
      // manual controls; no voice loop, no server ASR/TTS.
      dictation: new WebSpeechDictationAdapter(),
      speech: new WebSpeechSynthesisAdapter(),
      feedback: {
        submit: ({ message, type }: any) => {
          void agent.rest(`/messages/${message.id}/feedback`, {
            method: "POST",
            body: JSON.stringify({ type, conversation_id: ctx.conversationId }),
          }).catch(() => undefined);
        },
      },
      history: {
        // Server is authoritative (ADR §7) and paginated: load
        // only the LATEST page (LI 2026-12-28 lazy loading is
        // mandatory); older pages load on scroll-up via
        // LoadEarlierBar. Append is a no-op because the bridge
        // already persists user + assistant messages as runs
        // execute.
        load: async () => {
          const cid = encodeURIComponent(ctx.conversationId);
          const safe = (path: string) =>
            agent.rest(path).catch(() => null);
          // Summary-first page; run timing rides the rows
          // (server JOIN) — no /runs list before first paint.
          const [pageRes, convRes] = await Promise.all([
            safe(`/conversations/${cid}/messages?limit=${HISTORY_PAGE_SIZE}&parts=summary`),
            safe(`/conversations/${cid}`),
          ]);
          let activeHeadId: string | null = null;
          if (convRes?.ok) {
            activeHeadId = (await convRes.json().catch(() => null))
              ?.active_head_message_id ?? null;
          }
          let allRows: any[] = [];
          let cursor: string | null = null;
          let hasMore = false;
          let total = 0;
          let legacyNote = "";
          if (pageRes?.ok) {
            const body = await pageRes.json();
            allRows = items(body);
            cursor = body?.page?.next_before ?? null;
            hasMore = !!body?.page?.has_more && !!cursor;
            total = body?.page?.total ?? allRows.length;
            // C1: a persisted active head older than the latest
            // page (user left the chat on an old branch) must
            // reopen on that branch, not silently switch to the
            // newest. Walk older pages until the head is loaded,
            // bounded so a pathological head cannot pull the
            // whole history at once.
            for (let pages = 0; pages < 10 && hasMore && cursor
                && activeHeadId
                && !allRows.some((r: any) => r.id === activeHeadId);
                pages++) {
              const older = await safe(
                `/conversations/${cid}/messages`
                + `?limit=${HISTORY_PAGE_SIZE}&parts=summary`
                + `&before=${encodeURIComponent(cursor)}`);
              if (!older?.ok) break;
              const olderBody = await older.json();
              allRows = mergeHistoryRows(items(olderBody), allRows);
              cursor = olderBody?.page?.next_before ?? null;
              hasMore = !!olderBody?.page?.has_more && !!cursor;
              total = olderBody?.page?.total ?? total;
            }
          } else if (pageRes?.status === 404 && convRes?.ok) {
            // Older raxor-server without the paginated endpoint:
            // fall back to the generic list but still render only
            // the latest page, labelled in the history bar.
            const res = await safe(`/messages?conversation_id=${cid}`);
            if (!res?.ok) return ExportedMessageRepository.fromArray([]);
            const all = items(await res.json()).sort(
              (a: any, b: any) => (a.sequence ?? 0) - (b.sequence ?? 0));
            total = all.length;
            allRows = all.slice(-HISTORY_PAGE_SIZE);
            legacyNote = "Server pagination unavailable (restart "
              + "raxor-server) — showing the latest page only.";
          } else {
            return ExportedMessageRepository.fromArray([]);
          }
          // A1 reattach: if this conversation has a run still in
          // flight (or parked on a gate), resume it after hydration.
          // Replay from seq:0 — the partial assistant message is not
          // persisted mid-run, so cursor-only replay would lose the
          // pre-cursor text; full replay + excluding that run's
          // persisted assistant row (parked case) is exactly-once.
          let resumeRunId = "";
          try {
            const stored = agent.activeRun();
            // Probes in parallel: serial round trips here used
            // to sit between history fetch and first paint.
            const [storedRes, runningRes, waitingRes] =
              await Promise.all([
                stored?.runId
                  ? safe(`/runs/${stored.runId}`) : null,
                safe(`/runs?conversation_id=${cid}&status=running`),
                safe(`/runs?conversation_id=${cid}&status=waiting_approval`),
              ]);
            let run: any = null;
            if (storedRes?.ok) {
              const candidate = await storedRes.json().catch(() => null);
              if (candidate
                  && ["running", "waiting_approval"]
                    .includes(candidate.status))
                run = candidate;
            }
            if (!run && runningRes?.ok)
              run = items(await runningRes.json().catch(() => null))[0]
                ?? null;
            if (!run && waitingRes?.ok)
              run = items(await waitingRes.json().catch(() => null))[0]
                ?? null;
            if (run?.status === "waiting_approval") {
              // Only reattach a park whose gate is still pending; a
              // decided gate's continuation already persisted.
              const [a, e] = await Promise.all([
                agent.rest(`/approvals?status=pending&conversation_id=${cid}`),
                agent.rest(`/elicitations?status=pending&conversation_id=${cid}`),
              ]);
              const pending = (a.ok ? items(await a.json()).length : 0)
                + (e.ok ? items(await e.json()).length : 0);
              if (!pending) run = null;
            }
            if (run && ["running", "waiting_approval"].includes(run.status)) {
              resumeRunId = run.id;
              agent.prepareReattach({
                runId: run.id, cursor: "seq:0",
                conversationId: ctx.conversationId,
              });
            } else if (stored) {
              agent.clearActiveRun();
            }
          } catch { /* hydration without resume */ }
          const rows = resumeRunId
            ? allRows.filter((r: any) =>
                !(r.role === "assistant" && r.run_id === resumeRunId))
            : allRows;
          // B9/C1: run timing + branch mode ride the page rows
          // (server JOIN in convertHistoryRows); maps stay empty.
          const runTiming = new Map<string, number>();
          const runBranchMode = new Map<string, string>();
          historyStoreRef.current = {
            rows, cursor, hasMore, total,
            runTiming, runBranchMode, activeHeadId, loading: false,
          };
          setHistoryPage({
            hasMore, total, loaded: rows.length,
            loading: false, error: legacyNote,
          });
          // C1: branchable repository over the loaded pages —
          // BranchPicker navigates forks inside them; older forks
          // appear as earlier pages load (labelled in the bar).
          const built = buildHistoryItems(
            rows, runTiming, runBranchMode, { activeHeadId });
          const repo = ExportedMessageRepository.fromBranchableArray(
            built.items as any, { headId: built.headId });
          return resumeRunId
            ? { ...repo, unstable_resume: true } as any
            : repo;
        },
        append: async () => {},
      } as any,
    },
  });
  return (
    <AssistantRuntimeProvider runtime={runtime}>
      <RestContext.Provider value={(path, init) => agent.rest(path, init)}>
      <AcpSeedContext.Provider value={ctx.acpSeed}>
      <BranchHeadBridge agent={agent} conversationId={ctx.conversationId} />
      <QueueDrainOnSettle />
      <SteerChipWatcher chips={steerChips} onResolve={resolveSteerChips} />
      <AcpStateBridge onState={(next) => ctx.onLiveAcp(next)}
        onSessionInfo={ctx.onSessionInfo}
        composerRef={composerRef} />
      <DraftRestore conversationId={ctx.conversationId} />
      <FrontendTools tools={ctx.frontendTools}
        requestConfirm={requestConfirm}
        agent={agent} conversationId={ctx.conversationId} />
      <ApprovalDecisionProvider agent={agent}
        onRegister={ctx.onRegisterDecider}>
      <ThreadPrimitive.Root className="rx-thread">
        <ThreadPrimitive.Viewport className="rx-viewport">
          <ThreadPrimitive.Empty>
            <div className="welcome">
              <h2>RAXOR</h2>
              <p>Ask the agent to work in your workspace. Tool calls and approvals appear inline.</p>
              <div className="rx-suggestions">
                {SUGGESTIONS.map((s) => (
                  <ThreadPrimitive.Suggestion key={s} prompt={s} send className="rx-suggestion">
                    {s}
                  </ThreadPrimitive.Suggestion>
                ))}
              </div>
            </div>
          </ThreadPrimitive.Empty>
          <LoadEarlierBar agent={agent}
            conversationId={ctx.conversationId}
            storeRef={historyStoreRef}
            page={historyPage} setPage={setHistoryPage} />
          <MessageCtx.Provider value={{ agent, conversationId: ctx.conversationId,
            standaloneTools: Object.fromEntries((ctx.frontendTools ?? [])
              .filter((t) => t.display === "standalone" || t.render)
              .map((t) => [t.name, t])) }}>
            <ThreadPrimitive.Messages components={{ Message: MessageView }} />
          </MessageCtx.Provider>
          <PlanList />
          <SubagentList renderApproval={(sessionId) => (
            <SubagentApprovalCards sessionId={sessionId} />
          )} />
          <AgentStatusPill />
          <QuoteToolbar />
          <ApprovalInterruptCards filter={(i) =>
            !i.metadata?.subagentSessionId
            || !knownSubagents.has(i.metadata.subagentSessionId)} />
          <ElicitationCards agent={agent} />
          {confirmCard}
          <RecommendationCards />
          <ThreadPrimitive.ScrollToBottom className="rx-scroll-bottom" aria-label="Scroll to bottom">
            <ArrowDown size={16} />
          </ThreadPrimitive.ScrollToBottom>
        </ThreadPrimitive.Viewport>
        <SessionStatusStrip fallbackTitle={ctx.conversationTitle}
          profileNote={profileNote} />
        <ComposerPrimitive.TriggerPopoverRoot>
        <ComposerPrimitive.Root className="rx-composer">
            <ComposerPrimitive.TriggerPopover char="/" adapter={slash.adapter} className="rx-trigger-popover">
              <ComposerPrimitive.TriggerPopover.Action {...slash.action} />
              <ComposerPrimitive.TriggerPopoverItems>
                {(items: readonly any[]) => items.map((item, i) => (
                  <ComposerPrimitive.TriggerPopoverItem key={item.id} item={item} index={i} className="rx-trigger-item">
                    /{item.label ?? item.id}
                    {item.description ? <span className="muted"> — {item.description}</span> : null}
                  </ComposerPrimitive.TriggerPopoverItem>
                ))}
              </ComposerPrimitive.TriggerPopoverItems>
            </ComposerPrimitive.TriggerPopover>
            <ComposerPrimitive.TriggerPopover char="@" adapter={mention.adapter} className="rx-trigger-popover">
              <ComposerPrimitive.TriggerPopover.Directive {...mention.directive} />
              <ComposerPrimitive.TriggerPopoverCategories>
                {(cats: readonly any[]) => cats.map((c) => (
                  <ComposerPrimitive.TriggerPopoverCategoryItem key={c.id} categoryId={c.id} className="rx-trigger-item">
                    {c.label}
                  </ComposerPrimitive.TriggerPopoverCategoryItem>
                ))}
              </ComposerPrimitive.TriggerPopoverCategories>
              <ComposerPrimitive.TriggerPopoverItems>
                {(items: readonly any[]) => items.map((item, i) => (
                  <ComposerPrimitive.TriggerPopoverItem key={item.id} item={item} index={i} className="rx-trigger-item">
                    @{item.label}
                    {item.description ? <span className="muted"> — {item.description}</span> : null}
                  </ComposerPrimitive.TriggerPopoverItem>
                ))}
              </ComposerPrimitive.TriggerPopoverItems>
            </ComposerPrimitive.TriggerPopover>
          {/* B1: queued-while-streaming chips, oldest first; each
              cancellable until the runtime auto-sends it. */}
          {steerChips.length ? (
            <div className="rx-queued" aria-label="Steering messages">
              {steerChips.map((chip) => (
                <span key={chip.id} className="rx-queued-chip rx-steer-chip"
                  data-slot="steer-chip" data-status={chip.status}>
                  <span className="rx-queued-label">
                    {chip.status === "error" ? "Steer failed"
                      : chip.status === "queued" ? "Queued"
                      : "Steering"}
                  </span>
                  <span className="rx-queued-text" dir="auto">{chip.text}</span>
                  <span className="muted">
                    {chip.status === "pending"
                      ? "applies at next turn boundary"
                      : chip.detail}
                  </span>
                </span>
              ))}
            </div>
          ) : null}
          <ParallelChips agent={agent} chips={parallelChips}
            setChips={setParallelChips} />
          {!selectedIsLlm ? <SteerUnavailableNote /> : null}
          <div className="rx-queued" aria-label="Queued messages">
            <ComposerPrimitive.Queue>
              {({ queueItem }: any) => (
                <span key={queueItem.id} className="rx-queued-chip"
                  data-slot="queued-message">
                  <span className="rx-queued-label">Queued</span>
                  <QueueItemPrimitive.Text className="rx-queued-text" dir="auto" />
                  <QueueItemPrimitive.Remove className="rx-queued-remove"
                    aria-label="Cancel queued message"
                    title="Cancel queued message">
                    <X size={12} />
                  </QueueItemPrimitive.Remove>
                </span>
              )}
            </ComposerPrimitive.Queue>
          </div>
          <div className="rx-attachments">
          <ComposerPrimitive.Attachments>
            {() => (
              <span className="rx-attachment">
                <AttachmentPrimitive.unstable_Thumb className="rx-attachment-thumb" />
                <AttachmentPrimitive.Name />
                <AttachmentPrimitive.Remove className="rx-attachment-remove" aria-label="Remove attachment">
                  <X size={12} />
                </AttachmentPrimitive.Remove>
              </span>
            )}
          </ComposerPrimitive.Attachments>
          </div>
          {/* Workflow profile: sending launches the template via
              AG-UI (no ACP agent) — explained in the brain-icon
              tooltip by the session name; only the params form
              (and errors) stay in the composer. */}
          {ctx.workflowComposer
            && (ctx.workflowComposer.specs
              .filter((s) => s.name !== "prompt").length
              || ctx.workflowComposer.error) ? (
            <div className="rx-workflow-composer"
              data-slot="workflow-profile-composer">
              {ctx.workflowComposer.specs
                .filter((s) => s.name !== "prompt").length ? (
                <details className="rx-workflow-params"
                  open={workflowParamsOpen
                    ?? requiredParamSpecs(ctx.workflowComposer.specs).length > 0}
                  onToggle={(e) =>
                    setWorkflowParamsOpen(e.currentTarget.open)}>
                  <summary>Workflow parameters</summary>
                  {ctx.workflowComposer.specs
                    .filter((s) => s.name !== "prompt")
                    .map((spec) => (
                      <label className="field" key={spec.name}>
                        <span>
                          {spec.name} ({spec.type}
                          {spec.required ? ", required" : ""})
                          {spec.description ? ` — ${spec.description}` : ""}
                        </span>
                        <input
                          value={ctx.workflowComposer!.values[spec.name] ?? ""}
                          aria-label={`Workflow parameter ${spec.name}`}
                          placeholder={spec.type === "secret_ref"
                            ? "secret reference (never plaintext)"
                            : spec.default !== undefined
                              ? `default: ${JSON.stringify(spec.default)}`
                              : ""}
                          onChange={(e) => ctx.workflowComposer!
                            .onChange(spec.name, e.target.value)}
                        />
                      </label>
                    ))}
                </details>
              ) : null}
              {ctx.workflowComposer.error ? (
                <p className="rx-error" role="alert">
                  {ctx.workflowComposer.error}</p>
              ) : null}
            </div>
          ) : null}
          {/* E8: dir="auto" on message bubbles + composer (+ queued
              chips) so mixed-direction content renders sanely; no
              i18n framework / full RTL layout for v1 (WAVES E8). */}
          <SlashParamsPreview templates={slashWorkflows} />
          <QueueAwareComposerInput workflow={!!ctx.workflowComposer}
            llm={selectedIsLlm} dispatchMode={effectiveDispatchMode} />
          <div className="rx-composer-toolbar">
            <ComposerPrimitive.AddAttachment
              className="rx-icon-btn" aria-label="Attach file" title="Attach file (uploads to artifact lake)">
              <Plus size={18} />
            </ComposerPrimitive.AddAttachment>
            {/* ACP Mode/Model/Effort pills are meaningless for
                workflow/LLM profiles (no ACP session): hidden, not
                N/A; LLM shows its profile model pill instead. */}
            <span className="rx-select-wrap" data-slot="profile-pill"
              title="Profile for next task — Auto routes per task (planning/coding/escalation)">
              <span className="rx-select-label">Profile</span>
              <select className="rx-mode-select" aria-label="Profile"
                value={ctx.profileId}
                onChange={(e) => ctx.onSelectProfile?.(e.target.value)}>
                <option value="auto">✨ Auto</option>
                {ctx.profiles.map((p) => (
                  <option key={p.id} value={p.id}>
                    {profileIcon(p)} {p.name ?? p.id}
                  </option>
                ))}
                {(ctx.agents ?? [])
                  .filter((a: any) => !ctx.profiles.some(
                    (p) => p.agent_id === a.id))
                  .map((a: any) => (
                    <option key={`agent:${a.id}`} value={`agent:${a.id}`}>
                      {a.name ?? a.id} · {a.transport ?? "stdio"} (new profile)
                    </option>
                  ))}
              </select>
            </span>
            {ctx.profileId === "auto" ? (
              <span className="rx-workflow-pill" data-slot="auto-pill"
                title="Auto: planning -> strongest planner, coding -> local coder, repeated failures escalate">
                Auto routing
              </span>
            ) : ctx.workflowComposer ? (
              <span className="rx-workflow-pill" data-slot="workflow-pill">
                <FilePlay size={13} aria-hidden /> Workflow
              </span>
            ) : selectedIsLlm && selectedProfile ? (
              <span className="rx-select-wrap"
                data-slot="llm-model-pill"
                title="Direct LLM model from the profile (no ACP mode/effort)">
                <BrainCircuit size={13} aria-hidden />
                <span className="rx-select-label">Model</span>
                <span className="rx-select-value">
                  {selectedProfile.llm_model ?? "N/A"}
                  {" "}({llmPresetLabel(selectedProfile.llm_preset)})
                </span>
              </span>
            ) : (
              <ModeConfigSelects seed={acp}
                fallbackModel={ctx.profiles.find((p) => p.id === ctx.profileId)?.model_id}
                modelPersistKey={`${ctx.conversationId}:${ctx.profileId}`}
                onSetMode={(m) => void setMode(m)}
                onSetConfig={(id, v) => void setConfig(id, v)} />
            )}
            <span className="rx-composer-spacer" />
            <ContextRing
              limit={contextWindow && contextWindow.source !== "default"
                ? contextWindow.tokens : undefined}
              conversationId={ctx.conversationId}
              limitSource={contextWindow
                ? contextWindow.source === "profile"
                  ? "profile context_window_tokens"
                  : contextWindow.source === "effective"
                    ? "memory-aware effective window"
                    : contextWindow.source === "provider"
                      ? "provider model metadata"
                      : "server default (set context_window_tokens on the profile)"
                : undefined} />
            <ComposerPrimitive.Dictate
              className="rx-icon-btn" aria-label="Dictate" title="Dictate (browser speech recognition)">
              <Mic size={16} />
            </ComposerPrimitive.Dictate>
            <ComposerPrimitive.StopDictation
              className="rx-icon-btn" aria-label="Stop dictation" title="Stop dictation">
              <Square size={14} />
            </ComposerPrimitive.StopDictation>
            <ComposerOverflow mode={effectiveDispatchMode}
              onChooseMode={chooseDispatchMode}>
              <span className="rx-overflow-row">
                <span className="rx-overflow-label">Context</span>
                <ContextRing
                  limit={contextWindow && contextWindow.source !== "default"
                    ? contextWindow.tokens : undefined}
                  conversationId={ctx.conversationId} />
              </span>
              <span className="rx-overflow-row">
                <span className="rx-overflow-label">Dictate</span>
                <ComposerPrimitive.Dictate
                  className="rx-icon-btn" aria-label="Dictate (overflow)"
                  title="Dictate (browser speech recognition)">
                  <Mic size={16} />
                </ComposerPrimitive.Dictate>
                <ComposerPrimitive.StopDictation
                  className="rx-icon-btn" aria-label="Stop dictation (overflow)"
                  title="Stop dictation">
                  <Square size={14} />
                </ComposerPrimitive.StopDictation>
              </span>
              {selectedIsLlm && selectedProfile ? (
                <span className="rx-overflow-row">
                  <span className="rx-overflow-label">Model</span>
                  <span>{selectedProfile.llm_model ?? "N/A"} ({llmPresetLabel(selectedProfile.llm_preset)})</span>
                </span>
              ) : null}
            </ComposerOverflow>
            <ThreadPrimitive.If running={false}>
              <ComposerPrimitive.Send className="rx-send" aria-label="Send" title="Send"><ArrowUp size={16} /></ComposerPrimitive.Send>
            </ThreadPrimitive.If>
            {/* B1: while streaming, Send queues instead of vanishing;
                Stop stays available beside it. Visible "Queue" label
                (icon+text pill), not tooltip-only — LI 2026-12-25. */}
            <ThreadPrimitive.If running>
              <DispatchControls agent={agent}
                conversationId={ctx.conversationId}
                profileId={ctx.profileId} isLlm={selectedIsLlm}
                mode={effectiveDispatchMode}
                onChooseMode={chooseDispatchMode}
                onChip={upsertSteerChip}
                onParallel={(chip) =>
                  setParallelChips((prev) => [...prev, chip])} />
              <ComposerPrimitive.Cancel className="rx-stop" aria-label="Stop" title="Stop"><Square size={14} /></ComposerPrimitive.Cancel>
            </ThreadPrimitive.If>
          </div>
        </ComposerPrimitive.Root>
        </ComposerPrimitive.TriggerPopoverRoot>
        <NoticeToasts />
      </ThreadPrimitive.Root>
      </ApprovalDecisionProvider>
      </AcpSeedContext.Provider>
      </RestContext.Provider>
    </AssistantRuntimeProvider>
  );
}

// ---------- app shell ----------

export function RaxorChat(props: RaxorChatProps = {}) {
  const [theme, setThemeState] = useState<Theme>(() => initialTheme(props.theme ?? props.defaultTheme));
  const windowControls: WindowControlsPreference = props.windowControls
    ?? ((q) => q === "mac" || q === "standard" ? q : "auto")(
      new URLSearchParams(location.search).get("windowControls"));
  const setTheme = useCallback((t: Theme) => { setThemeState(t); props.onThemeChange?.(t); }, [props.onThemeChange]);
  // Concise mode (LI 2026-12-30): prompts + final responses +
  // HITL only, like Muse; detailed mode shows thinking/tools.
  const [concise, setConcise] = useState(
    () => localStorage.getItem("raxor-concise") === "1");
  const toggleConcise = useCallback(() => {
    setConcise((v) => {
      localStorage.setItem("raxor-concise", v ? "0" : "1");
      return !v;
    });
  }, []);
  useEffect(() => { if (props.theme) setThemeState(props.theme); }, [props.theme]);
  const [serverUrl, setServerUrl] = useState(
    () => props.serverUrl ?? localStorage.getItem("raxor-server") ?? DEFAULT_SERVER);
  // Remembered token (localStorage) survives new tab / browser
  // restart / Tauri relaunch; session copy covers same-tab
  // reload when remember is off. See persistence.ts.
  const [token, setToken] = useState(
    () => props.apiKey ?? loadStoredToken());
  const [rememberConnection, setRememberConnection] = useState(
    () => loadRememberPref());
  const [status, setStatus] = useState<ConnStatus>("disconnected");
  const [error, setError] = useState("");
  const [profiles, setProfiles] = useState<Profile[]>([]);
  const [agents, setAgents] = useState<AgentInfo[]>([]);
  // Per-conversation profile/workspace selection persists across
  // reload (LI 2026-12-27); restored here for the initial
  // conversation, validated against server lists on connect.
  const [profileId, setProfileId] = useState(() =>
    props.profileId ?? props.agentId
    ?? loadSelection(localStorage.getItem("raxor-conversation") ?? "")
      .profileId
    ?? "default");
  const [threads, setThreads] = useState<ThreadInfo[]>([]);
  const [workspaces, setWorkspaces] = useState<WorkspaceInfo[]>([]);
  const [editorPath, setEditorPath] = useState<string>("");
  const [workspaceId, setWorkspaceId] = useState(() =>
    loadSelection(localStorage.getItem("raxor-conversation") ?? "")
      .workspaceId ?? "");
  const [workspaceFiles, setWorkspaceFiles] = useState<string[]>([]);
  const [newRoot, setNewRoot] = useState("");
  const [conversationId, setConversationId] = useState(() => {
    // Persist the initial id too: generating without storing made
    // every reload start a fresh conversation (history/activity
    // "disappearing", LI 2026-12-24).
    const existing = localStorage.getItem("raxor-conversation");
    if (existing) return existing;
    const id = crypto.randomUUID();
    localStorage.setItem("raxor-conversation", id);
    return id;
  });
  const [session, setSession] = useState(0); // bump to remount chat on reconnect
  // Workflow run launched from dialog: chat history is the run
  // presentation (steps + output), so reload it on launch and
  // whenever a transition settles / the run terminates.
  const [historyNonce, setHistoryNonce] = useState(0);
  const restRef = useRef<any>(null);
  const [threadQuery, setThreadQuery] = useState("");
  const [acpSeed, setAcpSeed] = useState<any>(undefined);
  const [liveAcp, setLiveAcp] = useState<any>(undefined);
  // Popup card dialogs (no sidebar): open-order array = z-order,
  // last is topmost. Geometry persisted per dialog.
  const willAutoConnect = shouldAutoConnect({
    token: props.apiKey ?? loadStoredToken(),
    autoConnectPref: (() => {
      try { return localStorage.getItem(AUTO_CONNECT_KEY); }
      catch { return null; }
    })(),
  });
  const [openDialogs, setOpenDialogs] = useState<RaxorDialogId[]>(() =>
    props.defaultOpenDialogs
      ?? (props.defaultPanelOpen === false || willAutoConnect
        ? [] : ["connection"]));
  const [dialogGeometry, setDialogGeometry] =
    useState<Record<string, DialogGeometry>>(() => loadDialogGeometry());
  // B4: dialogs are container-relative. Track the root size; clamp
  // + persist geometry per container-size bucket.
  const rootRef = useRef<HTMLDivElement | null>(null);
  const [containerBounds, setContainerBounds] = useState<DialogBounds>(
    () => ({ w: window.innerWidth, h: window.innerHeight }));
  const boundsRef = useRef(containerBounds);
  boundsRef.current = containerBounds;
  useEffect(() => {
    const el = rootRef.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(([e]) => {
      const next = { w: e.contentRect.width, h: e.contentRect.height };
      setContainerBounds((prev) =>
        Math.abs(prev.w - next.w) < 1 && Math.abs(prev.h - next.h) < 1
          ? prev : next);
    });
    ro.observe(el);
    return () => ro.disconnect();
  }, []);
  const setGeometry = useCallback((id: RaxorDialogId, g: DialogGeometry) => {
    setDialogGeometry((all) => {
      const next = { ...all, [dialogGeometryKey(id, boundsRef.current)]: g };
      saveDialogGeometry(next);
      return next;
    });
  }, []);
  // Dockable panels (LI 2026-12-28): placement/sizes/order/weights
  // persist; narrow containers fall back to popups (see dialogs.tsx).
  const [dockLayout, setDockLayout] =
    useState<DockLayout>(() => loadDockLayout());
  const dockLayoutRef = useRef(dockLayout);
  dockLayoutRef.current = dockLayout;
  const updateDockLayout = useCallback(
    (mutate: (layout: DockLayout) => DockLayout) => {
      setDockLayout((prev) => {
        const next = mutate(prev);
        saveDockLayout(next);
        return next;
      });
    }, []);
  const changePlacement = useCallback(
    (id: RaxorDialogId, placement: DialogPlacement) => {
      updateDockLayout((prev) => {
        const order: DockLayout["order"] = {};
        for (const side of ["left", "right", "bottom"] as DockSide[]) {
          order[side] = (prev.order[side] ?? []).filter((d) => d !== id);
        }
        if (placement === "left" || placement === "right"
          || placement === "bottom") {
          order[placement] = [...(order[placement] ?? []), id];
        }
        const current = prev.placements[id]
          ?? DEFAULT_PLACEMENTS[id] ?? "right";
        const restorePlacements = { ...prev.restorePlacements };
        if (placement === "max" && current !== "max") {
          restorePlacements[id] = current;
        }
        // Leaving max: hand the header tab to another maximised
        // card if this one was active.
        let maxActive = prev.maxActive;
        if (placement === "max") maxActive = id;
        else if (maxActive === id) {
          maxActive = (Object.keys(prev.placements).find((other) =>
            other !== id
            && prev.placements[other as RaxorDialogId] === "max")
            ) as RaxorDialogId | undefined;
        }
        return {
          ...prev, order, maxActive, restorePlacements,
          placements: { ...prev.placements, [id]: placement },
        };
      });
      setOpenDialogs((open) => open.includes(id) ? open : [...open, id]);
    }, [updateDockLayout]);
  const restoreMaximised = useCallback((id: RaxorDialogId) => {
    const back = dockLayoutRef.current.restorePlacements[id] ?? "popup";
    changePlacement(id, back);
  }, [changePlacement]);
  const [maxMenuOpen, setMaxMenuOpen] = useState(false);
  useEffect(() => {
    if (!maxMenuOpen) return;
    const onDown = (e: MouseEvent) => {
      if (!(e.target as HTMLElement).closest(".rx-max-tab-wrap")) {
        setMaxMenuOpen(false);
      }
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setMaxMenuOpen(false);
    };
    addEventListener("mousedown", onDown);
    addEventListener("keydown", onKey);
    return () => {
      removeEventListener("mousedown", onDown);
      removeEventListener("keydown", onKey);
    };
  }, [maxMenuOpen]);
  const dockPanelRefs =
    useRef<Partial<Record<DockSide, HTMLElement | null>>>({});
  const panelDragStart = useRef(0);
  const sectionDragStart = useRef<{
    weights: DockLayout["sectionWeights"]; panelPx: number;
  }>({ weights: {}, panelPx: 0 });
  const focusDialog = useCallback((id: RaxorDialogId) => {
    setOpenDialogs((open) => open[open.length - 1] === id
      ? open : [...open.filter((d) => d !== id), id]);
    if (dockLayoutRef.current.placements[id] === "max"
      && dockLayoutRef.current.maxActive !== id) {
      updateDockLayout((prev) => ({ ...prev, maxActive: id }));
    }
  }, [updateDockLayout]);
  const closeDialog = useCallback((id: RaxorDialogId) => {
    setOpenDialogs((open) => {
      const next = open.filter((d) => d !== id);
      if (dockLayoutRef.current.maxActive === id) {
        const other = next.find((d) =>
          dockLayoutRef.current.placements[d] === "max");
        updateDockLayout((prev) => ({ ...prev, maxActive: other }));
      }
      return next;
    });
  }, [updateDockLayout]);
  const openDialogsRef = useRef<RaxorDialogId[]>([]);
  // Opening a card while another is maximised would strand it in
  // the hidden workspace; maximise the newly opened card instead
  // (restore returns it to its remembered placement).
  const maybeAutoMax = useCallback((id: RaxorDialogId) => {
    const layout = dockLayoutRef.current;
    const anyMax = openDialogsRef.current.some(
      (d) => layout.placements[d] === "max");
    if (anyMax && layout.placements[id] !== "max"
      && !openDialogsRef.current.includes(id)) {
      changePlacement(id, "max");
      return true;
    }
    return false;
  }, [changePlacement]);
  const toggleDialog = useCallback((id: RaxorDialogId) => {
    if (maybeAutoMax(id)) return;
    setOpenDialogs((open) => open.includes(id)
      ? open.filter((d) => d !== id) : [...open, id]);
  }, [maybeAutoMax]);
  const openDialog = useCallback((id: RaxorDialogId) => {
    if (maybeAutoMax(id)) return;
    setOpenDialogs((open) => open.includes(id)
      ? [...open.filter((d) => d !== id), id] : [...open, id]);
    if (dockLayoutRef.current.placements[id] === "max") {
      updateDockLayout((prev) => ({ ...prev, maxActive: id }));
    }
  }, [updateDockLayout, maybeAutoMax]);
  // Workflow view state lives here so its toggles render in the
  // dialog title bar (left of maximise/close), not as body rows.
  const [workflowView, setWorkflowView] = useState<WorkflowViewState>({
    mode: "petri", granularity: "run", density: "concise",
    promptSelection: "latest",
  });
  const [workflowMeta, setWorkflowMeta] = useState("");
  const [workflowPrompts, setWorkflowPrompts] =
    useState<WorkflowPromptOption[]>([]);
  const patchWorkflowView = useCallback(
    (patch: Partial<WorkflowViewState>) => {
      if (patch.promptSelection != null) {
        try {
          localStorage.setItem(
            `rx-wf-prompt:${conversationId}`, patch.promptSelection);
        } catch { /* selection still applies for the session */ }
      }
      setWorkflowView((v) => ({ ...v, ...patch }));
    }, [conversationId]);
  // Prompt filter selection persists per conversation (panel also
  // writes it; host restores on conversation switch).
  useEffect(() => {
    try {
      const saved = localStorage.getItem(`rx-wf-prompt:${conversationId}`);
      setWorkflowView((v) => ({ ...v, promptSelection: saved ?? "latest" }));
    } catch { /* default latest */ }
  }, [conversationId]);
  const [renaming, setRenaming] = useState<{ id: string; value: string; source: "header" | "list" } | null>(null);
  // User renames win over agent session_info titles (which would
  // otherwise revert the name on the next state update).
  const titleOverrides = useRef<Record<string, string>>({});
  const headerRef = useRef<HTMLElement | null>(null);
  // Layout modes (LI 2026-12-30, ribbon removed): chat only /
  // chat+right / left+chat+right, plus independent bottom panel.
  const [layoutMode, setLayoutMode] = useState<"chat" | "right" | "all">(
    () => {
      try {
        const v = localStorage.getItem("raxor-layout-mode");
        return v === "chat" || v === "right" ? v : "all";
      } catch { return "all"; }
    });
  const cycleLayout = useCallback(() => {
    setLayoutMode((m) => {
      const next = m === "all" ? "chat" : m === "chat" ? "right" : "all";
      try { localStorage.setItem("raxor-layout-mode", next); } catch { /* noop */ }
      return next;
    });
  }, []);
  const [bottomOpen, setBottomOpen] = useState<boolean>(() => {
    try { return localStorage.getItem("raxor-bottom-open") !== "0"; }
    catch { return true; }
  });
  const toggleBottom = useCallback(() => {
    setBottomOpen((o) => {
      try { localStorage.setItem("raxor-bottom-open", o ? "0" : "1"); }
      catch { /* noop */ }
      return !o;
    });
  }, []);
  const [cardsMenuOpen, setCardsMenuOpen] = useState(false);
  useEffect(() => {
    if (!cardsMenuOpen) return;
    const onDown = (e: MouseEvent) => {
      if (!(e.target as HTMLElement).closest(".rx-cards-menu-wrap")) {
        setCardsMenuOpen(false);
      }
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setCardsMenuOpen(false);
    };
    addEventListener("mousedown", onDown);
    addEventListener("keydown", onKey);
    return () => {
      removeEventListener("mousedown", onDown);
      removeEventListener("keydown", onKey);
    };
  }, [cardsMenuOpen]);
  // Toggling/opening a docked card whose panel is hidden must
  // reveal the panel (else the toggle appears broken).
  const prevOpenDialogs = useRef<RaxorDialogId[]>([]);
  useEffect(() => {
    const prev = prevOpenDialogs.current;
    prevOpenDialogs.current = openDialogs;
    openDialogsRef.current = openDialogs;
    for (const id of openDialogs) {
      if (prev.includes(id)) continue;
      const side = dockLayoutRef.current.placements[id]
        ?? DEFAULT_PLACEMENTS[id] ?? "right";
      if (side === "bottom") {
        setBottomOpen(true);
        try { localStorage.setItem("raxor-bottom-open", "1"); } catch { /* noop */ }
      } else if (side === "left") {
        setLayoutMode("all");
        try { localStorage.setItem("raxor-layout-mode", "all"); } catch { /* noop */ }
      } else if (side === "right") {
        setLayoutMode((m) => {
          const next = m === "chat" ? "right" : m;
          try { localStorage.setItem("raxor-layout-mode", next); } catch { /* noop */ }
          return next;
        });
      }
    }
  }, [openDialogs]);
  // Esc closes the topmost popup dialog (rename editing cancels first).
  useEffect(() => {
    if (!openDialogs.length) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || renaming) return;
      closeDialog(openDialogs[openDialogs.length - 1]);
    };
    addEventListener("keydown", onKey);
    return () => removeEventListener("keydown", onKey);
  }, [openDialogs, renaming, closeDialog]);
  const tokenRef = useRef(token);
  tokenRef.current = token;
  // A6 queue: pending count badge + mounted runtime's decider.
  const [pendingApprovals, setPendingApprovals] = useState(0);
  const deciderRef = useRef<((id: string, d: string,
    grant?: ApprovalGrant) => Promise<void>) | null>(null);
  const registerDecider = useCallback(
    (decide: ((id: string, d: string,
      grant?: ApprovalGrant) => Promise<void>) | null) => {
      deciderRef.current = decide;
    }, []);
  // B7 prompt library: list for palette insert actions; composer
  // setter registered by the mounted Chat.
  const [savedPrompts, setSavedPrompts] = useState<SavedPrompt[]>([]);
  // WORKFLOW-ADR Slice 1: executable workflows are server-flagged
  // (on by default; RAXOR_WORKFLOWS=0 disables, reported by /health). Off: palette and
  // header hide Run/Create workflow entirely.
  const [workflowsEnabled, setWorkflowsEnabled] = useState(false);
  const [workflowTab, setWorkflowTab] = useState<"run" | "create" | "convert">("run");
  // Quick convert: nonce remounts the launch panel so each click
  // re-proposes from the then-latest prompt, even if already open.
  const [quickConvert, setQuickConvert] = useState(false);
  const [quickConvertNonce, setQuickConvertNonce] = useState(0);
  // Bumped by the workflow dialog after template changes; Chat
  // refetches its `/r` slash menu on change.
  const [templatesVersion, setTemplatesVersion] = useState(0);
  const bumpTemplatesVersion = useCallback(
    () => setTemplatesVersion((n) => n + 1), []);
  const openQuickConvert = useCallback(() => {
    setQuickConvert(true);
    setQuickConvertNonce((n) => n + 1);
    setWorkflowTab("convert");
    openDialog("workflows");
  }, [openDialog]);
  const openWorkflowsTab = useCallback(
    (tab: "run" | "create" | "convert") => {
      setQuickConvert(false);
      setWorkflowTab(tab);
      openDialog("workflows");
    }, [openDialog]);
  // Dry runs keep the workflow dialog open: the inspector dry-run
  // panel is the result surface; chat steps still refresh behind
  // it via this same polling. Live runs close the dialog first.
  const onWorkflowDryRunLaunched = useCallback((workflowRunId: string) => {
    setHistoryNonce((n) => n + 1);
    void (async () => {
      let lastSignature = "";
      for (let i = 0; i < 240; i++) {
        await new Promise((r) => setTimeout(r, 700));
        try {
          const res = await restRef.current?.(
            `/workflow-runs/${workflowRunId}`);
          if (!res?.ok) continue;
          const snap = await res.json();
          const signature = `${snap.status}:`
            + (snap.transition_executions ?? [])
              .map((e: any) => `${e.transition_key}=${e.status}`).join(",");
          // Refresh periodically too: agent_task steps stream
          // into the same conversation between execution changes,
          // and waiting_gate must keep polling so the post-approval
          // continuation appears in chat without a manual reload.
          if (signature !== lastSignature || i % 3 === 2) {
            lastSignature = signature;
            setHistoryNonce((n) => n + 1);
          }
          if (["completed", "failed", "cancelled",
            "needs_reconciliation"].includes(snap.status)) {
            setHistoryNonce((n) => n + 1);
            return;
          }
        } catch { /* keep polling */ }
      }
    })();
  }, []);
  // Autonomous conversion steps land in the chat as an assistant
  // message updated server-side; refresh history while it runs.
  const onAutonomousLaunched = useCallback((autonomousId: string) => {
    setHistoryNonce((n) => n + 1);
    void (async () => {
      for (let i = 0; i < 600; i++) {
        await new Promise((r) => setTimeout(r, 700));
        try {
          const res = await restRef.current?.(
            `/workflow-autonomous-conversions/${autonomousId}`);
          if (!res?.ok) continue;
          const record = await res.json();
          setHistoryNonce((n) => n + 1);
          if (["published", "verified", "failed", "inconclusive"]
              .includes(record.status)) return;
        } catch { /* transient; keep watching */ }
      }
    })();
  }, []);
  const onWorkflowRunLaunched = useCallback((workflowRunId: string) => {
    closeDialog("workflows");
    onWorkflowDryRunLaunched(workflowRunId);
  }, [closeDialog, onWorkflowDryRunLaunched]);
  const composerSetRef = useRef<((text: string) => void) | null>(null);
  const registerComposer = useCallback(
    (setText: ((text: string) => void) | null) => {
      composerSetRef.current = setText;
    }, []);
  const insertSavedPrompt = useCallback((prompt: SavedPrompt) => {
    const ta = document.querySelector<HTMLTextAreaElement>(".rx-composer-input");
    const next = insertPromptText(ta?.value ?? "", prompt.body);
    composerSetRef.current?.(next);
    setTimeout(() => {
      const el = document.querySelector<HTMLTextAreaElement>(".rx-composer-input");
      el?.focus();
      el?.setSelectionRange(el.value.length, el.value.length);
    }, 30);
  }, []);

  useEffect(() => {
    document.documentElement.dataset.theme = theme;
    const url = new URL(location.href);
    if (url.searchParams.get("theme") !== theme) {
      url.searchParams.set("theme", theme);
      history.replaceState(null, "", url);
    }
  }, [theme]);

  const agent = useMemo(() => {
    if (status !== "connected") return null;
    return new RaxorHttpAgent({
      url: `${serverUrl.replace(/\/$/, "")}/ag-ui`,
      getAccessToken: () => tokenRef.current,
      threadId: conversationId,
      conversationId,
      profileId,
      workspaceId: workspaceId || undefined,
      frontendTools: (props.frontendTools ?? []).map((t) => ({
        name: t.name, description: t.description,
        parameters: t.parameters,
      })),
    });
    // profileId changes go through setProfileId, not a new agent/runtime.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [status, serverUrl, conversationId, session]);

  useEffect(() => {
    agent?.setFrontendTools((props.frontendTools ?? []).map((t) => ({
      name: t.name, description: t.description,
      parameters: t.parameters,
    })));
  }, [agent, props.frontendTools]);

  const rest = useCallback(async (path: string, init: RequestInit = {}) => {
    const headers = new Headers(init.headers);
    headers.set("authorization", `Bearer ${tokenRef.current}`);
    if (init.body) headers.set("content-type", "application/json");
    return fetch(`${serverUrl.replace(/\/$/, "")}/api/v1${path}`, { ...init, headers });
  }, [serverUrl]);

  restRef.current = rest;
  const refreshSavedPrompts = useCallback(async () => {
    try {
      const r = await rest("/saved-prompts");
      if (r.ok) setSavedPrompts(items(await r.json()));
    } catch { /* palette just has no prompt actions */ }
  }, [rest]);
  useEffect(() => {
    if (status === "connected") void refreshSavedPrompts();
    else setSavedPrompts([]);
  }, [status, refreshSavedPrompts]);

  const refreshThreads = useCallback(async () => {
    try {
      const res = await rest("/conversations?limit=50");
      if (res.ok) setThreads(items(await res.json()).filter((t) => !t.archived_at)
        .map((t) => titleOverrides.current[t.id]
          ? { ...t, title: titleOverrides.current[t.id] } : t));
    } catch { /* panel stays as-is */ }
  }, [rest]);

  const connect = useCallback(async () => {
    setStatus("connecting");
    setError("");
    const base = serverUrl.replace(/\/$/, "");
    try {
      const health = await fetch(`${base}/api/v1/health`);
      if (!health.ok) throw new Error(`server answered ${health.status} on /api/v1/health`);
      const healthBody = await health.json().catch(() => null);
      setWorkflowsEnabled(healthBody?.workflows_enabled === true);
    } catch (e: any) {
      setStatus("error");
      setError(`Cannot reach raxor-server at ${base} — is it running? (${e?.message ?? e})`);
      return;
    }
    try {
      const [pRes, aRes, wRes, tRes] = await Promise.all([
        rest("/profiles"), rest("/agents"),
        rest("/workspaces").catch(() => null),
        rest("/conversations?limit=50").catch(() => null),
      ]);
      if (pRes.status === 401 || aRes.status === 401) {
        // Stale/wrong key: forget stored copies so auto-connect
        // cannot loop on it; the typed value stays in the field.
        if (!props.apiKey) clearStoredToken();
        setStatus("error");
        setError("API key rejected (401). Paste the bootstrap key from RAXOR_LAKE_DIR/bootstrap-api-key.txt.");
        return;
      }
      if (!pRes.ok || !aRes.ok) throw new Error(`profiles/agents fetch failed (${pRes.status}/${aRes.status})`);
      const profs = items(await pRes.json()) as Profile[];
      setProfiles(profs);
      setAgents(items(await aRes.json()) as AgentInfo[]);
      const wsList = (wRes?.ok
        ? items(await wRes.json()) : []) as WorkspaceInfo[];
      setWorkspaces(wsList);
      const threadList = (tRes?.ok
        ? items(await tRes.json()).filter((t: any) => !t.archived_at)
        : []) as ThreadInfo[];
      if (threadList.length) setThreads(threadList);
      // Restore this conversation's profile/workspace selection
      // (validated; server-bound workspace is the fallback).
      // persist is null when the saved selection is merely
      // invalid on this server — fall back in the UI without
      // clobbering the stored selection.
      const restored = resolveRestoredSelection({
        saved: loadSelection(conversationId),
        currentProfileId: profileId,
        currentWorkspaceId: workspaceId,
        profileIds: profs.map((p) => p.id),
        workspaceIds: wsList.map((w) => w.id),
        boundWorkspaceId: threadList
          .find((t) => t.id === conversationId)
          ?.primary_workspace_id ?? "",
      });
      if (restored.profileId && restored.profileId !== profileId) {
        setProfileId(restored.profileId);
      }
      if (restored.workspaceId !== workspaceId) {
        setWorkspaceId(restored.workspaceId);
      }
      if (restored.persist) {
        saveSelection(conversationId, restored.persist);
      }
      localStorage.setItem("raxor-server", serverUrl);
      try { localStorage.setItem(AUTO_CONNECT_KEY, "1"); } catch { /* */ }
      // Host-supplied keys are never persisted (host owns them).
      if (!props.apiKey) {
        persistToken(tokenRef.current, rememberConnection);
      }
      setSession((s) => s + 1);
      setStatus("connected");
      closeDialog("connection");
      void refreshThreads();
    } catch (e: any) {
      setStatus("error");
      setError(e?.message ?? String(e));
    }
  }, [serverUrl, rest, profileId, workspaceId, conversationId,
    refreshThreads, closeDialog, rememberConnection, props.apiKey]);

  // Reload persistence: auto-reconnect with the stored token
  // (remembered localStorage, or the tab's session copy) instead
  // of reopening the ACP service dialog (LI 2026-12-27).
  // Explicit Disconnect opts out and forgets the remembered copy.
  const autoConnectTried = useRef(false);
  useEffect(() => {
    if (autoConnectTried.current || !willAutoConnect) return;
    autoConnectTried.current = true;
    void connect().then(() => {
      // Failed auto-connect: surface the dialog with the error.
      setStatus((st) => {
        if (st === "error") openDialog("connection");
        return st;
      });
    });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // Selection persistence is explicit at each mutation point
  // (applyProfileSelection, selectWorkspace, newConversation,
  // connect restore) — deliberately NOT a blanket effect on
  // [status, conversationId, profileId, workspaceId]: switching
  // to a conversation whose saved profile is absent/invalid
  // would otherwise overwrite its stored selection with the
  // previous conversation's profile.

  // Selected profile + workflow-profile composer params. For a
  // workflow profile, fetch its template's params (pinned revision
  // when policy=pinned, else latest published), prefill defaults,
  // and push coerced values to the transport as
  // forwardedProps.workflowParams. Seeded defaults alone are fine:
  // nothing required -> the form stays collapsed.
  const selectedProfile = profiles.find((p) => p.id === profileId);
  const selectedIsWorkflow = isWorkflowProfile(selectedProfile);
  const selectedIsLlm = isLlmProfile(selectedProfile);
  const [workflowSpecs, setWorkflowSpecs] = useState<WorkflowParamSpec[]>([]);
  const [workflowParamValues, setWorkflowParamValues] =
    useState<Record<string, string>>({});
  const [workflowParamError, setWorkflowParamError] = useState("");
  useEffect(() => {
    if (status !== "connected" || !selectedIsWorkflow
        || !selectedProfile?.workflow_template_id) {
      setWorkflowSpecs([]);
      setWorkflowParamValues({});
      setWorkflowParamError("");
      agent?.setWorkflowParams(undefined);
      return;
    }
    let live = true;
    const templateId = selectedProfile.workflow_template_id;
    void (async () => {
      try {
        const res = await rest(
          `/workflow-templates/${encodeURIComponent(templateId)}`);
        if (!live) return;
        if (!res.ok) {
          setWorkflowSpecs([]);
          setWorkflowParamError(
            `Workflow template ${templateId} could not be loaded (${res.status}).`);
          return;
        }
        const template = await res.json();
        const revision = selectedProfile.workflow_revision_policy === "pinned"
          ? (template.revisions ?? []).find(
              (r: any) => r.id
                === selectedProfile.workflow_template_revision_id)
            ?? template.latest_published_revision
          : template.latest_published_revision;
        const definition = typeof revision?.definition_json === "string"
          ? (() => { try { return JSON.parse(revision.definition_json); }
                     catch { return null; } })()
          : revision?.definition_json;
        const specs: WorkflowParamSpec[] = definition?.params ?? [];
        if (!live) return;
        setWorkflowSpecs(specs);
        setWorkflowParamValues(paramDefaultValues(specs));
        setWorkflowParamError(revision ? ""
          : `Workflow template ${templateId} has no published revision yet.`);
      } catch (e: any) {
        if (live) {
          setWorkflowParamError(
            `Workflow template load failed: ${e?.message ?? e}`);
        }
      }
    })();
    return () => { live = false; };
    // Re-fetch when the profile (or its template/policy) changes.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [status, profileId, selectedIsWorkflow,
    selectedProfile?.workflow_template_id,
    selectedProfile?.workflow_revision_policy,
    selectedProfile?.workflow_template_revision_id, rest]);
  useEffect(() => {
    if (!selectedIsWorkflow) return;
    const specs = workflowSpecs.filter((s) => s.name !== "prompt");
    const coerced = coerceParams(specs, workflowParamValues);
    if (coerced.ok) {
      setWorkflowParamError((prev) =>
        prev.startsWith("Parameter ") ? "" : prev);
      agent?.setWorkflowParams(
        Object.keys(coerced.params).length ? coerced.params : undefined);
    } else {
      setWorkflowParamError(coerced.error);
      agent?.setWorkflowParams(undefined);
    }
  }, [agent, selectedIsWorkflow, workflowSpecs, workflowParamValues]);

  // Seed folded ACP state (commands/mode/config) before the first prompt
  // so the slash palette and composer selectors are populated.
  const seedConvRef = useRef("");
  useEffect(() => {
    if (status !== "connected") return;
    // Workflow/LLM profiles have no ACP session to seed (and no
    // ACP mode/effort pills): never POST acp-session for them.
    if (selectedIsWorkflow || selectedIsLlm) return;
    let live = true;
    if (seedConvRef.current !== conversationId) {
      seedConvRef.current = conversationId;
      setAcpSeed(undefined); // never leak another conversation's state
    }
    // Retry while mode/config state is still empty: a seed that
    // raced session setup (or a superseded session) must not leave
    // the composer without MODE/MODEL/PERMISSIONS pills for the
    // whole page load (LI 2026-12-25).
    let timer: ReturnType<typeof setTimeout> | undefined;
    const attempt = (n: number) => {
      void rest(`/conversations/${conversationId}/acp-session`, {
        method: "POST",
        body: JSON.stringify({ profileId, workspaceId: workspaceId || undefined }),
      }).then(async (r) => {
        if (!live) return;
        const state = r.ok ? (await r.json()).state : undefined;
        if (state) {
          // Monotonic: a partial/empty seed never blanks known state.
          setAcpSeed((prev: any) => mergeSessionState(prev, state));
        }
        const acp = state?.acp ?? {};
        const hasPills = (Array.isArray(acp.modes) && acp.modes.length)
          || (Array.isArray(acp.configOptions) && acp.configOptions.length)
          || acp.currentModeId;
        if (!hasPills && n < 3) timer = setTimeout(() => attempt(n + 1), 2500);
      }).catch(() => {
        if (live && n < 3) timer = setTimeout(() => attempt(n + 1), 2500);
      });
    };
    attempt(0);
    return () => { live = false; if (timer) clearTimeout(timer); };
  }, [status, conversationId, profileId, workspaceId, rest,
    selectedIsWorkflow, selectedIsLlm]);

  useEffect(() => {
    if (status !== "connected") return;
    const t = setInterval(() => void refreshThreads(), 10_000);
    return () => clearInterval(t);
  }, [status, refreshThreads]);

  useEffect(() => {
    if (status !== "connected") { setPendingApprovals(0); return; }
    let live = true;
    const poll = async () => {
      try {
        const [a, e] = await Promise.all([
          rest("/approvals?status=pending"),
          rest("/elicitations?status=pending"),
        ]);
        const n = (a.ok ? items(await a.json()).length : 0)
          + (e.ok ? items(await e.json()).length : 0);
        if (live) setPendingApprovals(n);
      } catch { /* badge stays */ }
    };
    void poll();
    const t = setInterval(() => void poll(), 5000);
    return () => { live = false; clearInterval(t); };
  }, [status, rest]);

  const disconnect = () => {
    // Explicit disconnect opts out of reload auto-connect and
    // forgets the remembered token; the tab's session copy stays
    // for a one-click manual reconnect.
    try { localStorage.setItem(AUTO_CONNECT_KEY, "0"); } catch { /* */ }
    if (!props.apiKey) forgetRememberedToken();
    setStatus("disconnected");
    setError("");
    openDialog("connection");
  };

  // Select + persist a profile for this conversation (explicit
  // save; see the note where the blanket effect used to be).
  const applyProfileSelection = (id: string) => {
    setProfileId(id);
    agent?.setProfileId(id);
    saveSelection(conversationId,
      { profileId: id, workspaceId });
  };

  const selectProfile = async (value: string) => {
    // Agents without a profile (e.g. Copilot CLI) get one created on demand,
    // then selected — the server resolves profileId -> agent per run.
    if (value.startsWith("agent:")) {
      const agentId = value.slice("agent:".length);
      const info = agents.find((a) => a.id === agentId);
      const res = await rest("/profiles", {
        method: "POST",
        body: JSON.stringify({
          id: agentId,
          name: info?.name ?? agentId,
          agent_id: agentId,
          approval_policy_id: "default",
        }),
      });
      if (!res.ok) {
        setError(`Could not create profile for ${agentId} (${res.status})`);
        return;
      }
      const created = await res.json();
      setProfiles((ps) => [...ps.filter((p) => p.id !== created.id), created]);
      value = created.id;
    }
    applyProfileSelection(value);
    const chosen = profiles.find((p) => p.id === value);
    if (isWorkflowProfile(chosen) || isLlmProfile(chosen)) {
      // No ACP session behind a workflow/LLM profile: drop stale
      // ACP state so slash commands/pills from the previous agent go.
      setLiveAcp(undefined);
      setAcpSeed(undefined);
    }
  };

  // Add workflow profile: select the seeded workflow-latest-file
  // profile; on a server without the seed, create it pointing at
  // the seeded latest-file-first-row template (latest policy).
  const selectWorkflowProfile = async () => {
    const seeded = profiles.find((p) => p.id === "workflow-latest-file")
      ?? profiles.find((p) => isWorkflowProfile(p));
    if (seeded) {
      await selectProfile(seeded.id);
      return;
    }
    const res = await rest("/profiles", {
      method: "POST",
      body: JSON.stringify({
        id: "workflow-latest-file",
        name: "Workflow · Latest file first row",
        description: "Runs the latest-file-first-row workflow template "
          + "instead of an ACP agent.",
        executor_kind: "workflow",
        workflow_template_id: "latest-file-first-row",
        workflow_revision_policy: "latest",
        agent_id: "",
        approval_policy_id: "default",
      }),
    });
    if (!res.ok) {
      setError(`Could not create workflow profile (${res.status})`);
      return;
    }
    const created = await res.json();
    setProfiles((ps) => [...ps.filter((p) => p.id !== created.id), created]);
    applyProfileSelection(created.id);
    setLiveAcp(undefined);
    setAcpSeed(undefined);
  };

  // Add LLM profile (ACP service dialog): preset/base-url/model/
  // secret-ref form; create + select on submit.
  const [showLlmForm, setShowLlmForm] = useState(false);
  const [llmName, setLlmName] = useState("");
  const [llmDraft, setLlmDraft] = useState<LlmDraft>(EMPTY_LLM_DRAFT);
  const [llmError, setLlmError] = useState("");
  const [llmCreating, setLlmCreating] = useState(false);
  const createLlmProfile = async () => {
    const invalid = llmDraftError(llmDraft);
    if (invalid) { setLlmError(invalid); return; }
    setLlmCreating(true);
    setLlmError("");
    try {
      const name = llmName.trim()
        || `${llmPresetLabel(llmDraft.preset)} · ${llmDraft.model.trim()}`;
      const res = await rest("/profiles", {
        method: "POST",
        body: JSON.stringify(llmProfileCreatePayload({
          id: llmProfileId(llmDraft, profiles.map((p) => p.id)),
          name, draft: llmDraft,
        })),
      });
      if (!res.ok) {
        const detail = await res.json().catch(() => null);
        setLlmError(detail?.error
          ? `Could not create LLM profile: ${detail.error}`
          : `Could not create LLM profile (${res.status})`);
        return;
      }
      const created = await res.json();
      setProfiles((ps) => [...ps.filter((p) => p.id !== created.id), created]);
      applyProfileSelection(created.id);
      setLiveAcp(undefined);
      setAcpSeed(undefined);
      setShowLlmForm(false);
      setLlmName("");
      setError("");
    } catch (e: any) {
      setLlmError(`Could not create LLM profile: ${e?.message ?? e}`);
    } finally {
      setLlmCreating(false);
    }
  };

  const [workspaceNotice, setWorkspaceNotice] = useState("");
  // D4 host git-status for the selected workspace (read-only).
  const [gitStatus, setGitStatus] = useState<any>(null);
  const refreshGitStatus = useCallback(async (fresh = false) => {
    if (!workspaceId) { setGitStatus(null); return; }
    const r = await rest(
      `/workspaces/${workspaceId}/git-status${fresh ? "?fresh=1" : ""}`)
      .catch(() => null);
    setGitStatus(r?.ok ? await r.json() : null);
  }, [rest, workspaceId]);
  useEffect(() => {
    if (status === "connected") void refreshGitStatus();
  }, [status, refreshGitStatus]);
  const selectWorkspace = async (id: string) => {
    setWorkspaceId(id);
    saveSelection(conversationId, { profileId, workspaceId: id });
    setWorkspaceFiles([]);
    agent?.setWorkspaceId(id || undefined);
    if (!id) { setWorkspaceNotice(""); return; }
    // Bind as the conversation's primary workspace (ADR §8); the server
    // supersedes any ACP session created in the old cwd, so the next
    // run starts in this root. @-mentions complete from its files.
    const patch = await rest(`/conversations/${conversationId}`, {
      method: "PATCH", body: JSON.stringify({ primary_workspace_id: id }),
    }).catch(() => null);
    if (patch && !patch.ok && patch.status !== 404) {
      setError(`Binding workspace failed (${patch.status}) — agent cwd unchanged.`);
      return;
    }
    const root = workspaces.find((w) => w.id === id)?.root_path;
    setWorkspaceNotice(
      `Agent session will (re)start in ${root ?? "the selected workspace"} on the next message.`);
    setError("");
    const res = await rest(`/workspaces/${id}/files?limit=200`).catch(() => null);
    if (res?.ok) {
      setWorkspaceFiles(items(await res.json())
        .filter((f: any) => f.kind === "file").map((f: any) => f.path));
    }
  };

  const registerWorkspace = async () => {
    const root = newRoot.trim();
    if (!root) return;
    const res = await rest("/workspaces", {
      method: "POST",
      body: JSON.stringify({
        name: root.split("/").filter(Boolean).pop() ?? root,
        root_path: root, host_id: "local", vcs_kind: "git",
      }),
    });
    if (!res.ok) { setError(`Register workspace failed (${res.status})`); return; }
    const ws = await res.json();
    setWorkspaces((w) => [...w.filter((x) => x.id !== ws.id), ws]);
    setNewRoot("");
    void selectWorkspace(ws.id);
  };

  const createWorktree = async () => {
    if (!workspaceId) return;
    const branch = `raxor/${conversationId.slice(0, 8)}`;
    const res = await rest(`/workspaces/${workspaceId}/worktrees`, {
      method: "POST",
      body: JSON.stringify({ branch, conversation_id: conversationId }),
    });
    if (!res.ok) setError(`Create worktree failed (${res.status})`);
  };

  const newConversation = () => {
    closeDialog("conversations");
    setLiveAcp(undefined);
    const id = crypto.randomUUID();
    localStorage.setItem("raxor-conversation", id);
    // Inherit the current profile/workspace deliberately, so a
    // reload in the new conversation restores the same selection.
    saveSelection(id, { profileId, workspaceId });
    setConversationId(id);
  };

  const selectConversation = (id: string) => {
    // Dialog stays open (browsing + double-click rename need it).
    if (id !== conversationId) setLiveAcp(undefined);
    localStorage.setItem("raxor-conversation", id);
    // Restore that conversation's saved profile/workspace
    // (server-bound workspace as fallback).
    const saved = loadSelection(id);
    const bound = saved.workspaceId
      ?? threads.find((t) => t.id === id)?.primary_workspace_id ?? "";
    setConversationId(id);
    setWorkspaceId(bound);
    agent?.setWorkspaceId(bound || undefined);
    if (!hasSavedSelection(id)) {
      // Never saved: inherit the current profile + bound
      // workspace and persist that. A saved selection is never
      // overwritten here, even if its profile is now invalid.
      saveSelection(id, { profileId, workspaceId: bound });
    }
    if (saved.profileId
        && profiles.some((p) => p.id === saved.profileId)
        && saved.profileId !== profileId) {
      setProfileId(saved.profileId);
      agent?.setProfileId(saved.profileId);
      const chosen = profiles.find((p) => p.id === saved.profileId);
      if (isWorkflowProfile(chosen) || isLlmProfile(chosen)) {
        setLiveAcp(undefined);
        setAcpSeed(undefined);
      }
    }
  };

  const commitRename = async () => {
    if (!renaming) return;
    const title = renaming.value.trim();
    const id = renaming.id;
    setRenaming(null);
    if (!title) return;
    titleOverrides.current[id] = title;
    setThreads((ts) => ts.map((t) => t.id === id
      ? { ...t, title, title_source: "user" } : t));
    await rest(`/conversations/${id}`, {
      method: "PATCH", body: JSON.stringify({ title }),
    }).catch(() => undefined);
  };

  const profileOptions = [
    ...profiles.map((p) => ({
      value: p.id,
      label: profileOptionLabel(p),
    })),
    ...agents
      .filter((a) => !profiles.some((p) => p.agent_id === a.id))
      .map((a) => ({ value: `agent:${a.id}`, label: `${a.name ?? a.id} · ${a.transport ?? "stdio"} (new profile)` })),
  ];

  // Each former sidebar card = one popup dialog, invoked from its
  // own header icon. Defaults cascade; geometry persists per dialog.
  const dialogDefs: { id: RaxorDialogId; title: string;
    icon: React.ReactNode; w: number; h: number }[] = [
    { id: "connection", title: "ACP service", icon: <PlugZap size={15} />, w: 360, h: 460 },
    { id: "conversations", title: "Conversations", icon: <MessagesSquare size={15} />, w: 360, h: 520 },
    { id: "workspace", title: "Workspace", icon: <FolderGit2 size={15} />, w: 380, h: 420 },
    { id: "explorer", title: "Explorer", icon: <FolderGit2 size={15} />, w: 340, h: 560 },
    { id: "sourcecontrol", title: "Source Control", icon: <GitBranch size={15} />, w: 360, h: 560 },
    { id: "editor", title: "Editor", icon: <PenLine size={15} />, w: 640, h: 600 },
    { id: "agent", title: "Agent", icon: <Bot size={15} />, w: 440, h: 640 },
    { id: "grants", title: "Capability grants", icon: <ShieldCheck size={15} />, w: 400, h: 360 },
    { id: "runs", title: "Runs", icon: <History size={15} />, w: 380, h: 360 },
    { id: "monitor", title: "Monitor", icon: <Activity size={15} />, w: 400, h: 520 },
    { id: "workflow", title: "Workflow", icon: <WorkflowIcon size={15} />, w: 780, h: 600 },
    ...(workflowsEnabled
      ? [{ id: "workflows" as RaxorDialogId, title: "Run workflow",
           icon: <FilePlay size={15} />, w: 980, h: 720 },
         { id: "handlers" as RaxorDialogId, title: "Handlers",
           icon: <Blocks size={15} />, w: 880, h: 700 },
         { id: "improve" as RaxorDialogId, title: "Improve workflows",
           icon: <WandSparkles size={15} />, w: 720, h: 680 },
         { id: "packages" as RaxorDialogId, title: "Packages",
           icon: <Package size={15} />, w: 760, h: 720 },
         { id: "services" as RaxorDialogId, title: "Services",
           icon: <Server size={15} />, w: 760, h: 720 },
         { id: "marketplace" as RaxorDialogId, title: "Marketplace",
           icon: <Store size={15} />, w: 820, h: 740 }]
      : []),
    { id: "artifacts", title: "Artifacts", icon: <Paperclip size={15} />, w: 400, h: 380 },
    { id: "activity", title: "Session activity", icon: <Activity size={15} />, w: 440, h: 420 },
    { id: "ops", title: "Effects & leases", icon: <Wrench size={15} />, w: 460, h: 520 },
    { id: "mcpapp", title: "MCP App", icon: <Blocks size={15} />, w: 720, h: 640 },
    { id: "distribution", title: "Distribution setup", icon: <Package size={15} />, w: 760, h: 720 },
    { id: "handoff", title: "Agent handoff", icon: <ArrowRightLeft size={15} />, w: 760, h: 760 },
    { id: "prompts", title: "Prompt library", icon: <BookMarked size={15} />, w: 440, h: 560 },
    { id: "approvals", title: "Approvals queue",
      icon: (<span className="rx-badge-wrap"><Inbox size={15} />
        {pendingApprovals ? (
          <span className="rx-badge" aria-label={`${pendingApprovals} pending`}>
            {pendingApprovals}</span>
        ) : null}</span>), w: 440, h: 480 },
  ];
  const geometryFor = (id: RaxorDialogId): DialogGeometry => {
    const def = dialogDefs.find((d) => d.id === id)!;
    const idx = dialogDefs.indexOf(def);
    return clampGeometry(
      dialogGeometry[dialogGeometryKey(id, containerBounds)]
        ?? dialogGeometry[id] ?? {
          x: 20 + idx * 30, y: 48 + idx * 26, w: def.w, h: def.h,
        },
      containerBounds);
  };
  const acpMerged = mergeAcpState(acpSeed?.acp ?? acpSeed ?? {}, liveAcp ?? {});
  const activityLog: any[] = Array.isArray(acpMerged?.activity)
    ? acpMerged.activity : [];
  // Saved per-conversation selection, shown pre-connect so the
  // restore target is visible before the server lists load.
  const savedSelection = loadSelection(conversationId);
  const notConnected = (
    <p className="hint">Connect to the ACP service first — use the
      plug icon in the header.</p>
  );

  const dialogContent: Record<RaxorDialogId, React.ReactNode> = {
    connection: (
      <div className="rx-dialog-content" aria-label="ACP service connection">
      <label className="field">
      <span>Server URL</span>
      <input
      value={serverUrl}
      onChange={(e) => setServerUrl(e.target.value)}
      placeholder="http://127.0.0.1:8787"
      aria-label="Server URL"
      disabled={status === "connected" || status === "connecting"}
      />
      </label>
      <div className="field">
      <span>API key <InfoTip label="bootstrap key">
        Bootstrap key: <code>RAXOR_LAKE_DIR/bootstrap-api-key.txt</code> on
        the server host.</InfoTip></span>
      <input
      type="password"
      value={token}
      onChange={(e) => setToken(e.target.value)}
      placeholder="rx_…"
      aria-label="API key"
      disabled={status === "connected" || status === "connecting"}
      />
      </div>
      {!props.apiKey ? (
      <>
      <label className="rx-check-field">
      <input type="checkbox" checked={rememberConnection}
      aria-label="Remember connection on this device"
      disabled={status === "connecting"}
      onChange={(e) => {
        setRememberConnection(e.target.checked);
        // Toggling while connected applies immediately.
        if (status === "connected") {
          persistToken(tokenRef.current, e.target.checked);
        }
      }} />
      <span>Remember connection on this device</span>
      <InfoTip label="remembering sign-in">
        {rememberConnection
          ? "The API key is kept in this browser's local storage, so "
            + "reload, a new tab and a browser restart reconnect "
            + "automatically. Any script on this origin could read "
            + "it — uncheck on a shared machine. Disconnect forgets it."
          : "The API key is kept in this tab's session storage only: "
            + "reload reconnects, a new tab or browser restart asks "
            + "for the key again."}
      </InfoTip>
      </label>
      </>
      ) : null}
      {status !== "connected"
        && (savedSelection.profileId || savedSelection.workspaceId) ? (
      <p className="hint" data-slot="saved-selection">
      Saved selection for this conversation: profile{" "}
      <code>{savedSelection.profileId ?? "(default)"}</code>
      {savedSelection.workspaceId ? (
        <> · workspace <code>{savedSelection.workspaceId}</code></>
      ) : null}
      {" "}— restored on connect.
      </p>
      ) : null}
      {status === "connected" ? (
      <>
      <div className="field">
      <span>Profile / agent <InfoTip label="profiles">
        Profiles are stored server-side in the <code>profiles</code>{" "}
        table of the raxor-server database (SQLite under{" "}
        <code>RAXOR_LAKE_DIR</code> by default; exact path in the
        Agent dialog). Edit opens the profile editor; saving creates
        a new revision.</InfoTip></span>
      <select
      value={profileId}
      onChange={(e) => void selectProfile(e.target.value)}
      aria-label="Profile"
      >
      {profileOptions.map((o) => (
      <option key={o.value} value={o.value}>{o.label}</option>
      ))}
      </select>
      </div>
      <div className="rx-profile-templates">
        <button className="btn btn-ghost"
          onClick={() => openDialog("agent")}>
          <PenLine size={14} aria-hidden /> Edit selected profile</button>
      </div>
      <div className="rx-profile-templates">
        <button className="btn btn-ghost"
          onClick={() => void selectProfile(
            profiles.find((p) => p.agent_id === "copilot")?.id ?? "agent:copilot")}>
          Add Copilot profile</button>
        <button className="btn btn-ghost"
          onClick={() => void selectProfile(
            profiles.find((p) => p.agent_id === "opencode")?.id ?? "agent:opencode")}>
          Add OpenCode profile</button>
        {workflowsEnabled ? (
          <button className="btn btn-ghost"
            onClick={() => void selectWorkflowProfile()}>
            <FilePlay size={14} aria-hidden /> Add workflow profile</button>
        ) : null}
        <button className="btn btn-ghost" aria-expanded={showLlmForm}
          onClick={() => setShowLlmForm((v) => !v)}>
          <BrainCircuit size={14} aria-hidden /> Add LLM profile</button>
      </div>
      {showLlmForm ? (
        <div className="rx-llm-create" data-slot="llm-profile-create">
          <label className="field">
            <span>LLM profile name (blank = preset · model)</span>
            <input value={llmName} aria-label="LLM profile name"
              placeholder="Ollama · llama3.1"
              onChange={(e) => setLlmName(e.target.value)} />
          </label>
          <LlmFields rest={rest} value={llmDraft} onChange={setLlmDraft} />
          {llmError ? (
            <p className="rx-error" role="alert">{llmError}</p>
          ) : null}
          <button className="btn btn-primary"
            disabled={llmCreating || !!llmDraftError(llmDraft)}
            onClick={() => void createLlmProfile()}>
            <BrainCircuit size={14} aria-hidden />
            {llmCreating ? "Creating…" : "Create and select LLM profile"}
          </button>
        </div>
      ) : null}
      <SectionTitle title="Agent prerequisites" info={<>
        OpenCode runs <code>opencode acp</code> (stdio) on the server
        host — prerequisite: OpenCode CLI on PATH there and
        <code> opencode auth login</code> done once in a terminal.
        Workspace binding sets its session cwd, same as Copilot.
        Select the profile above (or Add) then send a prompt to test
        whether Copilot is the issue.
        {workflowsEnabled ? <>
          {" "}The workflow profile (FilePlay) runs the seeded{" "}
          <code>latest-file-first-row</code> template instead of an
          agent: bind a workspace, select it, and send a prompt to
          get the latest file's first line.
        </> : null}
      </>} />
      <button className="btn btn-ghost" onClick={disconnect}>Disconnect</button>
      </>
      ) : (
      <button
      className="btn btn-primary"
      onClick={() => void connect()}
      disabled={status === "connecting" || !serverUrl.trim() || !token.trim()}
      >
      {status === "connecting" ? "Connecting…" : "Connect"}
      </button>
      )}
      {error ? <p className="rx-error" role="alert">{humanizeError(error)}</p> : null}
      </div>
    ),
    conversations: status === "connected" ? (
      <div className="rx-dialog-content" aria-label="Conversations list">
      <div className="card-head">
      <span />
      <button className="ghost-btn" title="New conversation" data-tooltip="New conversation" onClick={newConversation}>+ New</button>
      </div>
      <input className="rx-thread-search" aria-label="Search conversations"
      placeholder="Search conversations…" value={threadQuery}
      onChange={(e) => setThreadQuery(e.target.value)} />
      <nav className="threads">
      {(() => {
      const q = threadQuery.toLowerCase();
      const shown = threads.filter((t) =>
      !q || (t.title ?? t.id).toLowerCase().includes(q));
      const day = (t: ThreadInfo) => {
      const d = new Date(t.updated_at ?? t.created_at ?? 0);
      const today = new Date(); today.setHours(0, 0, 0, 0);
      const diff = Math.floor((today.getTime() - d.getTime()) / 86400000);
      return diff <= 0 ? "Today" : diff === 1 ? "Yesterday" : "Earlier";
      };
      let lastGroup = "";
      return shown.map((t) => {
      const g = day(t);
      const head = g !== lastGroup ? g : null;
      lastGroup = g;
      return (
      <React.Fragment key={t.id}>
      {head ? <div className="rx-thread-group">{head}</div> : null}
      <div className="rx-thread-row">
      {renaming?.id === t.id ? (
      <input className="rx-rename-input" aria-label="Conversation name"
      ref={(el) => { if (el && document.activeElement !== el) setTimeout(() => el.focus(), 50); }}
      value={renaming.value}
      onChange={(e) => setRenaming({ id: t.id, value: e.target.value, source: "list" })}
      onKeyDown={(e) => {
      if (e.key === "Enter") void commitRename();
      if (e.key === "Escape") setRenaming(null);
      }} />
      ) : (
      <button
      className={`thread ${t.id === conversationId ? "active" : ""}`}
      onClick={() => selectConversation(t.id)}
      onDoubleClick={() => setRenaming({ id: t.id, value: t.title ?? "", source: "list" })}
      title={t.title ?? t.id}
      >
      <span className="rx-thread-title"
      title="Double-click to rename"
      onClick={(e) => { if (e.detail > 1) e.stopPropagation(); }}
      onDoubleClick={(e) => {
      e.stopPropagation();
      setRenaming({ id: t.id, value: t.title ?? "", source: "list" });
      }}>
      {t.title ?? t.id.slice(0, 8)}
      </span>
      {(t.updated_at ?? t.created_at) ? (
      <span className="rx-thread-time">
      {new Date(t.updated_at ?? t.created_at!)
      .toLocaleString([], {
      month: "short", day: "numeric",
      hour: "2-digit", minute: "2-digit",
      })}
      </span>
      ) : null}
      </button>
      )}
      <button className="rx-thread-archive" aria-label="Archive conversation"
      title="Archive"
      onClick={() => void rest(`/conversations/${t.id}/archive`,
      { method: "POST", body: "{}" }).then(() => refreshThreads())}>
      <Archive size={14} />
      </button>
      </div>
      </React.Fragment>
      );
      });
      })()}
      {!threads.length ? <p className="hint">No conversations yet — send a message.</p> : null}
      </nav>
      <button className="ghost-btn" title="Refresh conversations" data-tooltip="Refresh conversations" onClick={() => void refreshThreads()}>Refresh list</button>
      </div>
    ) : notConnected,
    workspace: status === "connected" ? (
      <div className="rx-dialog-content" aria-label="Workspace settings">
      <label className="field">
      <span>Authorized root</span>
      <select value={workspaceId} aria-label="Workspace"
      onChange={(e) => void selectWorkspace(e.target.value)}>
      <option value="">(none — server default)</option>
      {workspaces.map((w) => (
      <option key={w.id} value={w.id}>{w.name ?? w.id} · {w.root_path}</option>
      ))}
      </select>
      </label>
      <label className="field">
      <span>Register root path</span>
      <input value={newRoot} onChange={(e) => setNewRoot(e.target.value)}
      placeholder="/Users/you/git/project" aria-label="Workspace root path" />
      </label>
      <button className="btn btn-ghost" onClick={() => void registerWorkspace()}
      disabled={!newRoot.trim()}>
      Register workspace
      </button>
      {workspaceId ? (
      <button className="btn btn-ghost" onClick={() => void createWorktree()}>
      Create worktree for this conversation
      </button>
      ) : null}
      {workspaceId && gitStatus ? (
      <p className="hint" data-slot="git-status" role="status">
      {gitStatus.is_git ? (<>
      Git: <strong>{gitStatus.branch ?? "detached"}</strong>
      {gitStatus.head ? <> @ {String(gitStatus.head).slice(0, 7)}</> : null}
      {" · "}{gitStatus.dirty
        ? `dirty (staged ${gitStatus.staged ?? 0}, unstaged ${gitStatus.unstaged ?? 0}, untracked ${gitStatus.untracked ?? 0})`
        : "clean"}
      </>) : "Not a git repository (projection uses derived state)."}
      {" "}<button type="button" className="ghost-btn"
        onClick={() => void refreshGitStatus(true)}>Refresh git status</button>
      </p>
      ) : null}
      {workspaceNotice ? <p className="hint" role="status">{workspaceNotice}</p> : null}
      {workspaceFiles.length ? (
      <p className="hint">{workspaceFiles.length} files available via @-mention.</p>
      ) : null}
      <SandboxPanel rest={rest} />
      </div>
    ) : notConnected,
    agent: status === "connected" ? (
      <div className="rx-dialog-content">
      <ProfilePolicyPanel rest={rest} profileId={profileId} agents={agents}
        profiles={profiles}
        onSelectProfile={(id) => void selectProfile(id)}
        onAgentAdded={(agent) => setAgents((as) =>
          as.some((a) => a.id === agent.id) ? as : [...as, agent])}
        onProfileSaved={(saved) => setProfiles((ps) =>
          ps.some((p) => p.id === saved.id)
            ? ps.map((p) => p.id === saved.id ? { ...p, ...saved } : p)
            : [...ps, saved])} />
      </div>
    ) : notConnected,
    grants: status === "connected"
      ? <GrantsPanel rest={rest} bare /> : notConnected,
    runs: status === "connected"
      ? <RunsPanel rest={rest} conversationId={conversationId} bare
          profiles={profiles}
          renderInspector={(run) => (
            <RunInspector rest={rest} run={run}
              conversationId={conversationId} />
          )} />
      : notConnected,
    monitor: status === "connected"
      ? <div className="rx-dialog-content" data-slot="monitor-card">
          <p className="hint">
            Ongoing and recent tasks in this conversation, with the
            profile assigned to each. Auto mode routes per task:
            planning to the strongest planner, coding to the local
            coder, repeated failures escalate.
          </p>
          <RunsPanel rest={rest} conversationId={conversationId} bare
            profiles={profiles}
            renderInspector={(run) => (
              <RunInspector rest={rest} run={run}
                conversationId={conversationId} />
            )} />
        </div>
      : notConnected,
    workflow: status === "connected"
      ? <WorkflowPanel rest={rest} conversationId={conversationId} bare
          view={workflowView} onViewChange={patchWorkflowView}
          onMetaChange={setWorkflowMeta}
          onPromptOptionsChange={setWorkflowPrompts} />
      : notConnected,
    workflows: status === "connected" && workflowsEnabled
      ? <WorkflowLaunchPanel
          key={`${workflowTab}:${quickConvert ? quickConvertNonce : 0}`}
          rest={rest}
          conversationId={conversationId}
          workspaceId={workspaceId || undefined}
          initialTab={workflowTab}
          quickConvert={quickConvert}
          onRunLaunched={onWorkflowRunLaunched}
          onDryRunLaunched={onWorkflowDryRunLaunched}
          onAutonomousLaunched={onAutonomousLaunched}
          onTemplatesChanged={bumpTemplatesVersion} />
      : notConnected,
    handlers: status === "connected" && workflowsEnabled
      ? <HandlerRegistryPanel rest={rest} />
      : notConnected,
    improve: status === "connected" && workflowsEnabled
      ? <R3Panel rest={rest} />
      : notConnected,
    packages: status === "connected" && workflowsEnabled
      ? <PackagesPanel rest={rest} />
      : notConnected,
    services: status === "connected" && workflowsEnabled
      ? <ServicesPanel rest={rest} />
      : notConnected,
    marketplace: status === "connected" && workflowsEnabled
      ? <MarketplacePanel rest={rest} />
      : notConnected,
    explorer: status === "connected"
      ? <ExplorerCard rest={rest} workspaceId={workspaceId}
          onOpenFile={(path) => {
            setEditorPath(path); openDialog("editor");
          }} />
      : notConnected,
    editor: status === "connected"
      ? <EditorCard rest={rest} workspaceId={workspaceId}
          path={editorPath} />
      : notConnected,
    sourcecontrol: status === "connected"
      ? <SourceControlCard rest={rest} workspaceId={workspaceId} />
      : notConnected,
    artifacts: status === "connected"
      ? <ArtifactsPanel rest={rest} conversationId={conversationId} bare />
      : notConnected,
    approvals: status === "connected" && agent ? (
      <ApprovalsQueue agent={agent} rest={rest}
        conversationId={conversationId} threads={threads}
        onDecideCurrent={deciderRef.current}
        onClose={() => closeDialog("approvals")}
        onOpenConversation={(id) => {
          selectConversation(id);
          closeDialog("approvals");
        }} />
    ) : notConnected,
    ops: status === "connected"
      ? (<div className="rx-dialog-content">
          <AssignmentTablePanel rest={rest} />
          <TaskMetricsPanel rest={rest} conversationId={conversationId} />
          <EffectsLeasesPanel rest={rest} />
        </div>) : notConnected,
    mcpapp: status === "connected"
      ? <McpAppPanel rest={rest} /> : notConnected,
    distribution: status === "connected"
      ? <DistributionPanel rest={rest} /> : notConnected,
    handoff: status === "connected"
      ? <HandoffPanel rest={rest} /> : notConnected,
    prompts: status === "connected" ? (
      <SavedPromptsPanel rest={rest}
        onInsert={(p) => { insertSavedPrompt(p); closeDialog("prompts"); }}
        onChanged={() => void refreshSavedPrompts()} />
    ) : notConnected,
    activity: status === "connected" ? (
      <div className="rx-dialog-content" aria-label="Session activity">
      <UsageTotalsPanel rest={rest} conversationId={conversationId} />
      {activityLog.length
        ? <SessionActivityView log={activityLog} />
        : <p className="hint">No session updates yet — title, commands,
            usage, mode and notices will be recorded here.</p>}
      <details className="rx-acp-diagnostics" data-slot="acp-shape-diagnostics">
        <summary>ACP shape diagnostics (mode/config received)</summary>
        <pre>{acpShapeSummary(acpMerged)}</pre>
        <p className="hint">Sanitized: keys/ids/categories only.
          Screenshot this if a Mode/Model/Effort pill says “N/A”.</p>
      </details>
      </div>
    ) : notConnected,
  };


  // Dock panels: wide containers dock, narrow fall back to popup.
  const dockAvailable = isDockingAvailable(containerBounds);
  const desiredPlacement = (id: RaxorDialogId): DialogPlacement =>
    dockLayout.placements[id] ?? DEFAULT_PLACEMENTS[id] ?? "right";
  const panelVisible = (side: DockSide): boolean =>
    side === "bottom" ? bottomOpen
    : side === "left" ? layoutMode === "all"
    : layoutMode !== "chat";
  const onCardDrop = useCallback(
    (dragged: RaxorDialogId, target: RaxorDialogId) => {
      updateDockLayout((prev) => {
        const targetSide = (["left", "right", "bottom"] as DockSide[])
          .find((side) => (prev.order[side] ?? []).includes(target))
          ?? DEFAULT_PLACEMENTS[target];
        if (!targetSide || targetSide === "popup" || targetSide === "max") return prev;
        const order: DockLayout["order"] = {};
        for (const side of ["left", "right", "bottom"] as DockSide[]) {
          order[side] = (prev.order[side] ?? []).filter((d) => d !== dragged);
        }
        const list = [...(order[targetSide] ?? [])];
        const at = list.indexOf(target);
        list.splice(at < 0 ? list.length : at, 0, dragged);
        order[targetSide] = list;
        return { ...prev, order,
          placements: { ...prev.placements, [dragged]: targetSide } };
      });
    }, [updateDockLayout]);
  const dockedIds = (side: DockSide): RaxorDialogId[] => {
    if (!dockAvailable) return [];
    const ordered = (dockLayout.order[side] ?? []).filter(
      (id) => openDialogs.includes(id) && desiredPlacement(id) === side
        && dialogDefs.some((d) => d.id === id));
    const rest = openDialogs.filter((id) =>
      desiredPlacement(id) === side && !ordered.includes(id)
      && dialogDefs.some((d) => d.id === id));
    return [...ordered, ...rest];
  };
  const popupIds = openDialogs.filter((id) =>
    effectivePlacement(desiredPlacement(id), containerBounds) === "popup"
    && dialogDefs.some((d) => d.id === id));
  const maximisedIds = openDialogs.filter((id) =>
    desiredPlacement(id) === "max"
    && dialogDefs.some((d) => d.id === id));
  const activeMaxId = maximisedIds.includes(dockLayout.maxActive as RaxorDialogId)
    ? dockLayout.maxActive : maximisedIds[maximisedIds.length - 1];
  const renderDialog = (id: RaxorDialogId, i: number) => {
    const def = dialogDefs.find((d) => d.id === id)!;
    const desired = desiredPlacement(id);
    return (
      <PopupDialog key={id} id={id} title={def.title} icon={def.icon}
        geometry={geometryFor(id)} bounds={containerBounds}
        zIndex={60 + i}
        onGeometry={setGeometry} onClose={closeDialog}
        onFocus={focusDialog}
        placement={effectivePlacement(desired, containerBounds)}
        dockPlacement={desired}
        dockAvailable={dockAvailable}
        sectionWeight={dockLayout.sectionWeights[id] ?? 1}
        onPlacementChange={changePlacement}
        onCardDrop={onCardDrop}
        maxActive={id === activeMaxId}
        titleTooltip={id === "workflow" ? workflowMeta : undefined}
        windowControls={windowControls}
        titleBarControls={id === "workflow" && status === "connected"
          ? <WorkflowTitleControls view={workflowView}
              onChange={patchWorkflowView} prompts={workflowPrompts} />
          : undefined}>
        {dialogContent[id]}
      </PopupDialog>
    );
  };
  const panelDivider = (side: DockSide) => {
    if (!panelVisible(side) || !dockedIds(side).length) return null;
    const sign = side === "left" ? 1 : -1;
    return (
      <DockDivider
        orientation={side === "bottom" ? "horizontal" : "vertical"}
        label={`Resize ${side} dock panel`}
        onResizeStart={() => {
          panelDragStart.current =
            dockLayoutRef.current.panelSizes[side];
        }}
        onResize={(delta) => {
          const other = side === "bottom" ? 0
            : dockedIds(side === "left" ? "right" : "left").length
              ? dockLayoutRef.current.panelSizes[
                  side === "left" ? "right" : "left"]
              : 0;
          const size = clampPanelSize(side,
            panelDragStart.current + sign * delta,
            boundsRef.current, other);
          updateDockLayout((prev) => ({
            ...prev,
            panelSizes: { ...prev.panelSizes, [side]: size },
          }));
        }} />
    );
  };
  const renderDockPanel = (side: DockSide) => {
    if (!panelVisible(side)) return null;
    const ids = dockedIds(side);
    if (!ids.length) {
      // Visible-but-empty panel must still render, or the
      // layout/bottom toggles read as broken (LI 2026-12-30).
      const emptySize = clampPanelSize(side,
        dockLayout.panelSizes[side], containerBounds, 0);
      return (
        <aside className={`rx-dock-panel rx-dock-panel-${side} rx-dock-panel-empty`}
          data-slot={`dock-panel-${side}`}
          aria-label={`${side} dock panel (empty)`}
          style={side === "bottom"
            ? { height: Math.min(emptySize, 140) }
            : { width: emptySize }}>
          <p className="hint rx-dock-empty-hint">
            {side[0].toUpperCase() + side.slice(1)} panel — no cards
            docked here yet. Open one from the “…” cards menu, or
            drag a card here.
          </p>
        </aside>
      );
    }
    const size = clampPanelSize(side, dockLayout.panelSizes[side],
      containerBounds,
      side === "bottom" ? 0
        : dockedIds(side === "left" ? "right" : "left").length
          ? dockLayout.panelSizes[side === "left" ? "right" : "left"]
          : 0);
    return (
      <aside className={`rx-dock-panel rx-dock-panel-${side}`}
        data-slot={`dock-panel-${side}`}
        aria-label={`${side} dock panel`}
        ref={(el) => { dockPanelRefs.current[side] = el; }}
        style={side === "bottom" ? { height: size } : { width: size }}>
        {ids.flatMap((id, i) => [
          ...(i > 0 ? [(
            <DockDivider key={`divider-${id}`}
              orientation={side === "bottom" ? "vertical" : "horizontal"}
              label={`Resize ${dialogDefs.find((d) => d.id === ids[i - 1])?.title ?? ids[i - 1]} and ${dialogDefs.find((d) => d.id === id)?.title ?? id} sections`}
              onResizeStart={() => {
                const el = dockPanelRefs.current[side];
                sectionDragStart.current = {
                  weights: dockLayoutRef.current.sectionWeights,
                  panelPx: el
                    ? (side === "bottom" ? el.clientWidth : el.clientHeight)
                    : 0,
                };
              }}
              onResize={(delta) => {
                const { weights, panelPx } = sectionDragStart.current;
                const next = resizeSectionWeights(
                  weights, ids, i - 1, delta, panelPx);
                updateDockLayout((prev) => ({
                  ...prev, sectionWeights: next,
                }));
              }} />
          )] : []),
          renderDialog(id, i),
        ])}
      </aside>
    );
  };

  // Chrome-style tab tear-off (LI 2027-01-01): drag the maximised
  // header tab away from the tab bar (>48px) and drop -> popup at
  // the drop point. Accessible alternative: tab dropdown actions.
  const startMaxTabDrag = (id: RaxorDialogId) =>
    (e: React.PointerEvent) => {
      if ((e.target as HTMLElement).closest("button")) return;
      const startX = e.clientX, startY = e.clientY;
      let torn = false;
      const move = (ev: PointerEvent) => {
        if (Math.hypot(ev.clientX - startX, ev.clientY - startY) > 48) {
          torn = true;
        }
      };
      const up = (ev: PointerEvent) => {
        removeEventListener("pointermove", move);
        removeEventListener("pointerup", up);
        if (!torn) return;
        const root = rootRef.current?.getBoundingClientRect();
        const g = geometryFor(id);
        setGeometry(id, clampGeometry({
          ...g,
          x: ev.clientX - (root?.left ?? 0) - 120,
          y: Math.max(44, ev.clientY - (root?.top ?? 0) - 16),
        }, boundsRef.current));
        changePlacement(id, "popup");
      };
      addEventListener("pointermove", move);
      addEventListener("pointerup", up);
    };

  return (
    <div ref={rootRef}
      className={`app rx-root${concise ? " rx-concise" : ""}${props.className ? ` ${props.className}` : ""}`} data-theme={theme}>
      <TooltipHost />
      <CommandPalette actions={[
        { id: "new", label: "New conversation", run: newConversation },
        { id: "dark", label: "Dark theme", run: () => setTheme("dark") },
        { id: "light", label: "Light theme", run: () => setTheme("light") },
        { id: "refresh", label: "Refresh conversations", run: () => void refreshThreads() },
        { id: "dlg-connection", label: "Open ACP service dialog", run: () => openDialog("connection") },
        { id: "dlg-conversations", label: "Open conversations dialog", run: () => openDialog("conversations") },
        { id: "dlg-workspace", label: "Open workspace dialog", run: () => openDialog("workspace") },
        { id: "dlg-workflow", label: "Open workflow dialog",
          icon: <WorkflowIcon size={15} />, run: () => openDialog("workflow") },
        ...(workflowsEnabled && status === "connected" ? [
          { id: "quick-convert-workflow", label: "Convert to workflow",
            hint: "One click from your latest prompt: review, publish, run",
            icon: <WandSparkles size={15} />,
            run: openQuickConvert },
          { id: "run-workflow", label: "Run workflow…",
            icon: <FilePlay size={15} />,
            run: () => openWorkflowsTab("run") },
          { id: "create-workflow", label: "Create workflow…",
            icon: <FilePlus size={15} />,
            run: () => openWorkflowsTab("create") },
          { id: "convert-workflow",
            label: "Create workflow from this conversation…",
            icon: <ArrowRightLeft size={15} />,
            run: () => openWorkflowsTab("convert") },
          { id: "handler-registry", label: "Handler registry…",
            hint: "Git handler repositories, specs and drafts",
            icon: <Blocks size={15} />,
            run: () => openDialog("handlers") },
          { id: "improve-workflows", label: "Improve workflows…",
            hint: "Mined patterns, outcome signals, script adaptation (RSI R3)",
            icon: <WandSparkles size={15} />,
            run: () => openDialog("improve") },
          { id: "packages", label: "Packages…",
            hint: "Signed workflow packages, install grant review (RSI R5)",
            icon: <Package size={15} />,
            run: () => openDialog("packages") },
          { id: "services", label: "Services…",
            hint: "Long-running service workflows: lifecycle, health, logs, ports, preview (RSI R6)",
            icon: <Server size={15} />,
            run: () => openDialog("services") },
          { id: "marketplace", label: "Marketplace…",
            hint: "Federated package discovery over git/file/http indexes, install via grant review (RSI R7)",
            icon: <Store size={15} />,
            run: () => openDialog("marketplace") },
        ] : []),
        { id: "dlg-prompts", label: "Open prompt library", run: () => openDialog("prompts") },
        // B7: insert a saved prompt into the composer via ⌘K
        // (search matches title + body snippet).
        ...savedPrompts.map((p) => ({
          id: `prompt-${p.id}`, label: `Insert prompt: ${p.title}`,
          hint: p.body.slice(0, 60),
          run: () => insertSavedPrompt(p),
        })),
        ...(status === "connected" ? [{ id: "disconnect", label: "Disconnect", run: disconnect }] : []),
        ...threads.slice(0, 10).map((t) => ({
          id: `conv-${t.id}`, label: `Open: ${t.title ?? t.id.slice(0, 8)}`,
          run: () => selectConversation(t.id),
        })),
      ]} />
      <header className="topbar" ref={headerRef as any}>
        {(() => {
          const convTitle = threads.find((t) => t.id === conversationId)?.title ?? "";
          const dialogAction = (id: RaxorDialogId) => {
            const def = dialogDefs.find((d) => d.id === id);
            return def ? {
              id: `dlg-${id}`, label: def.title, icon: def.icon,
              run: () => toggleDialog(id),
              expanded: openDialogs.includes(id) as boolean | undefined,
            } : null;
          };
          // Ribbon groups (Excel-style blocks). Session actions
          // (connection/profile) and New stay in the slim header;
          // everything else lives in a classified group so the
          // header never grows with new features.
          const groups: { label: string; actions: NonNullable<
            ReturnType<typeof dialogAction>>[] }[] = [
            { label: "Chat", actions: [
              dialogAction("conversations"), dialogAction("workspace"),
            ].filter(Boolean) as any },
            { label: "Workspace", actions: [
              dialogAction("explorer"), dialogAction("sourcecontrol"),
              dialogAction("editor"),
            ].filter(Boolean) as any },
            { label: "Workflow", actions: [
              dialogAction("workflow"), dialogAction("workflows"),
              ...(workflowsEnabled && status === "connected" ? [{
                id: "quick-convert", label: "Convert to workflow",
                icon: <WandSparkles size={15} />, run: openQuickConvert,
                expanded: undefined as boolean | undefined,
              }] : []),
              dialogAction("handlers"),
            ].filter(Boolean) as any },
            { label: "Agents", actions: [
              dialogAction("monitor"), dialogAction("grants"),
              dialogAction("approvals"), dialogAction("activity"),
              dialogAction("handoff"),
            ].filter(Boolean) as any },
            { label: "Ops", actions: [
              dialogAction("runs"), dialogAction("ops"),
            ].filter(Boolean) as any },
            { label: "Library", actions: [
              dialogAction("improve"), dialogAction("packages"),
              dialogAction("marketplace"), dialogAction("services"),
              dialogAction("prompts"), dialogAction("artifacts"),
              dialogAction("mcpapp"), dialogAction("distribution"),
            ].filter(Boolean) as any },
            { label: "View", actions: [{
              id: "theme", label: "Toggle theme",
              icon: theme === "dark" ? <Sun size={15} /> : <Moon size={15} />,
              run: () => setTheme(theme === "dark" ? "light" : "dark"),
              expanded: undefined as boolean | undefined,
            }, {
              id: "concise",
              label: concise ? "Detailed mode" : "Concise mode",
              icon: concise ? <ListTree size={15} /> : <AlignLeft size={15} />,
              run: toggleConcise,
              expanded: concise,
            }] },
          ];
          const sessionActions = [
            dialogAction("connection"), dialogAction("agent"),
          ].filter(Boolean) as NonNullable<ReturnType<typeof dialogAction>>[];
          const headerBtn = (a: NonNullable<ReturnType<typeof dialogAction>>) => (
            <button key={a.id} className="rx-icon-btn rx-header-btn"
              aria-label={a.label} title={a.label} data-tooltip={a.label}
              aria-expanded={a.expanded} aria-pressed={a.expanded}
              onClick={() => { a.run(); setCardsMenuOpen(false); }}>{a.icon}</button>
          );
          return (<>
            <button className="rx-icon-btn rx-header-btn"
              aria-label={`Layout: ${layoutMode === "chat"
                ? "chat only" : layoutMode === "right"
                ? "chat + right panel" : "left + chat + right"} — click to cycle`}
              title={`Layout: ${layoutMode === "chat"
                ? "chat only" : layoutMode === "right"
                ? "chat + right panel" : "left + chat + right"} (click to cycle)`}
              data-tooltip="Layout"
              data-slot="layout-toggle" onClick={cycleLayout}>
              {layoutMode === "chat" ? <Square size={15} />
                : layoutMode === "right" ? <Columns2 size={15} />
                : <Columns3 size={15} />}
            </button>
            <button className="rx-icon-btn rx-header-btn"
              aria-label={bottomOpen ? "Hide bottom panel" : "Show bottom panel"}
              title={bottomOpen ? "Hide bottom panel" : "Show bottom panel"}
              data-tooltip="Bottom panel"
              aria-pressed={bottomOpen}
              data-slot="bottom-panel-toggle" onClick={toggleBottom}>
              <PanelBottom size={15} />
            </button>
            <button className="rx-icon-btn rx-header-btn"
              aria-label="New conversation" title="New conversation"
              data-tooltip="New conversation" onClick={newConversation}>
              <Plus size={15} />
            </button>
            <div className="brand">RAXOR</div>
            {renaming?.id === conversationId && renaming.source === "header" ? (
              <input className="rx-rename-input rx-conv-name-input" aria-label="Conversation name" autoFocus
                value={renaming.value}
                onChange={(e) => setRenaming({ id: conversationId, value: e.target.value, source: "header" })}
                onBlur={() => void commitRename()}
                onKeyDown={(e) => {
                  if (e.key === "Enter") void commitRename();
                  if (e.key === "Escape") setRenaming(null);
                }} />
            ) : (
              <span className="rx-conv-name" title={convTitle || "Double-click to rename"}
                data-tooltip={convTitle || "Double-click to rename"}
                onDoubleClick={() => setRenaming({ id: conversationId, value: convTitle, source: "header" })}>
                {convTitle}
              </span>
            )}
            <div className="topbar-right">
              {activeMaxId ? (() => {
                const activeDef = dialogDefs.find(
                  (d) => d.id === activeMaxId)!;
                return (
                <span className="rx-max-tab-wrap">
                  <span className="rx-max-tab" data-slot="max-card-tab"
                    role="tab" aria-selected="true"
                    title={`${activeDef.title} (maximised) — drag tab out to pop up`}
                    onPointerDown={startMaxTabDrag(activeMaxId)}>
                    {activeDef.icon}
                    <span className="rx-max-tab-title">
                      {activeDef.title}</span>
                    <button type="button" className="rx-max-tab-btn"
                      aria-label="Maximised cards"
                      title="Maximised cards"
                      aria-haspopup="menu" aria-expanded={maxMenuOpen}
                      data-slot="max-cards-dropdown"
                      onClick={() => setMaxMenuOpen((o) => !o)}>
                      <ChevronDown size={14} aria-hidden />
                    </button>
                    <button type="button" className="rx-max-tab-btn"
                      aria-label={`Restore ${activeDef.title}`}
                      title={`Restore ${activeDef.title}`}
                      data-slot="max-card-restore"
                      onClick={() => restoreMaximised(activeMaxId)}>
                      <Minimize2 size={13} aria-hidden />
                    </button>
                    <button type="button" className="rx-max-tab-btn"
                      aria-label={`Close ${activeDef.title}`}
                      title={`Close ${activeDef.title}`}
                      onClick={() => closeDialog(activeMaxId)}>
                      <X size={13} aria-hidden />
                    </button>
                  </span>
                  {activeMaxId === "workflow" && status === "connected" ? (
                    <span className="rx-max-tab-controls">
                      <WorkflowTitleControls view={workflowView}
                        onChange={patchWorkflowView}
                        prompts={workflowPrompts} />
                    </span>
                  ) : null}
                  {maxMenuOpen ? (
                    <span className="rx-max-menu" role="menu"
                      aria-label="Maximised cards">
                      {maximisedIds.map((mid) => {
                        const def = dialogDefs.find((d) => d.id === mid)!;
                        return (
                          <button key={mid} type="button"
                            role="menuitemradio"
                            aria-checked={mid === activeMaxId}
                            className="rx-max-menu-item"
                            onClick={() => {
                              setMaxMenuOpen(false);
                              focusDialog(mid);
                            }}>
                            {def.icon}<span>{def.title}</span>
                            {mid === activeMaxId
                              ? <Check size={13} aria-hidden /> : null}
                          </button>
                        );
                      })}
                      <span className="rx-max-menu-sep" aria-hidden />
                      <button type="button" role="menuitem"
                        className="rx-max-menu-item"
                        aria-label={`Pop up ${activeDef.title}`}
                        onClick={() => {
                          setMaxMenuOpen(false);
                          changePlacement(activeMaxId, "popup");
                        }}>
                        <PictureInPicture2 size={15} aria-hidden />
                        <span>Popup</span>
                      </button>
                      {([["left", PanelLeft], ["right", PanelRight],
                        ["bottom", PanelBottom]] as const).map(
                        ([side, Icon]) => (
                        <button key={side} type="button" role="menuitem"
                          className="rx-max-menu-item"
                          aria-label={`Dock ${activeDef.title} ${side}`}
                          disabled={!dockAvailable}
                          onClick={() => {
                            setMaxMenuOpen(false);
                            changePlacement(activeMaxId, side);
                          }}>
                          <Icon size={15} aria-hidden />
                          <span>Dock {side}</span>
                        </button>
                      ))}
                    </span>
                  ) : null}
                </span>
                );
              })() : null}
              <span className={`dot dot-${status}`} aria-hidden />
              <span className="status-text" role="status">
                {status === "connected" ? `Connected · ${profileId}` : status}
              </span>
              <span className="rx-header-actions">
                {sessionActions.map(headerBtn)}
              </span>
              <span className="rx-cards-menu-wrap">
                <button className="rx-icon-btn rx-header-btn"
                  aria-label="Cards" title="Cards — show/hide panels"
                  data-tooltip="Cards" aria-haspopup="menu"
                  aria-expanded={cardsMenuOpen}
                  data-slot="cards-menu-toggle"
                  onClick={() => setCardsMenuOpen((o) => !o)}>
                  <Ellipsis size={16} />
                </button>
                {cardsMenuOpen ? (
                  <span className="rx-cards-menu" role="menu"
                    aria-label="Cards">
                    {groups.filter((g) => g.actions.length)
                      .map((group) => (
                        <span key={group.label}
                          className="rx-cards-menu-section">
                          <span className="rx-cards-menu-heading">
                            {group.label}</span>
                          {group.actions.map((a) => (
                            <button key={a.id} type="button"
                              role="menuitemcheckbox"
                              aria-checked={a.expanded === true}
                              className="rx-cards-menu-item"
                              onClick={() => { a.run(); setCardsMenuOpen(false); }}>
                              {a.icon}<span>{a.label}</span>
                              {a.expanded ? <span aria-hidden>✓</span> : null}
                            </button>
                          ))}
                        </span>
                      ))}
                    <span className="rx-cards-menu-section">
                      <span className="rx-cards-menu-heading">Session</span>
                      {sessionActions.map((a) => (
                        <button key={a.id} type="button"
                          role="menuitemcheckbox"
                          aria-checked={a.expanded === true}
                          className="rx-cards-menu-item"
                          onClick={() => { a.run(); setCardsMenuOpen(false); }}>
                          {a.icon}<span>{a.label}</span>
                          {a.expanded ? <span aria-hidden>✓</span> : null}
                        </button>
                      ))}
                    </span>
                  </span>
                ) : null}
              </span>
            </div>
          </>);
        })()}
      </header>

      {popupIds.map((id, i) => renderDialog(id, i))}
      {maximisedIds.length ? (
        <div className="rx-max-workspace" data-slot="max-workspace">
          {maximisedIds.map((id, i) => renderDialog(id, i))}
        </div>
      ) : null}
      <div className="rx-workspace"
        style={maximisedIds.length ? { display: "none" } : undefined}>
        {renderDockPanel("left")}
        {panelDivider("left")}
        <div className="rx-workspace-main">
        <main className="centre">
          {agent ? (
            <Chat key={`${session}:${conversationId}:${historyNonce}`} agent={agent} ctx={{
              conversationId,
              conversationTitle: threads.find((t) => t.id === conversationId)?.title,
              profileId, profiles, agents, workspaceFiles,
              acpSeed, onAcpSeed: (state: any) => setAcpSeed((prev: any) => mergeSessionState(prev, state)),
              onSessionInfo: (title) => {
                // A3: user rename wins over agent session_info title,
                // in-memory override and durable title_source alike.
                if (titleOverrides.current[conversationId]) return;
                if (threads.find((t) => t.id === conversationId)
                  ?.title_source === "user") return;
                setThreads((ts) => {
                const found = ts.some((t) => t.id === conversationId);
                const next = found
                  ? ts.map((t) => t.id === conversationId
                      ? { ...t, title, updated_at: new Date().toISOString() } : t)
                  : [{ id: conversationId, title,
                       updated_at: new Date().toISOString() }, ...ts];
                return next;
                });
              },
              onNewConversation: newConversation,
              onSelectProfile: (id) => void selectProfile(id), onTheme: setTheme,
              templatesVersion,
              liveAcp,
              onLiveAcp: (next: any) =>
                setLiveAcp((prev: any) => mergeAcpState(prev ?? {}, next ?? {})),
              onRegisterDecider: registerDecider,
              onRegisterComposer: registerComposer,
              frontendTools: props.frontendTools,
              workflowComposer: selectedIsWorkflow && selectedProfile ? {
                profileName: selectedProfile.name ?? selectedProfile.id,
                templateId: selectedProfile.workflow_template_id ?? "",
                revisionPolicy:
                  selectedProfile.workflow_revision_policy ?? "latest",
                specs: workflowSpecs,
                values: workflowParamValues,
                error: workflowParamError,
                onChange: (name: string, value: string) =>
                  setWorkflowParamValues((prev) => ({
                    ...prev, [name]: value,
                  })),
              } : null,
            }} />
          ) : (
            <div className="welcome">
              <h2>Connect to your ACP service</h2>
              <p>
                Start <code>raxor-server</code>, paste its bootstrap API key in the
                ACP service dialog, and connect. Then pick a profile — the fake agent for a smoke
                test, or GitHub Copilot CLI on your Mac.
              </p>
            </div>
          )}
        </main>
        {panelDivider("bottom")}
        {renderDockPanel("bottom")}
        </div>
        {panelDivider("right")}
        {renderDockPanel("right")}
      </div>
    </div>
  );
}

export default RaxorChat;
