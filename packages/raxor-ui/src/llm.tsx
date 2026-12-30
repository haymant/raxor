import React, { useEffect, useId, useState } from "react";
import { SectionTitle } from "./info.js";
import { BrainCircuit, Check, X } from "lucide-react";
import type { RestFn } from "./elements.js";

/**
 * Direct LLM executor profiles (executor_kind="llm"): an
 * OpenAI-compatible HTTP provider called by raxor-server directly —
 * no ACP agent/session behind it. The browser only ever sends a
 * secret *reference* (e.g. env:OPENAI_API_KEY); a plaintext provider
 * API key is never asked for, stored, or sent by this UI.
 *
 * Server contract:
 *   GET  /llm-providers/presets -> {items:[LlmPreset]}
 *   POST /llm-providers/health {base_url, api_key_secret_ref?}
 *        -> {ok, status, models:[ids], error?}
 *   profile fields llm_preset, llm_base_url, llm_model,
 *   llm_api_key_secret_ref, llm_temperature, llm_max_tokens.
 */
export interface LlmPreset {
  id: string;
  label: string;
  base_url: string;
  default_model: string;
  api_key_required: boolean;
  notes: string;
}

/** Fallback only if the presets endpoint is unavailable (older
 *  server): the server list, when reachable, is authoritative. */
export const FALLBACK_LLM_PRESETS: LlmPreset[] = [
  { id: "omlx", label: "oMLX (Apple Silicon)", base_url: "http://127.0.0.1:8000/v1",
    default_model: "", api_key_required: false,
    notes: "Local oMLX server (OpenAI-compatible)." },
  { id: "mlx-lm", label: "MLX-LM server", base_url: "http://127.0.0.1:8080/v1",
    default_model: "", api_key_required: false,
    notes: "mlx_lm.server (OpenAI-compatible)." },
  { id: "ollama", label: "Ollama", base_url: "http://127.0.0.1:11434/v1",
    default_model: "", api_key_required: false,
    notes: "Local Ollama OpenAI-compatible endpoint." },
  { id: "lm-studio", label: "LM Studio",
    base_url: "http://127.0.0.1:1234/v1", default_model: "",
    api_key_required: false,
    notes: "LM Studio local server (OpenAI-compatible)." },
  { id: "openai", label: "OpenAI", base_url: "https://api.openai.com/v1",
    default_model: "", api_key_required: true,
    notes: "OpenAI API; needs an API-key secret reference." },
  { id: "generic", label: "Generic OpenAI-compatible",
    base_url: "http://127.0.0.1:8000/v1",
    default_model: "", api_key_required: false,
    notes: "Any OpenAI-compatible /v1 endpoint." },
];

/** Short preset label for pills/dropdowns (the form select shows
 *  the server's full label). */
const SHORT_PRESET_LABELS: Record<string, string> = {
  omlx: "oMLX", "mlx-lm": "MLX-LM", ollama: "Ollama",
  "lm-studio": "LM Studio", openai: "OpenAI",
  generic: "Generic OpenAI-compatible",
};
/** Presets that run on the user's own machine: the server applies
 *  local-mode defaults to them (see LOCAL_LLM_DEFAULTS) unless the
 *  profile explicitly turns local mode off. */
export const LOCAL_LLM_PRESETS = [
  "omlx", "mlx-lm", "ollama", "lm-studio",
] as const;
export function isLocalLlmPreset(presetId?: string | null): boolean {
  return (LOCAL_LLM_PRESETS as readonly string[]).includes(presetId ?? "");
}

/** Server defaults in local mode (llm_tools_json unset keys): a
 *  memory-guarded local server (e.g. oMLX --memory-guard) prefills
 *  a large KV cache slowly and silently, so compact earlier, cap
 *  tool results/output harder, heartbeat while waiting for the
 *  first token, and only give up after the prefill watchdog. */
export const LOCAL_LLM_DEFAULTS = {
  compactionTriggerPercent: 50,
  toolResultMaxChars: 12_000,
  outputReserveTokens: 2048,
  maxTokens: 4096,
  prefillWatchdogSecs: 240,
  heartbeatSecs: 10,
  adaptiveContext: true,
} as const;

export function llmPresetLabel(presetId?: string | null): string {
  if (!presetId) return "Generic OpenAI-compatible";
  return SHORT_PRESET_LABELS[presetId] ?? presetId;
}

/** Normalize the presets response (items wrapper or bare array);
 *  malformed rows are dropped, missing fields defaulted. */
export function normalizeLlmPresets(data: any): LlmPreset[] {
  const rows = Array.isArray(data) ? data : (data?.items ?? []);
  if (!Array.isArray(rows)) return [];
  return rows
    .filter((r: any) => r && typeof r.id === "string" && r.id)
    .map((r: any) => ({
      id: r.id,
      label: typeof r.label === "string" && r.label ? r.label : r.id,
      base_url: typeof r.base_url === "string" ? r.base_url : "",
      default_model:
        typeof r.default_model === "string" ? r.default_model : "",
      api_key_required: r.api_key_required === true,
      notes: typeof r.notes === "string" ? r.notes : "",
    }));
}

/** Builtin workspace tools the direct LLM executor can call
 *  (server-side, bound workspace only; mutating/shell gated). */
export const BUILTIN_LLM_TOOLS = [
  "read", "write", "edit", "patch", "grep", "glob", "bash",
  "recall", "delegate", "publish_artifact",
] as const;

/** Default memory-aware effective window in local mode (server
 *  LOCAL_EFFECTIVE_WINDOW_TOKENS): advertised windows (1M) are
 *  not a KV working budget under a memory guard. Default, not a
 *  hard cap — explicit effective window / KV budget raises it. */
export const LOCAL_EFFECTIVE_WINDOW_TOKENS = 65_536;

/** Mirror of the server effective-window resolution, for the
 *  profile-editor warning. Returns null when no warning. */
export function effectiveWindowWarning(draft: {
  preset: string; localMode: boolean | null;
  contextWindowTokens: string;
  effectiveContextWindowTokens: string;
  localMemoryBudgetGb: string; kvKbPerToken: string;
}): string | null {
  const configured = Number(draft.contextWindowTokens) || 64_000;
  const explicit = Number(draft.effectiveContextWindowTokens);
  const budgetGb = Number(draft.localMemoryBudgetGb);
  const kvKb = Number(draft.kvKbPerToken);
  const derived = budgetGb > 0 && kvKb > 0
    ? Math.floor((budgetGb * 1024 * 1024) / kvKb) : null;
  const candidate = explicit > 0 ? explicit : derived
    ?? (effectiveLocalMode(draft) ? LOCAL_EFFECTIVE_WINDOW_TOKENS : null);
  if (!candidate) return null;
  const effective = Math.max(Math.min(candidate, configured),
    Math.min(4_000, configured));
  if (effective * 10 >= configured * 9) return null;
  return `Memory-aware effective window is ${effective.toLocaleString()} `
    + `tokens, not the configured/advertised `
    + `${configured.toLocaleString()} — compaction (local default `
    + `${LOCAL_LLM_DEFAULTS.compactionTriggerPercent}% of effective) `
    + `and the context ring use the effective window. Coding `
    + `continues via working-set digests, externalized results `
    + `(recall), and delegate offload. Raise the effective window `
    + `or KV budget if your machine holds more.`;
}

export interface LlmDraft {
  preset: string;
  baseUrl: string;
  model: string;
  apiKeySecretRef: string;
  /** Raw input strings; parsed/validated in llmExecutorFields. */
  temperature: string;
  maxTokens: string;
  /** Wave A tool loop (llm_tools_json). Default on: builtin tools
   *  are offered only when a workspace/worktree is bound. */
  toolsEnabled: boolean;
  builtinTools: string[];
  /** Stdio MCP servers as a JSON array string:
   *  [{name, command, args?, env?: {VAR: "env:REF"}}]. */
  mcpServersJson: string;
  maxTurns: string;
  executionDeadlineSecs: string;
  perTurnTimeoutSecs: string;
  contextWindowTokens: string;
  effectiveContextWindowTokens: string;
  localMemoryBudgetGb: string;
  kvKbPerToken: string;
  compactionTriggerPercent: string;
  compactionEnabled: boolean;
  maxRetries: string;
  /** Local-mode robustness (llm_tools_json local_mode /
   *  prefill_watchdog_secs / heartbeat_secs / adaptive_context).
   *  null = unset: the server default applies (on for local
   *  presets omlx/mlx-lm/ollama/lm-studio). An explicit false is
   *  saved and round-trips, so opting out sticks. */
  localMode: boolean | null;
  prefillWatchdogSecs: string;
  heartbeatSecs: string;
  adaptiveContext: boolean | null;
}

export const EMPTY_LLM_DRAFT: LlmDraft = {
  preset: "generic", baseUrl: "", model: "", apiKeySecretRef: "",
  temperature: "", maxTokens: "",
  toolsEnabled: true, builtinTools: [...BUILTIN_LLM_TOOLS],
  mcpServersJson: "", maxTurns: "",
  executionDeadlineSecs: "", perTurnTimeoutSecs: "",
  contextWindowTokens: "", effectiveContextWindowTokens: "",
  localMemoryBudgetGb: "", kvKbPerToken: "",
  compactionTriggerPercent: "",
  compactionEnabled: true, maxRetries: "",
  localMode: null, prefillWatchdogSecs: "", heartbeatSecs: "",
  adaptiveContext: null,
};

/** Effective local mode: explicit profile choice wins, else the
 *  preset decides (local presets default on). */
export function effectiveLocalMode(
  draft: Pick<LlmDraft, "preset" | "localMode">,
): boolean {
  return draft.localMode ?? isLocalLlmPreset(draft.preset);
}

/** Effective adaptive context: explicit choice wins, else it
 *  follows local mode (server default on for local presets). */
export function effectiveAdaptiveContext(
  draft: Pick<LlmDraft, "preset" | "localMode" | "adaptiveContext">,
): boolean {
  return draft.adaptiveContext ?? effectiveLocalMode(draft);
}

/** Profile row -> editable draft (nulls read as blank). */
export function llmDraftFromProfile(profile: any): LlmDraft {
  let tools: any = profile?.llm_tools_json;
  if (typeof tools === "string") {
    try { tools = JSON.parse(tools); } catch { tools = null; }
  }
  const builtin = Array.isArray(tools?.builtin)
    ? tools.builtin.filter((t: any) =>
        (BUILTIN_LLM_TOOLS as readonly string[]).includes(t))
    : tools?.builtin === "none" ? [] : [...BUILTIN_LLM_TOOLS];
  const servers = tools?.mcp_servers ?? tools?.mcpServers;
  return {
    preset: profile?.llm_preset || "generic",
    baseUrl: profile?.llm_base_url ?? "",
    model: profile?.llm_model ?? "",
    apiKeySecretRef: profile?.llm_api_key_secret_ref ?? "",
    temperature: profile?.llm_temperature == null
      ? "" : String(profile.llm_temperature),
    maxTokens: profile?.llm_max_tokens == null
      ? "" : String(profile.llm_max_tokens),
    toolsEnabled: tools?.enabled !== false,
    builtinTools: builtin,
    mcpServersJson: Array.isArray(servers) && servers.length
      ? JSON.stringify(servers, null, 2) : "",
    maxTurns: tools?.max_turns == null ? "" : String(tools.max_turns),
    executionDeadlineSecs: tools?.execution_deadline_secs == null
      ? "" : String(tools.execution_deadline_secs),
    perTurnTimeoutSecs: tools?.per_turn_timeout_secs == null
      ? "" : String(tools.per_turn_timeout_secs),
    contextWindowTokens: tools?.context_window_tokens == null
      ? "" : String(tools.context_window_tokens),
    effectiveContextWindowTokens:
      tools?.effective_context_window_tokens == null
        ? "" : String(tools.effective_context_window_tokens),
    localMemoryBudgetGb: tools?.local_memory_budget_gb == null
      ? "" : String(tools.local_memory_budget_gb),
    kvKbPerToken: tools?.kv_kb_per_token == null
      ? "" : String(tools.kv_kb_per_token),
    compactionTriggerPercent: tools?.compaction_trigger_percent == null
      ? "" : String(tools.compaction_trigger_percent),
    compactionEnabled: tools?.compaction_enabled !== false,
    maxRetries: tools?.max_retries == null ? "" : String(tools.max_retries),
    localMode: typeof tools?.local_mode === "boolean"
      ? tools.local_mode : null,
    prefillWatchdogSecs: tools?.prefill_watchdog_secs == null
      ? "" : String(tools.prefill_watchdog_secs),
    heartbeatSecs: tools?.heartbeat_secs == null
      ? "" : String(tools.heartbeat_secs),
    adaptiveContext: typeof tools?.adaptive_context === "boolean"
      ? tools.adaptive_context : null,
  };
}

export function isLlmProfile(profile: any): boolean {
  return profile?.executor_kind === "llm";
}

/** Server default when neither profile nor provider reports a
 *  window (llm_tools.rs ToolsConfig::default). */
export const DEFAULT_CONTEXT_WINDOW_TOKENS = 64_000;

/** Explicit profile context_window_tokens, or null when unset. */
export function profileContextWindowTokens(profile: any): number | null {
  let tools: any = profile?.llm_tools_json;
  if (typeof tools === "string") {
    try { tools = JSON.parse(tools); } catch { tools = null; }
  }
  const n = Number(tools?.context_window_tokens);
  return Number.isFinite(n) && n >= 1024 ? Math.floor(n) : null;
}

export type ContextWindowSource =
  "profile" | "effective" | "provider" | "default";

function profileTools(profile: any): any {
  let tools: any = profile?.llm_tools_json;
  if (typeof tools === "string") {
    try { tools = JSON.parse(tools); } catch { tools = null; }
  }
  return tools;
}

/** Context-ring limit resolution, mirroring the server's
 *  effective-window calculation (llm_tools.rs): configured window
 *  is explicit profile context_window_tokens, else provider model
 *  metadata (oMLX "context": 65536), else the 64k server default;
 *  the ring limit is then the memory-aware effective window —
 *  explicit effective_context_window_tokens, else KV budget
 *  derived, else the local-mode default — clamped to configured.
 *  LI 2026-12-29: both windows set to 128k still showed 64,000
 *  because the client ignored the effective window and a stale
 *  live limit overrode the profile. */
export function resolveContextWindow(
  profile: any, providerTokens?: number | null,
): { tokens: number; source: ContextWindowSource } {
  const fromProfile = profileContextWindowTokens(profile);
  const configured = fromProfile
    ?? (providerTokens && providerTokens >= 1024
      ? Math.floor(providerTokens) : DEFAULT_CONTEXT_WINDOW_TOKENS);
  const tools = profileTools(profile);
  const explicit = Number(tools?.effective_context_window_tokens);
  const budgetGb = Number(tools?.local_memory_budget_gb);
  const kvKb = Number(tools?.kv_kb_per_token);
  const derived = budgetGb > 0 && kvKb > 0
    ? Math.floor((budgetGb * 1024 * 1024) / kvKb) : null;
  const localMode = typeof tools?.local_mode === "boolean"
    ? tools.local_mode : isLocalLlmPreset(profile?.llm_preset);
  const candidate = Number.isFinite(explicit) && explicit >= 1024
    ? Math.floor(explicit)
    : derived ?? (localMode ? LOCAL_EFFECTIVE_WINDOW_TOKENS : null);
  if (candidate) {
    return {
      tokens: Math.max(Math.min(candidate, configured),
        Math.min(4_000, configured)),
      source: "effective",
    };
  }
  if (fromProfile) return { tokens: fromProfile, source: "profile" };
  if (providerTokens && providerTokens >= 1024)
    return { tokens: Math.floor(providerTokens), source: "provider" };
  return { tokens: DEFAULT_CONTEXT_WINDOW_TOKENS, source: "default" };
}

/** Selecting a preset fills base_url (and the default model when the
 *  model is blank or still the previous preset's default). */
export function applyLlmPreset(
  draft: LlmDraft, preset: LlmPreset, previous?: LlmPreset,
): LlmDraft {
  const replaceModel = !draft.model.trim()
    || (!!previous?.default_model
      && draft.model.trim() === previous.default_model);
  return {
    ...draft,
    preset: preset.id,
    baseUrl: preset.base_url || draft.baseUrl,
    model: replaceModel && preset.default_model
      ? preset.default_model : draft.model,
  };
}

/** Health-check payload: secret reference only, omitted when blank. */
export function llmHealthPayload(draft: LlmDraft): Record<string, string> {
  const payload: Record<string, string> = {
    base_url: draft.baseUrl.trim(),
  };
  if (draft.apiKeySecretRef.trim())
    payload.api_key_secret_ref = draft.apiKeySecretRef.trim();
  return payload;
}

export interface LlmHealth {
  ok: boolean;
  status: number | null;
  models: string[];
  /** Provider-reported context window per model id, when the
   *  server's /models metadata carries one (oMLX "context"). */
  modelContextTokens: Record<string, number>;
  error: string;
}

/** Normalize a health response; models may be id strings or
 *  OpenAI-style {id} objects. */
export function normalizeLlmHealth(data: any): LlmHealth {
  const models = (Array.isArray(data?.models) ? data.models : [])
    .map((m: any) => typeof m === "string" ? m
      : typeof m?.id === "string" ? m.id : "")
    .filter(Boolean);
  const modelContextTokens: Record<string, number> = {};
  for (const d of Array.isArray(data?.model_details) ? data.model_details : []) {
    const n = Number(d?.context_window_tokens);
    if (typeof d?.id === "string" && Number.isFinite(n) && n >= 1024)
      modelContextTokens[d.id] = Math.floor(n);
  }
  return {
    ok: data?.ok === true,
    status: typeof data?.status === "number" ? data.status : null,
    models: [...new Set<string>(models)],
    modelContextTokens,
    error: typeof data?.error === "string" ? data.error : "",
  };
}

/** Client-side draft validation (server still enforces). */
export function llmDraftError(draft: LlmDraft): string {
  if (!draft.baseUrl.trim()) return "LLM base URL is required.";
  if (!/^https?:\/\//i.test(draft.baseUrl.trim()))
    return "LLM base URL must start with http:// or https://.";
  if (!draft.model.trim()) return "LLM model is required.";
  const ref = draft.apiKeySecretRef.trim();
  // env:NAME (or a bare NAME, which the server also accepts);
  // anything key-shaped (sk-…) is rejected.
  if (ref && !/^([a-z][a-z0-9_-]*:)?[A-Za-z_][A-Za-z0-9_]*$/.test(ref))
    return "API key must be a secret reference (e.g. env:OPENAI_API_KEY), "
      + "never a plaintext key.";
  if (draft.temperature.trim()) {
    const t = Number(draft.temperature);
    if (!Number.isFinite(t) || t < 0 || t > 2)
      return "Temperature must be a number between 0 and 2.";
  }
  if (draft.maxTokens.trim()) {
    const n = Number(draft.maxTokens);
    if (!Number.isInteger(n) || n <= 0)
      return "Max tokens must be a positive integer.";
  }
  const intField = (value: string, label: string, min: number, max: number) => {
    if (!value?.trim()) return "";
    const n = Number(value);
    return Number.isInteger(n) && n >= min && n <= max
      ? "" : `${label} must be an integer between ${min} and ${max}.`;
  };
  for (const [value, label, min, max] of [
    [draft.maxTurns, "Max tool turns", 1, 500],
    [draft.executionDeadlineSecs, "Execution deadline (seconds)", 5, 86400],
    [draft.perTurnTimeoutSecs, "Per-turn timeout (seconds)", 1, 86400],
    [draft.contextWindowTokens, "Context window (tokens)", 4000, 2000000],
    [draft.effectiveContextWindowTokens,
      "Effective context window (tokens)", 4000, 2000000],
    [draft.localMemoryBudgetGb, "KV memory budget (GiB)", 1, 1024],
    [draft.kvKbPerToken, "KV KiB per token", 1, 65536],
    [draft.compactionTriggerPercent, "Compaction trigger (%)", 50, 95],
    [draft.maxRetries, "Max provider retries", 0, 5],
    [draft.prefillWatchdogSecs, "Prefill watchdog (seconds)", 5, 3600],
    [draft.heartbeatSecs, "Heartbeat interval (seconds)", 1, 300],
  ] as const) {
    const error = intField(value, label, min, max);
    if (error) return error;
  }
  if (draft.mcpServersJson.trim()) {
    let servers: any;
    try {
      servers = JSON.parse(draft.mcpServersJson);
    } catch {
      return "MCP servers must be a JSON array.";
    }
    if (!Array.isArray(servers))
      return "MCP servers must be a JSON array.";
    for (const server of servers) {
      if (!server || typeof server.name !== "string" || !server.name.trim()
          || typeof server.command !== "string" || !server.command.trim())
        return "Each MCP server needs a name and a command.";
      for (const value of Object.values(server.env ?? {})) {
        if (typeof value !== "string"
            || !/^([a-z][a-z0-9_-]*:)?[A-Za-z_][A-Za-z0-9_]*$/.test(value))
          return "MCP env values must be secret references "
            + "(e.g. env:MY_TOKEN), never plaintext values.";
      }
    }
  }
  return "";
}

/** Save payload for the llm_* profile fields. Blank optionals are
 *  explicit nulls so clearing a field round-trips. */
export function llmExecutorFields(
  draft: LlmDraft,
): Record<string, unknown> {
  return {
    llm_preset: draft.preset || null,
    llm_base_url: draft.baseUrl.trim() || null,
    llm_model: draft.model.trim() || null,
    llm_api_key_secret_ref: draft.apiKeySecretRef.trim() || null,
    llm_temperature: draft.temperature.trim()
      ? Number(draft.temperature) : null,
    llm_max_tokens: draft.maxTokens.trim()
      ? Number(draft.maxTokens) : null,
    llm_tools_json: {
      enabled: draft.toolsEnabled,
      builtin: BUILTIN_LLM_TOOLS.filter((t) => draft.builtinTools.includes(t)),
      mcp_servers: draft.mcpServersJson.trim()
        ? JSON.parse(draft.mcpServersJson) : [],
      ...(draft.maxTurns.trim()
        ? { max_turns: Number(draft.maxTurns) } : {}),
      ...(draft.executionDeadlineSecs?.trim()
        ? { execution_deadline_secs: Number(draft.executionDeadlineSecs) } : {}),
      ...(draft.perTurnTimeoutSecs?.trim()
        ? { per_turn_timeout_secs: Number(draft.perTurnTimeoutSecs) } : {}),
      ...(draft.contextWindowTokens?.trim()
        ? { context_window_tokens: Number(draft.contextWindowTokens) } : {}),
      ...(draft.effectiveContextWindowTokens?.trim()
        ? { effective_context_window_tokens:
            Number(draft.effectiveContextWindowTokens) } : {}),
      ...(draft.localMemoryBudgetGb?.trim()
        ? { local_memory_budget_gb: Number(draft.localMemoryBudgetGb) } : {}),
      ...(draft.kvKbPerToken?.trim()
        ? { kv_kb_per_token: Number(draft.kvKbPerToken) } : {}),
      ...(draft.compactionTriggerPercent?.trim()
        ? { compaction_trigger_percent: Number(draft.compactionTriggerPercent) } : {}),
      ...(draft.compactionEnabled === false
        ? { compaction_enabled: false } : {}),
      ...(draft.maxRetries?.trim()
        ? { max_retries: Number(draft.maxRetries) } : {}),
      // Unset (null/blank) keys are omitted so server preset
      // defaults apply; explicit false/values round-trip.
      ...(typeof draft.localMode === "boolean"
        ? { local_mode: draft.localMode } : {}),
      ...(draft.prefillWatchdogSecs?.trim()
        ? { prefill_watchdog_secs: Number(draft.prefillWatchdogSecs) } : {}),
      ...(draft.heartbeatSecs?.trim()
        ? { heartbeat_secs: Number(draft.heartbeatSecs) } : {}),
      ...(typeof draft.adaptiveContext === "boolean"
        ? { adaptive_context: draft.adaptiveContext } : {}),
    },
  };
}

/** Create-profile payload for a direct LLM profile. */
export function llmProfileCreatePayload(input: {
  id: string; name: string; draft: LlmDraft;
}): Record<string, unknown> {
  return {
    id: input.id,
    name: input.name,
    executor_kind: "llm",
    agent_id: "",
    ...llmExecutorFields(input.draft),
    approval_policy_id: "default",
  };
}

/** Slug id for a new LLM profile, suffixed until unique. */
export function llmProfileId(
  draft: LlmDraft, existingIds: Iterable<string>,
): string {
  const slug = (s: string) => s.toLowerCase()
    .replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "").slice(0, 48);
  const base = `llm-${slug(draft.preset) || "generic"}`
    + (slug(draft.model) ? `-${slug(draft.model)}` : "");
  const taken = new Set(existingIds);
  if (!taken.has(base)) return base;
  for (let n = 2; ; n++) {
    if (!taken.has(`${base}-${n}`)) return `${base}-${n}`;
  }
}

/**
 * Preset/base-url/model/secret-ref fields + Test connection, shared
 * by the ACP-service dialog (create) and the profile editor (edit).
 */
export function LlmFields({ rest, value, onChange }: {
  rest: RestFn;
  value: LlmDraft;
  onChange: (draft: LlmDraft) => void;
}) {
  const [presets, setPresets] = useState<LlmPreset[]>(FALLBACK_LLM_PRESETS);
  const [health, setHealth] = useState<LlmHealth | null>(null);
  const [testing, setTesting] = useState(false);
  const datalistId = useId().replace(/[^a-zA-Z0-9_-]/g, "");
  const preset = presets.find((p) => p.id === value.preset);

  useEffect(() => {
    let live = true;
    void rest("/llm-providers/presets")
      .then(async (r) => {
        if (!r.ok) return;
        const list = normalizeLlmPresets(await r.json());
        if (live && list.length) setPresets(list);
      })
      .catch(() => undefined); // fallback presets stay
    return () => { live = false; };
  }, [rest]);

  const set = (patch: Partial<LlmDraft>) => onChange({ ...value, ...patch });

  const testConnection = async () => {
    setTesting(true);
    setHealth(null);
    try {
      const r = await rest("/llm-providers/health", {
        method: "POST",
        body: JSON.stringify(llmHealthPayload(value)),
      });
      const body = await r.json().catch(() => null);
      const result = normalizeLlmHealth(body);
      if (!r.ok && !result.error)
        result.error = `health check failed (${r.status})`;
      if (!r.ok) result.ok = false;
      setHealth(result);
      // First reported model fills a blank model field; provider-
      // reported context window fills a blank profile field (oMLX
      // "context": 65536), so ring + compaction use the real
      // window without hand-copying it. One patch: set() merges
      // over the stale draft closure.
      const model = value.model.trim() || result.models[0] || "";
      const ctx = result.modelContextTokens[model]
        ?? result.modelContextTokens[model.replaceAll("/", "--")];
      const patch: Partial<LlmDraft> = {};
      if (result.ok && result.models.length && !value.model.trim())
        patch.model = result.models[0];
      if (result.ok && ctx && !value.contextWindowTokens.trim())
        patch.contextWindowTokens = String(ctx);
      if (Object.keys(patch).length) set(patch);
    } catch (e: any) {
      setHealth({ ok: false, status: null, models: [],
        modelContextTokens: {}, error: e?.message ?? String(e) });
    } finally {
      setTesting(false);
    }
  };

  return (
    <div className="rx-llm-fields" data-slot="llm-fields">
      <label className="field">
        <span>LLM preset</span>
        <select value={value.preset} aria-label="LLM preset"
          onChange={(e) => {
            const next = presets.find((p) => p.id === e.target.value);
            if (next) onChange(applyLlmPreset(value, next, preset));
            else set({ preset: e.target.value });
            setHealth(null);
          }}>
          {presets.map((p) => (
            <option key={p.id} value={p.id}>{p.label}</option>
          ))}
          {value.preset && !preset
            ? <option value={value.preset}>{value.preset}</option> : null}
        </select>
      </label>
      {preset?.notes || preset?.api_key_required ? (
        <SectionTitle title="Preset" info={<>
          {preset.notes}
          {preset.api_key_required
            ? " An API-key secret reference is required." : ""}
        </>} />
      ) : null}
      <label className="field">
        <span>Base URL</span>
        <input value={value.baseUrl} aria-label="LLM base URL"
          placeholder="http://127.0.0.1:11434/v1"
          onChange={(e) => { set({ baseUrl: e.target.value }); setHealth(null); }} />
      </label>
      <label className="field">
        <span>Model</span>
        <input value={value.model} aria-label="LLM model"
          list={datalistId} placeholder="model id (test connection to list)"
          onChange={(e) => set({ model: e.target.value })} />
        <datalist id={datalistId}>
          {(health?.models ?? []).map((m) => (
            <option key={m} value={m} />
          ))}
        </datalist>
      </label>
      <label className="field">
        <span>API key secret reference (optional)</span>
        <input value={value.apiKeySecretRef}
          aria-label="LLM API key secret reference"
          placeholder="env:OPENAI_API_KEY"
          onChange={(e) => set({ apiKeySecretRef: e.target.value })} />
      </label>
      <SectionTitle title="Secret reference" info={<>
        Secret reference only (e.g. <code>env:OPENAI_API_KEY</code>) —
        never paste a plaintext API key here; the server resolves the
        reference when calling the provider.
      </>} />
      <label className="field">
        <span>Temperature (blank = provider default)</span>
        <input value={value.temperature} aria-label="LLM temperature"
          type="number" min="0" max="2" step="0.1" placeholder="0.7"
          onChange={(e) => set({ temperature: e.target.value })} />
      </label>
      <label className="field">
        <span>Max tokens (blank = {effectiveLocalMode(value)
          ? `${LOCAL_LLM_DEFAULTS.maxTokens} local-mode default`
          : "provider default"})</span>
        <input value={value.maxTokens} aria-label="LLM max tokens"
          type="number" min="1" step="1" placeholder="4096"
          onChange={(e) => set({ maxTokens: e.target.value })} />
      </label>
      <div className="rx-llm-local" data-slot="llm-local-fields">
        <label className="field rx-check-field">
          <input type="checkbox" checked={effectiveLocalMode(value)}
            aria-label="LLM local mode"
            onChange={(e) => set({ localMode: e.target.checked })} />
          <span>Local mode (slow-prefill robustness)</span>
        </label>
        <SectionTitle title="Local mode" info={<>
          {isLocalLlmPreset(value.preset)
            ? "On by default for local presets (oMLX, MLX-LM, Ollama, "
              + "LM Studio); uncheck to opt out. "
            : "Off by default for hosted/generic presets; check it for "
              + "a local server behind a generic preset. "}
          Local defaults: compaction at{" "}
          {LOCAL_LLM_DEFAULTS.compactionTriggerPercent}% of the window,
          tool results capped at{" "}
          {LOCAL_LLM_DEFAULTS.toolResultMaxChars.toLocaleString("en-US")}{" "}
          chars, {LOCAL_LLM_DEFAULTS.outputReserveTokens} output tokens
          reserved, max tokens {LOCAL_LLM_DEFAULTS.maxTokens} when
          blank, a prefill heartbeat every{" "}
          {LOCAL_LLM_DEFAULTS.heartbeatSecs}s while waiting for the
          first token, and a {LOCAL_LLM_DEFAULTS.prefillWatchdogSecs}s
          prefill watchdog. Built for oMLX under a memory guard
          (e.g. <code>omlx serve --port 8080 --memory-guard safe
          --memory-guard-gb 25</code>), where a large KV prefill at a
          64k context can run silently for minutes — the chat shows
          the heartbeat instead of looking hung, and only the
          watchdog gives up. Explicit values below override the
          defaults.
        </>} />
        <label className="field">
          <span>Prefill watchdog seconds (blank ={" "}
            {LOCAL_LLM_DEFAULTS.prefillWatchdogSecs} local)</span>
          <input value={value.prefillWatchdogSecs}
            aria-label="LLM prefill watchdog seconds"
            type="number" min="5" max="3600" step="1"
            placeholder={String(LOCAL_LLM_DEFAULTS.prefillWatchdogSecs)}
            onChange={(e) => set({ prefillWatchdogSecs: e.target.value })} />
        </label>
        <label className="field">
          <span>Heartbeat interval seconds (blank ={" "}
            {LOCAL_LLM_DEFAULTS.heartbeatSecs} local)</span>
          <input value={value.heartbeatSecs}
            aria-label="LLM heartbeat seconds"
            type="number" min="1" max="300" step="1"
            placeholder={String(LOCAL_LLM_DEFAULTS.heartbeatSecs)}
            onChange={(e) => set({ heartbeatSecs: e.target.value })} />
        </label>
        <label className="field rx-check-field">
          <input type="checkbox" checked={effectiveAdaptiveContext(value)}
            aria-label="LLM adaptive context"
            onChange={(e) => set({ adaptiveContext: e.target.checked })} />
          <span>Adaptive context (local-mode context budgeting)</span>
        </label>
      </div>
      <div className="rx-llm-tools" data-slot="llm-tools-fields">
        <label className="field rx-check-field">
          <input type="checkbox" checked={value.toolsEnabled}
            aria-label="Enable LLM agent tools"
            onChange={(e) => set({ toolsEnabled: e.target.checked })} />
          <span>Agent tools (workspace + MCP)</span>
        </label>
        <SectionTitle title="Agent tools" info={<>
          Builtin tools run server-side in the bound workspace only;
          write/edit/bash and MCP tools ask for approval first.
          Without a bound workspace only MCP tools are offered.
          Bash is not an OS sandbox — an approved command runs with
          the server user's permissions.
        </>} />
        {value.toolsEnabled ? (
          <>
            <div className="rx-llm-builtin" data-slot="llm-builtin-tools">
              {BUILTIN_LLM_TOOLS.map((tool) => (
                <label key={tool} className="rx-check-field">
                  <input type="checkbox"
                    checked={value.builtinTools.includes(tool)}
                    aria-label={`Builtin tool ${tool}`}
                    onChange={(e) => set({
                      builtinTools: e.target.checked
                        ? [...value.builtinTools, tool]
                        : value.builtinTools.filter((t) => t !== tool),
                    })} />
                  <span><code>{tool}</code></span>
                </label>
              ))}
            </div>
            <label className="field">
              <span>Max tool turns (blank = 60)</span>
              <input value={value.maxTurns} aria-label="LLM max tool turns"
                type="number" min="1" max="500" step="1" placeholder="60"
                onChange={(e) => set({ maxTurns: e.target.value })} />
            </label>
            <label className="field">
              <span>Execution deadline seconds (blank = 1800)</span>
              <input value={value.executionDeadlineSecs}
                aria-label="LLM execution deadline seconds"
                type="number" min="5" max="86400" step="1" placeholder="1800"
                onChange={(e) => set({ executionDeadlineSecs: e.target.value })} />
            </label>
            <label className="field">
              <span>Per-turn timeout seconds (blank = 600)</span>
              <input value={value.perTurnTimeoutSecs}
                aria-label="LLM per-turn timeout seconds"
                type="number" min="1" max="86400" step="1" placeholder="600"
                onChange={(e) => set({ perTurnTimeoutSecs: e.target.value })} />
            </label>
            <label className="field">
              <span>Max provider retries (blank = 2)</span>
              <input value={value.maxRetries}
                aria-label="LLM max provider retries"
                type="number" min="0" max="5" step="1" placeholder="2"
                onChange={(e) => set({ maxRetries: e.target.value })} />
            </label>
            <SectionTitle title="Limits & compaction" info={<>
              Limits are per profile. Timeout/cap stops keep progress
              in the conversation — send “continue” to resume.
              Compaction summarizes older messages into the structured
              Objective/Requirements/Decisions/Work State format,
              keeping recent turns verbatim.
            </>} />
            <label className="field">
              <span>MCP servers (JSON array, stdio)</span>
              <textarea value={value.mcpServersJson}
                aria-label="LLM MCP servers JSON" rows={4}
                placeholder={'[{"name":"fs","command":"mcp-server-fs","args":["."],"env":{"TOKEN":"env:MY_TOKEN"}}]'}
                onChange={(e) => set({ mcpServersJson: e.target.value })} />
            </label>
            <SectionTitle title="MCP servers" info={<>
              MCP env values are secret references only
              (<code>env:NAME</code>), resolved where raxor-server
              runs — never paste plaintext values.
            </>} />
          </>
        ) : null}
      </div>
          <label className="field">
            <span>Context window tokens (blank = 64000)</span>
            <input value={value.contextWindowTokens}
              aria-label="LLM context window tokens"
              type="number" min="4000" max="2000000" step="1" placeholder="64000"
              onChange={(e) => set({ contextWindowTokens: e.target.value })} />
          </label>
          <label className="field">
            <span>Effective window tokens (blank ={" "}
              {effectiveLocalMode(value)
                ? `${LOCAL_EFFECTIVE_WINDOW_TOKENS} local memory-aware`
                : "configured window"})</span>
            <input value={value.effectiveContextWindowTokens}
              aria-label="LLM effective context window tokens"
              type="number" min="4000" max="2000000" step="1"
              placeholder={String(LOCAL_EFFECTIVE_WINDOW_TOKENS)}
              onChange={(e) => set({
                effectiveContextWindowTokens: e.target.value })} />
          </label>
          <label className="field">
            <span>KV memory budget GiB (optional, with KiB/token)</span>
            <input value={value.localMemoryBudgetGb}
              aria-label="LLM KV memory budget GiB"
              type="number" min="1" max="1024" step="1" placeholder="8"
              onChange={(e) => set({ localMemoryBudgetGb: e.target.value })} />
          </label>
          <label className="field">
            <span>KV KiB per token (optional, model-measured)</span>
            <input value={value.kvKbPerToken}
              aria-label="LLM KV KiB per token"
              type="number" min="1" max="65536" step="1" placeholder="128"
              onChange={(e) => set({ kvKbPerToken: e.target.value })} />
          </label>
          {effectiveWindowWarning(value) ? (
            <p className="hint" role="status"
              data-slot="llm-effective-window-warning">
              {effectiveWindowWarning(value)}
            </p>
          ) : null}
          <label className="field">
            <span>Compaction trigger % of effective window (blank ={" "}
              {effectiveLocalMode(value)
                ? LOCAL_LLM_DEFAULTS.compactionTriggerPercent : 80})</span>
            <input value={value.compactionTriggerPercent}
              aria-label="LLM compaction trigger percent"
              type="number" min="50" max="95" step="1"
              placeholder={String(effectiveLocalMode(value)
                ? LOCAL_LLM_DEFAULTS.compactionTriggerPercent : 80)}
              onChange={(e) => set({ compactionTriggerPercent: e.target.value })} />
          </label>
          <label className="field rx-check-field">
            <input type="checkbox" checked={value.compactionEnabled}
              aria-label="Enable structured context compaction"
              onChange={(e) => set({ compactionEnabled: e.target.checked })} />
            <span>Structured context compaction</span>
          </label>
      <button type="button" className="btn btn-ghost"
        disabled={testing || !value.baseUrl.trim()}
        onClick={() => void testConnection()}>
        <BrainCircuit size={14} aria-hidden />
        {testing ? "Testing…" : "Test connection"}
      </button>
      {health ? (
        <div className={health.ok ? "hint" : "rx-error"}
          role={health.ok ? "status" : "alert"}
          data-slot="llm-health-result">
          {health.ok
            ? <><Check size={13} aria-hidden /> Connected
                {health.status != null ? ` · status ${health.status}` : ""}
                {health.models.length
                  ? ` · ${health.models.length} model(s)` : " · no models reported"}
              </>
            : <><X size={13} aria-hidden /> Connection failed
                {health.status != null ? ` · status ${health.status}` : ""}
                {health.error ? `: ${health.error}` : ""}</>}
          {health.models.length ? (
            <ul className="rx-llm-models" data-slot="llm-health-models">
              {health.models.map((m) => (
                <li key={m}>
                  <button type="button" className="ghost-btn"
                    aria-label={`Use model ${m}`}
                    onClick={() => set({ model: m })}>
                    {m}
                  </button>
                </li>
              ))}
            </ul>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}
