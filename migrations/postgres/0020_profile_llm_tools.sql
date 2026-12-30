-- Direct LLM tool loop (Wave A, docs/LLM-PROVIDERS.md): per-profile
-- tool configuration for executor_kind='llm' — builtin workspace
-- tools, stdio MCP servers (secret refs only, never values),
-- iteration/context budgets. NULL = defaults (tools on when a
-- workspace/worktree is bound, all builtins, no MCP servers).
ALTER TABLE profiles ADD COLUMN IF NOT EXISTS llm_tools_json TEXT;
