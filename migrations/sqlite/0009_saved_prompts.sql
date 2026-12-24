-- Wave B7: prompt library. Per-owner saved prompts (owner = API key
-- id from auth; no sharing in v1). Title/body only; insert is a
-- client-side composer action, the server never sends prompts.
CREATE TABLE IF NOT EXISTS saved_prompts (
  id TEXT PRIMARY KEY, owner_id TEXT NOT NULL DEFAULT 'local',
  title TEXT NOT NULL, body TEXT NOT NULL,
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS idx_saved_prompts_owner
  ON saved_prompts(owner_id, updated_at);
