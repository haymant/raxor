import React, { useCallback, useEffect, useRef, useState } from "react";
import { type RestFn } from "./elements.js";

/** Agent handoff card (HITL): package a task (kind + instructions
 *  + transcript/input) as a self-contained packet, copy it to any
 *  external agent (Muse, Copilot, a local model…), paste its
 *  result back with provenance, review the server validation
 *  preview, then accept or reject. Nothing is applied on paste —
 *  accept is the explicit human gate.
 *  Backend: POST/GET /handoffs, GET /handoffs/{id},
 *  GET /handoffs/{id}/export.md|export.json,
 *  POST /handoffs/{id}/result|accept|reject. */
export const HANDOFF_KIND_SUGGESTIONS = [
  "generic", "nip_extract", "summarize", "extract", "review", "code",
];

export function handoffId(h: any): string {
  const id = h?.id ?? h?.task_id ?? h?.handoff_id ?? h?.packet?.id
    ?? h?.packet?.task_id;
  return typeof id === "string" || typeof id === "number" ? String(id) : "";
}
/** Unwrap a handoff from {handoff:{…}} / {task:{…}} envelopes. */
export function unwrapHandoff(body: any): any {
  if (!body || typeof body !== "object") return body;
  return body.handoff ?? body.task ?? body;
}
export function normalizeHandoffList(body: any): any[] {
  if (Array.isArray(body)) return body;
  for (const key of ["handoffs", "items", "tasks", "results"]) {
    if (Array.isArray(body?.[key])) return body[key];
  }
  return [];
}
export function parseInputRefs(text: string): string[] {
  return text.split(/[\n,]+/).map((s) => s.trim()).filter(Boolean);
}
export function createHandoffBody(input: {
  kind: string; instructions: string; transcript?: string;
  inputRefs?: string;
}): Record<string, unknown> {
  const refs = parseInputRefs(input.inputRefs ?? "");
  return {
    kind: input.kind.trim() || "generic",
    instructions: input.instructions.trim(),
    ...(input.transcript?.trim()
      ? { input_content: input.transcript } : {}),
    ...(refs.length ? { input_refs: refs } : {}),
  };
}
export function resultBody(
  resultText: string, agent: string, model: string,
  date: Date = new Date(),
): Record<string, unknown> {
  return {
    result_text: resultText,
    provenance: {
      agent: agent.trim(), model: model.trim(),
      date: date.toISOString(),
    },
  };
}
export function statusLabel(status: unknown): string {
  return typeof status === "string" && status
    ? status.replace(/[_-]+/g, " ") : "unknown";
}
const TERMINAL = new Set(["accepted", "rejected", "cancelled", "canceled"]);
export function isTerminalStatus(status: unknown): boolean {
  return TERMINAL.has(String(status ?? "").toLowerCase());
}
/** Accept needs a submitted, valid result and a non-terminal
 *  handoff. Unknown/absent validation defers to the server
 *  (it re-validates on accept), an explicit invalid blocks. */
export function canAccept(h: any, validation: any): boolean {
  if (!handoffId(h) || isTerminalStatus(h?.status)) return false;
  if (validation && validation.valid === false) return false;
  if (validation?.valid === true) return true;
  return /result|valid|review|submitted|preview/i.test(
    String(h?.status ?? ""));
}
export function countsEntries(counts: any): [string, number][] {
  if (!counts || typeof counts !== "object") return [];
  return Object.entries(counts)
    .filter(([, v]) => typeof v === "number")
    .map(([k, v]) => [k, v as number]);
}
export function summarizeValidation(validation: any): string {
  if (!validation) return "Not validated yet";
  const counts = countsEntries(validation.counts)
    .map(([k, v]) => `${v} ${k.replace(/[_-]+/g, " ")}`).join(" · ");
  const errors = Array.isArray(validation.errors)
    ? validation.errors.length : 0;
  const head = validation.valid
    ? "Valid" : `Invalid · ${errors} error${errors === 1 ? "" : "s"}`;
  return counts ? `${head} · ${counts}` : head;
}
export function previewText(preview: any): string {
  if (preview == null) return "";
  return typeof preview === "string"
    ? preview : JSON.stringify(preview, null, 2);
}
/** Packet text already embedded in a create/detail response,
 *  used only if export.md is unavailable. */
export function embeddedPacketText(h: any): string {
  const p = h?.packet ?? h?.packet_markdown ?? h?.export_markdown;
  if (typeof p === "string") return p;
  if (p && typeof p === "object") return JSON.stringify(p, null, 2);
  return "";
}

export function HandoffPanel({ rest }: { rest: RestFn }) {
  const [list, setList] = useState<any[]>([]);
  const [selected, setSelected] = useState<any>(null);
  const [kind, setKind] = useState("generic");
  const [instructions, setInstructions] = useState("");
  const [transcript, setTranscript] = useState("");
  const [inputRefs, setInputRefs] = useState("");
  const [packet, setPacket] = useState("");
  const [resultText, setResultText] = useState("");
  const [agent, setAgent] = useState("");
  const [model, setModel] = useState("");
  const [outcome, setOutcome] = useState<any>(null); // result POST body
  const [busy, setBusy] = useState("");
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const packetRef = useRef<HTMLTextAreaElement | null>(null);

  const call = useCallback(async (p: string, init?: RequestInit) => {
    const r = await rest(p, init);
    const b = await r.json().catch(() => null);
    if (!r.ok) throw new Error(
      b?.error?.message ?? b?.error ?? `${p} ${r.status}`);
    return b;
  }, [rest]);
  const load = useCallback(async () => {
    try { setList(normalizeHandoffList(await call("/handoffs"))); }
    catch (e: any) { setError(String(e?.message ?? e)); }
  }, [call]);
  useEffect(() => { void load(); }, [load]);

  const run = async (label: string, fn: () => Promise<void>) => {
    setBusy(label); setError(""); setNotice("");
    try { await fn(); }
    catch (e: any) { setError(String(e?.message ?? e)); }
    finally { setBusy(""); }
  };
  const select = (h: any) => run("load", async () => {
    const id = handoffId(h);
    setOutcome(null); setPacket("");
    if (!id) { setSelected(h); return; }
    const detail = unwrapHandoff(
      await call(`/handoffs/${encodeURIComponent(id)}`));
    setSelected({ ...h, ...detail });
  });
  const create = () => run("create", async () => {
    const created = unwrapHandoff(await call("/handoffs", {
      method: "POST",
      body: JSON.stringify(createHandoffBody(
        { kind, instructions, transcript, inputRefs })),
    }));
    setSelected(created); setOutcome(null); setPacket("");
    setNotice(`Handoff ${handoffId(created) || ""} created ` +
      `(${statusLabel(created?.status)}) — copy the packet to ` +
      "your external agent, then paste its result back here.");
    await load();
  });
  const copyPacket = () => run("copy", async () => {
    const id = handoffId(selected);
    let text = "";
    try {
      const r = await rest(
        `/handoffs/${encodeURIComponent(id)}/export.md`);
      if (!r.ok) throw new Error(`export.md ${r.status}`);
      text = await r.text();
    } catch (e) {
      text = embeddedPacketText(selected);
      if (!text) throw e;
    }
    setPacket(text);
    try {
      if (!navigator.clipboard?.writeText) throw new Error("no clipboard");
      await navigator.clipboard.writeText(text);
      setNotice("Packet copied — paste it to the external agent. " +
        "It is also shown below if you need it again.");
    } catch {
      setNotice("Clipboard unavailable — copy the packet from " +
        "the text box below (it is selected for you).");
      requestAnimationFrame(() => {
        packetRef.current?.focus(); packetRef.current?.select();
      });
    }
  });
  const submitResult = () => run("result", async () => {
    const id = handoffId(selected);
    const b = await call(`/handoffs/${encodeURIComponent(id)}/result`, {
      method: "POST",
      body: JSON.stringify(resultBody(resultText, agent, model)),
    });
    setOutcome(b);
    setSelected((s: any) => ({ ...s, ...(unwrapHandoff(b) ?? {}),
      status: b?.status ?? s?.status }));
    setNotice(b?.validation?.valid
      ? "Result validated — review the preview, then Accept."
      : "Result submitted but validation failed — fix the " +
        "errors below and paste again, or Reject.");
    await load();
  });
  const decide = (action: "accept" | "reject") => run(action, async () => {
    const id = handoffId(selected);
    const b = await call(
      `/handoffs/${encodeURIComponent(id)}/${action}`,
      { method: "POST", body: JSON.stringify({}) });
    const updated = unwrapHandoff(b);
    setSelected((s: any) => ({ ...s, ...(updated ?? {}),
      status: updated?.status ?? b?.status
        ?? (action === "accept" ? "accepted" : "rejected") }));
    setNotice(action === "accept"
      ? "Accepted — the result is applied."
      : "Rejected — nothing was applied.");
    await load();
  });

  const validation = outcome?.validation ?? selected?.validation;
  const preview = outcome?.preview ?? selected?.preview;
  const selectedId = handoffId(selected);
  const terminal = isTerminalStatus(selected?.status);
  return (
    <div className="rx-dialog-content" data-slot="handoff-panel"
      aria-label="Agent handoff">
      <p className="hint">
        Hand a task to an external agent (another Muse, Copilot,
        a local model) without wiring it in: create a packet, copy
        it over, paste the result back with provenance, check the
        validation preview, then accept or reject. Pasting never
        applies anything — Accept is the gate.
      </p>
      <div className="rx-mono-label">New handoff</div>
      <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
        <input aria-label="Handoff kind" list="handoff-kinds"
          placeholder="kind (e.g. generic, nip_extract)"
          value={kind} onChange={(e) => setKind(e.target.value)} />
        <datalist id="handoff-kinds">
          {HANDOFF_KIND_SUGGESTIONS.map((k) => (
            <option key={k} value={k} />))}
        </datalist>
        <input aria-label="Handoff input refs"
          style={{ flex: 1, minWidth: 200 }}
          placeholder="input refs (optional, comma / newline separated)"
          value={inputRefs}
          onChange={(e) => setInputRefs(e.target.value)} />
      </div>
      <textarea aria-label="Handoff instructions" rows={4}
        style={{ width: "100%" }}
        placeholder="Instructions for the external agent — what to produce, in what shape…"
        value={instructions}
        onChange={(e) => setInstructions(e.target.value)} />
      <textarea aria-label="Handoff transcript" rows={6}
        style={{ width: "100%", fontFamily: "monospace" }}
        placeholder="Transcript / input content (optional) — pasted into the packet…"
        value={transcript}
        onChange={(e) => setTranscript(e.target.value)} />
      <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
        <button type="button" className="btn btn-primary"
          data-slot="handoff-create"
          disabled={Boolean(busy) || !instructions.trim()}
          onClick={() => void create()}>
          Create handoff</button>
        <button type="button" className="btn btn-ghost"
          data-slot="handoff-refresh" disabled={Boolean(busy)}
          onClick={() => void run("refresh", load)}>
          Refresh history</button>
      </div>

      <div className="rx-mono-label">History — {list.length} handoffs</div>
      <div data-slot="handoff-list">
        {list.length ? list.map((h: any, i: number) => {
          const id = handoffId(h);
          return (
            <div key={id || i} className="rx-registry-row"
              data-slot={`handoff-entry-${id || i}`}>
              <div style={{ display: "flex", gap: 8, alignItems: "center" }}>
                <strong style={{ flex: 1 }}>
                  {h.kind ?? "handoff"} · {id ? id.slice(0, 12) : "—"}
                </strong>
                <span className="rx-var-chip">{statusLabel(h.status)}</span>
                {(h.created_at ?? h.createdAt) ? (
                  <span className="rx-mono-label">
                    {String(h.created_at ?? h.createdAt).slice(0, 19)}
                  </span>) : null}
                <button type="button" className="ghost-btn"
                  aria-label={`Open handoff ${id}`}
                  disabled={Boolean(busy) || id === selectedId}
                  onClick={() => void select(h)}>
                  {id === selectedId ? "Open" : "Open"}</button>
              </div>
              {h.instructions ? (
                <span className="hint">
                  {String(h.instructions).slice(0, 160)}</span>) : null}
            </div>
          );
        }) : <p className="hint">No handoffs yet — create one above.</p>}
      </div>

      {selected ? (
        <div data-slot="handoff-detail">
          <div className="rx-mono-label">
            {selected.kind ?? "handoff"} · {selectedId} ·{" "}
            {statusLabel(selected.status)}
          </div>
          {selected.instructions ? (
            <p className="hint">{String(selected.instructions)}</p>) : null}
          <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
            <button type="button" className="btn btn-ghost"
              data-slot="handoff-copy-packet"
              disabled={Boolean(busy) || !selectedId}
              onClick={() => void copyPacket()}>
              Copy packet (Markdown)</button>
          </div>
          {packet ? (
            <textarea aria-label="Handoff packet" rows={10} readOnly
              ref={packetRef} data-slot="handoff-packet"
              style={{ width: "100%", fontFamily: "monospace" }}
              value={packet} onChange={() => { /* read-only */ }} />
          ) : null}

          <div className="rx-mono-label">Paste external result</div>
          <textarea aria-label="Handoff result" rows={8}
            style={{ width: "100%", fontFamily: "monospace" }}
            placeholder="Paste the external agent's result exactly as it returned it…"
            value={resultText}
            onChange={(e) => setResultText(e.target.value)} />
          <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
            <input aria-label="Result provenance agent"
              placeholder="agent (e.g. Muse, Copilot)"
              value={agent} onChange={(e) => setAgent(e.target.value)} />
            <input aria-label="Result provenance model"
              placeholder="model (e.g. Muse Spark)"
              value={model} onChange={(e) => setModel(e.target.value)} />
            <button type="button" className="btn btn-ghost"
              data-slot="handoff-submit-result"
              disabled={Boolean(busy) || terminal || !resultText.trim()
                || !agent.trim()}
              onClick={() => void submitResult()}>
              Validate result</button>
          </div>
          {(selected.provenance ?? outcome?.provenance) ? (
            <p className="hint">
              Provenance: {JSON.stringify(
                selected.provenance ?? outcome.provenance)}
            </p>) : null}

          {validation ? (
            <div data-slot="handoff-validation">
              <div className="rx-mono-label">
                {summarizeValidation(validation)}
              </div>
              {(validation.errors ?? []).map((e: any, i: number) => (
                <p key={i} className="hint" role="alert"
                  data-slot={`handoff-validation-error-${i}`}>
                  {e.path ? <code>{e.path}</code> : null}
                  {e.path ? " — " : ""}{e.message ?? String(e)}
                </p>))}
            </div>
          ) : null}
          {preview != null && preview !== "" ? (
            <div data-slot="handoff-preview">
              <div className="rx-mono-label">Preview</div>
              <pre style={{ maxHeight: 320, overflow: "auto",
                whiteSpace: "pre-wrap", wordBreak: "break-word" }}>
                {previewText(preview)}</pre>
            </div>
          ) : null}

          <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
            <button type="button" className="btn btn-primary"
              data-slot="handoff-accept"
              disabled={Boolean(busy) || !canAccept(selected, validation)}
              onClick={() => void decide("accept")}>
              Accept result</button>
            <button type="button" className="btn btn-ghost"
              data-slot="handoff-reject"
              disabled={Boolean(busy) || terminal || !selectedId}
              onClick={() => void decide("reject")}>
              Reject</button>
          </div>
          {terminal ? (
            <p className="hint">
              This handoff is {statusLabel(selected.status)} — create
              a new one to hand off again.</p>) : null}
        </div>
      ) : null}
      {notice ? <p className="hint" role="status"
        data-slot="handoff-notice">{notice}</p> : null}
      {error ? <p className="hint" role="alert"
        data-slot="handoff-error">Handoff: {error}</p> : null}
    </div>
  );
}
