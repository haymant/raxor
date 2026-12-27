-- RSI Wave 4 (RSI-PLAN §5 token lake + §9 Wave 4 sub-workflow).
-- Canonical typed token storage: append-only tokens (correction =
-- new token + supersedes link; UPDATE/DELETE blocked by trigger),
-- color schemas versioned in-table, provenance/lineage links,
-- point-in-time known_at/as_of columns. Owner-scoped like
-- templates. reconstructed is 0/1 INTEGER in both dialects.
CREATE TABLE IF NOT EXISTS lake_color_schemas (
  color TEXT NOT NULL, version INTEGER NOT NULL,
  schema_json TEXT NOT NULL, created_at TEXT NOT NULL,
  PRIMARY KEY(color, version));
CREATE TABLE IF NOT EXISTS lake_tokens (
  id TEXT PRIMARY KEY, owner_id TEXT NOT NULL,
  color TEXT NOT NULL, schema_version INTEGER NOT NULL,
  payload_json TEXT NOT NULL, content_hash TEXT NOT NULL,
  known_at TEXT NOT NULL, as_of TEXT, tier TEXT, entity_id TEXT,
  producer_kind TEXT NOT NULL DEFAULT 'api',
  producer_run TEXT, producer_transition TEXT, tier_raise_by TEXT,
  reconstructed INTEGER NOT NULL DEFAULT 0,
  created_at TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS idx_lake_tokens_owner_color
  ON lake_tokens(owner_id, color, known_at);
CREATE INDEX IF NOT EXISTS idx_lake_tokens_entity
  ON lake_tokens(owner_id, entity_id, known_at);
CREATE TABLE IF NOT EXISTS lake_token_links (
  id TEXT PRIMARY KEY, owner_id TEXT NOT NULL,
  from_id TEXT NOT NULL REFERENCES lake_tokens(id),
  to_id TEXT NOT NULL REFERENCES lake_tokens(id),
  rel TEXT NOT NULL, created_at TEXT NOT NULL,
  UNIQUE(from_id, to_id, rel));
CREATE INDEX IF NOT EXISTS idx_lake_links_from ON lake_token_links(from_id);
CREATE INDEX IF NOT EXISTS idx_lake_links_to ON lake_token_links(to_id);
CREATE TABLE IF NOT EXISTS lake_exports (
  id TEXT PRIMARY KEY, owner_id TEXT NOT NULL, format TEXT NOT NULL,
  manifest_json TEXT NOT NULL, content_hash TEXT NOT NULL,
  created_at TEXT NOT NULL);
CREATE TRIGGER IF NOT EXISTS lake_tokens_no_update
  BEFORE UPDATE ON lake_tokens
  BEGIN SELECT RAISE(ABORT, 'lake tokens are append-only'); END;
CREATE TRIGGER IF NOT EXISTS lake_tokens_no_delete
  BEFORE DELETE ON lake_tokens
  BEGIN SELECT RAISE(ABORT, 'lake tokens are append-only'); END;
-- Sub-workflow dispatch: child runs link to their parent run +
-- claiming transition execution, with nesting depth for bounds.
ALTER TABLE workflow_runs ADD COLUMN parent_run_id TEXT;
ALTER TABLE workflow_runs ADD COLUMN parent_transition_execution_id TEXT;
ALTER TABLE workflow_runs ADD COLUMN subworkflow_depth INTEGER NOT NULL DEFAULT 0;
