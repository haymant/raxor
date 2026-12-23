import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  ActionBarPrimitive,
  AssistantRuntimeProvider,
  AttachmentPrimitive,
  BranchPickerPrimitive,
  ComposerPrimitive,
  CompositeAttachmentAdapter,
  ErrorPrimitive,
  MessagePrimitive,
  SimpleImageAttachmentAdapter,
  SimpleTextAttachmentAdapter,
  ThreadPrimitive,
  WebSpeechDictationAdapter,
  groupPartByType,
} from "@assistant-ui/react";
import {
  useAgUiInterrupts,
  useAgUiRuntime,
  useAgUiSubmitInterruptResponses,
} from "@assistant-ui/react-ag-ui";
import { MarkdownTextPrimitive } from "@assistant-ui/react-markdown";
import { RaxorHttpAgent } from "@raxor.ai/react";
import "@raxor.ai/react/styles.css";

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

interface Profile { id: string; name?: string; agent_id?: string }
interface AgentInfo { id: string; name?: string; transport?: string }
interface ThreadInfo { id: string; title?: string; archived_at?: string | null }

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
      {props.argsText ? <pre className="rx-code">{props.argsText}</pre> : null}
      {props.result !== undefined ? (
        <pre className="rx-code">
          {typeof props.result === "string" ? props.result : JSON.stringify(props.result, null, 2)}
        </pre>
      ) : null}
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

function MessageView() {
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
                case "indicator":
                  return <div className="rx-typing" aria-label="Agent is working">•••</div>;
                default:
                  return null;
              }
            }}
          </MessagePrimitive.GroupedParts>
          <MessagePrimitive.Error>
            <ErrorPrimitive.Root className="rx-error">
              <ErrorPrimitive.Message />
            </ErrorPrimitive.Root>
          </MessagePrimitive.Error>
          <div className="rx-msg-footer">
            <ActionBarPrimitive.Root className="rx-actions" hideWhenRunning autohide="not-last">
              <ActionBarPrimitive.Copy className="rx-action" aria-label="Copy message" title="Copy">
                Copy
              </ActionBarPrimitive.Copy>
              <ActionBarPrimitive.Reload className="rx-action" aria-label="Regenerate response" title="Regenerate">
                Regenerate
              </ActionBarPrimitive.Reload>
              <ActionBarPrimitive.ExportMarkdown className="rx-action" aria-label="Export as markdown" title="Export markdown">
                Export
              </ActionBarPrimitive.ExportMarkdown>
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
      {error ? <div className="rx-error" role="alert">{error}</div> : null}
    </div>
  );
}

function Chat({ agent }: { agent: RaxorHttpAgent }) {
  const runtime = useAgUiRuntime({
    agent: agent as any,
    showThinking: true,
    adapters: {
      // Local-only attachment adapters: text files inline as text content,
      // images as data URLs. Server-side artifact upload is future work
      // (see docs/ASSISTANT-UI-AUDIT.md).
      attachments: new CompositeAttachmentAdapter([
        new SimpleTextAttachmentAdapter(),
        new SimpleImageAttachmentAdapter(),
      ]),
      dictation: new WebSpeechDictationAdapter(),
    },
  });
  return (
    <AssistantRuntimeProvider runtime={runtime}>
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
          <ThreadPrimitive.Messages components={{ Message: MessageView }} />
          <ApprovalCards agent={agent} />
          <ThreadPrimitive.ScrollToBottom className="rx-scroll-bottom" aria-label="Scroll to bottom">
            ↓
          </ThreadPrimitive.ScrollToBottom>
        </ThreadPrimitive.Viewport>
        <ComposerPrimitive.Root className="rx-composer">
          <ComposerPrimitive.Attachments>
            {() => (
              <span className="rx-attachment">
                <AttachmentPrimitive.Name />
                <AttachmentPrimitive.Remove className="rx-attachment-remove" aria-label="Remove attachment">
                  ×
                </AttachmentPrimitive.Remove>
              </span>
            )}
          </ComposerPrimitive.Attachments>
          <ComposerPrimitive.AddAttachment
            className="rx-icon-btn" aria-label="Attach file" title="Attach file (text/image, local only)">
            📎
          </ComposerPrimitive.AddAttachment>
          <ComposerPrimitive.Dictate
            className="rx-icon-btn" aria-label="Dictate" title="Dictate (browser speech recognition)">
            🎙
          </ComposerPrimitive.Dictate>
          <ComposerPrimitive.StopDictation
            className="rx-icon-btn" aria-label="Stop dictation" title="Stop dictation">
            ⏹
          </ComposerPrimitive.StopDictation>
          <ComposerPrimitive.Input
            className="rx-composer-input"
            placeholder="Message the agent…"
            aria-label="Message"
            rows={1}
          />
          <ThreadPrimitive.If running={false}>
            <ComposerPrimitive.Send className="rx-send">Send</ComposerPrimitive.Send>
          </ThreadPrimitive.If>
          <ThreadPrimitive.If running>
            <ComposerPrimitive.Cancel className="rx-stop">Stop</ComposerPrimitive.Cancel>
          </ThreadPrimitive.If>
        </ComposerPrimitive.Root>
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
  const [conversationId, setConversationId] = useState(
    () => localStorage.getItem("raxor-conversation") ?? crypto.randomUUID());
  const [session, setSession] = useState(0); // bump to remount chat on reconnect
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
            {error ? <p className="rx-error" role="alert">{error}</p> : null}
          </section>

          {status === "connected" ? (
            <section className="card" aria-label="Conversations">
              <div className="card-head">
                <h2>Conversations</h2>
                <button className="ghost-btn" onClick={newConversation}>+ New</button>
              </div>
              <nav className="threads">
                {threads.map((t) => (
                  <button
                    key={t.id}
                    className={`thread ${t.id === conversationId ? "active" : ""}`}
                    onClick={() => selectConversation(t.id)}
                  >
                    {t.title ?? t.id.slice(0, 8)}
                  </button>
                ))}
                {!threads.length ? <p className="hint">No conversations yet — send a message.</p> : null}
              </nav>
              <button className="ghost-btn" onClick={() => void refreshThreads()}>Refresh list</button>
            </section>
          ) : null}
        </aside>

        <main className="centre">
          {agent ? (
            <Chat key={`${session}:${conversationId}`} agent={agent} />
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
