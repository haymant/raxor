//! RSI R7 federated marketplace (docs/MARKETPLACE.md): discovery
//! over owner-configured index sources — a git repo (local path,
//! bare repo, file://, https/ssh remote), a local index file, or
//! an http(s) index URL. No central hosting: anyone can publish
//! a `raxor.marketplace-index.v1` JSON next to their R5 signed
//! bundles, and owners add the sources they choose to trust for
//! *discovery* (never for install — install is the R5 grant
//! review over the exact fetched bundle, with signer/digest/
//! declared-capability provenance from the bundle itself).
//!
//! Refresh fetches the index and every referenced bundle,
//! cross-checks index claims (name/version/digest/signer)
//! against the bundle, validates the bundle (R5 rules), and
//! caches verified provenance in `marketplace_entries`.
//! Discovery/search reads the cache. A failed refresh keeps the
//! previous cache and records the error — stale data is labelled
//! stale, never silently emptied, and refresh/discovery/preview
//! never install anything.
use crate::auth::AuthIdentity;
use crate::db::{execute, fetch_all, fetch_one};
use crate::handler_registry::{git, validate_branch, validate_git_source, GitOutput};
use crate::routes::{err, not_found, ApiError, ApiResult};
use crate::workflows::{gate, owner};
use crate::AppState;
use axum::{
    extract::{Extension, Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use raxor_core::{new_id, now_rfc3339};
use raxor_workflow::marketplace::{
    compare_versions, cross_check, declared_effects_summary, entry_errors, entry_matches,
    parse_index, trust_label, trust_label_text, validate_relative_path, EntryFacts, EntryFilter,
    IndexEntry, DEFAULT_INDEX_PATH, MAX_INDEX_BYTES,
};
use raxor_workflow::package::{
    validate_package, CapabilityManifest, PackageBundle, MAX_PACKAGE_BYTES,
};
use raxor_workflow::template::sha256_hex;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path as FsPath, PathBuf};
use std::time::Duration;

const GIT_CLONE_TIMEOUT: Duration = Duration::from_secs(120);
const GIT_SHORT_TIMEOUT: Duration = Duration::from_secs(30);
const HTTP_TIMEOUT: Duration = Duration::from_secs(20);

/// Cache freshness window: entries older than this are labelled
/// stale in discovery (still shown; refresh is explicit).
pub fn cache_ttl_secs() -> i64 {
    std::env::var("RAXOR_MARKETPLACE_CACHE_TTL_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|v: &i64| *v >= 0)
        .unwrap_or(3600)
}

fn parse_rfc3339_epoch(s: &str) -> Option<i64> {
    // "YYYY-MM-DDTHH:MM:SS(.mmm)Z" — the only shape now_rfc3339 emits.
    let b = s.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' {
        return None;
    }
    let num = |from: usize, to: usize| s.get(from..to)?.parse::<i64>().ok();
    let (y, mo, d) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (h, mi, sec) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
    // Days-from-civil (Howard Hinnant), inverse of raxor-core's.
    let y_adj = if mo <= 2 { y - 1 } else { y };
    let era = y_adj.div_euclid(400);
    let yoe = y_adj - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(days * 86400 + h * 3600 + mi * 60 + sec)
}

fn now_epoch() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn is_stale(fetched_at: Option<&str>, ttl_secs: i64) -> bool {
    match fetched_at.and_then(parse_rfc3339_epoch) {
        Some(epoch) => now_epoch() - epoch > ttl_secs,
        None => true,
    }
}

// ---------- source validation ----------

fn validate_http_url(raw: &str) -> Result<reqwest::Url, String> {
    let url =
        reqwest::Url::parse(raw.trim()).map_err(|e| format!("location is not a valid URL: {e}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("http source location must be an http(s) URL".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(
            "URLs with embedded credentials are not accepted; use a git source with your git credential helper instead"
                .into(),
        );
    }
    if url.host_str().is_none() {
        return Err("URL has no host".into());
    }
    Ok(url)
}

/// Validate a create-source body. Returns (name, kind, location,
/// ref_name, index_path).
fn validate_source_body(
    body: &Value,
) -> Result<(String, String, String, Option<String>, String), ApiError> {
    let kind = body["kind"].as_str().unwrap_or("").trim().to_string();
    let location = body["location"].as_str().unwrap_or("").trim().to_string();
    if location.is_empty() || location.len() > 2048 {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "location is required (max 2048 chars)",
        ));
    }
    let index_path = body["index_path"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_INDEX_PATH)
        .to_string();
    validate_relative_path(&index_path)
        .map_err(|e| err(StatusCode::BAD_REQUEST, format!("index_path: {e}")))?;
    let ref_name = body["ref"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    match kind.as_str() {
        "git" => {
            validate_git_source(&location).map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
            if let Some(r) = &ref_name {
                let is_sha =
                    r.len() >= 7 && r.len() <= 64 && r.chars().all(|c| c.is_ascii_hexdigit());
                if !is_sha {
                    validate_branch(r).map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
                }
            }
        }
        "file" => {
            if location.starts_with('-') || location.chars().any(|c| c.is_control()) {
                return Err(err(StatusCode::BAD_REQUEST, "file location is invalid"));
            }
            if ref_name.is_some() {
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    "ref only applies to git sources",
                ));
            }
        }
        "http" => {
            validate_http_url(&location).map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
            if ref_name.is_some() {
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    "ref only applies to git sources",
                ));
            }
        }
        _ => {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "kind must be git, file, or http",
            ))
        }
    }
    let name = body["name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(120).collect::<String>())
        .unwrap_or_else(|| location.clone());
    Ok((name, kind, location, ref_name, index_path))
}

// ---------- views ----------

fn source_view(row: &Value) -> Value {
    let mut out = row.clone();
    if let Some(obj) = out.as_object_mut() {
        obj.insert(
            "stale".into(),
            json!(is_stale(row["last_fetched_at"].as_str(), cache_ttl_secs())),
        );
        obj.insert("cache_ttl_secs".into(), json!(cache_ttl_secs()));
        obj.insert(
            "enabled".into(),
            json!(row["enabled"].as_i64().unwrap_or(1) != 0),
        );
    }
    out
}

async fn source_row(st: &AppState, owner_id: &str, id: &str) -> Result<Value, ApiError> {
    fetch_one(
        &st.pool,
        "SELECT * FROM marketplace_sources WHERE id = ? AND owner_id = ?",
        &[json!(id), json!(owner_id)],
    )
    .await?
    .ok_or_else(|| not_found("marketplace source"))
}

/// Entry view: cached provenance + source + install relation.
/// `bundle_json` is never included in list/detail views; the
/// preview endpoint returns it for the R5 grant-review handoff.
fn entry_view(row: &Value, source: Option<&Value>, installed: Option<&Value>) -> Value {
    let declared: CapabilityManifest =
        serde_json::from_value(row["declared_json"].clone()).unwrap_or_default();
    let relation = match installed {
        None => "not_installed",
        Some(inst) if inst["status"] != "installed" => "not_installed",
        Some(inst) if inst["bundle_digest"] == row["digest"] => "installed_same",
        Some(inst)
            if compare_versions(
                row["version"].as_str().unwrap_or("0"),
                inst["version"].as_str().unwrap_or("0"),
            ) == std::cmp::Ordering::Greater =>
        {
            "update_available"
        }
        Some(inst) if inst["version"] == row["version"] => "installed_different_digest",
        Some(_) => "installed_newer",
    };
    json!({
        "id": row["id"],
        "source_id": row["source_id"],
        "source": source.map(|s| json!({
            "id": s["id"], "name": s["name"], "kind": s["kind"],
            "location": s["location"], "ref": s["ref_name"],
            "index_path": s["index_path"], "commit_sha": s["commit_sha"],
            "index_name": s["index_name"],
            "last_fetched_at": s["last_fetched_at"],
            "stale": is_stale(s["last_fetched_at"].as_str(), cache_ttl_secs()),
        })),
        "name": row["name"],
        "version": row["version"],
        "description": row["description"],
        "author": row["author"],
        "tags": row["tags_json"],
        "homepage": row["homepage"],
        "license": row["license"],
        "bundle_ref": row["bundle_ref_json"],
        "digest": row["digest"],
        "signer": row["signer"],
        "signer_public_key": row["signer_public_key"],
        "signer_fingerprint": row["signer_fingerprint"],
        "signature_status": row["signature_status"],
        "trust_label": row["trust_label"],
        "trust_label_text": trust_label_text(row["trust_label"].as_str().unwrap_or("")),
        "declared_capabilities": row["declared_json"],
        "declared_effects": declared_effects_summary(&declared),
        "requested_grants": row["requested_grants_json"],
        "contents": row["contents_json"],
        "errors": row["errors_json"],
        "installable": row["installable"].as_i64().unwrap_or(0) != 0,
        "fetched_at": row["fetched_at"],
        "stale": is_stale(row["fetched_at"].as_str(), cache_ttl_secs()),
        "install_relation": relation,
        "installed": installed.map(|inst| json!({
            "id": inst["id"], "version": inst["version"],
            "digest": inst["bundle_digest"], "status": inst["status"],
            "granted_capabilities": inst["granted_json"],
        })),
    })
}

async fn installed_by_name(
    st: &AppState,
    owner_id: &str,
) -> Result<HashMap<String, Value>, ApiError> {
    let rows = fetch_all(
        &st.pool,
        "SELECT * FROM package_installs WHERE owner_id = ?",
        &[json!(owner_id)],
    )
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|r| r["name"].as_str().map(|n| (n.to_string(), r.clone())))
        .collect())
}

// ---------- fetching ----------

fn clone_dir(st: &AppState, source_id: &str) -> PathBuf {
    st.cfg
        .lake_dir
        .join("marketplace")
        .join(format!("{source_id}.git"))
}

async fn git_ok(dir: Option<&FsPath>, args: &[&str], timeout: Duration) -> Result<String, String> {
    let out: GitOutput = git(dir, args, timeout).await?;
    if out.success {
        Ok(out.stdout)
    } else {
        Err(format!(
            "git {} failed: {}",
            args.first().copied().unwrap_or(""),
            out.stderr.chars().take(500).collect::<String>()
        ))
    }
}

/// Ensure the bare clone cache exists and is fetched; resolve the
/// requested ref (default HEAD) to a commit. Local bare repos,
/// local paths, file:// and remote URLs all go through the same
/// clone/fetch path, so refresh semantics are uniform.
async fn git_fetch_index(st: &AppState, source: &Value) -> Result<(String, String), String> {
    let dir = clone_dir(st, source["id"].as_str().unwrap_or(""));
    let location = source["location"].as_str().unwrap_or("");
    if !dir.join("HEAD").exists() {
        if let Some(parent) = dir.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create marketplace cache dir: {e}"))?;
        }
        git_ok(
            None,
            &["clone", "--bare", "--", location, &dir.to_string_lossy()],
            GIT_CLONE_TIMEOUT,
        )
        .await
        .map_err(|e| format!("clone of marketplace source failed: {e}"))?;
    } else {
        git_ok(
            Some(&dir),
            &[
                "fetch",
                "--prune",
                "origin",
                "+refs/heads/*:refs/heads/*",
                "+refs/tags/*:refs/tags/*",
            ],
            GIT_CLONE_TIMEOUT,
        )
        .await
        .map_err(|e| format!("fetch of marketplace source failed: {e}"))?;
    }
    let ref_name = source["ref_name"].as_str().unwrap_or("HEAD");
    let mut commit = None;
    for candidate in [
        format!("{ref_name}^{{commit}}"),
        format!("refs/heads/{ref_name}^{{commit}}"),
        format!("refs/tags/{ref_name}^{{commit}}"),
        format!("origin/{ref_name}^{{commit}}"),
    ] {
        if let Ok(out) = git_ok(
            Some(&dir),
            &["rev-parse", "--verify", &candidate],
            GIT_SHORT_TIMEOUT,
        )
        .await
        {
            commit = Some(out.trim().to_string());
            break;
        }
    }
    let commit = commit.ok_or_else(|| format!("ref {ref_name:?} not found in source repo"))?;
    let index_path = source["index_path"].as_str().unwrap_or(DEFAULT_INDEX_PATH);
    let spec = format!("{commit}:{index_path}");
    let text = git_ok(Some(&dir), &["show", &spec], GIT_SHORT_TIMEOUT)
        .await
        .map_err(|e| format!("index {index_path} not readable at {ref_name}: {e}"))?;
    Ok((text, commit))
}

fn file_index_path(source: &Value) -> (PathBuf, PathBuf) {
    let location = PathBuf::from(source["location"].as_str().unwrap_or(""));
    if location.is_dir() {
        let index = location.join(source["index_path"].as_str().unwrap_or(DEFAULT_INDEX_PATH));
        (index, location)
    } else {
        let parent = location
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from("."));
        (location, parent)
    }
}

async fn http_get_text(url: &reqwest::Url, cap: usize) -> Result<String, String> {
    let client = reqwest::Client::builder()
        .timeout(HTTP_TIMEOUT)
        .redirect(reqwest::redirect::Policy::limited(5))
        .build()
        .map_err(|e| format!("http client: {e}"))?;
    let res = client
        .get(url.clone())
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(|e| format!("GET {url} failed: {e}"))?;
    if !res.status().is_success() {
        return Err(format!("GET {url} returned {}", res.status()));
    }
    if let Some(len) = res.content_length() {
        if len > cap as u64 {
            return Err(format!("GET {url} exceeds {cap} bytes"));
        }
    }
    let bytes = res
        .bytes()
        .await
        .map_err(|e| format!("GET {url} body failed: {e}"))?;
    if bytes.len() > cap {
        return Err(format!("GET {url} exceeds {cap} bytes"));
    }
    String::from_utf8(bytes.to_vec()).map_err(|_| format!("GET {url} is not UTF-8 JSON"))
}

/// Fetch the index document for a source. Returns (text,
/// commit_sha for git sources).
async fn fetch_index(st: &AppState, source: &Value) -> Result<(String, Option<String>), String> {
    match source["kind"].as_str().unwrap_or("") {
        "git" => {
            let (text, commit) = git_fetch_index(st, source).await?;
            Ok((text, Some(commit)))
        }
        "file" => {
            let (index_path, _) = file_index_path(source);
            let meta = std::fs::metadata(&index_path)
                .map_err(|e| format!("index file {}: {e}", index_path.display()))?;
            if meta.len() > MAX_INDEX_BYTES as u64 {
                return Err(format!("index file exceeds {MAX_INDEX_BYTES} bytes"));
            }
            let text = std::fs::read_to_string(&index_path)
                .map_err(|e| format!("index file {}: {e}", index_path.display()))?;
            Ok((text, None))
        }
        "http" => {
            let url = validate_http_url(source["location"].as_str().unwrap_or(""))?;
            Ok((http_get_text(&url, MAX_INDEX_BYTES).await?, None))
        }
        other => Err(format!("unknown source kind {other:?}")),
    }
}

/// Fetch one entry's bundle JSON text per its bundle ref.
async fn fetch_bundle_text(
    st: &AppState,
    source: &Value,
    commit: Option<&str>,
    entry: &IndexEntry,
) -> Result<String, String> {
    if let Some(inline) = &entry.bundle.bundle {
        return Ok(inline.to_string());
    }
    if let Some(url) = &entry.bundle.url {
        let url = validate_http_url(url)?;
        return http_get_text(&url, MAX_PACKAGE_BYTES).await;
    }
    let path = entry
        .bundle
        .path
        .as_deref()
        .ok_or("entry has no bundle reference")?;
    validate_relative_path(path)?;
    match source["kind"].as_str().unwrap_or("") {
        "git" => {
            let dir = clone_dir(st, source["id"].as_str().unwrap_or(""));
            let commit = commit.ok_or("git source has no resolved commit")?;
            let spec = format!("{commit}:{path}");
            git_ok(Some(&dir), &["show", &spec], GIT_SHORT_TIMEOUT)
                .await
                .map_err(|e| format!("bundle {path} not readable: {e}"))
        }
        "file" => {
            let (_, base) = file_index_path(source);
            let target = base.join(path);
            // Containment: the resolved bundle must stay under
            // the index directory (symlinks included).
            let canon_base = base
                .canonicalize()
                .map_err(|e| format!("index directory {}: {e}", base.display()))?;
            let canon = target
                .canonicalize()
                .map_err(|e| format!("bundle {}: {e}", target.display()))?;
            if !canon.starts_with(&canon_base) {
                return Err(format!("bundle path {path} escapes the index directory"));
            }
            let meta = std::fs::metadata(&canon)
                .map_err(|e| format!("bundle {}: {e}", canon.display()))?;
            if meta.len() > MAX_PACKAGE_BYTES as u64 {
                return Err(format!("bundle {path} exceeds {MAX_PACKAGE_BYTES} bytes"));
            }
            std::fs::read_to_string(&canon).map_err(|e| format!("bundle {}: {e}", canon.display()))
        }
        "http" => {
            let base = validate_http_url(source["location"].as_str().unwrap_or(""))?;
            let url = base
                .join(path)
                .map_err(|e| format!("bundle path {path} does not resolve: {e}"))?;
            let url = validate_http_url(url.as_str())?;
            http_get_text(&url, MAX_PACKAGE_BYTES).await
        }
        other => Err(format!("unknown source kind {other:?}")),
    }
}

// ---------- refresh ----------

struct CachedEntry {
    id: String,
    entry: IndexEntry,
    bundle_json: Option<String>,
    digest: Option<String>,
    signer: Option<String>,
    signer_public_key: Option<String>,
    signer_fingerprint: Option<String>,
    signature_status: String,
    trust_label: String,
    declared: CapabilityManifest,
    contents: Value,
    errors: Vec<Value>,
    installable: bool,
}

fn entry_id(source_id: &str, name: &str, version: &str) -> String {
    format!(
        "mkt-{}",
        &sha256_hex(format!("{source_id}:{name}:{version}").as_bytes())[..24]
    )
}

/// Refresh one source: fetch index + bundles, verify, replace
/// the cached entries. On fetch/parse failure the previous
/// cache is kept and the source records status=error. Returns
/// the source view either way (refresh failure is data, shown
/// in the UI, not an HTTP error hiding the cache).
async fn refresh_source(st: &AppState, source: &Value) -> Result<Value, ApiError> {
    let source_id = source["id"].as_str().unwrap_or("").to_string();
    let owner_id = source["owner_id"].as_str().unwrap_or("").to_string();
    let now = now_rfc3339();
    let outcome = refresh_inner(st, source).await;
    match outcome {
        Ok((index_name, index_digest, commit, cached)) => {
            execute(
                &st.pool,
                "DELETE FROM marketplace_entries WHERE source_id = ?",
                &[json!(source_id)],
            )
            .await?;
            for c in &cached {
                execute(
                    &st.pool,
                    "INSERT INTO marketplace_entries (id, source_id, owner_id, name, \
                     version, description, author, tags_json, homepage, license, \
                     bundle_ref_json, bundle_json, digest, signer, signer_public_key, \
                     signer_fingerprint, signature_status, trust_label, declared_json, \
                     requested_grants_json, contents_json, errors_json, installable, \
                     fetched_at) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
                    &[
                        json!(c.id),
                        json!(source_id),
                        json!(owner_id),
                        json!(c.entry.name),
                        json!(c.entry.version),
                        json!(c.entry.description),
                        c.entry
                            .author
                            .clone()
                            .map(|v| json!(v))
                            .unwrap_or(Value::Null),
                        json!(serde_json::to_string(&c.entry.tags).unwrap_or_default()),
                        c.entry
                            .homepage
                            .clone()
                            .map(|v| json!(v))
                            .unwrap_or(Value::Null),
                        c.entry
                            .license
                            .clone()
                            .map(|v| json!(v))
                            .unwrap_or(Value::Null),
                        json!(serde_json::to_string(&json!({
                            "kind": c.entry.bundle.kind(),
                            "path": c.entry.bundle.path,
                            "url": c.entry.bundle.url,
                        }))
                        .unwrap_or_default()),
                        c.bundle_json
                            .clone()
                            .map(|v| json!(v))
                            .unwrap_or(Value::Null),
                        c.digest.clone().map(|v| json!(v)).unwrap_or(Value::Null),
                        c.signer.clone().map(|v| json!(v)).unwrap_or(Value::Null),
                        c.signer_public_key
                            .clone()
                            .map(|v| json!(v))
                            .unwrap_or(Value::Null),
                        c.signer_fingerprint
                            .clone()
                            .map(|v| json!(v))
                            .unwrap_or(Value::Null),
                        json!(c.signature_status),
                        json!(c.trust_label),
                        json!(serde_json::to_value(&c.declared)
                            .unwrap_or_default()
                            .to_string()),
                        json!(serde_json::to_string(&c.declared.grant_ids()).unwrap_or_default()),
                        json!(c.contents.to_string()),
                        json!(serde_json::to_string(&c.errors).unwrap_or_default()),
                        json!(if c.installable { 1 } else { 0 }),
                        json!(now),
                    ],
                )
                .await?;
            }
            execute(
                &st.pool,
                "UPDATE marketplace_sources SET status = 'ok', index_name = ?, \
                 index_digest = ?, commit_sha = ?, entry_count = ?, \
                 last_fetched_at = ?, last_error = NULL, updated_at = ? WHERE id = ?",
                &[
                    index_name.map(|v| json!(v)).unwrap_or(Value::Null),
                    json!(index_digest),
                    commit.map(|v| json!(v)).unwrap_or(Value::Null),
                    json!(cached.len() as i64),
                    json!(now),
                    json!(now),
                    json!(source_id),
                ],
            )
            .await?;
        }
        Err(message) => {
            execute(
                &st.pool,
                "UPDATE marketplace_sources SET status = 'error', last_error = ?, \
                 updated_at = ? WHERE id = ?",
                &[json!(message), json!(now), json!(source_id)],
            )
            .await?;
        }
    }
    let row = source_row(st, &owner_id, &source_id).await?;
    Ok(source_view(&row))
}

async fn refresh_inner(
    st: &AppState,
    source: &Value,
) -> Result<(Option<String>, String, Option<String>, Vec<CachedEntry>), String> {
    let (text, commit) = fetch_index(st, source).await?;
    let index_digest = sha256_hex(text.as_bytes());
    let (index, index_errors) = parse_index(&text).map_err(|errs| {
        errs.iter()
            .map(|e| format!("{}: {}", e.code, e.message))
            .collect::<Vec<_>>()
            .join("; ")
    })?;
    let local_fp = crate::packages::local_signer_fingerprint(st);
    let source_id = source["id"].as_str().unwrap_or("");
    let mut cached = Vec::new();
    for (i, entry) in index.packages.iter().enumerate() {
        let mut errors: Vec<Value> = entry_errors(&index_errors, i)
            .iter()
            .map(|e| json!({"code": e.code, "message": e.message, "path": e.path}))
            .collect();
        let mut bundle_json = None;
        let mut digest = None;
        let mut signer = None;
        let mut signer_public_key = None;
        let mut signer_fingerprint = None;
        let mut signature_status = "unknown".to_string();
        let mut trust = "unknown".to_string();
        let mut declared = CapabilityManifest::default();
        let mut contents = json!([]);
        // Only fetch bundles for structurally sound entries; a
        // broken ref (e.g. ../escape) is never followed.
        if errors.is_empty() {
            match fetch_bundle_text(st, source, commit.as_deref(), entry).await {
                Ok(bundle_text) => {
                    if bundle_text.len() > MAX_PACKAGE_BYTES {
                        errors.push(json!({
                            "code": "bundle_too_large",
                            "message": format!("bundle exceeds {MAX_PACKAGE_BYTES} bytes"),
                            "path": "",
                        }));
                    } else {
                        match serde_json::from_str::<PackageBundle>(&bundle_text) {
                            Ok(bundle) => {
                                for e in validate_package(&bundle) {
                                    errors.push(json!({
                                        "code": e.code, "message": e.message,
                                        "path": e.path,
                                    }));
                                }
                                for e in cross_check(entry, &bundle) {
                                    errors.push(json!({
                                        "code": e.code, "message": e.message,
                                        "path": e.path,
                                    }));
                                }
                                digest = Some(bundle.digest());
                                signer = bundle.signature.as_ref().and_then(|s| s.signer.clone());
                                signer_public_key =
                                    bundle.signature.as_ref().map(|s| s.public_key.clone());
                                signer_fingerprint = bundle.signer_fingerprint();
                                signature_status = bundle.signature_status().to_string();
                                trust = trust_label(&bundle, local_fp.as_deref()).to_string();
                                declared = bundle.manifest.capabilities.clone();
                                contents = serde_json::to_value(&bundle.manifest.contents)
                                    .unwrap_or_else(|_| json!([]));
                                bundle_json = Some(bundle_text);
                            }
                            Err(e) => errors.push(json!({
                                "code": "bundle_parse",
                                "message": format!(
                                    "bundle does not match the R5 package format: {e}"),
                                "path": "",
                            })),
                        }
                    }
                }
                Err(e) => errors.push(json!({
                    "code": "bundle_fetch",
                    "message": e,
                    "path": "",
                })),
            }
        }
        let installable = errors.is_empty() && signature_status == "valid";
        cached.push(CachedEntry {
            id: entry_id(source_id, &entry.name, &entry.version),
            entry: entry.clone(),
            bundle_json,
            digest,
            signer,
            signer_public_key,
            signer_fingerprint,
            signature_status,
            trust_label: trust,
            declared,
            contents,
            errors,
            installable,
        });
    }
    Ok((index.name, index_digest, commit, cached))
}

// ---------- API ----------

/// GET /api/v1/marketplace/sources
pub async fn list_sources(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let rows = fetch_all(
        &st.pool,
        "SELECT * FROM marketplace_sources WHERE owner_id = ? ORDER BY created_at",
        &[json!(owner_id)],
    )
    .await?;
    let items: Vec<Value> = rows.iter().map(source_view).collect();
    Ok(Json(json!({ "items": items })).into_response())
}

/// POST /api/v1/marketplace/sources {name?, kind, location,
/// ref?, index_path?, refresh?} — approve scope (adding a
/// discovery source is an owner trust decision for fetching,
/// though never for installing). Refreshes immediately unless
/// refresh=false; a refresh failure still creates the source
/// with status=error so the owner can fix and retry.
pub async fn create_source(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Json(body): Json<Value>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let (name, kind, location, ref_name, index_path) = validate_source_body(&body)?;
    let id = new_id();
    let now = now_rfc3339();
    execute(
        &st.pool,
        "INSERT INTO marketplace_sources (id, owner_id, name, kind, location, \
         ref_name, index_path, enabled, status, created_at, updated_at) \
         VALUES (?,?,?,?,?,?,?,1,'never_refreshed',?,?)",
        &[
            json!(id),
            json!(owner_id),
            json!(name),
            json!(kind),
            json!(location),
            ref_name.map(|v| json!(v)).unwrap_or(Value::Null),
            json!(index_path),
            json!(now),
            json!(now),
        ],
    )
    .await
    .map_err(|e| {
        let msg = e.to_string();
        if msg.contains("UNIQUE") || msg.contains("unique") {
            err(
                StatusCode::CONFLICT,
                "this marketplace source is already added",
            )
        } else {
            ApiError::from(e)
        }
    })?;
    let row = source_row(&st, &owner_id, &id).await?;
    if body["refresh"].as_bool().unwrap_or(true) {
        let view = refresh_source(&st, &row).await?;
        return Ok((StatusCode::CREATED, Json(view)).into_response());
    }
    Ok((StatusCode::CREATED, Json(source_view(&row))).into_response())
}

/// DELETE /api/v1/marketplace/sources/{id} — removes the source,
/// its cached entries, and its git clone cache. Installed
/// packages are untouched (they carry their own provenance).
pub async fn delete_source(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let row = source_row(&st, &owner_id, &id).await?;
    execute(
        &st.pool,
        "DELETE FROM marketplace_entries WHERE source_id = ?",
        &[json!(id)],
    )
    .await?;
    execute(
        &st.pool,
        "DELETE FROM marketplace_sources WHERE id = ? AND owner_id = ?",
        &[json!(id), json!(owner_id)],
    )
    .await?;
    if row["kind"] == "git" {
        let _ = std::fs::remove_dir_all(clone_dir(&st, &id));
    }
    Ok(Json(json!({ "deleted": id, "name": row["name"] })).into_response())
}

/// POST /api/v1/marketplace/sources/{id}/refresh
pub async fn refresh_one_source(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let row = source_row(&st, &owner_id, &id).await?;
    Ok(Json(refresh_source(&st, &row).await?).into_response())
}

/// POST /api/v1/marketplace/refresh — refresh every enabled
/// source; per-source failures are recorded on the source, not
/// fatal to the rest.
pub async fn refresh_all_sources(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let rows = fetch_all(
        &st.pool,
        "SELECT * FROM marketplace_sources WHERE owner_id = ? AND enabled = 1 \
         ORDER BY created_at",
        &[json!(owner_id)],
    )
    .await?;
    let mut items = Vec::new();
    for row in &rows {
        items.push(refresh_source(&st, row).await?);
    }
    Ok(Json(json!({ "items": items })).into_response())
}

/// PATCH /api/v1/marketplace/sources/{id} {enabled} — disabled
/// sources keep their cache but are skipped by refresh-all and
/// hidden from discovery unless include_disabled=true.
pub async fn patch_source(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    source_row(&st, &owner_id, &id).await?;
    let enabled = body["enabled"]
        .as_bool()
        .ok_or_else(|| err(StatusCode::BAD_REQUEST, "enabled (boolean) is required"))?;
    execute(
        &st.pool,
        "UPDATE marketplace_sources SET enabled = ?, updated_at = ? WHERE id = ?",
        &[
            json!(if enabled { 1 } else { 0 }),
            json!(now_rfc3339()),
            json!(id),
        ],
    )
    .await?;
    let row = source_row(&st, &owner_id, &id).await?;
    Ok(Json(source_view(&row)).into_response())
}

fn parse_filter(q: &HashMap<String, String>) -> EntryFilter {
    EntryFilter {
        query: q.get("q").cloned(),
        tag: q.get("tag").cloned(),
        effect: q.get("effect").cloned(),
        network: q.get("network").and_then(|v| match v.as_str() {
            "true" | "1" => Some(true),
            "false" | "0" => Some(false),
            _ => None,
        }),
        workspace: q.get("workspace").cloned(),
        trust: q.get("trust").cloned(),
        installable_only: matches!(q.get("installable").map(|s| s.as_str()), Some("true" | "1")),
    }
}

/// GET /api/v1/marketplace/entries?q=&tag=&effect=&network=&
/// workspace=&trust=&installable=&source_id=&sort=name|version
/// — discovery over the refreshed cache, with provenance and
/// install relation. Reads only; never fetches, never installs.
pub async fn list_entries(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let filter = parse_filter(&q);
    let include_disabled = matches!(
        q.get("include_disabled").map(|s| s.as_str()),
        Some("true" | "1")
    );
    let sources = fetch_all(
        &st.pool,
        "SELECT * FROM marketplace_sources WHERE owner_id = ?",
        &[json!(owner_id)],
    )
    .await?;
    let source_by_id: HashMap<String, Value> = sources
        .into_iter()
        .filter_map(|s| s["id"].as_str().map(|id| (id.to_string(), s.clone())))
        .collect();
    let rows = fetch_all(
        &st.pool,
        "SELECT * FROM marketplace_entries WHERE owner_id = ? ORDER BY name, version",
        &[json!(owner_id)],
    )
    .await?;
    let installed = installed_by_name(&st, &owner_id).await?;
    let mut items: Vec<Value> = Vec::new();
    for row in &rows {
        let source = source_by_id.get(row["source_id"].as_str().unwrap_or(""));
        if let Some(want) = q.get("source_id") {
            if row["source_id"].as_str() != Some(want.as_str()) {
                continue;
            }
        }
        if !include_disabled
            && source
                .map(|s| s["enabled"].as_i64().unwrap_or(1) == 0)
                .unwrap_or(true)
        {
            continue;
        }
        let tags: Vec<String> =
            serde_json::from_value(row["tags_json"].clone()).unwrap_or_default();
        let declared: CapabilityManifest =
            serde_json::from_value(row["declared_json"].clone()).unwrap_or_default();
        if !entry_matches(
            &filter,
            &EntryFacts {
                name: row["name"].as_str().unwrap_or(""),
                description: row["description"].as_str().unwrap_or(""),
                author: row["author"].as_str(),
                tags: &tags,
                caps: &declared,
                trust: row["trust_label"].as_str().unwrap_or(""),
                installable: row["installable"].as_i64().unwrap_or(0) != 0,
            },
        ) {
            continue;
        }
        items.push(entry_view(
            row,
            source,
            installed.get(row["name"].as_str().unwrap_or("")),
        ));
    }
    if q.get("sort").map(|s| s.as_str()) == Some("version") {
        items.sort_by(|a, b| {
            compare_versions(
                b["version"].as_str().unwrap_or("0"),
                a["version"].as_str().unwrap_or("0"),
            )
            .then_with(|| a["name"].as_str().cmp(&b["name"].as_str()))
        });
    }
    Ok(Json(json!({
        "items": items,
        "cache_ttl_secs": cache_ttl_secs(),
        "note": "discovery cache only; install is the R5 grant review (POST /packages/install) over the previewed bundle",
    }))
    .into_response())
}

async fn entry_row(st: &AppState, owner_id: &str, id: &str) -> Result<Value, ApiError> {
    fetch_one(
        &st.pool,
        "SELECT * FROM marketplace_entries WHERE id = ? AND owner_id = ?",
        &[json!(id), json!(owner_id)],
    )
    .await?
    .ok_or_else(|| not_found("marketplace entry"))
}

/// GET /api/v1/marketplace/entries/{id} — full provenance.
pub async fn get_entry(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let row = entry_row(&st, &owner_id, &id).await?;
    let source = fetch_one(
        &st.pool,
        "SELECT * FROM marketplace_sources WHERE id = ?",
        &[row["source_id"].clone()],
    )
    .await?;
    let installed = installed_by_name(&st, &owner_id).await?;
    Ok(Json(entry_view(
        &row,
        source.as_ref(),
        installed.get(row["name"].as_str().unwrap_or("")),
    ))
    .into_response())
}

/// POST /api/v1/marketplace/entries/{id}/preview — the install
/// handoff: returns the cached bundle plus the exact R5
/// grant-review preview (declared vs derived, requested grants,
/// signer provenance, install relation) and marketplace source
/// provenance. No writes, never auto-installs: the owner then
/// approves/denies via POST /api/v1/packages/install (or
/// /packages/{id}/update), which re-validates everything.
pub async fn preview_entry(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let row = entry_row(&st, &owner_id, &id).await?;
    // bundle_json columns come back parsed (db::row_to_json), so
    // accept both the stored text and the parsed object.
    let bundle_text =
        match &row["bundle_json"] {
            Value::String(text) => text.clone(),
            Value::Null => return Err(err(
                StatusCode::CONFLICT,
                "entry bundle was not fetched at refresh; see entry errors and refresh the source",
            )),
            other => other.to_string(),
        };
    let bundle: PackageBundle = serde_json::from_str(&bundle_text).map_err(|e| {
        err(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("cached bundle is unreadable: {e}"),
        )
    })?;
    let preview = crate::packages::preview_value(&st, &owner_id, &bundle).await?;
    let source = fetch_one(
        &st.pool,
        "SELECT * FROM marketplace_sources WHERE id = ?",
        &[row["source_id"].clone()],
    )
    .await?;
    let installed = installed_by_name(&st, &owner_id).await?;
    Ok(Json(json!({
        "entry": entry_view(
            &row,
            source.as_ref(),
            installed.get(row["name"].as_str().unwrap_or("")),
        ),
        "preview": preview,
        "bundle": serde_json::from_str::<Value>(&bundle_text).unwrap_or(Value::Null),
        "handoff": {
            "install": "POST /api/v1/packages/install {bundle, decision, granted_capabilities}",
            "update": "POST /api/v1/packages/{installed_id}/update {bundle, decision, granted_capabilities}",
            "auto_install": false,
            "note": "preview writes nothing; approval at grant review is the install decision",
        },
    }))
    .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_body_validation() {
        let (name, kind, _, _, index_path) = validate_source_body(&json!({
            "kind": "git", "location": "/tmp/repo.git",
        }))
        .unwrap();
        assert_eq!(kind, "git");
        assert_eq!(name, "/tmp/repo.git");
        assert_eq!(index_path, DEFAULT_INDEX_PATH);
        assert!(validate_source_body(&json!({
            "kind": "git", "location": "ext::sh -c evil",
        }))
        .is_err());
        assert!(validate_source_body(&json!({
            "kind": "http", "location": "https://user:pass@example.com/index.json",
        }))
        .is_err());
        assert!(validate_source_body(&json!({
            "kind": "http", "location": "ftp://example.com/index.json",
        }))
        .is_err());
        assert!(validate_source_body(&json!({
            "kind": "file", "location": "/tmp/index.json", "index_path": "../x.json",
        }))
        .is_err());
        assert!(validate_source_body(&json!({
            "kind": "central", "location": "https://example.com",
        }))
        .is_err());
    }

    #[test]
    fn stale_and_epoch_parsing() {
        assert_eq!(parse_rfc3339_epoch("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_rfc3339_epoch("2026-12-26T00:00:00.000Z"),
            Some(1798243200)
        );
        assert!(is_stale(None, 3600));
        assert!(is_stale(Some("2020-01-01T00:00:00Z"), 3600));
        assert!(!is_stale(Some(&now_rfc3339()), 3600));
    }

    #[test]
    fn filter_parsing() {
        let mut q = HashMap::new();
        q.insert("q".into(), "greet".into());
        q.insert("network".into(), "true".into());
        q.insert("installable".into(), "1".into());
        let f = parse_filter(&q);
        assert_eq!(f.query.as_deref(), Some("greet"));
        assert_eq!(f.network, Some(true));
        assert!(f.installable_only);
    }
}
