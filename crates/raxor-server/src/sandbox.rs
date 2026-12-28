//! RSI R4: sandboxed executor backend (docs/RSI-VISION.md R4,
//! docs/SANDBOX.md).
//!
//! Every child process RAXOR spawns for untrusted-ish work —
//! script handlers, the builtin `bash` tool, stdio MCP servers,
//! and R3 adaptation tests — goes through [`SandboxExecutor`]
//! instead of constructing a `Command` directly. The executor
//! applies one explicit policy:
//!
//! - **Backend**: `none` (current behaviour, explicitly
//!   unsandboxed — the default, so existing installs do not
//!   silently change), `auto` (platform sandbox, required),
//!   `sandbox-exec` (macOS Seatbelt profile), or `bwrap`
//!   (Linux bubblewrap namespaces + bind mounts; the
//!   landlock-style filesystem allowlist expressed as binds).
//! - **Fail closed**: when policy requires a sandbox (`auto`, an
//!   explicit sandbox backend, or `RAXOR_SANDBOX_REQUIRE=1`) and
//!   that backend is unavailable on this host, execution is
//!   refused with `sandbox_unavailable`. It never falls back to
//!   running unsandboxed.
//! - **Filesystem allowlist** (sandboxed backends): read/write
//!   only the bound worktree/workspace and a per-run tmp dir;
//!   read-only only declared paths (script cache dir, workspace
//!   under a `read` permission) plus system dirs the interpreter
//!   needs. Paths are canonicalised first, so a symlinked
//!   worktree path cannot smuggle a second location in.
//! - **Network policy**: `deny` by default for sandboxed
//!   execution; `declared` honours a handler's declared
//!   `permissions.network`; `allow` permits egress. Proxy env
//!   vars are stripped whenever egress is denied.
//! - **Env allowlist**: cleared environment plus a small base
//!   set (PATH/LANG/TZ/TERM/USER/SHELL, HOME) plus exactly the
//!   variables the caller declares (handler-declared env, MCP
//!   secret refs). Sandboxed HOME/TMPDIR point at the per-run
//!   tmp dir unless the caller's HOME is already inside the
//!   read/write allowlist.
//! - **Quotas**: wall time and output bytes are capped by
//!   policy (callers enforce the effective values returned
//!   here); CPU seconds, memory, file size, open files, and
//!   process count are applied with `setrlimit` in `pre_exec`
//!   on Unix for sandboxed backends.
//!
//! Honest limits: profile/argument construction and policy are
//! VM-verifiable and unit-tested; whether Seatbelt actually
//! stops symlink/traversal/egress escapes is the L4
//! blocked-on-Mac gate (docs/VERIFY.md R4 section) and is NOT
//! claimed here. `RLIMIT_NPROC` counts every process of the
//! real uid (blunt, documented in docs/SANDBOX.md), and the
//! memory rlimit is `RLIMIT_AS` on Linux / best-effort
//! `RLIMIT_DATA` on macOS.

use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Base environment names copied from the server environment.
/// Everything else a child sees must be declared by the caller.
pub const BASE_ENV_ALLOWLIST: [&str; 13] = [
    "PATH",
    "HOME",
    "LANG",
    "TZ",
    "USER",
    "SHELL",
    "TERM",
    // CA bundle *paths* (not secrets): without them package
    // managers behind a TLS-intercepting egress proxy fail with
    // SELF_SIGNED_CERT_IN_CHAIN and retry-hang (observed with
    // npm in a VM, 2026-12-28).
    "NODE_EXTRA_CA_CERTS",
    "SSL_CERT_FILE",
    "CURL_CA_BUNDLE",
    "REQUESTS_CA_BUNDLE",
    "GIT_SSL_CAINFO",
    "AWS_CA_BUNDLE",
];

/// Proxy variables stripped whenever network egress is denied,
/// so a denied child cannot be silently routed through a proxy
/// the operator configured for the server.
const PROXY_ENV: [&str; 8] = [
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendSetting {
    /// Explicit current behaviour: no OS sandbox.
    None,
    /// Platform sandbox, required (fail closed if unavailable).
    Auto,
    SandboxExec,
    Bwrap,
}

impl BackendSetting {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Auto => "auto",
            Self::SandboxExec => "sandbox-exec",
            Self::Bwrap => "bwrap",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedBackend {
    None,
    SandboxExec,
    Bwrap,
}

impl ResolvedBackend {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::SandboxExec => "sandbox-exec",
            Self::Bwrap => "bwrap",
        }
    }
    pub fn sandboxed(&self) -> bool {
        !matches!(self, Self::None)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkPolicy {
    /// Default for sandboxed execution: no egress.
    Deny,
    /// Egress only when the invocation declares it (script
    /// handler `permissions.network = true`).
    Declared,
    Allow,
}

impl NetworkPolicy {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Deny => "deny",
            Self::Declared => "declared",
            Self::Allow => "allow",
        }
    }
    pub fn allows(&self, declared: bool) -> bool {
        match self {
            Self::Deny => false,
            Self::Declared => declared,
            Self::Allow => true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Quotas {
    pub cpu_secs: u64,
    pub memory_bytes: u64,
    pub max_processes: u64,
    pub max_file_bytes: u64,
    pub max_open_files: u64,
    pub max_wall_ms: u64,
    pub max_output_bytes: u64,
}

impl Default for Quotas {
    fn default() -> Self {
        Self {
            cpu_secs: 300,
            memory_bytes: 2 * 1024 * 1024 * 1024,
            max_processes: 2048,
            max_file_bytes: 256 * 1024 * 1024,
            max_open_files: 1024,
            max_wall_ms: 600_000,
            max_output_bytes: 4 * 1024 * 1024,
        }
    }
}

impl Quotas {
    fn clamped(mut self) -> Self {
        // Zero never means "unlimited": it is clamped up to the
        // floor, so a typo cannot remove a quota.
        self.cpu_secs = self.cpu_secs.clamp(1, 3600);
        self.memory_bytes = self
            .memory_bytes
            .clamp(64 * 1024 * 1024, 64 * 1024 * 1024 * 1024);
        self.max_processes = self.max_processes.clamp(1, 65_536);
        self.max_file_bytes = self
            .max_file_bytes
            .clamp(1024 * 1024, 4 * 1024 * 1024 * 1024);
        self.max_open_files = self.max_open_files.clamp(64, 65_536);
        self.max_wall_ms = self.max_wall_ms.clamp(100, 3_600_000);
        self.max_output_bytes = self.max_output_bytes.clamp(1024, 64 * 1024 * 1024);
        self
    }

    pub fn to_json(&self) -> Value {
        json!({
            "cpu_secs": self.cpu_secs,
            "memory_bytes": self.memory_bytes,
            "max_processes": self.max_processes,
            "max_file_bytes": self.max_file_bytes,
            "max_open_files": self.max_open_files,
            "max_wall_ms": self.max_wall_ms,
            "max_output_bytes": self.max_output_bytes,
        })
    }
}

#[derive(Debug, Clone)]
pub struct SandboxPolicy {
    pub backend: BackendSetting,
    /// `RAXOR_SANDBOX_REQUIRE=1`: refuse to run unsandboxed even
    /// when the configured backend is `none`.
    pub require: bool,
    pub network: NetworkPolicy,
    pub quotas: Quotas,
    /// Invalid configuration values, surfaced in status instead
    /// of being silently ignored. An invalid backend value is
    /// kept here and makes resolution fail closed.
    pub config_warnings: Vec<String>,
    invalid_backend: Option<String>,
}

impl Default for SandboxPolicy {
    fn default() -> Self {
        Self {
            backend: BackendSetting::None,
            require: false,
            network: NetworkPolicy::Deny,
            quotas: Quotas::default(),
            config_warnings: Vec::new(),
            invalid_backend: None,
        }
    }
}

impl SandboxPolicy {
    pub fn from_env() -> Self {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Self {
        let mut policy = SandboxPolicy::default();
        if let Some(raw) = get("RAXOR_SANDBOX_BACKEND") {
            match raw.trim().to_ascii_lowercase().as_str() {
                "" | "none" => policy.backend = BackendSetting::None,
                "auto" => policy.backend = BackendSetting::Auto,
                "sandbox-exec" | "sandbox_exec" | "seatbelt" => {
                    policy.backend = BackendSetting::SandboxExec
                }
                "bwrap" | "bubblewrap" => policy.backend = BackendSetting::Bwrap,
                other => {
                    policy.config_warnings.push(format!(
                        "RAXOR_SANDBOX_BACKEND={other:?} is not \
                         none|auto|sandbox-exec|bwrap; execution \
                         fails closed until fixed"
                    ));
                    policy.invalid_backend = Some(other.to_string());
                }
            }
        }
        if let Some(raw) = get("RAXOR_SANDBOX_REQUIRE") {
            policy.require = matches!(
                raw.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            );
        }
        if let Some(raw) = get("RAXOR_SANDBOX_NETWORK") {
            match raw.trim().to_ascii_lowercase().as_str() {
                "" | "deny" => policy.network = NetworkPolicy::Deny,
                "declared" => policy.network = NetworkPolicy::Declared,
                "allow" => policy.network = NetworkPolicy::Allow,
                other => policy.config_warnings.push(format!(
                    "RAXOR_SANDBOX_NETWORK={other:?} is not \
                     deny|declared|allow; using deny"
                )),
            }
        }
        let mut num = |key: &str, slot: &mut u64| {
            if let Some(raw) = get(key) {
                match raw.trim().parse::<u64>() {
                    Ok(v) => *slot = v,
                    Err(_) => policy.config_warnings.push(format!(
                        "{key}={raw:?} is not a non-negative integer; \
                         using the default"
                    )),
                }
            }
        };
        num("RAXOR_SANDBOX_CPU_SECS", &mut policy.quotas.cpu_secs);
        num(
            "RAXOR_SANDBOX_MEMORY_BYTES",
            &mut policy.quotas.memory_bytes,
        );
        num(
            "RAXOR_SANDBOX_MAX_PROCESSES",
            &mut policy.quotas.max_processes,
        );
        num(
            "RAXOR_SANDBOX_MAX_FILE_BYTES",
            &mut policy.quotas.max_file_bytes,
        );
        num(
            "RAXOR_SANDBOX_MAX_OPEN_FILES",
            &mut policy.quotas.max_open_files,
        );
        num("RAXOR_SANDBOX_MAX_WALL_MS", &mut policy.quotas.max_wall_ms);
        num(
            "RAXOR_SANDBOX_MAX_OUTPUT_BYTES",
            &mut policy.quotas.max_output_bytes,
        );
        policy.quotas = policy.quotas.clamped();
        policy
    }

    /// Whether this policy demands an OS sandbox. `auto` and an
    /// explicit sandbox backend always do; `none` only with
    /// `require`.
    pub fn sandbox_required(&self) -> bool {
        self.require
            || self.invalid_backend.is_some()
            || !matches!(self.backend, BackendSetting::None)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    MacOs,
    Linux,
    Other,
}

impl Platform {
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(target_os = "linux") {
            Self::Linux
        } else {
            Self::Other
        }
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::MacOs => "macos",
            Self::Linux => "linux",
            Self::Other => "other",
        }
    }
    fn native_backend(&self) -> Option<ResolvedBackend> {
        match self {
            Self::MacOs => Some(ResolvedBackend::SandboxExec),
            Self::Linux => Some(ResolvedBackend::Bwrap),
            Self::Other => None,
        }
    }
}

fn backend_binary(backend: ResolvedBackend) -> Option<&'static str> {
    match backend {
        ResolvedBackend::None => None,
        ResolvedBackend::SandboxExec => Some("sandbox-exec"),
        ResolvedBackend::Bwrap => Some("bwrap"),
    }
}

fn backend_platform(backend: ResolvedBackend) -> Option<Platform> {
    match backend {
        ResolvedBackend::None => None,
        ResolvedBackend::SandboxExec => Some(Platform::MacOs),
        ResolvedBackend::Bwrap => Some(Platform::Linux),
    }
}

/// Locate an executable on PATH plus the usual system dirs
/// (sandbox-exec lives in /usr/bin even with a trimmed PATH).
pub fn find_executable(name: &str) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    for extra in ["/usr/bin", "/bin", "/usr/local/bin", "/opt/homebrew/bin"] {
        dirs.push(PathBuf::from(extra));
    }
    dirs.into_iter()
        .map(|d| d.join(name))
        .find(|candidate| is_executable(candidate))
}

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

#[derive(Debug, Clone)]
pub struct SandboxError {
    pub code: &'static str,
    pub message: String,
}

impl std::fmt::Display for SandboxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for SandboxError {}

fn unavailable(message: String) -> SandboxError {
    SandboxError {
        code: "sandbox_unavailable",
        message,
    }
}

/// Resolve the configured backend against this host. The
/// availability probe is injected so policy resolution is
/// unit-testable without the host tools. Fail-closed: any
/// required-but-unavailable sandbox is an error, never a
/// downgrade to `none`.
pub fn resolve_backend(
    policy: &SandboxPolicy,
    platform: Platform,
    available: &dyn Fn(ResolvedBackend) -> Option<PathBuf>,
) -> Result<(ResolvedBackend, Option<PathBuf>), SandboxError> {
    if let Some(invalid) = &policy.invalid_backend {
        return Err(unavailable(format!(
            "RAXOR_SANDBOX_BACKEND={invalid:?} is not a known backend; \
             refusing to run (fix the configuration — execution is \
             never silently unsandboxed)"
        )));
    }
    let wanted = match policy.backend {
        BackendSetting::None => {
            if policy.require {
                return Err(unavailable(
                    "RAXOR_SANDBOX_REQUIRE=1 but RAXOR_SANDBOX_BACKEND=none; \
                     refusing to run unsandboxed (set \
                     RAXOR_SANDBOX_BACKEND=auto|sandbox-exec|bwrap)"
                        .into(),
                ));
            }
            return Ok((ResolvedBackend::None, None));
        }
        BackendSetting::Auto => platform.native_backend().ok_or_else(|| {
            unavailable(format!(
                "RAXOR_SANDBOX_BACKEND=auto but no sandbox backend exists \
                 for platform {}; refusing to run unsandboxed",
                platform.as_str()
            ))
        })?,
        BackendSetting::SandboxExec => ResolvedBackend::SandboxExec,
        BackendSetting::Bwrap => ResolvedBackend::Bwrap,
    };
    if backend_platform(wanted) != Some(platform) {
        return Err(unavailable(format!(
            "sandbox backend {} requires {} but this host is {}; \
             refusing to run unsandboxed",
            wanted.as_str(),
            backend_platform(wanted).map(|p| p.as_str()).unwrap_or("?"),
            platform.as_str()
        )));
    }
    let binary = backend_binary(wanted).unwrap_or("");
    match available(wanted) {
        Some(path) => Ok((wanted, Some(path))),
        None => Err(unavailable(format!(
            "sandbox backend {} requires {binary:?} on PATH, which was \
             not found; refusing to run unsandboxed",
            wanted.as_str()
        ))),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionKind {
    ScriptHandler,
    Bash,
    McpServer,
    AdaptationTest,
    /// RSI R6 long-running service instance (docs/SERVICE-WORKFLOWS.md).
    Service,
}

impl ExecutionKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ScriptHandler => "script_handler",
            Self::Bash => "bash",
            Self::McpServer => "mcp_server",
            Self::AdaptationTest => "adaptation_test",
            Self::Service => "service",
        }
    }
}

/// Filesystem allowlist for one invocation. `read_write` is the
/// bound worktree/workspace plus caller tmp dirs; the executor
/// always adds its own per-run tmp dir. `read_only` is declared
/// extras (script cache dir, read-permission workspace).
#[derive(Debug, Clone, Default)]
pub struct FsAccess {
    pub read_write: Vec<PathBuf>,
    pub read_only: Vec<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct ExecutionRequest {
    pub kind: ExecutionKind,
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    /// Caller-declared environment (the allowlist beyond the
    /// base set). Values are final; secret refs are resolved by
    /// the caller before this point.
    pub env: Vec<(String, String)>,
    pub fs: FsAccess,
    /// The invocation declares it needs network (script handler
    /// `permissions.network`). Only honoured under the
    /// `declared`/`allow` network policies.
    pub network_declared: bool,
    /// Caller-requested wall timeout / output cap; the
    /// effective values are the policy-quota minimums.
    pub timeout_ms: Option<u64>,
    pub max_output_bytes: Option<u64>,
}

/// A command ready to spawn. Callers set stdio/kill behaviour,
/// then hold this value until the child exits: dropping it
/// removes the per-run tmp dir.
pub struct PreparedCommand {
    pub command: tokio::process::Command,
    pub backend: ResolvedBackend,
    pub network_allowed: bool,
    /// False only for the explicit `none` backend: network and
    /// filesystem reach are then whatever the server user has.
    pub network_enforced: bool,
    pub effective_timeout_ms: Option<u64>,
    pub effective_max_output_bytes: Option<u64>,
    pub tmp_dir: Option<PathBuf>,
    pub summary: Value,
}

impl Drop for PreparedCommand {
    fn drop(&mut self) {
        if let Some(dir) = &self.tmp_dir {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

pub struct SandboxExecutor {
    pub policy: SandboxPolicy,
}

impl SandboxExecutor {
    pub fn new(policy: SandboxPolicy) -> Self {
        Self { policy }
    }

    pub fn prepare(&self, request: &ExecutionRequest) -> Result<PreparedCommand, SandboxError> {
        let (backend, backend_path) = resolve_backend(&self.policy, Platform::current(), &|b| {
            backend_binary(b).and_then(find_executable)
        })?;
        self.prepare_with_backend(request, backend, backend_path)
    }

    fn prepare_with_backend(
        &self,
        request: &ExecutionRequest,
        backend: ResolvedBackend,
        backend_path: Option<PathBuf>,
    ) -> Result<PreparedCommand, SandboxError> {
        if request.program.trim().is_empty() {
            return Err(SandboxError {
                code: "sandbox_invalid_request",
                message: "program must be non-empty".into(),
            });
        }
        let sandboxed = backend.sandboxed();
        let network_allowed = if sandboxed {
            self.policy.network.allows(request.network_declared)
        } else {
            // Explicit none backend: nothing is enforced; report
            // honestly instead of pretending deny applies.
            true
        };

        // Per-run tmp dir (sandboxed only): the one writable
        // scratch location besides the worktree, and HOME/TMPDIR.
        let tmp_dir = if sandboxed {
            let dir = std::env::temp_dir().join(format!(
                "raxor-sandbox-{}-{}",
                request.kind.as_str(),
                raxor_core::new_id()
            ));
            std::fs::create_dir_all(&dir).map_err(|e| SandboxError {
                code: "sandbox_unavailable",
                message: format!("cannot create sandbox tmp dir {}: {e}", dir.display()),
            })?;
            Some(canonical(&dir))
        } else {
            None
        };

        let cwd = absolutize(&request.cwd);
        let mut read_write: Vec<PathBuf> = Vec::new();
        let mut read_only: Vec<PathBuf> = Vec::new();
        if sandboxed {
            for path in &request.fs.read_write {
                read_write.push(canonical_existing(path, "read/write")?);
            }
            if let Some(tmp) = &tmp_dir {
                read_write.push(tmp.clone());
            }
            for path in &request.fs.read_only {
                read_only.push(canonical_existing(path, "read-only")?);
            }
            // The program itself must be readable/executable
            // inside the sandbox even when it lives outside the
            // system dirs (e.g. an MCP server in a venv).
            if let Some(program_path) = resolve_program(&request.program, &request.env) {
                if let Some(parent) = program_path.parent() {
                    read_only.push(canonical(parent));
                }
            }
            dedup_paths(&mut read_write);
            dedup_paths(&mut read_only);
            read_only.retain(|p| !read_write.iter().any(|rw| p.starts_with(rw)));
        }

        let env = build_env(
            request,
            sandboxed,
            network_allowed,
            tmp_dir.as_deref(),
            &read_write,
        );

        let effective_timeout_ms = request
            .timeout_ms
            .map(|t| t.min(self.policy.quotas.max_wall_ms).max(1));
        let effective_max_output_bytes = request
            .max_output_bytes
            .map(|o| o.min(self.policy.quotas.max_output_bytes).max(1));

        let mut command = match backend {
            ResolvedBackend::None => {
                let mut cmd = tokio::process::Command::new(&request.program);
                cmd.args(&request.args);
                cmd
            }
            ResolvedBackend::SandboxExec => {
                let profile = seatbelt_profile(&SeatbeltSpec {
                    read_write: &read_write,
                    read_only: &read_only,
                    network_allowed,
                    max_processes: self.policy.quotas.max_processes,
                })?;
                let mut cmd = tokio::process::Command::new(
                    backend_path.as_deref().unwrap_or(Path::new("sandbox-exec")),
                );
                cmd.arg("-p").arg(profile).arg(&request.program);
                cmd.args(&request.args);
                cmd
            }
            ResolvedBackend::Bwrap => {
                let args = bwrap_args(&BwrapSpec {
                    read_write: &read_write,
                    read_only: &read_only,
                    cwd: &cwd,
                    network_allowed,
                    program: &request.program,
                    program_args: &request.args,
                });
                let mut cmd = tokio::process::Command::new(
                    backend_path.as_deref().unwrap_or(Path::new("bwrap")),
                );
                cmd.args(&args);
                cmd
            }
        };
        command
            .current_dir(&cwd)
            .env_clear()
            .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        if sandboxed {
            apply_quotas(&mut command, self.policy.quotas);
        }

        let summary = json!({
            "kind": request.kind.as_str(),
            "backend": backend.as_str(),
            "sandboxed": sandboxed,
            "network_allowed": network_allowed,
            "network_enforced": sandboxed,
            "network_declared": request.network_declared,
            "read_write": read_write.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
            "read_only": read_only.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
            "env_names": env.keys().collect::<Vec<_>>(),
            "effective_timeout_ms": effective_timeout_ms,
            "effective_max_output_bytes": effective_max_output_bytes,
        });
        Ok(PreparedCommand {
            command,
            backend,
            network_allowed,
            network_enforced: sandboxed,
            effective_timeout_ms,
            effective_max_output_bytes,
            tmp_dir,
            summary,
        })
    }
}

fn absolutize(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("/"))
            .join(path)
    }
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| absolutize(path))
}

fn canonical_existing(path: &Path, what: &str) -> Result<PathBuf, SandboxError> {
    std::fs::canonicalize(path).map_err(|e| SandboxError {
        code: "sandbox_invalid_request",
        message: format!(
            "{what} allowlist path {} does not exist or cannot be \
             resolved: {e}; refusing to guess",
            path.display()
        ),
    })
}

fn dedup_paths(paths: &mut Vec<PathBuf>) {
    paths.sort();
    paths.dedup();
    // Drop entries nested under another entry (the parent grant
    // already covers them; nested binds/profiles only confuse).
    let mut kept: Vec<PathBuf> = Vec::new();
    for path in paths.drain(..) {
        if !kept.iter().any(|parent| path.starts_with(parent)) {
            kept.push(path);
        }
    }
    *paths = kept;
}

/// Resolve a program name against the request PATH (falling back
/// to the server PATH) so its directory can join the read-only
/// allowlist. Returns None for bare names not found — the spawn
/// then fails visibly, as today.
fn resolve_program(program: &str, env: &[(String, String)]) -> Option<PathBuf> {
    let path = Path::new(program);
    if path.components().count() > 1 {
        return Some(absolutize(path));
    }
    let path_var = env
        .iter()
        .find(|(k, _)| k == "PATH")
        .map(|(_, v)| v.clone())
        .or_else(|| std::env::var("PATH").ok())?;
    std::env::split_paths(&path_var)
        .map(|dir| dir.join(program))
        .find(|candidate| is_executable(candidate))
        .map(|p| canonical(&p))
}

/// Build the child environment: base allowlist from the server
/// env, caller-declared vars on top, proxy vars stripped when
/// egress is denied, HOME/TMPDIR redirected into the sandbox
/// tmp dir when sandboxed (unless HOME is already writable).
/// Remove `user:pass@` userinfo from a proxy URL value.
pub fn strip_url_userinfo(value: &str) -> String {
    if let Some(scheme_end) = value.find("://") {
        let rest = &value[scheme_end + 3..];
        if let Some(at) = rest.find('@') {
            let after = &rest[at + 1..];
            // Only strip when the @ is in the authority, not path.
            if !after.contains('/') || after.find('/').unwrap() > 0 {
                let authority_end = after.find('/').unwrap_or(after.len());
                if !rest[..at].contains('/') && authority_end > 0 {
                    return format!("{}://{}", &value[..scheme_end], after);
                }
            }
        }
    }
    value.to_string()
}

pub fn build_env(
    request: &ExecutionRequest,
    sandboxed: bool,
    network_allowed: bool,
    tmp_dir: Option<&Path>,
    read_write: &[PathBuf],
) -> BTreeMap<String, String> {
    let mut env: BTreeMap<String, String> = BTreeMap::new();
    for name in BASE_ENV_ALLOWLIST {
        if let Ok(value) = std::env::var(name) {
            env.insert(name.to_string(), value);
        }
    }
    if !env.contains_key("PATH") {
        env.insert(
            "PATH".into(),
            "/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin".into(),
        );
    }
    for (name, value) in &request.env {
        env.insert(name.clone(), value.clone());
    }
    // Proxy routing from the server env, with any userinfo
    // stripped so a credential embedded in the proxy URL never
    // reaches the child (or the model driving it). Without this,
    // npm/pip/curl in proxied environments hang on direct egress.
    if !(sandboxed && !network_allowed) {
        for name in PROXY_ENV {
            if env.contains_key(name) {
                continue;
            }
            if let Ok(value) = std::env::var(name) {
                env.insert(name.to_string(), strip_url_userinfo(&value));
            }
        }
    }
    if sandboxed && !network_allowed {
        for name in PROXY_ENV {
            env.remove(name);
        }
    }
    if sandboxed {
        if let Some(tmp) = tmp_dir {
            env.insert("TMPDIR".into(), tmp.display().to_string());
            let home_inside = env
                .get("HOME")
                .map(|home| {
                    let home = canonical(Path::new(home));
                    read_write.iter().any(|rw| home.starts_with(rw))
                })
                .unwrap_or(false);
            if !home_inside {
                env.insert("HOME".into(), tmp.display().to_string());
            }
        }
        // A sandboxed child must not inherit server identity
        // vars that imply host access.
        env.remove("SSH_AUTH_SOCK");
        env.remove("DISPLAY");
    }
    env
}

// ---------- macOS Seatbelt profile ----------

pub struct SeatbeltSpec<'a> {
    pub read_write: &'a [PathBuf],
    pub read_only: &'a [PathBuf],
    pub network_allowed: bool,
    pub max_processes: u64,
}

/// System locations an interpreter needs to read/execute.
/// Content under the user's home is deliberately absent.
const SEATBELT_SYSTEM_READ: [&str; 10] = [
    "/usr",
    "/bin",
    "/sbin",
    "/etc",
    "/System",
    "/Library",
    "/opt/homebrew",
    "/usr/local",
    "/private/etc",
    "/private/var/db",
];

fn sbpl_string(path: &Path) -> Result<String, SandboxError> {
    let text = path.to_string_lossy();
    if text.chars().any(|c| c.is_control()) {
        return Err(SandboxError {
            code: "sandbox_invalid_request",
            message: format!(
                "allowlist path {text:?} contains control characters; \
                 refusing to build a Seatbelt profile"
            ),
        });
    }
    Ok(format!(
        "\"{}\"",
        text.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

/// Generate the `sandbox-exec -p` profile. Pure construction —
/// VM-unit-tested; escape behaviour is the L4 Mac gate.
pub fn seatbelt_profile(spec: &SeatbeltSpec) -> Result<String, SandboxError> {
    let mut out = String::from(
        "(version 1)\n(deny default)\n\
         (allow process-exec)\n",
    );
    if spec.max_processes > 1 {
        out.push_str("(allow process-fork)\n");
    }
    out.push_str(
        "(allow signal (target same-sandbox))\n\
         (allow sysctl-read)\n\
         (allow ipc-posix-shm)\n\
         (allow file-read-metadata)\n\
         (allow mach-lookup (global-name \"com.apple.cfprefsd.daemon\"))\n",
    );
    if spec.network_allowed {
        // DNS/system services ride Mach lookup on macOS; only
        // open it when egress itself is allowed, otherwise a
        // denied child could still resolve (and reach services)
        // through XPC despite `(deny network*)`.
        out.push_str("(allow mach-lookup)\n");
    }
    // Device nodes every interpreter touches.
    out.push_str(
        "(allow file-read* file-write* \
         (literal \"/dev/null\") (literal \"/dev/zero\") \
         (literal \"/dev/random\") (literal \"/dev/urandom\") \
         (subpath \"/dev/fd\"))\n",
    );
    let mut read_paths: Vec<PathBuf> = SEATBELT_SYSTEM_READ.iter().map(PathBuf::from).collect();
    read_paths.extend(spec.read_only.iter().cloned());
    read_paths.extend(spec.read_write.iter().cloned());
    dedup_paths(&mut read_paths);
    out.push_str("(allow file-read*");
    for path in &read_paths {
        out.push_str(&format!(" (subpath {})", sbpl_string(path)?));
    }
    out.push_str(")\n");
    if !spec.read_write.is_empty() {
        out.push_str("(allow file-write*");
        for path in spec.read_write {
            out.push_str(&format!(" (subpath {})", sbpl_string(path)?));
        }
        out.push_str(")\n");
    }
    if spec.network_allowed {
        out.push_str("(allow network*)\n");
    } else {
        out.push_str("(deny network*)\n");
    }
    Ok(out)
}

// ---------- Linux bubblewrap arguments ----------

pub struct BwrapSpec<'a> {
    pub read_write: &'a [PathBuf],
    pub read_only: &'a [PathBuf],
    pub cwd: &'a Path,
    pub network_allowed: bool,
    pub program: &'a str,
    pub program_args: &'a [String],
}

/// System locations bound read-only when present (`-try`, so a
/// merged-/usr host without /lib64 still works).
const BWRAP_SYSTEM_RO: [&str; 8] = [
    "/usr",
    "/bin",
    "/sbin",
    "/lib",
    "/lib64",
    "/etc",
    "/opt",
    "/usr/local",
];

/// Construct the bwrap argv. Pure construction — VM-unit-tested;
/// whether namespaces are permitted on a given host is a spawn
/// result, never a silent downgrade.
pub fn bwrap_args(spec: &BwrapSpec) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "--die-with-parent".into(),
        "--new-session".into(),
        "--unshare-user".into(),
        "--unshare-pid".into(),
        "--unshare-ipc".into(),
        "--unshare-uts".into(),
        "--hostname".into(),
        "raxor-sandbox".into(),
    ];
    if !spec.network_allowed {
        args.push("--unshare-net".into());
    }
    args.push("--proc".into());
    args.push("/proc".into());
    args.push("--dev".into());
    args.push("/dev".into());
    args.push("--tmpfs".into());
    args.push("/tmp".into());
    for path in BWRAP_SYSTEM_RO {
        args.push("--ro-bind-try".into());
        args.push(path.into());
        args.push(path.into());
    }
    for path in spec.read_only {
        args.push("--ro-bind".into());
        args.push(path.display().to_string());
        args.push(path.display().to_string());
    }
    // Read/write binds last so they overlay any read-only bind
    // of a parent (e.g. worktree under /opt).
    for path in spec.read_write {
        args.push("--bind".into());
        args.push(path.display().to_string());
        args.push(path.display().to_string());
    }
    args.push("--chdir".into());
    args.push(spec.cwd.display().to_string());
    args.push("--".into());
    args.push(spec.program.to_string());
    args.extend(spec.program_args.iter().cloned());
    args
}

// ---------- quotas (setrlimit) ----------

/// One rlimit assignment in the quota plan. `critical` failures
/// abort the spawn; best-effort ones (memory on macOS, NPROC)
/// are attempted and documented, not silently claimed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RlimitPlan {
    pub resource: &'static str,
    pub value: u64,
    pub critical: bool,
}

pub fn rlimit_plan(quotas: Quotas) -> Vec<RlimitPlan> {
    vec![
        RlimitPlan {
            resource: "cpu_secs",
            value: quotas.cpu_secs,
            critical: true,
        },
        RlimitPlan {
            resource: "memory_bytes",
            value: quotas.memory_bytes,
            critical: cfg!(target_os = "linux"),
        },
        RlimitPlan {
            resource: "max_file_bytes",
            value: quotas.max_file_bytes,
            critical: true,
        },
        RlimitPlan {
            resource: "max_open_files",
            value: quotas.max_open_files,
            critical: true,
        },
        RlimitPlan {
            resource: "max_processes",
            value: quotas.max_processes,
            critical: false,
        },
        RlimitPlan {
            resource: "core_bytes",
            value: 0,
            critical: false,
        },
    ]
}

#[cfg(unix)]
fn quota_pre_exec(quotas: Quotas) -> impl FnMut() -> std::io::Result<()> + Send + Sync + 'static {
    move || {
        for plan in rlimit_plan(quotas) {
            let resource = match plan.resource {
                "cpu_secs" => libc::RLIMIT_CPU,
                "memory_bytes" => {
                    #[cfg(target_os = "linux")]
                    {
                        libc::RLIMIT_AS
                    }
                    #[cfg(not(target_os = "linux"))]
                    {
                        libc::RLIMIT_DATA
                    }
                }
                "max_file_bytes" => libc::RLIMIT_FSIZE,
                "max_open_files" => libc::RLIMIT_NOFILE,
                "max_processes" => libc::RLIMIT_NPROC,
                _ => libc::RLIMIT_CORE,
            };
            // Never raise a hard limit the host already set
            // lower; cap soft at the existing hard limit.
            let mut current = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            let value = if unsafe { libc::getrlimit(resource, &mut current) } == 0
                && current.rlim_max != libc::RLIM_INFINITY
            {
                plan.value.min(current.rlim_max)
            } else {
                plan.value
            };
            let limit = libc::rlimit {
                rlim_cur: value as libc::rlim_t,
                rlim_max: value as libc::rlim_t,
            };
            if unsafe { libc::setrlimit(resource, &limit) } != 0 && plan.critical {
                return Err(std::io::Error::last_os_error());
            }
        }
        Ok(())
    }
}

#[cfg(unix)]
pub fn apply_quotas(command: &mut tokio::process::Command, quotas: Quotas) {
    // SAFETY: the closure only calls getrlimit/setrlimit, which
    // are async-signal-safe, and touches no shared state.
    unsafe {
        command.pre_exec(quota_pre_exec(quotas));
    }
}

#[cfg(not(unix))]
pub fn apply_quotas(_command: &mut tokio::process::Command, _quotas: Quotas) {}

// ---------- status endpoint ----------

impl SandboxPolicy {
    pub fn status_json(&self) -> Value {
        let platform = Platform::current();
        let resolved = resolve_backend(self, platform, &|b| {
            backend_binary(b).and_then(find_executable)
        });
        let backends: Vec<Value> = [ResolvedBackend::SandboxExec, ResolvedBackend::Bwrap]
            .iter()
            .map(|backend| {
                let binary = backend_binary(*backend).unwrap_or("");
                let found = find_executable(binary);
                json!({
                    "backend": backend.as_str(),
                    "platform": backend_platform(*backend).map(|p| p.as_str()),
                    "platform_supported": backend_platform(*backend) == Some(platform),
                    "binary": binary,
                    "binary_path": found.as_ref().map(|p| p.display().to_string()),
                    "available": backend_platform(*backend) == Some(platform)
                        && found.is_some(),
                })
            })
            .collect();
        let (resolved_name, resolution_error) = match &resolved {
            Ok((backend, _)) => (Some(backend.as_str()), None),
            Err(e) => (None, Some(e.message.clone())),
        };
        json!({
            "configured_backend": self.backend.as_str(),
            "require_sandbox": self.require,
            "sandbox_required": self.sandbox_required(),
            "resolved_backend": resolved_name,
            "resolution_error": resolution_error,
            "platform": platform.as_str(),
            "backends": backends,
            "network_policy": self.network.as_str(),
            "network_default": "deny (sandboxed); unenforced only under explicit backend=none",
            "filesystem_policy": "read/write: bound worktree/workspace + per-run tmp; \
                read-only: declared paths + system dirs (sandboxed backends)",
            "env_allowlist": BASE_ENV_ALLOWLIST,
            "quotas": self.quotas.to_json(),
            "config_warnings": self.config_warnings,
            "applies_to": ["script_handler", "bash", "mcp_server", "adaptation_test"],
            "escape_gate": "BLOCKED-ON-MAC (L4): sandbox-exec symlink/traversal/egress \
                escape tests must pass on LI's Mac (docs/VERIFY.md R4) before R4 is \
                green; VM evidence covers policy + command construction only",
        })
    }
}

/// GET /api/v1/sandbox/status — backend + policy for the UI
/// settings/status surface. Read-only; policy changes are
/// server configuration (RAXOR_SANDBOX_* env), not API writes.
pub async fn sandbox_status(
    axum::extract::State(st): axum::extract::State<crate::AppState>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    axum::Json(st.cfg.sandbox.status_json()).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy_from(pairs: &[(&str, &str)]) -> SandboxPolicy {
        let map: std::collections::HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        SandboxPolicy::from_lookup(|key| map.get(key).cloned())
    }

    fn request() -> ExecutionRequest {
        ExecutionRequest {
            kind: ExecutionKind::Bash,
            program: "sh".into(),
            args: vec!["-c".into(), "true".into()],
            cwd: std::env::temp_dir(),
            env: vec![],
            fs: FsAccess::default(),
            network_declared: false,
            timeout_ms: Some(1000),
            max_output_bytes: Some(1024),
        }
    }

    #[test]
    fn defaults_are_explicit_none_and_network_deny() {
        let policy = SandboxPolicy::default();
        assert_eq!(policy.backend, BackendSetting::None);
        assert!(!policy.require);
        assert!(!policy.sandbox_required());
        assert_eq!(policy.network, NetworkPolicy::Deny);
        assert!(policy.config_warnings.is_empty());
    }

    #[test]
    fn env_parsing_backends_network_quotas_and_clamps() {
        let policy = policy_from(&[
            ("RAXOR_SANDBOX_BACKEND", "auto"),
            ("RAXOR_SANDBOX_REQUIRE", "1"),
            ("RAXOR_SANDBOX_NETWORK", "declared"),
            ("RAXOR_SANDBOX_CPU_SECS", "0"),
            ("RAXOR_SANDBOX_MEMORY_BYTES", "not-a-number"),
            ("RAXOR_SANDBOX_MAX_WALL_MS", "999999999"),
        ]);
        assert_eq!(policy.backend, BackendSetting::Auto);
        assert!(policy.require && policy.sandbox_required());
        assert_eq!(policy.network, NetworkPolicy::Declared);
        assert_eq!(policy.quotas.cpu_secs, 1, "zero clamps up, never unlimited");
        assert_eq!(
            policy.quotas.memory_bytes,
            Quotas::default().memory_bytes,
            "invalid number keeps default"
        );
        assert_eq!(policy.quotas.max_wall_ms, 3_600_000);
        assert_eq!(policy.config_warnings.len(), 1);
    }

    #[test]
    fn invalid_backend_fails_closed() {
        let policy = policy_from(&[("RAXOR_SANDBOX_BACKEND", "docker-ish")]);
        assert!(policy.sandbox_required());
        let err = resolve_backend(&policy, Platform::Linux, &|_| {
            Some(PathBuf::from("/usr/bin/bwrap"))
        })
        .unwrap_err();
        assert_eq!(err.code, "sandbox_unavailable");
        assert!(err.message.contains("never silently unsandboxed"));
    }

    #[test]
    fn require_with_none_backend_refuses() {
        let policy = policy_from(&[("RAXOR_SANDBOX_REQUIRE", "true")]);
        let err = resolve_backend(&policy, Platform::MacOs, &|_| {
            Some(PathBuf::from("/usr/bin/sandbox-exec"))
        })
        .unwrap_err();
        assert!(err.message.contains("refusing to run unsandboxed"));
    }

    #[test]
    fn auto_picks_platform_backend_and_never_falls_back() {
        let policy = policy_from(&[("RAXOR_SANDBOX_BACKEND", "auto")]);
        let (backend, _) = resolve_backend(&policy, Platform::MacOs, &|b| {
            assert_eq!(b, ResolvedBackend::SandboxExec);
            Some(PathBuf::from("/usr/bin/sandbox-exec"))
        })
        .unwrap();
        assert_eq!(backend, ResolvedBackend::SandboxExec);
        let (backend, _) = resolve_backend(&policy, Platform::Linux, &|_| {
            Some(PathBuf::from("/usr/bin/bwrap"))
        })
        .unwrap();
        assert_eq!(backend, ResolvedBackend::Bwrap);
        // Binary missing: error, not a downgrade to none.
        let err = resolve_backend(&policy, Platform::Linux, &|_| None).unwrap_err();
        assert!(err.message.contains("refusing to run unsandboxed"));
        // No backend for the platform at all: also an error.
        assert!(
            resolve_backend(&policy, Platform::Other, &|_| { Some(PathBuf::from("/x")) }).is_err()
        );
    }

    #[test]
    fn explicit_backend_on_wrong_platform_refuses() {
        let policy = policy_from(&[("RAXOR_SANDBOX_BACKEND", "sandbox-exec")]);
        let err = resolve_backend(&policy, Platform::Linux, &|_| {
            Some(PathBuf::from("/usr/bin/sandbox-exec"))
        })
        .unwrap_err();
        assert!(err.message.contains("requires macos"));
        let policy = policy_from(&[("RAXOR_SANDBOX_BACKEND", "bwrap")]);
        assert!(resolve_backend(&policy, Platform::MacOs, &|_| {
            Some(PathBuf::from("/usr/bin/bwrap"))
        })
        .is_err());
    }

    #[test]
    fn network_policy_matrix() {
        assert!(!NetworkPolicy::Deny.allows(true));
        assert!(!NetworkPolicy::Declared.allows(false));
        assert!(NetworkPolicy::Declared.allows(true));
        assert!(NetworkPolicy::Allow.allows(false));
    }

    #[test]
    fn seatbelt_profile_denies_by_default_and_scopes_writes() {
        let profile = seatbelt_profile(&SeatbeltSpec {
            read_write: &[PathBuf::from("/work/tree"), PathBuf::from("/tmp/run")],
            read_only: &[PathBuf::from("/lake/handler-cache/abc")],
            network_allowed: false,
            max_processes: 2048,
        })
        .unwrap();
        assert!(profile.starts_with("(version 1)\n(deny default)"));
        assert!(profile.contains("(deny network*)"));
        assert!(!profile.contains("(allow network*)"));
        assert!(
            !profile.contains("(allow mach-lookup)\n"),
            "broad mach-lookup would bypass network deny via XPC: {profile}"
        );
        let write_line = profile
            .lines()
            .find(|l| l.starts_with("(allow file-write* (subpath"))
            .expect("write allowlist line");
        assert!(write_line.contains("\"/work/tree\""));
        assert!(write_line.contains("\"/tmp/run\""));
        assert!(
            !write_line.contains("handler-cache"),
            "read-only path must not be writable: {write_line}"
        );
        let read_line = profile
            .lines()
            .find(|l| l.starts_with("(allow file-read* (subpath"))
            .expect("read allowlist line");
        assert!(read_line.contains("\"/lake/handler-cache/abc\""));
        assert!(read_line.contains("\"/usr\""));
        assert!(
            !profile.contains("/Users/"),
            "home must not be allowlisted: {profile}"
        );
    }

    #[test]
    fn seatbelt_profile_network_allow_and_process_quota_one() {
        let profile = seatbelt_profile(&SeatbeltSpec {
            read_write: &[],
            read_only: &[],
            network_allowed: true,
            max_processes: 1,
        })
        .unwrap();
        assert!(profile.contains("(allow network*)"));
        assert!(!profile.contains("process-fork"));
    }

    #[test]
    fn seatbelt_profile_escapes_quotes_and_rejects_controls() {
        let profile = seatbelt_profile(&SeatbeltSpec {
            read_write: &[PathBuf::from("/work/quo\"te\\back")],
            read_only: &[],
            network_allowed: false,
            max_processes: 2,
        })
        .unwrap();
        assert!(profile.contains(r#""/work/quo\"te\\back""#), "{profile}");
        assert!(seatbelt_profile(&SeatbeltSpec {
            read_write: &[PathBuf::from("/work/bad\npath")],
            read_only: &[],
            network_allowed: false,
            max_processes: 2,
        })
        .is_err());
    }

    #[test]
    fn bwrap_args_unshare_net_only_when_denied_and_bind_allowlist() {
        let args = bwrap_args(&BwrapSpec {
            read_write: &[PathBuf::from("/work/tree"), PathBuf::from("/tmp/run")],
            read_only: &[PathBuf::from("/lake/handler-cache/abc")],
            cwd: Path::new("/work/tree"),
            network_allowed: false,
            program: "python3",
            program_args: &["/lake/handler-cache/abc/main.py".into()],
        });
        let joined = args.join(" ");
        assert!(joined.contains("--unshare-net"), "{joined}");
        assert!(joined.contains("--die-with-parent"));
        assert!(joined.contains("--ro-bind-try /usr /usr"));
        assert!(joined.contains("--ro-bind /lake/handler-cache/abc /lake/handler-cache/abc"));
        assert!(joined.contains("--bind /work/tree /work/tree"));
        assert!(joined.contains("--chdir /work/tree -- python3"));
        assert!(
            joined.find("--ro-bind /lake").unwrap() < joined.find("--bind /work").unwrap(),
            "rw binds overlay ro binds: {joined}"
        );
        let allowed = bwrap_args(&BwrapSpec {
            read_write: &[],
            read_only: &[],
            cwd: Path::new("/work"),
            network_allowed: true,
            program: "sh",
            program_args: &[],
        });
        assert!(!allowed.iter().any(|a| a == "--unshare-net"));
    }

    #[test]
    fn env_allowlist_strips_proxy_and_redirects_home_when_sandboxed() {
        let mut req = request();
        req.env = vec![
            ("HTTPS_PROXY".into(), "http://proxy:8080".into()),
            ("DECLARED_TOKEN".into(), "secret-value".into()),
            ("HOME".into(), "/home/someone".into()),
        ];
        let tmp = PathBuf::from("/tmp/raxor-sandbox-test");
        let env = build_env(&req, true, false, Some(&tmp), std::slice::from_ref(&tmp));
        assert!(!env.contains_key("HTTPS_PROXY"), "proxy stripped on deny");
        assert_eq!(env["DECLARED_TOKEN"], "secret-value");
        assert_eq!(env["HOME"], "/tmp/raxor-sandbox-test");
        assert_eq!(env["TMPDIR"], "/tmp/raxor-sandbox-test");
        assert!(env.contains_key("PATH"));
        // Network allowed: proxy declaration is honoured.
        let env = build_env(&req, true, true, Some(&tmp), std::slice::from_ref(&tmp));
        assert!(env.contains_key("HTTPS_PROXY"));
        assert_eq!(
            strip_url_userinfo("http://user:pass@proxy:3128"),
            "http://proxy:3128"
        );
        assert_eq!(strip_url_userinfo("http://proxy:3128"), "http://proxy:3128");
        assert_eq!(
            strip_url_userinfo("localhost,127.0.0.1"),
            "localhost,127.0.0.1"
        );
        // Unsandboxed: caller env passes through unchanged.
        let env = build_env(&req, false, true, None, &[]);
        assert_eq!(env["HOME"], "/home/someone");
    }

    #[test]
    fn prepare_none_backend_is_explicit_and_quota_capped() {
        let executor = SandboxExecutor::new(SandboxPolicy {
            quotas: Quotas {
                max_wall_ms: 500,
                max_output_bytes: 2048,
                ..Quotas::default()
            },
            ..SandboxPolicy::default()
        });
        let mut req = request();
        req.timeout_ms = Some(60_000);
        req.max_output_bytes = Some(1_000_000);
        let prepared = executor.prepare(&req).unwrap();
        assert_eq!(prepared.backend, ResolvedBackend::None);
        assert!(!prepared.network_enforced);
        assert_eq!(prepared.effective_timeout_ms, Some(500));
        assert_eq!(prepared.effective_max_output_bytes, Some(2048));
        assert!(prepared.tmp_dir.is_none());
        let std_cmd = prepared.command.as_std();
        assert_eq!(std_cmd.get_program(), "sh");
        assert_eq!(std_cmd.get_args().collect::<Vec<_>>(), ["-c", "true"]);
        assert_eq!(prepared.summary["backend"], "none");
    }

    #[test]
    fn prepare_refuses_when_sandbox_required_but_unavailable() {
        // require + none: refused before any command is built.
        let executor = SandboxExecutor::new(policy_from(&[("RAXOR_SANDBOX_REQUIRE", "1")]));
        let err = executor.prepare(&request()).err().expect("must refuse");
        assert_eq!(err.code, "sandbox_unavailable");
        // Explicit backend for the other platform: refused.
        #[cfg(target_os = "linux")]
        let wrong = "sandbox-exec";
        #[cfg(target_os = "macos")]
        let wrong = "bwrap";
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let wrong = "bwrap";
        let executor = SandboxExecutor::new(policy_from(&[("RAXOR_SANDBOX_BACKEND", wrong)]));
        assert!(executor.prepare(&request()).is_err());
    }

    #[test]
    fn prepare_sandboxed_construction_scopes_fs_and_env() {
        // Construction only (no spawn): the backend is forced so
        // this runs on any VM; escape behaviour is not claimed.
        let work =
            std::env::temp_dir().join(format!("raxor-sandbox-test-{}", raxor_core::new_id()));
        std::fs::create_dir_all(&work).unwrap();
        let executor = SandboxExecutor::new(SandboxPolicy {
            backend: BackendSetting::Bwrap,
            ..SandboxPolicy::default()
        });
        let mut req = request();
        req.cwd = work.clone();
        req.fs.read_write = vec![work.clone()];
        let prepared = executor
            .prepare_with_backend(
                &req,
                ResolvedBackend::Bwrap,
                Some(PathBuf::from("/usr/bin/bwrap")),
            )
            .unwrap();
        assert_eq!(prepared.backend, ResolvedBackend::Bwrap);
        assert!(!prepared.network_allowed, "deny is the sandboxed default");
        assert!(prepared.network_enforced);
        let tmp = prepared.tmp_dir.clone().expect("per-run tmp");
        assert!(tmp.exists());
        let args: Vec<String> = prepared
            .command
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        assert!(args.iter().any(|a| a == "--unshare-net"), "{args:?}");
        assert!(
            args.windows(2)
                .any(|w| w[0] == "--bind" && w[1] == canonical(&work).display().to_string()),
            "{args:?}"
        );
        let envs: std::collections::HashMap<String, String> = prepared
            .command
            .as_std()
            .get_envs()
            .filter_map(|(k, v)| {
                v.map(|v| {
                    (
                        k.to_string_lossy().to_string(),
                        v.to_string_lossy().to_string(),
                    )
                })
            })
            .collect();
        assert_eq!(envs["TMPDIR"], tmp.display().to_string());
        assert_eq!(envs["HOME"], tmp.display().to_string());
        drop(prepared);
        assert!(!tmp.exists(), "tmp dir cleaned on drop");
        let _ = std::fs::remove_dir_all(&work);
    }

    #[cfg(unix)]
    #[test]
    fn allowlist_paths_are_canonicalised_through_symlinks() {
        let base =
            std::env::temp_dir().join(format!("raxor-sandbox-link-{}", raxor_core::new_id()));
        let real = base.join("real");
        std::fs::create_dir_all(&real).unwrap();
        let link = base.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let executor = SandboxExecutor::new(SandboxPolicy::default());
        let mut req = request();
        req.cwd = link.clone();
        req.fs.read_write = vec![link.clone()];
        let prepared = executor
            .prepare_with_backend(
                &req,
                ResolvedBackend::SandboxExec,
                Some(PathBuf::from("/usr/bin/sandbox-exec")),
            )
            .unwrap();
        let profile = prepared
            .command
            .as_std()
            .get_args()
            .nth(1)
            .unwrap()
            .to_string_lossy()
            .to_string();
        assert!(
            profile.contains(&canonical(&real).display().to_string()),
            "canonical path in profile: {profile}"
        );
        assert!(
            !profile.contains(&link.display().to_string()),
            "symlink path must not widen the grant: {profile}"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn missing_allowlist_path_is_an_error_not_a_guess() {
        let executor = SandboxExecutor::new(SandboxPolicy::default());
        let mut req = request();
        req.fs.read_write = vec![PathBuf::from("/definitely/not/here-raxor")];
        assert!(executor
            .prepare_with_backend(
                &req,
                ResolvedBackend::Bwrap,
                Some(PathBuf::from("/usr/bin/bwrap")),
            )
            .is_err());
    }

    #[test]
    fn rlimit_plan_covers_cpu_memory_file_processes() {
        let plan = rlimit_plan(Quotas::default());
        let names: Vec<&str> = plan.iter().map(|p| p.resource).collect();
        assert_eq!(
            names,
            [
                "cpu_secs",
                "memory_bytes",
                "max_file_bytes",
                "max_open_files",
                "max_processes",
                "core_bytes"
            ]
        );
        assert!(
            plan.iter()
                .find(|p| p.resource == "cpu_secs")
                .unwrap()
                .critical
        );
    }

    #[cfg(unix)]
    #[test]
    fn quotas_apply_to_a_spawned_child() {
        use std::os::unix::process::CommandExt;
        let quotas = Quotas {
            cpu_secs: 7,
            max_open_files: 128,
            ..Quotas::default()
        };
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", "ulimit -t; ulimit -n"]);
        // SAFETY: same closure the executor installs.
        unsafe {
            cmd.pre_exec(quota_pre_exec(quotas));
        }
        let out = cmd.output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert_eq!(text.trim(), "7\n128", "ulimit output: {text}");
    }

    #[test]
    fn status_json_reports_policy_and_escape_gate() {
        let status = SandboxPolicy::default().status_json();
        assert_eq!(status["configured_backend"], "none");
        assert_eq!(status["resolved_backend"], "none");
        assert_eq!(status["network_policy"], "deny");
        assert!(status["escape_gate"]
            .as_str()
            .unwrap()
            .contains("BLOCKED-ON-MAC"));
        let required = policy_from(&[("RAXOR_SANDBOX_REQUIRE", "1")]).status_json();
        assert!(required["resolved_backend"].is_null());
        assert!(required["resolution_error"]
            .as_str()
            .unwrap()
            .contains("refusing to run unsandboxed"));
    }
}
