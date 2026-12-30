-- Wave A3: user-title-wins. title_source is 'user' after a rename via
-- REST, 'agent' when filled from ACP session_info_update, NULL for
-- pre-existing rows (treated as agent-owned: the next agent title may
-- still fill them; a user rename flips them to 'user' permanently).
ALTER TABLE conversations ADD COLUMN IF NOT EXISTS title_source TEXT;
