import React, { useEffect, useMemo, useState } from "react";
import { SectionTitle } from "./info.js";
import {
  ApprovalNote, ReasoningText, ToolTimelineStep, formatElapsed,
  type RestFn,
} from "./elements.js";
import { ArtifactCard } from "./agents.js";
import { CodeBlock, guessCodeLanguage } from "./highlight.js";

/**
 * Wave D observability: D1 trace waterfall + D2 run inspector /
 * replay, derived from the persisted workflow_events log (no
 * tracing dependency). Replay is read-only reconstruction from
 * events — it never re-executes tools or gates.
 */
const items = (d: any): any[] => (Array.isArray(d) ? d : (d?.items ?? []));

export interface RunEvent {
  seq: number; kind: string; type: string; payload: any; at: number;
}
export function parseRunEvent(row: any): RunEvent {
  const payload = typeof row?.payload_json === "string"
    ? (() => { try { return JSON.parse(row.payload_json); } catch { return {}; } })()
    : row?.payload_json ?? row?.payload ?? {};
  return {
    seq: Number(row?.sequence ?? row?.seq ?? 0),
    kind: String(row?.kind ?? payload?.type ?? ""),
    type: String(payload?.type ?? row?.kind ?? ""),
    payload,
    at: Date.parse(row?.created_at ?? "") || 0,
  };
}

export type SpanKind =
  | "run" | "reasoning" | "text" | "tool" | "approval-wait"
  | "elicitation-wait" | "subagent" | "error";
export interface TraceSpan {
  id: string; label: string; kind: SpanKind;
  startMs: number; endMs: number; durationMs: number;
  status: "done" | "failed" | "waiting" | "active";
}

/** Per-run spans from persisted events + approval rows. Approval
 *  wait is its own span kind (human time, not agent time). */
export function buildTraceSpans(
  rawEvents: any[], approvals: any[] = [], run?: any,
): TraceSpan[] {
  const events = rawEvents.map(parseRunEvent)
    .sort((a, b) => a.seq - b.seq);
  if (!events.length && !run) return [];
  const t0 = Date.parse(run?.started_at ?? run?.created_at ?? "")
    || events[0]?.at || 0;
  const rel = (at: number) => Math.max(0, at - t0);
  const spans: TraceSpan[] = [];
  const open = new Map<string, { label: string; kind: SpanKind; start: number }>();
  const close = (key: string, at: number, status: TraceSpan["status"] = "done") => {
    const o = open.get(key);
    if (!o) return;
    open.delete(key);
    spans.push({
      id: key, label: o.label, kind: o.kind,
      startMs: rel(o.start), endMs: rel(at),
      durationMs: Math.max(0, at - o.start), status,
    });
  };
  let runEnd = events[events.length - 1]?.at ?? t0;
  let runStatus: TraceSpan["status"] = "done";
  for (const ev of events) {
    const p = ev.payload;
    switch (ev.type) {
      case "REASONING_START": case "REASONING_MESSAGE_START":
        open.set("reasoning", { label: "Reasoning", kind: "reasoning", start: ev.at });
        break;
      case "REASONING_END": case "REASONING_MESSAGE_END":
        close("reasoning", ev.at);
        break;
      case "TEXT_MESSAGE_START":
        open.set("text", { label: "Assistant text", kind: "text", start: ev.at });
        break;
      case "TEXT_MESSAGE_END":
        close("text", ev.at);
        break;
      case "TOOL_CALL_START":
        open.set(`tool:${p.toolCallId}`, {
          label: p.toolCallName ?? p.toolCallId ?? "Tool call",
          kind: "tool", start: ev.at,
        });
        break;
      case "TOOL_CALL_RESULT": {
        const key = `tool:${p.toolCallId}`;
        // Tool title arrives in args; keep the start label.
        close(key, ev.at,
          /error|failed/i.test(String(p.content ?? "")) && p.isError
            ? "failed" : "done");
        break;
      }
      case "CUSTOM":
        if (p.name === "raxor.approval.requested") {
          open.set(`approval:${p.value?.approvalId}`, {
            label: `Approval wait · ${p.value?.capability ?? "tool"}`,
            kind: "approval-wait", start: ev.at,
          });
        } else if (p.name === "raxor.approval.decided") {
          close(`approval:${p.value?.approvalId}`, ev.at);
        } else if (p.name === "raxor.elicitation.requested") {
          open.set(`elicitation:${p.value?.elicitationId ?? ev.seq}`, {
            label: "Question wait", kind: "elicitation-wait", start: ev.at,
          });
        }
        break;
      case "STATE_DELTA": {
        const delta = Array.isArray(p.delta) ? p.delta[0] : null;
        if (delta?.path === "/acp/subagentUpdate") {
          const sub = delta.value ?? {};
          const key = `subagent:${sub.sessionId ?? "sub"}`;
          if (!open.has(key)) {
            open.set(key, {
              label: `Subagent · ${sub.title ?? sub.sessionId ?? ""}`,
              kind: "subagent", start: ev.at,
            });
          }
          if (["done", "completed", "complete", "failed", "error"]
              .includes(String(sub.state?.status ?? ""))) {
            close(key, ev.at,
              ["failed", "error"].includes(String(sub.state?.status))
                ? "failed" : "done");
          }
        }
        break;
      }
      case "RUN_ERROR":
        runStatus = "failed"; runEnd = ev.at;
        spans.push({
          id: `error:${ev.seq}`, label: `Error · ${p.message ?? ""}`.slice(0, 80),
          kind: "error", startMs: rel(ev.at), endMs: rel(ev.at),
          durationMs: 0, status: "failed",
        });
        break;
      case "RUN_FINISHED":
        runEnd = ev.at;
        if (p.outcome?.type === "interrupt") runStatus = "waiting";
        break;
      default:
        break;
    }
  }
  // Approval rows give the true human wait even when the decision
  // landed in a continuation run.
  for (const a of approvals) {
    if (run?.id && a.run_id && a.run_id !== run.id) continue;
    const key = `approval:${a.id}`;
    const created = Date.parse(a.created_at ?? "");
    const decided = Date.parse(a.decided_at ?? "");
    if (!Number.isFinite(created)) continue;
    if (open.has(key) && Number.isFinite(decided)) {
      close(key, decided);
    } else if (!spans.some((s) => s.id === key) && !open.has(key)) {
      const end = Number.isFinite(decided) ? decided : runEnd;
      spans.push({
        id: key, label: `Approval wait · ${a.capability ?? "tool"}`,
        kind: "approval-wait", startMs: rel(created), endMs: rel(end),
        durationMs: Math.max(0, end - created),
        status: Number.isFinite(decided) ? "done" : "waiting",
      });
    }
  }
  for (const [key, o] of open) {
    spans.push({
      id: key, label: o.label, kind: o.kind,
      startMs: rel(o.start), endMs: rel(runEnd),
      durationMs: Math.max(0, runEnd - o.start),
      status: o.kind === "approval-wait" || o.kind === "elicitation-wait"
        ? "waiting" : "active",
    });
  }
  const runSpan: TraceSpan = {
    id: "run", label: `Run ${run?.status ?? ""}`.trim(), kind: "run",
    startMs: 0, endMs: rel(runEnd), durationMs: Math.max(0, runEnd - t0),
    status: runStatus,
  };
  return [runSpan, ...spans.sort((a, b) =>
    a.startMs - b.startMs || a.endMs - b.endMs)];
}

/** D2 replay: reconstruct message parts from events up to a
 *  sequence cursor. Pure; rendering reuses chat elements. */
export function replayEvents(rawEvents: any[], uptoSeq = Infinity): any[] {
  const events = rawEvents.map(parseRunEvent)
    .filter((e) => e.seq <= uptoSeq)
    .sort((a, b) => a.seq - b.seq);
  const parts: any[] = [];
  const toolIndex = new Map<string, number>();
  const appendText = (type: string, delta: string) => {
    const last = parts[parts.length - 1];
    if (last?.type === type) last.text += delta;
    else parts.push({ type, text: delta });
  };
  for (const ev of events) {
    const p = ev.payload;
    if (ev.type === "TEXT_MESSAGE_CONTENT" && p.delta) {
      appendText("text", String(p.delta));
    } else if (ev.type === "REASONING_MESSAGE_CONTENT" && p.delta) {
      appendText("reasoning", String(p.delta));
    } else if (ev.type === "TOOL_CALL_START") {
      toolIndex.set(p.toolCallId, parts.length);
      parts.push({
        type: "tool-call", toolCallId: p.toolCallId,
        toolName: p.toolCallName ?? "tool", args: {},
      });
    } else if (ev.type === "TOOL_CALL_ARGS") {
      const i = toolIndex.get(p.toolCallId);
      if (i != null) {
        try { parts[i].args = JSON.parse(p.delta); }
        catch { parts[i].argsText = String(p.delta ?? ""); }
      }
    } else if (ev.type === "TOOL_CALL_RESULT") {
      const i = toolIndex.get(p.toolCallId);
      if (i != null) {
        parts[i].result = p.content;
        if (p.isError) parts[i].isError = true;
      }
    } else if (ev.type === "CUSTOM" && p.name) {
      parts.push({ type: "data", name: p.name, data: p.value });
    }
  }
  return parts;
}

export function TraceWaterfall({ spans }: { spans: TraceSpan[] }) {
  const total = Math.max(1, ...spans.map((s) => s.endMs));
  if (!spans.length) return <p className="hint">No trace events yet.</p>;
  return (
    <div className="rx-trace" data-slot="trace-waterfall"
      aria-label="Run trace waterfall">
      {spans.map((s) => (
        <div key={s.id} className="rx-trace-row"
          data-span-kind={s.kind} data-span-status={s.status}>
          <span className="rx-trace-label" title={s.label}>{s.label}</span>
          <span className="rx-trace-track">
            <i className={`rx-trace-bar rx-trace-${s.kind}`}
              style={{
                left: `${(s.startMs / total) * 100}%`,
                width: `${Math.max(1.5, (s.durationMs / total) * 100)}%`,
              }} />
          </span>
          <span className="rx-trace-duration">{formatElapsed(s.durationMs)}</span>
        </div>
      ))}
    </div>
  );
}

function ReplayPart({ part }: { part: any }) {
  if (part.type === "text") return <div className="rx-replay-text">{part.text}</div>;
  if (part.type === "reasoning") {
    return (
      <details className="rx-reasoning-group">
        <summary>Reasoning</summary>
        <ReasoningText text={part.text} />
      </details>
    );
  }
  if (part.type === "tool-call") return <ToolTimelineStep {...part} />;
  if (part.type === "data" && String(part.name).startsWith("raxor.approval.")) {
    return <ApprovalNote name={part.name} data={part.data} />;
  }
  if (part.type === "data" && part.name === "raxor.artifact") {
    return <ArtifactCard data={part.data} />;
  }
  return null;
}

/** D1+D2: inspect one run — waterfall, read-only replay with an
 *  event cursor, and the persisted event log. */
export function RunInspector({ rest, run, conversationId }: {
  rest: RestFn; run: any; conversationId: string;
}) {
  const [events, setEvents] = useState<any[]>([]);
  const [approvals, setApprovals] = useState<any[]>([]);
  const [cursor, setCursor] = useState<number>(Infinity);
  const [error, setError] = useState("");
  useEffect(() => {
    let live = true;
    void (async () => {
      try {
        const [er, ar] = await Promise.all([
          rest(`/runs/${run.id}/events`),
          rest(`/approvals?conversation_id=${encodeURIComponent(conversationId)}`),
        ]);
        if (!live) return;
        if (er.ok) setEvents(items(await er.json()));
        else setError(`events fetch failed (${er.status})`);
        if (ar.ok) setApprovals(items(await ar.json()));
      } catch (e: any) {
        if (live) setError(e?.message ?? String(e));
      }
    })();
    return () => { live = false; };
  }, [rest, run.id, conversationId]);
  const spans = useMemo(
    () => buildTraceSpans(events, approvals, run), [events, approvals, run]);
  const parsed = useMemo(
    () => events.map(parseRunEvent).sort((a, b) => a.seq - b.seq), [events]);
  const maxSeq = parsed[parsed.length - 1]?.seq ?? 0;
  const effectiveCursor = Math.min(cursor, maxSeq || Infinity);
  const replayParts = useMemo(
    () => replayEvents(events, effectiveCursor), [events, effectiveCursor]);
  return (
    <div className="rx-run-inspector" data-slot="run-inspector"
      aria-label={`Run inspector ${run.id?.slice(0, 8) ?? ""}`}>
      {error ? <p className="rx-error" role="alert">{error}</p> : null}
      <div className="rx-inspector-head">
        <strong>Trace</strong>
        <span className="muted">{run.status} · {parsed.length} events</span>
      </div>
      <TraceWaterfall spans={spans} />
      <div className="rx-inspector-head">
        <strong>Replay</strong>
        <span className="muted">read-only · event {effectiveCursor === Infinity ? maxSeq : effectiveCursor}/{maxSeq}</span>
      </div>
      <input type="range" aria-label="Replay event cursor"
        min={0} max={maxSeq} value={effectiveCursor === Infinity ? maxSeq : effectiveCursor}
        onChange={(e) => setCursor(Number(e.target.value))} />
      <div className="rx-replay" data-slot="run-replay"
        aria-label="Replayed run (read-only)">
        {replayParts.length
          ? replayParts.map((part, i) => <ReplayPart key={i} part={part} />)
          : <p className="hint">No replayable parts at this cursor.</p>}
      </div>
      <details className="rx-event-log">
        <summary>Event log · {parsed.length}</summary>
        <ol>
          {parsed.map((ev) => (
            <li key={ev.seq}>
              <code>#{ev.seq} {ev.type}</code>
              <span className="muted">
                {ev.at ? new Date(ev.at).toLocaleTimeString() : ""}
              </span>
              <details>
                <summary>payload</summary>
                <CodeBlock
                  code={JSON.stringify(ev.payload, null, 2)}
                  language={guessCodeLanguage(JSON.stringify(ev.payload))} />
              </details>
            </li>
          ))}
        </ol>
      </details>
    </div>
  );
}

/** D3: effects/leases ops panel. Unknown effects get operator
 *  resolution (exactly once server-side, audited); leases listed
 *  with owner/expiry/fencing and release. */
export function EffectsLeasesPanel({ rest }: { rest: RestFn }) {
  const [effects, setEffects] = useState<any[]>([]);
  const [leases, setLeases] = useState<any[]>([]);
  const [note, setNote] = useState("");
  const [error, setError] = useState("");
  const [busyId, setBusyId] = useState("");
  const refresh = React.useCallback(async () => {
    try {
      const [er, lr] = await Promise.all([
        rest("/workflow-effects"), rest("/workflow-leases"),
      ]);
      if (er.ok) setEffects(items(await er.json()));
      if (lr.ok) setLeases(items(await lr.json()));
    } catch { /* keep last */ }
  }, [rest]);
  useEffect(() => {
    void refresh();
    const t = setInterval(() => void refresh(), 5000);
    return () => clearInterval(t);
  }, [refresh]);
  const resolve = async (id: string, resolution: string) => {
    setBusyId(id); setError("");
    try {
      const r = await rest(`/workflow-effects/${id}/resolve`, {
        method: "POST",
        body: JSON.stringify({
          resolution, note: note || undefined, decided_by: "operator",
          idempotency_key: `ui-${id}-${resolution}`,
        }),
      });
      if (!r.ok) {
        const body = await r.json().catch(() => ({}));
        setError(body.error ?? `resolve failed (${r.status})`);
      }
      await refresh();
    } finally { setBusyId(""); }
  };
  const release = async (lease: any) => {
    setBusyId(lease.id); setError("");
    try {
      const r = await rest(`/workflow-leases/${lease.id}/release`, {
        method: "POST",
        body: JSON.stringify({ owner_id: lease.owner_id }),
      });
      if (!r.ok) setError(`release failed (${r.status})`);
      await refresh();
    } finally { setBusyId(""); }
  };
  return (
    <div className="rx-dialog-content rx-ops-panel" aria-label="Effects and leases">
      <SectionTitle title="Effects & leases" info={<>
        Every live workflow transition records an <strong>effect</strong>{" "}
        (intent before the handler runs, then succeeded / failed /
        unknown) and a <strong>lease</strong> (which worker owns the
        claimed tokens, with a fencing epoch). Run any workflow —
        e.g. Run workflow → Latest file · first row → Run, or{" "}
        <code>/r[Latest file · first row]</code> in chat — then reopen
        this panel. Dry runs record leases only; mocked steps are not
        real effects.
      </>} />
      <div className="rx-inspector-head"><strong>Effects</strong>
        <span className="muted">{effects.length} recorded</span></div>
      <label className="field">
        <span>Resolution note</span>
        <input aria-label="Resolution note" value={note}
          onChange={(e) => setNote(e.target.value)}
          placeholder="why — audited with the resolution" />
      </label>
      {effects.length ? effects.map((e) => (
        <div key={e.id} className="rx-queue-row" data-slot="effect-row"
          data-status={e.status}>
          <div className="rx-queue-head">
            <code title={e.idempotency_key}>
              {e.transition_id ?? e.idempotency_key}
            </code>
            <span className={`rx-status-chip rx-status-${e.status}`}>{e.status}</span>
          </div>
          <div className="muted">
            {e.intent_json?.handler_key ?? "handler unknown"}
            {e.intent_json?.effect_class
              ? ` · ${e.intent_json.effect_class}` : ""}
            {` · attempt ${e.attempt ?? 1}`}
            {e.run_id ? ` · run ${String(e.run_id).slice(0, 8)}…` : ""}
          </div>
          {e.status === "unknown" && e.run_id ? (
            <p className="hint" role="alert">
              Unknown effect on a parked workflow run — resolve it in
              Run workflow → Run details (Mark failed / Retry, with a
              resolution note) so the run resumes. Resolving only the
              ledger row here would leave the run parked.
            </p>
          ) : e.status === "unknown" ? (
            <div className="rx-approval-actions">
              <span className="muted">Operator resolution:</span>
              <button disabled={busyId === e.id}
                onClick={() => void resolve(e.id, "succeeded")}>
                Mark succeeded</button>
              <button className="rx-danger" disabled={busyId === e.id}
                onClick={() => void resolve(e.id, "failed")}>
                Mark failed</button>
            </div>
          ) : e.resolved_by ? (
            <div className="muted">
              resolved by {e.resolved_by}
              {e.resolution_note ? ` · ${e.resolution_note}` : ""}
            </div>
          ) : null}
        </div>
      )) : <p className="hint">
        No workflow effects recorded yet — run a workflow (above) and
        each transition will appear here as succeeded, failed, or
        unknown.
      </p>}
      <div className="rx-inspector-head"><strong>Leases</strong>
        <span className="muted">{leases.length} recorded</span></div>
      {leases.length ? leases.map((l) => (
        <div key={l.id} className="rx-queue-row" data-slot="lease-row"
          data-status={l.status}>
          <div className="rx-queue-head">
            <code title={l.token_id}>
              {String(l.token_id ?? "").split(":").slice(1).join(":")
                || l.token_id} · {l.transition_id}
            </code>
            <span className={`rx-status-chip rx-status-${l.status}`}>{l.status}</span>
          </div>
          <div className="muted">
            owner {l.owner_id} · fencing {l.fencing_epoch}
            {" "}· expires {String(l.lease_expires_at ?? "").slice(0, 19).replace("T", " ")}
          </div>
          {l.status === "active" ? (
            <div className="rx-approval-actions">
              <button disabled={busyId === l.id}
                onClick={() => void release(l)}>Release lease</button>
            </div>
          ) : null}
        </div>
      )) : <p className="hint">
        No workflow leases recorded yet — a lease appears (active,
        then released) for every claimed workflow transition.
      </p>}
      {error ? <p className="rx-error" role="alert">{error}</p> : null}
    </div>
  );
}

/** Task-metrics rollup (leaf -> workflow -> conversation ->
 *  goal) + Beta/UCB provider stats. Unknown stays "—", never 0;
 *  coverage counts say how many leaves reported each field. */
export function formatRollupLine(r: any): string {
  const num = (v: any) => (v == null ? "—" : String(v));
  const cost = Object.entries(r?.cost_by_currency ?? {})
    .map(([c, v]) => `${c} ${Number(v).toFixed(4)}`).join(", ") || "—";
  const quota = Object.entries(r?.quota_used_by_unit ?? {})
    .map(([u, v]) => `${v} ${u}`).join(", ") || "—";
  return [
    `${r?.leaves ?? 0} leaves (${r?.completed ?? 0} ok / ${r?.failed ?? 0} failed)`,
    `duration ${r?.duration_ms == null ? "—" : formatElapsed(r.duration_ms)} (${r?.duration_reported ?? 0} reported)`,
    `tokens in ${num(r?.input_tokens)} / out ${num(r?.output_tokens)} (${r?.tokens_reported ?? 0} reported)`,
    `cost ${cost}`, `quota ${quota}`,
    `quality ${r?.quality_mean == null ? "—" : Number(r.quality_mean).toFixed(2)} (${r?.quality_reported ?? 0} reported)`,
    `QA ${r?.qa_passed ?? 0}✓/${r?.qa_failed ?? 0}✗`,
    `retries ${r?.retries ?? 0} · errors ${r?.errors ?? 0}`,
    `cpu ${r?.cpu_ms == null ? "—" : formatElapsed(r.cpu_ms)} · peak RSS ${num(r?.peak_rss_bytes)}`,
  ].join(" · ");
}

export function TaskMetricsPanel({ rest, conversationId }: {
  rest: RestFn; conversationId?: string;
}) {
  const [data, setData] = useState<any>(null);
  const [scope, setScope] = useState<"conversation" | "all">(
    conversationId ? "conversation" : "all");
  const [error, setError] = useState("");
  useEffect(() => {
    let live = true;
    const load = async () => {
      try {
        const q = scope === "conversation" && conversationId
          ? `?conversation_id=${encodeURIComponent(conversationId)}` : "";
        const r = await rest(`/task-metrics${q}`);
        if (!live) return;
        if (r.ok) { setData(await r.json()); setError(""); }
        else setError(`task metrics fetch failed (${r.status})`);
      } catch (e: any) { if (live) setError(e?.message ?? String(e)); }
    };
    void load();
    const t = setInterval(() => void load(), 5000);
    return () => { live = false; clearInterval(t); };
  }, [rest, scope, conversationId]);
  const rollup = data?.rollup;
  const section = (title: string, rows: any[] | undefined) => (
    <>
      <div className="rx-inspector-head"><strong>{title}</strong>
        <span className="muted">{rows?.length ?? 0}</span></div>
      {rows?.length ? rows.map((r: any) => (
        <div key={`${r.level}:${r.key}`} className="rx-queue-row"
          data-slot="metric-rollup" data-level={r.level}>
          <div className="rx-queue-head"><code>{String(r.key).slice(0, 40)}</code></div>
          <div className="muted">{formatRollupLine(r)}</div>
          <div className="muted">
            providers {Object.entries(r.providers ?? {})
              .map(([p, n]) => `${p}×${n}`).join(", ") || "—"}
            {" · "}kinds {Object.entries(r.task_kinds ?? {})
              .map(([p, n]) => `${p}×${n}`).join(", ") || "—"}
            {" · "}models {Object.entries(r.models ?? {})
              .map(([p, n]) => `${p}×${n}`).join(", ") || "—"}
          </div>
        </div>
      )) : <p className="hint">None recorded yet.</p>}
    </>
  );
  return (
    <div data-slot="task-metrics-panel" aria-label="Task metrics rollup">
      <div className="rx-inspector-head">
        <strong>Task metrics</strong>
        <span className="muted">leaf → workflow → conversation → goal</span>
        {conversationId ? (
          <button onClick={() =>
            setScope(scope === "conversation" ? "all" : "conversation")}>
            {scope === "conversation" ? "Show all" : "This conversation"}
          </button>
        ) : null}
      </div>
      {error ? <p className="rx-error" role="alert">{error}</p> : null}
      {rollup ? (
        <>
          <p className="muted" data-slot="metric-total">
            Total: {formatRollupLine(rollup.total)}
            {data.truncated ? " (truncated at 10000 leaves)" : ""}
          </p>
          {section("By workflow", rollup.by_workflow)}
          {section("By conversation", rollup.by_conversation)}
          {section("By goal", rollup.by_goal)}
          {section("By task kind", rollup.by_task_kind)}
          {section("By provider", rollup.by_provider)}
          {section("By bucket", rollup.by_bucket)}
          <div className="rx-inspector-head"><strong>Provider stats (Beta/UCB)</strong>
            <span className="muted">{data.provider_stats?.length ?? 0}</span></div>
          {data.provider_stats?.length ? data.provider_stats.map((s: any) => (
            <div key={`${s.task_kind}:${s.provider_id}`} className="rx-queue-row"
              data-slot="provider-stats">
              <div className="rx-queue-head">
                <code>{s.task_kind} · {s.provider_id}</code>
                <span className="muted">UCB {Number(s.ucb).toFixed(3)}</span>
              </div>
              <div className="muted">
                β mean {Number(s.beta_mean).toFixed(3)} · samples {s.samples}
                {" "}({s.successes} ok / {s.failures} failed) · mean duration{" "}
                {s.mean_duration_ms == null ? "—" : formatElapsed(s.mean_duration_ms)}
                {" "}· quality {s.mean_quality == null ? "—" : Number(s.mean_quality).toFixed(2)}
                {" "}· quota used {s.quota_used} · retries {s.retries} · errors {s.errors}
              </div>
            </div>
          )) : <p className="hint">
            No provider evidence yet — stats appear after leaf tasks complete.
          </p>}
        </>
      ) : !error ? <p className="hint">Loading task metrics…</p> : null}
    </div>
  );
}

export function Sparkline({ points }: { points: any[] }) {
  const vals = (points ?? []).map((p) => p.duration_ms)
    .filter((v) => v != null) as number[];
  if (vals.length < 2) return <span className="muted">sparkline —</span>;
  const max = Math.max(...vals), min = Math.min(...vals);
  const pts = vals.map((v, i) =>
    `${(i / (vals.length - 1)) * 120},${28 - ((v - min) / Math.max(1, max - min)) * 24}`).join(" ");
  return (
    <svg data-slot="sparkline" width="120" height="32" aria-label="latency sparkline">
      <polyline points={pts} fill="none" stroke="currentColor" strokeWidth="1.5" />
    </svg>
  );
}

/** Owner assignment table: taxonomy bucket -> assignment
 *  (transport ACP/local + agent/model + effort + context)
 *  with metrics evidence. Only discovered installed +
 *  enabled + healthy targets are assignable (select, drag,
 *  pin); the preset catalog is listed separately and is NOT
 *  assignable until installed (e.g. kilo via npx when only
 *  opencode+copilot are installed). Historical provider
 *  stats for unavailable targets stay visible as evidence
 *  but cannot be pinned. Unknown renders "—"/"unknown",
 *  never invented. */
export function AssignmentTablePanel({ rest }: { rest: RestFn }) {
  const [data, setData] = useState<any>(null);
  const [error, setError] = useState("");
  const [choice, setChoice] = useState<Record<string, string>>({});
  const [expanded, setExpanded] = useState<Record<string, boolean>>({});
  const load = async () => {
    try {
      const r = await rest(`/routing-policy`);
      if (r.ok) { setData(await r.json()); setError(""); }
      else setError(`routing policy fetch failed (${r.status})`);
    } catch (e: any) { setError(e?.message ?? String(e)); }
  };
  useEffect(() => { void load(); }, [rest]);
  const act = async (body: any) => {
    const r = await rest(`/routing-policy/actions`, {
      method: "POST", headers: { "content-type": "application/json" },
      body: JSON.stringify(body),
    });
    if (r.ok) { setData(await r.json()); setError(""); }
    else {
      const detail = await r.json().catch(() => null);
      setError(`assignment edit failed (${r.status})${detail?.error ? `: ${detail.error}` : ""}`);
    }
  };
  const assignable: any[] = (data?.assignable ?? data?.discovered ?? [])
    .filter((p: any) => p.assignable !== false);
  const catalog: any[] = data?.preset_catalog ?? [];
  const byKey = new Map(assignable.map((p: any) => [p.assignment_key, p]));
  const label = (p: any) =>
    `${p.transport} · ${p.provider_id} · ${p.model ?? "model unknown"} · effort ${p.effort ?? "unknown"} · ctx ${p.context_tokens ?? p.max_context_tokens ?? "unknown"}`;
  const pin = (a: any, assignmentKey: string) => {
    // Exact assignable entry, or the current assignable entry a
    // historical stats key matches (unknown model/effort/ctx in
    // the historical key are wildcards).
    const entry = byKey.get(assignmentKey) ?? assignable.find((p: any) => {
      const m = /^([^/]+)\/([^|]+)\|model:([^|]+)\|effort:([^|]+)\|ctx:(.+)$/
        .exec(assignmentKey);
      if (!m) return false;
      const [, transport, provider, model, effort, ctx] = m;
      return p.transport === transport && p.provider_id === provider
        && (model === "unknown" || p.model === model)
        && (effort === "unknown" || p.effort === effort)
        && (ctx === "unknown" || String(p.context_tokens) === ctx);
    });
    if (!entry) return; // unavailable targets are never pinned
    void act({
      action: "pin", bucket_key: a.bucket_key,
      dimensions: a.dimensions,
      target: entry.transport,
      provider_id: entry.provider_id,
      assignment_key: entry.assignment_key,
    });
  };
  const num = (v: any, digits = 2) =>
    v == null ? "—" : Number(v).toFixed(digits);
  const cost = (m: any) => {
    const entries = Object.entries(m?.cost_by_currency ?? {});
    return entries.length
      ? entries.map(([c, v]) => `${c} ${Number(v).toFixed(4)}`).join(", ")
      : "—";
  };
  return (
    <div data-slot="assignment-table-panel" aria-label="Task assignment table"
      style={{ overflowX: "auto", fontSize: 12 }}>
      <div className="rx-inspector-head">
        <strong>Assignment table</strong>
        <span className="muted">
          taxonomy bucket → transport / agent / model / effort / context
        </span>
        <button onClick={() => void load()}>Refresh</button>
      </div>
      {error ? <p className="rx-error" role="alert">{error}</p> : null}
      <div className="rx-inspector-head">
        <strong>Assignable — installed + enabled + healthy only</strong>
        <span className="muted">{assignable.length}</span>
      </div>
      {assignable.length ? assignable.map((p: any) => (
        <div key={p.assignment_key}
          className="rx-queue-row" data-slot="assignable-provider"
          draggable
          onDragStart={(e) =>
            e.dataTransfer.setData("text/plain", p.assignment_key)}>
          <div className="rx-queue-head">
            <code>{label(p)}</code>
            <span className="muted">
              {p.source} · {p.health}
              {p.profile_id ? ` · profile ${p.profile_id}` : ""}
              {p.quality_tier ? ` · q ${p.quality_tier}` : ""}
              {p.throughput_tok_s != null
                ? ` · ${p.throughput_tok_s} tok/s` : " · throughput —"}
              {" · "}<code>{p.assignment_key}</code>
            </span>
            <button onClick={() => void act({
              action: "disable_provider",
              provider_id: p.provider_id,
              transport: p.transport,
            })}>Disable</button>
          </div>
        </div>
      )) : data ? (
        <p className="hint">
          No assignable targets discovered — install/enable an ACP CLI
          (opencode/copilot) or configure a local LLM profile.
        </p>
      ) : null}
      <div className="rx-inspector-head">
        <strong>Preset catalog — not assignable until installed</strong>
        <span className="muted">{catalog.length}</span>
      </div>
      <div data-slot="preset-catalog">
        {catalog.map((p: any) => (
          <div key={p.id} className="rx-queue-row"
            data-slot="preset-catalog-row" data-preset={p.id}
            data-assignable={p.assignable ? "true" : "false"}>
            <div className="rx-queue-head">
              <code>{p.id}</code>
              <span className="muted">
                {p.assignable ? "assignable" : "catalog only"} ·{" "}
                installed {p.installed ? "yes" : "no"} ·{" "}
                enabled {p.enabled ? "yes" : "no"} · {p.health}
                {p.package ? ` · package ${p.package}` : ` · ${p.command}`}
                {p.health_reason ? ` — ${p.health_reason}` : ""}
              </span>
            </div>
          </div>
        ))}
      </div>
      <div className="rx-inspector-head"><strong>Assignments</strong>
        <span className="muted">{data?.assignments?.length ?? 0}</span></div>
      {data?.assignments?.length ? (
        <table data-slot="assignment-table">
          <thead><tr>
            <th>Taxonomy</th><th>Assigned</th><th>Evidence</th>
            <th>Latency</th><th>Quality</th><th>Cost</th><th>Edit</th>
          </tr></thead>
          <tbody>
            {data.assignments.map((a: any) => {
              const d = a.dimensions ?? {};
              const pinned = a.rule_source === "user";
              const selected = choice[a.bucket_key]
                ?? (a.assignment_key && byKey.has(a.assignment_key)
                  ? a.assignment_key : assignable[0]?.assignment_key ?? "");
              return (
                <React.Fragment key={a.bucket_key}>
                <tr data-slot="assignment-row" data-bucket={a.bucket_key}
                  onDragOver={(e) => e.preventDefault()}
                  onDrop={(e) => {
                    const key = e.dataTransfer.getData("text/plain");
                    if (key) pin(a, key);
                  }}>
                  <td>
                    <button aria-label={`expand ${a.bucket_key}`}
                      onClick={() => setExpanded({
                        ...expanded, [a.bucket_key]: !expanded[a.bucket_key] })}>
                      {expanded[a.bucket_key] ? "▾" : "▸"}</button>{" "}
                    <code>{d.modality}/{d.operation}</code>
                    <div className="muted">
                      in {d.input_bucket} · ctx {d.context_bucket} · out{" "}
                      {d.output_bucket} · {d.language} · {d.domain} ·{" "}
                      {d.latency_tier} · q {d.quality_tier}
                    </div>
                  </td>
                  <td>
                    {a.assignment ? (
                      <>
                        <strong>{label(a.assignment)}</strong>
                        <div className="muted"><code>{a.assignment_key}</code></div>
                      </>
                    ) : (
                      <strong>{a.target} · unavailable</strong>
                    )}
                    <div className="muted">
                      {a.matched_rule ?? "—"} ({a.decided_by})
                      {pinned ? " · pinned" : ""}
                    </div>
                    {!a.assignment && a.reason ? (
                      <div className="muted">{a.reason}</div>
                    ) : null}
                  </td>
                  <td className="muted">
                    {a.evidence_samples == null
                      ? "no evidence yet"
                      : `${a.evidence_samples} samples (eff ${num(a.effective_samples, 1)}) · conf ${num(a.confidence, 3)}`}
                    <div>{a.metrics?.leaves ?? 0} leaves ·{" "}
                      {a.metrics?.completed ?? 0} ok / {a.metrics?.failed ?? 0} failed</div>
                  </td>
                  <td>{a.metrics?.mean_duration_ms == null
                    ? "—" : formatElapsed(a.metrics.mean_duration_ms)}</td>
                  <td>{num(a.metrics?.quality_mean)}</td>
                  <td>{cost(a.metrics)}</td>
                  <td>
                    <select aria-label={`provider for ${a.bucket_key}`}
                      value={selected}
                      onChange={(e) => setChoice({
                        ...choice, [a.bucket_key]: e.target.value })}>
                      {assignable.map((p: any) => (
                        <option key={p.assignment_key} value={p.assignment_key}>
                          {label(p)}
                        </option>
                      ))}
                    </select>
                    <button disabled={!selected}
                      onClick={() => pin(a, selected)}>Pin</button>
                    {pinned ? (
                      <button onClick={() => void act({
                        action: "unpin", bucket_key: a.bucket_key,
                      })}>Unpin</button>
                    ) : null}
                    {a.matched_rule && !pinned ? (
                      <button onClick={() => void act({
                        action: "disable_rule", rule_id: a.matched_rule,
                      })}>Disable rule</button>
                    ) : null}
                    <button onClick={() => void act({
                      action: "reset_learned", bucket_key: a.bucket_key,
                    })}>Reset learned</button>
                  </td>
                </tr>
                {expanded[a.bucket_key] ? (
                  <tr data-slot="assignment-detail"><td colSpan={7}>
                    <div>Latency <Sparkline points={a.sparkline ?? []} />
                      <span className="muted"> priority fallback:{" "}
                        {(a.priority_fallback ?? []).map((f: any) =>
                          `#${f.rank} ${f.transport}/${f.provider_id} effort ${f.effort ?? "unknown"} ctx ${f.context_tokens ?? "unknown"} (utility ${num(f.utility, 3)}${f.pareto_optimal ? ", Pareto" : ""}, conf ${num(f.confidence, 3)})`
                        ).join(" → ") || "—"}</span></div>
                    {(a.provider_stats ?? []).length ? (
                      <table data-slot="provider-model-table">
                        <thead><tr><th>Assignment</th><th>Samples</th>
                          <th>p50</th><th>p95</th><th>Throughput</th>
                          <th>Success</th><th>Quality</th><th>Task-specific</th>
                          <th>Cost</th><th>Utility</th><th>Conf</th><th></th>
                        </tr></thead>
                        <tbody>{a.provider_stats.map((s: any) => (
                          <tr key={s.assignment_key ?? `${s.provider_id}:${s.model ?? ""}`}
                            draggable={!!s.assignable}
                            data-slot="provider-model-row"
                            data-assignable={s.assignable ? "true" : "false"}
                            onDragStart={(e) => {
                              if (s.assignable) {
                                e.dataTransfer.setData(
                                  "text/plain", s.assignment_key);
                              }
                            }}>
                            <td><code>{label(s)}</code>
                              <div className="muted">#{s.priority_rank}
                                {s.pareto_optimal ? " · Pareto" : ""}
                                {s.assignable ? "" : " · unavailable (evidence only)"}</div>
                              <div className="muted"><code>{s.assignment_key}</code></div></td>
                            <td>{s.samples} (eff {num(s.effective_samples, 1)})</td>
                            <td>{s.latency_p50_ms == null ? "—" : formatElapsed(s.latency_p50_ms)}</td>
                            <td>{s.latency_p95_ms == null ? "—" : formatElapsed(s.latency_p95_ms)}</td>
                            <td>{s.throughput_tok_s != null ? `${num(s.throughput_tok_s, 1)} tok/s`
                              : s.throughput_chars_s != null ? `${num(s.throughput_chars_s, 0)} chars/s`
                              : s.throughput_audio_s != null ? `${num(s.throughput_audio_s)} audio-s/s` : "—"}</td>
                            <td>{num(s.success_rate)} · retry {num(s.retry_rate)}</td>
                            <td>{num(s.quality_mean)}</td>
                            <td>{num(s.task_specific_quality)}
                              <div className="muted">{Object.entries(s.task_specific ?? {})
                                .map(([k, v]) => `${k} ${num(v, 3)}`).join(", ") || "—"}</div></td>
                            <td>{num(s.mean_cost, 4)}</td>
                            <td>{num(s.utility, 3)}</td>
                            <td>{num(s.confidence, 3)}</td>
                            <td>{s.assignable ? (
                              <button onClick={() => pin(a, s.assignment_key)}>
                                Pin</button>
                            ) : <span className="muted">unavailable</span>}</td>
                          </tr>))}
                        </tbody>
                      </table>
                    ) : <p className="hint">No provider evidence for this bucket yet — drag an assignable target here or pin from the Edit column.</p>}
                  </td></tr>
                ) : null}
                </React.Fragment>
              );
            })}
          </tbody>
        </table>
      ) : !error ? <p className="hint">Loading assignments…</p> : null}
    </div>
  );
}
