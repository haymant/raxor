//! ACP <-> AG-UI bridge. Wave 1: cursor helpers + run cancel; Wave 2 fills
//! in the streaming bridge (see docs/PROGRESS.md).
use crate::db::{execute, fetch_one};
use crate::routes::{err, ApiResult};
use crate::AppState;
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use raxor_core::now_rfc3339;
use serde_json::json;

/// Opaque event cursor: base64-ish `seq:<n>` (epoch reserved for retention).
pub fn make_cursor(sequence: i64) -> String {
    format!("seq:{sequence}")
}
pub fn parse_cursor(cursor: &str) -> Option<i64> {
    cursor.strip_prefix("seq:")?.parse().ok()
}

pub type AcpRegistry =
    std::sync::Arc<tokio::sync::Mutex<std::collections::HashMap<String, String>>>;

pub async fn ag_ui() -> ApiResult {
    Err(err(
        StatusCode::NOT_IMPLEMENTED,
        "AG-UI bridge lands in Wave 2",
    ))
}

pub async fn cancel_run(State(st): State<AppState>, Path(run_id): Path<String>) -> ApiResult {
    let run = fetch_one(
        &st.pool,
        "SELECT * FROM runs WHERE id = ?",
        &[json!(run_id.clone())],
    )
    .await?
    .ok_or_else(|| crate::routes::not_found("run"))?;
    if matches!(
        run["status"].as_str(),
        Some("completed" | "failed" | "cancelled")
    ) {
        return Ok(Json(run).into_response());
    }
    execute(
        &st.pool,
        "UPDATE runs SET status='cancel_requested' WHERE id=?",
        &[json!(run_id.clone())],
    )
    .await?;
    let _ = now_rfc3339();
    let row = fetch_one(
        &st.pool,
        "SELECT * FROM runs WHERE id = ?",
        &[json!(run_id)],
    )
    .await?;
    Ok(Json(row.unwrap_or(json!({}))).into_response())
}

#[cfg(test)]
mod tests {
    #[test]
    fn cursor_roundtrip() {
        assert_eq!(super::parse_cursor(&super::make_cursor(42)), Some(42));
        assert_eq!(super::parse_cursor("bogus"), None);
    }
}
