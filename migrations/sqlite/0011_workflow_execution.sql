-- WORKFLOW-ADR Slice 1 (LI reversal of E7, 2026-12-25): executable
-- deterministic workflow templates/runs. Additive; the per-run Petri
-- projection tables (workflows/workflow_revisions) are untouched.
-- workflow_tokens/workflow_events predate execution and are rebuilt to
-- carry executable-run rows (workflow_run_id) alongside projection
-- rows: projection columns become nullable, executable uniqueness is
-- UNIQUE(workflow_run_id, token_key) / UNIQUE(workflow_run_id, sequence).

CREATE TABLE IF NOT EXISTS workflow_templates (
  id TEXT PRIMARY KEY, owner_id TEXT NOT NULL, name TEXT NOT NULL,
  description TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
  archived_at TEXT);
CREATE TABLE IF NOT EXISTS workflow_template_revisions (
  id TEXT PRIMARY KEY,
  workflow_template_id TEXT NOT NULL REFERENCES workflow_templates(id),
  revision INTEGER NOT NULL, schema_version TEXT NOT NULL,
  definition_json TEXT NOT NULL, content_hash TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'draft',
  provenance_json TEXT NOT NULL DEFAULT '{}',
  created_by TEXT, created_at TEXT NOT NULL, published_at TEXT,
  UNIQUE(workflow_template_id, revision));
CREATE TABLE IF NOT EXISTS workflow_runs (
  id TEXT PRIMARY KEY, owner_id TEXT NOT NULL,
  conversation_id TEXT NOT NULL REFERENCES conversations(id),
  workflow_template_id TEXT NOT NULL REFERENCES workflow_templates(id),
  workflow_template_revision_id TEXT NOT NULL
    REFERENCES workflow_template_revisions(id),
  template_revision INTEGER NOT NULL, template_hash TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'queued', params_json TEXT NOT NULL DEFAULT '{}',
  workspace_id TEXT, worktree_id TEXT,
  event_sequence INTEGER NOT NULL DEFAULT 0,
  cancel_requested_at TEXT, failure_json TEXT,
  created_by TEXT, created_at TEXT NOT NULL, started_at TEXT, completed_at TEXT);
CREATE TABLE IF NOT EXISTS transition_executions (
  id TEXT PRIMARY KEY,
  workflow_run_id TEXT NOT NULL REFERENCES workflow_runs(id),
  transition_key TEXT NOT NULL, token_binding_key TEXT NOT NULL,
  attempt INTEGER NOT NULL DEFAULT 1, status TEXT NOT NULL DEFAULT 'claimed',
  handler_key TEXT NOT NULL, handler_schema_version INTEGER NOT NULL DEFAULT 1,
  error_class TEXT, error_json TEXT, output_json TEXT,
  created_at TEXT NOT NULL, started_at TEXT, completed_at TEXT,
  UNIQUE(workflow_run_id, transition_key, token_binding_key, attempt));
CREATE TABLE IF NOT EXISTS tasks (
  id TEXT PRIMARY KEY,
  workflow_run_id TEXT REFERENCES workflow_runs(id),
  transition_execution_id TEXT REFERENCES transition_executions(id),
  parent_task_id TEXT, kind TEXT NOT NULL, status TEXT NOT NULL DEFAULT 'queued',
  executor_key TEXT, input_json TEXT NOT NULL DEFAULT '{}',
  output_json TEXT, error_json TEXT, run_id TEXT,
  created_at TEXT NOT NULL, started_at TEXT, completed_at TEXT);
CREATE TABLE IF NOT EXISTS tool_calls (
  id TEXT PRIMARY KEY, task_id TEXT REFERENCES tasks(id),
  workflow_run_id TEXT REFERENCES workflow_runs(id),
  tool_name TEXT NOT NULL, status TEXT NOT NULL DEFAULT 'queued',
  arguments_json TEXT NOT NULL DEFAULT '{}', result_json TEXT,
  external_call_id TEXT, created_at TEXT NOT NULL, completed_at TEXT);
CREATE TABLE IF NOT EXISTS command_idempotency (
  actor_id TEXT NOT NULL, command_kind TEXT NOT NULL,
  idempotency_key TEXT NOT NULL, request_hash TEXT NOT NULL,
  workflow_run_id TEXT, response_json TEXT, created_at TEXT NOT NULL,
  PRIMARY KEY(actor_id, command_kind, idempotency_key));
CREATE TABLE IF NOT EXISTS workflow_expansion_overlays (
  id TEXT PRIMARY KEY,
  workflow_run_id TEXT NOT NULL REFERENCES workflow_runs(id),
  expansion_id TEXT NOT NULL, parent_transition_execution_id TEXT,
  schema_version TEXT NOT NULL, overlay_json TEXT NOT NULL,
  provenance_json TEXT NOT NULL DEFAULT '{}', event_sequence INTEGER,
  created_at TEXT NOT NULL, UNIQUE(workflow_run_id, expansion_id));

-- Provider runs link back to their workflow task/run (Pilot); never
-- overload parent_run_id with a task id (WORKFLOW-ADR §5.1).
ALTER TABLE runs ADD COLUMN task_id TEXT;
ALTER TABLE runs ADD COLUMN workflow_run_id TEXT;

-- Rebuild workflow_tokens: executable rows key off workflow_run_id +
-- place_key + payload_json; projection rows keep their columns.
CREATE TABLE workflow_tokens_new (
  id TEXT PRIMARY KEY, workflow_revision_id TEXT, run_id TEXT,
  workflow_run_id TEXT REFERENCES workflow_runs(id),
  token_key TEXT NOT NULL, parent_token_id TEXT, parent_token_key TEXT,
  place_id TEXT, place_key TEXT, state TEXT NOT NULL,
  branch_key TEXT, payload_ref TEXT, payload_json TEXT,
  provenance_json TEXT NOT NULL DEFAULT '{}',
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
  UNIQUE(workflow_run_id, token_key));
INSERT INTO workflow_tokens_new
  (id, workflow_revision_id, run_id, token_key, parent_token_id, place_id,
   state, branch_key, payload_ref, provenance_json, created_at, updated_at)
  SELECT id, workflow_revision_id, run_id, token_key, parent_token_id,
   place_id, state, branch_key, payload_ref, provenance_json,
   created_at, updated_at FROM workflow_tokens;
DROP TABLE workflow_tokens;
ALTER TABLE workflow_tokens_new RENAME TO workflow_tokens;
CREATE INDEX IF NOT EXISTS idx_tokens_run ON workflow_tokens(run_id);
CREATE INDEX IF NOT EXISTS idx_tokens_workflow_run
  ON workflow_tokens(workflow_run_id, place_key, state);

-- Rebuild workflow_events: executable rows key off workflow_run_id
-- with the §8.2 envelope columns; ACP projection rows keep run_id.
CREATE TABLE workflow_events_new (
  event_id TEXT PRIMARY KEY, run_id TEXT, workflow_id TEXT,
  workflow_run_id TEXT REFERENCES workflow_runs(id),
  sequence INTEGER NOT NULL, previous_revision INTEGER, revision INTEGER,
  kind TEXT NOT NULL, schema_version TEXT, payload_json TEXT NOT NULL,
  source TEXT NOT NULL, actor_id TEXT, correlation_id TEXT,
  causation_id TEXT, conversation_id TEXT, transition_execution_id TEXT,
  task_id TEXT, process_epoch TEXT, monotonic_nanos TEXT,
  created_at TEXT NOT NULL,
  UNIQUE(run_id, sequence), UNIQUE(workflow_run_id, sequence));
INSERT INTO workflow_events_new
  (event_id, run_id, workflow_id, sequence, previous_revision, revision,
   kind, payload_json, source, created_at)
  SELECT event_id, run_id, workflow_id, sequence, previous_revision,
   revision, kind, payload_json, source, created_at FROM workflow_events;
DROP TABLE workflow_events;
ALTER TABLE workflow_events_new RENAME TO workflow_events;
CREATE INDEX IF NOT EXISTS idx_events_run ON workflow_events(run_id, sequence);
CREATE INDEX IF NOT EXISTS idx_events_workflow_run
  ON workflow_events(workflow_run_id, sequence);
CREATE INDEX IF NOT EXISTS idx_workflow_runs_owner
  ON workflow_runs(owner_id, status, created_at);
CREATE INDEX IF NOT EXISTS idx_workflow_runs_conversation
  ON workflow_runs(conversation_id, created_at);
CREATE INDEX IF NOT EXISTS idx_transition_executions_run
  ON transition_executions(workflow_run_id, transition_key, status);
CREATE INDEX IF NOT EXISTS idx_tasks_workflow_run ON tasks(workflow_run_id);
CREATE INDEX IF NOT EXISTS idx_tool_calls_task ON tool_calls(task_id);
