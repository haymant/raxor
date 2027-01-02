use crate::config::Config;
use raxor_core::{hash_token, new_id, now_rfc3339};
use serde_json::{json, Value};
use sqlx::{AnyPool, Column, Row};

pub type Db = AnyPool;

const SQLITE_MIGRATIONS: &[(&str, &str)] = &[
    (
        "0001_init",
        include_str!("../../../migrations/sqlite/0001_init.sql"),
    ),
    (
        "0002_message_feedback",
        include_str!("../../../migrations/sqlite/0002_message_feedback.sql"),
    ),
    (
        "0003_message_parts_session_state",
        include_str!("../../../migrations/sqlite/0003_message_parts_session_state.sql"),
    ),
    (
        "0004_session_cwd",
        include_str!("../../../migrations/sqlite/0004_session_cwd.sql"),
    ),
    (
        "0005_elicitations",
        include_str!("../../../migrations/sqlite/0005_elicitations.sql"),
    ),
    (
        "0006_title_source",
        include_str!("../../../migrations/sqlite/0006_title_source.sql"),
    ),
    (
        "0007_effect_resolution_audit",
        include_str!("../../../migrations/sqlite/0007_effect_resolution_audit.sql"),
    ),
    (
        "0008_usage_events",
        include_str!("../../../migrations/sqlite/0008_usage_events.sql"),
    ),
    (
        "0009_saved_prompts",
        include_str!("../../../migrations/sqlite/0009_saved_prompts.sql"),
    ),
    (
        "0010_message_branches",
        include_str!("../../../migrations/sqlite/0010_message_branches.sql"),
    ),
    (
        "0011_workflow_execution",
        include_str!("../../../migrations/sqlite/0011_workflow_execution.sql"),
    ),
    (
        "0012_workflow_agent_pilot",
        include_str!("../../../migrations/sqlite/0012_workflow_agent_pilot.sql"),
    ),
    (
        "0013_workflow_conversion",
        include_str!("../../../migrations/sqlite/0013_workflow_conversion.sql"),
    ),
    (
        "0014_usage_records",
        include_str!("../../../migrations/sqlite/0014_usage_records.sql"),
    ),
    (
        "0015_timing_resources",
        include_str!("../../../migrations/sqlite/0015_timing_resources.sql"),
    ),
    (
        "0016_admission",
        include_str!("../../../migrations/sqlite/0016_admission.sql"),
    ),
    (
        "0017_profile_executor",
        include_str!("../../../migrations/sqlite/0017_profile_executor.sql"),
    ),
    (
        "0018_handler_registry",
        include_str!("../../../migrations/sqlite/0018_handler_registry.sql"),
    ),
    (
        "0019_profile_llm",
        include_str!("../../../migrations/sqlite/0019_profile_llm.sql"),
    ),
    (
        "0020_profile_llm_tools",
        include_str!("../../../migrations/sqlite/0020_profile_llm_tools.sql"),
    ),
    (
        "0021_workflow_dry_run",
        include_str!("../../../migrations/sqlite/0021_workflow_dry_run.sql"),
    ),
    (
        "0022_workflow_autonomous_conversion",
        include_str!("../../../migrations/sqlite/0022_workflow_autonomous_conversion.sql"),
    ),
    (
        "0023_rsi_r3",
        include_str!("../../../migrations/sqlite/0023_rsi_r3.sql"),
    ),
    (
        "0024_rsi_r5_packages",
        include_str!("../../../migrations/sqlite/0024_rsi_r5_packages.sql"),
    ),
    (
        "0025_rsi_r6_services",
        include_str!("../../../migrations/sqlite/0025_rsi_r6_services.sql"),
    ),
    (
        "0026_rsi_r7_marketplace",
        include_str!("../../../migrations/sqlite/0026_rsi_r7_marketplace.sql"),
    ),
    (
        "0027_workflow_contracts",
        include_str!("../../../migrations/sqlite/0027_workflow_contracts.sql"),
    ),
    (
        "0028_token_lake_subworkflow",
        include_str!("../../../migrations/sqlite/0028_token_lake_subworkflow.sql"),
    ),
    (
        "0029_message_history_page",
        include_str!("../../../migrations/sqlite/0029_message_history_page.sql"),
    ),
    (
        "0030_profile_auto",
        include_str!("../../../migrations/sqlite/0030_profile_auto.sql"),
    ),
    (
        "0031_llm_headers",
        include_str!("../../../migrations/sqlite/0031_llm_headers.sql"),
    ),
    (
        "0032_rsi_knowledge",
        include_str!("../../../migrations/sqlite/0032_rsi_knowledge.sql"),
    ),
    (
        "0033_run_signals",
        include_str!("../../../migrations/sqlite/0033_run_signals.sql"),
    ),
    (
        "0034_sole_execution",
        include_str!("../../../migrations/sqlite/0034_sole_execution.sql"),
    ),
    (
        "0035_task_metrics",
        include_str!("../../../migrations/sqlite/0035_task_metrics.sql"),
    ),
    (
        "0036_task_taxonomy_routing",
        include_str!("../../../migrations/sqlite/0036_task_taxonomy_routing.sql"),
    ),
    (
        "0037_task_specific_metrics",
        include_str!("../../../migrations/sqlite/0037_task_specific_metrics.sql"),
    ),
    (
        "0038_assignment_granularity",
        include_str!("../../../migrations/sqlite/0038_assignment_granularity.sql"),
    ),
];
const POSTGRES_MIGRATIONS: &[(&str, &str)] = &[
    (
        "0001_init",
        include_str!("../../../migrations/postgres/0001_init.sql"),
    ),
    (
        "0002_message_feedback",
        include_str!("../../../migrations/postgres/0002_message_feedback.sql"),
    ),
    (
        "0003_message_parts_session_state",
        include_str!("../../../migrations/postgres/0003_message_parts_session_state.sql"),
    ),
    (
        "0004_session_cwd",
        include_str!("../../../migrations/postgres/0004_session_cwd.sql"),
    ),
    (
        "0005_elicitations",
        include_str!("../../../migrations/postgres/0005_elicitations.sql"),
    ),
    (
        "0006_title_source",
        include_str!("../../../migrations/postgres/0006_title_source.sql"),
    ),
    (
        "0007_effect_resolution_audit",
        include_str!("../../../migrations/postgres/0007_effect_resolution_audit.sql"),
    ),
    (
        "0008_usage_events",
        include_str!("../../../migrations/postgres/0008_usage_events.sql"),
    ),
    (
        "0009_saved_prompts",
        include_str!("../../../migrations/postgres/0009_saved_prompts.sql"),
    ),
    (
        "0010_message_branches",
        include_str!("../../../migrations/postgres/0010_message_branches.sql"),
    ),
    (
        "0011_workflow_execution",
        include_str!("../../../migrations/postgres/0011_workflow_execution.sql"),
    ),
    (
        "0012_workflow_agent_pilot",
        include_str!("../../../migrations/postgres/0012_workflow_agent_pilot.sql"),
    ),
    (
        "0013_workflow_conversion",
        include_str!("../../../migrations/postgres/0013_workflow_conversion.sql"),
    ),
    (
        "0014_usage_records",
        include_str!("../../../migrations/postgres/0014_usage_records.sql"),
    ),
    (
        "0015_timing_resources",
        include_str!("../../../migrations/postgres/0015_timing_resources.sql"),
    ),
    (
        "0016_admission",
        include_str!("../../../migrations/postgres/0016_admission.sql"),
    ),
    (
        "0017_profile_executor",
        include_str!("../../../migrations/postgres/0017_profile_executor.sql"),
    ),
    (
        "0018_handler_registry",
        include_str!("../../../migrations/postgres/0018_handler_registry.sql"),
    ),
    (
        "0019_profile_llm",
        include_str!("../../../migrations/postgres/0019_profile_llm.sql"),
    ),
    (
        "0020_profile_llm_tools",
        include_str!("../../../migrations/postgres/0020_profile_llm_tools.sql"),
    ),
    (
        "0021_workflow_dry_run",
        include_str!("../../../migrations/postgres/0021_workflow_dry_run.sql"),
    ),
    (
        "0022_workflow_autonomous_conversion",
        include_str!("../../../migrations/postgres/0022_workflow_autonomous_conversion.sql"),
    ),
    (
        "0023_rsi_r3",
        include_str!("../../../migrations/postgres/0023_rsi_r3.sql"),
    ),
    (
        "0024_rsi_r5_packages",
        include_str!("../../../migrations/postgres/0024_rsi_r5_packages.sql"),
    ),
    (
        "0025_rsi_r6_services",
        include_str!("../../../migrations/postgres/0025_rsi_r6_services.sql"),
    ),
    (
        "0026_rsi_r7_marketplace",
        include_str!("../../../migrations/postgres/0026_rsi_r7_marketplace.sql"),
    ),
    (
        "0027_workflow_contracts",
        include_str!("../../../migrations/postgres/0027_workflow_contracts.sql"),
    ),
    (
        "0028_token_lake_subworkflow",
        include_str!("../../../migrations/postgres/0028_token_lake_subworkflow.sql"),
    ),
    (
        "0029_message_history_page",
        include_str!("../../../migrations/postgres/0029_message_history_page.sql"),
    ),
    (
        "0030_profile_auto",
        include_str!("../../../migrations/postgres/0030_profile_auto.sql"),
    ),
    (
        "0031_llm_headers",
        include_str!("../../../migrations/postgres/0031_llm_headers.sql"),
    ),
    (
        "0032_rsi_knowledge",
        include_str!("../../../migrations/postgres/0032_rsi_knowledge.sql"),
    ),
    (
        "0033_run_signals",
        include_str!("../../../migrations/postgres/0033_run_signals.sql"),
    ),
    (
        "0034_sole_execution",
        include_str!("../../../migrations/postgres/0034_sole_execution.sql"),
    ),
    (
        "0035_task_metrics",
        include_str!("../../../migrations/postgres/0035_task_metrics.sql"),
    ),
    (
        "0036_task_taxonomy_routing",
        include_str!("../../../migrations/postgres/0036_task_taxonomy_routing.sql"),
    ),
    (
        "0037_task_specific_metrics",
        include_str!("../../../migrations/postgres/0037_task_specific_metrics.sql"),
    ),
    (
        "0038_assignment_granularity",
        include_str!("../../../migrations/postgres/0038_assignment_granularity.sql"),
    ),
];

pub async fn connect(cfg: &Config) -> anyhow::Result<Db> {
    sqlx::any::install_default_drivers();
    std::fs::create_dir_all(&cfg.lake_dir)?;
    let mut url = cfg.database_url.clone();
    if url.starts_with("sqlite://") && !url.contains("mode=") {
        // Ensure parent dir exists for file DBs.
        let path = url
            .trim_start_matches("sqlite://")
            .split('?')
            .next()
            .unwrap_or("");
        if let Some(parent) = std::path::Path::new(path).parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        url = format!("{url}?mode=rwc");
    }
    // SQLite concurrency: the workflow executor, subagent children,
    // SSE/polling snapshot reads (run_snapshot holds a read
    // transaction) and UI writes all hit one file. In the default
    // rollback-journal mode readers block writers and vice versa, so
    // under load requests fail with "database is locked" (code 5) —
    // observed as failed subagent-dispatch transitions, a run-status
    // poll that gave up, and profile creates that hung. WAL lets
    // readers and one writer proceed concurrently; busy_timeout
    // makes the remaining writer/writer contention wait instead of
    // erroring; synchronous=NORMAL is the WAL-safe pairing (still
    // durable across app crashes, only an OS crash/power loss can
    // lose the last transactions).
    let sqlite = url.starts_with("sqlite:");
    let mut options = sqlx::any::AnyPoolOptions::new().max_connections(5);
    if sqlite {
        options = options.after_connect(|conn, _meta| {
            Box::pin(async move {
                use sqlx::Executor;
                conn.execute("PRAGMA busy_timeout = 15000").await?;
                conn.execute("PRAGMA synchronous = NORMAL").await?;
                Ok(())
            })
        });
    }
    let pool = options.connect(&url).await?;
    if sqlite && !url.contains(":memory:") {
        // journal_mode is persistent in the DB header, so set it once
        // here (before migrations / any concurrent traffic) rather
        // than on every pooled connection: switching modes needs an
        // exclusive lock that busy_timeout cannot wait on. Best
        // effort — a second process holding the DB open in rollback
        // mode must not stop this server from starting.
        match sqlx::query_scalar::<_, String>("PRAGMA journal_mode = WAL")
            .fetch_one(&pool)
            .await
        {
            Ok(mode) if mode.eq_ignore_ascii_case("wal") => {}
            Ok(mode) => tracing::warn!(
                "sqlite journal_mode stayed {mode}; concurrent workflow \
                 writes may hit database-locked errors"
            ),
            Err(e) => tracing::warn!(
                "could not enable sqlite WAL ({e}); concurrent workflow \
                 writes may hit database-locked errors"
            ),
        }
    }
    Ok(pool)
}

/// True when the pool talks to Postgres (vs SQLite).
pub fn is_postgres(pool: &Db) -> bool {
    matches!(
        pool.connect_options().database_url.scheme(),
        "postgres" | "postgresql"
    )
}

/// Translate `?` bind placeholders to Postgres `$n` form. SQL in this crate is
/// written once with `?` placeholders; sqlx's Any driver does not translate
/// them, and Postgres rejects `?` with a syntax error. `?` inside single-quoted
/// string literals is left alone.
pub fn translate<'a>(pool: &Db, sql: &'a str) -> std::borrow::Cow<'a, str> {
    translate_for(sql, is_postgres(pool))
}

pub fn translate_for(sql: &str, postgres: bool) -> std::borrow::Cow<'_, str> {
    if !postgres || !sql.contains('?') {
        return std::borrow::Cow::Borrowed(sql);
    }
    let mut out = String::with_capacity(sql.len() + 8);
    let mut n = 0usize;
    let mut in_str = false;
    let mut chars = sql.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                out.push(c);
                if in_str && chars.peek() == Some(&'\'') {
                    out.push(chars.next().unwrap());
                } else {
                    in_str = !in_str;
                }
            }
            '?' if !in_str => {
                n += 1;
                out.push('$');
                out.push_str(&n.to_string());
            }
            _ => out.push(c),
        }
    }
    std::borrow::Cow::Owned(out)
}

pub async fn migrate(pool: &Db, cfg: &Config) -> anyhow::Result<()> {
    let migrations = if cfg.is_postgres() {
        POSTGRES_MIGRATIONS
    } else {
        SQLITE_MIGRATIONS
    };
    // Version-gated: 0003+ use ALTER TABLE, which is not idempotent in
    // SQLite, so applied migrations must not re-run. (0001/0002 are
    // IF NOT EXISTS and were recorded on every previous startup.)
    // Serverless: concurrent cold starts must not race
    // migrations. Postgres advisory lock serializes them;
    // idempotent DDL (IF NOT EXISTS) covers partial applies.
    if cfg.is_postgres() {
        let _ = sqlx::query("SELECT pg_advisory_lock(727272)")
            .execute(pool)
            .await;
    }
    let applied: std::collections::HashSet<String> =
        sqlx::query_scalar::<_, String>("SELECT version FROM schema_migrations")
            .fetch_all(pool)
            .await
            .unwrap_or_default()
            .into_iter()
            .collect();
    for (version, sql) in migrations {
        if applied.contains(*version) {
            continue;
        }
        sqlx::raw_sql(sql).execute(pool).await?;
        sqlx::query(&translate(pool, "INSERT INTO schema_migrations (version, applied_at) VALUES (?, ?) ON CONFLICT(version) DO NOTHING"))
            .bind(version)
            .bind(now_rfc3339())
            .execute(pool)
            .await
            .ok();
    }
    seed(pool, cfg).await?;
    if cfg.is_postgres() {
        let _ = sqlx::query("SELECT pg_advisory_unlock(727272)")
            .execute(pool)
            .await;
    }
    Ok(())
}

async fn seed(pool: &Db, cfg: &Config) -> anyhow::Result<()> {
    let now = now_rfc3339();
    let platform = if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        "linux"
    };
    exec_ignore(pool, "INSERT INTO execution_hosts (id, kind, name, platform, status, created_at, updated_at) VALUES ('local','local','Local host',?,'active',?,?)", &[platform.into(), now.clone().into(), now.clone().into()]).await;
    exec_ignore(pool, "INSERT INTO agents (id,name,transport,command,args_json,enabled,created_at,updated_at) VALUES ('fake','Fake ACP agent (deterministic)','stdio',?,'[]',1,?,?)", &[cfg.fake_agent_bin.clone().into(), now.clone().into(), now.clone().into()]).await;
    exec_ignore(pool, "INSERT INTO agents (id,name,transport,command,args_json,enabled,created_at,updated_at) VALUES ('copilot','GitHub Copilot CLI','stdio','copilot','[\"--acp\",\"--stdio\"]',1,?,?)", &[now.clone().into(), now.clone().into()]).await;
    // OpenCode ACP: `opencode acp` stdio nd-JSON, protocol v1
    // (opencode.ai/docs/cli/acp). Prereq on host: opencode CLI on
    // PATH + `opencode auth login` done; cwd comes from workspace
    // binding at session/new, same as Copilot.
    exec_ignore(pool, "INSERT INTO agents (id,name,transport,command,args_json,enabled,created_at,updated_at) VALUES ('opencode','OpenCode','stdio','opencode','[\"acp\"]',1,?,?)", &[now.clone().into(), now.clone().into()]).await;
    exec_ignore(pool, "INSERT INTO approval_policies (id,revision,name,rules_json,created_at) VALUES ('default',1,'Default','{\"readOnly\":\"allow\",\"mutating\":\"approval\",\"shell\":\"approval\",\"network\":\"approval\",\"extraDir\":\"approval\"}',?)", &[now.clone().into()]).await;
    exec_ignore(pool, "INSERT INTO profiles (id,revision,name,agent_id,approval_policy_id,created_at,updated_at) VALUES ('default',1,'Default (fake agent)','fake','default',?,?)", &[now.clone().into(), now.clone().into()]).await;
    // Seeded workflow example (workflows on by default): the
    // system-owned `latest-file-first-row` template, published
    // revision 1, plus the `workflow-latest-file` workflow profile
    // pointing at it (latest-revision policy). Idempotent: fixed
    // ids + insert-or-ignore, so restarts and user edits (profile
    // revision 2+, template revisions 2+) are never clobbered.
    // exec_ignore also covers a pre-0011/0017 database where the
    // workflow/profile-executor tables or columns do not exist yet
    // (seed runs after migrations, so this is only belt-and-braces
    // for partially migrated stores). System-owned templates are
    // readable/launchable by every owner but not mutable by them
    // (see workflows::owned_template).
    if cfg.workflows_enabled {
        let def = raxor_workflow::template::latest_file_first_row_definition(".", false);
        let definition_json = serde_json::to_string(&def).unwrap_or_default();
        let content_hash = raxor_workflow::template::template_content_hash(&def);
        exec_ignore(pool, "INSERT INTO workflow_templates (id,owner_id,name,description,created_at,updated_at) VALUES ('latest-file-first-row','system','Latest file · first row','Seeded example: first line of the most recently modified file in the bound workspace (params: directory, recursive). Read-only; the workspace binding is the grant.',?,?)", &[now.clone().into(), now.clone().into()]).await;
        exec_ignore(pool, "INSERT INTO workflow_template_revisions (id,workflow_template_id,revision,schema_version,definition_json,content_hash,status,provenance_json,created_by,created_at,published_at) VALUES ('latest-file-first-row-rev1','latest-file-first-row',1,?,?,?, 'published',?, 'system',?,?)",
            &[def.schema_version.clone().into(), definition_json.into(), content_hash.into(),
              json!({"source": "seed", "example": true}).to_string().into(),
              now.clone().into(), now.clone().into()]).await;
        exec_ignore(pool, "INSERT INTO profiles (id,revision,name,description,agent_id,workflow_template_id,executor_kind,workflow_revision_policy,approval_policy_id,created_at,updated_at) VALUES ('workflow-latest-file',1,'Workflow · Latest file first row','Runs the latest-file-first-row workflow template instead of an ACP agent.','', 'latest-file-first-row','workflow','latest','default',?,?)", &[now.clone().into(), now.clone().into()]).await;
    }
    // Env bootstrap keys: id:sha256hex:scope+scope[:expires_at], comma-separated.
    if let Some(spec) = &cfg.bootstrap_keys_env {
        for entry in spec.split(',').filter(|s| !s.trim().is_empty()) {
            let parts: Vec<&str> = entry.trim().split(':').collect();
            if parts.len() >= 3 {
                let scopes: Vec<&str> = parts[2].split('+').collect();
                exec_ignore(pool, "INSERT INTO api_keys (id,name,token_hash,scopes_json,expires_at,created_at) VALUES (?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET token_hash=EXCLUDED.token_hash, scopes_json=EXCLUDED.scopes_json, expires_at=EXCLUDED.expires_at",
                    &[parts[0].into(), "env-bootstrap".into(), parts[1].into(),
                      serde_json::to_string(&scopes)?.into(),
                      parts.get(3).map(|s| Value::String(s.to_string())).unwrap_or(Value::Null),
                      now.clone().into()]).await;
            }
        }
    }
    // First-run bootstrap key if no keys exist at all.
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM api_keys")
        .fetch_one(pool)
        .await
        .unwrap_or(0);
    if count == 0 {
        let token = format!(
            "rx_{}{}",
            new_id().replace('-', ""),
            new_id().replace('-', "")
        );
        sqlx::query(&translate(
            pool,
            "INSERT INTO api_keys (id,name,token_hash,scopes_json,created_at) VALUES (?,?,?,?,?) ON CONFLICT(id) DO NOTHING",
        ))
        .bind("bootstrap")
        .bind("bootstrap")
        .bind(hash_token(&token))
        .bind("[\"read\",\"run\",\"approve\",\"admin\"]")
        .bind(&now)
        .execute(pool)
        .await?;
        let path = cfg.lake_dir.join("bootstrap-api-key.txt");
        std::fs::write(&path, format!("{token}\n"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        }
        tracing::info!("bootstrap API key written to {}", path.display());
    }
    Ok(())
}

pub async fn exec_ignore(pool: &Db, sql: &str, binds: &[Value]) {
    let sql = translate(pool, sql);
    let mut q = sqlx::query(&sql);
    for b in binds {
        q = bind_value(q, b);
    }
    let _ = q.execute(pool).await;
}

pub fn bind_value<'q>(
    q: sqlx::query::Query<'q, sqlx::Any, sqlx::any::AnyArguments<'q>>,
    v: &'q Value,
) -> sqlx::query::Query<'q, sqlx::Any, sqlx::any::AnyArguments<'q>> {
    match v {
        Value::Null => q.bind(Option::<String>::None),
        Value::Bool(b) => q.bind(if *b { 1i64 } else { 0i64 }),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                q.bind(i)
            } else {
                q.bind(n.as_f64().unwrap_or(0.0))
            }
        }
        Value::String(s) => q.bind(s.clone()),
        other => q.bind(other.to_string()),
    }
}

pub fn row_to_json(row: &sqlx::any::AnyRow) -> Value {
    let mut map = serde_json::Map::new();
    for col in row.columns() {
        let name = col.name();
        let v: Value = if let Ok(Some(s)) = row.try_get::<Option<String>, &str>(name) {
            // Expand *_json / policy_json columns back into JSON values.
            if name.ends_with("_json") {
                serde_json::from_str(&s).unwrap_or(Value::String(s))
            } else {
                Value::String(s)
            }
        } else if let Ok(Some(i)) = row.try_get::<Option<i64>, &str>(name) {
            json!(i)
        } else if let Ok(Some(f)) = row.try_get::<Option<f64>, &str>(name) {
            json!(f)
        } else {
            Value::Null
        };
        // Present *_json columns without the suffix in API JSON, except keep
        // original too for round-tripping.
        map.insert(name.to_string(), v);
    }
    Value::Object(map)
}

pub async fn fetch_all(pool: &Db, sql: &str, binds: &[Value]) -> anyhow::Result<Vec<Value>> {
    let sql = translate(pool, sql);
    let mut q = sqlx::query(&sql);
    for b in binds {
        q = bind_value(q, b);
    }
    let rows = q.fetch_all(pool).await?;
    Ok(rows.iter().map(row_to_json).collect())
}

pub async fn fetch_one(pool: &Db, sql: &str, binds: &[Value]) -> anyhow::Result<Option<Value>> {
    let sql = translate(pool, sql);
    let mut q = sqlx::query(&sql);
    for b in binds {
        q = bind_value(q, b);
    }
    let row = q.fetch_optional(pool).await?;
    Ok(row.as_ref().map(row_to_json))
}

pub async fn execute(pool: &Db, sql: &str, binds: &[Value]) -> anyhow::Result<u64> {
    let sql = translate(pool, sql);
    let mut q = sqlx::query(&sql);
    for b in binds {
        q = bind_value(q, b);
    }
    Ok(q.execute(pool).await?.rows_affected())
}

#[cfg(test)]
mod tests {
    use super::translate_for;

    #[test]
    fn postgres_placeholders_numbered() {
        assert_eq!(
            translate_for("INSERT INTO t (a,b) VALUES (?,?)", true),
            "INSERT INTO t (a,b) VALUES ($1,$2)"
        );
        assert_eq!(
            translate_for("SELECT * FROM t WHERE x='?' AND y=? AND z='it''s ?'", true),
            "SELECT * FROM t WHERE x='?' AND y=$1 AND z='it''s ?'"
        );
        assert_eq!(translate_for("SELECT ?", false), "SELECT ?");
    }
}
