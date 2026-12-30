-- Durable conversation rendering (LI 2026-12-24): reload must restore
-- reasoning, tool calls and approvals, not just text. parts_json holds
-- the ordered assistant-ui-shaped part array for an assistant message
-- (text / reasoning / tool-call / data); content_json keeps {text} for
-- search/feedback/back-compat. state_json holds the folded ACP session
-- state ({plan, acp:{title/usage/commands/mode/config/notice/...}}) so
-- ThreadList title, ContextDisplay, plan and selectors survive reload
-- and server restart.
ALTER TABLE messages ADD COLUMN IF NOT EXISTS parts_json TEXT;
ALTER TABLE acp_sessions ADD COLUMN IF NOT EXISTS state_json TEXT NOT NULL DEFAULT '{}';
