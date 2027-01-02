-- Finer task taxonomy + editable routing policy (assignment
-- table). dimensions_json/bucket_key group leaf metrics;
-- routing_policy holds the owner-edited policy document
-- (rules/capabilities/learned resets), defaults in code.
ALTER TABLE task_metrics ADD COLUMN dimensions_json TEXT;
ALTER TABLE task_metrics ADD COLUMN bucket_key TEXT;
ALTER TABLE task_metrics ADD COLUMN observed_at_unix INTEGER;
CREATE INDEX IF NOT EXISTS idx_task_metrics_bucket
  ON task_metrics(bucket_key, provider_id);
CREATE TABLE IF NOT EXISTS routing_policy (
  id TEXT PRIMARY KEY, owner_id TEXT,
  policy_json TEXT NOT NULL, updated_at TEXT NOT NULL);
