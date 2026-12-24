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

fn required_scope(method: &Method, path: &str) -> &'static str {
    if path.starts_with("/api/v1/api-keys") {
        "admin"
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
pub async fn auth_middleware(State(st): State<AppState>, req: Request, next: Next) -> Response {
    let path = req.uri().path().to_string();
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
