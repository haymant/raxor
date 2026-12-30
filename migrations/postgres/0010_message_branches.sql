-- Wave C1: message edit / branching. Editing a user message forks a
-- new branch: the edited message is a new row whose parent is the
-- original's parent, edited_from_message_id points at the retained
-- original, and branch_id identifies the lineage segment. Runs carry
-- the same triple plus how the ACP session for the branch was
-- established (resumed/loaded from the source session, or a new
-- session seeded with labelled branch history). Conversations track
-- the active branch/head so BranchPicker selection survives reload.
-- Legacy rows keep NULLs; code treats NULL branch as 'main' and
-- derives legacy parents from sequence order.
ALTER TABLE messages ADD COLUMN IF NOT EXISTS parent_message_id TEXT;
ALTER TABLE messages ADD COLUMN IF NOT EXISTS branch_id TEXT;
ALTER TABLE messages ADD COLUMN IF NOT EXISTS edited_from_message_id TEXT;
ALTER TABLE runs ADD COLUMN IF NOT EXISTS parent_message_id TEXT;
ALTER TABLE runs ADD COLUMN IF NOT EXISTS branch_id TEXT;
ALTER TABLE runs ADD COLUMN IF NOT EXISTS edited_from_message_id TEXT;
ALTER TABLE runs ADD COLUMN IF NOT EXISTS branch_session_mode TEXT;
ALTER TABLE conversations ADD COLUMN IF NOT EXISTS active_branch_id TEXT;
ALTER TABLE conversations ADD COLUMN IF NOT EXISTS active_head_message_id TEXT;
ALTER TABLE acp_sessions ADD COLUMN IF NOT EXISTS branch_id TEXT;
ALTER TABLE acp_sessions ADD COLUMN IF NOT EXISTS forked_from_message_id TEXT;
ALTER TABLE acp_sessions ADD COLUMN IF NOT EXISTS seed_mode TEXT;
CREATE INDEX IF NOT EXISTS idx_messages_branch
  ON messages(conversation_id, branch_id, sequence);
CREATE INDEX IF NOT EXISTS idx_messages_parent
  ON messages(parent_message_id);
CREATE INDEX IF NOT EXISTS idx_sessions_branch
  ON acp_sessions(conversation_id, branch_id, status);
