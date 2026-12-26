-- RSI R7: Postgres parity with the SQLite migration; not
-- live-tested against a Postgres server (same caveat as
-- earlier waves).
-- RSI R7 (docs/MARKETPLACE.md): federated marketplace discovery.
-- Sources are owner-configured index locations (git repo, local
-- index file, or http(s) index URL) — there is no central
-- hosting. Refresh fetches the index + every referenced R5
-- bundle, cross-checks index claims against the bundle, and
-- caches the verified provenance (signer, digest, declared
-- capabilities, trust label) in marketplace_entries. Discovery
-- reads the cache; a failed refresh keeps the previous cache and
-- records last_error (stale, never silently empty). Nothing here
-- installs: install stays the R5 grant review over the cached
-- bundle_json.
CREATE TABLE IF NOT EXISTS marketplace_sources (
  id TEXT PRIMARY KEY, owner_id TEXT NOT NULL,
  name TEXT NOT NULL,
  kind TEXT NOT NULL, -- git | file | http
  location TEXT NOT NULL,
  ref_name TEXT, -- git branch/tag/commit; NULL = HEAD
  index_path TEXT NOT NULL DEFAULT 'raxor-index.json',
  enabled INTEGER NOT NULL DEFAULT 1,
  status TEXT NOT NULL DEFAULT 'never_refreshed',
    -- never_refreshed | ok | error
  index_name TEXT, index_digest TEXT, commit_sha TEXT,
  entry_count INTEGER NOT NULL DEFAULT 0,
  last_fetched_at TEXT, last_error TEXT,
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
  UNIQUE(owner_id, kind, location, index_path));
CREATE INDEX IF NOT EXISTS idx_marketplace_sources_owner
  ON marketplace_sources(owner_id, enabled, updated_at);

CREATE TABLE IF NOT EXISTS marketplace_entries (
  id TEXT PRIMARY KEY,
  source_id TEXT NOT NULL REFERENCES marketplace_sources(id),
  owner_id TEXT NOT NULL,
  name TEXT NOT NULL, version TEXT NOT NULL,
  description TEXT NOT NULL DEFAULT '',
  author TEXT, tags_json TEXT NOT NULL DEFAULT '[]',
  homepage TEXT, license TEXT,
  bundle_ref_json TEXT NOT NULL DEFAULT '{}',
  bundle_json TEXT, -- cached R5 bundle; NULL when unfetchable
  digest TEXT, signer TEXT, signer_public_key TEXT,
  signer_fingerprint TEXT,
  signature_status TEXT NOT NULL DEFAULT 'unknown',
    -- valid | unsigned | invalid | unknown (unfetched)
  trust_label TEXT NOT NULL DEFAULT 'unknown',
    -- signed_local_key | signed_unknown_signer | unsigned |
    -- invalid_signature | unknown
  declared_json TEXT NOT NULL DEFAULT '{}',
  requested_grants_json TEXT NOT NULL DEFAULT '[]',
  contents_json TEXT NOT NULL DEFAULT '[]',
  errors_json TEXT NOT NULL DEFAULT '[]',
  installable INTEGER NOT NULL DEFAULT 0,
  fetched_at TEXT NOT NULL,
  UNIQUE(source_id, name, version));
CREATE INDEX IF NOT EXISTS idx_marketplace_entries_owner
  ON marketplace_entries(owner_id, name, version);
CREATE INDEX IF NOT EXISTS idx_marketplace_entries_source
  ON marketplace_entries(source_id, installable);
