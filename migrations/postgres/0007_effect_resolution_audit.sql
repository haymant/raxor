-- Wave D3: operator resolution of unknown workflow effects (ADR §12).
-- Audit every resolution attempt (accepted or rejected); effects gain
-- resolution provenance, leases/effects gain created_at for ops listing.
ALTER TABLE workflow_effects ADD COLUMN IF NOT EXISTS resolved_at TEXT;
ALTER TABLE workflow_effects ADD COLUMN IF NOT EXISTS resolved_by TEXT;
ALTER TABLE workflow_effects ADD COLUMN IF NOT EXISTS resolution_note TEXT;
ALTER TABLE workflow_effects ADD COLUMN IF NOT EXISTS created_at TEXT;
ALTER TABLE workflow_leases ADD COLUMN IF NOT EXISTS created_at TEXT;
CREATE TABLE IF NOT EXISTS workflow_effect_resolutions (
  id TEXT PRIMARY KEY, effect_id TEXT NOT NULL,
  resolution TEXT NOT NULL, outcome TEXT NOT NULL,
  note TEXT, decided_by TEXT, idempotency_key TEXT,
  created_at TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS idx_effect_resolutions_effect
  ON workflow_effect_resolutions(effect_id, created_at);
