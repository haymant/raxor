import React, { useCallback, useEffect, useState } from "react";
import { type RestFn } from "./elements.js";

/**
 * RSI R5 packages (docs/PACKAGES.md): signed bundles of workflow
 * templates + script handlers + skills + prompts. Install is a
 * grant review — declared capabilities from the signed manifest
 * vs the grants actually approved (a subset; exceeding the
 * manifest is refused by the server, and runtime enforcement
 * holds the package to the granted subset). Provenance (signer,
 * fingerprint, digest, history) is shown for every install.
 * Signing uses the local key by default (X6); the private seed
 * never leaves the server. RestFn base already includes /api/v1.
 */

export function grantLabel(grant: string): string {
  if (grant === "network") return "network egress";
  if (grant === "workspace:read") return "read workspace files";
  if (grant === "workspace:write") return "write workspace files";
  if (grant === "mutating") return "mutating handlers (approval-gated)";
  if (grant === "agent_task") return "dispatch agent tasks";
  if (grant.startsWith("effect:")) {
    return `effect class ${grant.slice("effect:".length).replaceAll("_", " ")}`;
  }
  if (grant.startsWith("env:")) return `env var ${grant.slice(4)}`;
  if (grant.startsWith("secret_ref:")) {
    return `secret reference ${grant.slice("secret_ref:".length)}`;
  }
  return grant;
}

export function capabilitySummary(caps: any): string {
  if (!caps) return "no capabilities declared";
  const parts: string[] = [];
  for (const e of caps.effect_classes ?? []) parts.push(grantLabel(`effect:${e}`));
  if (caps.network) parts.push("network egress");
  if (caps.workspace && caps.workspace !== "none") {
    parts.push(grantLabel(`workspace:${caps.workspace}`));
  }
  for (const name of caps.env ?? []) parts.push(grantLabel(`env:${name}`));
  if (caps.mutating) parts.push("mutating");
  if (caps.agent_task) parts.push("agent tasks");
  for (const name of caps.secret_refs ?? []) {
    parts.push(grantLabel(`secret_ref:${name}`));
  }
  return parts.length ? parts.join(" · ") : "no effects (pure data)";
}

export function previewSummary(preview: any): string {
  if (!preview) return "";
  const counts = preview.content_counts ?? {};
  const signer = preview.signature_status === "valid"
    ? `signed by ${preview.signer ?? "unknown"} ` +
      `(fingerprint ${preview.signer_fingerprint ?? "?"}, ` +
      `${preview.signer_trust === "local_key" ? "this server's key" : "unknown signer"})`
    : preview.signature_status === "unsigned"
      ? "UNSIGNED — install will be refused"
      : "SIGNATURE INVALID — tampered bundle, install will be refused";
  return `${preview.name} ${preview.version} · ${counts.templates ?? 0} template(s), ` +
    `${counts.handlers ?? 0} handler(s), ${counts.skills ?? 0} skill(s), ` +
    `${counts.prompts ?? 0} prompt(s) · ${signer} · ${preview.relation}`;
}

export function provenanceSummary(install: any): string {
  const p = install?.provenance ?? {};
  return `${install?.name} ${install?.version} (${install?.status}) · ` +
    `digest ${String(install?.digest ?? "").slice(0, 12)}… · ` +
    `signer ${p.signer ?? "unknown"} fingerprint ${p.signer_fingerprint ?? "?"} · ` +
    `signature ${p.signature_status ?? "?"} · ` +
    `granted: ${(install?.granted_capabilities ?? []).join(", ") || "none"}`;
}

export function toggleGrant(granted: string[], grant: string): string[] {
  return granted.includes(grant)
    ? granted.filter((g) => g !== grant)
    : [...granted, grant].sort();
}

export function parseBundleText(text: string): any {
  const parsed = JSON.parse(text);
  // Accept either the bundle itself or an export response.
  return parsed?.bundle ?? parsed;
}

async function readJson(res: Response): Promise<any> {
  return res.json().catch(() => null);
}

function errorText(body: any, fallback: string): string {
  return body?.error ?? body?.message ?? fallback;
}

export function PackagesPanel({ rest }: { rest: RestFn }) {
  const [key, setKey] = useState<any>(null);
  const [installs, setInstalls] = useState<any[]>([]);
  const [templates, setTemplates] = useState<any[]>([]);
  const [prompts, setPrompts] = useState<any[]>([]);
  const [busy, setBusy] = useState("");
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  // Export form.
  const [expName, setExpName] = useState("com.example.package");
  const [expVersion, setExpVersion] = useState("1.0.0");
  const [expDescription, setExpDescription] = useState("");
  const [expTemplate, setExpTemplate] = useState("");
  const [expPrompt, setExpPrompt] = useState("");
  const [expSkillName, setExpSkillName] = useState("");
  const [expSkillBody, setExpSkillBody] = useState("");
  // Install review.
  const [bundleText, setBundleText] = useState("");
  const [preview, setPreview] = useState<any>(null);
  const [granted, setGranted] = useState<string[]>([]);

  const refresh = useCallback(async () => {
    const [k, p, t, pr] = await Promise.all([
      rest("/packages/signing-key").then(readJson).catch(() => null),
      rest("/packages").then(readJson).catch(() => null),
      rest("/workflow-templates").then(readJson).catch(() => null),
      rest("/saved-prompts").then(readJson).catch(() => null),
    ]);
    setKey(k);
    setInstalls(p?.items ?? []);
    setTemplates(t?.items ?? []);
    setPrompts(pr?.items ?? []);
  }, [rest]);

  useEffect(() => { void refresh(); }, [refresh]);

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

  const bundleFromText = () => {
    try {
      return parseBundleText(bundleText);
    } catch {
      throw new Error("bundle text is not valid JSON");
    }
  };

  const doPreview = () => void act("preview", async () => {
    const result = await call("/packages/preview", "POST",
      { bundle: bundleFromText() });
    setPreview(result);
    setGranted(result.requested_grants ?? []);
    return result.installable
      ? "Review the declared capabilities and grants, then approve or deny."
      : "This bundle is not installable — see the review below.";
  });

  const decide = (decision: "approve" | "deny", updateId?: string) =>
    void act(decision, async () => {
      const path = updateId ? `/packages/${updateId}/update` : "/packages/install";
      const result = await call(path, "POST", {
        bundle: bundleFromText(),
        decision,
        granted_capabilities: granted,
      });
      setPreview(null);
      return decision === "approve"
        ? `Installed ${result.name} ${result.version} with grants: ` +
          `${(result.granted_capabilities ?? []).join(", ") || "none"}.`
        : `Denied ${result.name} ${result.version}; nothing was installed ` +
          `(${result.decision ?? result.status}).`;
    });

  return (
    <div className="rx-dialog-content" aria-label="Packages (RSI R5)">
      <p className="hint">
        Signed packages bundle workflow templates, script handlers,
        skills, and prompts. Installing is a grant review: the
        package can never exceed the capabilities declared in its
        signed manifest, and at runtime it is held to the subset
        you approve here. Tampered or unsigned bundles are refused.
      </p>
      {error ? <p className="hint" role="alert">{error}</p> : null}
      {notice ? <p className="hint" role="status">{notice}</p> : null}

      <h3 className="rx-section-title">Signing key</h3>
      <p className="hint" data-slot="package-signing-key">
        {key?.exists
          ? `ed25519 local key · fingerprint ${key.fingerprint} · ${key.source}`
          : "No signing key yet — generate the local key (stored in the " +
            "lake, 0600; the seed never leaves the server) or set " +
            "RAXOR_PACKAGE_SIGNING_KEY_REF=env:NAME."}
      </p>
      {!key?.exists ? (
        <button type="button" disabled={busy !== ""}
          onClick={() => void act("keygen", async () => {
            const created = await call(
              "/packages/signing-key/generate", "POST", {});
            return `Signing key generated (fingerprint ${created.fingerprint}).`;
          })}>
          Generate signing key
        </button>
      ) : null}

      <h3 className="rx-section-title">Export a package</h3>
      <label className="field">
        <span>Package name</span>
        <input value={expName} aria-label="Package name"
          onChange={(e) => setExpName(e.target.value)} />
      </label>
      <label className="field">
        <span>Version</span>
        <input value={expVersion} aria-label="Package version"
          onChange={(e) => setExpVersion(e.target.value)} />
      </label>
      <label className="field">
        <span>Description</span>
        <input value={expDescription} aria-label="Package description"
          onChange={(e) => setExpDescription(e.target.value)} />
      </label>
      <label className="field">
        <span>Workflow template</span>
        <select value={expTemplate} aria-label="Export template"
          onChange={(e) => setExpTemplate(e.target.value)}>
          <option value="">(none)</option>
          {templates.map((t) => (
            <option key={t.id} value={t.id}>{t.name}</option>
          ))}
        </select>
      </label>
      <label className="field">
        <span>Saved prompt</span>
        <select value={expPrompt} aria-label="Export prompt"
          onChange={(e) => setExpPrompt(e.target.value)}>
          <option value="">(none)</option>
          {prompts.map((p) => (
            <option key={p.id} value={p.id}>{p.title}</option>
          ))}
        </select>
      </label>
      <label className="field">
        <span>Skill name (optional)</span>
        <input value={expSkillName} aria-label="Skill name"
          onChange={(e) => setExpSkillName(e.target.value)} />
      </label>
      <label className="field">
        <span>Skill body</span>
        <textarea value={expSkillBody} rows={3} aria-label="Skill body"
          onChange={(e) => setExpSkillBody(e.target.value)} />
      </label>
      <button type="button" disabled={busy !== "" || !expName.trim()}
        onClick={() => void act("export", async () => {
          const exported = await call("/packages/export", "POST", {
            name: expName.trim(),
            version: expVersion.trim(),
            description: expDescription,
            template_ids: expTemplate ? [expTemplate] : [],
            prompt_ids: expPrompt ? [expPrompt] : [],
            skills: expSkillName.trim()
              ? [{ name: expSkillName.trim(), description: "",
                   body: expSkillBody }]
              : [],
          });
          setBundleText(JSON.stringify(exported.bundle, null, 2));
          setPreview(null);
          return `Exported and signed ${expName} ${expVersion} ` +
            `(digest ${String(exported.digest).slice(0, 12)}…, grants: ` +
            `${(exported.requested_grants ?? []).join(", ") || "none"}). ` +
            "The bundle JSON is in the install box below.";
        })}>
        Export signed package
      </button>

      <h3 className="rx-section-title">Install / update (grant review)</h3>
      <label className="field">
        <span>Package bundle JSON</span>
        <textarea value={bundleText} rows={8} aria-label="Package bundle JSON"
          placeholder='{"schema": "raxor.package.v1", …}'
          onChange={(e) => { setBundleText(e.target.value); setPreview(null); }} />
      </label>
      <label className="field">
        <span>…or load a bundle file</span>
        <input type="file" accept=".json,application/json"
          aria-label="Package bundle file"
          onChange={(e) => {
            const file = e.target.files?.[0];
            if (file) {
              void file.text().then((text) => {
                setBundleText(text);
                setPreview(null);
              });
            }
          }} />
      </label>
      <button type="button" disabled={busy !== "" || !bundleText.trim()}
        onClick={doPreview}>
        Preview grant review
      </button>
      {preview ? (
        <div data-slot="package-preview">
          <p className="hint" role="status">{previewSummary(preview)}</p>
          <p className="hint">
            Declared capabilities: {capabilitySummary(preview.declared_capabilities)}
          </p>
          <p className="hint">
            Derived from contents: {capabilitySummary(preview.derived_capabilities)}
          </p>
          <p className="hint">
            Digest {String(preview.digest).slice(0, 16)}… · relation:{" "}
            {preview.relation}
            {preview.existing_install
              ? ` (installed ${preview.existing_install.version}, ` +
                `${preview.existing_install.status})`
              : ""}
          </p>
          {(preview.errors ?? []).map((e: any, i: number) => (
            <p className="hint" role="alert" key={i}>
              {e.code}: {e.message}
            </p>
          ))}
          <fieldset>
            <legend>Grants to approve (subset of declared)</legend>
            {(preview.requested_grants ?? []).map((grant: string) => (
              <label key={grant} className="field">
                <input type="checkbox"
                  aria-label={`Grant ${grant}`}
                  checked={granted.includes(grant)}
                  onChange={() => setGranted(toggleGrant(granted, grant))} />
                <span>{grant} — {grantLabel(grant)}</span>
              </label>
            ))}
            {(preview.requested_grants ?? []).length === 0
              ? <p className="hint">No capabilities requested.</p> : null}
          </fieldset>
          <button type="button"
            disabled={busy !== "" || !preview.installable}
            onClick={() => decide("approve",
              preview.relation === "update" || preview.relation === "same"
                ? preview.existing_install?.id
                : undefined)}>
            Approve install with selected grants
          </button>
          <button type="button" disabled={busy !== ""}
            onClick={() => decide("deny",
              preview.existing_install?.id)}>
            Deny
          </button>
        </div>
      ) : null}

      <h3 className="rx-section-title">Installed packages</h3>
      {installs.length === 0
        ? <p className="hint">No packages installed.</p>
        : installs.map((install) => (
          <div key={install.id} data-slot="package-install">
            <p>{provenanceSummary(install)}</p>
            <p className="hint">
              Declared: {capabilitySummary(install.declared_capabilities)}
              {" · "}contents: {(install.contents ?? [])
                .map((c: any) => `${c.kind}:${c.content_key}`).join(", ") || "none"}
            </p>
            <button type="button" disabled={busy !== ""}
              onClick={() => void act("stored-export", async () => {
                const stored = await call(
                  `/packages/${install.id}/export`, "GET");
                setBundleText(JSON.stringify(stored.bundle, null, 2));
                setPreview(null);
                return `Stored bundle for ${install.name} loaded above.`;
              })}>
              Show stored bundle
            </button>
            {install.status === "installed" ? (
              <button type="button" disabled={busy !== ""}
                aria-label={`Remove ${install.name}`}
                onClick={() => void act("remove", async () => {
                  const removed = await call(
                    `/packages/${install.id}`, "DELETE");
                  return `Removed ${removed.name}; grants revoked, ` +
                    "templates archived, prompts/skills deleted.";
                })}>
                Remove
              </button>
            ) : null}
          </div>
        ))}
      <button type="button" className="ghost-btn" disabled={busy !== ""}
        onClick={() => void refresh()}>
        Refresh packages
      </button>
    </div>
  );
}
