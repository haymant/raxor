//! raxor-server: authoritative backend + ACP client + AG-UI bridge.
pub mod auth;
pub mod bridge;
pub mod config;
pub mod db;
pub mod openapi;
pub use raxor_protocol as protocol;
pub mod remote;
pub mod routes;

use axum::{
    middleware,
    routing::{delete, get, post},
    Router,
};
use config::Config;
use std::sync::Arc;
use tower_http::cors::{Any, CorsLayer};

#[derive(Clone)]
pub struct AppState {
    pub pool: db::Db,
    pub cfg: Arc<Config>,
    /// Live ACP sessions (Wave 2): session record id -> handle.
    pub acp: crate::bridge::AcpRegistry,
}

pub async fn build_state(mut cfg: Config) -> anyhow::Result<AppState> {
    std::fs::create_dir_all(&cfg.lake_dir)?;
    cfg.lake_dir = Config::absolutize(&cfg.lake_dir);
    let pool = db::connect(&cfg).await?;
    db::migrate(&pool, &cfg).await?;
    Ok(AppState {
        pool,
        cfg: Arc::new(cfg),
        acp: crate::bridge::AcpRegistry::default(),
    })
}

pub fn router(state: AppState) -> Router {
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any);
    Router::new()
        .route("/ag-ui", post(bridge::ag_ui))
        .route("/api/v1/health", get(routes::health))
        .route("/api/v1/readiness", get(routes::readiness))
        .route("/api/v1/openapi.json", get(routes::openapi))
        .route(
            "/api/v1/{entity}",
            get(routes::list_entity).post(routes::create_entity),
        )
        .route(
            "/api/v1/{entity}/{id}",
            get(routes::get_entity).patch(routes::patch_entity),
        )
        .route(
            "/api/v1/{entity}/{id}/{action}",
            post(routes::archive_restore),
        )
        .route(
            "/api/v1/conversations/{id}/sessions",
            get(routes::list_sessions).post(routes::create_session),
        )
        .route(
            "/api/v1/profiles/{id}/revisions",
            get(routes::profile_revisions),
        )
        .route("/api/v1/runs/{id}/cancel", post(bridge::cancel_run))
        .route(
            "/api/v1/conversations/{id}/acp-session",
            post(bridge::acp_session_state),
        )
        .route(
            "/api/v1/conversations/{id}/acp-mode",
            post(bridge::acp_set_mode),
        )
        .route(
            "/api/v1/conversations/{id}/acp-config",
            post(bridge::acp_set_config),
        )
        .route("/api/v1/runs/{id}/events", get(routes::run_events))
        .route(
            "/api/v1/workflows/{id}/snapshot",
            get(routes::workflow_snapshot),
        )
        .route(
            "/api/v1/approvals/{id}/decision",
            post(routes::approval_decision),
        )
        .route(
            "/api/v1/elicitations/{id}/answer",
            post(routes::elicitation_answer),
        )
        .route(
            "/api/v1/workspaces/{id}/worktrees",
            post(routes::create_worktree),
        )
        .route(
            "/api/v1/workspaces/{id}/files",
            get(routes::workspace_files),
        )
        .route(
            "/api/v1/messages/{id}/feedback",
            post(routes::message_feedback),
        )
        .route(
            "/api/v1/artifacts",
            get(routes::list_artifacts).post(routes::upload_artifact),
        )
        .route(
            "/api/v1/artifacts/{id}",
            get(routes::get_artifact)
                .patch(routes::patch_artifact)
                .delete(routes::delete_artifact),
        )
        .route(
            "/api/v1/artifacts/{id}/download",
            get(routes::download_artifact),
        )
        .route(
            "/api/v1/api-keys",
            get(routes::list_api_keys).post(routes::create_api_key),
        )
        .route("/api/v1/api-keys/{id}", delete(routes::delete_api_key))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth::auth_middleware,
        ))
        .layer(cors)
        .with_state(state)
}

pub async fn serve(cfg: Config) -> anyhow::Result<()> {
    let bind = cfg.bind.clone();
    let state = build_state(cfg).await?;
    spawn_maintenance(state.clone());
    let app = router(state);
    let listener = tokio::net::TcpListener::bind(&bind).await?;
    tracing::info!("raxor-server listening on {bind}");
    axum::serve(listener, app).await?;
    Ok(())
}

/// In-process deterministic worker: expire pending approvals past deadline.
/// (Hosted deployments run the same deterministic step statelessly.)
pub fn spawn_maintenance(state: AppState) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(30));
        loop {
            tick.tick().await;
            let now = raxor_core::now_rfc3339();
            let _ = db::execute(
                &state.pool,
                "UPDATE approvals SET status='expired' WHERE status='pending' \
                 AND expires_at IS NOT NULL AND expires_at < ?",
                &[serde_json::json!(now)],
            )
            .await;
        }
    });
}
