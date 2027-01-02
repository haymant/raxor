use crate::config::Config;

/// Shared entry for both binaries: `raxor` (user-facing) and
/// `raxor-server` (Docker/Tauri/CI compatibility).
pub async fn run() -> anyhow::Result<()> {
    // C2: stdio MCP server for host frontend tools, spawned by the
    // ACP agent from session/new mcpServers. Checked before tracing
    // init: stdout is the MCP wire and must stay clean NDJSON.
    if std::env::args().nth(1).as_deref() == Some("frontend-mcp") {
        return crate::frontend_mcp::run_stdio().await;
    }
    // Distribution setup/registry CLI (docs/DISTRIBUTION.md).
    // Before tracing init so `--json` output stays clean.
    {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if matches!(
            args.first().map(String::as_str),
            Some("setup" | "--setup" | "registry")
        ) {
            if args.iter().any(|a| a == "--help" || a == "-h") {
                println!("{}", crate::distribution::CLI_HELP);
                return Ok(());
            }
            let code = crate::distribution::run_cli(&args, Config::from_env()).await?;
            std::process::exit(code);
        }
    }
    // HITL handoff CLI (docs/HITL-HANDOFF.md): direct lake-file
    // access, before tracing so export output stays clean.
    {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if args.first().map(String::as_str) == Some("handoff") {
            if args.iter().any(|a| a == "--help" || a == "-h") && args.get(1).is_none() {
                println!("{}", crate::handoff::CLI_HELP);
                return Ok(());
            }
            let cfg = Config::from_env();
            let lake_dir = Config::absolutize(&cfg.lake_dir);
            std::process::exit(crate::handoff::run_cli(&args, &lake_dir));
        }
    }
    // `raxor workflow params resolve [--dsl path] "/r[name] prompt"`:
    // resolved-params preview (explicit > inferred >
    // language_default > default), no
    // server/DB needed. Before tracing so JSON stays clean.
    {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if args.first().map(String::as_str) == Some("workflow") {
            if args.get(1).map(String::as_str) == Some("params")
                && args.get(2).map(String::as_str) == Some("resolve")
            {
                std::process::exit(crate::slash_workflow::run_params_resolve_cli(&args[3..]));
            }
            eprintln!(
                "Usage: raxor workflow params resolve [--dsl <workflow.raxor>] \"/r[workflow] prompt\""
            );
            std::process::exit(2);
        }
    }
    if std::env::args().any(|a| a == "--help" || a == "-h") {
        println!(
            "raxor [--proxy] [--opencode] [--copilot] ... [--port N]\n\
             raxor setup [--config raxor.yaml] [--skills URL] [--handlers URL|/local/repo|file:///local/repo]\n\
             \x20           [--mcp URL] [--workflows URL] [--presets URL] [--dry-run] [--confirm]\n\
             raxor registry list|add|sync|confirm|disable|remove|resolve ...\n\
             raxor handoff create|list|export|import|reject ...  (docs/HITL-HANDOFF.md)\n\
             raxor workflow params resolve [--dsl file] \"/r[nip-video-maker] ...\"\n\
             \n\
             One command serves UI (embedded when built) + API + proxy:\n\
             \x20 raxor --proxy --port 8787   then open http://127.0.0.1:8787\n\
             \n\
             Proxy gateway (one tunnel for ACP agents + local models):\n\
             \x20 --proxy              enable /acp/v1/<agent> + /v1/* gateway\n\
             \x20 --llm-url URL        default OpenAI-compatible upstream\n\
             \x20                      (default http://127.0.0.1:8888, Unsloth)\n\
             \x20 --llm name=url       named upstream, routed by model prefix\n\
             \x20 --llm-key env:VAR    upstream Bearer token from env var\n\
             \x20                      (preferred; e.g. env:UNSLOTH_TOKEN).\n\
             \x20                      Literal token also accepted. Repeatable\n\
             \x20                      as --llm-key name=env:VAR for named routes.\n\
             \x20                      Callers use the RAXOR key only; the local\n\
             \x20                      model token never leaves this host.\n\
             \x20 --port N             bind 0.0.0.0:N"
        );
        return Ok(());
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    // ACP proxy mode flags: --proxy enables the gateway;
    // --opencode/--copilot/--qwen/--kimi/--kilo/--cline/--goose/--vibe/--antigravity/--amp/--cursor/--claude/--codex
    // select preset CLIs to proxy (none = all presets whose
    // CLI is on PATH). RAXOR spawns their ACP stdio itself;
    // users only install + log in to the CLI.
    {
        let args: Vec<String> = std::env::args().collect();
        let presets = [
            "opencode",
            "copilot",
            "qwen",
            "kimi",
            "kilo",
            "cline",
            "goose",
            "vibe",
            "antigravity",
            "amp",
            "cursor",
            "claude",
            "codex",
        ];
        let selected: Vec<&str> = presets
            .iter()
            .copied()
            .filter(|p| args.iter().any(|a| a == &format!("--{p}")))
            .collect();
        // --port N / --port=N: customise exposed port
        // (overrides RAXOR_BIND/PORT; binds 0.0.0.0 so PaaS/
        // tunnel/LAN clients can reach it).
        for (i, a) in args.iter().enumerate() {
            let port = a
                .strip_prefix("--port=")
                .map(|s| s.to_string())
                .or_else(|| {
                    if a == "--port" {
                        args.get(i + 1).cloned()
                    } else {
                        None
                    }
                });
            if let Some(port) = port {
                if port.parse::<u16>().is_ok() {
                    std::env::set_var("RAXOR_BIND", format!("0.0.0.0:{port}"));
                } else {
                    eprintln!("ignoring invalid --port value: {port}");
                }
            }
        }
        // --llm-url URL / --llm name=url / --llm-key env:VAR:
        // OpenAI-compatible
        // LLM proxy upstreams on the same gateway (one tunnel
        // for ACP agents + local models). Like a preset flag,
        // an --llm flag also enables proxy mode.
        let llm_flags = crate::llm_proxy::apply_llm_cli_args(&args);
        if args.iter().any(|a| a == "--proxy") || !selected.is_empty() || llm_flags {
            std::env::set_var("RAXOR_ACP_PROXY", "1");
            if !selected.is_empty() {
                std::env::set_var("RAXOR_PROXY_AGENTS", selected.join(","));
            }
        }
    }
    let cfg = Config::from_env();
    match std::env::args().nth(1).as_deref() {
        Some("migrate") => {
            let pool = crate::db::connect(&cfg).await?;
            crate::db::migrate(&pool, &cfg).await?;
            println!("migrations applied");
        }
        Some("migrate-status") => {
            let pool = crate::db::connect(&cfg).await?;
            let rows = crate::db::fetch_all(
                &pool,
                "SELECT * FROM schema_migrations ORDER BY version",
                &[],
            )
            .await
            .unwrap_or_default();
            for r in rows {
                println!(
                    "{} {}",
                    r["version"].as_str().unwrap_or("?"),
                    r["applied_at"].as_str().unwrap_or("")
                );
            }
        }
        _ => crate::serve(cfg).await?,
    }
    Ok(())
}
