-- WORKFLOW-ADR Wave R3: request-level usage accounting.
-- usage_events (0008) stays the raw ACP snapshot ledger; this table
-- is the normalized per-request record keyed to task / provider run /
-- workflow run / workflow template / conversation. semantics='delta'
-- rows are one provider/model request and may be summed;
-- semantics='snapshot' rows (ACP usage_update: context used/size +
-- cumulative cost) must never be summed as deltas. Missing counts
-- stay NULL; completeness records partial/unknown honestly.
-- usage_id is the idempotency key (PK + ON CONFLICT DO NOTHING).
CREATE TABLE IF NOT EXISTS usage_records (
  id TEXT PRIMARY KEY, owner_id TEXT,
  task_id TEXT, run_id TEXT, workflow_run_id TEXT,
  workflow_template_id TEXT, conversation_id TEXT,
  request_order INTEGER NOT NULL DEFAULT 0,
  timestamp_ms INTEGER NOT NULL DEFAULT 0,
  provider_id TEXT, model TEXT, api TEXT,
  input_tokens INTEGER, output_tokens INTEGER, cached_tokens INTEGER,
  context_used_tokens INTEGER, context_size_tokens INTEGER,
  cost_amount REAL, cost_currency TEXT,
  input_budget INTEGER, output_budget INTEGER,
  semantics TEXT NOT NULL DEFAULT 'delta',
  accounting_source TEXT NOT NULL,
  completeness TEXT NOT NULL,
  created_at TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS idx_usage_records_task ON usage_records(task_id);
CREATE INDEX IF NOT EXISTS idx_usage_records_run ON usage_records(run_id);
CREATE INDEX IF NOT EXISTS idx_usage_records_workflow_run
  ON usage_records(workflow_run_id);
CREATE INDEX IF NOT EXISTS idx_usage_records_workflow_template
  ON usage_records(workflow_template_id);
CREATE INDEX IF NOT EXISTS idx_usage_records_conversation
  ON usage_records(conversation_id, timestamp_ms);
CREATE INDEX IF NOT EXISTS idx_usage_records_owner
  ON usage_records(owner_id, timestamp_ms);

-- Backfill historical ACP snapshots as snapshot records (never
-- deltas), linked through the provider run to its task / workflow
-- run / template where those links exist.
INSERT INTO usage_records (id, owner_id, task_id, run_id,
  workflow_run_id, workflow_template_id, conversation_id,
  request_order, timestamp_ms, provider_id, model, api,
  context_used_tokens, context_size_tokens, cost_amount,
  cost_currency, semantics, accounting_source, completeness,
  created_at)
SELECT 'acp-snapshot:' || ue.id,
  COALESCE(c.created_by_key_id, c.owner_id),
  r.task_id, ue.run_id, r.workflow_run_id, wr.workflow_template_id,
  ue.conversation_id, ue.seq, 0, p.agent_id, p.model_id, 'acp',
  ue.used, ue.size, ue.cost_amount, ue.cost_currency,
  'snapshot', 'provider_reported',
  CASE WHEN ue.used IS NULL AND ue.size IS NULL
        AND ue.cost_amount IS NULL THEN 'unknown' ELSE 'partial' END,
  ue.created_at
FROM usage_events ue
LEFT JOIN runs r ON r.id = ue.run_id
LEFT JOIN workflow_runs wr ON wr.id = r.workflow_run_id
LEFT JOIN conversations c ON c.id = ue.conversation_id
LEFT JOIN profiles p ON p.id = r.profile_id
  AND p.revision = r.profile_revision
ON CONFLICT(id) DO NOTHING;
