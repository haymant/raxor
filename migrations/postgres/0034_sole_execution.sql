-- Sole-execution indexes: same-name template lookup for DSL
-- publish revision-reuse and slash latest-revision resolution,
-- plus configured handler-repo lookup by source. Non-unique on
-- purpose: legacy duplicate templates must keep migrating.
CREATE INDEX IF NOT EXISTS workflow_templates_owner_name_idx
  ON workflow_templates (owner_id, name, archived_at);
CREATE INDEX IF NOT EXISTS workflow_template_revisions_latest_idx
  ON workflow_template_revisions (workflow_template_id, status, revision);
CREATE INDEX IF NOT EXISTS handler_repos_owner_source_idx
  ON handler_repos (owner_id, source, status);
