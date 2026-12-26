-- RSI R6: Postgres parity with the SQLite migration; not
-- live-tested against a Postgres server (same caveat as
-- earlier waves).
-- RSI R6 (docs/SERVICE-WORKFLOWS.md): long-running service
-- instances from a workflow template's script transition or a
-- pinned script handler. Lifecycle is durable: status/health/
-- port/pid/restart counters live here, every transition appends
-- a service_events row, and captured stdout/stderr is bounded
-- (service_logs pruned to the newest lines per instance).
-- The handler source snapshot (spec_json + source_text) is
-- pinned at create time so a registry sync cannot silently
-- change what a restart runs. Port allocation is unique among
-- non-deleted instances (partial index; SQLite + Postgres).
CREATE TABLE IF NOT EXISTS service_instances (
  id TEXT PRIMARY KEY, owner_id TEXT NOT NULL,
  name TEXT NOT NULL,
  source_kind TEXT NOT NULL, -- handler | template
  source_json TEXT NOT NULL DEFAULT '{}',
  spec_json TEXT NOT NULL DEFAULT '{}',
  source_text TEXT NOT NULL DEFAULT '',
  params_json TEXT NOT NULL DEFAULT '{}',
  config_json TEXT NOT NULL DEFAULT '{}',
  status TEXT NOT NULL DEFAULT 'created',
    -- created|starting|running|stopping|stopped|failed|removed
  health_status TEXT NOT NULL DEFAULT 'unknown',
    -- unknown|healthy|unhealthy
  health_json TEXT NOT NULL DEFAULT '{}',
  health_detail_json TEXT NOT NULL DEFAULT '{}',
  port INTEGER, pid INTEGER,
  restart_policy TEXT NOT NULL DEFAULT 'never',
    -- never|on_failure|always
  max_restarts INTEGER NOT NULL DEFAULT 0,
  restart_count INTEGER NOT NULL DEFAULT 0,
  generation INTEGER NOT NULL DEFAULT 0,
  workspace_id TEXT,
  artifact_dir TEXT NOT NULL DEFAULT '',
  sandbox_json TEXT NOT NULL DEFAULT '{}',
  last_error TEXT, exit_code INTEGER,
  started_at TEXT, stopped_at TEXT, last_health_at TEXT,
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
  deleted_at TEXT);
CREATE INDEX IF NOT EXISTS idx_service_instances_owner
  ON service_instances(owner_id, status, updated_at);
CREATE UNIQUE INDEX IF NOT EXISTS idx_service_instances_port
  ON service_instances(port)
  WHERE port IS NOT NULL AND deleted_at IS NULL;

CREATE TABLE IF NOT EXISTS service_events (
  id TEXT PRIMARY KEY,
  service_instance_id TEXT NOT NULL
    REFERENCES service_instances(id),
  owner_id TEXT NOT NULL,
  kind TEXT NOT NULL,
  detail_json TEXT NOT NULL DEFAULT '{}',
  created_at TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS idx_service_events_instance
  ON service_events(service_instance_id, created_at);

CREATE TABLE IF NOT EXISTS service_logs (
  id TEXT PRIMARY KEY,
  service_instance_id TEXT NOT NULL
    REFERENCES service_instances(id),
  seq INTEGER NOT NULL,
  stream TEXT NOT NULL, -- stdout|stderr|system
  line TEXT NOT NULL,
  created_at TEXT NOT NULL,
  UNIQUE(service_instance_id, seq));
CREATE INDEX IF NOT EXISTS idx_service_logs_instance_seq
  ON service_logs(service_instance_id, seq);
