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
  Archive, ArrowDown, ArrowUp, Brain, Check, ChevronDown, ChevronLeft,
  ChevronRight, Copy, Download, Ellipsis, FileSearch, FolderInput, Globe,
  Menu, Mic, Moon, Paperclip, PenLine, Plus, RefreshCw, Search, Square,
  Sun, Terminal, ThumbsUp, Trash2, Volume2, Wrench, X,
} from "lucide-react";
import { RaxorHttpAgent } from "@raxor.ai/react";
import "@raxor.ai/react/styles.css";
import {
  AcpSeedContext, AgentStatusPill, ApprovalNote, ArtifactsPanel, CommandPalette,
  ContextRing, DataPartView, DiffView, DraftRestore, FeedbackDialogButton,
  GrantsPanel, ModeConfigSelects, NoticeToasts, PlanList, QuoteToolbar,
  SessionActivity, mergeAcpState, mergeSessionState,
  RunsPanel, SessionStatusStrip, SubagentList, TerminalView, looksLikeDiff,
} from "./elements";
import {
  ApprovalCard, ArtifactCard, ElicitationCards, RecommendationCards,
} from "./agents";
import { WorkflowPanel } from "./workflow";

/**
 * Minimal RAXOR app: an embedded chat (assistant-ui primitives over the
 * AG-UI runtime) plus an explicit ACP-service connection panel.
 * The published @raxor.ai/react package stays headless; assistant-ui
 * dependencies live only in this app (see docs/ASSISTANT-UI-AUDIT.md).
 */

const DEFAULT_SERVER =
  (import.meta as any).env?.VITE_RAXOR_SERVER ?? "http://127.0.0.1:8787";

type Theme = "dark" | "light";
type ConnStatus = "disconnected" | "connecting" | "connected" | "error";

interface Profile { id: string; name?: string; agent_id?: string; model_id?: string; description?: string; revision?: number }
interface AgentInfo { id: string; name?: string; transport?: string }
interface ThreadInfo { id: string; title?: string; archived_at?: string | null; created_at?: string; updated_at?: string; primary_workspace_id?: string | null }
interface WorkspaceInfo { id: string; name?: string; root_path?: string; vcs_kind?: string }

const items = (d: any): any[] => (Array.isArray(d) ? d : (d?.items ?? []));

function initialTheme(): Theme {
  const q = new URLSearchParams(location.search).get("theme");
  if (q === "dark" || q === "light") return q;
  return matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";
}

// ---------- chat pieces (assistant-ui primitives, hand-styled) ----------

const KIND_ICONS: Record<string, any> = {
  execute: Terminal, read: FileSearch, edit: PenLine, search: Search,
  fetch: Globe, delete: Trash2, move: FolderInput, think: Brain,
};

function toolMeta(props: any) {
  let args = props.args;
  if (!args && props.argsText) {
    try { args = JSON.parse(props.argsText); } catch { args = undefined; }
  }
  const title = args?.title ?? props.toolName ?? "Tool call";
  const kind = args?.kind ?? "other";
  const input = args?.input ?? args;
  const chip = [input?.command, input?.path, input?.query, input?.url,
    input?.file, args?.locations?.[0]?.path]
    .find((v) => typeof v === "string" && v) as string | undefined;
  const failed = props.isError === true || args?.status === "failed"
    || (props.status?.type === "incomplete" && props.status?.reason === "error");
  const running = !failed && props.result === undefined
    && props.status?.type !== "complete";
  return { args, title, kind, chip, failed, running };
}

/** One timeline step: status dot on the rail, kind icon, verb/title,
 *  primary-argument chip, check/cross when settled; one-line disclosure
 *  expanding to request + result (elements 19/21). */
function ToolCallView(props: any) {
  const { args, title, kind, chip, failed, running } = toolMeta(props);
  const Icon = KIND_ICONS[kind] ?? Wrench;
  const status = failed ? "failed" : running ? "running" : "complete";
  const request = args?.input !== undefined
    ? JSON.stringify(args.input, null, 2) : props.argsText;
  return (
    <details className="rx-tool-step" data-status={status}>
      <summary className="rx-tool-summary">
        <span className={`rx-tool-dot rx-tool-dot-${status}`} aria-hidden />
        <Icon className="rx-tool-kind" size={14} aria-hidden />
        <span className={`rx-tool-title${running ? " rx-shimmer" : ""}`}>{title}</span>
        {chip ? <code className="rx-tool-chip">{chip}</code> : null}
        <span className="rx-tool-state" aria-label={status}>
          {failed ? <X size={14} /> : running ? null : <Check size={14} />}
        </span>
        <ChevronDown className="rx-tool-chevron" size={14} aria-hidden />
      </summary>
      <div className="rx-tool-detail">
        {request ? (looksLikeDiff(request)
          ? <DiffView text={request} />
          : <pre className="rx-code">{request}</pre>) : null}
        {props.result !== undefined ? (() => {
          const text = typeof props.result === "string" ? props.result
            : JSON.stringify(props.result, null, 2);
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
                    <pre className="rx-code">{text}</pre></details>
                ) : null}
              </div>
            );
          }
          if (looksLikeDiff(text)) return <DiffView text={text} />;
          if (kind === "execute") return <TerminalView text={text} status={status} />;
          return <pre className="rx-code">{text}</pre>;
        })() : null}
      </div>
    </details>
  );
}

function ReasoningView(props: any) {
  return <div className="rx-reasoning-text">{props.text}</div>;
}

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

const MessageCtx = React.createContext<{ agent: RaxorHttpAgent; conversationId: string } | null>(null);
function MessageView() {
  const { agent, conversationId } = React.useContext(MessageCtx)!;
  const isRunning = useAuiState((st: any) => !!st.thread?.isRunning);
  return (
    <MessagePrimitive.Root className="rx-msg">
      <MessagePrimitive.If user>
        <div className="rx-bubble rx-bubble-user">
          <MessagePrimitive.Parts components={{ Text: () => <MarkdownTextPrimitive /> }} />
        </div>
      </MessagePrimitive.If>
      <MessagePrimitive.If assistant>
        <div className="rx-bubble rx-bubble-assistant">
          <MessagePrimitive.GroupedParts
            groupBy={groupPartByType({
              reasoning: ["group-reasoning"],
              "tool-call": ["group-tool"],
            })}
          >
            {({ part, children }: any) => {
              switch (part.type) {
                case "group-reasoning":
                  // Thought chunk -> Reasoning: shimmer + open while
                  // streaming, collapses when the run finishes.
                  return (
                    <details className="rx-reasoning-group" open={isRunning}>
                      <summary className={isRunning ? "rx-shimmer" : undefined}>
                        {isRunning ? "Thinking…" : "Reasoning"}
                      </summary>
                      {children}
                    </details>
                  );
                case "group-tool":
                  return (
                    <div className="rx-tool-timeline" aria-label="Tool timeline">
                      {part.indices.length > 1 ? (
                        <div className="rx-tool-timeline-head">
                          {part.indices.length} steps
                        </div>
                      ) : null}
                      {children}
                    </div>
                  );
                case "text":
                  return <MarkdownTextPrimitive className="rx-md" />;
                case "reasoning":
                  return <ReasoningView {...part} />;
                case "tool-call":
                  // Legacy history: pre-fix CUSTOM acp.session_update
                  // parts must never render (spec-sheet spam).
                  if (String(part.toolName ?? "").startsWith("acp.")) return null;
                  return part.toolUI ?? <ToolCallView {...part} />;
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
                  if (String(part.name ?? "").startsWith("raxor.approval."))
                    return <ApprovalNote name={part.name} data={part.data} />;
                  if (part.name === "raxor.artifact")
                    return <ArtifactCard data={part.data}
                      onDownload={(id, name) => void downloadArtifact(agent, id, name)}
                      onPreview={(id, name) => void previewArtifact(agent, id, name)} />;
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
                  return <div className="rx-typing" aria-label="Agent is working">
                    <span className="rx-typing-dots" aria-hidden><i /><i /><i /></span>
                  </div>;
                default:
                  return null;
              }
            }}
          </MessagePrimitive.GroupedParts>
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

const SUGGESTIONS = ["Summarize this workspace", "Run the tests", "Explain the workflow"];

async function downloadArtifact(agent: RaxorHttpAgent, id: string, name: string) {
  const r = await agent.rest(`/artifacts/${id}/download`);
  if (!r.ok) return;
  const url = URL.createObjectURL(await r.blob());
  const link = document.createElement("a");
  link.href = url; link.download = name; link.click();
  URL.revokeObjectURL(url);
}
async function previewArtifact(agent: RaxorHttpAgent, id: string, _name: string) {
  const r = await agent.rest(`/artifacts/${id}/download`);
  if (!r.ok) return;
  const url = URL.createObjectURL(await r.blob());
  window.open(url, "_blank", "noopener");
}

function ApprovalCards({ agent }: { agent: RaxorHttpAgent }) {
  const interrupts = useAgUiInterrupts()
    .filter((i: any) => i.reason !== "elicitation" && !i.metadata?.elicitationId);
  const submit = useAgUiSubmitInterruptResponses();
  const [decisions, setDecisions] = useState<Record<string, string>>({});
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");

  if (!interrupts.length) return null;

  const decide = async (approvalId: string, decision: string) => {
    setBusy(true);
    setError("");
    try {
      // REST decision is authoritative and must land BEFORE the AG-UI
      // resume; the server validates the resume against this record.
      const res = await agent.rest(`/approvals/${approvalId}/decision`, {
        method: "POST",
        body: JSON.stringify({ decision }),
      });
      if (!res.ok) throw new Error(`decision failed (${res.status})`);
      const next = { ...decisions, [approvalId]: decision };
      setDecisions(next);
      // Resume must answer every open interrupt.
      if (interrupts.every((i) => next[i.id])) {
        await submit(interrupts.map((i) => ({
          interruptId: i.id,
          status: "resolved" as const,
          payload: { approvalId: i.id, decision: next[i.id] },
        })));
        setDecisions({});
      }
    } catch (e: any) {
      setError(e?.message ?? String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="rx-approvals">
      {interrupts.map((i) => {
        const meta = (i as any).metadata ?? {};
        const capability = meta.capability as string | undefined;
        return (
          <ApprovalCard key={i.id}
            title="Approval required"
            subtitle={meta.toolCall?.title ?? i.message
              ?? "The agent is requesting permission to continue."}
            capability={capability}
            targetPath={meta.targetPath
              ?? meta.toolCall?.locations?.[0]?.path
              ?? meta.toolCall?.rawInput?.path}
            rawInput={meta.toolCall?.rawInput}
            destructive={capability === "shell.exec" || capability === "fs.write"}
            decided={decisions[i.id]}
            busy={busy}
            onDecide={(d) => void decide(i.id, d)} />
        );
      })}
      {error ? <div className="rx-error" role="alert">{humanizeError(error)}</div> : null}
    </div>
  );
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
  onTheme: (t: Theme) => void;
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
  useEffect(() => {
    composerRef.current = (text: string) => {
      try { (aui as any).thread.composer().setText(text); } catch { /* not ready */ }
    };
  }, [aui, composerRef]);
  useEffect(() => {
    if (state?.acp) onState(state.acp);
    const title = state?.acp?.sessionInfo?.title;
    if (title && title !== lastTitle.current) {
      lastTitle.current = title;
      onSessionInfo(title);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [state]);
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
    if (file.type.startsWith("image/")) {
      const dataUrl = await new Promise<string>((resolve) => {
        const r = new FileReader();
        r.onload = () => resolve(String(r.result));
        r.readAsDataURL(file);
      });
      content.push({ type: "image", image: dataUrl });
    }
    return { ...attachment, status: { type: "complete" } as const, content };
  }
}

function Chat({ agent, ctx }: { agent: RaxorHttpAgent; ctx: ChatContext }) {
  const [liveAcp, setLiveAcp] = useState<any>(undefined);
  const composerRef = useRef<((text: string) => void) | null>(null);
  const acp = mergeAcpState(ctx.acpSeed?.acp ?? ctx.acpSeed ?? {}, liveAcp ?? {});
  // available_commands_update -> SlashCommands: agent commands merged
  // with local ones; selecting inserts "/name " (hint shown in palette),
  // sending passes the text through to the agent as the prompt.
  const agentCommands: any[] = Array.isArray(acp.availableCommands)
    ? acp.availableCommands : [];
  const slash = unstable_useSlashCommandAdapter({
    removeOnExecute: true,
    commands: [
      { id: "new", label: "New conversation", description: "Start a fresh conversation",
        execute: () => ctx.onNewConversation() },
      { id: "dark", label: "Dark theme", execute: () => ctx.onTheme("dark") },
      { id: "light", label: "Light theme", execute: () => ctx.onTheme("light") },
      ...agentCommands
        .filter((c) => c?.name && !["new", "dark", "light"].includes(c.name))
        .map((c) => ({
          id: `agent:${c.name}`,
          label: c.name,
          description: [c.description,
            c.input?.hint ? `<${c.input.hint}>` : ""].filter(Boolean).join(" · "),
          execute: () => {
            // After removeOnExecute strips the trigger text.
            setTimeout(() => composerRef.current?.(`/${c.name} `), 0);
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
        description: p.agent_id ? `agent ${p.agent_id}` : undefined })) },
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
    adapters: {
      attachments: new ArtifactAttachmentAdapter(agent, ctx.conversationId) as any,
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
        // Server is authoritative (ADR §7): load persisted messages for
        // this conversation; append is a no-op because the bridge already
        // persists user + assistant messages as runs execute.
        load: async () => {
          const res = await agent.rest(
            `/messages?conversation_id=${encodeURIComponent(ctx.conversationId)}`);
          if (!res.ok) return ExportedMessageRepository.fromArray([]);
          const rows = items(await res.json())
            .sort((a: any, b: any) => (a.sequence ?? 0) - (b.sequence ?? 0)
              || String(a.created_at).localeCompare(String(b.created_at)));
          const messages = rows
            // Legacy rows from the CUSTOM acp.session_update era never render.
            .filter((r: any) => {
              const c = r.content_json ?? r.content ?? {};
              const text = String(c.text ?? "");
              return !String(c.name ?? "").startsWith("acp")
                && !text.startsWith("acp.session_update");
            })
            .map((r: any) => {
              const text = String((r.content_json ?? r.content)?.text ?? "");
              // Durable parts (reasoning/tool/approval) restore the
              // full rendered message; pre-parts rows fall back to text.
              const rawParts = r.parts_json ?? r.parts;
              const parts = Array.isArray(rawParts)
                ? rawParts.filter((p: any) =>
                    !(p?.type === "tool-call"
                      && String(p.toolName ?? "").startsWith("acp."))
                    && !(p?.type === "data"
                      && String(p.name ?? "").startsWith("acp")))
                : null;
              return {
                id: r.id, role: r.role,
                content: parts?.length
                  ? parts
                  : [{ type: "text", text }],
              };
            })
            .filter((m: any) => m.content.length
              && !(m.content.length === 1 && m.content[0].type === "text"
                && !m.content[0].text));
          return ExportedMessageRepository.fromArray(messages as any);
        },
        append: async () => {},
      } as any,
    },
  });
  return (
    <AssistantRuntimeProvider runtime={runtime}>
      <AcpSeedContext.Provider value={ctx.acpSeed}>
      <AcpStateBridge onState={(next) =>
          setLiveAcp((prev: any) => mergeAcpState(prev ?? {}, next ?? {}))}
        onSessionInfo={ctx.onSessionInfo}
        composerRef={composerRef} />
      <DraftRestore conversationId={ctx.conversationId} />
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
          <MessageCtx.Provider value={{ agent, conversationId: ctx.conversationId }}>
            <ThreadPrimitive.Messages components={{ Message: MessageView }} />
          </MessageCtx.Provider>
          <PlanList />
          <SubagentList />
          <AgentStatusPill />
          <QuoteToolbar />
          <ApprovalCards agent={agent} />
          <ElicitationCards agent={agent} />
          <RecommendationCards />
          <ThreadPrimitive.ScrollToBottom className="rx-scroll-bottom" aria-label="Scroll to bottom">
            <ArrowDown size={16} />
          </ThreadPrimitive.ScrollToBottom>
        </ThreadPrimitive.Viewport>
        <SessionStatusStrip fallbackTitle={ctx.conversationTitle} />
        <SessionActivity />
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
          <ComposerPrimitive.Input
            className="rx-composer-input"
            placeholder="Send a message…  (/ commands, @ mentions)"
            aria-label="Message"
            rows={1}
          />
          <div className="rx-composer-toolbar">
            <ComposerPrimitive.AddAttachment
              className="rx-icon-btn" aria-label="Attach file" title="Attach file (uploads to artifact lake)">
              <Plus size={18} />
            </ComposerPrimitive.AddAttachment>
            <ModeConfigSelects seed={acp}
              onSetMode={(m) => void setMode(m)}
              onSetConfig={(id, v) => void setConfig(id, v)} />
            <span className="rx-composer-spacer" />
            <ContextRing />
            <ComposerPrimitive.Dictate
              className="rx-icon-btn" aria-label="Dictate" title="Dictate (browser speech recognition)">
              <Mic size={16} />
            </ComposerPrimitive.Dictate>
            <ComposerPrimitive.StopDictation
              className="rx-icon-btn" aria-label="Stop dictation" title="Stop dictation">
              <Square size={14} />
            </ComposerPrimitive.StopDictation>
            <ThreadPrimitive.If running={false}>
              <ComposerPrimitive.Send className="rx-send" aria-label="Send" title="Send"><ArrowUp size={16} /></ComposerPrimitive.Send>
            </ThreadPrimitive.If>
            <ThreadPrimitive.If running>
              <ComposerPrimitive.Cancel className="rx-stop" aria-label="Stop" title="Stop"><Square size={14} /></ComposerPrimitive.Cancel>
            </ThreadPrimitive.If>
          </div>
        </ComposerPrimitive.Root>
        </ComposerPrimitive.TriggerPopoverRoot>
        <NoticeToasts />
      </ThreadPrimitive.Root>
      </AcpSeedContext.Provider>
    </AssistantRuntimeProvider>
  );
}

// ---------- app shell ----------

export default function App() {
  const [theme, setTheme] = useState<Theme>(initialTheme);
  const [serverUrl, setServerUrl] = useState(
    () => localStorage.getItem("raxor-server") ?? DEFAULT_SERVER);
  const [token, setToken] = useState(() => sessionStorage.getItem("raxor-token") ?? "");
  const [status, setStatus] = useState<ConnStatus>("disconnected");
  const [error, setError] = useState("");
  const [profiles, setProfiles] = useState<Profile[]>([]);
  const [agents, setAgents] = useState<AgentInfo[]>([]);
  const [profileId, setProfileId] = useState("default");
  const [threads, setThreads] = useState<ThreadInfo[]>([]);
  const [workspaces, setWorkspaces] = useState<WorkspaceInfo[]>([]);
  const [workspaceId, setWorkspaceId] = useState("");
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
  const [threadQuery, setThreadQuery] = useState("");
  const [acpSeed, setAcpSeed] = useState<any>(undefined);
  const [drawerOpen, setDrawerOpen] = useState(false);
  useEffect(() => {
    if (!drawerOpen) return;
    const onKey = (e: KeyboardEvent) => { if (e.key === "Escape") setDrawerOpen(false); };
    addEventListener("keydown", onKey);
    return () => removeEventListener("keydown", onKey);
  }, [drawerOpen]);
  const tokenRef = useRef(token);
  tokenRef.current = token;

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
    });
    // profileId changes go through setProfileId, not a new agent/runtime.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [status, serverUrl, conversationId, session]);

  const rest = useCallback(async (path: string, init: RequestInit = {}) => {
    const headers = new Headers(init.headers);
    headers.set("authorization", `Bearer ${tokenRef.current}`);
    if (init.body) headers.set("content-type", "application/json");
    return fetch(`${serverUrl.replace(/\/$/, "")}/api/v1${path}`, { ...init, headers });
  }, [serverUrl]);

  const refreshThreads = useCallback(async () => {
    try {
      const res = await rest("/conversations?limit=50");
      if (res.ok) setThreads(items(await res.json()).filter((t) => !t.archived_at));
    } catch { /* panel stays as-is */ }
  }, [rest]);

  const connect = useCallback(async () => {
    setStatus("connecting");
    setError("");
    const base = serverUrl.replace(/\/$/, "");
    try {
      const health = await fetch(`${base}/api/v1/health`);
      if (!health.ok) throw new Error(`server answered ${health.status} on /api/v1/health`);
    } catch (e: any) {
      setStatus("error");
      setError(`Cannot reach raxor-server at ${base} — is it running? (${e?.message ?? e})`);
      return;
    }
    try {
      const [pRes, aRes] = await Promise.all([rest("/profiles"), rest("/agents")]);
      if (pRes.status === 401 || aRes.status === 401) {
        setStatus("error");
        setError("API key rejected (401). Paste the bootstrap key from RAXOR_LAKE_DIR/bootstrap-api-key.txt.");
        return;
      }
      if (!pRes.ok || !aRes.ok) throw new Error(`profiles/agents fetch failed (${pRes.status}/${aRes.status})`);
      const profs = items(await pRes.json()) as Profile[];
      setProfiles(profs);
      setAgents(items(await aRes.json()) as AgentInfo[]);
      if (profs.length && !profs.some((p) => p.id === profileId)) {
        setProfileId(profs[0].id);
      }
      localStorage.setItem("raxor-server", serverUrl);
      sessionStorage.setItem("raxor-token", tokenRef.current);
      setSession((s) => s + 1);
      setStatus("connected");
      void refreshThreads();
      void rest("/workspaces").then(async (r) => {
        if (r.ok) setWorkspaces(items(await r.json()));
      }).catch(() => undefined);
    } catch (e: any) {
      setStatus("error");
      setError(e?.message ?? String(e));
    }
  }, [serverUrl, rest, profileId, refreshThreads]);

  // Seed folded ACP state (commands/mode/config) before the first prompt
  // so the slash palette and composer selectors are populated.
  const seedConvRef = useRef("");
  useEffect(() => {
    if (status !== "connected") return;
    let live = true;
    if (seedConvRef.current !== conversationId) {
      seedConvRef.current = conversationId;
      setAcpSeed(undefined); // never leak another conversation's state
    }
    void rest(`/conversations/${conversationId}/acp-session`, {
      method: "POST",
      body: JSON.stringify({ profileId, workspaceId: workspaceId || undefined }),
    }).then(async (r) => {
      if (live && r.ok) {
        const state = (await r.json()).state;
        // Monotonic: a partial/empty seed never blanks known state.
        setAcpSeed((prev: any) => mergeSessionState(prev, state));
      }
    }).catch(() => undefined);
    return () => { live = false; };
  }, [status, conversationId, profileId, workspaceId, rest]);

  useEffect(() => {
    if (status !== "connected") return;
    const t = setInterval(() => void refreshThreads(), 10_000);
    return () => clearInterval(t);
  }, [status, refreshThreads]);

  const disconnect = () => {
    setStatus("disconnected");
    setError("");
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
    setProfileId(value);
    agent?.setProfileId(value);
  };

  const [workspaceNotice, setWorkspaceNotice] = useState("");
  const selectWorkspace = async (id: string) => {
    setWorkspaceId(id);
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
    setDrawerOpen(false);
    const id = crypto.randomUUID();
    localStorage.setItem("raxor-conversation", id);
    setConversationId(id);
  };

  const selectConversation = (id: string) => {
    setDrawerOpen(false);
    localStorage.setItem("raxor-conversation", id);
    setConversationId(id);
    const bound = threads.find((t) => t.id === id)?.primary_workspace_id ?? "";
    setWorkspaceId(bound);
    agent?.setWorkspaceId(bound || undefined);
  };

  const profileOptions = [
    ...profiles.map((p) => ({
      value: p.id,
      label: `${p.name ?? p.id}${p.agent_id ? ` · ${p.agent_id}` : ""}`,
    })),
    ...agents
      .filter((a) => !profiles.some((p) => p.agent_id === a.id))
      .map((a) => ({ value: `agent:${a.id}`, label: `${a.name ?? a.id} · ${a.transport ?? "stdio"} (new profile)` })),
  ];

  return (
    <div className="app">
      <CommandPalette actions={[
        { id: "new", label: "New conversation", run: newConversation },
        { id: "dark", label: "Dark theme", run: () => setTheme("dark") },
        { id: "light", label: "Light theme", run: () => setTheme("light") },
        { id: "refresh", label: "Refresh conversations", run: () => void refreshThreads() },
        ...(status === "connected" ? [{ id: "disconnect", label: "Disconnect", run: disconnect }] : []),
        ...threads.slice(0, 10).map((t) => ({
          id: `conv-${t.id}`, label: `Open: ${t.title ?? t.id.slice(0, 8)}`,
          run: () => selectConversation(t.id),
        })),
      ]} />
      <header className="topbar">
        <button className="rx-menu-btn" aria-label="Open panel" aria-expanded={drawerOpen}
          onClick={() => setDrawerOpen(true)}>
          <Menu size={18} />
        </button>
        <div className="brand">RAXOR</div>
        <div className="topbar-right">
          <span className={`dot dot-${status}`} aria-hidden />
          <span className="status-text" role="status">
            {status === "connected" ? `Connected · ${profileId}` : status}
          </span>
          <button
            className="ghost-btn"
            aria-label="Toggle theme"
            onClick={() => setTheme(theme === "dark" ? "light" : "dark")}
          >
            {theme === "dark" ? <><Sun size={14} /> Light</> : <><Moon size={14} /> Dark</>}
          </button>
        </div>
      </header>

      <div className="layout">
        {drawerOpen ? (
          <div className="rx-scrim" aria-hidden onClick={() => setDrawerOpen(false)} />
        ) : null}
        <aside className={`sidebar${drawerOpen ? " drawer-open" : ""}`}
          aria-label="Control panel">
          <section className="card" aria-label="ACP service connection">
            <h2>ACP service</h2>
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
            <label className="field">
              <span>API key</span>
              <input
                type="password"
                value={token}
                onChange={(e) => setToken(e.target.value)}
                placeholder="rx_…"
                aria-label="API key"
                disabled={status === "connected" || status === "connecting"}
              />
            </label>
            <p className="hint">
              Bootstrap key: <code>RAXOR_LAKE_DIR/bootstrap-api-key.txt</code> on the
              server host. Kept in this tab's session storage only.
            </p>
            {status === "connected" ? (
              <>
                <label className="field">
                  <span>Profile / agent</span>
                  <select
                    value={profileId}
                    onChange={(e) => void selectProfile(e.target.value)}
                    aria-label="Profile"
                  >
                    {profileOptions.map((o) => (
                      <option key={o.value} value={o.value}>{o.label}</option>
                    ))}
                  </select>
                </label>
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
          </section>

          {status === "connected" ? (
            <section className="card" aria-label="Conversations">
              <div className="card-head">
                <h2>Conversations</h2>
                <button className="ghost-btn" onClick={newConversation}>+ New</button>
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
                          <button
                            className={`thread ${t.id === conversationId ? "active" : ""}`}
                            onClick={() => selectConversation(t.id)}
                            title={t.title ?? t.id}
                          >
                            <span className="rx-thread-title">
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
              <button className="ghost-btn" onClick={() => void refreshThreads()}>Refresh list</button>
            </section>
          ) : null}

          {status === "connected" ? (
            <section className="card" aria-label="Workspace">
              <h2>Workspace</h2>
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
              {workspaceNotice ? <p className="hint" role="status">{workspaceNotice}</p> : null}
              {workspaceFiles.length ? (
                <p className="hint">{workspaceFiles.length} files available via @-mention.</p>
              ) : null}
            </section>
          ) : null}

          {status === "connected" ? (
            <>
              <section className="card" aria-label="Agent">
                <h2>Agent</h2>
                {(() => {
                  const prof = profiles.find((p) => p.id === profileId);
                  const ag = agents.find((a) => a.id === prof?.agent_id);
                  return (
                    <dl className="rx-spec">
                      <dt>Profile</dt><dd>{prof?.name ?? profileId}
                        {prof?.revision ? ` · rev ${prof.revision}` : ""}</dd>
                      <dt>Agent</dt><dd>{ag?.name ?? prof?.agent_id ?? "—"}</dd>
                      <dt>Transport</dt><dd>{ag?.transport ?? "stdio"}</dd>
                      <dt>Model</dt><dd>{prof?.model_id ?? "(agent default)"}</dd>
                    </dl>
                  );
                })()}
                <p className="hint">⌘K opens the command palette.</p>
              </section>
              <GrantsPanel rest={rest} />
              <RunsPanel rest={rest} conversationId={conversationId} />
              <WorkflowPanel rest={rest} conversationId={conversationId} />
              <ArtifactsPanel rest={rest} conversationId={conversationId} />
            </>
          ) : null}
        </aside>

        <main className="centre">
          {agent ? (
            <Chat key={`${session}:${conversationId}`} agent={agent} ctx={{
              conversationId,
              conversationTitle: threads.find((t) => t.id === conversationId)?.title,
              profileId, profiles, agents, workspaceFiles,
              acpSeed, onAcpSeed: (state: any) => setAcpSeed((prev: any) => mergeSessionState(prev, state)),
              onSessionInfo: (title) => setThreads((ts) => {
                const found = ts.some((t) => t.id === conversationId);
                const next = found
                  ? ts.map((t) => t.id === conversationId
                      ? { ...t, title, updated_at: new Date().toISOString() } : t)
                  : [{ id: conversationId, title,
                       updated_at: new Date().toISOString() }, ...ts];
                return next;
              }),
              onNewConversation: newConversation, onTheme: setTheme,
            }} />
          ) : (
            <div className="welcome">
              <h2>Connect to your ACP service</h2>
              <p>
                Start <code>raxor-server</code>, paste its bootstrap API key on the
                left, and connect. Then pick a profile — the fake agent for a smoke
                test, or GitHub Copilot CLI on your Mac.
              </p>
            </div>
          )}
        </main>
      </div>
    </div>
  );
}
