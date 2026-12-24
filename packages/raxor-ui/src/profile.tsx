import React, { useCallback, useEffect, useState } from "react";
import type { RestFn } from "./elements.js";

/**
 * D6 profile/policy editor. Saving a profile or an approval policy
 * creates a NEW revision server-side (PATCH = new revision); runs
 * already started keep the profile_revision they recorded.
 * Profile edits need run scope, policy edits approve scope (server
 * enforces; a 403 is surfaced, never worked around).
 *
 * API-key admin stays CLI/REST with the admin header: this panel
 * only lists keys read-only (id/name/scopes/expiry) when the
 * current key has admin scope. The admin key is never asked for,
 * stored, or sent by the browser.
 */
export const POLICY_RULES = [
  { key: "readOnly", label: "Read-only tools" },
  { key: "mutating", label: "Mutating tools" },
  { key: "shell", label: "Shell" },
  { key: "network", label: "Network" },
  { key: "extraDir", label: "Outside workspace" },
] as const;

export type PolicyRuleValue = "allow" | "approval" | "deny";
export const POLICY_RULE_VALUES: PolicyRuleValue[] =
  ["allow", "approval", "deny"];

const DEFAULT_RULES: Record<string, PolicyRuleValue> = {
  readOnly: "allow", mutating: "approval", shell: "approval",
  network: "approval", extraDir: "approval",
};

/** Fill missing/invalid rule values with the seeded defaults so the
 *  editor always shows a complete, valid rule set. */
export function normalizeRules(
  rules: any,
): Record<string, PolicyRuleValue> {
  const src = typeof rules === "string"
    ? (() => { try { return JSON.parse(rules); } catch { return {}; } })()
    : (rules ?? {});
  const out: Record<string, PolicyRuleValue> = {};
  for (const { key } of POLICY_RULES) {
    out[key] = POLICY_RULE_VALUES.includes(src?.[key])
      ? src[key] : DEFAULT_RULES[key];
  }
  return out;
}

const items = (d: any): any[] => (Array.isArray(d) ? d : (d?.items ?? []));

export function ProfilePolicyPanel({ rest, profileId, agents, onProfileSaved }: {
  rest: RestFn;
  profileId: string;
  agents: { id: string; name?: string; transport?: string }[];
  onProfileSaved?: (profile: any) => void;
}) {
  const [profile, setProfile] = useState<any>(null);
  const [policies, setPolicies] = useState<any[]>([]);
  const [policyId, setPolicyId] = useState("");
  const [rules, setRules] = useState<Record<string, PolicyRuleValue>>(
    () => normalizeRules(null));
  const [name, setName] = useState("");
  const [description, setDescription] = useState("");
  const [modelId, setModelId] = useState("");
  const [instructions, setInstructions] = useState("");
  const [agentId, setAgentId] = useState("");
  const [notice, setNotice] = useState("");
  const [error, setError] = useState("");
  const [apiKeys, setApiKeys] = useState<any[] | null>(null);
  const [apiKeysForbidden, setApiKeysForbidden] = useState(false);

  const load = useCallback(async () => {
    const [pr, polr, kr] = await Promise.all([
      rest(`/profiles/${encodeURIComponent(profileId)}`).catch(() => null),
      rest("/approval-policies").catch(() => null),
      rest("/api-keys").catch(() => null),
    ]);
    if (pr?.ok) {
      const p = await pr.json();
      setProfile(p);
      setName(p.name ?? ""); setDescription(p.description ?? "");
      setModelId(p.model_id ?? ""); setInstructions(p.instructions ?? "");
      setAgentId(p.agent_id ?? "");
      setPolicyId(p.approval_policy_id ?? "default");
    }
    if (polr?.ok) setPolicies(items(await polr.json()));
    if (kr?.ok) { setApiKeys(items(await kr.json())); setApiKeysForbidden(false); }
    else if (kr && (kr.status === 401 || kr.status === 403)) {
      setApiKeys(null); setApiKeysForbidden(true);
    }
  }, [rest, profileId]);
  useEffect(() => { void load(); }, [load]);

  // Rules editor follows the selected policy.
  useEffect(() => {
    const pol = policies.find((p) => p.id === policyId);
    if (pol) setRules(normalizeRules(pol.rules_json ?? pol.rules));
  }, [policies, policyId]);
  const policy = policies.find((p) => p.id === policyId);

  const fail = async (r: Response, what: string) => {
    const detail = await r.json().catch(() => ({}));
    setError(detail?.error
      ? `${what}: ${detail.error}`
      : `${what} failed (${r.status})${r.status === 403
          ? " — your API key lacks the required scope" : ""}`);
  };

  const saveProfile = async () => {
    setError(""); setNotice("");
    const r = await rest(`/profiles/${encodeURIComponent(profileId)}`, {
      method: "PATCH",
      body: JSON.stringify({
        name: name.trim(), description: description || null,
        model_id: modelId.trim() || null,
        instructions: instructions || null,
        agent_id: agentId, approval_policy_id: policyId,
      }),
    });
    if (!r.ok) { await fail(r, "Save profile"); return; }
    const saved = await r.json();
    setProfile(saved);
    setNotice(`Profile saved as revision ${saved.revision}. `
      + "Existing runs keep their recorded revision.");
    onProfileSaved?.(saved);
  };

  const savePolicy = async () => {
    setError(""); setNotice("");
    const r = await rest(
      `/approval-policies/${encodeURIComponent(policyId)}`, {
        method: "PATCH",
        body: JSON.stringify({ rules }),
      });
    if (!r.ok) { await fail(r, "Save policy"); return; }
    const saved = await r.json();
    setPolicies((ps) => ps.map((p) => p.id === saved.id ? saved : p));
    setNotice(`Approval policy “${policyId}” saved as revision `
      + `${saved.revision}. Existing runs/approvals are unchanged.`);
  };

  if (!profile) return <p className="hint">Loading profile…</p>;
  return (
    <div aria-label="Agent details">
      <dl className="rx-spec">
        <dt>Profile</dt><dd>{profile.id} · rev {profile.revision}</dd>
        <dt>Agent</dt><dd>{agentId || "—"}</dd>
      </dl>
      <p className="hint">
        Saving creates a new revision; old runs keep the revision they
        started with. ⌘K opens the command palette.
      </p>
      <label className="field">
        <span>Profile name</span>
        <input value={name} onChange={(e) => setName(e.target.value)}
          aria-label="Profile name" />
      </label>
      <label className="field">
        <span>Description</span>
        <input value={description}
          onChange={(e) => setDescription(e.target.value)}
          aria-label="Profile description" />
      </label>
      <label className="field">
        <span>Agent</span>
        <select value={agentId} onChange={(e) => setAgentId(e.target.value)}
          aria-label="Profile agent">
          {agents.map((a) => (
            <option key={a.id} value={a.id}>{a.name ?? a.id}</option>
          ))}
          {agentId && !agents.some((a) => a.id === agentId)
            ? <option value={agentId}>{agentId}</option> : null}
        </select>
      </label>
      <label className="field">
        <span>Model id (blank = agent default)</span>
        <input value={modelId} onChange={(e) => setModelId(e.target.value)}
          aria-label="Profile model" placeholder="(agent default)" />
      </label>
      <label className="field">
        <span>Instructions</span>
        <textarea value={instructions} rows={3}
          onChange={(e) => setInstructions(e.target.value)}
          aria-label="Profile instructions" />
      </label>
      <label className="field">
        <span>Approval policy</span>
        <select value={policyId} onChange={(e) => setPolicyId(e.target.value)}
          aria-label="Approval policy">
          {policies.map((p) => (
            <option key={p.id} value={p.id}>
              {p.name ?? p.id} · rev {p.revision}
            </option>
          ))}
          {policyId && !policies.some((p) => p.id === policyId)
            ? <option value={policyId}>{policyId}</option> : null}
        </select>
      </label>
      <button type="button" className="btn btn-primary"
        disabled={!name.trim()} onClick={() => void saveProfile()}>
        Save profile (new revision)
      </button>

      <h3 className="rx-editor-head">
        Approval policy rules{policy ? ` · rev ${policy.revision}` : ""}
      </h3>
      {POLICY_RULES.map(({ key, label }) => (
        <label className="field" key={key}>
          <span>{label}</span>
          <select value={rules[key]} aria-label={`Policy rule ${key}`}
            onChange={(e) => setRules((r) => ({
              ...r, [key]: e.target.value as PolicyRuleValue }))}>
            {POLICY_RULE_VALUES.map((v) => (
              <option key={v} value={v}>{v}</option>
            ))}
          </select>
        </label>
      ))}
      <button type="button" className="btn btn-primary"
        onClick={() => void savePolicy()}>
        Save policy (new revision)
      </button>

      <h3 className="rx-editor-head">API keys (read-only)</h3>
      {apiKeys ? (
        <ul className="rx-api-keys" data-slot="api-keys-readonly">
          {apiKeys.map((k) => (
            <li key={k.id}>
              <code>{k.id}</code> {k.name ?? ""}
              <span className="muted"> · scopes{" "}
                {(Array.isArray(k.scopes_json) ? k.scopes_json : []).join(", ")}
                {k.expires_at ? ` · expires ${String(k.expires_at).slice(0, 10)}` : ""}
                {k.revoked_at ? " · revoked" : ""}
              </span>
            </li>
          ))}
          {!apiKeys.length ? <li className="muted">No keys.</li> : null}
        </ul>
      ) : (
        <p className="hint">
          {apiKeysForbidden
            ? "Key list requires admin scope. " : ""}
          API-key administration stays in the CLI/REST with the admin
          header — the admin key is never entered, stored, or sent by
          this browser UI.
        </p>
      )}
      {notice ? <p className="hint" role="status">{notice}</p> : null}
      {error ? <p className="rx-error" role="alert">{error}</p> : null}
    </div>
  );
}
