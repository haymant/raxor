-- Wave B6: record-only usage ledger. Each ACP usage_update is stored
-- exactly as reported (used/size/cost); RAXOR has no pricing table
-- and never derives cost. seq is a global monotonic order for
-- latest-per-run / delta folding (created_at ms can tie).
CREATE TABLE IF NOT EXISTS usage_events (
  id TEXT PRIMARY KEY, seq INTEGER NOT NULL,
  run_id TEXT, conversation_id TEXT NOT NULL, session_id TEXT,
  used INTEGER, size INTEGER,
  cost_amount REAL, cost_currency TEXT,
  reported_json TEXT NOT NULL, dedupe_key TEXT NOT NULL,
  created_at TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS idx_usage_conversation
  ON usage_events(conversation_id, seq);
CREATE INDEX IF NOT EXISTS idx_usage_run ON usage_events(run_id, seq);
