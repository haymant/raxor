-- Workflow profiles: a profile executes either via an ACP agent
-- (executor_kind='acp', agent_id required) or via a published
-- workflow template (executor_kind='workflow',
-- workflow_template_id required, agent_id may be ''). The revision
-- policy pins an exact template revision or follows the latest
-- published one at launch.
ALTER TABLE profiles ADD COLUMN IF NOT EXISTS executor_kind TEXT NOT NULL DEFAULT 'acp';
ALTER TABLE profiles ADD COLUMN IF NOT EXISTS workflow_revision_policy TEXT NOT NULL DEFAULT 'latest';
ALTER TABLE profiles ADD COLUMN IF NOT EXISTS workflow_template_revision_id TEXT;
