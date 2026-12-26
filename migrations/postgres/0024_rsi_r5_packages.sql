-- RSI R5: Postgres parity with the SQLite migration; not
-- live-tested against a Postgres server (same caveat as
-- earlier waves). Signed packages + install grants.
-- One row per owner+package name (the current install; updates
-- replace version/digest in place and append a history entry in
-- provenance_json). Declared capabilities come from the signed
-- manifest; granted capabilities are the subset the owner
-- approved at install review and are what runtime enforcement
-- checks. Denied installs are recorded with status 'denied' and
-- install nothing; removed installs keep the row (status
-- 'removed', grants revoked) so provenance survives.
CREATE TABLE IF NOT EXISTS package_installs (
  id TEXT PRIMARY KEY, owner_id TEXT NOT NULL,
  name TEXT NOT NULL, version TEXT NOT NULL,
  description TEXT NOT NULL DEFAULT '',
  bundle_digest TEXT NOT NULL,
  bundle_json TEXT NOT NULL,
  declared_json TEXT NOT NULL DEFAULT '{}',
  granted_json TEXT NOT NULL DEFAULT '[]',
  signer TEXT, signer_public_key TEXT, signer_fingerprint TEXT,
  signature_status TEXT NOT NULL DEFAULT 'unsigned',
  handler_repo_id TEXT,
  status TEXT NOT NULL DEFAULT 'installed',
    -- installed | denied | removed
  provenance_json TEXT NOT NULL DEFAULT '{}',
  installed_at TEXT, updated_at TEXT NOT NULL,
  removed_at TEXT,
  UNIQUE(owner_id, name));
CREATE INDEX IF NOT EXISTS idx_package_installs_owner
  ON package_installs(owner_id, status, updated_at);

-- What an install materialised, so update/remove can find and
-- retire exactly its own rows (templates are archived, prompts
-- and skills deleted, handler entries retained for pinned
-- revisions but the package repo archived).
CREATE TABLE IF NOT EXISTS package_contents (
  id TEXT PRIMARY KEY,
  package_install_id TEXT NOT NULL
    REFERENCES package_installs(id),
  owner_id TEXT NOT NULL,
  kind TEXT NOT NULL,
    -- workflow_template | script_handler | skill | prompt
  content_key TEXT NOT NULL,
  content_hash TEXT NOT NULL,
  target_id TEXT,
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
  UNIQUE(package_install_id, kind, content_key));
CREATE INDEX IF NOT EXISTS idx_package_contents_install
  ON package_contents(package_install_id, kind);

-- Installed skills (no pre-existing skills store; prompts land
-- in saved_prompts, templates in workflow_templates, handlers
-- in handler_entries under the package repo).
CREATE TABLE IF NOT EXISTS package_skills (
  id TEXT PRIMARY KEY, owner_id TEXT NOT NULL,
  package_install_id TEXT NOT NULL
    REFERENCES package_installs(id),
  name TEXT NOT NULL, description TEXT NOT NULL DEFAULT '',
  body TEXT NOT NULL,
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
  UNIQUE(owner_id, package_install_id, name));
CREATE INDEX IF NOT EXISTS idx_package_skills_owner
  ON package_skills(owner_id, name);
