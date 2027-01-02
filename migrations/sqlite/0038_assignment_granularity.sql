-- Assignment granularity (docs/RSI-COORDINATOR.md): leaf
-- metrics key on transport (acp|local) + agent/model +
-- reasoning-effort level + context window, not provider
-- alone. assignment_key is the stable derived key; unknown
-- effort/context stay explicit in the key, never invented.
ALTER TABLE task_metrics ADD COLUMN transport TEXT;
ALTER TABLE task_metrics ADD COLUMN effort TEXT;
ALTER TABLE task_metrics ADD COLUMN context_tokens INTEGER;
ALTER TABLE task_metrics ADD COLUMN assignment_key TEXT;
CREATE INDEX IF NOT EXISTS idx_task_metrics_assignment
  ON task_metrics(bucket_key, assignment_key);
