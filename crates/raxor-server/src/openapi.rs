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
        "/api/v1/conversations/{id}/usage",
        "/api/v1/runs/{id}/usage",
        "/api/v1/saved-prompts",
        "/api/v1/saved-prompts/{id}",
        "/api/v1/profiles",
        "/api/v1/profiles/{id}",
        "/api/v1/profiles/{id}/revisions",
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
        "/api/v1/workflow-templates",
        "/api/v1/workflow-templates/{id}",
        "/api/v1/workflow-templates/{id}/revisions",
        "/api/v1/workflow-templates/{id}/revisions/{revision_id}/publish",
        "/api/v1/workflow-runs",
        "/api/v1/workflow-runs/{id}",
        "/api/v1/workflow-runs/{id}/events",
        "/api/v1/workflow-runs/{id}/cancel",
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
    json!({
        "openapi": "3.1.0",
        "info": {"title": "RAXOR API", "version": "0.1.0",
            "description": "REST side channels; agent streaming is POST /ag-ui (AG-UI SSE). Bearer API-key auth on all non-health endpoints; scopes read/run/approve/admin."},
        "paths": map,
        "components": {"securitySchemes": {"bearer": {"type": "http", "scheme": "bearer"}}}
    })
}
