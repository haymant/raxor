import React, { useCallback, useEffect, useState } from "react";
import { type RestFn } from "./elements.js";

/**
 * RSI R6 service workflows (docs/SERVICE-WORKFLOWS.md):
 * long-running service instances from a pinned script handler
 * or a published template's script transition. Lifecycle
 * (start/stop/restart), health, allocated loopback port,
 * bounded logs, and local-only artifact preview. RestFn base
 * already includes /api/v1.
 */

export function statusLabel(svc: any): string {
  if (!svc) return "";
  if (svc.degraded) return `${svc.status} (degraded: health unhealthy)`;
  return `${svc.status} · health ${svc.health_status}`;
}

export function serviceSummary(svc: any): string {
  if (!svc) return "";
  const source = svc.source_kind === "template"
    ? `template ${svc.source?.template_name ?? svc.source?.template_id} ` +
      `transition ${svc.source?.transition_key}`
    : `handler ${svc.handler?.handler_key ?? svc.source?.handler_key}`;
  return `${svc.name} — ${statusLabel(svc)} · ${source} · ` +
    `127.0.0.1:${svc.port}${svc.pid ? ` · pid ${svc.pid}` : ""} · ` +
    `restarts ${svc.restart_count}/${svc.max_restarts} (${svc.restart_policy})`;
}

export function canAct(svc: any, action: string): boolean {
  return (svc?.allowed_actions ?? []).includes(action);
}

export function buildCreateBody(form: {
  name: string; kind: string; handlerKey: string; templateId: string;
  port: string; healthPath: string; restartPolicy: string;
  maxRestarts: string; autoStart: boolean;
}): any {
  const source = form.kind === "template"
    ? { kind: "template", template_id: form.templateId }
    : { kind: "handler", handler_key: form.handlerKey.trim() };
  const body: any = {
    name: form.name.trim(),
    source,
    health: { type: "http", path: form.healthPath.trim() || "/healthz",
              interval_ms: 1000, startup_grace_ms: 30000 },
    restart_policy: form.restartPolicy,
    max_restarts: Number(form.maxRestarts) || 0,
    auto_start: form.autoStart,
  };
  const port = Number(form.port);
  if (form.port.trim() && port > 0) body.port = port;
  return body;
}

async function readJson(res: Response): Promise<any> {
  return res.json().catch(() => null);
}

function errorText(body: any, fallback: string): string {
  return body?.error ?? body?.message ?? fallback;
}

export function ServicesPanel({ rest }: { rest: RestFn }) {
  const [services, setServices] = useState<any[]>([]);
  const [templates, setTemplates] = useState<any[]>([]);
  const [busy, setBusy] = useState("");
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [selected, setSelected] = useState("");
  const [logs, setLogs] = useState<any[]>([]);
  const [artifacts, setArtifacts] = useState<any[]>([]);
  const [preview, setPreview] = useState("");
  // Create form.
  const [name, setName] = useState("");
  const [kind, setKind] = useState("handler");
  const [handlerKey, setHandlerKey] = useState("");
  const [templateId, setTemplateId] = useState("");
  const [port, setPort] = useState("");
  const [healthPath, setHealthPath] = useState("/healthz");
  const [restartPolicy, setRestartPolicy] = useState("never");
  const [maxRestarts, setMaxRestarts] = useState("0");
  const [autoStart, setAutoStart] = useState(true);

  const refresh = useCallback(async () => {
    const [s, t] = await Promise.all([
      rest("/services").then(readJson).catch(() => null),
      rest("/workflow-templates").then(readJson).catch(() => null),
    ]);
    setServices(s?.items ?? []);
    setTemplates(t?.items ?? []);
  }, [rest]);

  useEffect(() => { void refresh(); }, [refresh]);
  useEffect(() => {
    const timer = setInterval(() => { void refresh(); }, 2000);
    return () => clearInterval(timer);
  }, [refresh]);

  const call = async (path: string, method: string, body?: any) => {
    const res = await rest(path, {
      method,
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    const parsed = await readJson(res);
    if (!res.ok) throw new Error(errorText(parsed, `${path} failed (${res.status})`));
    return parsed;
  };

  const act = async (label: string, fn: () => Promise<string>) => {
    setBusy(label);
    setError("");
    setNotice("");
    try {
      setNotice(await fn());
      await refresh();
    } catch (e: any) {
      setError(e?.message ?? String(e));
    } finally {
      setBusy("");
    }
  };

  const loadDetail = async (id: string) => {
    setSelected(id);
    const [l, a] = await Promise.all([
      call(`/services/${id}/logs?tail=100`, "GET").catch(() => null),
      call(`/services/${id}/artifacts`, "GET").catch(() => null),
    ]);
    setLogs(l?.items ?? []);
    setArtifacts(a?.items ?? []);
    setPreview("");
  };

  const lifecycle = (svc: any, action: string) => void act(action, async () => {
    const result = action === "delete"
      ? await call(`/services/${svc.id}`, "DELETE")
      : await call(`/services/${svc.id}/${action}`, "POST", {});
    return `${svc.name}: ${result.status}`;
  });

  const previewArtifact = (svc: any, path: string) => void act("preview", async () => {
    const res = await rest(`/services/${svc.id}/preview/${path}`);
    const text = await res.text();
    if (!res.ok) throw new Error(`preview failed (${res.status})`);
    setPreview(text.slice(0, 20000));
    return `Previewing ${path} (local-only, sandboxed)`;
  });

  const selectedSvc = services.find((s) => s.id === selected);

  return (
    <div className="rx-dialog-content" aria-label="Services (RSI R6)">
      <p className="hint">
        Long-running service instances from a pinned script handler
        or a published template&apos;s script transition. Each binds
        an allocated 127.0.0.1 port, is health-checked, captures
        bounded logs, and serves artifacts through a local-only
        preview. Quotas ride the R4 sandbox policy (rlimits under
        a sandboxed backend; see docs/SERVICE-WORKFLOWS.md).
      </p>
      {error ? <p className="hint" role="alert">{error}</p> : null}
      {notice ? <p className="hint" role="status">{notice}</p> : null}

      <h3 className="rx-section-title">Create service</h3>
      <label className="field">
        <span>Service name</span>
        <input value={name} aria-label="Service name"
          onChange={(e) => setName(e.target.value)} />
      </label>
      <label className="field">
        <span>Source kind</span>
        <select value={kind} aria-label="Service source kind"
          onChange={(e) => setKind(e.target.value)}>
          <option value="handler">Script handler</option>
          <option value="template">Workflow template</option>
        </select>
      </label>
      {kind === "handler" ? (
        <label className="field">
          <span>Handler key</span>
          <input value={handlerKey} aria-label="Service handler key"
            placeholder="demo.web"
            onChange={(e) => setHandlerKey(e.target.value)} />
        </label>
      ) : (
        <label className="field">
          <span>Workflow template</span>
          <select value={templateId} aria-label="Service template"
            onChange={(e) => setTemplateId(e.target.value)}>
            <option value="">(choose)</option>
            {templates.map((t) => (
              <option key={t.id} value={t.id}>{t.name}</option>
            ))}
          </select>
        </label>
      )}
      <label className="field">
        <span>Port (blank = auto-allocate)</span>
        <input value={port} aria-label="Service port" inputMode="numeric"
          onChange={(e) => setPort(e.target.value)} />
      </label>
      <label className="field">
        <span>Health path</span>
        <input value={healthPath} aria-label="Service health path"
          onChange={(e) => setHealthPath(e.target.value)} />
      </label>
      <label className="field">
        <span>Restart policy</span>
        <select value={restartPolicy} aria-label="Service restart policy"
          onChange={(e) => setRestartPolicy(e.target.value)}>
          <option value="never">never</option>
          <option value="on_failure">on failure</option>
          <option value="always">always</option>
        </select>
      </label>
      <label className="field">
        <span>Max restarts</span>
        <input value={maxRestarts} aria-label="Service max restarts"
          inputMode="numeric"
          onChange={(e) => setMaxRestarts(e.target.value)} />
      </label>
      <label className="field">
        <input type="checkbox" checked={autoStart}
          aria-label="Start immediately"
          onChange={(e) => setAutoStart(e.target.checked)} />
        <span>Start immediately</span>
      </label>
      <button type="button"
        disabled={busy !== "" || !name.trim() ||
          (kind === "handler" ? !handlerKey.trim() : !templateId)}
        onClick={() => void act("create", async () => {
          const created = await call("/services", "POST", buildCreateBody({
            name, kind, handlerKey, templateId, port, healthPath,
            restartPolicy, maxRestarts, autoStart,
          }));
          setSelected(created.id);
          return `Created ${created.name} on 127.0.0.1:${created.port} (${created.status})`;
        })}>
        Create service
      </button>

      <h3 className="rx-section-title">Service instances</h3>
      {services.length === 0
        ? <p className="hint">No service instances.</p>
        : services.map((svc) => (
          <div key={svc.id} data-slot="service-instance">
            <p>{serviceSummary(svc)}</p>
            {svc.url ? (
              <p className="hint">
                <a href={svc.url} target="_blank" rel="noreferrer">{svc.url}</a>
                {svc.last_error ? ` · last error: ${svc.last_error}` : ""}
              </p>
            ) : null}
            {canAct(svc, "start") ? (
              <button type="button" disabled={busy !== ""}
                aria-label={`Start ${svc.name}`}
                onClick={() => lifecycle(svc, "start")}>Start</button>
            ) : null}
            {canAct(svc, "stop") ? (
              <button type="button" disabled={busy !== ""}
                aria-label={`Stop ${svc.name}`}
                onClick={() => lifecycle(svc, "stop")}>Stop</button>
            ) : null}
            {canAct(svc, "restart") ? (
              <button type="button" disabled={busy !== ""}
                aria-label={`Restart ${svc.name}`}
                onClick={() => lifecycle(svc, "restart")}>Restart</button>
            ) : null}
            {canAct(svc, "delete") ? (
              <button type="button" disabled={busy !== ""}
                aria-label={`Delete ${svc.name}`}
                onClick={() => lifecycle(svc, "delete")}>Delete</button>
            ) : null}
            <button type="button" disabled={busy !== ""}
              aria-label={`Logs ${svc.name}`}
              onClick={() => void loadDetail(svc.id)}>
              Logs &amp; artifacts
            </button>
          </div>
        ))}

      {selectedSvc ? (
        <div data-slot="service-detail">
          <h3 className="rx-section-title">{selectedSvc.name} logs (bounded)</h3>
          <pre aria-label="Service logs">
            {logs.map((l) => `[${l.stream}] ${l.line}`).join("\n") || "(no logs yet)"}
          </pre>
          <h3 className="rx-section-title">Artifacts (local-only preview)</h3>
          {artifacts.length === 0
            ? <p className="hint">No artifacts yet.</p>
            : artifacts.map((a) => (
              <p key={a.path}>
                {a.path} ({a.bytes} bytes, {a.content_type}){" "}
                <button type="button" disabled={busy !== ""}
                  aria-label={`Preview ${a.path}`}
                  onClick={() => previewArtifact(selectedSvc, a.path)}>
                  Preview
                </button>
              </p>
            ))}
          {preview ? (
            <iframe title="Artifact preview" sandbox=""
              srcDoc={preview} style={{ width: "100%", height: 240 }} />
          ) : null}
        </div>
      ) : null}
      <button type="button" className="ghost-btn" disabled={busy !== ""}
        onClick={() => void refresh()}>
        Refresh services
      </button>
    </div>
  );
}
