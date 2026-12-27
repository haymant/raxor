import React, { useCallback, useEffect, useState } from "react";
import { type RestFn } from "./elements.js";

/**
 * Typed token lake panel (RSI-PLAN §5, Wave 4): minimal inspector
 * view over the canonical append-only store. Colors are the
 * color sets places name; queries are point-in-time
 * (known_at <= as_of, reconstructed excluded by default);
 * export renders JSONL/CSV/Qlib with a manifest — parquet is
 * not produced (no dependency, labelled by the server manifest).
 * Producers are workflow transitions (raxor.lake_put) and the
 * API; this panel only reads/exports.
 */

export const LAKE_COLORS = [
  "Source", "TranscriptSpan", "Claim", "Entity", "FeatureRow",
  "Artifact",
] as const;

export function lakeQueryPath(color: string, asOf: string): string {
  const params = new URLSearchParams({ limit: "50" });
  if (color) params.set("color", color);
  if (asOf) params.set("as_of", asOf);
  return `/token-lake/tokens?${params.toString()}`;
}

export function tokenSummary(token: any): string {
  const p = token?.payload ?? {};
  const label = p.claim_id ?? p.source_id ?? p.entity_id
    ?? p.artifact_id ?? token?.id ?? "?";
  const tier = token?.tier ? ` · ${token.tier}` : "";
  const feature = p.feature ? ` · ${p.feature}=${p.value ?? "∅"}` : "";
  return `${token?.color ?? "?"} ${label}${tier}${feature}`
    + ` · known ${token?.known_at ?? "?"}`;
}

export function TokenLakePanel({ rest }: { rest: RestFn }) {
  const [color, setColor] = useState("");
  const [asOf, setAsOf] = useState("");
  const [tokens, setTokens] = useState<any[]>([]);
  const [manifest, setManifest] = useState<any>(null);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);

  const load = useCallback(async () => {
    setBusy(true);
    try {
      const res = await rest(lakeQueryPath(color, asOf));
      const body = await res.json().catch(() => null);
      if (!res.ok) {
        setError(body?.error ?? `Token lake query failed (${res.status})`);
        return;
      }
      setError("");
      setTokens(body.items ?? []);
    } catch (e: any) {
      setError(`Token lake query failed: ${e?.message ?? e}`);
    } finally {
      setBusy(false);
    }
  }, [rest, color, asOf]);

  useEffect(() => { void load(); }, [load]);

  const exportAs = useCallback(async (format: string) => {
    setBusy(true);
    try {
      const res = await rest("/token-lake/export", {
        method: "POST",
        body: JSON.stringify({
          format,
          ...(color ? { color } : {}),
          ...(asOf ? { as_of: asOf } : {}),
        }),
      });
      const body = await res.json().catch(() => null);
      if (!res.ok) {
        setError(body?.error ?? `Export failed (${res.status})`);
        return;
      }
      setError("");
      setManifest(body.manifest ?? null);
    } catch (e: any) {
      setError(`Export failed: ${e?.message ?? e}`);
    } finally {
      setBusy(false);
    }
  }, [rest, color, asOf]);

  return (
    <div data-slot="token-lake-panel">
      <div className="rx-wf-param-row">
        <select value={color} aria-label="Token lake color"
          onChange={(e) => setColor(e.target.value)}>
          <option value="">All colors</option>
          {LAKE_COLORS.map((c) => (
            <option key={c} value={c}>{c}</option>
          ))}
        </select>
        <input value={asOf} aria-label="Token lake as of"
          placeholder="as_of (RFC3339/date)" spellCheck={false}
          onChange={(e) => setAsOf(e.target.value)} />
        <button type="button" className="btn btn-ghost"
          disabled={busy} onClick={() => void load()}>
          Query
        </button>
      </div>
      <p className="hint">
        Append-only typed tokens; as_of applies known_at ≤ as_of
        (reconstructed excluded). Tier guards block laundering on
        write; producers are raxor.lake_put transitions / API.
      </p>
      {error ? (
        <p className="rx-error" role="alert">{error}</p>
      ) : null}
      {tokens.length ? (
        <ul className="rx-wf-variable-list"
          data-slot="token-lake-tokens">
          {tokens.map((token) => (
            <li key={token.id}>
              <code>{tokenSummary(token)}</code>
              <span className="hint">
                {" "}· {token.producer?.kind ?? "api"}
                {token.producer?.transition
                  ? `/${token.producer.transition}` : ""}
              </span>
            </li>
          ))}
        </ul>
      ) : (
        <p className="hint" data-slot="token-lake-empty">
          No tokens match. Run a workflow with a raxor.lake_put
          transition or POST /token-lake/tokens.
        </p>
      )}
      <div className="rx-wf-param-row">
        {(["jsonl", "csv", "qlib"] as const).map((format) => (
          <button key={format} type="button" className="btn btn-ghost"
            data-slot={`token-lake-export-${format}`}
            disabled={busy} onClick={() => void exportAs(format)}>
            Export {format}
          </button>
        ))}
      </div>
      {manifest ? (
        <p className="hint" role="status"
          data-slot="token-lake-manifest">
          {manifest.format_label} · {manifest.row_count} row(s)
          · hash {String(manifest.content_hash ?? "").slice(0, 12)}…
          · {manifest.redaction}
        </p>
      ) : null}
    </div>
  );
}
