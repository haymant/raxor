use crate::db::fetch_one;
use crate::AppState;
use axum::{
    extract::{Request, State},
    http::{header, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use raxor_core::{constant_time_eq, hash_token, now_rfc3339, scope_allows};
use serde_json::json;

/// Authenticated caller identity, inserted into request extensions
/// by the middleware (B7 per-owner resources key off `key_id`; the
/// admin header / admin bearer maps to key_id "admin"). Handlers
/// that need an owner must fail closed when this is absent.
#[derive(Clone, Debug)]
pub struct AuthIdentity {
    pub key_id: String,
    pub scopes: Vec<String>,
}

fn required_scope(method: &Method, path: &str) -> &'static str {
    if path.starts_with("/v1/") || path.starts_with("/acp/v1/") {
        // Proxy gateway (ACP + OpenAI-compatible LLM): every
        // route, including GET /v1/models, needs run scope —
        // a read-only key must not drive agents/models.
        "run"
    } else if path.starts_with("/api/v1/api-keys") {
        "admin"
    } else if *method != Method::GET && path.starts_with("/api/v1/services") {
        // RSI R6: creating/starting a long-running listening
        // service is an approve-scope decision, like packages.
        "approve"
    } else if *method != Method::GET && path.starts_with("/api/v1/marketplace") {
        // RSI R7: adding/refreshing/removing a discovery source
        // (fetching indexes/bundles) is an approve-scope owner
        // decision, like packages; discovery reads stay read.
        "approve"
    } else if *method != Method::GET && path.starts_with("/api/v1/distribution") {
        // Distribution setup: importing/confirming code-bearing
        // registries (handlers/MCP commands) is an approve-scope
        // owner decision, like packages; listing stays read.
        "approve"
    } else if *method != Method::GET && path.starts_with("/api/v1/packages") {
        // RSI R5: exporting/installing/updating/removing a package
        // (and generating the signing key) is an approve-scope
        // grant decision, not a plain run action.
        "approve"
    } else if *method != Method::GET && path.starts_with("/api/v1/workflow-templates") {
        // WORKFLOW-ADR §13: authoring/publishing a template is a
        // separate authorization from running one (run scope below).
        "approve"
    } else if *method != Method::GET && path.starts_with("/api/v1/approval-policies") {
        // D6: editing approval policy is an approve-scope action;
        // profile edits stay run-scope (non-GET default below).
        "approve"
    } else if path.contains("/decision")
        || path.contains("/elicitations/")
        || path.ends_with("/resolve")
    {
        "approve"
    } else if *method == Method::GET {
        "read"
    } else {
        "run"
    }
}

/// Auth always on (ADR §6): every non-health endpoint needs a Bearer API key
/// (or the admin key for api-key administration). Fail closed.
pub async fn auth_middleware(State(st): State<AppState>, mut req: Request, next: Next) -> Response {
    let path = req.uri().path().to_string();
    // C2: the frontend-mcp subprocess authenticates with its
    // per-session token inside the handler; it has no API key.
    if path.starts_with("/api/v1/frontend-mcp/") {
        return next.run(req).await;
    }
    // Serverless continuation authenticates with its own
    // secret inside the handler.
    if path == "/internal/continue" {
        return next.run(req).await;
    }
    if path == "/api/v1/health" || path == "/health" {
        return next.run(req).await;
    }
    let required = required_scope(req.method(), &path);
    // Admin key header for key administration.
    if required == "admin" {
        if let (Some(expected), Some(got)) = (
            &st.cfg.admin_api_key,
            req.headers()
                .get("x-raxor-admin-key")
                .and_then(|v| v.to_str().ok()),
        ) {
            if constant_time_eq(expected, got) {
                req.extensions_mut().insert(AuthIdentity {
                    key_id: "admin".into(),
                    scopes: vec!["admin".into()],
                });
                return next.run(req).await;
            }
        }
    }
    let token = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(|s| s.trim().to_string());
    let Some(token) = token else {
        return unauthorized("missing Bearer API key");
    };
    // Admin key also works as Bearer for admin scope.
    if required == "admin" {
        if let Some(expected) = &st.cfg.admin_api_key {
            if constant_time_eq(expected, &token) {
                req.extensions_mut().insert(AuthIdentity {
                    key_id: "admin".into(),
                    scopes: vec!["admin".into()],
                });
                return next.run(req).await;
            }
        }
    }
    let row = fetch_one(
        &st.pool,
        "SELECT * FROM api_keys WHERE token_hash = ?",
        &[json!(hash_token(&token))],
    )
    .await
    .ok()
    .flatten();
    let Some(row) = row else {
        return unauthorized("invalid API key");
    };
    if !row["revoked_at"].is_null() {
        return unauthorized("API key revoked");
    }
    if let Some(exp) = row["expires_at"].as_str() {
        if exp < now_rfc3339().as_str() {
            return unauthorized("API key expired");
        }
    }
    let scopes: Vec<String> = row["scopes_json"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    if !scope_allows(&scopes, required) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"error": format!("scope '{required}' required")})),
        )
            .into_response();
    }
    req.extensions_mut().insert(AuthIdentity {
        key_id: row["id"].as_str().unwrap_or("").to_string(),
        scopes: scopes.clone(),
    });
    let pool = st.pool.clone();
    let id = row["id"].as_str().unwrap_or("").to_string();
    tokio::spawn(async move {
        let _ = crate::db::execute(
            &pool,
            "UPDATE api_keys SET last_used_at=? WHERE id=?",
            &[json!(now_rfc3339()), json!(id)],
        )
        .await;
    });
    next.run(req).await
}

fn unauthorized(msg: &str) -> Response {
    (StatusCode::UNAUTHORIZED, Json(json!({"error": msg}))).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_routes_require_run_scope() {
        // LLM proxy + ACP proxy: read-only keys must not drive
        // models/agents, including GET /v1/models.
        assert_eq!(required_scope(&Method::GET, "/v1/models"), "run");
        assert_eq!(required_scope(&Method::POST, "/v1/chat/completions"), "run");
        assert_eq!(required_scope(&Method::POST, "/acp/v1/copilot"), "run");
        assert_eq!(required_scope(&Method::GET, "/api/v1/profiles"), "read");
    }
}
