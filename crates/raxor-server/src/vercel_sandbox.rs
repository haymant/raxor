//! Vercel Sandbox REST backend (docs/SERVERLESS.md):
//! agent outside, tools inside. Named persistent sandbox per
//! conversation; bash via runCommand API. Enabled when
//! RAXOR_VERCEL_SANDBOX_TOKEN + RAXOR_VERCEL_TEAM_ID set;
//! otherwise local workspace tools remain authoritative.
use serde_json::{json, Value};

pub fn enabled() -> bool {
    std::env::var("RAXOR_VERCEL_SANDBOX_TOKEN")
        .map(|v| !v.is_empty())
        .unwrap_or(false)
}

fn api_base() -> String {
    std::env::var("RAXOR_VERCEL_SANDBOX_API").unwrap_or_else(|_| "https://api.vercel.com".into())
}

async fn call(method: reqwest::Method, path: &str, body: Option<Value>) -> anyhow::Result<Value> {
    let token = std::env::var("RAXOR_VERCEL_SANDBOX_TOKEN")?;
    let team = std::env::var("RAXOR_VERCEL_TEAM_ID").unwrap_or_default();
    let url = format!(
        "{}{}{}",
        api_base(),
        path,
        if team.is_empty() {
            String::new()
        } else {
            format!("?teamId={team}")
        }
    );
    let mut req = reqwest::Client::new()
        .request(method, url)
        .bearer_auth(token);
    if let Some(body) = body {
        req = req
            .header("content-type", "application/json")
            .body(body.to_string());
    }
    let res = req.send().await?;
    let status = res.status();
    let text = res.text().await.unwrap_or_default();
    if !status.is_success() {
        anyhow::bail!("vercel sandbox {status}: {text}");
    }
    Ok(serde_json::from_str(&text).unwrap_or(json!({})))
}

/// Create-or-connect named sandbox, run bash, return output.
pub async fn bash(conversation_id: &str, command: &str) -> anyhow::Result<Value> {
    let name = format!(
        "raxor-{}",
        &conversation_id[..conversation_id.len().min(40)]
    );
    // Create (idempotent by name on Vercel side); ignore
    // already-exists style failures, connect by name after.
    let _ = call(
        reqwest::Method::POST,
        "/v1/sandboxes",
        Some(json!({"name": name, "runtime": "node24",
            "timeout": 1_800_000})),
    )
    .await;
    let out = call(
        reqwest::Method::POST,
        &format!("/v1/sandboxes/{name}/commands"),
        Some(json!({"command": "bash",
            "args": ["-lc", command]})),
    )
    .await?;
    Ok(json!({
        "sandbox": name,
        "stdout": out["stdout"].as_str().unwrap_or(""),
        "stderr": out["stderr"].as_str().unwrap_or(""),
        "exitCode": out["exitCode"].as_i64().unwrap_or(0),
    }))
}
