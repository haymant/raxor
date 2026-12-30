import { describe, expect, it } from "vitest";
import {
  executorSaveFields, isLlmProfile, isWorkflowProfile, normalizeRules,
  profileExecutor, profileOptionLabel,
} from "./profile";

describe("D6 policy rules normalization", () => {
  it("complete valid rules pass through", () => {
    expect(normalizeRules({
      readOnly: "allow", mutating: "deny", shell: "deny",
      network: "approval", extraDir: "deny",
    })).toEqual({
      readOnly: "allow", mutating: "deny", shell: "deny",
      network: "approval", extraDir: "deny",
    });
  });
  it("missing/invalid values fall back to seeded defaults", () => {
    expect(normalizeRules({ shell: "sometimes" })).toEqual({
      readOnly: "allow", mutating: "approval", shell: "approval",
      network: "approval", extraDir: "approval",
    });
    expect(normalizeRules('{"shell":"deny"}').shell).toBe("deny");
    expect(normalizeRules("not json").readOnly).toBe("allow");
    expect(normalizeRules(null).mutating).toBe("approval");
  });
});

describe("workflow profile executor fields", () => {
  const seeded = {
    id: "workflow-latest-file",
    name: "Workflow · Latest file first row",
    agent_id: "",
    executor_kind: "workflow",
    workflow_template_id: "latest-file-first-row",
    workflow_revision_policy: "latest",
    workflow_template_revision_id: null,
  };
  it("seeded workflow profile reads as workflow/latest", () => {
    expect(isWorkflowProfile(seeded)).toBe(true);
    expect(profileExecutor(seeded)).toEqual({
      executorKind: "workflow",
      workflowTemplateId: "latest-file-first-row",
      workflowRevisionPolicy: "latest",
      workflowTemplateRevisionId: "",
      llm: { preset: "generic", baseUrl: "", model: "",
        apiKeySecretRef: "", temperature: "", maxTokens: "",
        toolsEnabled: true,
        builtinTools: ["read", "write", "edit", "patch", "grep", "glob", "bash", "recall", "delegate", "publish_artifact"],
        mcpServersJson: "", maxTurns: "",
        executionDeadlineSecs: "", perTurnTimeoutSecs: "",
        contextWindowTokens: "", effectiveContextWindowTokens: "",
        localMemoryBudgetGb: "", kvKbPerToken: "",
        compactionTriggerPercent: "",
        compactionEnabled: true, maxRetries: "",
        localMode: null, prefillWatchdogSecs: "", heartbeatSecs: "",
        adaptiveContext: null },
    });
    expect(profileOptionLabel(seeded)).toBe(
      "Workflow · Latest file first row · workflow (latest-file-first-row)");
  });
  it("ACP profiles (incl. pre-0017 rows) read as acp", () => {
    expect(isWorkflowProfile({ agent_id: "copilot" })).toBe(false);
    expect(profileExecutor({ agent_id: "copilot" }).executorKind).toBe("acp");
    expect(profileOptionLabel(
      { name: "GitHub Copilot CLI", agent_id: "copilot" }))
      .toBe("GitHub Copilot CLI · copilot");
  });
  it("save fields round-trip workflow latest/pinned and acp", () => {
    expect(executorSaveFields({
      executorKind: "workflow", agentId: "copilot",
      workflowTemplateId: "latest-file-first-row",
      workflowRevisionPolicy: "latest",
      workflowTemplateRevisionId: "rev-1",
    })).toEqual({
      executor_kind: "workflow", agent_id: "",
      workflow_template_id: "latest-file-first-row",
      workflow_revision_policy: "latest",
      workflow_template_revision_id: null,
      llm_preset: "generic", llm_base_url: null, llm_model: null,
      llm_api_key_secret_ref: null, llm_temperature: null,
      llm_max_tokens: null,
      llm_tools_json: { enabled: true,
        builtin: ["read", "write", "edit", "patch", "grep", "glob", "bash", "recall", "delegate", "publish_artifact"],
        mcp_servers: [] },
    });
    expect(executorSaveFields({
      executorKind: "workflow", agentId: "",
      workflowTemplateId: "t1", workflowRevisionPolicy: "pinned",
      workflowTemplateRevisionId: "rev-9",
    }).workflow_template_revision_id).toBe("rev-9");
    expect(executorSaveFields({
      executorKind: "acp", agentId: "opencode",
      workflowTemplateId: "t1", workflowRevisionPolicy: "pinned",
      workflowTemplateRevisionId: "rev-9",
    })).toEqual({
      executor_kind: "acp", agent_id: "opencode",
      workflow_template_id: "t1",
      workflow_revision_policy: "pinned",
      workflow_template_revision_id: "rev-9",
      llm_preset: "generic", llm_base_url: null, llm_model: null,
      llm_api_key_secret_ref: null, llm_temperature: null,
      llm_max_tokens: null,
      llm_tools_json: { enabled: true,
        builtin: ["read", "write", "edit", "patch", "grep", "glob", "bash", "recall", "delegate", "publish_artifact"],
        mcp_servers: [] },
    });
  });
  it("LLM profile reads, labels, and round-trips llm fields", () => {
    const llmProfile = {
      id: "llm-ollama-llama3-1", name: "Ollama · llama3.1",
      agent_id: "", executor_kind: "llm", llm_preset: "ollama",
      llm_base_url: "http://127.0.0.1:11434/v1", llm_model: "llama3.1",
      llm_api_key_secret_ref: null, llm_temperature: 0.2,
      llm_max_tokens: 512,
    };
    expect(isLlmProfile(llmProfile)).toBe(true);
    expect(isWorkflowProfile(llmProfile)).toBe(false);
    expect(profileOptionLabel(llmProfile))
      .toBe("Ollama · llama3.1 · llm (Ollama/llama3.1)");
    const exec = profileExecutor(llmProfile);
    expect(exec.executorKind).toBe("llm");
    expect(executorSaveFields({
      executorKind: exec.executorKind, agentId: "copilot",
      workflowTemplateId: exec.workflowTemplateId,
      workflowRevisionPolicy: exec.workflowRevisionPolicy,
      workflowTemplateRevisionId: exec.workflowTemplateRevisionId,
      llm: exec.llm,
    })).toEqual({
      executor_kind: "llm", agent_id: "",
      workflow_template_id: null, workflow_revision_policy: "latest",
      workflow_template_revision_id: null,
      llm_preset: "ollama",
      llm_base_url: "http://127.0.0.1:11434/v1",
      llm_model: "llama3.1", llm_api_key_secret_ref: null,
      llm_temperature: 0.2, llm_max_tokens: 512,
      llm_tools_json: { enabled: true,
        builtin: ["read", "write", "edit", "patch", "grep", "glob", "bash", "recall", "delegate", "publish_artifact"],
        mcp_servers: [] },
    });
  });
});
