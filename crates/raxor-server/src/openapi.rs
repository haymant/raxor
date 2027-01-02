use serde_json::{json, Value};

pub fn document() -> Value {
    let paths = [
        "/api/v1/health",
        "/api/v1/readiness",
        "/api/v1/openapi.json",
        "/api/v1/conversations",
        "/api/v1/conversations/{id}",
        "/api/v1/conversations/{id}/archive",
        "/api/v1/conversations/{id}/restore",
        "/api/v1/conversations/{id}/sessions",
        "/api/v1/sessions/{id}",
        "/api/v1/sessions/{id}/archive",
        "/api/v1/sessions/{id}/restore",
        "/api/v1/runs",
        "/api/v1/runs/{id}",
        "/api/v1/runs/{id}/cancel",
        "/api/v1/runs/{id}/archive",
        "/api/v1/runs/{id}/restore",
        "/api/v1/runs/{id}/events",
        "/api/v1/usage-events",
        "/api/v1/usage-records",
        "/api/v1/task-metrics",
        "/api/v1/routing-policy",
        "/api/v1/routing-policy/resolve",
        "/api/v1/routing-policy/actions",
        "/acp/v1/agents",
        "/api/v1/resource-monitor",
        "/api/v1/llm-providers/presets",
        "/api/v1/llm-providers/health",
        "/api/v1/conversations/{id}/usage",
        "/api/v1/conversations/{id}/steer",
        "/api/v1/conversations/{id}/messages",
        "/api/v1/conversations/{id}/messages/{message_id}/parts",
        "/api/v1/runs/{id}/usage",
        "/api/v1/saved-prompts",
        "/api/v1/saved-prompts/{id}",
        "/api/v1/profiles",
        "/api/v1/profiles/{id}",
        "/api/v1/profiles/{id}/revisions",
        "/api/v1/profiles/{id}/run-workflow",
        "/api/v1/approval-policies",
        "/api/v1/agents",
        "/api/v1/hosts",
        "/api/v1/workspaces",
        "/api/v1/workspaces/{id}",
        "/api/v1/workspaces/{id}/worktrees",
        "/api/v1/workspaces/{id}/git-status",
        "/api/v1/worktrees",
        "/api/v1/workflows/{id}",
        "/api/v1/workflows/{id}/snapshot",
        "/api/v1/workflow-handlers",
        "/api/v1/workflows/dsl/check",
        "/api/v1/workflows/dsl/decompile",
        "/api/v1/workflows/dsl/publish",
        "/api/v1/token-lake/colors",
        "/api/v1/token-lake/tokens",
        "/api/v1/token-lake/tokens/{id}",
        "/api/v1/token-lake/tokens/{id}/lineage",
        "/api/v1/token-lake/export",
        "/api/v1/handoffs",
        "/api/v1/handoffs/{id}",
        "/api/v1/handoffs/{id}/export.md",
        "/api/v1/handoffs/{id}/export.json",
        "/api/v1/handoffs/{id}/result",
        "/api/v1/handoffs/{id}/accept",
        "/api/v1/handoffs/{id}/reject",
        "/api/v1/handler-repos",
        "/api/v1/handler-repos/drafts",
        "/api/v1/handler-repos/{id}",
        "/api/v1/handler-repos/{id}/sync",
        "/api/v1/handler-repos/{id}/confirm",
        "/api/v1/handler-repos/{id}/discard-pending",
        "/api/v1/handler-repos/{id}/handlers",
        "/api/v1/handler-repos/{id}/handlers/{key}",
        "/api/v1/handler-repos/{id}/drafts",
        "/api/v1/handler-repos/{id}/remote",
        "/api/v1/handler-repos/{id}/push",
        "/api/v1/handler-repos/{id}/commit",
        "/api/v1/handler-repos/{id}/merge",
        "/api/v1/handler-repos/{id}/merge/resolve",
        "/api/v1/handler-repos/{id}/merge/abort",
        "/api/v1/workflow-templates",
        "/api/v1/workflow-templates/{id}",
        "/api/v1/workflow-templates/{id}/revisions",
        "/api/v1/workflow-templates/{id}/revisions/{revision_id}/publish",
        "/api/v1/workflow-proposals",
        "/api/v1/workflow-proposals/{id}",
        "/api/v1/workflow-proposals/{id}/revise",
        "/api/v1/workflow-proposals/{id}/publish",
        "/api/v1/workflow-proposals/{id}/dry-run",
        "/api/v1/workflow-proposals/{id}/autonomous-convert",
        "/api/v1/workflow-autonomous-conversions",
        "/api/v1/workflow-autonomous-conversions/{id}",
        "/api/v1/workflow-templates/{id}/enhance",
        "/api/v1/sandbox/status",
        "/api/v1/packages",
        "/api/v1/packages/signing-key",
        "/api/v1/packages/signing-key/generate",
        "/api/v1/packages/export",
        "/api/v1/packages/preview",
        "/api/v1/packages/install",
        "/api/v1/packages/{id}",
        "/api/v1/packages/{id}/update",
        "/api/v1/packages/{id}/export",
        "/api/v1/services",
        "/api/v1/services/{id}",
        "/api/v1/services/{id}/start",
        "/api/v1/services/{id}/stop",
        "/api/v1/services/{id}/restart",
        "/api/v1/services/{id}/logs",
        "/api/v1/services/{id}/health",
        "/api/v1/services/{id}/ports",
        "/api/v1/services/{id}/events",
        "/api/v1/services/{id}/artifacts",
        "/api/v1/services/{id}/preview",
        "/api/v1/services/{id}/preview/{path}",
        "/api/v1/marketplace/sources",
        "/api/v1/marketplace/sources/{id}",
        "/api/v1/marketplace/sources/{id}/refresh",
        "/api/v1/marketplace/refresh",
        "/api/v1/marketplace/entries",
        "/api/v1/marketplace/entries/{id}",
        "/api/v1/marketplace/entries/{id}/preview",
        "/api/v1/workflow-patterns/mine",
        "/api/v1/workflow-patterns",
        "/api/v1/workflow-patterns/{id}/dismiss",
        "/api/v1/workflow-patterns/{id}/propose",
        "/api/v1/workflow-outcome-signals/collect",
        "/api/v1/workflow-outcome-signals",
        "/api/v1/workflow-outcome-signals/{id}/acknowledge",
        "/api/v1/workflow-outcome-signals/{id}/resolve",
        "/api/v1/script-handler-adaptations",
        "/api/v1/script-handler-adaptations/{id}",
        "/api/v1/script-handler-adaptations/{id}/test",
        "/api/v1/script-handler-adaptations/{id}/commit-pin",
        "/api/v1/workflow-templates/{id}/dry-run",
        "/api/v1/workflow-dry-runs",
        "/api/v1/workflow-dry-runs/{id}",
        "/api/v1/workflow-dry-runs/{id}/sandbox",
        "/api/v1/workflow-runs",
        "/api/v1/workflow-runs/{id}",
        "/api/v1/workflow-runs/{id}/events",
        "/api/v1/workflow-runs/{id}/cancel",
        "/api/v1/workflow-templates/{id}/export",
        "/api/v1/workflow-templates/import",
        "/api/v1/workflow-templates/analyze",
        "/api/v1/workflow-templates/{id}/analysis",
        "/api/v1/workflow-runs/{id}/export",
        "/api/v1/workflow-runs/import",
        "/api/v1/workflow-runs/{id}/admission/{decision_id}/override",
        "/api/v1/workflow-runs/{id}/executions/{execution_id}/resolve",
        "/api/v1/workflow-effects",
        "/api/v1/workflow-effects/{id}/resolve",
        "/api/v1/workflow-effects/{id}/resolutions",
        "/api/v1/workflow-leases",
        "/api/v1/workflow-leases/{id}/release",
        "/api/v1/approvals",
        "/api/v1/approvals/{id}/decision",
        "/api/v1/capability-grants",
        "/api/v1/artifacts",
        "/api/v1/artifacts/{id}",
        "/api/v1/artifacts/{id}/download",
        "/api/v1/api-keys",
        "/api/v1/api-keys/{id}",
        "/ag-ui",
    ];
    let mut map = serde_json::Map::new();
    for p in paths {
        map.insert(p.into(), json!({
            "get": {"summary": format!("GET {p}"), "responses": {"200": {"description": "OK"}}},
            "post": {"summary": format!("POST {p}"), "responses": {"200": {"description": "OK"}, "201": {"description": "Created"}}}
        }));
    }
    // Template rename/archive: the one PATCH with a documented
    // body (owner-only; system templates 403). Response is the
    // full template view, same shape as GET on the same path.
    // GET /api/v1/workflow-templates accepts ?include_archived=true
    // to list archived templates for unarchive.
    if let Some(entry) = map
        .get_mut("/api/v1/workflow-templates/{id}")
        .and_then(|v| v.as_object_mut())
    {
        entry.insert(
            "patch".into(),
            json!({
                "summary": "Rename and/or archive/unarchive an owner workflow template",
                "requestBody": {
                    "required": true,
                    "content": {"application/json": {"schema": {
                        "type": "object",
                        "properties": {
                            "name": {"type": "string", "minLength": 1, "maxLength": 200,
                                     "description": "New template name (trimmed, non-empty)"},
                            "archived": {"type": "boolean",
                                         "description": "true archives (sets archived_at, leaves list and /r resolution); false unarchives"}
                        },
                        "anyOf": [{"required": ["name"]}, {"required": ["archived"]}]
                    }}}
                },
                "responses": {
                    "200": {"description": "Updated template view (same shape as GET)"},
                    "400": {"description": "Empty/oversized name, non-boolean archived, or neither field given"},
                    "403": {"description": "System templates cannot be renamed or archived"},
                    "404": {"description": "No such template for this owner"}
                }
            }),
        );
    }
    // RSI R5 packages (docs/PACKAGES.md): grant-review bodies.
    // Non-GET package endpoints need the approve scope.
    let bundle_schema = json!({
        "type": "object",
        "description": "raxor.package.v1 signed bundle (manifest + contents + ed25519 signature)",
        "required": ["schema", "manifest", "contents"],
        "properties": {
            "schema": {"const": "raxor.package.v1"},
            "manifest": {"type": "object"},
            "contents": {"type": "object"},
            "signature": {"type": ["object", "null"]}
        }
    });
    for (path, summary, extra) in [
        ("/api/v1/packages/preview",
         "Preview a bundle: declared vs derived capabilities, requested grants, signer provenance (no writes)",
         json!({})),
        ("/api/v1/packages/install",
         "Install = grant review: approve with granted_capabilities subset of the signed manifest, or deny",
         json!({
            "decision": {"enum": ["approve", "deny"]},
            "granted_capabilities": {"type": "array", "items": {"type": "string"},
                "description": "Subset of declared grants; exceeding the manifest is refused"}
         })),
        ("/api/v1/packages/{id}/update",
         "Update an installed package through the same grant review",
         json!({
            "decision": {"enum": ["approve", "deny"]},
            "granted_capabilities": {"type": "array", "items": {"type": "string"}}
         })),
    ] {
        if let Some(entry) = map.get_mut(path).and_then(|v| v.as_object_mut()) {
            let mut properties = serde_json::Map::new();
            properties.insert("bundle".into(), bundle_schema.clone());
            if let Some(obj) = extra.as_object() {
                for (k, v) in obj {
                    properties.insert(k.clone(), v.clone());
                }
            }
            entry.insert("post".into(), json!({
                "summary": summary,
                "requestBody": {"required": true, "content": {
                    "application/json": {"schema": {
                        "type": "object", "required": ["bundle"],
                        "properties": properties}}}},
                "responses": {
                    "200": {"description": "Preview / updated install with provenance"},
                    "201": {"description": "Installed or denied record"},
                    "400": {"description": "Validation failed, unsigned/tampered, or grants exceed the manifest"},
                    "409": {"description": "Same version already installed with a different digest"}
                }
            }));
        }
    }
    if let Some(entry) = map
        .get_mut("/api/v1/packages/export")
        .and_then(|v| v.as_object_mut())
    {
        entry.insert("post".into(), json!({
            "summary": "Export templates/handlers/prompts/skills as a signed package bundle (local key)",
            "requestBody": {"required": true, "content": {
                "application/json": {"schema": {
                    "type": "object", "required": ["name", "version"],
                    "properties": {
                        "name": {"type": "string"},
                        "version": {"type": "string"},
                        "description": {"type": "string"},
                        "template_ids": {"type": "array", "items": {"type": "string"}},
                        "handler_keys": {"type": "array", "items": {"type": "string"}},
                        "prompt_ids": {"type": "array", "items": {"type": "string"}},
                        "skill_ids": {"type": "array", "items": {"type": "string"}},
                        "skills": {"type": "array", "items": {"type": "object"}}
                    }}}}},
            "responses": {
                "200": {"description": "Signed bundle + digest + requested grants"},
                "400": {"description": "Nothing/invalid to export"},
                "409": {"description": "Template unpublished or pinned handler missing"}
            }
        }));
    }
    // RSI R6 services (docs/SERVICE-WORKFLOWS.md): create body.
    // Non-GET service endpoints need the approve scope.
    if let Some(entry) = map
        .get_mut("/api/v1/services")
        .and_then(|v| v.as_object_mut())
    {
        entry.insert("post".into(), json!({
            "summary": "Create a long-running service instance from a pinned script handler or a published template's script transition (auto_start optional)",
            "requestBody": {"required": true, "content": {
                "application/json": {"schema": {
                    "type": "object", "required": ["name", "source"],
                    "properties": {
                        "name": {"type": "string"},
                        "source": {"type": "object",
                            "description": "{kind: handler, handler_key, repo_id?, commit_sha?} or {kind: template, template_id, revision_id?, transition_key?}"},
                        "params": {"type": "object"},
                        "port": {"type": ["integer", "null"],
                            "description": "1024..=65535, or 0/null for auto-allocation from RAXOR_SERVICE_PORT_RANGE"},
                        "health": {"type": "object",
                            "description": "{type: http|tcp|none, path, interval_ms, timeout_ms, startup_grace_ms, failure_threshold, expect_status}"},
                        "restart_policy": {"enum": ["never", "on_failure", "always"]},
                        "max_restarts": {"type": "integer"},
                        "workspace_id": {"type": "string"},
                        "stop_grace_ms": {"type": "integer"},
                        "max_lifetime_ms": {"type": "integer"},
                        "auto_start": {"type": "boolean"}
                    }}}}},
            "responses": {
                "201": {"description": "Service instance (status created or starting)"},
                "400": {"description": "Invalid source/health/port"},
                "403": {"description": "package_grant_denied for package handlers"},
                "409": {"description": "port_conflict or unpublished template"}
            }
        }));
    }
    // RSI R7 marketplace (docs/MARKETPLACE.md): federated
    // discovery sources + cached entries. Non-GET marketplace
    // endpoints need the approve scope; install itself is the
    // R5 POST /api/v1/packages/install grant review.
    if let Some(entry) = map
        .get_mut("/api/v1/marketplace/sources")
        .and_then(|v| v.as_object_mut())
    {
        entry.insert("post".into(), json!({
            "summary": "Add a federated discovery source (git repo / local index file / http(s) index URL) and refresh it; no central hosting",
            "requestBody": {"required": true, "content": {
                "application/json": {"schema": {
                    "type": "object", "required": ["kind", "location"],
                    "properties": {
                        "name": {"type": "string"},
                        "kind": {"enum": ["git", "file", "http"]},
                        "location": {"type": "string",
                            "description": "git: local path/bare repo/file:// or remote URL; file: index file or directory path; http: index URL"},
                        "ref": {"type": "string",
                            "description": "git branch/tag/commit (default HEAD)"},
                        "index_path": {"type": "string", "default": "raxor-index.json"},
                        "refresh": {"type": "boolean", "default": true}
                    }}}}},
            "responses": {
                "201": {"description": "Source with refresh status (error status keeps the source for retry)"},
                "400": {"description": "Invalid kind/location/ref/index_path"},
                "409": {"description": "Source already added"}
            }
        }));
        entry.insert("get".into(), json!({
            "summary": "List discovery sources with refresh status, commit, entry count, stale flag",
            "responses": {"200": {"description": "Sources"}}
        }));
    }
    if let Some(entry) = map
        .get_mut("/api/v1/marketplace/entries")
        .and_then(|v| v.as_object_mut())
    {
        entry.insert("get".into(), json!({
            "summary": "Discovery search/filter over the refreshed cache (q, tag, effect, network, workspace, trust, installable, source_id, sort) with signer/digest/declared-effects provenance and install relation; reads only, never installs",
            "responses": {"200": {"description": "Cached entries with trust labels"}}
        }));
    }
    if let Some(entry) = map
        .get_mut("/api/v1/marketplace/entries/{id}/preview")
        .and_then(|v| v.as_object_mut())
    {
        entry.insert("post".into(), json!({
            "summary": "Install handoff: cached bundle + exact R5 grant-review preview + source provenance (no writes, never auto-installs; approve via POST /api/v1/packages/install)",
            "responses": {
                "200": {"description": "Entry, R5 preview, bundle, handoff instructions"},
                "404": {"description": "No such entry"},
                "409": {"description": "Bundle was not fetched at refresh"}
            }
        }));
    }
    // RSI Wave 2 DSL editor (docs/RSI-PLAN.md §4): the server is
    // the single DSL validator; neither endpoint saves anything.
    if let Some(entry) = map
        .get_mut("/api/v1/workflows/dsl/check")
        .and_then(|v| v.as_object_mut())
    {
        entry.remove("get");
        entry.insert("post".into(), json!({
            "summary": "Lint/compile workflow DSL source: parse + compile to template IR + contracts, validate against builtin + owner's current script handlers (auto-pinned copy, as publish), R2 static analysis. Diagnostics carry 1-based line/col (transition source span when known).",
            "requestBody": {"required": true, "content": {
                "application/json": {"schema": {
                    "type": "object", "required": ["source"],
                    "properties": {
                        "source": {"type": "string", "maxLength": 262144,
                            "description": "DSL v1 source (docs/RSI-PLAN.md §2)"}
                    }}}}},
            "responses": {
                "200": {"description": "{ok, diagnostics[{line,col,severity,code,message,transitions?,places?,path?}], name, definition, contracts, source_spans[{transition,line,col}], analysis}; definition null on parse/compile error"},
                "400": {"description": "Missing/oversized source"},
                "401": {"description": "Authenticated identity required"},
                "404": {"description": "Workflows disabled (RAXOR_WORKFLOWS=0)"}
            }
        }));
    }
    if let Some(entry) = map
        .get_mut("/api/v1/workflows/dsl/decompile")
        .and_then(|v| v.as_object_mut())
    {
        entry.remove("get");
        entry.insert("post".into(), json!({
            "summary": "Decompile a template definition (+ optional contracts sidecar) to canonical net-form DSL text for editor prefill; unrepresentable fields are named in lossy[], never silently dropped",
            "requestBody": {"required": true, "content": {
                "application/json": {"schema": {
                    "type": "object", "required": ["definition"],
                    "properties": {
                        "name": {"type": "string",
                            "description": "Template name; sanitised to a DSL identifier, change reported in lossy[]"},
                        "definition": {"type": "object",
                            "description": "raxor.workflow-template.v1 definition"},
                        "contracts": {"type": "array", "items": {"type": "object"},
                            "description": "TransitionContract sidecar (raxor.workflow-ir.v1)"}
                    }}}}},
            "responses": {
                "200": {"description": "{source, name, lossy[]}"},
                "400": {"description": "Missing/oversized/malformed definition or contracts"},
                "401": {"description": "Authenticated identity required"},
                "404": {"description": "Workflows disabled (RAXOR_WORKFLOWS=0)"}
            }
        }));
    }
    if let Some(entry) = map
        .get_mut("/api/v1/workflows/dsl/publish")
        .and_then(|v| v.as_object_mut())
    {
        entry.remove("get");
        entry.insert("post".into(), json!({
            "summary": "Publish workflow DSL source through the identical gates as JSON authoring (validation + auto-pin, R2 analysis, contract effect cross-check + tier-guard lint); stores definition + contracts sidecar + DSL source provenance on the revision (Wave 3)",
            "requestBody": {"required": true, "content": {
                "application/json": {"schema": {
                    "type": "object", "required": ["source"],
                    "properties": {
                        "source": {"type": "string", "maxLength": 262144},
                        "template_id": {"type": "string", "description": "Existing owner template to add a revision to; absent creates a new template"},
                        "name": {"type": "string", "description": "New-template name; defaults to the DSL workflow name"},
                        "publish": {"type": "boolean", "default": true}
                    }}}}},
            "responses": {
                "201": {"description": "{template_id, name, revision (incl. contracts_json/contracts_hash/dsl_source), contracts, contracts_hash, contract_findings, analysis}"},
                "400": {"description": "Missing/oversized source or name"},
                "401": {"description": "Authenticated identity required"},
                "404": {"description": "Workflows disabled or template not owned"},
                "422": {"description": "DSL compile, analysis, or contract gate failure (findings embedded)"}
            }
        }));
    }
    // RSI Wave 4 typed token lake (docs/RSI-PLAN.md §5):
    // append-only, tier-guarded, point-in-time queries.
    for (path, method, summary) in [
        ("/api/v1/token-lake/colors", "get",
         "List color-set schemas (Source/TranscriptSpan/Claim/Entity/FeatureRow/Artifact, versioned)"),
        ("/api/v1/token-lake/tokens", "get",
         "Query tokens: color/as_of (known_at<=as_of, reconstructed excluded unless include_reconstructed)/tier/entity_id/limit"),
        ("/api/v1/token-lake/tokens", "post",
         "Append a typed token {color,payload,known_at?,producer?,links?,supersedes?}; schema + tier guards (no laundering); append-only, correction = supersedes"),
        ("/api/v1/token-lake/tokens/{id}", "get", "One token by id (owner-scoped)"),
        ("/api/v1/token-lake/tokens/{id}/lineage", "get",
         "Bounded lineage BFS over token links (claim->span->source, feature->claims, supersedes)"),
        ("/api/v1/token-lake/export", "post",
         "Export jsonl|csv|qlib (Qlib narr frame) with manifest {export_id,as_of,tier_filter,row_count,content_hash,workflow_revisions}; text excluded unless include_text; parquet NOT produced (no dep, labelled)"),
    ] {
        if let Some(entry) = map.get_mut(path).and_then(|v| v.as_object_mut()) {
            if method == "post" {
                entry.remove("get");
            }
            entry.insert(method.into(), json!({
                "summary": summary,
                "responses": {
                    "200": {"description": "OK"},
                    "201": {"description": "Token appended"},
                    "401": {"description": "Authenticated identity required"},
                    "404": {"description": "Workflows disabled or token not found"},
                    "422": {"description": "Payload schema or tier-guard violation"}
                }
            }));
        }
    }
    // HITL handoff (docs/HITL-HANDOFF.md).
    for (path, method, summary) in [
        ("/api/v1/handoffs", "get",
         "List handoffs (owner-scoped summaries; ?status=&kind=&limit=)"),
        ("/api/v1/handoffs", "post",
         "Create/find handoff packet {kind: extract_claims|review|commentary|custom, instructions?, input?{refs,content,chunks}, transcript? (NIP preset chunks it), output_schema?, example?, idempotency_key?, ttl_secs?|expires_at?}; 201 created, 200 idempotent replay"),
        ("/api/v1/handoffs/{id}", "get", "Handoff detail: packet, result+preview, accepted token_ids, audit_events"),
        ("/api/v1/handoffs/{id}/export.md", "get", "Markdown task packet for an external agent (text/markdown)"),
        ("/api/v1/handoffs/{id}/export.json", "get", "JSON task packet v1 (task_id/kind/instructions/input/input_hash/output_schema/example/provenance_required/idempotency_key/created_at/expires_at/status/packet_hash)"),
        ("/api/v1/handoffs/{id}/result", "post",
         "Submit external result {result|result_text (JSON or ```json fenced), provenance{agent,model,date}}; validated fail-closed (schema, envelope ids/hashes, extract_claims quotes verbatim in input); 422 {errors:[{path,message}]}; valid -> submitted + preview counts"),
        ("/api/v1/handoffs/{id}/accept", "post",
         "Owner accept: extract_claims ingests Entity+Claim lake tokens tier2_llm (producer human, tier_raise_by names external agent), other kinds store output; idempotent replay returns same token_ids"),
        ("/api/v1/handoffs/{id}/reject", "post", "Owner reject {reason?} (pending/submitted only, idempotent)"),
    ] {
        if let Some(entry) = map.get_mut(path).and_then(|v| v.as_object_mut()) {
            // /handoffs is GET+POST; the rest are single-method.
            if method == "post" && path != "/api/v1/handoffs" {
                entry.remove("get");
            }
            if method == "get" && path != "/api/v1/handoffs" {
                entry.remove("post");
            }
            entry.insert(method.into(), json!({
                "summary": summary,
                "responses": {
                    "200": {"description": "OK"},
                    "201": {"description": "Handoff created"},
                    "401": {"description": "Authenticated identity required"},
                    "404": {"description": "Handoff not found for this owner"},
                    "409": {"description": "Status/idempotency conflict"},
                    "422": {"description": "Validation failed: {error, errors:[{path,message}]}"}
                }
            }));
        }
    }
    json!({
        "openapi": "3.1.0",
        "info": {"title": "RAXOR API", "version": "0.1.0",
            "description": "REST side channels; agent streaming is POST /ag-ui (AG-UI SSE). Bearer API-key auth on all non-health endpoints; scopes read/run/approve/admin."},
        "paths": map,
        "components": {"securitySchemes": {"bearer": {"type": "http", "scheme": "bearer"}}}
    })
}
