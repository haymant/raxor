-- WORKFLOW-ADR Pilot (§15.8-12): raxor.agent_task execution.
-- Additive cross-links only: child tasks pin profile revision +
-- session record + bounded context package; provider runs already
-- link task_id/workflow_run_id (0011); approvals/elicitations/
-- artifacts/tool_calls gain workflow anchors; transition executions
-- gain claim epoch + effect/reconciliation state so a restart can
-- classify stale claims (§12) instead of blindly replaying them.

ALTER TABLE tasks ADD COLUMN profile_id TEXT;
ALTER TABLE tasks ADD COLUMN profile_revision INTEGER;
ALTER TABLE tasks ADD COLUMN agent_id TEXT;
ALTER TABLE tasks ADD COLUMN session_record_id TEXT;
ALTER TABLE tasks ADD COLUMN context_policy_json TEXT;
ALTER TABLE tasks ADD COLUMN context_package_json TEXT;
ALTER TABLE tasks ADD COLUMN context_package_hash TEXT;

ALTER TABLE transition_executions ADD COLUMN claim_epoch TEXT;
ALTER TABLE transition_executions ADD COLUMN effect_status TEXT;
ALTER TABLE transition_executions ADD COLUMN prompt_dispatched_at TEXT;
ALTER TABLE transition_executions ADD COLUMN reconciliation_json TEXT;
ALTER TABLE transition_executions ADD COLUMN depth INTEGER NOT NULL DEFAULT 0;

ALTER TABLE workflow_runs ADD COLUMN cancel_confirmed_at TEXT;

ALTER TABLE approvals ADD COLUMN workflow_run_id TEXT;
ALTER TABLE approvals ADD COLUMN task_id TEXT;
ALTER TABLE approvals ADD COLUMN transition_execution_id TEXT;

ALTER TABLE elicitations ADD COLUMN workflow_run_id TEXT;
ALTER TABLE elicitations ADD COLUMN task_id TEXT;
ALTER TABLE elicitations ADD COLUMN transition_execution_id TEXT;

ALTER TABLE artifacts ADD COLUMN workflow_run_id TEXT;
ALTER TABLE artifacts ADD COLUMN task_id TEXT;
ALTER TABLE artifacts ADD COLUMN transition_execution_id TEXT;

ALTER TABLE tool_calls ADD COLUMN transition_execution_id TEXT;
ALTER TABLE tool_calls ADD COLUMN provider_run_id TEXT;
ALTER TABLE tool_calls ADD COLUMN approval_id TEXT;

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
