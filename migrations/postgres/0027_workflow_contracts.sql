-- RSI Wave 3 (RSI-PLAN §3/§7): contracts persist with the template
-- revision as a sidecar (decision: no contracts field inside
-- TemplateDefinition / raxor.workflow-template.v1; the IR envelope
-- raxor.workflow-ir.v1 stays the producer contract). contracts_json
-- is the TransitionContract array, contracts_hash its canonical
-- hash, dsl_source the DSL text when authored/published via DSL
-- (provenance, not identity). Existing revisions default to no
-- contracts. Postgres file is identical (parity by construction).
ALTER TABLE workflow_template_revisions ADD COLUMN IF NOT EXISTS contracts_json TEXT NOT NULL DEFAULT '[]';
ALTER TABLE workflow_template_revisions ADD COLUMN IF NOT EXISTS contracts_hash TEXT;
ALTER TABLE workflow_template_revisions ADD COLUMN IF NOT EXISTS dsl_source TEXT;
