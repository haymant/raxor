-- WORKFLOW-ADR Wave R5: resource-aware admission decisions.
-- Every decision persists its full inputs (request, policy,
-- capacity, estimator version/sample count/confidence) so it is
-- explainable and replay-deterministic (§15.19). Manual overrides
-- are audited on the decision row; hard-limit rejections are
-- never overridable.
CREATE TABLE IF NOT EXISTS admission_decisions (
  id TEXT PRIMARY KEY, owner_id TEXT,
  workflow_run_id TEXT, workflow_template_id TEXT,
  transition_key TEXT, transition_execution_id TEXT, task_id TEXT,
  attempt INTEGER,
  outcome TEXT NOT NULL,
  reasons_json TEXT NOT NULL DEFAULT '[]',
  decision_json TEXT NOT NULL,
  estimator_version TEXT, estimator_sample_count INTEGER,
  estimator_confidence REAL,
  overridable INTEGER NOT NULL DEFAULT 0,
  override_by TEXT, override_at TEXT, override_reason TEXT,
  created_at TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS idx_admission_workflow_run
  ON admission_decisions(workflow_run_id, created_at);
CREATE INDEX IF NOT EXISTS idx_admission_execution
  ON admission_decisions(transition_execution_id, created_at);
CREATE INDEX IF NOT EXISTS idx_admission_owner
  ON admission_decisions(owner_id, created_at);
