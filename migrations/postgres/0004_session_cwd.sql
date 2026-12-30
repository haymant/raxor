-- ACP session cwd/workspace snapshot: a session created before a
-- workspace was bound (UI seeds on connect) must be superseded, not
-- reused with the lake-dir cwd (LI 2026-12-24: workspace set to
-- ~/Downloads/test3 but agent ran in the repo/lake dir).
ALTER TABLE acp_sessions ADD COLUMN IF NOT EXISTS cwd TEXT;
ALTER TABLE acp_sessions ADD COLUMN IF NOT EXISTS workspace_id TEXT;
