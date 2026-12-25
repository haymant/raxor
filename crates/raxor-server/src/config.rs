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
    /// WORKFLOW-ADR Slice 1: executable workflows are opt-in
    /// (`RAXOR_WORKFLOWS=1`). Off: template/run endpoints 404 and
    /// the UI hides Run/Create workflow; projection stays.
    pub workflows_enabled: bool,
}

impl Config {
    pub fn from_env() -> Self {
        let lake_dir = std::env::var("RAXOR_LAKE_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from(".raxor-lake"));
        let database_url = std::env::var("DATABASE_URL")
            .unwrap_or_else(|_| format!("sqlite://{}/raxor.db", lake_dir.display()));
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
            bind: std::env::var("RAXOR_BIND").unwrap_or_else(|_| "127.0.0.1:8787".into()),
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
            workflows_enabled: std::env::var("RAXOR_WORKFLOWS")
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
