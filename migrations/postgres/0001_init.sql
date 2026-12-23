-- RAXOR 0001_init (postgres) — one logical schema, dialect dirs per ADR review J.

CREATE TABLE IF NOT EXISTS schema_migrations (version TEXT PRIMARY KEY, applied_at TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS api_keys (
  id TEXT PRIMARY KEY, name TEXT NOT NULL, token_hash TEXT NOT NULL UNIQUE,
  scopes_json TEXT NOT NULL DEFAULT '["read"]', expires_at TEXT, revoked_at TEXT,
  last_used_at TEXT, created_at TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS execution_hosts (
  id TEXT PRIMARY KEY, owner_id TEXT NOT NULL DEFAULT 'local', kind TEXT NOT NULL,
  name TEXT NOT NULL, platform TEXT, endpoint_ref TEXT,
  status TEXT NOT NULL DEFAULT 'active', created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS workspaces (
  id TEXT PRIMARY KEY, owner_id TEXT NOT NULL DEFAULT 'local',
  host_id TEXT NOT NULL REFERENCES execution_hosts(id), name TEXT NOT NULL,
  root_path TEXT NOT NULL, vcs_kind TEXT NOT NULL DEFAULT 'none',
  status TEXT NOT NULL DEFAULT 'active', policy_version INTEGER NOT NULL DEFAULT 1,
  policy_json TEXT NOT NULL DEFAULT '{}', created_by_key_id TEXT,
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL, archived_at TEXT,
  UNIQUE(host_id, root_path));
CREATE TABLE IF NOT EXISTS conversations (
  id TEXT PRIMARY KEY, owner_id TEXT NOT NULL DEFAULT 'local', title TEXT,
  active_session_id TEXT, primary_workspace_id TEXT REFERENCES workspaces(id),
  primary_worktree_id TEXT, status TEXT NOT NULL DEFAULT 'active',
  created_by_key_id TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL, archived_at TEXT);
CREATE TABLE IF NOT EXISTS workspace_worktrees (
  id TEXT PRIMARY KEY, workspace_id TEXT NOT NULL REFERENCES workspaces(id),
  conversation_id TEXT REFERENCES conversations(id), root_path TEXT NOT NULL,
  branch TEXT NOT NULL, base_ref TEXT NOT NULL, base_commit TEXT,
  status TEXT NOT NULL DEFAULT 'active', created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL, removed_at TEXT);
CREATE TABLE IF NOT EXISTS agents (
  id TEXT PRIMARY KEY, owner_id TEXT NOT NULL DEFAULT 'local', name TEXT NOT NULL,
  transport TEXT NOT NULL DEFAULT 'stdio', command TEXT, args_json TEXT NOT NULL DEFAULT '[]',
  endpoint_ref TEXT, env_refs_json TEXT NOT NULL DEFAULT '[]',
  enabled INTEGER NOT NULL DEFAULT 1, created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS approval_policies (
  id TEXT NOT NULL, revision INTEGER NOT NULL, name TEXT NOT NULL,
  rules_json TEXT NOT NULL DEFAULT '{}', created_at TEXT NOT NULL,
  PRIMARY KEY(id, revision));
CREATE TABLE IF NOT EXISTS profiles (
  id TEXT NOT NULL, revision INTEGER NOT NULL, owner_id TEXT NOT NULL DEFAULT 'local',
  name TEXT NOT NULL, description TEXT, agent_id TEXT NOT NULL, model_id TEXT,
  instructions TEXT, enabled_tools_json TEXT NOT NULL DEFAULT '[]',
  workflow_template_id TEXT, approval_policy_id TEXT NOT NULL DEFAULT 'default',
  workspace_policy_json TEXT NOT NULL DEFAULT '{}', status TEXT NOT NULL DEFAULT 'active',
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL, PRIMARY KEY(id, revision));
CREATE TABLE IF NOT EXISTS acp_sessions (
  id TEXT PRIMARY KEY, conversation_id TEXT NOT NULL REFERENCES conversations(id),
  agent_id TEXT NOT NULL, transport TEXT NOT NULL DEFAULT 'stdio',
  protocol_revision TEXT NOT NULL DEFAULT '1', acp_session_id TEXT,
  status TEXT NOT NULL DEFAULT 'new', remote_endpoint TEXT,
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL, closed_at TEXT, archived_at TEXT);
CREATE TABLE IF NOT EXISTS workflows (
  id TEXT PRIMARY KEY, run_id TEXT, status TEXT NOT NULL DEFAULT 'active',
  current_revision INTEGER NOT NULL DEFAULT 1, created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS runs (
  id TEXT PRIMARY KEY, conversation_id TEXT NOT NULL REFERENCES conversations(id),
  acp_session_id TEXT, profile_id TEXT NOT NULL DEFAULT 'default',
  profile_revision INTEGER NOT NULL DEFAULT 1, workflow_id TEXT,
  workspace_id TEXT, worktree_id TEXT, parent_run_id TEXT,
  status TEXT NOT NULL DEFAULT 'queued', event_sequence INTEGER NOT NULL DEFAULT 0,
  created_by_key_id TEXT, created_at TEXT NOT NULL, started_at TEXT, completed_at TEXT, archived_at TEXT);
CREATE TABLE IF NOT EXISTS messages (
  id TEXT PRIMARY KEY, conversation_id TEXT NOT NULL, run_id TEXT, role TEXT NOT NULL,
  content_json TEXT NOT NULL, sequence INTEGER NOT NULL DEFAULT 0, created_at TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS run_snapshots (
  run_id TEXT NOT NULL, revision INTEGER NOT NULL, state_json TEXT NOT NULL,
  updated_at TEXT NOT NULL, PRIMARY KEY(run_id, revision));
CREATE TABLE IF NOT EXISTS workflow_revisions (
  id TEXT PRIMARY KEY, workflow_id TEXT NOT NULL, revision INTEGER NOT NULL,
  run_id TEXT, status TEXT NOT NULL DEFAULT 'active', graph_json TEXT NOT NULL DEFAULT '{}',
  created_at TEXT NOT NULL, created_by TEXT, UNIQUE(workflow_id, revision));
CREATE TABLE IF NOT EXISTS workflow_places (
  id TEXT PRIMARY KEY, workflow_revision_id TEXT NOT NULL, place_key TEXT NOT NULL,
  kind TEXT NOT NULL, label TEXT, metadata_json TEXT NOT NULL DEFAULT '{}',
  UNIQUE(workflow_revision_id, place_key));
CREATE TABLE IF NOT EXISTS workflow_transitions (
  id TEXT PRIMARY KEY, workflow_revision_id TEXT NOT NULL, transition_key TEXT NOT NULL,
  node_class TEXT NOT NULL DEFAULT 'semantic', input_places_json TEXT NOT NULL DEFAULT '[]',
  output_places_json TEXT NOT NULL DEFAULT '[]', join_policy TEXT, failure_policy TEXT,
  retry_policy_json TEXT NOT NULL DEFAULT '{}', resource_policy_json TEXT NOT NULL DEFAULT '{}',
  metadata_json TEXT NOT NULL DEFAULT '{}', UNIQUE(workflow_revision_id, transition_key));
CREATE TABLE IF NOT EXISTS workflow_tokens (
  id TEXT PRIMARY KEY, workflow_revision_id TEXT NOT NULL, run_id TEXT,
  token_key TEXT NOT NULL, parent_token_id TEXT, place_id TEXT, state TEXT NOT NULL,
  branch_key TEXT, payload_ref TEXT, provenance_json TEXT NOT NULL DEFAULT '{}',
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS workflow_events (
  event_id TEXT PRIMARY KEY, run_id TEXT NOT NULL, workflow_id TEXT,
  sequence INTEGER NOT NULL, previous_revision INTEGER, revision INTEGER,
  kind TEXT NOT NULL, payload_json TEXT NOT NULL, source TEXT NOT NULL,
  created_at TEXT NOT NULL, UNIQUE(run_id, sequence));
CREATE TABLE IF NOT EXISTS workflow_effects (
  id TEXT PRIMARY KEY, idempotency_key TEXT NOT NULL UNIQUE, run_id TEXT,
  token_id TEXT, transition_id TEXT, attempt INTEGER NOT NULL DEFAULT 1,
  status TEXT NOT NULL DEFAULT 'intent', intent_json TEXT NOT NULL DEFAULT '{}',
  result_json TEXT, provider_correlation_id TEXT, lease_owner TEXT,
  started_at TEXT, completed_at TEXT);
CREATE TABLE IF NOT EXISTS workflow_leases (
  id TEXT PRIMARY KEY, token_id TEXT NOT NULL, transition_id TEXT NOT NULL,
  owner_id TEXT NOT NULL, status TEXT NOT NULL DEFAULT 'active',
  lease_expires_at TEXT NOT NULL, heartbeat_at TEXT, attempt INTEGER NOT NULL DEFAULT 1,
  retry_after TEXT, fencing_epoch INTEGER NOT NULL DEFAULT 1);
CREATE TABLE IF NOT EXISTS approvals (
  id TEXT PRIMARY KEY, conversation_id TEXT, session_id TEXT, run_id TEXT,
  workflow_id TEXT, token_id TEXT, transition_id TEXT, tool_call_id TEXT,
  capability TEXT NOT NULL, target_json TEXT NOT NULL DEFAULT '{}',
  workspace_id TEXT, worktree_id TEXT, status TEXT NOT NULL DEFAULT 'pending',
  scope TEXT, policy_revision INTEGER NOT NULL DEFAULT 1, expires_at TEXT,
  created_at TEXT NOT NULL, decided_at TEXT, decided_by TEXT, revocation_reason TEXT);
CREATE TABLE IF NOT EXISTS capability_grants (
  id TEXT PRIMARY KEY, session_id TEXT, conversation_id TEXT, workspace_id TEXT,
  worktree_id TEXT, capability TEXT NOT NULL, target_pattern TEXT, target_path TEXT,
  policy_revision INTEGER NOT NULL DEFAULT 1, expires_at TEXT, revoked_at TEXT,
  revoked_reason TEXT, created_at TEXT NOT NULL, created_by TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS artifacts (
  id TEXT PRIMARY KEY, conversation_id TEXT, session_id TEXT, run_id TEXT,
  workflow_id TEXT, name TEXT, storage_key TEXT NOT NULL, content_hash TEXT,
  mime_type TEXT, byte_size INTEGER NOT NULL DEFAULT 0,
  metadata_json TEXT NOT NULL DEFAULT '{}', retention_class TEXT NOT NULL DEFAULT 'standard',
  created_at TEXT NOT NULL, updated_at TEXT, deleted_at TEXT);
CREATE INDEX IF NOT EXISTS idx_conversations_status ON conversations(status);
CREATE INDEX IF NOT EXISTS idx_runs_conversation ON runs(conversation_id);
CREATE INDEX IF NOT EXISTS idx_messages_conversation ON messages(conversation_id, sequence);
CREATE INDEX IF NOT EXISTS idx_events_run ON workflow_events(run_id, sequence);
CREATE INDEX IF NOT EXISTS idx_approvals_status ON approvals(status);
CREATE INDEX IF NOT EXISTS idx_grants_lookup ON capability_grants(session_id, capability, revoked_at);
CREATE INDEX IF NOT EXISTS idx_tokens_run ON workflow_tokens(run_id);
CREATE INDEX IF NOT EXISTS idx_leases_token ON workflow_leases(token_id, transition_id, status);
