import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  ActionBarPrimitive,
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
  fromAgUiMessages,
  useAgUiInterrupts,
  useAgUiRuntime,
  useAgUiSubmitInterruptResponses,
} from "@assistant-ui/react-ag-ui";
import { MarkdownTextPrimitive } from "@assistant-ui/react-markdown";
import { RaxorHttpAgent } from "@raxor.ai/react";
import "@raxor.ai/react/styles.css";
import {
  AgentStatusPill, ArtifactsPanel, CommandPalette, ContextRing, DataPartView,
  DiffView, DraftRestore, FeedbackDialogButton, GrantsPanel, QuoteToolbar,
  RunsPanel, TerminalView, looksLikeDiff,
} from "./elements";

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
interface ThreadInfo { id: string; title?: string; archived_at?: string | null; created_at?: string; updated_at?: string }
interface WorkspaceInfo { id: string; name?: string; root_path?: string; vcs_kind?: string }

const items = (d: any): any[] => (Array.isArray(d) ? d : (d?.items ?? []));

function initialTheme(): Theme {
  const q = new URLSearchParams(location.search).get("theme");
  if (q === "dark" || q === "light") return q;
  return matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";
}

// ---------- chat pieces (assistant-ui primitives, hand-styled) ----------

function ToolCallView(props: any) {
  const name = props.toolName ?? props.toolCallId ?? "tool";
  const status = props.status?.type ?? (props.result !== undefined ? "complete" : "running");
  return (
    <div className="rx-tool" data-status={status}>
      <div className="rx-tool-head">
        <span aria-hidden>⚙</span> {name}
        <span className="rx-tool-status">{status}</span>
      </div>
      {props.argsText ? (looksLikeDiff(props.argsText)
        ? <DiffView text={props.argsText} />
        : <pre className="rx-code">{props.argsText}</pre>) : null}
      {props.result !== undefined ? (() => {
        const text = typeof props.result === "string" ? props.result
          : JSON.stringify(props.result, null, 2);
        if (looksLikeDiff(text)) return <DiffView text={text} />;
        if (/shell|terminal|exec|command/i.test(name))
          return <TerminalView text={text} status={status} />;
        return <pre className="rx-code">{text}</pre>;
      })() : null}
    </div>
  );
}

function ReasoningView(props: any) {
  return (
    <details className="rx-reasoning">
      <summary>Reasoning</summary>
      <div>{props.text}</div>
    </details>
  );
}

const MessageCtx = React.createContext<{ agent: RaxorHttpAgent; conversationId: string } | null>(null);
function MessageView() {
  const { agent, conversationId } = React.useContext(MessageCtx)!;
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
              reasoning: ["group-thought", "group-reasoning"],
              "tool-call": ["group-thought", "group-tool"],
            })}
          >
            {({ part, children }: any) => {
              switch (part.type) {
                case "group-thought":
                  return (
                    <details className="rx-thought" open>
                      <summary>
                        Chain of thought · {part.indices.length} step{part.indices.length === 1 ? "" : "s"}
                      </summary>
                      {children}
                    </details>
                  );
                case "group-reasoning":
                  return <div className="rx-reasoning-group">{children}</div>;
                case "group-tool":
                  return (
                    <details className="rx-tool-group" open>
                      <summary>Tool calls · {part.indices.length}</summary>
                      {children}
                    </details>
                  );
                case "text":
                  return <MarkdownTextPrimitive className="rx-md" />;
                case "reasoning":
                  return <ReasoningView {...part} />;
                case "tool-call":
                  return part.toolUI ?? <ToolCallView {...part} />;
                case "image":
                  return part.image ? (
                    <img className="rx-image-part" src={part.image} alt={part.filename ?? "image"} />
                  ) : null;
                case "file":
                  return (
                    <div className="rx-file-part">
                      📎 {part.filename ?? "file"}
                      {part.data ? (
                        <a href={part.data} download={part.filename ?? "file"}> download</a>
                      ) : null}
                    </div>
                  );
                case "data":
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
              <ActionBarPrimitive.Copy className="rx-action" aria-label="Copy message" title="Copy">⧉</ActionBarPrimitive.Copy>
              <ActionBarPrimitive.Reload className="rx-action" aria-label="Regenerate response" title="Regenerate">↻</ActionBarPrimitive.Reload>
              <ActionBarPrimitive.ExportMarkdown className="rx-action" aria-label="Export as markdown" title="Export markdown">⬇</ActionBarPrimitive.ExportMarkdown>
              <ActionBarPrimitive.FeedbackPositive className="rx-action" aria-label="Good response" title="Good response">
                👍
              </ActionBarPrimitive.FeedbackPositive>
              <FeedbackDialogButton onSubmit={(comment, messageId) => {
                void agent.rest(`/messages/${messageId}/feedback`, {
                  method: "POST",
                  body: JSON.stringify({ type: "negative", comment, conversation_id: conversationId }),
                }).catch(() => undefined);
              }} />
              <ActionBarPrimitive.Speak className="rx-action" aria-label="Read aloud" title="Read aloud">🔊</ActionBarPrimitive.Speak>
              <ActionBarPrimitive.StopSpeaking className="rx-action" aria-label="Stop reading" title="Stop reading">⏹</ActionBarPrimitive.StopSpeaking>
            </ActionBarPrimitive.Root>
            <BranchPickerPrimitive.Root className="rx-branch" hideWhenSingleBranch>
              <BranchPickerPrimitive.Previous className="rx-action" aria-label="Previous branch">‹</BranchPickerPrimitive.Previous>
              <BranchPickerPrimitive.Number />/<BranchPickerPrimitive.Count />
              <BranchPickerPrimitive.Next className="rx-action" aria-label="Next branch">›</BranchPickerPrimitive.Next>
            </BranchPickerPrimitive.Root>
          </div>
        </div>
      </MessagePrimitive.If>
    </MessagePrimitive.Root>
  );
}

const SUGGESTIONS = ["Summarize this workspace", "Run the tests", "Explain the workflow"];

function ApprovalCards({ agent }: { agent: RaxorHttpAgent }) {
  const interrupts = useAgUiInterrupts();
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
      {interrupts.map((i) => (
        <div key={i.id} className="rx-approval" role="alertdialog" aria-label="Approval required">
          <div className="rx-approval-title">Approval required</div>
          <div className="rx-approval-body">
            {i.message ?? "The agent is requesting permission to continue."}
            {(i as any).metadata?.capability ? (
              <div className="muted">
                Capability: <code>{(i as any).metadata.capability}</code>
                {(i as any).metadata.toolCall?.title
                  ? <> · {(i as any).metadata.toolCall.title}</> : null}
              </div>
            ) : null}
            {(i as any).metadata?.toolCall?.rawInput ? (
              <pre className="rx-code">
                {JSON.stringify((i as any).metadata.toolCall.rawInput, null, 2)}
              </pre>
            ) : null}
            {decisions[i.id] ? <div className="muted">Decided: {decisions[i.id]}</div> : null}
          </div>
          <div className="rx-approval-actions">
            <button disabled={busy || !!decisions[i.id]} onClick={() => void decide(i.id, "allow_once")}>
              Allow Once
            </button>
            <button disabled={busy || !!decisions[i.id]} onClick={() => void decide(i.id, "always_allow")}>
              Always Allow
            </button>
            <button className="rx-danger" disabled={busy || !!decisions[i.id]}
              onClick={() => void decide(i.id, "deny")}>
              Deny
            </button>
          </div>
        </div>
      ))}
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
  profiles: Profile[];
  agents: AgentInfo[];
  workspaceFiles: string[];
  onNewConversation: () => void;
  onTheme: (t: Theme) => void;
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
  const slash = unstable_useSlashCommandAdapter({
    removeOnExecute: true,
    commands: [
      { id: "new", label: "New conversation", description: "Start a fresh conversation",
        execute: () => ctx.onNewConversation() },
      { id: "dark", label: "Dark theme", execute: () => ctx.onTheme("dark") },
      { id: "light", label: "Light theme", execute: () => ctx.onTheme("light") },
    ],
  });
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
          const messages = rows.map((r: any) => ({
            id: r.id, role: r.role,
            content: String((r.content_json ?? r.content)?.text ?? ""),
          }));
          return ExportedMessageRepository.fromArray(fromAgUiMessages(messages) as any);
        },
        append: async () => {},
      } as any,
    },
  });
  return (
    <AssistantRuntimeProvider runtime={runtime}>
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
          <AgentStatusPill />
          <QuoteToolbar />
          <ApprovalCards agent={agent} />
          <ThreadPrimitive.ScrollToBottom className="rx-scroll-bottom" aria-label="Scroll to bottom">
            ↓
          </ThreadPrimitive.ScrollToBottom>
        </ThreadPrimitive.Viewport>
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
          <ComposerPrimitive.Attachments>
            {() => (
              <span className="rx-attachment">
                <AttachmentPrimitive.unstable_Thumb className="rx-attachment-thumb" />
                <AttachmentPrimitive.Name />
                <AttachmentPrimitive.Remove className="rx-attachment-remove" aria-label="Remove attachment">
                  ×
                </AttachmentPrimitive.Remove>
              </span>
            )}
          </ComposerPrimitive.Attachments>
          <ComposerPrimitive.Input
            className="rx-composer-input"
            placeholder="Send a message…  (/ commands, @ mentions)"
            aria-label="Message"
            rows={1}
          />
          <div className="rx-composer-toolbar">
            <ComposerPrimitive.AddAttachment
              className="rx-icon-btn" aria-label="Attach file" title="Attach file (uploads to artifact lake)">
              +
            </ComposerPrimitive.AddAttachment>
            <span className="rx-composer-spacer" />
            <ContextRing />
            <ComposerPrimitive.Dictate
              className="rx-icon-btn" aria-label="Dictate" title="Dictate (browser speech recognition)">
              🎙
            </ComposerPrimitive.Dictate>
            <ComposerPrimitive.StopDictation
              className="rx-icon-btn" aria-label="Stop dictation" title="Stop dictation">
              ⏹
            </ComposerPrimitive.StopDictation>
            <ThreadPrimitive.If running={false}>
              <ComposerPrimitive.Send className="rx-send" aria-label="Send" title="Send">↑</ComposerPrimitive.Send>
            </ThreadPrimitive.If>
            <ThreadPrimitive.If running>
              <ComposerPrimitive.Cancel className="rx-stop" aria-label="Stop" title="Stop">■</ComposerPrimitive.Cancel>
            </ThreadPrimitive.If>
          </div>
        </ComposerPrimitive.Root>
        </ComposerPrimitive.TriggerPopoverRoot>
      </ThreadPrimitive.Root>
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
  const [conversationId, setConversationId] = useState(
    () => localStorage.getItem("raxor-conversation") ?? crypto.randomUUID());
  const [session, setSession] = useState(0); // bump to remount chat on reconnect
  const [threadQuery, setThreadQuery] = useState("");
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

  const selectWorkspace = async (id: string) => {
    setWorkspaceId(id);
    setWorkspaceFiles([]);
    if (!id) return;
    // Bind as the conversation's primary workspace (ADR §8); agent cwd and
    // approval containment follow it. @-mentions complete from its files.
    await rest(`/conversations/${conversationId}`, {
      method: "PATCH", body: JSON.stringify({ primary_workspace_id: id }),
    }).catch(() => undefined);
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
    const id = crypto.randomUUID();
    localStorage.setItem("raxor-conversation", id);
    setConversationId(id);
  };

  const selectConversation = (id: string) => {
    localStorage.setItem("raxor-conversation", id);
    setConversationId(id);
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
            {theme === "dark" ? "☀ Light" : "☾ Dark"}
          </button>
        </div>
      </header>

      <div className="layout">
        <aside className="sidebar">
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
                          >
                            {t.title ?? t.id.slice(0, 8)}
                          </button>
                          <button className="rx-thread-archive" aria-label="Archive conversation"
                            title="Archive"
                            onClick={() => void rest(`/conversations/${t.id}/archive`,
                              { method: "POST", body: "{}" }).then(() => refreshThreads())}>
                            🗄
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
              <ArtifactsPanel rest={rest} conversationId={conversationId} />
            </>
          ) : null}
        </aside>

        <main className="centre">
          {agent ? (
            <Chat key={`${session}:${conversationId}`} agent={agent} ctx={{
              conversationId, profiles, agents, workspaceFiles,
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
