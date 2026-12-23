import React, { useEffect, useRef, useState } from "react";
import { AlertTriangle, Bot, Check, Circle, Info, ListTodo, Paperclip, ThumbsDown, X } from "lucide-react";
import { useAgUiState } from "@assistant-ui/react-ag-ui";
import {
  SelectionToolbarPrimitive,
  useAui,
  useAuiState,
} from "@assistant-ui/react";

/**
 * RAXOR exploitation of assistant-ui /elements patterns (see
 * docs/ASSISTANT-UI-ELEMENTS.md). Hand-styled with --rx-* variables;
 * assistant-ui deps stay in this app, @raxor.ai/react stays headless.
 */

export type RestFn = (path: string, init?: RequestInit) => Promise<Response>;
const items = (d: any): any[] => (Array.isArray(d) ? d : (d?.items ?? []));

// ---------- tool use: code diff / terminal block ----------
export function looksLikeDiff(text: string): boolean {
  return /^diff --git /m.test(text) || (/^@@ /m.test(text) && /^[+-]/m.test(text));
}
export function DiffView({ text }: { text: string }) {
  return (
    <pre className="rx-diff" aria-label="Code diff">
      {text.split("\n").map((line, i) => (
        <span key={i} className={
          line.startsWith("+") && !line.startsWith("+++") ? "rx-diff-add"
          : line.startsWith("-") && !line.startsWith("---") ? "rx-diff-del"
          : line.startsWith("@@") ? "rx-diff-hunk" : undefined}>
          {line}{"\n"}
        </span>
      ))}
    </pre>
  );
}
export function TerminalView({ text, status }: { text: string; status?: string }) {
  return (
    <div className="rx-terminal">
      <pre>{text}</pre>
      {status ? <div className="rx-terminal-status">exit · {status}</div> : null}
    </div>
  );
}

// ---------- structured output: data table / spec sheet / chart ----------
export function DataPartView({ name, data }: { name?: string; data: any }) {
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

// ---------- agents: agent status pill + thinking indicator ----------
export function AgentStatusPill() {
  const isRunning = useAuiState((s: any) => !!s.thread?.isRunning);
  const toolName = useAuiState((s: any) => {
    const msgs = s.thread?.messages ?? [];
    for (let i = msgs.length - 1; i >= 0; i--) {
      const parts = msgs[i]?.content ?? [];
      for (let j = parts.length - 1; j >= 0; j--) {
        if (parts[j]?.type === "tool-call") return parts[j].toolName ?? "tool";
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
  return (
    <div className="rx-agent-status" role="status" aria-label="Agent status">
      <span className="rx-typing-dots" aria-hidden><i /><i /><i /></span>
      {toolName ? `Running ${toolName}` : "Thinking"} · {elapsed}s
    </div>
  );
}

// ---------- composer: context ring (approximate, labelled as such) ----------
export function ContextRing() {
  const acp = useAcpState();
  const usage = acp?.usage;
  const chars = useAuiState((s: any) => {
    let n = String(s.thread?.composer?.text ?? "").length;
    for (const m of s.thread?.messages ?? []) {
      for (const p of m?.content ?? []) if (p?.type === "text") n += String(p.text ?? "").length;
    }
    return n;
  });
  // usage_update (ACP) replaces the chars/4 estimate when present.
  const real = usage && typeof usage.used === "number" && usage.size > 0;
  const tokens = real ? usage.used : Math.round(chars / 4);
  const limit = real ? usage.size : 128_000;
  const frac = Math.min(1, tokens / limit);
  const cost = usage?.cost
    ? ` · ${usage.cost.currency ?? ""} ${Number(usage.cost.amount ?? 0).toFixed(4)}` : "";
  const r = 9, c = 2 * Math.PI * r;
  return (
    <span className="rx-context-ring" role="img"
      aria-label={real
        ? `Context ${tokens} of ${limit} tokens`
        : `Context approximately ${tokens} tokens`}
      title={real
        ? `${tokens.toLocaleString()} / ${limit.toLocaleString()} context tokens (agent-reported)${cost}`
        : `~${tokens.toLocaleString()} tokens in thread (estimate; agent owns the real context window)`}>
      <svg width="22" height="22" viewBox="0 0 22 22" aria-hidden>
        <circle cx="11" cy="11" r={r} className="rx-ring-track" />
        <circle cx="11" cy="11" r={r} className={frac > 0.8 ? "rx-ring-fill rx-ring-warn" : "rx-ring-fill"}
          strokeDasharray={c} strokeDashoffset={c * (1 - frac)} />
      </svg>
    </span>
  );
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
export interface PaletteAction { id: string; label: string; hint?: string; run: () => void }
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
    a.label.toLowerCase().includes(query.toLowerCase()));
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
              onClick={() => { a.run(); setOpen(false); }}>
              {a.label}{a.hint ? <span className="muted"> · {a.hint}</span> : null}
            </button>
          ))}
          {!shown.length ? <p className="hint">No matching command.</p> : null}
        </div>
      </div>
    </div>
  );
}

// ---------- sidebar panels: permission grants / background runs / artifacts ----------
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

export function GrantsPanel({ rest }: { rest: RestFn }) {
  const grants = usePoll(async () => {
    const r = await rest("/capability-grants");
    return r.ok ? items(await r.json()) : [];
  }, [rest]);
  const [revoked, setRevoked] = useState<Record<string, boolean>>({});
  const active = (grants ?? []).filter((g) => !g.revoked_at && !revoked[g.id]);
  const revoke = async (id: string) => {
    const r = await rest(`/capability-grants/${id}`, {
      method: "PATCH",
      body: JSON.stringify({ revoked_at: new Date().toISOString(), revoked_reason: "revoked in UI" }),
    });
    if (r.ok) setRevoked((m) => ({ ...m, [id]: true }));
  };
  return (
    <section className="card" aria-label="Capability grants">
      <h2>Capability grants</h2>
      {active.length ? active.map((g) => (
        <div key={g.id} className="rx-panel-row">
          <span><code>{g.capability}</code>
            {g.target_pattern || g.target_path
              ? <span className="muted"> · {g.target_pattern ?? g.target_path}</span> : null}
            {g.expires_at ? <span className="muted"> · until {String(g.expires_at).slice(0, 10)}</span> : null}
          </span>
          <button type="button" className="ghost-btn" onClick={() => void revoke(g.id)}
            aria-label={`Revoke ${g.capability}`}>Revoke</button>
        </div>
      )) : <p className="hint">No active “Always Allow” grants. Approvals you grant for a session appear here and can be revoked.</p>}
    </section>
  );
}

export function RunsPanel({ rest, conversationId }: { rest: RestFn; conversationId: string }) {
  const runs = usePoll(async () => {
    const r = await rest(`/runs?conversation_id=${encodeURIComponent(conversationId)}`);
    return r.ok ? items(await r.json()).slice(0, 6) : [];
  }, [rest, conversationId]);
  if (!runs?.length) return null;
  return (
    <section className="card" aria-label="Runs">
      <h2>Runs</h2>
      {runs.map((r) => (
        <div key={r.id} className="rx-panel-row">
          <span className="muted">{String(r.created_at ?? "").slice(5, 16).replace("T", " ")}</span>
          <span className={`rx-status-chip rx-status-${r.status}`}>{r.status}</span>
          {r.status === "running" ? (
            <button type="button" className="ghost-btn" aria-label="Cancel run"
              onClick={() => void rest(`/runs/${r.id}/cancel`, { method: "POST", body: "{}" })}>
              Cancel
            </button>
          ) : null}
        </div>
      ))}
    </section>
  );
}

export function ArtifactsPanel({ rest, conversationId }: { rest: RestFn; conversationId: string }) {
  const artifacts = usePoll(async () => {
    const r = await rest("/artifacts");
    return r.ok ? items(await r.json())
      .filter((a) => !a.conversation_id || a.conversation_id === conversationId)
      .slice(0, 8) : [];
  }, [rest, conversationId]);
  if (!artifacts?.length) return null;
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
  return (
    <section className="card" aria-label="Artifacts">
      <h2>Artifacts</h2>
      {artifacts.map((a) => (
        <div key={a.id} className="rx-panel-row">
          <span><Paperclip size={12} aria-hidden /> {a.name ?? a.id.slice(0, 8)}
            <span className="muted"> · {a.byte_size ?? 0} B</span></span>
          <button type="button" className="ghost-btn" onClick={() => void download(a)}
            aria-label={`Download ${a.name ?? "artifact"}`}>Download</button>
        </div>
      ))}
    </section>
  );
}

// ---------- ACP session/update -> elements (docs/ASSISTANT-UI-ELEMENTS.md) ----------

/** Folded ACP state from AG-UI STATE_SNAPSHOT/STATE_DELTA (/acp). */
export function useAcpState(): any {
  const state = useAgUiState<any>();
  return state?.acp ?? undefined;
}
export function usePlanState(): any[] {
  const state = useAgUiState<any>();
  return Array.isArray(state?.plan) ? state.plan : [];
}

/** plan -> AgentPlan/TodoList with per-step states. */
export function PlanList() {
  const plan = usePlanState();
  if (!plan.length) return null;
  const done = plan.filter((e) => e.status === "completed").length;
  return (
    <section className="rx-plan" aria-label="Agent plan">
      <div className="rx-plan-head">
        <ListTodo size={14} aria-hidden /> Plan
        <span className="muted">{done}/{plan.length}</span>
      </div>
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
            </span>
            {e.priority && e.priority !== "medium"
              ? <span className="rx-tool-chip">{e.priority}</span> : null}
          </li>
        ))}
      </ol>
    </section>
  );
}

/** subagent_update -> SubagentList/TaskCard, nested under the thread. */
export function SubagentList() {
  const acp = useAcpState();
  const map: Record<string, any> = { ...(acp?.subagents ?? {}) };
  const latest = acp?.subagentUpdate;
  if (latest?.sessionId) {
    map[latest.sessionId] = { ...(map[latest.sessionId] ?? {}), ...latest };
  }
  const subs = Object.values(map);
  if (!subs.length) return null;
  return (
    <section className="rx-subagents" aria-label="Subagents">
      {subs.map((sub: any) => (
        <div key={sub.sessionId} className="rx-subagent-card">
          <Bot size={14} aria-hidden />
          <span className="rx-subagent-title">{sub.title ?? sub.sessionId}</span>
          {sub.description ? <span className="muted">{sub.description}</span> : null}
          {sub.state?.status
            ? <span className="rx-status-chip">{String(sub.state.status)}</span> : null}
        </div>
      ))}
    </section>
  );
}

/** notice/compaction -> Callout/Toast outside the message flow.
 *  Only live deltas toast (they carry `key`); snapshot notices don't. */
export function NoticeToasts() {
  const acp = useAcpState();
  const notice = acp?.notice;
  const compaction = acp?.compaction;
  const [dismissed, setDismissed] = useState<string>("");
  const key = notice?.key ?? "";
  useEffect(() => {
    if (!key) return;
    const t = setTimeout(() => setDismissed(key), 9000);
    return () => clearTimeout(t);
  }, [key]);
  const showNotice = notice?.title && key && dismissed !== key;
  const showCompaction = compaction
    && ["in_progress", "completed", "failed"].includes(compaction.status);
  if (!showNotice && !showCompaction) return null;
  return (
    <div className="rx-toasts" aria-live="polite">
      {showNotice ? (
        <div className={`rx-toast rx-toast-${notice.severity ?? "info"}`} role="status">
          {notice.severity === "warning" || notice.severity === "error"
            ? <AlertTriangle size={15} aria-hidden />
            : <Info size={15} aria-hidden />}
          <span>
            <strong>{notice.title}</strong>
            {notice.description ? <span className="muted"> {notice.description}</span> : null}
          </span>
          <button type="button" className="rx-toast-close" aria-label="Dismiss notice"
            onClick={() => setDismissed(key)}><X size={13} /></button>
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

/** current_mode_update/config_option_update -> Selects in composer bar. */
export function ModeConfigSelects({ seed, onSetMode, onSetConfig }: {
  seed?: any;
  onSetMode: (modeId: string) => void;
  onSetConfig: (configId: string, value: any) => void;
}) {
  const live = useAcpState();
  const acp = { ...(seed ?? {}), ...(live ?? {}) };
  const modes: any[] = Array.isArray(acp.modes) ? acp.modes : [];
  const configs: any[] = Array.isArray(acp.configOptions) ? acp.configOptions : [];
  if (!modes.length && !configs.length && !acp.currentModeId) return null;
  return (
    <span className="rx-mode-selects">
      {modes.length ? (
        <select className="rx-mode-select" aria-label="Agent mode" title="Agent mode"
          value={acp.currentModeId ?? modes[0]?.id}
          onChange={(e) => onSetMode(e.target.value)}>
          {modes.map((m) => (
            <option key={m.id} value={m.id} title={m.description}>{m.name ?? m.id}</option>
          ))}
        </select>
      ) : acp.currentModeId ? (
        <span className="rx-mode-chip" title="Agent mode">{acp.currentModeId}</span>
      ) : null}
      {configs.map((opt) => {
        const kind = opt.kind ?? {};
        const options = kind.options ?? opt.options ?? [];
        const current = kind.currentValue ?? opt.currentValue;
        if (kind.type === "boolean" || typeof current === "boolean") {
          return (
            <label key={opt.id} className="rx-mode-chip" title={opt.description}>
              <input type="checkbox" aria-label={opt.name ?? opt.id}
                checked={!!current}
                onChange={(e) => onSetConfig(opt.id, e.target.checked)} />
              {opt.name ?? opt.id}
            </label>
          );
        }
        if (!options.length) return null;
        const flat = options.flatMap((o: any) =>
          Array.isArray(o.options) ? o.options : [o]);
        return (
          <select key={opt.id} className="rx-mode-select"
            aria-label={opt.name ?? opt.id} title={opt.description ?? opt.name}
            value={current ?? flat[0]?.value}
            onChange={(e) => onSetConfig(opt.id, e.target.value)}>
            {flat.map((o: any) => (
              <option key={o.value} value={o.value} title={o.description}>
                {o.name ?? o.value}
              </option>
            ))}
          </select>
        );
      })}
    </span>
  );
}
