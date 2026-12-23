-- Message feedback (assistant-ui FeedbackAdapter backing store).
CREATE TABLE IF NOT EXISTS message_feedback (
  id TEXT PRIMARY KEY, message_id TEXT NOT NULL, conversation_id TEXT,
  type TEXT NOT NULL, comment TEXT, created_by TEXT, created_at TEXT NOT NULL,
  UNIQUE(message_id, created_by));
CREATE INDEX IF NOT EXISTS idx_feedback_message ON message_feedback(message_id);
