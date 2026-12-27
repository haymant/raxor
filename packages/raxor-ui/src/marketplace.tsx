import React, { useCallback, useEffect, useState } from "react";
import { type RestFn } from "./elements.js";
import {
  capabilitySummary, grantLabel, previewSummary, toggleGrant,
} from "./packages.js";

/**
 * RSI R7 federated marketplace (docs/MARKETPLACE.md): discovery
 * over owner-added index sources (git repo / local index file /
 * http(s) index URL) — no central hosting. Refresh caches
 * bundle-verified provenance (signer, fingerprint, digest,
 * declared capabilities, trust label); search/filter reads the
 * cache. Installing is never automatic: Preview hands the exact
 * bundle to the R5 grant review below, and approve/deny goes
 * through POST /packages/install (or /packages/{id}/update).
 * RestFn base already includes /api/v1.
 */

export function trustBadge(entry: any): string {
  return entry?.trust_label_text ?? entry?.trust_label ?? "unknown trust";
}

export function relationLabel(entry: any): string {
  switch (entry?.install_relation) {
    case "installed_same": return "installed (this version)";
    case "update_available":
      return `update available (installed ${entry.installed?.version})`;
    case "installed_newer":
      return `installed newer ${entry.installed?.version}`;
    case "installed_different_digest":
      return "installed same version, different digest";
    default: return "not installed";
  }
}

export function entrySummary(entry: any): string {
  if (!entry) return "";
  const signer = entry.signer
    ? `signer ${entry.signer} fingerprint ${entry.signer_fingerprint ?? "?"}`
    : "no signer";
  return `${entry.name} ${entry.version} · ${trustBadge(entry)} · ${signer} · ` +
    `digest ${String(entry.digest ?? "—").slice(0, 12)}… · ` +
    `declared: ${entry.declared_effects ?? capabilitySummary(entry.declared_capabilities)} · ` +
    `${relationLabel(entry)}${entry.stale ? " · STALE cache" : ""}`;
}

export function sourceSummary(source: any): string {
  if (!source) return "";
  const bits = [
    `${source.name} (${source.kind})`,
    source.location,
    source.ref_name ? `ref ${source.ref_name}` : null,
    source.commit_sha ? `commit ${String(source.commit_sha).slice(0, 12)}` : null,
    `status ${source.status}`,
    `${source.entry_count ?? 0} entries`,
    source.enabled === false ? "disabled" : null,
    source.stale ? "stale" : null,
    source.last_error ? `error: ${source.last_error}` : null,
  ].filter(Boolean);
  return bits.join(" · ");
}

export interface EntrySearch {
  q: string; tag: string; trust: string; effect: string;
  installableOnly: boolean;
}

export function entriesQuery(search: EntrySearch): string {
  const params = new URLSearchParams();
  if (search.q.trim()) params.set("q", search.q.trim());
  if (search.tag.trim()) params.set("tag", search.tag.trim());
  if (search.trust) params.set("trust", search.trust);
  if (search.effect) params.set("effect", search.effect);
  if (search.installableOnly) params.set("installable", "true");
  const qs = params.toString();
  return qs ? `/marketplace/entries?${qs}` : "/marketplace/entries";
}

export function buildSourceBody(form: {
  name: string; kind: string; location: string; ref: string;
  indexPath: string;
}): any {
  const body: any = {
    kind: form.kind,
    location: form.location.trim(),
    refresh: true,
  };
  if (form.name.trim()) body.name = form.name.trim();
  if (form.kind === "git" && form.ref.trim()) body.ref = form.ref.trim();
  if (form.indexPath.trim() && form.indexPath.trim() !== "raxor-index.json") {
    body.index_path = form.indexPath.trim();
  }
  return body;
}

async function readJson(res: Response): Promise<any> {
  return res.json().catch(() => null);
}

function errorText(body: any, fallback: string): string {
  return body?.error ?? body?.message ?? fallback;
}

export function MarketplacePanel({ rest }: { rest: RestFn }) {
  const [sources, setSources] = useState<any[]>([]);
  const [entries, setEntries] = useState<any[]>([]);
  const [busy, setBusy] = useState("");
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  // Add-source form.
  const [srcName, setSrcName] = useState("");
  const [srcKind, setSrcKind] = useState("git");
  const [srcLocation, setSrcLocation] = useState("");
  const [srcRef, setSrcRef] = useState("");
  const [srcIndexPath, setSrcIndexPath] = useState("raxor-index.json");
  // Discovery search/filter.
  const [search, setSearch] = useState<EntrySearch>({
    q: "", tag: "", trust: "", effect: "", installableOnly: false,
  });
  // Grant-review handoff.
  const [handoff, setHandoff] = useState<any>(null);
  const [granted, setGranted] = useState<string[]>([]);

  const refresh = useCallback(async (nextSearch?: EntrySearch) => {
    const [s, e] = await Promise.all([
      rest("/marketplace/sources").then(readJson).catch(() => null),
      rest(entriesQuery(nextSearch ?? search)).then(readJson).catch(() => null),
    ]);
    setSources(s?.items ?? []);
    setEntries(e?.items ?? []);
  }, [rest, search]);

  useEffect(() => { void refresh(); }, [rest]); // initial load only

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

  const call = async (path: string, method: string, body?: any) => {
    const res = await rest(path, {
      method,
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    const parsed = await readJson(res);
    if (!res.ok) throw new Error(errorText(parsed, `${path} failed (${res.status})`));
    return parsed;
  };

  const doSearch = () => void act("search", async () => {
    await refresh(search);
    return "Discovery cache searched (refresh sources for newer indexes).";
  });

  const doPreview = (entry: any) => void act("preview", async () => {
    const result = await call(
      `/marketplace/entries/${entry.id}/preview`, "POST", {});
    setHandoff(result);
    setGranted(result.preview?.requested_grants ?? []);
    return result.preview?.installable
      ? "Grant review: check signer, digest and declared effects, " +
        "then approve or deny. Nothing is installed yet."
      : "This entry is not installable — see the review below.";
  });

  const decide = (decision: "approve" | "deny") => void act(decision, async () => {
    const preview = handoff.preview;
    const updateId = (preview.relation === "update" || preview.relation === "same")
      ? preview.existing_install?.id
      : undefined;
    const path = updateId ? `/packages/${updateId}/update` : "/packages/install";
    const result = await call(path, "POST", {
      bundle: handoff.bundle,
      decision,
      granted_capabilities: granted,
    });
    setHandoff(null);
    return decision === "approve"
      ? `Installed ${result.name} ${result.version} with grants: ` +
        `${(result.granted_capabilities ?? []).join(", ") || "none"}.`
      : `Denied ${result.name} ${result.version}; nothing was installed.`;
  });

  return (
    <div className="rx-dialog-content" aria-label="Marketplace (RSI R7)">
      <p className="hint">
        Federated discovery: add index sources you choose (a git
        repo, a local index file, or an http(s) index URL) — there
        is no central marketplace host. Provenance below comes
        from each signed bundle, not from index claims. Installing
        always goes through the R5 grant review; discovery and
        preview never install anything.
      </p>
      {error ? <p className="hint" role="alert">{error}</p> : null}
      {notice ? <p className="hint" role="status">{notice}</p> : null}

      <h3 className="rx-section-title">Discovery sources</h3>
      {sources.length === 0
        ? <p className="hint">No sources yet — add one below.</p>
        : sources.map((source) => (
          <div key={source.id} data-slot="marketplace-source">
            <p>{sourceSummary(source)}</p>
            <button type="button" disabled={busy !== ""}
              aria-label={`Refresh ${source.name}`}
              onClick={() => void act("refresh-source", async () => {
                const refreshed = await call(
                  `/marketplace/sources/${source.id}/refresh`, "POST", {});
                return refreshed.status === "ok"
                  ? `Refreshed ${refreshed.name}: ${refreshed.entry_count} entries.`
                  : `Refresh failed for ${refreshed.name}: ` +
                    `${refreshed.last_error} (previous cache kept).`;
              })}>
              Refresh
            </button>
            <button type="button" disabled={busy !== ""}
              aria-label={`${source.enabled === false ? "Enable" : "Disable"} ${source.name}`}
              onClick={() => void act("toggle-source", async () => {
                await call(`/marketplace/sources/${source.id}`, "PATCH",
                  { enabled: source.enabled === false });
                return `${source.name} ${source.enabled === false ? "enabled" : "disabled"}.`;
              })}>
              {source.enabled === false ? "Enable" : "Disable"}
            </button>
            <button type="button" disabled={busy !== ""}
              aria-label={`Remove source ${source.name}`}
              onClick={() => void act("remove-source", async () => {
                await call(`/marketplace/sources/${source.id}`, "DELETE");
                return `Removed source ${source.name}; installed packages are untouched.`;
              })}>
              Remove source
            </button>
          </div>
        ))}
      <button type="button" className="ghost-btn" disabled={busy !== ""}
        onClick={() => void act("refresh-all", async () => {
          const result = await call("/marketplace/refresh", "POST", {});
          const failed = (result.items ?? []).filter((s: any) => s.status !== "ok");
          return failed.length
            ? `Refreshed with ${failed.length} failing source(s); their caches were kept.`
            : "All sources refreshed.";
        })}>
        Refresh all sources
      </button>

      <h3 className="rx-section-title">Add a source</h3>
      <label className="field">
        <span>Source name (optional)</span>
        <input value={srcName} aria-label="Source name"
          onChange={(e) => setSrcName(e.target.value)} />
      </label>
      <label className="field">
        <span>Source kind</span>
        <select value={srcKind} aria-label="Source kind"
          onChange={(e) => setSrcKind(e.target.value)}>
          <option value="git">git repo (path, bare repo, or URL)</option>
          <option value="file">local index file / directory</option>
          <option value="http">http(s) index URL</option>
        </select>
      </label>
      <label className="field">
        <span>Location</span>
        <input value={srcLocation} aria-label="Source location"
          placeholder={srcKind === "http"
            ? "https://example.com/raxor-index.json"
            : srcKind === "git"
              ? "/path/to/index.git or https://…/index.git"
              : "/path/to/index-dir"}
          onChange={(e) => setSrcLocation(e.target.value)} />
      </label>
      {srcKind === "git" ? (
        <label className="field">
          <span>Git ref (branch/tag/commit, blank = HEAD)</span>
          <input value={srcRef} aria-label="Git ref"
            onChange={(e) => setSrcRef(e.target.value)} />
        </label>
      ) : null}
      <label className="field">
        <span>Index path in source</span>
        <input value={srcIndexPath} aria-label="Index path"
          onChange={(e) => setSrcIndexPath(e.target.value)} />
      </label>
      <button type="button" disabled={busy !== "" || !srcLocation.trim()}
        onClick={() => void act("add-source", async () => {
          const created = await call("/marketplace/sources", "POST",
            buildSourceBody({
              name: srcName, kind: srcKind, location: srcLocation,
              ref: srcRef, indexPath: srcIndexPath,
            }));
          return created.status === "ok"
            ? `Added ${created.name}: ${created.entry_count} entries discovered.`
            : `Added ${created.name}, but refresh failed: ${created.last_error}`;
        })}>
        Add source and refresh
      </button>

      <h3 className="rx-section-title">Discover packages</h3>
      <label className="field">
        <span>Search</span>
        <input value={search.q} aria-label="Search packages"
          placeholder="name, description, author, tag…"
          onChange={(e) => setSearch({ ...search, q: e.target.value })} />
      </label>
      <label className="field">
        <span>Tag</span>
        <input value={search.tag} aria-label="Filter by tag"
          onChange={(e) => setSearch({ ...search, tag: e.target.value })} />
      </label>
      <label className="field">
        <span>Trust</span>
        <select value={search.trust} aria-label="Filter by trust"
          onChange={(e) => setSearch({ ...search, trust: e.target.value })}>
          <option value="">any trust</option>
          <option value="signed">signed (any signer)</option>
          <option value="signed_local_key">signed · this server's key</option>
          <option value="signed_unknown_signer">signed · unknown signer</option>
          <option value="unsigned">unsigned</option>
          <option value="invalid_signature">invalid signature</option>
        </select>
      </label>
      <label className="field">
        <span>Declared effect class</span>
        <select value={search.effect} aria-label="Filter by effect class"
          onChange={(e) => setSearch({ ...search, effect: e.target.value })}>
          <option value="">any effect</option>
          <option value="pure">pure</option>
          <option value="local_idempotent">local idempotent</option>
          <option value="external_non_idempotent">external non-idempotent</option>
        </select>
      </label>
      <label className="field">
        <input type="checkbox" aria-label="Installable only"
          checked={search.installableOnly}
          onChange={(e) => setSearch({ ...search, installableOnly: e.target.checked })} />
        <span>Installable only</span>
      </label>
      <button type="button" disabled={busy !== ""} onClick={doSearch}>
        Search discovery cache
      </button>

      {entries.length === 0
        ? <p className="hint">No packages discovered. Add/refresh a source, or widen the search.</p>
        : entries.map((entry) => (
          <div key={entry.id} data-slot="marketplace-entry">
            <p>{entrySummary(entry)}</p>
            <p className="hint">
              {entry.description}
              {entry.author ? ` · by ${entry.author}` : ""}
              {(entry.tags ?? []).length ? ` · tags: ${entry.tags.join(", ")}` : ""}
              {entry.license ? ` · ${entry.license}` : ""}
            </p>
            <p className="hint">
              Source: {entry.source?.name} ({entry.source?.kind}){" "}
              {entry.source?.location}
              {entry.source?.commit_sha
                ? ` @ ${String(entry.source.commit_sha).slice(0, 12)}` : ""}
              {" · "}contents: {(entry.contents ?? [])
                .map((c: any) => `${c.kind}:${c.key}`).join(", ") || "none"}
            </p>
            {(entry.errors ?? []).map((e: any, i: number) => (
              <p className="hint" role="alert" key={i}>{e.code}: {e.message}</p>
            ))}
            <button type="button" disabled={busy !== ""}
              aria-label={`Preview ${entry.name} ${entry.version}`}
              onClick={() => doPreview(entry)}>
              Preview grant review
            </button>
          </div>
        ))}

      {handoff ? (
        <div data-slot="marketplace-preview">
          <h3 className="rx-section-title">Install grant review (R5)</h3>
          <p className="hint" role="status">{previewSummary(handoff.preview)}</p>
          <p className="hint">
            Declared capabilities:{" "}
            {capabilitySummary(handoff.preview.declared_capabilities)}
          </p>
          <p className="hint">
            Digest {String(handoff.preview.digest).slice(0, 16)}… ·{" "}
            source {handoff.entry.source?.name} ({handoff.entry.source?.kind}){" "}
            {handoff.entry.source?.location} · relation: {handoff.preview.relation}
          </p>
          {(handoff.preview.errors ?? []).map((e: any, i: number) => (
            <p className="hint" role="alert" key={i}>{e.code}: {e.message}</p>
          ))}
          <fieldset>
            <legend>Grants to approve (subset of declared)</legend>
            {(handoff.preview.requested_grants ?? []).map((grant: string) => (
              <label key={grant} className="field">
                <input type="checkbox" aria-label={`Grant ${grant}`}
                  checked={granted.includes(grant)}
                  onChange={() => setGranted(toggleGrant(granted, grant))} />
                <span>{grant} — {grantLabel(grant)}</span>
              </label>
            ))}
            {(handoff.preview.requested_grants ?? []).length === 0
              ? <p className="hint">No capabilities requested.</p> : null}
          </fieldset>
          <button type="button"
            disabled={busy !== "" || !handoff.preview.installable}
            onClick={() => decide("approve")}>
            Approve install with selected grants
          </button>
          <button type="button" disabled={busy !== ""}
            onClick={() => decide("deny")}>
            Deny
          </button>
        </div>
      ) : null}
    </div>
  );
}
