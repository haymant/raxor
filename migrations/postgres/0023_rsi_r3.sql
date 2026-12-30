-- RSI R3: Postgres parity with the SQLite migration; not
-- live-tested against a Postgres server (same caveat as
-- earlier waves). Enhancement proposals,
-- pattern mining, outcome feedback, script-handler adaptation.
-- Proposals gain a kind: new_template (default, existing rows),
-- enhancement (bound to a target template + the published
-- revision it was diffed against; publish requires equivalence
-- evidence incl. held-out variants and lands as a revision of
-- the target, never a new template), pattern (from a mined
-- candidate; opt-in, never auto-published).
ALTER TABLE workflow_proposals ADD COLUMN IF NOT EXISTS proposal_kind TEXT
  NOT NULL DEFAULT 'new_template';
ALTER TABLE workflow_proposals ADD COLUMN IF NOT EXISTS target_template_id TEXT
  REFERENCES workflow_templates(id);
ALTER TABLE workflow_proposals ADD COLUMN IF NOT EXISTS target_revision_id TEXT
  REFERENCES workflow_template_revisions(id);
ALTER TABLE workflow_proposals ADD COLUMN IF NOT EXISTS diff_json TEXT;
ALTER TABLE workflow_proposals ADD COLUMN IF NOT EXISTS pattern_candidate_id TEXT;

-- Mined recurring tool/handler sequences. A candidate is a
-- suggestion with stats; converting it to a proposal is an
-- explicit user action and publishing stays a reviewed step.
CREATE TABLE IF NOT EXISTS workflow_pattern_candidates (
  id TEXT PRIMARY KEY, owner_id TEXT NOT NULL,
  fingerprint TEXT NOT NULL,
  sequence_json TEXT NOT NULL, stats_json TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'proposed',
    -- proposed | dismissed | converted
  proposal_id TEXT REFERENCES workflow_proposals(id),
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
  UNIQUE(owner_id, fingerprint));
CREATE INDEX IF NOT EXISTS idx_pattern_candidates_owner
  ON workflow_pattern_candidates(owner_id, status, created_at);

-- Outcome feedback: failed/cancelled/edited runs and failed
-- autonomous conversions distilled into repair signals.
-- Fingerprint dedupes re-collection; status is the user's
-- triage (open | acknowledged | resolved).
CREATE TABLE IF NOT EXISTS workflow_outcome_signals (
  id TEXT PRIMARY KEY, owner_id TEXT NOT NULL,
  fingerprint TEXT NOT NULL,
  kind TEXT NOT NULL,
    -- run_failed | transition_failed | run_cancelled |
    -- edited_after_run | proposal_revised | autonomous_failed
  workflow_template_id TEXT, workflow_template_revision_id TEXT,
  workflow_run_id TEXT, proposal_id TEXT, conversation_id TEXT,
  transition_key TEXT, handler_key TEXT,
  summary TEXT NOT NULL, detail_json TEXT NOT NULL DEFAULT '{}',
  occurrences INTEGER NOT NULL DEFAULT 1,
  status TEXT NOT NULL DEFAULT 'open',
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
  UNIQUE(owner_id, fingerprint));
CREATE INDEX IF NOT EXISTS idx_outcome_signals_owner
  ON workflow_outcome_signals(owner_id, status, created_at);
CREATE INDEX IF NOT EXISTS idx_outcome_signals_template
  ON workflow_outcome_signals(workflow_template_id, status);

-- Script-handler adaptations: a recovered heredoc/inline script
-- adapted to the stdin-envelope/JSON-stdout contract, written as
-- a draft in the local handler repo and tested. committed/pinned
-- flip only on the explicit commit-pin user action; push is
-- never part of this flow.
CREATE TABLE IF NOT EXISTS script_handler_adaptations (
  id TEXT PRIMARY KEY, owner_id TEXT NOT NULL,
  conversation_id TEXT, proposal_id TEXT,
  language TEXT NOT NULL, interpreter TEXT,
  original_source TEXT NOT NULL, adapted_source TEXT NOT NULL,
  already_contract INTEGER NOT NULL DEFAULT 0,
  notes_json TEXT NOT NULL DEFAULT '[]',
  repo_id TEXT NOT NULL, handler_key TEXT NOT NULL,
  branch TEXT, draft_path TEXT, worktree_path TEXT,
  test_input_json TEXT NOT NULL DEFAULT '{}',
  test_result_json TEXT,
  status TEXT NOT NULL DEFAULT 'draft',
    -- draft | tested | test_failed | committed
  committed INTEGER NOT NULL DEFAULT 0,
  pinned INTEGER NOT NULL DEFAULT 0,
  commit_sha TEXT, pin_json TEXT,
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS idx_adaptations_owner
  ON script_handler_adaptations(owner_id, status, created_at);
