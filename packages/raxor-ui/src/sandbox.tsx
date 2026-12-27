import React, { useCallback, useEffect, useState } from "react";
import { type RestFn } from "./elements.js";

/**
 * RSI R4 sandbox status (docs/SANDBOX.md): shows the executor
 * backend + policy the server actually resolved, so "none"
 * (explicitly unsandboxed) is visible instead of assumed safe,
 * and a required-but-unavailable sandbox shows its refusal
 * reason. Policy is server configuration (RAXOR_SANDBOX_* env);
 * this surface is read-only. RestFn base already includes
 * /api/v1.
 */

export function sandboxSummary(status: any): string {
  if (!status) return "sandbox status unavailable";
  if (status.resolution_error) {
    return `sandbox unavailable — execution refused: ${status.resolution_error}`;
  }
  const backend = status.resolved_backend ?? status.configured_backend ?? "?";
  if (backend === "none") {
    return "backend none — bash/MCP/script handlers run unsandboxed " +
      "as the server user (set RAXOR_SANDBOX_BACKEND=auto to confine them)";
  }
  return `backend ${backend} · network ${status.network_policy ?? "deny"} ` +
    `(deny by default) · writes confined to worktree + tmp`;
}

export function quotaSummary(quotas: any): string {
  if (!quotas) return "";
  const gib = (n: number) => `${(n / (1024 * 1024 * 1024)).toFixed(1)} GiB`;
  const mib = (n: number) => `${Math.round(n / (1024 * 1024))} MiB`;
  return `quotas: cpu ${quotas.cpu_secs}s · memory ${gib(quotas.memory_bytes ?? 0)} · ` +
    `processes ${quotas.max_processes} · file ${mib(quotas.max_file_bytes ?? 0)} · ` +
    `open files ${quotas.max_open_files} · wall ${Math.round((quotas.max_wall_ms ?? 0) / 1000)}s · ` +
    `output ${mib(quotas.max_output_bytes ?? 0)}`;
}

export function SandboxPanel({ rest }: { rest: RestFn }) {
  const [status, setStatus] = useState<any>(null);
  const [error, setError] = useState("");

  const refresh = useCallback(async () => {
    try {
      const res = await rest("/sandbox/status");
      const body = await res.json().catch(() => null);
      if (!res.ok) throw new Error(body?.error ?? `status failed (${res.status})`);
      setStatus(body);
      setError("");
    } catch (e: any) {
      setError(e?.message ?? String(e));
    }
  }, [rest]);

  useEffect(() => { void refresh(); }, [refresh]);

  return (
    <section aria-label="Sandbox executor (RSI R4)">
      <h3 className="rx-section-title">Sandbox executor</h3>
      {error ? <p className="hint" role="alert">{error}</p> : null}
      <p className="hint" data-slot="sandbox-summary" role="status">
        {sandboxSummary(status)}
      </p>
      {status ? (
        <>
          <p className="hint">
            Configured backend: <strong>{status.configured_backend}</strong>
            {" · "}require sandbox: {status.require_sandbox ? "yes" : "no"}
            {" · "}platform: {status.platform}
            {" · "}network policy: <strong>{status.network_policy}</strong>
          </p>
          <p className="hint">{status.filesystem_policy}</p>
          <p className="hint">{quotaSummary(status.quotas)}</p>
          <p className="hint">
            Applies to: {(status.applies_to ?? []).join(", ")}.
            Env allowlist: {(status.env_allowlist ?? []).join(", ")}
            {" "}+ caller-declared vars.
          </p>
          {(status.backends ?? []).map((b: any) => (
            <p className="hint" key={b.backend}>
              {b.backend}: {b.available
                ? `available (${b.binary_path})`
                : b.platform_supported
                  ? `${b.binary} not found on PATH`
                  : `requires ${b.platform}`}
            </p>
          ))}
          {(status.config_warnings ?? []).map((w: string) => (
            <p className="hint" role="alert" key={w}>{w}</p>
          ))}
          <p className="hint">{status.escape_gate}</p>
          <button type="button" className="ghost-btn"
            onClick={() => void refresh()}>
            Refresh sandbox status
          </button>
        </>
      ) : null}
    </section>
  );
}
