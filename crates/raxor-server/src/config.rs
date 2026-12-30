use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct Config {
    pub database_url: String,
    pub lake_dir: PathBuf,
    pub admin_api_key: Option<String>,
    pub bootstrap_keys_env: Option<String>,
    pub public_origin: Option<String>,
    pub bind: String,
    pub fake_agent_bin: String,
    pub acp_tunnel_token: Option<String>,
    pub remote_acp_url: Option<String>,
    pub max_artifact_bytes: usize,
    /// WORKFLOW-ADR Wave R6: executable workflows are on by
    /// default (Pilot passed); the flag remains as a kill switch
    /// (`RAXOR_WORKFLOWS=0`). Off: template/run endpoints 404 and
    /// the UI hides Run/Create workflow; projection stays.
    pub workflows_enabled: bool,
    /// Wave R4 (§11.2): resource sampling interval, clamped to
    /// 1–5s (`RAXOR_RESOURCE_SAMPLE_INTERVAL_MS`, default 2000).
    pub resource_sample_interval_ms: u64,
    /// Wave R5: operator-declared admission capacity overrides.
    /// `None` = measure host telemetry; unknown stays unknown.
    pub admission_memory_bytes: Option<u64>,
    pub admission_vram_bytes: Option<u64>,
    /// Wave R5: admit declared-resource work when telemetry is
    /// unknown/stale instead of requiring a user decision.
    pub admission_allow_unknown: bool,
    /// Deprecated (direct LLM executor): formerly the GGUF
    /// local-model preflight safety margin. The preflight endpoint
    /// is removed — local models run in standalone OpenAI-compatible
    /// servers (docs/LLM-PROVIDERS.md) — and this field is retained
    /// only so existing config construction keeps compiling. It is
    /// not read anywhere.
    pub local_model_margin_bytes: u64,
    /// RSI R4: sandboxed executor policy (`RAXOR_SANDBOX_*`,
    /// docs/SANDBOX.md). Default backend `none` is the explicit
    /// current behaviour; `auto`/explicit backends fail closed
    /// when unavailable.
    pub sandbox: crate::sandbox::SandboxPolicy,
    /// Serverless parity (docs/SERVERLESS.md): Postgres-backed,
    /// no durable local filesystem assumptions, PORT bind.
    pub serverless: bool,
}

impl Config {
    pub fn from_env() -> Self {
        let serverless_env = std::env::var("RAXOR_SERVERLESS")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        let lake_dir = std::env::var("RAXOR_LAKE_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| {
                if serverless_env {
                    PathBuf::from("/tmp/raxor-lake")
                } else {
                    PathBuf::from(".raxor-lake")
                }
            });
        // Marketplace Postgres (Supabase/Neon) injects
        // POSTGRES_URL; accept both.
        // Postgres is the default DB for container/serverless
        // deployments (docs/DOCKER.md): compose provides the
        // `postgres` service, PaaS/marketplace injects
        // DATABASE_URL/POSTGRES_URL. SQLite remains the
        // zero-config local-dev default only.
        let container_env = std::env::var("RAXOR_CONTAINER")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        let database_url = std::env::var("DATABASE_URL")
            .or_else(|_| std::env::var("POSTGRES_URL"))
            .unwrap_or_else(|_| {
                if serverless_env || container_env {
                    "postgres://raxor:raxor@postgres:5432/raxor".into()
                } else {
                    format!("sqlite://{}/raxor.db", lake_dir.display())
                }
            });
        Self {
            database_url,
            lake_dir,
            admin_api_key: std::env::var("RAXOR_ADMIN_API_KEY")
                .ok()
                .filter(|s| !s.is_empty()),
            bootstrap_keys_env: std::env::var("RAXOR_API_KEYS")
                .ok()
                .filter(|s| !s.is_empty()),
            public_origin: std::env::var("RAXOR_SERVER_PUBLIC_ORIGIN").ok(),
            bind: std::env::var("RAXOR_BIND").unwrap_or_else(|_| {
                std::env::var("PORT")
                    .map(|p| format!("0.0.0.0:{p}"))
                    .unwrap_or_else(|_| "127.0.0.1:8787".into())
            }),
            fake_agent_bin: std::env::var("RAXOR_FAKE_AGENT_BIN")
                .unwrap_or_else(|_| "raxor-fake-agent".into()),
            acp_tunnel_token: std::env::var("ACP_TUNNEL_TOKEN")
                .ok()
                .filter(|s| !s.is_empty()),
            remote_acp_url: std::env::var("RAXOR_REMOTE_ACP_URL")
                .ok()
                .filter(|s| !s.is_empty()),
            max_artifact_bytes: std::env::var("RAXOR_MAX_ARTIFACT_BYTES")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(100 * 1024 * 1024),
            workflows_enabled: parse_workflows_env(
                std::env::var("RAXOR_WORKFLOWS").ok().as_deref(),
            ),
            resource_sample_interval_ms: raxor_execution::resource::SamplingConfig::clamped(
                std::env::var("RAXOR_RESOURCE_SAMPLE_INTERVAL_MS")
                    .ok()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(raxor_execution::resource::DEFAULT_SAMPLE_INTERVAL_MS),
                raxor_execution::resource::MAX_RAW_SAMPLES_PER_TASK,
            )
            .interval_ms,
            admission_memory_bytes: std::env::var("RAXOR_ADMISSION_MEMORY_BYTES")
                .ok()
                .and_then(|v| v.parse().ok()),
            admission_vram_bytes: std::env::var("RAXOR_ADMISSION_VRAM_BYTES")
                .ok()
                .and_then(|v| v.parse().ok()),
            admission_allow_unknown: std::env::var("RAXOR_ADMISSION_ALLOW_UNKNOWN")
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false),
            local_model_margin_bytes: std::env::var("RAXOR_LOCAL_MODEL_MARGIN_BYTES")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(raxor_execution::local_model::DEFAULT_FIT_MARGIN_BYTES),
            sandbox: crate::sandbox::SandboxPolicy::from_env(),
            serverless: std::env::var("RAXOR_SERVERLESS")
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false),
        }
    }
    /// ACP requires absolute cwd; never hand an agent a relative path.
    pub fn absolutize(path: &std::path::Path) -> PathBuf {
        let abs = if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("/"))
                .join(path)
        };
        std::fs::canonicalize(&abs).unwrap_or(abs)
    }
    pub fn is_postgres(&self) -> bool {
        self.database_url.starts_with("postgres://")
            || self.database_url.starts_with("postgresql://")
    }
}

/// `RAXOR_WORKFLOWS` parsing (Wave R6): on by default; only an
/// explicit off value (`0`/`false`/`no`/`off`) disables.
pub fn parse_workflows_env(value: Option<&str>) -> bool {
    match value.map(str::trim) {
        None | Some("") => true,
        Some(v) => !matches!(
            v.to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::parse_workflows_env;

    #[test]
    fn workflows_on_by_default_off_only_explicitly() {
        assert!(parse_workflows_env(None));
        assert!(parse_workflows_env(Some("")));
        assert!(parse_workflows_env(Some("1")));
        assert!(parse_workflows_env(Some("true")));
        assert!(!parse_workflows_env(Some("0")));
        assert!(!parse_workflows_env(Some("false")));
        assert!(!parse_workflows_env(Some("OFF")));
        assert!(!parse_workflows_env(Some(" no ")));
    }
}
