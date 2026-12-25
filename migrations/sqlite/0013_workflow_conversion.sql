-- WORKFLOW-ADR §6.2/§8.1/§15.13: conversation conversion proposals.
-- A proposal is a reviewed draft, never executable: publication
-- creates an immutable workflow_template_revisions row (0011) and
-- only that revision can be run. Source scope is persisted as ids
-- + content hash (no second copy of conversation content).
-- Definition lifecycle events (Proposed/Validated/Rejected/
-- Published/Revised) are append-only, sequenced per proposal.

CREATE TABLE IF NOT EXISTS workflow_proposals (
  id TEXT PRIMARY KEY, owner_id TEXT NOT NULL,
  conversation_id TEXT NOT NULL REFERENCES conversations(id),
  branch_id TEXT, name TEXT NOT NULL,
  source_kind TEXT NOT NULL, -- deterministic | llm_draft
  scope_kind TEXT NOT NULL,  -- prompt_unit | branch | selected
  source_scope_json TEXT NOT NULL, source_hash TEXT NOT NULL,
  definition_json TEXT, definition_hash TEXT,
  classifications_json TEXT NOT NULL DEFAULT '[]',
  executors_json TEXT NOT NULL DEFAULT '[]',
  permissions_json TEXT NOT NULL DEFAULT '[]',
  warnings_json TEXT NOT NULL DEFAULT '[]',
  validation_errors_json TEXT NOT NULL DEFAULT '[]',
  status TEXT NOT NULL DEFAULT 'proposed',
    -- proposed | validated | rejected | published
  event_sequence INTEGER NOT NULL DEFAULT 0,
  workflow_template_id TEXT REFERENCES workflow_templates(id),
  workflow_template_revision_id TEXT
    REFERENCES workflow_template_revisions(id),
  created_by TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
  published_at TEXT);
CREATE TABLE IF NOT EXISTS workflow_definition_events (
  event_id TEXT PRIMARY KEY,
  proposal_id TEXT NOT NULL REFERENCES workflow_proposals(id),
  sequence INTEGER NOT NULL, kind TEXT NOT NULL,
  schema_version TEXT NOT NULL, payload_json TEXT NOT NULL,
  source TEXT NOT NULL, actor_id TEXT, correlation_id TEXT,
  causation_id TEXT, conversation_id TEXT,
  process_epoch TEXT, monotonic_nanos TEXT,
  created_at TEXT NOT NULL,
  UNIQUE(proposal_id, sequence));
CREATE INDEX IF NOT EXISTS idx_proposals_owner
  ON workflow_proposals(owner_id, status, created_at);
CREATE INDEX IF NOT EXISTS idx_proposals_conversation
  ON workflow_proposals(conversation_id, created_at);
CREATE INDEX IF NOT EXISTS idx_definition_events_proposal
  ON workflow_definition_events(proposal_id, sequence);
