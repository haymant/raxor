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
        "/api/v1/resource-monitor",
        "/api/v1/llm-providers/presets",
        "/api/v1/llm-providers/health",
        "/api/v1/conversations/{id}/usage",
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
    json!({
        "openapi": "3.1.0",
        "info": {"title": "RAXOR API", "version": "0.1.0",
            "description": "REST side channels; agent streaming is POST /ag-ui (AG-UI SSE). Bearer API-key auth on all non-health endpoints; scopes read/run/approve/admin."},
        "paths": map,
        "components": {"securitySchemes": {"bearer": {"type": "http", "scheme": "bearer"}}}
    })
}
