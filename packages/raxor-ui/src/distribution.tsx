import React, { useCallback, useEffect, useState } from "react";
import { type RestFn } from "./elements.js";

/** Distribution setup card (docs/DISTRIBUTION.md): import
 *  skills/handlers/MCP apps/workflows from git repos or a
 *  raxor.yaml/json config, preview new/changed/conflict/
 *  unchanged/removed, apply (pending_review) or apply+confirm,
 *  and resolve conflicts keep/replace/rename. Same core service
 *  as `raxor setup` / `raxor registry`. */
export type DistributionKind = "skill" | "handler" | "mcp" | "workflow" | "preset";
export const DISTRIBUTION_KINDS: DistributionKind[] = [
  "skill", "handler", "mcp", "workflow", "preset",
];
export function shortHash(v: unknown): string {
  return typeof v === "string" && v ? v.slice(0, 12) : "—";
}
export function summarizePlan(plan: any): string {
  const c = plan?.counts ?? {};
  return `${c.new ?? 0} new · ${c.changed ?? 0} changed · ` +
    `${c.conflict ?? 0} conflict · ${c.unchanged ?? 0} unchanged · ` +
    `${c.removed ?? 0} removed`;
}
export function planActionLabel(action: string): string {
  return {
    new: "New", changed: "Changed", conflict: "Conflict",
    unchanged: "Unchanged", removed: "Removed",
  }[action] ?? action;
}

export function DistributionPanel({ rest }: { rest: RestFn }) {
  const [registry, setRegistry] = useState<any>({ sources: [], entries: [] });
  const [kind, setKind] = useState<DistributionKind>("skill");
  const [url, setUrl] = useState("");
  const [ref, setRef] = useState("");
  const [path, setPath] = useState("");
  const [configText, setConfigText] = useState("");
  const [plan, setPlan] = useState<any>(null);
  const [busy, setBusy] = useState("");
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [rename, setRename] = useState<Record<string, string>>({});

  const call = useCallback(async (p: string, init?: RequestInit) => {
    const r = await rest(p, init);
    const b = await r.json().catch(() => null);
    if (!r.ok) throw new Error(b?.error ?? `${p} ${r.status}`);
    return b;
  }, [rest]);
  const load = useCallback(async () => {
    try { setRegistry(await call("/distribution")); }
    catch (e: any) { setError(String(e?.message ?? e)); }
  }, [call]);
  useEffect(() => { void load(); }, [load]);

  const importBody = () => configText.trim()
    ? { config_text: configText }
    : { kind, url: url.trim(),
        ...(ref.trim() ? { ref: ref.trim() } : {}),
        ...(path.trim() ? { path: path.trim() } : {}) };
  const canImport = Boolean(configText.trim() || url.trim());

  const run = async (label: string, fn: () => Promise<void>) => {
    setBusy(label); setError(""); setNotice("");
    try { await fn(); }
    catch (e: any) { setError(String(e?.message ?? e)); }
    finally { setBusy(""); }
  };
  const preview = () => run("preview", async () => {
    const b = await call("/distribution/preview", {
      method: "POST", body: JSON.stringify(importBody()) });
    setPlan(b);
    setNotice(`Preview: ${summarizePlan(b)} — nothing applied yet.`);
  });
  const apply = (confirm: boolean) => run(confirm ? "apply-confirm" : "apply",
    async () => {
      const b = await call("/distribution/apply", {
        method: "POST",
        body: JSON.stringify({ ...importBody(), confirm }) });
      setPlan(b);
      setNotice(`Applied: ${summarizePlan(b)}` +
        (confirm ? " (confirmed; conflicts still parked for resolution)"
          : " (parked pending_review; confirm below to activate)"));
      await load();
    });
  const entryAction = (entry: any, action: string, newName?: string) =>
    run(`${action}-${entry.kind}-${entry.name}`, async () => {
      const b = await call("/distribution/entries/action", {
        method: "POST",
        body: JSON.stringify({ kind: entry.kind, name: entry.name,
          action, ...(newName ? { new_name: newName } : {}) }) });
      setNotice(b.note ?? `${action} ${entry.kind} ${entry.name}: ok`);
      await load();
    });
  const syncAll = () => run("sync", async () => {
    const b = await call("/distribution/sync", {
      method: "POST", body: JSON.stringify({}) });
    setPlan(b);
    setNotice(`Sync: ${summarizePlan(b)}`);
    await load();
  });
  const onConfigFile = async (file: File | undefined) => {
    if (!file) return;
    setConfigText(await file.text());
    setNotice(`Loaded ${file.name} — Preview to review before applying.`);
  };

  const entries: any[] = registry.entries ?? [];
  const sources: any[] = registry.sources ?? [];
  return (
    <div className="rx-dialog-content" data-slot="distribution-panel"
      aria-label="Distribution setup">
      <p className="hint">
        Register skills, handlers, MCP apps, workflows and presets from git
        repos. Preview first: identical content dedupes, updates
        from the same source show as Changed, and the same name
        from a different source parks as a Conflict — never a
        silent overwrite. Apply parks <code>pending_review</code>;
        confirm activates (handler/MCP delegates pin commit+hash).
        A handler pack also discovers its workflows/, presets/ and
        app/ alongside handlers/.
      </p>
      <div className="rx-mono-label">Import from git repo</div>
      <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
        <select aria-label="Distribution kind" value={kind}
          onChange={(e) => setKind(e.target.value as DistributionKind)}>
          {DISTRIBUTION_KINDS.map((k) => (
            <option key={k} value={k}>{k}</option>))}
        </select>
        <input aria-label="Distribution git URL" style={{ flex: 1, minWidth: 220 }}
          placeholder="https://github.com/org/repo.git, /path/to/repo, or file:///path/to/repo"
          value={url} onChange={(e) => setUrl(e.target.value)} />
        <input aria-label="Distribution ref" placeholder="ref (optional)"
          value={ref} onChange={(e) => setRef(e.target.value)} />
        <input aria-label="Distribution path" placeholder="subdir (optional)"
          value={path} onChange={(e) => setPath(e.target.value)} />
      </div>
      <div className="rx-mono-label">…or paste / upload raxor.yaml · raxor.json</div>
      <textarea aria-label="Distribution config" rows={6}
        style={{ width: "100%", fontFamily: "monospace" }}
        placeholder={"sources:\n  - kind: skill\n    url: https://github.com/org/skills.git\n  - kind: mcp\n    url: https://github.com/org/app.git"}
        value={configText}
        onChange={(e) => setConfigText(e.target.value)} />
      <div style={{ display: "flex", gap: 6, flexWrap: "wrap", alignItems: "center" }}>
        <input type="file" aria-label="Distribution config file"
          accept=".yaml,.yml,.json,.txt"
          onChange={(e) => void onConfigFile(e.target.files?.[0])} />
        <button type="button" className="btn btn-ghost"
          data-slot="distribution-preview"
          disabled={!canImport || Boolean(busy)} onClick={() => void preview()}>
          Preview import</button>
        <button type="button" className="btn btn-ghost"
          data-slot="distribution-apply"
          disabled={!canImport || Boolean(busy)} onClick={() => void apply(false)}>
          Apply (pending review)</button>
        <button type="button" className="btn btn-primary"
          data-slot="distribution-apply-confirm"
          disabled={!canImport || Boolean(busy)} onClick={() => void apply(true)}>
          Apply &amp; confirm</button>
        <button type="button" className="btn btn-ghost"
          data-slot="distribution-sync"
          disabled={!sources.length || Boolean(busy)}
          onClick={() => void syncAll()}>
          Sync recorded sources</button>
      </div>
      {plan ? (
        <div data-slot="distribution-plan">
          <div className="rx-mono-label">
            {plan.applied ? "Applied" : "Preview"} — {summarizePlan(plan)}
          </div>
          {(plan.items ?? []).map((item: any, i: number) => (
            <div key={`${item.kind}-${item.name}-${i}`}
              className="rx-registry-row"
              data-slot={`distribution-plan-${item.action}-${item.kind}-${item.name}`}>
              <div style={{ display: "flex", gap: 8, alignItems: "center" }}>
                <span className="rx-var-chip">{planActionLabel(item.action)}</span>
                <strong style={{ flex: 1 }}>{item.kind} · {item.name}</strong>
                <span className="rx-mono-label">@{shortHash(item.commit)}</span>
                <span className="rx-mono-label">#{shortHash(item.content_hash)}</span>
              </div>
              <span className="hint" style={{ wordBreak: "break-all" }}>
                {item.source_url}
                {item.existing
                  ? ` — existing: ${item.existing.status} from ` +
                    `${item.existing.source_url} @${shortHash(item.existing.commit)}`
                  : ""}
              </span>
            </div>))}
        </div>
      ) : null}
      <div className="rx-mono-label">
        Registry — {entries.length} entries · {sources.length} sources
      </div>
      <div data-slot="distribution-entries">
        {entries.length ? entries.map((entry: any) => {
          const key = `${entry.kind}:${entry.name}:${entry.status}:${entry.source_url}`;
          return (
            <div key={key} className="rx-registry-row"
              data-slot={`distribution-entry-${entry.kind}-${entry.name}-${entry.status}`}>
              <div style={{ display: "flex", gap: 8, alignItems: "center" }}>
                <strong style={{ flex: 1 }}>{entry.kind} · {entry.name}</strong>
                <span className="rx-var-chip">{entry.status}</span>
                <span className="rx-mono-label">@{shortHash(entry.commit)}</span>
                <span className="rx-mono-label">#{shortHash(entry.content_hash)}</span>
              </div>
              <span className="hint" style={{ wordBreak: "break-all" }}>
                {entry.source_url}
                {entry.description ? ` — ${entry.description}` : ""}
                {entry.delegate_note ? ` · ${entry.delegate_note}` : ""}
              </span>
              <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
                {entry.status === "pending_review" ? (
                  <button type="button" className="ghost-btn"
                    aria-label={`Confirm ${entry.kind} ${entry.name}`}
                    disabled={Boolean(busy)}
                    onClick={() => void entryAction(entry, "confirm")}>
                    Confirm &amp; activate</button>) : null}
                {entry.status === "active" || entry.status === "pending_review" ? (
                  <button type="button" className="ghost-btn"
                    aria-label={`Disable ${entry.kind} ${entry.name}`}
                    disabled={Boolean(busy)}
                    onClick={() => void entryAction(entry, "disable")}>
                    Disable</button>) : null}
                {entry.status === "conflict" ? (<>
                  <button type="button" className="ghost-btn"
                    aria-label={`Keep existing ${entry.kind} ${entry.name}`}
                    disabled={Boolean(busy)}
                    onClick={() => void entryAction(entry, "keep")}>
                    Keep existing</button>
                  <button type="button" className="ghost-btn"
                    aria-label={`Replace with conflicting ${entry.kind} ${entry.name}`}
                    disabled={Boolean(busy)}
                    onClick={() => void entryAction(entry, "replace")}>
                    Replace existing</button>
                  <input aria-label={`Rename conflicting ${entry.kind} ${entry.name} to`}
                    placeholder="new name"
                    value={rename[key] ?? ""}
                    onChange={(e) => setRename({ ...rename, [key]: e.target.value })} />
                  <button type="button" className="ghost-btn"
                    aria-label={`Rename conflicting ${entry.kind} ${entry.name}`}
                    disabled={Boolean(busy) || !(rename[key] ?? "").trim()}
                    onClick={() => void entryAction(entry, "rename", rename[key].trim())}>
                    Rename</button>
                </>) : null}
                <button type="button" className="ghost-btn"
                  aria-label={`Remove ${entry.kind} ${entry.name}`}
                  disabled={Boolean(busy)}
                  onClick={() => void entryAction(entry, "remove")}>
                  Remove</button>
              </div>
            </div>
          );
        }) : <p className="hint">No distribution entries yet — import a repo above,
          or run <code>raxor setup --skills &lt;git-url&gt; --confirm</code>.</p>}
      </div>
      {sources.length ? (
        <div data-slot="distribution-sources">
          {sources.map((s: any, i: number) => (
            <p key={i} className="hint" style={{ wordBreak: "break-all" }}>
              source {s.kind} · {s.url} @{shortHash(s.commit)} · trust {s.trust}
            </p>))}
        </div>
      ) : null}
      {notice ? <p className="hint" role="status"
        data-slot="distribution-notice">{notice}</p> : null}
      {error ? <p className="hint" role="alert"
        data-slot="distribution-error">Distribution: {error}</p> : null}
    </div>
  );
}
