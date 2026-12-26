-- Wave C: autonomous conversion (docs/WORKFLOW-AUTONOMOUS.md).
-- One record per autonomous convert -> dry-run -> compare ->
-- repair -> publish attempt against a conversion proposal. The
-- loop is bounded, every iteration (dry-run id, pinned-input hash,
-- equivalence report, repair diff/rationale) is recorded durably,
-- and publishing happens only on an equivalence pass; the evidence
-- is copied into the published revision provenance.
CREATE TABLE IF NOT EXISTS workflow_autonomous_conversions (
  id TEXT PRIMARY KEY, owner_id TEXT NOT NULL,
  proposal_id TEXT NOT NULL REFERENCES workflow_proposals(id),
  conversation_id TEXT NOT NULL REFERENCES conversations(id),
  status TEXT NOT NULL DEFAULT 'running',
    -- running | published | failed | inconclusive
  config_json TEXT NOT NULL DEFAULT '{}',
  expected_json TEXT,
  iterations_json TEXT NOT NULL DEFAULT '[]',
  steps_json TEXT NOT NULL DEFAULT '[]',
  evidence_json TEXT,
  result_json TEXT,
  failure_json TEXT,
  workflow_template_id TEXT, workflow_template_revision_id TEXT,
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
  completed_at TEXT);
CREATE INDEX IF NOT EXISTS idx_autonomous_owner
  ON workflow_autonomous_conversions(owner_id, status, created_at);
CREATE INDEX IF NOT EXISTS idx_autonomous_proposal
  ON workflow_autonomous_conversions(proposal_id, created_at);
CREATE INDEX IF NOT EXISTS idx_autonomous_conversation
  ON workflow_autonomous_conversions(conversation_id, created_at);
