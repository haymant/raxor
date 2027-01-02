-- Task metrics (docs/RSI-COORDINATOR.md): one leaf row per
-- handler transition / agent task / delegate, rolled up
-- leaf -> workflow -> conversation -> goal. Unknown stays
-- NULL, never zero. id is the idempotency key (transition
-- execution id for workflow leaves).
CREATE TABLE IF NOT EXISTS task_metrics (
  id TEXT PRIMARY KEY, owner_id TEXT,
  parent_task_id TEXT, task_id TEXT,
  workflow_run_id TEXT, conversation_id TEXT, goal_id TEXT,
  handler_key TEXT, contract_hash TEXT,
  task_kind TEXT NOT NULL, provider_kind TEXT NOT NULL,
  provider_id TEXT, profile_id TEXT, model TEXT,
  status TEXT NOT NULL,
  duration_ms INTEGER, queue_wait_ms INTEGER,
  approval_wait_ms INTEGER,
  input_tokens INTEGER, output_tokens INTEGER,
  cached_tokens INTEGER,
  cost_amount REAL, cost_currency TEXT,
  quota_used REAL, quota_remaining REAL, quota_limit REAL,
  quota_unit TEXT,
  quality_score REAL, qa_passed INTEGER,
  retries INTEGER NOT NULL DEFAULT 0,
  errors INTEGER NOT NULL DEFAULT 0, error_class TEXT,
  cpu_ms INTEGER, peak_rss_bytes INTEGER,
  gpu_ms INTEGER, vram_peak_bytes INTEGER,
  started_at TEXT, completed_at TEXT,
  created_at TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS idx_task_metrics_workflow
  ON task_metrics(workflow_run_id);
CREATE INDEX IF NOT EXISTS idx_task_metrics_conversation
  ON task_metrics(conversation_id, created_at);
CREATE INDEX IF NOT EXISTS idx_task_metrics_goal
  ON task_metrics(goal_id);
CREATE INDEX IF NOT EXISTS idx_task_metrics_kind_provider
  ON task_metrics(task_kind, provider_id);
CREATE INDEX IF NOT EXISTS idx_task_metrics_owner
  ON task_metrics(owner_id, created_at);
