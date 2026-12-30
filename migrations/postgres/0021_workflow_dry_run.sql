-- Wave B: dry-run sandbox for conversion proposals / template
-- revisions (docs/WORKFLOW-DRY-RUN.md). A dry run is a normal
-- workflow_runs row with mode='dry_run' (tokens, executions, events
-- and the chat projection are reused), plus one workflow_dry_runs
-- record carrying the pinned input capture, the sandbox snapshot
-- description, the baseline manifest the post-run diff is computed
-- against, and the assembled result. Live runs keep mode='live'.
ALTER TABLE workflow_runs ADD COLUMN IF NOT EXISTS IF NOT EXISTS mode TEXT NOT NULL DEFAULT 'live';
ALTER TABLE workflow_runs ADD COLUMN IF NOT EXISTS IF NOT EXISTS proposal_id TEXT;

CREATE TABLE IF NOT EXISTS workflow_dry_runs (
  id TEXT PRIMARY KEY, owner_id TEXT NOT NULL,
  workflow_run_id TEXT NOT NULL UNIQUE REFERENCES workflow_runs(id),
  conversation_id TEXT NOT NULL REFERENCES conversations(id),
  proposal_id TEXT REFERENCES workflow_proposals(id),
  workflow_template_id TEXT, workflow_template_revision_id TEXT,
  definition_hash TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'running',
    -- running | completed | failed | cancelled
  agent_task_policy TEXT NOT NULL DEFAULT 'mock', -- mock | readonly
  pinned_input_json TEXT NOT NULL, pinned_input_hash TEXT NOT NULL,
  sandbox_json TEXT NOT NULL DEFAULT '{}',
  baseline_manifest_json TEXT NOT NULL DEFAULT '{}',
  diff_json TEXT, result_json TEXT, failure_json TEXT,
  retain_sandbox INTEGER NOT NULL DEFAULT 0,
  sandbox_cleaned_at TEXT,
  created_at TEXT NOT NULL, started_at TEXT, completed_at TEXT);
CREATE INDEX IF NOT EXISTS idx_dry_runs_owner
  ON workflow_dry_runs(owner_id, status, created_at);
CREATE INDEX IF NOT EXISTS idx_dry_runs_conversation
  ON workflow_dry_runs(conversation_id, created_at);
CREATE INDEX IF NOT EXISTS idx_dry_runs_proposal
  ON workflow_dry_runs(proposal_id, created_at);
CREATE INDEX IF NOT EXISTS idx_workflow_runs_mode
  ON workflow_runs(owner_id, mode, created_at);
