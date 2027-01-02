//! raxor-server: authoritative backend + ACP client + AG-UI bridge.
pub mod acp_executor;
pub mod acp_proxy;
pub mod auth;
pub mod autonomous;
pub mod bridge;
pub mod cli_main;
pub mod config;
pub mod dataparts;
pub mod db;
pub mod distribution;
pub mod dry_run;
pub mod dsl_api;
pub mod frontend_mcp;
pub mod handler_registry;
pub mod handoff;
pub mod llm;
pub mod llm_proxy;
pub mod llm_tools;
pub mod marketplace;
pub mod mcp_apps;
pub mod openapi;
pub mod packages;
pub mod r3;
pub use raxor_protocol as protocol;
pub mod remote;
pub mod routes;
pub mod rsi;
pub mod sandbox;
pub mod services;
pub mod slash_workflow;
pub mod telemetry;
pub mod token_lake;
pub mod vercel_sandbox;
pub mod workflows;

use axum::http::{header, HeaderValue, Method};
use axum::{
    middleware,
    routing::{delete, get, post},
    Router,
};
use config::Config;
use std::sync::Arc;
use tower_http::compression::CompressionLayer;
use tower_http::cors::{AllowOrigin, CorsLayer};

/// CORS allowlist (Wave A4): `RAXOR_SERVER_PUBLIC_ORIGIN` is a
/// comma-separated list of exact origins (e.g.
/// `https://chat.example.com,https://admin.example.com`); when set,
/// only those origins may call the API from a browser. When unset
/// (local dev), only loopback origins (localhost / 127.0.0.1 / ::1,
/// any port) are allowed — never `Any`, so a foreign website cannot
/// drive a visitor's browser against a reachable raxor-server.
pub fn parse_public_origins(raw: Option<&str>) -> Vec<String> {
    raw.unwrap_or_default()
        .split(',')
        .map(|o| o.trim().trim_end_matches('/').to_string())
        .filter(|o| !o.is_empty())
        .collect()
}

pub fn origin_allowed(origin: &str, allowlist: &[String]) -> bool {
    let origin = origin.trim_end_matches('/');
    if !allowlist.is_empty() {
        return allowlist.iter().any(|o| o == origin);
    }
    // Dev default: loopback only, any port, http or https.
    let Some((scheme, host_port)) = origin.split_once("://") else {
        return false;
    };
    if scheme != "http" && scheme != "https" {
        return false;
    }
    let host = if let Some(rest) = host_port.strip_prefix('[') {
        // [::1]:5173
        match rest.split_once(']') {
            Some((h, _)) => h,
            None => return false,
        }
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    matches!(host, "localhost" | "127.0.0.1" | "::1")
}

pub fn cors_layer(public_origin: Option<&str>) -> CorsLayer {
    let allowlist = parse_public_origins(public_origin);
    CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(move |origin: &HeaderValue, _| {
            origin
                .to_str()
                .map(|o| origin_allowed(o, &allowlist))
                .unwrap_or(false)
        }))
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PATCH,
            Method::PUT,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([
            header::AUTHORIZATION,
            header::CONTENT_TYPE,
            header::ACCEPT,
            axum::http::HeaderName::from_static("idempotency-key"),
        ])
        .max_age(std::time::Duration::from_secs(3600))
}

#[derive(Clone)]
pub struct AppState {
    pub pool: db::Db,
    pub cfg: Arc<Config>,
    /// Live ACP sessions (Wave 2): session record id -> handle.
    pub acp: crate::bridge::AcpRegistry,
    /// D4 git-status cache: key -> (fetched_at, response JSON).
    /// Short TTL; the endpoint is read-only host state, and the
    /// projection polls it, so caching bounds git subprocess churn.
    /// C2 frontend tools MCP registry (host tools + pending calls).
    pub frontend_mcp: frontend_mcp::FrontendMcpState,
    pub git_status_cache: Arc<
        std::sync::Mutex<
            std::collections::HashMap<String, (std::time::Instant, serde_json::Value)>,
        >,
    >,
    /// Workflow runs with a live in-process worker (spawn dedup;
    /// claim safety itself is transactional, see workflows.rs).
    /// run_id -> redrive-requested flag (lost-wakeup guard).
    pub workflow_workers: Arc<std::sync::Mutex<std::collections::HashMap<String, bool>>>,
    /// Transition executions with a live in-process driver; restart
    /// reconciliation (§12) only touches claims absent from this set
    /// (or left by a previous process epoch).
    pub workflow_live_claims: Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
    /// Wave R1: live ACP executor adapter registry (task lifecycle,
    /// gate wake-ups, cancellation) shared by the workflow worker
    /// and the gate-decision/cancel routes.
    pub acp_executor: acp_executor::AcpTaskExecutor,
    /// Wave R4: shared OS resource monitor (CPU-percent deltas are
    /// computed across successive samples of the same scope).
    pub resource_monitor: std::sync::Arc<telemetry::OsResourceMonitor>,
    /// RSI R6: live service supervisors by instance id. Durable
    /// lifecycle state is in service_instances; this only holds
    /// the stop handle for children of this process.
    pub services: services::ServiceRegistry,
    /// Steer v1: live direct-LLM runs by conversation id ->
    /// (run_id, inbox). Only the LLM chat leg registers; ACP /
    /// workflow conversations have no entry and steer is refused
    /// with a queue note.
    pub llm_steer:
        Arc<std::sync::Mutex<std::collections::HashMap<String, (String, llm_tools::SteerInbox)>>>,
}

pub async fn build_state(mut cfg: Config) -> anyhow::Result<AppState> {
    std::fs::create_dir_all(&cfg.lake_dir)?;
    cfg.lake_dir = Config::absolutize(&cfg.lake_dir);
    let pool = db::connect(&cfg).await?;
    db::migrate(&pool, &cfg).await?;
    let state = AppState {
        pool,
        cfg: Arc::new(cfg),
        acp: crate::bridge::AcpRegistry::default(),
        frontend_mcp: frontend_mcp::FrontendMcpState::default(),
        git_status_cache: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        workflow_workers: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        workflow_live_claims: Arc::new(std::sync::Mutex::new(std::collections::HashSet::new())),
        acp_executor: acp_executor::AcpTaskExecutor::new(),
        resource_monitor: std::sync::Arc::new(telemetry::OsResourceMonitor::new()),
        services: services::new_registry(),
        llm_steer: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
    };
    if state.cfg.serverless {
        // Serverless (docs/SERVERLESS.md): many instances share
        // Postgres; cold start must NOT reconcile other
        // instances' live runs/services, and there is no durable
        // local handler repo. Durable state is Postgres only;
        // registries materialize from git pins into DB.
        tracing::info!("serverless mode: skipping local reconcile/registry");
    } else {
        // RSI R6: children are not adopted across server restarts.
        services::reconcile_on_startup(&state).await;
        // Chat runs orphaned by the restart settle as failed with a
        // terminal event, instead of reattach live-tailing forever.
        bridge::reconcile_orphaned_chat_runs(&state).await;
        // Local handler registry (lake/handlers-repo): init/seed on
        // first start, register from existing HEAD afterwards.
        if let Err(e) = handler_registry::ensure_local_registry(&state).await {
            tracing::warn!("local handler registry init failed: {e}");
        }
        // Fresh-lake sole execution: RAXOR_HANDLER_REPOS local /
        // file:// / remote handler repos auto-register (pending
        // unless RAXOR_AUTO_CONFIRM_HANDLERS=1).
        if let Err(e) = handler_registry::ensure_configured_handler_repos(&state).await {
            tracing::warn!("configured handler repos init failed: {e}");
        }
    }
    Ok(state)
}

pub fn router(state: AppState) -> Router {
    let cors = cors_layer(state.cfg.public_origin.as_deref());
    // OpenAI-compatible LLM proxy routes (same --proxy
    // gateway): local model server under /v1/* so one tunnel
    // serves ACP agents + local models (docs/ACP-PROXY.md).
    // Separate router so the raised body limit (audio/image
    // uploads) applies only here; the handler additionally
    // enforces RAXOR_LLM_PROXY_MAX_BODY_BYTES.
    let llm_proxy_routes = Router::new()
        .route("/v1/models", get(llm_proxy::models))
        .route("/v1/models/{*id}", get(llm_proxy::model_detail))
        .route("/v1/chat/completions", post(llm_proxy::chat_completions))
        .route("/v1/completions", post(llm_proxy::completions))
        .route("/v1/decisions", post(llm_proxy::decisions))
        .route("/v1/rerank", post(llm_proxy::rerank))
        .route("/v1/embeddings", post(llm_proxy::embeddings))
        .route("/v1/audio/speech", post(llm_proxy::audio_speech))
        .route("/v1/audio/generate", post(llm_proxy::audio_generate))
        .route(
            "/v1/audio/transcriptions",
            post(llm_proxy::audio_transcriptions),
        )
        .route(
            "/v1/audio/translations",
            post(llm_proxy::audio_translations),
        )
        .route(
            "/v1/images/generations",
            post(llm_proxy::images_generations),
        )
        .route("/v1/images/edits", post(llm_proxy::images_edits))
        .route("/v1/images/variations", post(llm_proxy::images_variations))
        .route("/v1/videos", post(llm_proxy::videos))
        .route(
            "/v1/videos/generations",
            post(llm_proxy::videos_generations),
        )
        .route(
            "/v1/videos/{id}",
            get(llm_proxy::video_detail).delete(llm_proxy::video_delete),
        )
        .route("/v1/videos/{id}/content", get(llm_proxy::video_content))
        .layer(axum::extract::DefaultBodyLimit::max(
            llm_proxy::MAX_MEDIA_BODY_BYTES,
        ));
    Router::new()
        .merge(llm_proxy_routes)
        .route("/ag-ui", post(bridge::ag_ui))
        // ACP proxy mode: other apps reach registered ACP
        // agents over HTTP JSON-RPC + SSE (docs/ACP-PROXY.md).
        .route("/acp/v1/agents", get(acp_proxy::acp_discovery))
        .route(
            "/acp/v1/{agent_id}",
            post(acp_proxy::acp_proxy).delete(acp_proxy::acp_proxy_close),
        )
        .route(
            "/acp/v1/{agent_id}/respond",
            post(acp_proxy::acp_proxy_respond),
        )
        .route("/internal/continue", post(bridge::internal_continue))
        // C2 frontend-tools MCP bridge: subprocess endpoints are
        // token-authenticated in-handler (auth middleware exempts
        // them); browser polling/result use normal API auth.
        .route("/api/v1/frontend-mcp/tools", post(frontend_mcp::mcp_tools))
        .route("/api/v1/frontend-mcp/call", post(frontend_mcp::mcp_call))
        .route(
            "/api/v1/conversations/{id}/frontend-tool-calls",
            get(frontend_mcp::list_pending_calls),
        )
        .route(
            "/api/v1/frontend-tool-calls/{id}/result",
            post(frontend_mcp::post_call_result),
        )
        .route(
            "/api/v1/mcp-apps",
            get(mcp_apps::list_apps).post(mcp_apps::create_app),
        )
        .route("/api/v1/mcp-apps/discover", post(mcp_apps::discover_apps))
        .route(
            "/api/v1/mcp-apps/{id}",
            axum::routing::patch(mcp_apps::update_app).delete(mcp_apps::delete_app),
        )
        .route("/api/v1/mcp-apps/{id}/confirm", post(mcp_apps::confirm_app))
        // Distribution setup (docs/DISTRIBUTION.md): unified
        // skills/handlers/MCP/workflows registry, import
        // preview/apply with conflict parking + resolution.
        .route("/api/v1/distribution", get(distribution::get_registry))
        .route("/api/v1/distribution/preview", post(distribution::preview))
        .route("/api/v1/distribution/apply", post(distribution::apply))
        .route(
            "/api/v1/distribution/entries/action",
            post(distribution::entry_action_api),
        )
        .route("/api/v1/distribution/sync", post(distribution::sync_api))
        .route("/api/v1/mcp-apps/{id}/ui", get(mcp_apps::app_ui))
        .route(
            "/api/v1/mcp-apps/{id}/tools/call",
            post(mcp_apps::app_tool_call),
        )
        .route("/api/v1/health", get(routes::health))
        .route("/api/v1/server-info", get(routes::server_info))
        .route(
            "/api/v1/background-processes",
            get(routes::list_background_processes),
        )
        .route(
            "/api/v1/background-processes/{pid}/kill",
            axum::routing::post(routes::kill_background_process),
        )
        .route("/api/v1/sandbox/status", get(sandbox::sandbox_status))
        // RSI R6 service workflows (docs/SERVICE-WORKFLOWS.md):
        // long-running instances, lifecycle/health/logs/ports,
        // local-only artifact preview. Static segments first.
        .route(
            "/api/v1/services",
            get(services::list_services).post(services::create_service),
        )
        .route(
            "/api/v1/services/{id}",
            get(services::get_service).delete(services::delete_service),
        )
        .route("/api/v1/services/{id}/start", post(services::start_service))
        .route("/api/v1/services/{id}/stop", post(services::stop_service))
        .route(
            "/api/v1/services/{id}/restart",
            post(services::restart_service),
        )
        .route("/api/v1/services/{id}/logs", get(services::service_logs))
        .route(
            "/api/v1/services/{id}/health",
            get(services::service_health),
        )
        .route("/api/v1/services/{id}/ports", get(services::service_ports))
        .route(
            "/api/v1/services/{id}/events",
            get(services::service_events),
        )
        .route(
            "/api/v1/services/{id}/artifacts",
            get(services::service_artifacts),
        )
        .route(
            "/api/v1/services/{id}/preview",
            get(services::service_preview_index),
        )
        .route(
            "/api/v1/services/{id}/preview/",
            get(services::service_preview_index),
        )
        .route(
            "/api/v1/services/{id}/preview/{*path}",
            get(services::service_preview),
        )
        // RSI R5 packages (docs/PACKAGES.md): signed bundles,
        // install = grant review. Static segments before {id}.
        .route(
            "/api/v1/packages/signing-key",
            get(packages::get_signing_key),
        )
        .route(
            "/api/v1/packages/signing-key/generate",
            post(packages::generate_signing_key),
        )
        .route("/api/v1/packages/export", post(packages::export_package))
        .route("/api/v1/packages/preview", post(packages::preview_package))
        .route("/api/v1/packages/install", post(packages::install_package))
        .route("/api/v1/packages", get(packages::list_packages))
        .route(
            "/api/v1/packages/{id}",
            get(packages::get_package).delete(packages::remove_package),
        )
        .route(
            "/api/v1/packages/{id}/update",
            post(packages::update_package),
        )
        .route(
            "/api/v1/packages/{id}/export",
            get(packages::export_installed_package),
        )
        // RSI R7 federated marketplace (docs/MARKETPLACE.md):
        // discovery over git/file/http index sources; install
        // hands off to the R5 grant review, never auto-installs.
        .route(
            "/api/v1/marketplace/sources",
            get(marketplace::list_sources).post(marketplace::create_source),
        )
        .route(
            "/api/v1/marketplace/sources/{id}",
            delete(marketplace::delete_source).patch(marketplace::patch_source),
        )
        .route(
            "/api/v1/marketplace/sources/{id}/refresh",
            post(marketplace::refresh_one_source),
        )
        .route(
            "/api/v1/marketplace/refresh",
            post(marketplace::refresh_all_sources),
        )
        .route(
            "/api/v1/marketplace/entries",
            get(marketplace::list_entries),
        )
        .route(
            "/api/v1/marketplace/entries/{id}",
            get(marketplace::get_entry),
        )
        .route(
            "/api/v1/marketplace/entries/{id}/preview",
            post(marketplace::preview_entry),
        )
        // WORKFLOW-ADR Slice 1: executable templates/runs (404 when
        // RAXOR_WORKFLOWS=0). Registered before the generic
        // {entity} routes so static segments win.
        .route("/api/v1/workflow-handlers", get(workflows::list_handlers))
        // RSI Wave 2 DSL editor: server-side lint/compile +
        // decompile (docs/RSI-PLAN.md §4). Static segments, no
        // conflict with /api/v1/workflows/{id} below.
        .route("/api/v1/workflows/dsl/check", post(dsl_api::check_dsl))
        .route(
            "/api/v1/workflows/dsl/decompile",
            post(dsl_api::decompile_dsl),
        )
        .route("/api/v1/workflows/dsl/publish", post(dsl_api::publish_dsl))
        // RSI Wave 4 typed token lake (docs/RSI-PLAN.md §5).
        .route("/api/v1/token-lake/colors", get(token_lake::list_colors))
        .route(
            "/api/v1/token-lake/tokens",
            get(token_lake::list_tokens).post(token_lake::create_token),
        )
        .route("/api/v1/token-lake/tokens/{id}", get(token_lake::get_token))
        .route(
            "/api/v1/token-lake/tokens/{id}/lineage",
            get(token_lake::token_lineage),
        )
        .route("/api/v1/token-lake/export", post(token_lake::export_tokens))
        // HITL handoff (docs/HITL-HANDOFF.md): export a task
        // packet to an external agent, import + validate its
        // result, ingest only on owner accept.
        .route(
            "/api/v1/handoffs",
            get(handoff::list_handoffs_api).post(handoff::create_handoff_api),
        )
        .route("/api/v1/handoffs/{id}", get(handoff::get_handoff_api))
        .route(
            "/api/v1/handoffs/{id}/export.{format}",
            get(handoff::export_handoff_api),
        )
        .route(
            "/api/v1/handoffs/{id}/result",
            post(handoff::submit_result_api),
        )
        .route(
            "/api/v1/handoffs/{id}/accept",
            post(handoff::accept_handoff_api),
        )
        .route(
            "/api/v1/handoffs/{id}/reject",
            post(handoff::reject_handoff_api),
        )
        // Git handler registry (docs/HANDLER-REGISTRY.md).
        .route(
            "/api/v1/handler-repos",
            get(handler_registry::list_repos).post(handler_registry::create_repo),
        )
        .route(
            "/api/v1/handler-repos/drafts",
            post(handler_registry::create_draft_default),
        )
        .route(
            "/api/v1/handler-repos/{id}",
            get(handler_registry::get_repo).delete(handler_registry::delete_repo),
        )
        .route(
            "/api/v1/handler-repos/{id}/sync",
            post(handler_registry::sync_repo),
        )
        .route(
            "/api/v1/handler-repos/{id}/confirm",
            post(handler_registry::confirm_repo),
        )
        .route(
            "/api/v1/handler-repos/{id}/discard-pending",
            post(handler_registry::discard_pending),
        )
        .route(
            "/api/v1/handler-repos/{id}/handlers",
            get(handler_registry::list_repo_handlers),
        )
        .route(
            "/api/v1/handler-repos/{id}/handlers/{key}",
            get(handler_registry::get_repo_handler),
        )
        .route(
            "/api/v1/handler-repos/{id}/drafts",
            post(handler_registry::create_draft),
        )
        .route(
            "/api/v1/handler-repos/{id}/remote",
            post(handler_registry::set_remote),
        )
        .route(
            "/api/v1/handler-repos/{id}/push",
            post(handler_registry::push_repo),
        )
        .route(
            "/api/v1/handler-repos/{id}/commit",
            post(handler_registry::commit_local),
        )
        .route(
            "/api/v1/handler-repos/{id}/merge",
            post(handler_registry::merge_repo),
        )
        .route(
            "/api/v1/handler-repos/{id}/merge/resolve",
            post(handler_registry::resolve_merge),
        )
        .route(
            "/api/v1/handler-repos/{id}/merge/abort",
            post(handler_registry::abort_merge),
        )
        .route(
            "/api/v1/workflow-templates",
            get(workflows::list_templates).post(workflows::create_template),
        )
        .route(
            "/api/v1/workflow-templates/{id}",
            get(workflows::get_template).patch(workflows::patch_template),
        )
        .route(
            "/api/v1/workflow-templates/analyze",
            post(workflows::analyze_template),
        )
        .route(
            "/api/v1/workflow-templates/{id}/analysis",
            get(workflows::template_analysis),
        )
        .route(
            "/api/v1/workflow-templates/{id}/export",
            get(workflows::export_template),
        )
        .route(
            "/api/v1/workflow-templates/import",
            post(workflows::import_template),
        )
        .route(
            "/api/v1/workflow-templates/{id}/revisions",
            post(workflows::create_revision),
        )
        .route(
            "/api/v1/workflow-templates/{id}/revisions/{revision_id}/publish",
            post(workflows::publish_revision),
        )
        .route(
            "/api/v1/workflow-proposals",
            get(workflows::list_proposals).post(workflows::propose_workflow),
        )
        .route(
            "/api/v1/workflow-proposals/{id}",
            get(workflows::get_proposal),
        )
        .route(
            "/api/v1/workflow-proposals/{id}/revise",
            post(workflows::revise_proposal),
        )
        .route(
            "/api/v1/workflow-proposals/{id}/publish",
            post(workflows::publish_proposal),
        )
        .route(
            "/api/v1/workflow-proposals/{id}/dry-run",
            post(dry_run::dry_run_proposal),
        )
        .route(
            "/api/v1/workflow-proposals/{id}/autonomous-convert",
            post(autonomous::autonomous_convert),
        )
        // RSI R3: enhancement, pattern mining, outcome feedback,
        // script-handler adaptation (docs/WORKFLOW-R3.md).
        .route(
            "/api/v1/workflow-templates/{id}/enhance",
            post(r3::enhance_template),
        )
        .route(
            "/api/v1/workflow-patterns/mine",
            post(r3::mine_patterns_endpoint),
        )
        .route("/api/v1/workflow-patterns", get(r3::list_patterns))
        .route(
            "/api/v1/workflow-patterns/{id}/dismiss",
            post(r3::dismiss_pattern),
        )
        .route(
            "/api/v1/workflow-patterns/{id}/propose",
            post(r3::propose_pattern),
        )
        .route(
            "/api/v1/workflow-outcome-signals/collect",
            post(r3::collect_signals),
        )
        .route("/api/v1/workflow-outcome-signals", get(r3::list_signals))
        .route(
            "/api/v1/workflow-outcome-signals/{id}/acknowledge",
            post(r3::acknowledge_signal),
        )
        .route(
            "/api/v1/workflow-outcome-signals/{id}/resolve",
            post(r3::resolve_signal),
        )
        .route(
            "/api/v1/script-handler-adaptations",
            get(r3::list_adaptations).post(r3::create_adaptation),
        )
        .route(
            "/api/v1/script-handler-adaptations/{id}",
            get(r3::get_adaptation),
        )
        .route(
            "/api/v1/script-handler-adaptations/{id}/test",
            post(r3::test_adaptation),
        )
        .route(
            "/api/v1/script-handler-adaptations/{id}/commit-pin",
            post(r3::commit_pin_adaptation),
        )
        .route(
            "/api/v1/workflow-autonomous-conversions",
            get(autonomous::list_autonomous),
        )
        .route(
            "/api/v1/workflow-autonomous-conversions/{id}",
            get(autonomous::get_autonomous),
        )
        .route(
            "/api/v1/workflow-templates/{id}/dry-run",
            post(dry_run::dry_run_template),
        )
        .route(
            "/api/v1/workflow-dry-runs",
            get(dry_run::list_dry_runs).post(dry_run::create_dry_run),
        )
        .route("/api/v1/workflow-dry-runs/{id}", get(dry_run::get_dry_run))
        .route(
            "/api/v1/workflow-dry-runs/{id}/sandbox",
            delete(dry_run::delete_dry_sandbox),
        )
        .route(
            "/api/v1/workflow-runs",
            get(workflows::list_runs).post(workflows::create_run),
        )
        .route("/api/v1/workflow-runs/{id}", get(workflows::get_run))
        .route(
            "/api/v1/workflow-runs/{id}/export",
            get(workflows::export_run),
        )
        .route("/api/v1/workflow-runs/import", post(workflows::import_run))
        .route(
            "/api/v1/workflow-runs/{id}/events",
            get(workflows::run_events_sse),
        )
        .route(
            "/api/v1/workflow-runs/{id}/cancel",
            post(workflows::cancel_run),
        )
        .route(
            "/api/v1/workflow-runs/{id}/admission/{decision_id}/override",
            post(workflows::override_admission),
        )
        .route(
            "/api/v1/workflow-runs/{id}/executions/{execution_id}/resolve",
            post(workflows::resolve_execution),
        )
        .route(
            "/api/v1/profiles/{id}/run-workflow",
            post(workflows::run_profile_workflow),
        )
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
        .route("/api/v1/runs/{id}", get(bridge::get_run))
        .route("/api/v1/runs/{id}/cancel", post(bridge::cancel_run))
        .route(
            "/api/v1/conversations/{id}/steer",
            post(bridge::steer_conversation),
        )
        .route(
            "/api/v1/conversations/{id}/parallel",
            post(bridge::parallel_conversation),
        )
        .route(
            "/api/v1/conversations/{id}/dispatch",
            post(bridge::dispatch_conversation),
        )
        .route(
            "/api/v1/conversations/{id}/messages",
            get(routes::conversation_messages),
        )
        .route(
            "/api/v1/conversations/{id}/messages/{message_id}/parts",
            get(routes::conversation_message_parts),
        )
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
        .route("/api/v1/usage-events", get(routes::list_usage_events))
        .route(
            "/api/v1/resource-monitor",
            get(telemetry::resource_monitor_sample),
        )
        // Direct LLM executor (docs/LLM-PROVIDERS.md): standalone
        // OpenAI-compatible servers only, no embedded GGUF. The
        // old /local-model/preflight GGUF endpoint is removed.
        .route("/api/v1/llm-providers/presets", get(llm::list_presets))
        .route("/api/v1/llm-providers/health", post(llm::health))
        .route(
            "/api/v1/usage-records",
            get(telemetry::list_usage_records).post(telemetry::post_usage_record),
        )
        .route(
            "/api/v1/task-metrics",
            get(telemetry::list_task_metrics).post(telemetry::post_task_metric),
        )
        .route(
            "/api/v1/routing-policy",
            get(telemetry::get_routing_policy).put(telemetry::put_routing_policy),
        )
        .route(
            "/api/v1/routing-policy/resolve",
            post(telemetry::resolve_routing),
        )
        .route(
            "/api/v1/routing-policy/actions",
            post(telemetry::routing_policy_action),
        )
        .route(
            "/api/v1/conversations/{id}/usage",
            get(routes::conversation_usage),
        )
        .route("/api/v1/runs/{id}/usage", get(routes::run_usage))
        .route(
            "/api/v1/saved-prompts",
            get(routes::list_saved_prompts).post(routes::create_saved_prompt),
        )
        .route(
            "/api/v1/saved-prompts/{id}",
            get(routes::get_saved_prompt)
                .patch(routes::patch_saved_prompt)
                .delete(routes::delete_saved_prompt),
        )
        .route(
            "/api/v1/workflows/{id}/snapshot",
            get(routes::workflow_snapshot),
        )
        .route(
            "/api/v1/workflow-effects",
            get(routes::list_effects).post(routes::create_effect),
        )
        .route(
            "/api/v1/workflow-effects/{id}/resolve",
            post(routes::resolve_effect),
        )
        .route(
            "/api/v1/workflow-effects/{id}/resolutions",
            get(routes::list_effect_resolutions),
        )
        .route(
            "/api/v1/workflow-leases",
            get(routes::list_leases).post(routes::create_lease),
        )
        .route(
            "/api/v1/workflow-leases/{id}/release",
            post(routes::release_lease),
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
            "/api/v1/workspaces/{id}/git-status",
            get(routes::workspace_git_status),
        )
        .route("/api/v1/workspaces/{id}/tree", get(routes::workspace_tree))
        .route(
            "/api/v1/workspaces/{id}/file",
            get(routes::workspace_file_read).put(routes::workspace_file_write),
        )
        .route(
            "/api/v1/workspaces/{id}/file/raw",
            get(routes::workspace_file_raw),
        )
        .route(
            "/api/v1/workspaces/{id}/git-detail",
            get(routes::workspace_git_detail),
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
            "/api/v1/artifacts/{id}/entries",
            get(routes::artifact_entries),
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
        // Gzip JSON history/list payloads (long-chat reload);
        // tower-http's default predicate skips SSE streams.
        .layer(CompressionLayer::new().gzip(true))
        .layer(cors)
        .with_state(state)
        // Container/PaaS parity: serve the built UI same-origin
        // when RAXOR_UI_DIR points at it (Dockerfile sets
        // /app/ui), so Android/web clients connect to one URL.
        // Added after auth layer: UI shell is public, API stays
        // authenticated, unknown API paths still 404 as JSON.
        .fallback(ui_fallback)
}

// Embedded web UI (build.rs): non-empty when apps/raxor-ui/dist
// existed at build time, so `raxor --proxy` is one command for
// UI + API + proxy. $RAXOR_UI_DIR overrides at runtime (Docker).
include!(concat!(env!("OUT_DIR"), "/embedded_ui.rs"));

pub fn embedded_ui_len() -> usize {
    EMBEDDED_UI.len()
}

async fn ui_fallback(
    axum::extract::OriginalUri(uri): axum::extract::OriginalUri,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let path = uri.path();
    if path.starts_with("/api/")
        || path == "/ag-ui"
        || path.starts_with("/internal/")
        || path.starts_with("/v1/")
        || path.starts_with("/acp/")
    {
        return (
            axum::http::StatusCode::NOT_FOUND,
            axum::Json(serde_json::json!({"error": "not found"})),
        )
            .into_response();
    }
    let rel = path.trim_start_matches('/');
    let rel = if rel.is_empty() { "index.html" } else { rel };
    // Runtime override first (Docker/PaaS mount a fresher UI).
    if let Some(dir) = std::env::var_os("RAXOR_UI_DIR") {
        let dir = std::path::PathBuf::from(dir);
        let candidate = dir.join(rel);
        // Containment: no escaping the UI dir; SPA fallback.
        let file = match candidate.canonicalize() {
            Ok(c)
                if c.starts_with(dir.canonicalize().unwrap_or_else(|_| dir.clone()))
                    && c.is_file() =>
            {
                c
            }
            _ => dir.join("index.html"),
        };
        if let Ok(bytes) = tokio::fs::read(&file).await {
            let mime = ui_mime(file.extension().and_then(|e| e.to_str()));
            return ([(axum::http::header::CONTENT_TYPE, mime)], bytes).into_response();
        }
        // Fall through to embedded UI when the dir is stale/empty.
    }
    let found = EMBEDDED_UI
        .iter()
        .find(|(p, _, _)| *p == rel)
        .or_else(|| EMBEDDED_UI.iter().find(|(p, _, _)| *p == "index.html"));
    match found {
        Some((_, mime, bytes)) => (
            [(axum::http::header::CONTENT_TYPE, *mime)],
            *bytes,
        )
            .into_response(),
        None => (
            axum::http::StatusCode::NOT_FOUND,
            axum::Json(serde_json::json!({
                "error": "ui not built: run `pnpm --filter @raxor/ui-app build`                           then rebuild raxor, or set RAXOR_UI_DIR"
            })),
        )
            .into_response(),
    }
}

fn ui_mime(ext: Option<&str>) -> &'static str {
    match ext {
        Some("html") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "text/javascript",
        Some("css") => "text/css",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("avif") => "image/avif",
        Some("ico") => "image/x-icon",
        Some("json" | "map") => "application/json",
        Some("webmanifest") => "application/manifest+json",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("ttf") => "font/ttf",
        Some("txt") => "text/plain; charset=utf-8",
        Some("wasm") => "application/wasm",
        _ => "application/octet-stream",
    }
}

pub async fn serve(cfg: Config) -> anyhow::Result<()> {
    let bind = cfg.bind.clone();
    let state = build_state(cfg).await?;
    spawn_maintenance(state.clone());
    workflows::resume_workflow_runs(&state).await;
    let app = router(state);
    let listener = tokio::net::TcpListener::bind(&bind).await?;
    tracing::info!(
        "raxor listening on {bind} (UI: {})",
        if std::env::var_os("RAXOR_UI_DIR").is_some() {
            "RAXOR_UI_DIR"
        } else if EMBEDDED_UI.is_empty() {
            "not embedded — API only, build UI + rebuild or set RAXOR_UI_DIR"
        } else {
            "embedded, same-origin"
        }
    );
    // ConnectInfo lets the R6 artifact preview enforce its
    // loopback-peer (local-only) rule.
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await?;
    Ok(())
}

/// In-process deterministic worker: expire pending approvals past deadline.
/// (Local in-process only; hosted stateless world deferred, E6 2026-12-24.)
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
