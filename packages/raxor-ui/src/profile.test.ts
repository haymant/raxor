import { describe, expect, it } from "vitest";
import {
  executorSaveFields, isWorkflowProfile, normalizeRules,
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
    });
  });
});
