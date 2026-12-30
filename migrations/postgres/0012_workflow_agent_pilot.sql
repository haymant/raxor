-- WORKFLOW-ADR Pilot (§15.8-12): raxor.agent_task execution.
-- Logical parity with sqlite 0012 (see that file for rationale).

ALTER TABLE tasks ADD COLUMN IF NOT EXISTS profile_id TEXT;
ALTER TABLE tasks ADD COLUMN IF NOT EXISTS profile_revision INTEGER;
ALTER TABLE tasks ADD COLUMN IF NOT EXISTS agent_id TEXT;
ALTER TABLE tasks ADD COLUMN IF NOT EXISTS session_record_id TEXT;
ALTER TABLE tasks ADD COLUMN IF NOT EXISTS context_policy_json TEXT;
ALTER TABLE tasks ADD COLUMN IF NOT EXISTS context_package_json TEXT;
ALTER TABLE tasks ADD COLUMN IF NOT EXISTS context_package_hash TEXT;

ALTER TABLE transition_executions ADD COLUMN IF NOT EXISTS claim_epoch TEXT;
ALTER TABLE transition_executions ADD COLUMN IF NOT EXISTS effect_status TEXT;
ALTER TABLE transition_executions ADD COLUMN IF NOT EXISTS prompt_dispatched_at TEXT;
ALTER TABLE transition_executions ADD COLUMN IF NOT EXISTS reconciliation_json TEXT;
ALTER TABLE transition_executions ADD COLUMN IF NOT EXISTS depth INTEGER NOT NULL DEFAULT 0;

ALTER TABLE workflow_runs ADD COLUMN IF NOT EXISTS cancel_confirmed_at TEXT;

ALTER TABLE approvals ADD COLUMN IF NOT EXISTS workflow_run_id TEXT;
ALTER TABLE approvals ADD COLUMN IF NOT EXISTS task_id TEXT;
ALTER TABLE approvals ADD COLUMN IF NOT EXISTS transition_execution_id TEXT;

ALTER TABLE elicitations ADD COLUMN IF NOT EXISTS workflow_run_id TEXT;
ALTER TABLE elicitations ADD COLUMN IF NOT EXISTS task_id TEXT;
ALTER TABLE elicitations ADD COLUMN IF NOT EXISTS transition_execution_id TEXT;

ALTER TABLE artifacts ADD COLUMN IF NOT EXISTS workflow_run_id TEXT;
ALTER TABLE artifacts ADD COLUMN IF NOT EXISTS task_id TEXT;
ALTER TABLE artifacts ADD COLUMN IF NOT EXISTS transition_execution_id TEXT;

ALTER TABLE tool_calls ADD COLUMN IF NOT EXISTS transition_execution_id TEXT;
ALTER TABLE tool_calls ADD COLUMN IF NOT EXISTS provider_run_id TEXT;
ALTER TABLE tool_calls ADD COLUMN IF NOT EXISTS approval_id TEXT;

CREATE INDEX IF NOT EXISTS idx_approvals_workflow_run
  ON approvals(workflow_run_id, status);
CREATE INDEX IF NOT EXISTS idx_elicitations_workflow_run
  ON elicitations(workflow_run_id, status);
CREATE INDEX IF NOT EXISTS idx_artifacts_workflow_run
  ON artifacts(workflow_run_id);
CREATE INDEX IF NOT EXISTS idx_tool_calls_workflow_run
  ON tool_calls(workflow_run_id);
CREATE INDEX IF NOT EXISTS idx_runs_workflow_run
  ON runs(workflow_run_id);
CREATE INDEX IF NOT EXISTS idx_executions_claim
  ON transition_executions(status, claim_epoch);
