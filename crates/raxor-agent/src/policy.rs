//! Tool risk classification, subagent profiles, allowlists, and
//! RAXOR policy mapping.
//!
//! Provenance: adapted from RIGA (https://github.com/haymant/riga)
//! at commit `7f0bc6e90f76d050876434d463be0916d47f27a0`, MIT
//! License, Copyright (c) 2026 Haymant:
//! - `ToolRisk` / `ToolPolicy` / `ApprovalDecision` vocabulary and
//!   evaluation shape from `crates/riga-kernel/src/policy.rs`;
//! - `AgentProfile` + the explore/plan/build/review profile data
//!   from `crates/riga-server/src/catalog.rs`;
//! - `allowed_tools_for` (declared tools + run grants) and
//!   `profile_tool_permission` from `crates/riga-server/src/ws.rs`.
//!
//! RAXOR changes (WORKFLOW-ADR §10.1/R2, RIGA-INVENTORY §4):
//! - **Unknown tools are NOT read-only.** RIGA classified unknown
//!   (MCP/future) tools `ReadOnly`; RAXOR inverts that default to
//!   [`ToolRisk::Unknown`], which requires approval and counts as
//!   mutating for read-only profiles.
//! - RAXOR authorization is authoritative: a profile allowlist is
//!   an *input* to policy evaluation, never an independent grant.
//!   A read-only profile denies mutation even if the tool is
//!   declared/granted and even if a user approved it; mutating
//!   tools on a mutating profile are approval-gated.
//! - Tools map to RAXOR capability strings (`fs.read`, `fs.write`,
//!   `shell.exec`, `net.access`, `agent.dispatch`, `tool.unknown`)
//!   matching the server bridge's approval capabilities.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolRisk {
    ReadOnly,
    WorkspaceWrite,
    ProcessExecution,
    NetworkAccess,
    Destructive,
    /// A change to the run's own capabilities, such as granting a
    /// subagent a tool it does not have by default, or dispatching
    /// a subagent. Requires approval, but is not workspace work.
    CapabilityChange,
    /// Unclassified tool (MCP/future). RAXOR treats it as external
    /// and potentially mutating until classified — the inverse of
    /// RIGA's read-only default.
    Unknown,
}

impl ToolRisk {
    /// Classify a tool by the risk it carries.
    pub fn for_tool(name: &str) -> Self {
        let base = name
            .split('(')
            .next()
            .unwrap_or(name)
            .trim()
            .to_ascii_lowercase();
        match base.as_str() {
            "read" | "glob" | "grep" | "search" | "list" | "skill" | "update_plan"
            | "update_todos" | "update_graph" | "set_model_budget" => Self::ReadOnly,
            "write" | "edit" | "patch" | "apply_patch" | "delete" | "move" | "create_file" => {
                Self::WorkspaceWrite
            }
            "bash" | "shell" | "execute" | "terminal" => Self::ProcessExecution,
            "web" | "webfetch" | "websearch" | "fetch" => Self::NetworkAccess,
            "grant_tools" | "reset_tools" | "task" | "dispatch" => Self::CapabilityChange,
            "rm" | "destroy" | "drop" | "wipe" => Self::Destructive,
            _ => Self::Unknown,
        }
    }

    /// Whether this risk can mutate workspace/run state. Unknown
    /// counts as mutating (fail closed).
    pub fn is_mutating(self) -> bool {
        matches!(
            self,
            Self::WorkspaceWrite
                | Self::ProcessExecution
                | Self::Destructive
                | Self::CapabilityChange
                | Self::Unknown
        )
    }

    /// RAXOR capability string for approval binding/audit.
    pub fn capability(self) -> &'static str {
        match self {
            Self::ReadOnly => "fs.read",
            Self::WorkspaceWrite | Self::Destructive => "fs.write",
            Self::ProcessExecution => "shell.exec",
            Self::NetworkAccess => "net.access",
            Self::CapabilityChange => "agent.dispatch",
            Self::Unknown => "tool.unknown",
        }
    }
}

/// Map an ACP tool-call `kind`/`title` to a tool name for policy
/// evaluation (ACP kinds: read/edit/delete/move/search/execute/
/// think/fetch/other).
pub fn tool_name_for_acp(kind: &str, title: &str) -> String {
    match kind {
        "read" => "read".into(),
        "search" => "grep".into(),
        "edit" | "delete" | "move" => "write".into(),
        "execute" => "bash".into(),
        "fetch" => "webfetch".into(),
        "think" => "read".into(),
        _ => {
            let title = title.trim().to_ascii_lowercase();
            let first = title.split_whitespace().next().unwrap_or("");
            match first {
                "read" | "write" | "edit" | "patch" | "bash" | "shell" | "grep" | "glob"
                | "webfetch" | "websearch" => first.to_string(),
                _ if title.is_empty() => "unknown".into(),
                _ => title,
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision {
    Allow,
    RequireApproval,
    Deny,
}

/// Policy switches (RIGA `ToolPolicy`, same fields/defaults).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolPolicy {
    pub allow_read_only: bool,
    pub allow_workspace_writes: bool,
    pub allow_process_execution: bool,
    pub allow_network: bool,
    pub allow_destructive: bool,
}

impl Default for ToolPolicy {
    fn default() -> Self {
        Self {
            allow_read_only: true,
            allow_workspace_writes: false,
            allow_process_execution: false,
            allow_network: false,
            allow_destructive: false,
        }
    }
}

impl ToolPolicy {
    pub fn evaluate(&self, risk: ToolRisk) -> ApprovalDecision {
        match risk {
            ToolRisk::ReadOnly if self.allow_read_only => ApprovalDecision::Allow,
            ToolRisk::WorkspaceWrite if self.allow_workspace_writes => ApprovalDecision::Allow,
            ToolRisk::ProcessExecution if self.allow_process_execution => ApprovalDecision::Allow,
            ToolRisk::NetworkAccess if self.allow_network => ApprovalDecision::Allow,
            ToolRisk::Destructive if self.allow_destructive => ApprovalDecision::Allow,
            ToolRisk::Destructive => ApprovalDecision::Deny,
            ToolRisk::ReadOnly => ApprovalDecision::Deny,
            // Writes/process/network/capability/unknown: gated.
            _ => ApprovalDecision::RequireApproval,
        }
    }
}

/// Subagent profile (RIGA catalog `AgentProfile`, same shape).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentProfile {
    pub name: String,
    pub aliases: Vec<String>,
    pub purpose: String,
    pub tools: Vec<String>,
    pub model_preference: String,
    pub read_only: bool,
    pub system_rules: Vec<String>,
    pub output_format: Vec<String>,
}

#[allow(clippy::too_many_arguments)]
fn agent_profile(
    name: &str,
    aliases: &[&str],
    read_only: bool,
    purpose: &str,
    tools: &[&str],
    model_preference: &str,
    system_rules: &[&str],
    output_format: &[&str],
) -> AgentProfile {
    AgentProfile {
        name: name.into(),
        aliases: aliases.iter().map(|alias| (*alias).into()).collect(),
        purpose: purpose.into(),
        tools: tools.iter().map(|tool| (*tool).into()).collect(),
        model_preference: model_preference.into(),
        read_only,
        system_rules: system_rules.iter().map(|rule| (*rule).into()).collect(),
        output_format: output_format.iter().map(|item| (*item).into()).collect(),
    }
}

/// The RIGA profile catalog, copied as data (see provenance).
pub fn agent_profiles() -> Vec<AgentProfile> {
    vec![
        agent_profile(
            "explore",
            &["scout", "explorer"],
            true,
            "Fast, read-only codebase reconnaissance with compressed hand-off context.",
            &["read", "glob", "grep", "skill", "bash"],
            "cheapest/fastest capable model",
            &[
                "Never ask questions; make reasonable assumptions and document them.",
                "Never create, modify, delete files, install packages, or change system state.",
                "Use workspace-relative paths and line numbers whenever possible.",
            ],
            &["Summary", "Answer", "Files Retrieved", "Key Code", "Architecture", "Start Here"],
        ),
        agent_profile(
            "plan",
            &["planner"],
            true,
            "Turn requirements and exploration findings into a concrete implementation plan.",
            // No `bash`: a planner must not execute (RIGA catalog note).
            &["read", "glob", "grep", "skill"],
            "strong reasoning model",
            &[
                "Never ask questions and never edit files.",
                "Produce the plan only: do not run shell commands, write files, or dispatch agents. Read and search to inform the plan if needed.",
                "Return the plan as your reply and stop.",
                "You cannot dispatch another agent: the task tool is not available to this read-only profile. Return the plan to the parent orchestrator, which will dispatch build if implementation is needed.",
                "Keep steps actionable at file and function level.",
                "State risks and assumptions explicitly.",
            ],
            &["Goal", "Plan", "Files to Modify", "New Files", "Risks / Assumptions"],
        ),
        agent_profile(
            "build",
            &["executor", "worker"],
            false,
            "Implement a well-scoped task completely and validate it with repository checks.",
            &["read", "write", "glob", "grep", "bash", "task", "skill"],
            "capable coding model",
            &[
                "Never ask questions; complete the task or document a blocker.",
                "Respect write and shell capability gates and approval requirements.",
                "Create one file per `write` call, with `path` and `content`; never batch several files into one call.",
                "Run one command per `bash` call, with `command`; do not pass an array of commands.",
                "Write under the workspace root shown below, using its absolute path when a relative path would be ambiguous.",
                "Create the files before running anything that needs them: never run `npm install` (or another install) before the manifest it reads (`package.json`, `requirements.txt`, …) exists.",
                "After changes, run the project's own validation scripts.",
            ],
            &["Completed", "Files Changed", "Notes"],
        ),
        agent_profile(
            "review",
            &["reviewer"],
            true,
            "Independently review a build result for correctness, security, tests, and maintainability.",
            &["read", "glob", "grep", "skill", "bash"],
            "strong reasoning model",
            &[
                "Never modify files or change system state.",
                "Inspect git diff, tests, security boundaries, and failure modes.",
                "Report actionable findings with severity and file references.",
            ],
            &["Summary", "Findings", "Validation", "Recommendation"],
        ),
    ]
}

pub fn find_agent_profile(name: &str) -> Option<AgentProfile> {
    let normalized = name.trim().to_ascii_lowercase();
    agent_profiles().into_iter().find(|profile| {
        profile.name == normalized || profile.aliases.iter().any(|alias| alias == &normalized)
    })
}

/// Run-state tools every profile has (RIGA `allowed_tools_for`).
const RUN_STATE_TOOLS: [&str; 6] = [
    "update_plan",
    "update_todos",
    "update_graph",
    "set_model_budget",
    "grant_tools",
    "reset_tools",
];

/// Effective tool allowlist for a profile: run-state tools +
/// declared tools + run grants, intersected with an optional
/// caller allowlist, with mutating tools stripped for read-only
/// profiles (RAXOR hardening over RIGA: a read-only profile that
/// declares `bash` keeps it only as approval-gated process
/// execution — see [`authorize_tool`] — while write/dispatch/
/// grant tools are removed outright so it cannot exceed its remit
/// by accident or by grant).
pub fn allowed_tools_for(
    profile: &AgentProfile,
    grants: Option<&[String]>,
    caller_allowlist: Option<&[String]>,
) -> Vec<String> {
    let mut allowed: Vec<String> = RUN_STATE_TOOLS.iter().map(|t| t.to_string()).collect();
    for tool in &profile.tools {
        let base = tool.split('(').next().unwrap_or(tool).trim();
        if !base.is_empty() && !allowed.iter().any(|name| name == base) {
            allowed.push(base.to_owned());
        }
    }
    if let Some(grants) = grants {
        for tool in grants {
            if !allowed.iter().any(|name| name == tool) {
                allowed.push(tool.clone());
            }
        }
    }
    if profile.read_only {
        allowed.retain(|tool| {
            !matches!(
                ToolRisk::for_tool(tool),
                ToolRisk::WorkspaceWrite | ToolRisk::Destructive | ToolRisk::CapabilityChange
            )
        });
    }
    if let Some(caller) = caller_allowlist {
        allowed.retain(|tool| caller.iter().any(|c| c == tool));
    }
    allowed
}

/// Full RAXOR policy evaluation for one tool call: allowlist
/// membership (RIGA `profile_tool_permission`), read-only denial,
/// then risk policy. `approved_by` is the server-recorded
/// approver for an approval-gated tool; approval never overrides
/// allowlist or read-only denial.
pub fn authorize_tool(
    profile: &AgentProfile,
    allowed_tools: &[String],
    tool_name: &str,
    policy: &ToolPolicy,
    approved_by: Option<&str>,
) -> Result<ToolRisk, String> {
    let risk = ToolRisk::for_tool(tool_name);
    if !allowed_tools.iter().any(|allowed| allowed == tool_name) {
        return Err(format!(
            "`{tool_name}` is not available to the `{}` subagent profile",
            profile.name
        ));
    }
    if profile.read_only
        && matches!(
            risk,
            ToolRisk::WorkspaceWrite | ToolRisk::Destructive | ToolRisk::CapabilityChange
        )
    {
        return Err(format!(
            "`{tool_name}` is denied: the `{}` profile is read-only and \
             cannot mutate, dispatch, or change capabilities",
            profile.name
        ));
    }
    if profile.read_only && risk == ToolRisk::Unknown {
        return Err(format!(
            "`{tool_name}` is denied: unclassified tools are treated as \
             mutating and the `{}` profile is read-only",
            profile.name
        ));
    }
    match policy.evaluate(risk) {
        ApprovalDecision::Allow => Ok(risk),
        ApprovalDecision::Deny => Err(format!("`{tool_name}` is denied by policy")),
        ApprovalDecision::RequireApproval => match approved_by {
            Some(actor) if !actor.trim().is_empty() && actor != "executor" => Ok(risk),
            _ => Err(format!(
                "approval required for tool `{tool_name}` ({})",
                risk.capability()
            )),
        },
    }
}

/// Whether a tool call needs a server approval gate under this
/// profile/policy (mutation on a mutating profile, process
/// execution, network, unknown). Read-only denial is separate:
/// [`authorize_tool`] errors before any gate is offered.
pub fn requires_approval(profile: &AgentProfile, tool_name: &str, policy: &ToolPolicy) -> bool {
    let _ = profile;
    policy.evaluate(ToolRisk::for_tool(tool_name)) == ApprovalDecision::RequireApproval
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_tool_is_not_read_only() {
        // The RIGA default inverted (RIGA-INVENTORY §4).
        assert_eq!(ToolRisk::for_tool("mcp_x_y"), ToolRisk::Unknown);
        assert!(ToolRisk::Unknown.is_mutating());
        assert_eq!(
            ToolPolicy::default().evaluate(ToolRisk::Unknown),
            ApprovalDecision::RequireApproval
        );
    }

    #[test]
    fn read_only_profile_denies_writes_even_if_granted_and_approved() {
        let explore = find_agent_profile("explore").unwrap();
        let allowed = allowed_tools_for(
            &explore,
            Some(&["write".to_string(), "task".to_string()]),
            None,
        );
        assert!(!allowed.iter().any(|t| t == "write" || t == "task"));
        let err = authorize_tool(
            &explore,
            &allowed,
            "write",
            &ToolPolicy::default(),
            Some("operator"),
        )
        .unwrap_err();
        assert!(
            err.contains("not available") || err.contains("read-only"),
            "{err}"
        );
        // Even with write force-added to the allowlist, read-only wins.
        let mut forced = allowed.clone();
        forced.push("write".into());
        let err = authorize_tool(
            &explore,
            &forced,
            "write",
            &ToolPolicy::default(),
            Some("operator"),
        )
        .unwrap_err();
        assert!(err.contains("read-only"), "{err}");
    }

    #[test]
    fn mutation_is_approval_gated_on_mutating_profile() {
        let build = find_agent_profile("build").unwrap();
        let allowed = allowed_tools_for(&build, None, None);
        assert!(requires_approval(&build, "write", &ToolPolicy::default()));
        assert!(authorize_tool(&build, &allowed, "write", &ToolPolicy::default(), None).is_err());
        assert_eq!(
            authorize_tool(
                &build,
                &allowed,
                "write",
                &ToolPolicy::default(),
                Some("operator")
            )
            .unwrap(),
            ToolRisk::WorkspaceWrite
        );
        // Read tools pass without approval; unlisted tools deny.
        assert!(authorize_tool(&build, &allowed, "read", &ToolPolicy::default(), None).is_ok());
        assert!(authorize_tool(
            &build,
            &allowed,
            "webfetch",
            &ToolPolicy::default(),
            Some("op")
        )
        .is_err());
    }

    #[test]
    fn caller_allowlist_intersects_and_capabilities_map() {
        let build = find_agent_profile("executor").unwrap(); // alias
        let allowed = allowed_tools_for(&build, None, Some(&["read".into(), "grep".into()]));
        assert_eq!(allowed, vec!["read".to_string(), "grep".to_string()]);
        assert_eq!(ToolRisk::for_tool("bash").capability(), "shell.exec");
        assert_eq!(tool_name_for_acp("edit", "Edit file"), "write");
        assert_eq!(tool_name_for_acp("execute", "Run"), "bash");
        assert_eq!(tool_name_for_acp("other", "mystery"), "mystery");
    }

    #[test]
    fn destructive_denied_even_with_approval() {
        let build = find_agent_profile("build").unwrap();
        let mut allowed = allowed_tools_for(&build, None, None);
        allowed.push("rm".into());
        assert!(authorize_tool(
            &build,
            &allowed,
            "rm",
            &ToolPolicy::default(),
            Some("operator")
        )
        .is_err());
    }
}
