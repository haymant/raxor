import React, { useCallback, useEffect, useState } from "react";
import type { RestFn } from "./elements.js";
import { InfoTip, SectionTitle } from "./info.js";
import {
  EMPTY_LLM_DRAFT, LlmFields, isLlmProfile, llmDraftError,
  llmDraftFromProfile, llmExecutorFields, llmPresetLabel,
  type LlmDraft,
} from "./llm.js";
export { isLlmProfile } from "./llm.js";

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

export type ExecutorKind = "acp" | "workflow" | "llm";
export type WorkflowRevisionPolicy = "latest" | "pinned";

/** Normalize a profile row's executor fields (pre-0017 rows and
 *  ACP profiles read as acp/latest). */
export function profileExecutor(profile: any): {
  executorKind: ExecutorKind;
  workflowTemplateId: string;
  workflowRevisionPolicy: WorkflowRevisionPolicy;
  workflowTemplateRevisionId: string;
  llm: LlmDraft;
} {
  return {
    executorKind: profile?.executor_kind === "workflow" ? "workflow"
      : profile?.executor_kind === "llm" ? "llm" : "acp",
    workflowTemplateId: profile?.workflow_template_id ?? "",
    workflowRevisionPolicy:
      profile?.workflow_revision_policy === "pinned" ? "pinned" : "latest",
    workflowTemplateRevisionId:
      profile?.workflow_template_revision_id ?? "",
    llm: llmDraftFromProfile(profile),
  };
}

/** Provider icon inference (LI 2026-12-30): explicit profile
 *  icon wins; else infer from agent/preset/model so task badges
 *  are meaningful without configuration. */
export function profileIcon(profile: any): string {
  if (profile?.icon) return profile.icon;
  const agent = String(profile?.agent_id ?? "").toLowerCase();
  const model = String(profile?.llm_model ?? profile?.model_id ?? "")
    .toLowerCase();
  const preset = String(profile?.llm_preset ?? "").toLowerCase();
  const name = String(profile?.name ?? "").toLowerCase();
  const hay = `${agent} ${model} ${preset} ${name}`;
  if (hay.includes("copilot") || hay.includes("github")) return "🐙";
  if (hay.includes("opencode")) return "⌨️";
  if (hay.includes("qwen")) return "🐉";
  if (hay.includes("claude") || hay.includes("anthropic")) return "✳️";
  if (hay.includes("gpt") || hay.includes("openai")) return "🌀";
  if (hay.includes("gemini") || hay.includes("google")) return "♊";
  if (hay.includes("llama") || hay.includes("meta")) return "🦙";
  if (hay.includes("deepseek")) return "🐋";
  if (hay.includes("mistral")) return "🌬️";
  if (hay.includes("ollama")) return "🦙";
  if (profile?.executor_kind === "workflow") return "🔀";
  if (profile?.executor_kind === "llm") return "🧠";
  return "🤖";
}

export function isWorkflowProfile(profile: any): boolean {
  return profileExecutor(profile).executorKind === "workflow";
}

/** Dropdown label distinguishing workflow profiles (FilePlay /
 *  template) from ACP agent profiles (Copilot/OpenCode/fake). */
export function profileOptionLabel(profile: any): string {
  const name = profile?.name ?? profile?.id ?? "";
  if (isWorkflowProfile(profile)) {
    const tpl = profile.workflow_template_id;
    return `${name} · workflow${tpl ? ` (${tpl})` : ""}`;
  }
  if (isLlmProfile(profile)) {
    const detail = [llmPresetLabel(profile.llm_preset),
      profile.llm_model].filter(Boolean).join("/");
    return `${name} · llm${detail ? ` (${detail})` : ""}`;
  }
  return `${name}${profile?.agent_id ? ` · ${profile.agent_id}` : ""}`;
}

/** Save payload for the executor fields: workflow profiles carry
 *  template + revision policy and agent_id '' (server contract);
 *  ACP profiles keep their agent and clear the pin. */
export function executorSaveFields(input: {
  executorKind: ExecutorKind;
  agentId: string;
  workflowTemplateId: string;
  workflowRevisionPolicy: WorkflowRevisionPolicy;
  workflowTemplateRevisionId: string;
  llm?: LlmDraft;
}): Record<string, unknown> {
  // llm_* fields ride along for every kind (like the workflow pin
  // on ACP profiles) so switching kinds and back restores them;
  // a never-LLM profile sends explicit nulls.
  const llmFields = llmExecutorFields(input.llm ?? EMPTY_LLM_DRAFT);
  if (input.executorKind === "llm") {
    return {
      executor_kind: "llm",
      agent_id: "",
      workflow_template_id: input.workflowTemplateId || null,
      workflow_revision_policy: input.workflowRevisionPolicy,
      workflow_template_revision_id:
        input.workflowTemplateRevisionId || null,
      ...llmFields,
    };
  }
  if (input.executorKind === "workflow") {
    return {
      executor_kind: "workflow",
      agent_id: "",
      workflow_template_id: input.workflowTemplateId || null,
      workflow_revision_policy: input.workflowRevisionPolicy,
      workflow_template_revision_id:
        input.workflowRevisionPolicy === "pinned"
          ? input.workflowTemplateRevisionId || null : null,
      ...llmFields,
    };
  }
  return {
    executor_kind: "acp",
    agent_id: input.agentId,
    workflow_template_id: input.workflowTemplateId || null,
    workflow_revision_policy: input.workflowRevisionPolicy,
    // Preserved so switching back to workflow restores the pin.
    workflow_template_revision_id:
      input.workflowTemplateRevisionId || null,
    ...llmFields,
  };
}

export function ProfilePolicyPanel({ rest, profileId, agents, profiles,
  onSelectProfile, onProfileSaved, onAgentAdded }: {
  rest: RestFn;
  profileId: string;
  agents: { id: string; name?: string; transport?: string }[];
  /** All profiles, for the discoverable Edit list. */
  profiles?: any[];
  onSelectProfile?: (profileId: string) => void;
  onProfileSaved?: (profile: any) => void;
  onAgentAdded?: (agent: any) => void;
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
  const [executorKind, setExecutorKind] = useState<ExecutorKind>("acp");
  const [workflowTemplateId, setWorkflowTemplateId] = useState("");
  const [workflowRevisionPolicy, setWorkflowRevisionPolicy] =
    useState<WorkflowRevisionPolicy>("latest");
  const [workflowTemplateRevisionId, setWorkflowTemplateRevisionId] =
    useState("");
  const [llm, setLlm] = useState<LlmDraft>(EMPTY_LLM_DRAFT);
  const [icon, setIcon] = useState("");
  const [autoRole, setAutoRole] = useState("");
  const [strength, setStrength] = useState("");
  const [templates, setTemplates] = useState<any[]>([]);
  const [notice, setNotice] = useState("");
  const [error, setError] = useState("");
  const [serverInfo, setServerInfo] = useState<any>(null);
  const [apiKeys, setApiKeys] = useState<any[] | null>(null);
  const [apiKeysForbidden, setApiKeysForbidden] = useState(false);
  const [httpAgentName, setHttpAgentName] = useState("");
  const [httpAgentUrl, setHttpAgentUrl] = useState("");
  const [httpAgentKeyEnv, setHttpAgentKeyEnv] = useState("");
  const [httpAgentCwd, setHttpAgentCwd] = useState("");
  const [localAgents, setLocalAgents] = useState<any[]>([]);
  const allAgents = [...agents, ...localAgents.filter(
    (a) => !agents.some((x) => x.id === a.id))];

  async function addHttpAgent() {
    setError(""); setNotice("");
    const id = httpAgentName.trim().toLowerCase()
      .replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "");
    if (!id || !/^https?:\/\//.test(httpAgentUrl.trim())) {
      setError("HTTP ACP agent needs a name and http(s) URL");
      return;
    }
    if (!/\/acp\/v1\/[^/]+\/?$/.test(httpAgentUrl.trim())) {
      setError("URL must be the full ACP endpoint, e.g. https://<host>/acp/v1/copilot — host root alone will time out");
      return;
    }
    const r = await rest("/agents", {
      method: "POST",
      body: JSON.stringify({
        id, name: httpAgentName.trim(), transport: "remote-http",
        endpoint_ref: httpAgentUrl.trim(),
        env_refs_json: JSON.stringify({
          ...(httpAgentKeyEnv.trim()
            ? { api_key: `env:${httpAgentKeyEnv.trim()}` } : {}),
          ...(httpAgentCwd.trim() ? { cwd: httpAgentCwd.trim() } : {}),
        }),
        enabled: 1,
      }),
    }).catch(() => null);
    if (!r?.ok) {
      setError(`Add HTTP ACP agent failed (${r?.status ?? "network"})`);
      return;
    }
    const created = await r.json().catch(() => ({ id }));
    setLocalAgents((prev) => [...prev,
      { id: created.id ?? id, name: httpAgentName.trim(),
        transport: "remote-http" }]);
    setAgentId(created.id ?? id);
    setExecutorKind("acp");
    onAgentAdded?.({ id: created.id ?? id,
      name: httpAgentName.trim(), transport: "remote-http",
      endpoint_ref: httpAgentUrl.trim() });
    setNotice(`HTTP ACP agent added: ${httpAgentUrl.trim()} — save profile to use it, or pick it in the composer Profile pill`);
  }

  const load = useCallback(async () => {
    void rest("/server-info").then(async (r) => {
      if (r.ok) setServerInfo(await r.json());
    }).catch(() => undefined);
    const [pr, polr, kr, tr] = await Promise.all([
      rest(`/profiles/${encodeURIComponent(profileId)}`).catch(() => null),
      rest("/approval-policies").catch(() => null),
      rest("/api-keys").catch(() => null),
      // 404 when workflows are disabled: editor still works for ACP.
      rest("/workflow-templates").catch(() => null),
    ]);
    if (pr?.ok) {
      const p = await pr.json();
      setProfile(p);
      setName(p.name ?? ""); setDescription(p.description ?? "");
      setModelId(p.model_id ?? ""); setInstructions(p.instructions ?? "");
      setAgentId(p.agent_id ?? "");
      const exec = profileExecutor(p);
      setExecutorKind(exec.executorKind);
      setWorkflowTemplateId(exec.workflowTemplateId);
      setWorkflowRevisionPolicy(exec.workflowRevisionPolicy);
      setWorkflowTemplateRevisionId(exec.workflowTemplateRevisionId);
      setLlm(exec.llm);
      setIcon(p.icon ?? ""); setAutoRole(p.auto_role ?? "");
      setStrength(p.strength != null ? String(p.strength) : "");
      setPolicyId(p.approval_policy_id ?? "default");
    }
    // Archived templates are hidden from pickers (a profile already
    // pinned to one still shows its id via the fallback option).
    if (tr?.ok) {
      setTemplates(items(await tr.json()).filter((t: any) => !t.archived_at));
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
    if (executorKind === "llm") {
      const invalid = llmDraftError(llm);
      if (invalid) { setError(invalid); return; }
    }
    const r = await rest(`/profiles/${encodeURIComponent(profileId)}`, {
      method: "PATCH",
      body: JSON.stringify({
        name: name.trim(), description: description || null,
        model_id: modelId.trim() || null,
        instructions: instructions || null,
        ...executorSaveFields({
          executorKind, agentId, workflowTemplateId,
          workflowRevisionPolicy, workflowTemplateRevisionId, llm,
        }),
        approval_policy_id: policyId,
        icon: icon.trim() || null,
        auto_role: autoRole || null,
        strength: strength ? Number(strength) : null,
      }),
    });
    if (!r.ok) { await fail(r, "Save profile"); return; }
    const saved = await r.json();
    setProfile(saved);
    const exec = profileExecutor(saved);
    setExecutorKind(exec.executorKind);
    setWorkflowTemplateId(exec.workflowTemplateId);
    setWorkflowRevisionPolicy(exec.workflowRevisionPolicy);
    setWorkflowTemplateRevisionId(exec.workflowTemplateRevisionId);
    setLlm(exec.llm);
    setAgentId(saved.agent_id ?? "");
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
      <SectionTitle title="Profiles" info={<span data-slot="profile-storage">
        Stored server-side: {serverInfo?.profile_storage
          ?? "profiles table in the raxor-server database"}
        {serverInfo?.database_path
          ? <> — <code>{serverInfo.database_path}</code></> : null}
        {serverInfo?.lake_dir
          ? <> (lake dir <code>{serverInfo.lake_dir}</code>)</> : null}.
        Click Edit to load a profile into the editor below.</span>} />
      <ul className="rx-profile-list" data-slot="profile-list">
        {(profiles?.length ? profiles : [profile]).map((p: any) => (
          <li key={p.id}>
            <span>{profileOptionLabel(p)}
              {p.id === profileId ? " · selected" : ""}</span>
            <button type="button" className="btn btn-ghost"
              aria-label={`Edit profile ${p.name ?? p.id}`}
              onClick={() => onSelectProfile?.(p.id)}>
              Edit</button>
          </li>
        ))}
      </ul>
      <SectionTitle title="Edit profile" info="Saving creates a new revision; old runs keep the revision they started with. ⌘K opens the command palette." />
      <dl className="rx-spec">
        <dt>Profile</dt><dd>{profile.id} · rev {profile.revision}</dd>
        <dt>Executor</dt>
        <dd>{executorKind === "workflow"
          ? `workflow · ${workflowTemplateId || "(no template)"} · `
            + workflowRevisionPolicy
          : executorKind === "llm"
            ? `direct LLM · ${llmPresetLabel(llm.preset)} · `
              + `${llm.model || "(no model)"}`
            : `ACP agent · ${agentId || "—"}`}</dd>
      </dl>
      <label className="field">
        <span>Profile name</span>
        <input value={name} onChange={(e) => setName(e.target.value)}
          aria-label="Profile name" />
      </label>
      <label className="field">
        <span>Icon (shown per task, e.g. 🐳)</span>
        <input value={icon} onChange={(e) => setIcon(e.target.value)}
          aria-label="Profile icon" maxLength={8} />
      </label>
      <label className="field">
        <span>Auto role</span>
        <select value={autoRole} aria-label="Auto role"
          onChange={(e) => setAutoRole(e.target.value)}>
          <option value="">Auto (infer)</option>
          <option value="planner">Planner</option>
          <option value="coder">Coder</option>
          <option value="reviewer">Reviewer</option>
          <option value="any">Any</option>
        </select>
      </label>
      <label className="field">
        <span>Strength 1-5 (blank = infer)</span>
        <input value={strength} inputMode="numeric"
          onChange={(e) => setStrength(e.target.value)}
          aria-label="Profile strength" />
      </label>
      <label className="field">
        <span>Description</span>
        <input value={description}
          onChange={(e) => setDescription(e.target.value)}
          aria-label="Profile description" />
      </label>
      <label className="field">
        <span>Executor kind</span>
        <select value={executorKind} aria-label="Profile executor kind"
          onChange={(e) => setExecutorKind(e.target.value as ExecutorKind)}>
          <option value="acp">ACP agent (Copilot / OpenCode / fake)</option>
          <option value="workflow">Workflow template (deterministic run)</option>
          <option value="llm">Direct LLM (OpenAI-compatible provider)</option>
        </select>
      </label>
      <div className="field" data-slot="http-acp-agent-form">
        <span>Add HTTP ACP agent (e.g. RAXOR ACP proxy endpoint)</span>
        <input value={httpAgentName} aria-label="HTTP ACP agent name"
          placeholder="Name, e.g. Copilot via ngrok"
          onChange={(e) => setHttpAgentName(e.target.value)} />
        <input value={httpAgentUrl} aria-label="HTTP ACP agent URL"
          placeholder="https://<assigned>.ngrok-free.app/acp/v1/copilot"
          onChange={(e) => setHttpAgentUrl(e.target.value)} />
        <input value={httpAgentKeyEnv} aria-label="HTTP ACP agent key env"
          placeholder="API key env var name on server, e.g. RAXOR_PROXY_KEY (optional)"
          onChange={(e) => setHttpAgentKeyEnv(e.target.value)} />
        <input value={httpAgentCwd} aria-label="HTTP ACP agent remote cwd"
          placeholder="Workspace path on agent host, e.g. /Users/you/git/project (default /)"
          onChange={(e) => setHttpAgentCwd(e.target.value)} />
        <button type="button" className="btn"
          onClick={() => void addHttpAgent()}>
          Add HTTP ACP agent
        </button>
      </div>

      {executorKind === "workflow" ? (
        <>
          <label className="field">
            <span>Workflow template</span>
            <select value={workflowTemplateId}
              aria-label="Profile workflow template"
              onChange={(e) => {
                setWorkflowTemplateId(e.target.value);
                setWorkflowTemplateRevisionId("");
              }}>
              <option value="">(select a template)</option>
              {templates.map((t) => (
                <option key={t.id} value={t.id}>
                  {t.name ?? t.id}
                  {t.latest_published_revision
                    ? ` · rev ${t.latest_published_revision.revision}`
                    : " · no published revision"}
                </option>
              ))}
              {workflowTemplateId
                  && !templates.some((t) => t.id === workflowTemplateId)
                ? <option value={workflowTemplateId}>
                    {workflowTemplateId}</option> : null}
            </select>
          </label>
          <label className="field">
            <span>Revision policy</span>
            <select value={workflowRevisionPolicy}
              aria-label="Profile workflow revision policy"
              onChange={(e) => setWorkflowRevisionPolicy(
                e.target.value as WorkflowRevisionPolicy)}>
              <option value="latest">Latest published revision</option>
              <option value="pinned">Pinned revision</option>
            </select>
          </label>
          {workflowRevisionPolicy === "pinned" ? (
            <label className="field">
              <span>Pinned template revision</span>
              <select value={workflowTemplateRevisionId}
                aria-label="Profile workflow template revision"
                onChange={(e) =>
                  setWorkflowTemplateRevisionId(e.target.value)}>
                <option value="">(select a revision)</option>
                {(templates.find((t) => t.id === workflowTemplateId)
                    ?.revisions ?? []).map((r: any) => (
                  <option key={r.id} value={r.id}>
                    rev {r.revision} · {r.status} · {r.id}
                  </option>
                ))}
                {workflowTemplateRevisionId
                    && !(templates.find((t) => t.id === workflowTemplateId)
                      ?.revisions ?? [])
                      .some((r: any) => r.id === workflowTemplateRevisionId)
                  ? <option value={workflowTemplateRevisionId}>
                      {workflowTemplateRevisionId}</option> : null}
              </select>
            </label>
          ) : null}
          <SectionTitle title="Workflow profile" info={<>
            Sending a prompt with this profile launches the workflow
            (no ACP agent); the prompt fills a declared string
            <code> prompt</code> parameter when the template has one.</>} />
        </>
      ) : executorKind === "llm" ? (
        <>
          <LlmFields rest={rest} value={llm} onChange={setLlm} />
          <SectionTitle title="Direct LLM profile" info="Sending a prompt with this profile calls the provider directly from raxor-server (no ACP agent, no mode/effort)." />
        </>
      ) : (
        <label className="field">
          <span>Agent</span>
          <select value={agentId} onChange={(e) => setAgentId(e.target.value)}
            aria-label="Profile agent">
            {allAgents.map((a) => (
              <option key={a.id} value={a.id}>
                {a.name ?? a.id}{a.transport ? ` · ${a.transport}` : ""}
              </option>
            ))}
            {agentId && !allAgents.some((a) => a.id === agentId)
              ? <option value={agentId}>{agentId}</option> : null}
          </select>
        </label>
      )}
      {executorKind === "acp" ? (
      <>
      <label className="field">
        <span>Model id (blank = agent default)</span>
        <input value={modelId} onChange={(e) => setModelId(e.target.value)}
          aria-label="Profile model" placeholder="(agent default)" />
      </label>
      </>
      ) : null}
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
        disabled={!name.trim()
          || (executorKind === "workflow" && !workflowTemplateId)
          || (executorKind === "workflow"
            && workflowRevisionPolicy === "pinned"
            && !workflowTemplateRevisionId)
          || (executorKind === "acp" && !agentId)
          || (executorKind === "llm" && !!llmDraftError(llm))}
        onClick={() => void saveProfile()}>
        Save profile (new revision)
      </button>

      <h3 className="rx-section-title">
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

      <h3 className="rx-section-title">API keys (read-only)</h3>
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
