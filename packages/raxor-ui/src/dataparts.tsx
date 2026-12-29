import React, { useEffect, useRef, useState } from "react";
import { Ban } from "lucide-react";

/**
 * Typed data parts (WAVES B8 citations / C3 generative UI).
 * Producers are agents/tools — the server validates payloads against
 * a static allowlist before they reach the UI (crates/raxor-server
 * dataparts.rs); these renderers re-validate defensively and return
 * null (state-only) for anything malformed, so a bad part can never
 * render as a card or a link. RAXOR never fabricates citations or
 * chart data.
 */

// ---------- B8: raxor.sources citations ----------
export interface RaxorSource {
  id: string;
  title: string;
  url?: string;
  publisher?: string;
  snippet?: string;
  publishedAt?: string;
}

const isHttpUrl = (url: unknown): url is string =>
  typeof url === "string"
  && (url.startsWith("https://") || url.startsWith("http://"))
  && !/\s/.test(url);

/** Parse a raxor.sources v1 payload; null = malformed (state-only). */
export function parseSources(data: any): RaxorSource[] | null {
  if (!data || typeof data !== "object" || Array.isArray(data)) return null;
  if (data.version !== undefined && data.version !== 1) return null;
  const raw = data.sources;
  if (!Array.isArray(raw) || raw.length === 0 || raw.length > 32) return null;
  const out: RaxorSource[] = [];
  const seen = new Set<string>();
  for (let i = 0; i < raw.length; i++) {
    const s = raw[i];
    if (!s || typeof s !== "object") return null;
    const title = typeof s.title === "string" ? s.title.trim() : "";
    if (!title || title.length > 300) return null;
    if (s.url !== undefined && s.url !== null && !isHttpUrl(s.url)) return null;
    const id = typeof s.id === "string" && s.id ? s.id : String(i + 1);
    if (seen.has(id)) return null;
    seen.add(id);
    out.push({
      id,
      title,
      ...(isHttpUrl(s.url) ? { url: s.url } : {}),
      ...(typeof s.publisher === "string" && s.publisher
        ? { publisher: s.publisher } : {}),
      ...(typeof s.snippet === "string" && s.snippet
        ? { snippet: s.snippet } : {}),
      ...(typeof s.publishedAt === "string" && s.publishedAt
        ? { publishedAt: s.publishedAt } : {}),
    });
  }
  return out;
}

/**
 * Rewrite inline citation markers `[n]` (1-based, matching the
 * message's raxor.sources part) to markdown links the citation
 * renderer turns into superscript chips. Only markers that resolve
 * to a real source are rewritten; code fences/inline code, markdown
 * links/reference links and images are left untouched. Without a
 * sources part the text is returned unchanged — citations are never
 * invented from bare brackets.
 */
export function linkifyCitations(text: string, sourceCount: number): string {
  if (!sourceCount || !text.includes("[")) return text;
  const rewrite = (segment: string) => segment.replace(
    /(?<![!\\[\]])\[(\d{1,2})\](?![(\]:])/g,
    (whole, n) => {
      const idx = Number(n);
      return idx >= 1 && idx <= sourceCount
        ? `[[${n}]](raxor-source:${idx})`
        : whole;
    },
  );
  // Split out fenced blocks and inline code spans; rewrite prose only.
  return text.split(/(```[\s\S]*?(?:```|$)|`[^`\n]*`)/g)
    .map((segment, i) => (i % 2 === 1 ? segment : rewrite(segment)))
    .join("");
}

/** Sources list under the assistant message (data-slot="sources"). */
export function SourcesView({ data }: { data: any }) {
  const sources = parseSources(data);
  if (!sources) return null; // malformed: state-only, never a card
  return (
    <section className="rx-sources" data-slot="sources" aria-label="Sources">
      <div className="rx-sources-title">Sources</div>
      <ol className="rx-sources-list">
        {sources.map((s, i) => (
          <li key={s.id} className="rx-source" data-source-id={s.id}>
            <span className="rx-source-index">[{i + 1}]</span>
            <span className="rx-source-body">
              {s.url ? (
                <a href={s.url} target="_blank" rel="noreferrer noopener">
                  {s.title}
                </a>
              ) : (
                <span>{s.title}</span>
              )}
              {(s.publisher || s.publishedAt) ? (
                <span className="rx-source-meta">
                  {" — "}{[s.publisher, s.publishedAt].filter(Boolean).join(" · ")}
                </span>
              ) : null}
              {s.snippet ? (
                <span className="rx-source-snippet">{s.snippet}</span>
              ) : null}
            </span>
          </li>
        ))}
      </ol>
    </section>
  );
}

// ---------- C3: raxor.generative (static allowlist) ----------
export type RaxorGenerative =
  | { kind: "table"; title?: string; columns: string[]; rows: unknown[][] }
  | { kind: "spec-sheet"; title?: string;
      entries: { label: string; value: unknown }[] }
  | { kind: "bar-chart"; title?: string; unit?: string;
      series: { label: string; value: number }[] };

const isScalar = (v: unknown) =>
  v === null || typeof v === "boolean" || typeof v === "string"
  || (typeof v === "number" && Number.isFinite(v));

/** Parse a raxor.generative v1 payload; null = invalid (state-only).
 *  Only table/spec-sheet/bar-chart exist — no arbitrary component or
 *  HTML from the agent, strings always render as text. */
export function parseGenerative(data: any): RaxorGenerative | null {
  if (!data || typeof data !== "object" || Array.isArray(data)) return null;
  if (data.version !== undefined && data.version !== 1) return null;
  const title = typeof data.title === "string" && data.title
    ? data.title : undefined;
  switch (data.kind) {
    case "table": {
      const { columns, rows } = data;
      if (!Array.isArray(columns) || !columns.length || columns.length > 12
        || !columns.every((c: any) => typeof c === "string")) return null;
      if (!Array.isArray(rows) || rows.length > 100
        || !rows.every((r: any) => Array.isArray(r)
          && r.length === columns.length && r.every(isScalar))) return null;
      return { kind: "table", title, columns, rows };
    }
    case "spec-sheet": {
      const { entries } = data;
      if (!Array.isArray(entries) || !entries.length || entries.length > 64
        || !entries.every((e: any) => e && typeof e.label === "string"
          && e.label && isScalar(e.value))) return null;
      return { kind: "spec-sheet", title, entries };
    }
    case "bar-chart": {
      const { series } = data;
      if (!Array.isArray(series) || !series.length || series.length > 64
        || !series.every((p: any) => p && typeof p.label === "string"
          && p.label && typeof p.value === "number"
          && Number.isFinite(p.value))) return null;
      return { kind: "bar-chart", title, series,
        ...(typeof data.unit === "string" && data.unit
          ? { unit: data.unit } : {}) };
    }
    default:
      return null;
  }
}

const cellText = (v: unknown) =>
  v === null || v === undefined ? "—" : String(v);

/** Allowlisted generative card (data-slot="generative"). */
export function GenerativeView({ data }: { data: any }) {
  const spec = parseGenerative(data);
  if (!spec) return null; // invalid: state-only, never a card
  return (
    <div className="rx-data-card rx-generative" data-slot="generative"
      data-kind={spec.kind}>
      {spec.title ? <div className="rx-data-title">{spec.title}</div> : null}
      {spec.kind === "table" ? (
        <table className="rx-table">
          <thead><tr>{spec.columns.map((c) => <th key={c}>{c}</th>)}</tr></thead>
          <tbody>{spec.rows.map((row, i) => (
            <tr key={i}>{row.map((cell, j) => (
              <td key={j}>{cellText(cell)}</td>))}</tr>
          ))}</tbody>
        </table>
      ) : spec.kind === "spec-sheet" ? (
        <dl className="rx-spec">
          {spec.entries.map((e) => (
            <React.Fragment key={e.label}>
              <dt>{e.label}</dt><dd>{cellText(e.value)}</dd>
            </React.Fragment>
          ))}
        </dl>
      ) : (
        <div className="rx-bar-chart" role="img"
          aria-label={`${spec.title ?? "bar chart"}: ${spec.series
            .map((p) => `${p.label} ${p.value}`).join(", ")}`}>
          {spec.series.map((p) => {
            const max = Math.max(
              ...spec.series.map((q) => Math.abs(q.value)), 1);
            return (
              <div key={p.label} className="rx-bar-row">
                <span className="rx-bar-label">{p.label}</span>
                <span className="rx-bar-track">
                  <span className="rx-bar-fill"
                    style={{ width: `${Math.max(2, (Math.abs(p.value) / max) * 100)}%` }} />
                </span>
                <span className="rx-bar-value">
                  {p.value}{spec.unit ? ` ${spec.unit}` : ""}
                </span>
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}

// ---------- raxor.prefill (transient local-model heartbeat) ----------
/**
 * While a direct-LLM turn waits for its first token (a large KV
 * prefill on a memory-guarded local server can be silent for
 * minutes), the server emits AG-UI CUSTOM `raxor.prefill`
 * heartbeats. They are transient only — never persisted — but the
 * AG-UI runtime still folds each one into the live message as a
 * data part, so the chat renders only the latest one, only while
 * the run is streaming and no text/tool part has followed it.
 * Finish/text/tool therefore clears it with no extra state, and a
 * reload shows nothing (no persisted clutter).
 */
export type PrefillPhase = "connecting" | "prefill" | "generating";
export interface PrefillStatus {
  detail?: string;
  phase: PrefillPhase;
  elapsedSecs?: number;
  estimatedInputTokens?: number;
  turn?: number;
}

const finiteNonNegative = (v: unknown): number | undefined =>
  typeof v === "number" && Number.isFinite(v) && v >= 0 ? v : undefined;

/** Parse a raxor.prefill payload; null = malformed (state-only). */
export function parsePrefillStatus(data: any): PrefillStatus | null {
  if (!data || typeof data !== "object" || Array.isArray(data)) return null;
  const phase = data.phase;
  if (phase !== "connecting" && phase !== "prefill"
      && phase !== "generating") return null;
  const turn = finiteNonNegative(data.turn);
  return {
    phase,
    ...(typeof data.detail === "string" && data.detail.trim()
      ? { detail: data.detail.trim().slice(0, 300) } : {}),
    ...(finiteNonNegative(data.elapsedSecs) !== undefined
      ? { elapsedSecs: finiteNonNegative(data.elapsedSecs) } : {}),
    ...(finiteNonNegative(data.estimatedInputTokens) !== undefined
      ? { estimatedInputTokens:
          Math.round(finiteNonNegative(data.estimatedInputTokens)!) }
      : {}),
    ...(turn !== undefined && turn >= 1
      ? { turn: Math.floor(turn) } : {}),
  };
}

const PREFILL_PHASE_LABEL: Record<PrefillPhase, string> = {
  connecting: "Connecting to local model…",
  prefill: "Prefilling prompt on local model…",
  generating: "Generating on local model…",
};

/** One neat status line: server detail (or phase label) + elapsed,
 *  estimated input size, and turn when past the first. */
export function prefillStatusLabel(status: PrefillStatus,
  displayElapsedSecs?: number): string {
  // Server detail historically embedded "Ns elapsed" AND the
  // payload carried elapsedSecs, so the line read "0s elapsed ·
  // 0s elapsed" (LI 2026-12-29). Strip the embedded copy; the
  // structured field (locally ticked, below) is the one shown.
  const detail = (status.detail ?? PREFILL_PHASE_LABEL[status.phase])
    .replace(/\s*\d+(?:\.\d+)?s elapsed\b/g, "")
    .replace(/\s{2,}/g, " ").trim();
  const bits = [detail];
  const elapsed = displayElapsedSecs ?? status.elapsedSecs;
  if (elapsed !== undefined)
    bits.push(`${Math.round(elapsed)}s elapsed`);
  if (status.estimatedInputTokens !== undefined
      && status.estimatedInputTokens > 0)
    bits.push(`~${status.estimatedInputTokens.toLocaleString("en-US")} `
      + "input tokens (est.)");
  if (status.turn !== undefined && status.turn > 1)
    bits.push(`turn ${status.turn}`);
  return bits.join(" · ");
}

/**
 * Index of the one prefill part to show in a message's content, or
 * -1: the latest `raxor.prefill` data part, only while running and
 * only until a text/reasoning/tool-call part follows it.
 */
export function visiblePrefillIndex(
  parts: readonly any[] | undefined, isRunning: boolean,
): number {
  if (!isRunning || !Array.isArray(parts)) return -1;
  let latest = -1;
  for (let i = 0; i < parts.length; i++) {
    const part = parts[i];
    if (part?.type === "data" && part?.name === "raxor.prefill")
      latest = i;
    else if (latest >= 0 && (part?.type === "tool-call"
        || part?.type === "reasoning"
        || (part?.type === "text" && String(part.text ?? "").length > 0)))
      return -1; // output started: heartbeat status is done
  }
  return latest;
}

/** No heartbeat for this long = probably stalled, say so
 *  instead of animating forever (LI 2026-12-29: after reload
 *  the replayed "Connecting… 0s elapsed" froze while dots
 *  kept moving). Heartbeats are ~10s apart locally. */
export const PREFILL_STALE_SECS = 25;

/** Transient prefill heartbeat line (data-slot="prefill-status").
 *  Elapsed ticks locally every second from the last heartbeat's
 *  structured value, so the timer advances between heartbeats
 *  and a frozen replay is visible as stale, not live. */
export function PrefillStatusView({ data, cancelled = false }: {
  data: any;
  /** Cancelled turn: static cancelled icon, no animated dots
   *  (LI 2026-12-28 glitch: dots kept moving after cancel). */
  cancelled?: boolean;
}) {
  const status = parsePrefillStatus(data);
  const heartbeatKey = JSON.stringify(data ?? {});
  const receivedAt = useRef(Date.now());
  const lastKey = useRef(heartbeatKey);
  if (lastKey.current !== heartbeatKey) {
    lastKey.current = heartbeatKey;
    receivedAt.current = Date.now();
  }
  const [, setTick] = useState(0);
  useEffect(() => {
    if (cancelled) return;
    const t = setInterval(() => setTick((n) => n + 1), 1000);
    return () => clearInterval(t);
  }, [cancelled]);
  if (!status) return null;
  const sinceHeartbeat = Math.max(0,
    (Date.now() - receivedAt.current) / 1000);
  const displayElapsed = status.elapsedSecs !== undefined
    ? status.elapsedSecs + (cancelled ? 0 : sinceHeartbeat)
    : undefined;
  const stale = !cancelled && sinceHeartbeat > PREFILL_STALE_SECS;
  if (cancelled) {
    return (
      <div className="rx-prefill-status rx-cancelled-status" role="status"
        data-slot="prefill-status" data-phase={status.phase}
        data-cancelled="true">
        <Ban size={14} aria-hidden />
        <span>Cancelled · {prefillStatusLabel(status, displayElapsed)}</span>
      </div>
    );
  }
  return (
    <div className="rx-prefill-status" role="status" aria-live="polite"
      data-slot="prefill-status" data-phase={status.phase}
      data-stale={stale || undefined}>
      {stale
        ? <Ban size={14} aria-hidden />
        : <span className="rx-typing-dots" aria-hidden><i /><i /><i /></span>}
      <span>{prefillStatusLabel(status, displayElapsed)}
        {stale
          ? ` · no heartbeat for ${Math.round(sinceHeartbeat)}s — `
            + "provider may be stalled; Stop, then Continue to resume"
          : ""}</span>
    </div>
  );
}
