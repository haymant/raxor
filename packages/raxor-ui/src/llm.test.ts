import { describe, expect, it } from "vitest";
import {
  EMPTY_LLM_DRAFT, FALLBACK_LLM_PRESETS, applyLlmPreset,
  isLlmProfile, llmDraftError, llmDraftFromProfile,
  llmExecutorFields, llmHealthPayload, llmPresetLabel,
  llmProfileCreatePayload, llmProfileId, normalizeLlmHealth,
  normalizeLlmPresets, resolveContextWindow,
} from "./llm";

describe("LLM presets", () => {
  it("fallback covers the contracted preset ids", () => {
    expect(FALLBACK_LLM_PRESETS.map((p) => p.id)).toEqual([
      "omlx", "mlx-lm", "ollama", "lm-studio", "openai", "generic",
    ]);
    expect(llmPresetLabel("lm-studio")).toBe("LM Studio");
    expect(llmPresetLabel("custom-thing")).toBe("custom-thing");
    expect(llmPresetLabel(null)).toBe("Generic OpenAI-compatible");
  });
  it("normalizes the server items shape and drops malformed rows", () => {
    expect(normalizeLlmPresets({ items: [
      { id: "ollama", label: "Ollama",
        base_url: "http://127.0.0.1:11434/v1", default_model: "llama3.1",
        api_key_required: false, notes: "local" },
      { id: "openai", base_url: "https://api.openai.com/v1",
        api_key_required: true },
      { label: "no id" }, null, "junk",
    ] })).toEqual([
      { id: "ollama", label: "Ollama",
        base_url: "http://127.0.0.1:11434/v1", default_model: "llama3.1",
        api_key_required: false, notes: "local" },
      { id: "openai", label: "openai",
        base_url: "https://api.openai.com/v1", default_model: "",
        api_key_required: true, notes: "" },
    ]);
    expect(normalizeLlmPresets(null)).toEqual([]);
    expect(normalizeLlmPresets({ items: "nope" })).toEqual([]);
  });
  it("selecting a preset fills base_url and a blank/default model", () => {
    const ollama = FALLBACK_LLM_PRESETS.find((p) => p.id === "ollama")!;
    const filled = applyLlmPreset(
      { ...EMPTY_LLM_DRAFT, model: "" },
      { ...ollama, default_model: "llama3.1" });
    expect(filled.baseUrl).toBe("http://127.0.0.1:11434/v1");
    expect(filled.model).toBe("llama3.1");
    // A user-typed model survives a preset switch.
    const kept = applyLlmPreset(
      { ...filled, model: "qwen3:8b" },
      FALLBACK_LLM_PRESETS.find((p) => p.id === "lm-studio")!,
      { ...ollama, default_model: "llama3.1" });
    expect(kept.baseUrl).toBe("http://127.0.0.1:1234/v1");
    expect(kept.model).toBe("qwen3:8b");
    // Generic fills its own base_url like every other preset.
    const generic = applyLlmPreset(kept,
      FALLBACK_LLM_PRESETS.find((p) => p.id === "generic")!);
    expect(generic.baseUrl).toBe("http://127.0.0.1:8000/v1");
  });
});

describe("LLM health", () => {
  it("payload carries base_url and only a non-blank secret ref", () => {
    expect(llmHealthPayload({ ...EMPTY_LLM_DRAFT,
      baseUrl: " http://127.0.0.1:11434/v1 " }))
      .toEqual({ base_url: "http://127.0.0.1:11434/v1" });
    expect(llmHealthPayload({ ...EMPTY_LLM_DRAFT,
      baseUrl: "https://api.openai.com/v1",
      apiKeySecretRef: " env:OPENAI_API_KEY " })).toEqual({
      base_url: "https://api.openai.com/v1",
      api_key_secret_ref: "env:OPENAI_API_KEY",
    });
  });
  it("normalizes ok/models (strings or {id}) and errors", () => {
    expect(normalizeLlmHealth({
      ok: true, status: 200, models: ["a", { id: "b" }, "a", {}],
      model_details: [{ id: "a", context_window_tokens: 65536 }, { id: "b" }],
    })).toEqual({ ok: true, status: 200, models: ["a", "b"],
      modelContextTokens: { a: 65536 }, error: "" });
    expect(normalizeLlmHealth({
      ok: false, status: 401, models: [], error: "unauthorized",
    })).toEqual({ ok: false, status: 401, models: [],
      modelContextTokens: {}, error: "unauthorized" });
    expect(normalizeLlmHealth(null))
      .toEqual({ ok: false, status: null, models: [],
        modelContextTokens: {}, error: "" });
  });
  it("context window: profile > provider metadata > 64k default", () => {
    // LI 2026-12-27: oMLX Qwen context 65536 shown as 128k.
    expect(resolveContextWindow(
      { llm_tools_json: { context_window_tokens: 65536 } }, 131072,
    )).toEqual({ tokens: 65536, source: "profile" });
    expect(resolveContextWindow(
      { llm_tools_json: {} }, 65536,
    )).toEqual({ tokens: 65536, source: "provider" });
    expect(resolveContextWindow({ llm_tools_json: "{}" }, null))
      .toEqual({ tokens: 64000, source: "default" });
    expect(resolveContextWindow(null, null))
      .toEqual({ tokens: 64000, source: "default" });
  });
});

describe("LLM profile payloads", () => {
  const draft = {
    preset: "openai", baseUrl: " https://api.openai.com/v1 ",
    model: " gpt-x ", apiKeySecretRef: "env:OPENAI_API_KEY",
    temperature: "0.2", maxTokens: "1024",
    toolsEnabled: true,
    builtinTools: ["read", "write", "edit", "grep", "glob", "bash"],
    mcpServersJson: "", maxTurns: "",
  };
  it("executor fields trim, parse numbers, null the blanks", () => {
    expect(llmExecutorFields(draft)).toEqual({
      llm_preset: "openai",
      llm_base_url: "https://api.openai.com/v1",
      llm_model: "gpt-x",
      llm_api_key_secret_ref: "env:OPENAI_API_KEY",
      llm_temperature: 0.2,
      llm_max_tokens: 1024,
      llm_tools_json: { enabled: true,
        builtin: ["read", "write", "edit", "grep", "glob", "bash"],
        mcp_servers: [] },
    });
    expect(llmExecutorFields(EMPTY_LLM_DRAFT)).toEqual({
      llm_preset: "generic", llm_base_url: null, llm_model: null,
      llm_api_key_secret_ref: null, llm_temperature: null,
      llm_max_tokens: null,
      llm_tools_json: { enabled: true,
        builtin: ["read", "write", "edit", "grep", "glob", "bash"],
        mcp_servers: [] },
    });
  });
  it("create payload is executor_kind llm with no ACP agent", () => {
    expect(llmProfileCreatePayload(
      { id: "llm-openai-gpt-x", name: "OpenAI · gpt-x", draft }))
      .toMatchObject({
        id: "llm-openai-gpt-x", executor_kind: "llm", agent_id: "",
        llm_model: "gpt-x", approval_policy_id: "default",
      });
  });
  it("draft round-trips a profile row", () => {
    const profile = {
      executor_kind: "llm", llm_preset: "ollama",
      llm_base_url: "http://127.0.0.1:11434/v1", llm_model: "llama3.1",
      llm_api_key_secret_ref: null, llm_temperature: 0,
      llm_max_tokens: null,
    };
    expect(isLlmProfile(profile)).toBe(true);
    expect(isLlmProfile({ executor_kind: "acp" })).toBe(false);
    expect(llmDraftFromProfile(profile)).toEqual({
      preset: "ollama", baseUrl: "http://127.0.0.1:11434/v1",
      model: "llama3.1", apiKeySecretRef: "", temperature: "0",
      maxTokens: "", toolsEnabled: true,
      builtinTools: ["read", "write", "edit", "grep", "glob", "bash"],
      mcpServersJson: "", maxTurns: "",
      executionDeadlineSecs: "", perTurnTimeoutSecs: "",
      contextWindowTokens: "", compactionTriggerPercent: "",
      compactionEnabled: true, maxRetries: "",
    });
    expect(llmExecutorFields(llmDraftFromProfile(profile)))
      .toEqual(expect.objectContaining({
        llm_temperature: 0, llm_max_tokens: null,
      }));
  });
  it("profile id slugs preset/model and avoids collisions", () => {
    expect(llmProfileId(draft, [])).toBe("llm-openai-gpt-x");
    expect(llmProfileId(draft, ["llm-openai-gpt-x"]))
      .toBe("llm-openai-gpt-x-2");
    expect(llmProfileId(EMPTY_LLM_DRAFT, [])).toBe("llm-generic");
  });
  it("validation rejects plaintext keys and bad numbers", () => {
    expect(llmDraftError(draft)).toBe("");
    expect(llmDraftError({ ...draft, baseUrl: "" })).toMatch(/base URL/);
    expect(llmDraftError({ ...draft, baseUrl: "api.openai.com" }))
      .toMatch(/http/);
    expect(llmDraftError({ ...draft, model: " " })).toMatch(/model/);
    expect(llmDraftError({ ...draft, apiKeySecretRef: "sk-plaintext" }))
      .toMatch(/secret reference/);
    expect(llmDraftError({ ...draft, apiKeySecretRef: "OPENAI_API_KEY" }))
      .toBe("");
    expect(llmDraftError({ ...draft, temperature: "3" }))
      .toMatch(/Temperature/);
    expect(llmDraftError({ ...draft, maxTokens: "1.5" }))
      .toMatch(/Max tokens/);
  });
});

describe("LLM tool-loop config", () => {
  it("round-trips tools/MCP config through the draft", () => {
    const profile = {
      executor_kind: "llm", llm_preset: "generic",
      llm_base_url: "http://127.0.0.1:8000/v1", llm_model: "m",
      llm_tools_json: {
        enabled: true, builtin: ["read", "grep"], max_turns: 7,
        mcp_servers: [{ name: "fs", command: "mcp-fs", args: ["."],
                        env: { TOKEN: "env:MY_TOKEN" } }],
      },
    };
    const draft = llmDraftFromProfile(profile);
    expect(draft.toolsEnabled).toBe(true);
    expect(draft.builtinTools).toEqual(["read", "grep"]);
    expect(draft.maxTurns).toBe("7");
    expect(llmDraftError({ ...draft, baseUrl: "http://x/v1", model: "m" }))
      .toBe("");
    expect(llmExecutorFields(draft).llm_tools_json).toEqual({
      enabled: true, builtin: ["read", "grep"], max_turns: 7,
      mcp_servers: [{ name: "fs", command: "mcp-fs", args: ["."],
                      env: { TOKEN: "env:MY_TOKEN" } }],
    });
  });
  it("rejects plaintext MCP env and bad max turns", () => {
    const base = { ...EMPTY_LLM_DRAFT, baseUrl: "http://x/v1", model: "m" };
    expect(llmDraftError({ ...base,
      mcpServersJson: '[{"name":"x","command":"c","env":{"T":"sk-live"}}]' }))
      .toContain("secret references");
    expect(llmDraftError({ ...base, mcpServersJson: "not json" }))
      .toContain("JSON array");
    expect(llmDraftError({ ...base, maxTurns: "0" }))
      .toContain("Max tool turns");
  });
});
