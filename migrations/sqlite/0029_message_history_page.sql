-- Server-paginated chat history (LI 2026-12-28): latest page
-- first, scroll-up loads older via a (sequence, created_at, id)
-- cursor. Index matches the page query's filter + ordering.
CREATE INDEX IF NOT EXISTS idx_messages_history_page
  ON messages(conversation_id, sequence DESC, created_at DESC, id DESC);
