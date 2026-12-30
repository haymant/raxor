-- WORKFLOW-ADR Wave R4: honest timing + resource telemetry.
-- Durations are monotonic measurements guarded by process_epoch;
-- cross-epoch values are never subtracted (elapsed stays NULL,
-- timing_quality says why). NULL = not measured, never zero.
-- Resource samples are telemetry, not workflow events: raw rows
-- capped at 300 per task, then one-minute rollup buckets
-- (resource_rollups), compacted hourly/final per §11.2.
ALTER TABLE transition_executions ADD COLUMN IF NOT EXISTS queued_at TEXT;
ALTER TABLE transition_executions ADD COLUMN IF NOT EXISTS queue_wait_ms INTEGER;
ALTER TABLE transition_executions ADD COLUMN IF NOT EXISTS execution_elapsed_ms INTEGER;
ALTER TABLE transition_executions ADD COLUMN IF NOT EXISTS active_execution_ms INTEGER;
ALTER TABLE transition_executions ADD COLUMN IF NOT EXISTS approval_wait_ms INTEGER;
ALTER TABLE transition_executions ADD COLUMN IF NOT EXISTS retry_delay_ms INTEGER;
ALTER TABLE transition_executions ADD COLUMN IF NOT EXISTS total_elapsed_ms INTEGER;
ALTER TABLE transition_executions ADD COLUMN IF NOT EXISTS process_epoch TEXT;
ALTER TABLE transition_executions ADD COLUMN IF NOT EXISTS monotonic_start_nanos TEXT;
ALTER TABLE transition_executions ADD COLUMN IF NOT EXISTS monotonic_end_nanos TEXT;
ALTER TABLE transition_executions ADD COLUMN IF NOT EXISTS timing_provenance TEXT;
ALTER TABLE transition_executions ADD COLUMN IF NOT EXISTS timing_quality TEXT;

ALTER TABLE tasks ADD COLUMN IF NOT EXISTS queued_at TEXT;
ALTER TABLE tasks ADD COLUMN IF NOT EXISTS queue_wait_ms INTEGER;
ALTER TABLE tasks ADD COLUMN IF NOT EXISTS execution_elapsed_ms INTEGER;
ALTER TABLE tasks ADD COLUMN IF NOT EXISTS active_execution_ms INTEGER;
ALTER TABLE tasks ADD COLUMN IF NOT EXISTS approval_wait_ms INTEGER;
ALTER TABLE tasks ADD COLUMN IF NOT EXISTS retry_delay_ms INTEGER;
ALTER TABLE tasks ADD COLUMN IF NOT EXISTS total_elapsed_ms INTEGER;
ALTER TABLE tasks ADD COLUMN IF NOT EXISTS process_epoch TEXT;
ALTER TABLE tasks ADD COLUMN IF NOT EXISTS monotonic_start_nanos TEXT;
ALTER TABLE tasks ADD COLUMN IF NOT EXISTS monotonic_end_nanos TEXT;
ALTER TABLE tasks ADD COLUMN IF NOT EXISTS timing_provenance TEXT;
ALTER TABLE tasks ADD COLUMN IF NOT EXISTS timing_quality TEXT;

ALTER TABLE workflow_runs ADD COLUMN IF NOT EXISTS queue_wait_ms INTEGER;
ALTER TABLE workflow_runs ADD COLUMN IF NOT EXISTS execution_elapsed_ms INTEGER;
ALTER TABLE workflow_runs ADD COLUMN IF NOT EXISTS approval_wait_ms INTEGER;
ALTER TABLE workflow_runs ADD COLUMN IF NOT EXISTS retry_delay_ms INTEGER;
ALTER TABLE workflow_runs ADD COLUMN IF NOT EXISTS total_elapsed_ms INTEGER;
ALTER TABLE workflow_runs ADD COLUMN IF NOT EXISTS process_epoch TEXT;
ALTER TABLE workflow_runs ADD COLUMN IF NOT EXISTS monotonic_start_nanos TEXT;
ALTER TABLE workflow_runs ADD COLUMN IF NOT EXISTS monotonic_started_nanos TEXT;
ALTER TABLE workflow_runs ADD COLUMN IF NOT EXISTS monotonic_end_nanos TEXT;
ALTER TABLE workflow_runs ADD COLUMN IF NOT EXISTS timing_provenance TEXT;
ALTER TABLE workflow_runs ADD COLUMN IF NOT EXISTS timing_quality TEXT;

CREATE TABLE IF NOT EXISTS resource_samples (
  id TEXT PRIMARY KEY,
  task_id TEXT, workflow_run_id TEXT, transition_execution_id TEXT,
  process_scope TEXT NOT NULL, root_pid INTEGER,
  sampled_at TEXT NOT NULL, sampled_at_ms INTEGER NOT NULL,
  source TEXT NOT NULL, validity TEXT NOT NULL,
  partial_coverage INTEGER NOT NULL DEFAULT 0,
  cpu_time_ms INTEGER, cpu_percent REAL,
  rss_bytes INTEGER, peak_rss_bytes INTEGER,
  system_available_memory_bytes INTEGER,
  gpu_util_percent REAL, vram_used_bytes INTEGER,
  vram_available_bytes INTEGER, model_load_state TEXT,
  created_at TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS idx_resource_samples_task
  ON resource_samples(task_id, sampled_at_ms);
CREATE INDEX IF NOT EXISTS idx_resource_samples_workflow_run
  ON resource_samples(workflow_run_id, sampled_at_ms);

CREATE TABLE IF NOT EXISTS resource_rollups (
  id TEXT PRIMARY KEY,
  bucket_kind TEXT NOT NULL, bucket_start_ms INTEGER NOT NULL,
  task_id TEXT, workflow_run_id TEXT,
  process_scope TEXT NOT NULL, metric TEXT NOT NULL, unit TEXT NOT NULL,
  sample_count INTEGER NOT NULL, first_at_ms INTEGER NOT NULL,
  last_at_ms INTEGER NOT NULL, min_value REAL NOT NULL,
  max_value REAL NOT NULL, sum_value REAL NOT NULL,
  partial_coverage INTEGER NOT NULL DEFAULT 0,
  stale_count INTEGER NOT NULL DEFAULT 0,
  unknown_count INTEGER NOT NULL DEFAULT 0,
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
  UNIQUE(bucket_kind, bucket_start_ms, task_id, process_scope, metric));
CREATE INDEX IF NOT EXISTS idx_resource_rollups_task
  ON resource_rollups(task_id, bucket_kind, bucket_start_ms);
