-- Git handler registry (docs/HANDLER-REGISTRY.md): owner-scoped
-- handler repos cloned into the lake cache plus immutable handler
-- entries snapshotted per confirmed commit. Templates pin
-- (repo_id, handler_key, commit_sha, source_hash); entries are
-- retained across syncs and archival so pinned revisions keep
-- executing their exact source. The system-owned local registry
-- (id 'local', lake/handlers-repo) is seeded by the server.
CREATE TABLE IF NOT EXISTS handler_repos (
  id TEXT PRIMARY KEY,
  owner_id TEXT NOT NULL,
  name TEXT NOT NULL,
  source TEXT NOT NULL,
  branch TEXT,
  status TEXT NOT NULL DEFAULT 'pending_review',
  current_commit TEXT,
  pending_commit TEXT,
  pending_diff_json TEXT,
  remote_url TEXT,
  clone_path TEXT,
  last_sync_at TEXT,
  last_error TEXT,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  archived_at TEXT
);
CREATE INDEX IF NOT EXISTS idx_handler_repos_owner
  ON handler_repos(owner_id, status);
CREATE TABLE IF NOT EXISTS handler_entries (
  id TEXT PRIMARY KEY,
  repo_id TEXT NOT NULL,
  owner_id TEXT NOT NULL,
  handler_key TEXT NOT NULL,
  namespace TEXT NOT NULL,
  name TEXT NOT NULL,
  version TEXT NOT NULL,
  schema_version INTEGER NOT NULL DEFAULT 1,
  language TEXT NOT NULL,
  path TEXT NOT NULL,
  commit_sha TEXT NOT NULL,
  source_hash TEXT NOT NULL,
  spec_json TEXT NOT NULL,
  source_text TEXT NOT NULL,
  handler_toml TEXT NOT NULL,
  readme TEXT,
  effect_class TEXT NOT NULL,
  mutating INTEGER NOT NULL DEFAULT 0,
  permissions_json TEXT NOT NULL DEFAULT '{}',
  description TEXT NOT NULL DEFAULT '',
  tags_json TEXT NOT NULL DEFAULT '[]',
  created_at TEXT NOT NULL,
  UNIQUE(repo_id, handler_key, commit_sha)
);
CREATE INDEX IF NOT EXISTS idx_handler_entries_owner_key
  ON handler_entries(owner_id, handler_key);
CREATE INDEX IF NOT EXISTS idx_handler_entries_repo_commit
  ON handler_entries(repo_id, commit_sha);
