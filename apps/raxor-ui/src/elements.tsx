import React, { useEffect, useRef, useState } from "react";
import { Paperclip, ThumbsDown } from "lucide-react";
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
  const chars = useAuiState((s: any) => {
    let n = String(s.thread?.composer?.text ?? "").length;
    for (const m of s.thread?.messages ?? []) {
      for (const p of m?.content ?? []) if (p?.type === "text") n += String(p.text ?? "").length;
    }
    return n;
  });
  const tokens = Math.round(chars / 4);
  const limit = 128_000; // display scale only; ACP agents own the real window
  const frac = Math.min(1, tokens / limit);
  const r = 9, c = 2 * Math.PI * r;
  return (
    <span className="rx-context-ring" role="img"
      aria-label={`Context approximately ${tokens} tokens`}
      title={`~${tokens.toLocaleString()} tokens in thread (estimate; agent owns the real context window)`}>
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
