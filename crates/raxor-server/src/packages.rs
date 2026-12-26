//! RSI R5 packages (docs/PACKAGES.md): signed bundles of workflow
//! templates + script handlers + skills + prompts, install as
//! grant review. Format/signing/validation are pure
//! (`raxor_workflow::package`); this module owns key custody,
//! export gathering, preview/install/update/remove persistence,
//! provenance display, and the runtime grant check that stops an
//! installed package exceeding the capabilities its owner
//! granted (which themselves cannot exceed the signed manifest).
//!
//! Signing-key custody (X6, local-key default): the ed25519 seed
//! comes from `RAXOR_PACKAGE_SIGNING_KEY_REF=env:NAME` (a secret
//! reference; the value is a 64-hex seed, never logged or
//! returned) or from `lake/keys/package-signing.ed25519`
//! (0600, generated on first use). Sigstore/keyless signing is
//! future work behind the same bundle format.
use crate::auth::AuthIdentity;
use crate::db::{fetch_all, fetch_one};
use crate::routes::{err, not_found, ApiError, ApiResult};
use crate::workflows::{gate, insert_revision, owner};
use crate::AppState;
use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use raxor_core::{new_id, now_rfc3339};
use raxor_workflow::package::{
    build_bundle, derived_capabilities, handler_capabilities, public_key_of,
    transition_capabilities, uncovered_grants, validate_package, PackageBundle, PackageContents,
    PackageHandler, PackagePrompt, PackageSkill, PackageTemplate, MAX_PACKAGE_BYTES,
    PACKAGE_PIN_REGISTRY,
};
use raxor_workflow::script_handler::{source_hash, ScriptHandlerSpec};
use raxor_workflow::template::{sha256_hex, HandlerFailure, TemplateDefinition};
use serde_json::{json, Value};
use std::path::PathBuf;

// ---------- signing key custody ----------

fn key_file(st: &AppState) -> PathBuf {
    st.cfg.lake_dir.join("keys").join("package-signing.ed25519")
}

fn parse_seed_hex(raw: &str) -> Result<[u8; 32], ApiError> {
    let bytes = hex::decode(raw.trim()).map_err(|_| {
        err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "package signing key is not valid hex (expected a 64-char hex ed25519 seed)",
        )
    })?;
    <[u8; 32]>::try_from(bytes.as_slice()).map_err(|_| {
        err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "package signing key must be a 32-byte ed25519 seed (64 hex chars)",
        )
    })
}

/// Resolve the signing seed + its source label. With
/// `create=true` a missing lake key file is generated (0600);
/// an env secret ref is never written anywhere. The seed itself
/// is never logged or included in any response.
fn load_seed(st: &AppState, create: bool) -> Result<Option<([u8; 32], &'static str)>, ApiError> {
    if let Ok(secret_ref) = std::env::var("RAXOR_PACKAGE_SIGNING_KEY_REF") {
        let name = secret_ref.trim().strip_prefix("env:").ok_or_else(|| {
            err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "RAXOR_PACKAGE_SIGNING_KEY_REF must be env:NAME",
            )
        })?;
        let value = std::env::var(name).map_err(|_| {
            err(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("RAXOR_PACKAGE_SIGNING_KEY_REF names env var {name}, which is not set"),
            )
        })?;
        return Ok(Some((parse_seed_hex(&value)?, "env_secret_ref")));
    }
    let path = key_file(st);
    if path.exists() {
        let raw = std::fs::read_to_string(&path).map_err(|e| {
            err(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("cannot read package signing key file: {e}"),
            )
        })?;
        return Ok(Some((parse_seed_hex(&raw)?, "lake_key_file")));
    }
    if !create {
        return Ok(None);
    }
    let mut seed = [0u8; 32];
    use std::io::Read;
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut seed))
        .map_err(|e| {
            err(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("cannot generate package signing key: {e}"),
            )
        })?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            err(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("cannot create key directory: {e}"),
            )
        })?;
    }
    std::fs::write(&path, format!("{}\n", hex::encode(seed))).map_err(|e| {
        err(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("cannot write package signing key file: {e}"),
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    tracing::info!("generated local package signing key at {}", path.display());
    Ok(Some((seed, "lake_key_file")))
}

fn signing_key_view(st: &AppState) -> Result<Value, ApiError> {
    match load_seed(st, false)? {
        Some((seed, source)) => {
            let (public_key, fingerprint) = public_key_of(&seed);
            Ok(json!({
                "exists": true,
                "algorithm": "ed25519",
                "public_key": public_key,
                "fingerprint": fingerprint,
                "source": source,
                "custody": "local key (X6 default); Sigstore/keyless is future work",
            }))
        }
        None => Ok(json!({
            "exists": false,
            "algorithm": "ed25519",
            "public_key": null,
            "fingerprint": null,
            "source": "lake_key_file",
            "custody": "no key yet; generate one or set RAXOR_PACKAGE_SIGNING_KEY_REF=env:NAME",
        })),
    }
}

/// GET /api/v1/packages/signing-key — public half only.
pub async fn get_signing_key(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
) -> ApiResult {
    gate(&st)?;
    owner(&identity)?;
    Ok(Json(signing_key_view(&st)?).into_response())
}

/// POST /api/v1/packages/signing-key/generate — create the lake
/// key file if absent; never overwrites an existing key (rotation
/// is a deliberate future flow, old signatures keep verifying
/// against the public key embedded in each bundle).
pub async fn generate_signing_key(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
) -> ApiResult {
    gate(&st)?;
    owner(&identity)?;
    if load_seed(&st, false)?.is_some() {
        return Err(err(
            StatusCode::CONFLICT,
            "a package signing key already exists; refusing to overwrite it",
        ));
    }
    load_seed(&st, true)?;
    Ok((StatusCode::CREATED, Json(signing_key_view(&st)?)).into_response())
}

// ---------- bundle parsing / preview ----------

fn parse_bundle(body: &Value) -> Result<PackageBundle, ApiError> {
    let raw = body.get("bundle").cloned().unwrap_or_else(|| body.clone());
    let text = raw.to_string();
    if text.len() > MAX_PACKAGE_BYTES {
        return Err(err(
            StatusCode::BAD_REQUEST,
            format!("package bundle exceeds {MAX_PACKAGE_BYTES} bytes"),
        ));
    }
    serde_json::from_value(raw).map_err(|e| {
        err(
            StatusCode::BAD_REQUEST,
            format!("bundle does not match the package format: {e}"),
        )
    })
}

fn validation_error(errors: &[raxor_workflow::package::PackageError]) -> ApiError {
    let details = serde_json::to_string(errors).unwrap_or_default();
    err(
        StatusCode::BAD_REQUEST,
        format!("package validation failed: {details}"),
    )
}

async fn existing_install(
    st: &AppState,
    owner_id: &str,
    name: &str,
) -> Result<Option<Value>, ApiError> {
    Ok(fetch_one(
        &st.pool,
        "SELECT * FROM package_installs WHERE owner_id = ? AND name = ?",
        &[json!(owner_id), json!(name)],
    )
    .await?)
}

fn version_tuple(v: &str) -> (u64, u64, u64) {
    let core = v.split(['-', '+']).next().unwrap_or("");
    let mut it = core.split('.').map(|p| p.parse().unwrap_or(0));
    (
        it.next().unwrap_or(0),
        it.next().unwrap_or(0),
        it.next().unwrap_or(0),
    )
}

pub(crate) async fn preview_value(
    st: &AppState,
    owner_id: &str,
    bundle: &PackageBundle,
) -> Result<Value, ApiError> {
    let errors = validate_package(bundle);
    let derived = derived_capabilities(&bundle.contents);
    let declared = &bundle.manifest.capabilities;
    let existing = existing_install(st, owner_id, &bundle.manifest.name).await?;
    let relation = match &existing {
        None => "new",
        Some(row) if row["status"] != "installed" => "reinstall",
        Some(row) if row["bundle_digest"] == json!(bundle.digest()) => "same",
        Some(row)
            if version_tuple(&bundle.manifest.version)
                > version_tuple(row["version"].as_str().unwrap_or("0.0.0")) =>
        {
            "update"
        }
        Some(row) if row["version"] == json!(bundle.manifest.version) => "version_conflict",
        Some(_) => "downgrade",
    };
    let local_fingerprint = load_seed(st, false)?.map(|(seed, _)| public_key_of(&seed).1);
    let signer_fingerprint = bundle.signer_fingerprint();
    let signer_trust = match (&signer_fingerprint, &local_fingerprint) {
        (Some(fp), Some(local)) if fp == local => "local_key",
        (Some(_), _) => "unknown_signer",
        _ => "unsigned",
    };
    let signature_status = bundle.signature_status();
    Ok(json!({
        "name": bundle.manifest.name,
        "version": bundle.manifest.version,
        "description": bundle.manifest.description,
        "author": bundle.manifest.author,
        "created_at": bundle.manifest.created_at,
        "digest": bundle.digest(),
        "signature_status": signature_status,
        "signer": bundle.signature.as_ref().and_then(|s| s.signer.clone()),
        "signer_public_key": bundle.signature.as_ref().map(|s| s.public_key.clone()),
        "signer_fingerprint": signer_fingerprint,
        "signer_trust": signer_trust,
        "declared_capabilities": declared,
        "derived_capabilities": derived,
        "requested_grants": declared.grant_ids(),
        "contents": bundle.manifest.contents,
        "content_counts": {
            "templates": bundle.contents.templates.len(),
            "handlers": bundle.contents.handlers.len(),
            "skills": bundle.contents.skills.len(),
            "prompts": bundle.contents.prompts.len(),
        },
        "provenance": bundle.manifest.provenance,
        "existing_install": existing.as_ref().map(|row| json!({
            "id": row["id"], "version": row["version"],
            "digest": row["bundle_digest"], "status": row["status"],
            "granted_capabilities": row["granted_json"],
        })),
        "relation": relation,
        "errors": errors,
        "installable": errors.is_empty() && signature_status == "valid"
            && relation != "version_conflict",
    }))
}

/// This server's signer fingerprint, if a key exists (R7 trust
/// labels compare bundle signers against it). Public half only.
pub(crate) fn local_signer_fingerprint(st: &AppState) -> Option<String> {
    load_seed(st, false)
        .ok()
        .flatten()
        .map(|(seed, _)| public_key_of(&seed).1)
}

/// POST /api/v1/packages/preview {bundle} — grant-review data,
/// no writes: declared vs derived capabilities, requested
/// grants, signature/signer provenance, update relation.
pub async fn preview_package(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Json(body): Json<Value>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let bundle = parse_bundle(&body)?;
    Ok(Json(preview_value(&st, &owner_id, &bundle).await?).into_response())
}

// ---------- export ----------

async fn bundle_handler_from_entry(entry: &Value) -> Result<PackageHandler, ApiError> {
    let spec: ScriptHandlerSpec =
        serde_json::from_value(entry["spec_json"].clone()).map_err(|e| {
            err(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("stored handler spec is unreadable: {e}"),
            )
        })?;
    Ok(PackageHandler {
        spec,
        source: entry["source_text"].as_str().unwrap_or("").to_string(),
        handler_toml: entry["handler_toml"].as_str().unwrap_or("").to_string(),
        readme: entry["readme"].as_str().map(str::to_string),
    })
}

/// POST /api/v1/packages/export {name, version, description?,
/// author?, template_ids?, handler_keys?, prompt_ids?,
/// skill_ids?, skills?[{name,description,body}]} — gather, derive the
/// capability manifest from the contents, sign with the local
/// key (generated on first use), return the bundle.
pub async fn export_package(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Json(body): Json<Value>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let name = body["name"].as_str().unwrap_or("").trim().to_string();
    let version = body["version"].as_str().unwrap_or("").trim().to_string();
    if name.is_empty() || version.is_empty() {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "name and version are required",
        ));
    }
    let mut contents = PackageContents::default();
    let mut provenance_templates = Vec::new();
    let template_ids: Vec<String> = body["template_ids"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    for template_id in &template_ids {
        let template = fetch_one(
            &st.pool,
            "SELECT * FROM workflow_templates WHERE id = ? \
             AND (owner_id = ? OR owner_id = 'system')",
            &[json!(template_id), json!(owner_id)],
        )
        .await?
        .ok_or_else(|| not_found("workflow template"))?;
        let revision = fetch_one(
            &st.pool,
            "SELECT * FROM workflow_template_revisions \
             WHERE workflow_template_id = ? AND status = 'published' \
             ORDER BY revision DESC LIMIT 1",
            &[json!(template_id)],
        )
        .await?
        .ok_or_else(|| {
            err(
                StatusCode::CONFLICT,
                format!("template {template_id} has no published revision to export"),
            )
        })?;
        let mut def: TemplateDefinition =
            serde_json::from_value(revision["definition_json"].clone()).map_err(|e| {
                err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("stored definition does not parse: {e}"),
                )
            })?;
        // Bundle every pinned script handler; rewrite pins to the
        // bundle-local placeholder (install re-pins to the
        // package repo + digest, source hash unchanged).
        for tr in &mut def.transitions {
            if let Some(pin) = &tr.handler_pin {
                let entry = fetch_one(
                    &st.pool,
                    "SELECT * FROM handler_entries WHERE repo_id = ? \
                     AND handler_key = ? AND commit_sha = ? AND source_hash = ? \
                     AND (owner_id = ? OR owner_id = 'system')",
                    &[
                        json!(pin.registry_id),
                        json!(tr.handler_key),
                        json!(pin.commit_sha),
                        json!(pin.source_hash),
                        json!(owner_id),
                    ],
                )
                .await?
                .ok_or_else(|| {
                    err(
                        StatusCode::CONFLICT,
                        format!(
                            "pinned handler {} entry is not stored; cannot bundle it",
                            tr.handler_key
                        ),
                    )
                })?;
                if !contents
                    .handlers
                    .iter()
                    .any(|h| h.spec.handler_key == tr.handler_key)
                {
                    contents
                        .handlers
                        .push(bundle_handler_from_entry(&entry).await?);
                }
                tr.handler_pin = Some(raxor_workflow::template::HandlerPin {
                    registry_id: PACKAGE_PIN_REGISTRY.into(),
                    version: pin.version.clone(),
                    commit_sha: PACKAGE_PIN_REGISTRY.into(),
                    source_hash: pin.source_hash.clone(),
                });
            }
        }
        provenance_templates.push(json!({
            "template_id": template_id,
            "revision": revision["revision"],
            "content_hash": revision["content_hash"],
        }));
        contents.templates.push(PackageTemplate {
            name: template["name"].as_str().unwrap_or("Workflow").to_string(),
            description: template["description"].as_str().map(str::to_string),
            definition: def,
        });
    }
    let handler_keys: Vec<String> = body["handler_keys"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    if !handler_keys.is_empty() {
        let current = crate::handler_registry::current_entries(&st, &owner_id).await?;
        for key in &handler_keys {
            if contents.handlers.iter().any(|h| &h.spec.handler_key == key) {
                continue;
            }
            let matches: Vec<&Value> = current
                .iter()
                .filter(|e| e["handler_key"].as_str() == Some(key.as_str()))
                .collect();
            match matches.as_slice() {
                [entry] => contents
                    .handlers
                    .push(bundle_handler_from_entry(entry).await?),
                [] => {
                    return Err(err(
                        StatusCode::BAD_REQUEST,
                        format!("handler {key} is not in the current registry"),
                    ))
                }
                _ => {
                    return Err(err(
                        StatusCode::CONFLICT,
                        format!("handler {key} exists in multiple registries"),
                    ))
                }
            }
        }
    }
    let prompt_ids: Vec<String> = body["prompt_ids"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    for prompt_id in &prompt_ids {
        let row = fetch_one(
            &st.pool,
            "SELECT * FROM saved_prompts WHERE id = ? AND owner_id = ?",
            &[json!(prompt_id), json!(owner_id)],
        )
        .await?
        .ok_or_else(|| not_found("saved prompt"))?;
        contents.prompts.push(PackagePrompt {
            title: row["title"].as_str().unwrap_or("").to_string(),
            body: row["body"].as_str().unwrap_or("").to_string(),
        });
    }
    let skill_ids: Vec<String> = body["skill_ids"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    for skill_id in &skill_ids {
        let row = fetch_one(
            &st.pool,
            "SELECT * FROM package_skills WHERE id = ? AND owner_id = ?",
            &[json!(skill_id), json!(owner_id)],
        )
        .await?
        .ok_or_else(|| not_found("package skill"))?;
        contents.skills.push(PackageSkill {
            name: row["name"].as_str().unwrap_or("").to_string(),
            description: row["description"].as_str().unwrap_or("").to_string(),
            body: row["body"].as_str().unwrap_or("").to_string(),
        });
    }
    if let Some(skills) = body["skills"].as_array() {
        for s in skills {
            contents.skills.push(PackageSkill {
                name: s["name"].as_str().unwrap_or("").to_string(),
                description: s["description"].as_str().unwrap_or("").to_string(),
                body: s["body"].as_str().unwrap_or("").to_string(),
            });
        }
    }
    let mut bundle = build_bundle(
        &name,
        &version,
        body["description"].as_str().unwrap_or(""),
        body["author"].as_str(),
        &now_rfc3339(),
        json!({
            "source": "raxor_package_export",
            "exported_by": owner_id,
            "templates": provenance_templates,
        }),
        contents,
    );
    let errors = validate_package(&bundle);
    if !errors.is_empty() {
        return Err(validation_error(&errors));
    }
    let (seed, _source) = load_seed(&st, true)?.ok_or_else(|| {
        err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "package signing key unavailable",
        )
    })?;
    bundle.sign(
        &seed,
        body["author"].as_str().or(Some(owner_id.as_str())),
        &now_rfc3339(),
    );
    Ok(Json(json!({
        "bundle": bundle,
        "digest": bundle.digest(),
        "signature_status": bundle.signature_status(),
        "signer_fingerprint": bundle.signer_fingerprint(),
        "declared_capabilities": bundle.manifest.capabilities,
        "requested_grants": bundle.manifest.capabilities.grant_ids(),
    }))
    .into_response())
}

// ---------- install / update / remove ----------

fn package_repo_id(owner_id: &str, name: &str) -> String {
    format!(
        "pkg-{}",
        &sha256_hex(format!("{owner_id}:{name}").as_bytes())[..24]
    )
}

async fn install_view(st: &AppState, row: &Value) -> Result<Value, ApiError> {
    let contents = fetch_all(
        &st.pool,
        "SELECT * FROM package_contents WHERE package_install_id = ? \
         ORDER BY kind, content_key",
        &[row["id"].clone()],
    )
    .await?;
    let mut out = row.clone();
    if let Some(obj) = out.as_object_mut() {
        obj.remove("bundle_json");
        obj.insert("digest".into(), row["bundle_digest"].clone());
        obj.insert("declared_capabilities".into(), row["declared_json"].clone());
        obj.insert("granted_capabilities".into(), row["granted_json"].clone());
        obj.insert("contents".into(), json!(contents));
        obj.insert(
            "provenance".into(),
            json!({
                "signer": row["signer"],
                "signer_public_key": row["signer_public_key"],
                "signer_fingerprint": row["signer_fingerprint"],
                "signature_status": row["signature_status"],
                "bundle_digest": row["bundle_digest"],
                "manifest_provenance": row["provenance_json"]["manifest_provenance"],
                "history": row["provenance_json"]["history"],
            }),
        );
    }
    Ok(out)
}

async fn record_grants(
    st: &AppState,
    owner_id: &str,
    package_name: &str,
    granted: &[String],
) -> Result<(), ApiError> {
    // Mirror the approved grants into capability_grants (visible
    // in the grants panel, revocable) — package_installs stays
    // the enforcement source of truth.
    crate::db::execute(
        &st.pool,
        "UPDATE capability_grants SET revoked_at = ?, \
         revoked_reason = 'package grant superseded' \
         WHERE created_by = ? AND target_pattern = ? \
         AND capability LIKE 'package:%' AND revoked_at IS NULL",
        &[json!(now_rfc3339()), json!(owner_id), json!(package_name)],
    )
    .await?;
    for grant in granted {
        crate::db::execute(
            &st.pool,
            "INSERT INTO capability_grants (id, capability, target_pattern, \
             policy_revision, created_at, created_by) VALUES (?,?,?,?,?,?)",
            &[
                json!(new_id()),
                json!(format!("package:{grant}")),
                json!(package_name),
                json!(1),
                json!(now_rfc3339()),
                json!(owner_id),
            ],
        )
        .await?;
    }
    Ok(())
}

/// Materialise bundle contents. All validation/analysis happens
/// before the first write; writes are then best-effort sequential
/// (a mid-write failure leaves a partially installed package the
/// owner can remove/reinstall — recorded in provenance).
async fn materialize(
    st: &AppState,
    owner_id: &str,
    install_id: &str,
    bundle: &PackageBundle,
) -> Result<String, ApiError> {
    let digest = bundle.digest();
    let repo_id = package_repo_id(owner_id, &bundle.manifest.name);
    let now = now_rfc3339();

    // Analysis gate (R2) over install-rewritten definitions,
    // before any write.
    let registered: Vec<raxor_workflow::template::RegisteredHandler> = bundle
        .contents
        .handlers
        .iter()
        .map(|h| raxor_workflow::template::RegisteredHandler {
            pin: Some(raxor_workflow::template::HandlerPin {
                registry_id: repo_id.clone(),
                version: h.spec.version.clone(),
                commit_sha: digest.clone(),
                source_hash: source_hash(&h.source, &h.handler_toml),
            }),
            mutating: h.spec.mutating,
            name: h.spec.name.clone(),
            description: h.spec.description.clone(),
            tags: h.spec.tags.clone(),
            workspace_permission: h.spec.permissions.workspace.as_str().to_string(),
            network: h.spec.permissions.network,
            spec: h.spec.handler_spec(),
        })
        .collect();
    let mut rewritten: Vec<(PackageTemplate, TemplateDefinition)> = Vec::new();
    for t in &bundle.contents.templates {
        let mut def = t.definition.clone();
        for tr in &mut def.transitions {
            if let Some(pin) = &mut tr.handler_pin {
                pin.registry_id = repo_id.clone();
                pin.commit_sha = digest.clone();
            }
        }
        let report = raxor_workflow::analysis::analyze_template_with_handlers(&def, &registered);
        if !report.summary.publishable {
            return Err(err(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!(
                    "static analysis blocks installing template {}: {} error finding(s)",
                    t.name, report.summary.errors
                ),
            ));
        }
        rewritten.push((t.clone(), def));
    }

    // Handler repo + entries at the bundle digest.
    crate::db::execute(
        &st.pool,
        "INSERT INTO handler_repos (id, owner_id, name, source, branch, status, \
         current_commit, created_at, updated_at) VALUES (?,?,?,?,NULL,'active',?,?,?) \
         ON CONFLICT(id) DO UPDATE SET status='active', archived_at=NULL, \
         current_commit=excluded.current_commit, source=excluded.source, \
         updated_at=excluded.updated_at",
        &[
            json!(repo_id),
            json!(owner_id),
            json!(format!("Package: {}", bundle.manifest.name)),
            json!(format!(
                "package:{}@{}",
                bundle.manifest.name, bundle.manifest.version
            )),
            json!(digest),
            json!(now.clone()),
            json!(now.clone()),
        ],
    )
    .await?;
    for h in &bundle.contents.handlers {
        crate::db::execute(
            &st.pool,
            "INSERT INTO handler_entries (id, repo_id, owner_id, handler_key, \
             namespace, name, version, schema_version, language, path, commit_sha, \
             source_hash, spec_json, source_text, handler_toml, readme, effect_class, \
             mutating, permissions_json, description, tags_json, created_at) \
             VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?) \
             ON CONFLICT(repo_id, handler_key, commit_sha) DO UPDATE SET \
             source_hash=excluded.source_hash, spec_json=excluded.spec_json, \
             source_text=excluded.source_text, handler_toml=excluded.handler_toml",
            &[
                json!(new_id()),
                json!(repo_id),
                json!(owner_id),
                json!(h.spec.handler_key),
                json!(h.spec.namespace),
                json!(h.spec.name),
                json!(h.spec.version),
                json!(h.spec.schema_version),
                json!(h.spec.language.as_str()),
                json!(h.spec.path),
                json!(digest),
                json!(source_hash(&h.source, &h.handler_toml)),
                json!(serde_json::to_string(&h.spec).unwrap_or_default()),
                json!(h.source),
                json!(h.handler_toml),
                h.readme.clone().map(|r| json!(r)).unwrap_or(Value::Null),
                json!(serde_json::to_value(h.spec.effect_class)
                    .unwrap_or(Value::Null)
                    .as_str()
                    .unwrap_or("pure")),
                json!(if h.spec.mutating { 1 } else { 0 }),
                json!(serde_json::to_string(&h.spec.permissions).unwrap_or_default()),
                json!(h.spec.description),
                json!(serde_json::to_string(&h.spec.tags).unwrap_or_default()),
                json!(now.clone()),
            ],
        )
        .await?;
    }

    // Previous contents, to reuse target rows and retire removed.
    let previous = fetch_all(
        &st.pool,
        "SELECT * FROM package_contents WHERE package_install_id = ?",
        &[json!(install_id)],
    )
    .await?;
    let prev_target = |kind: &str, key: &str| -> Option<String> {
        previous
            .iter()
            .find(|r| r["kind"] == kind && r["content_key"] == key)
            .and_then(|r| r["target_id"].as_str().map(str::to_string))
    };
    let refs = bundle.contents.content_refs();
    let hash_of = |kind: &str, key: &str| -> String {
        refs.iter()
            .find(|r| r.kind == kind && r.key == key)
            .map(|r| r.content_hash.clone())
            .unwrap_or_default()
    };

    let provenance = json!({
        "source": "package_install",
        "package_install_id": install_id,
        "package_name": bundle.manifest.name,
        "package_version": bundle.manifest.version,
        "bundle_digest": digest,
        "signer_fingerprint": bundle.signer_fingerprint(),
    });

    for (t, def) in &rewritten {
        let target_id = match prev_target("workflow_template", &t.name) {
            Some(id) => {
                let exists = fetch_one(
                    &st.pool,
                    "SELECT id FROM workflow_templates WHERE id = ? AND owner_id = ?",
                    &[json!(id), json!(owner_id)],
                )
                .await?;
                if exists.is_some() {
                    crate::db::execute(
                        &st.pool,
                        "UPDATE workflow_templates SET name = ?, description = ?, \
                         archived_at = NULL, updated_at = ? WHERE id = ?",
                        &[
                            json!(t.name),
                            t.description
                                .clone()
                                .map(|d| json!(d))
                                .unwrap_or(Value::Null),
                            json!(now.clone()),
                            json!(id),
                        ],
                    )
                    .await?;
                    Some(id)
                } else {
                    None
                }
            }
            None => None,
        };
        let template_id = match target_id {
            Some(id) => id,
            None => {
                let id = new_id();
                crate::db::execute(
                    &st.pool,
                    "INSERT INTO workflow_templates (id, owner_id, name, description, \
                     created_at, updated_at) VALUES (?,?,?,?,?,?)",
                    &[
                        json!(id),
                        json!(owner_id),
                        json!(t.name),
                        t.description
                            .clone()
                            .map(|d| json!(d))
                            .unwrap_or(Value::Null),
                        json!(now.clone()),
                        json!(now.clone()),
                    ],
                )
                .await?;
                id
            }
        };
        insert_revision(st, &template_id, owner_id, def, true, &provenance).await?;
        upsert_content(
            st,
            install_id,
            owner_id,
            "workflow_template",
            &t.name,
            &hash_of("workflow_template", &t.name),
            Some(&template_id),
        )
        .await?;
    }
    for h in &bundle.contents.handlers {
        upsert_content(
            st,
            install_id,
            owner_id,
            "script_handler",
            &h.spec.handler_key,
            &hash_of("script_handler", &h.spec.handler_key),
            Some(&repo_id),
        )
        .await?;
    }
    for p in &bundle.contents.prompts {
        let existing = match prev_target("prompt", &p.title) {
            Some(id) => fetch_one(
                &st.pool,
                "SELECT id FROM saved_prompts WHERE id = ? AND owner_id = ?",
                &[json!(id), json!(owner_id)],
            )
            .await?
            .map(|_| id),
            None => None,
        };
        let prompt_id = match existing {
            Some(id) => {
                crate::db::execute(
                    &st.pool,
                    "UPDATE saved_prompts SET title = ?, body = ?, updated_at = ? WHERE id = ?",
                    &[json!(p.title), json!(p.body), json!(now.clone()), json!(id)],
                )
                .await?;
                id
            }
            None => {
                let id = new_id();
                crate::db::execute(
                    &st.pool,
                    "INSERT INTO saved_prompts (id, owner_id, title, body, created_at, updated_at) \
                     VALUES (?,?,?,?,?,?)",
                    &[
                        json!(id),
                        json!(owner_id),
                        json!(p.title),
                        json!(p.body),
                        json!(now.clone()),
                        json!(now.clone()),
                    ],
                )
                .await?;
                id
            }
        };
        upsert_content(
            st,
            install_id,
            owner_id,
            "prompt",
            &p.title,
            &hash_of("prompt", &p.title),
            Some(&prompt_id),
        )
        .await?;
    }
    for s in &bundle.contents.skills {
        let existing = match prev_target("skill", &s.name) {
            Some(id) => fetch_one(
                &st.pool,
                "SELECT id FROM package_skills WHERE id = ? AND owner_id = ?",
                &[json!(id), json!(owner_id)],
            )
            .await?
            .map(|_| id),
            None => None,
        };
        let skill_id = match existing {
            Some(id) => {
                crate::db::execute(
                    &st.pool,
                    "UPDATE package_skills SET description = ?, body = ?, updated_at = ? WHERE id = ?",
                    &[json!(s.description), json!(s.body), json!(now.clone()), json!(id)],
                )
                .await?;
                id
            }
            None => {
                let id = new_id();
                crate::db::execute(
                    &st.pool,
                    "INSERT INTO package_skills (id, owner_id, package_install_id, name, \
                     description, body, created_at, updated_at) VALUES (?,?,?,?,?,?,?,?)",
                    &[
                        json!(id),
                        json!(owner_id),
                        json!(install_id),
                        json!(s.name),
                        json!(s.description),
                        json!(s.body),
                        json!(now.clone()),
                        json!(now.clone()),
                    ],
                )
                .await?;
                id
            }
        };
        upsert_content(
            st,
            install_id,
            owner_id,
            "skill",
            &s.name,
            &hash_of("skill", &s.name),
            Some(&skill_id),
        )
        .await?;
    }

    // Retire contents the new version no longer bundles.
    for row in &previous {
        let (kind, key) = (
            row["kind"].as_str().unwrap_or(""),
            row["content_key"].as_str().unwrap_or(""),
        );
        if refs.iter().any(|r| r.kind == kind && r.key == key) {
            continue;
        }
        if let Some(target) = row["target_id"].as_str() {
            match kind {
                "workflow_template" => {
                    crate::db::execute(
                        &st.pool,
                        "UPDATE workflow_templates SET archived_at = ?, updated_at = ? \
                         WHERE id = ? AND owner_id = ?",
                        &[
                            json!(now.clone()),
                            json!(now.clone()),
                            json!(target),
                            json!(owner_id),
                        ],
                    )
                    .await?;
                }
                "prompt" => {
                    crate::db::execute(
                        &st.pool,
                        "DELETE FROM saved_prompts WHERE id = ? AND owner_id = ?",
                        &[json!(target), json!(owner_id)],
                    )
                    .await?;
                }
                "skill" => {
                    crate::db::execute(
                        &st.pool,
                        "DELETE FROM package_skills WHERE id = ? AND owner_id = ?",
                        &[json!(target), json!(owner_id)],
                    )
                    .await?;
                }
                _ => {}
            }
        }
        crate::db::execute(
            &st.pool,
            "DELETE FROM package_contents WHERE id = ?",
            &[row["id"].clone()],
        )
        .await?;
    }
    Ok(repo_id)
}

async fn upsert_content(
    st: &AppState,
    install_id: &str,
    owner_id: &str,
    kind: &str,
    key: &str,
    hash: &str,
    target_id: Option<&str>,
) -> Result<(), ApiError> {
    let now = now_rfc3339();
    crate::db::execute(
        &st.pool,
        "INSERT INTO package_contents (id, package_install_id, owner_id, kind, \
         content_key, content_hash, target_id, created_at, updated_at) \
         VALUES (?,?,?,?,?,?,?,?,?) \
         ON CONFLICT(package_install_id, kind, content_key) DO UPDATE SET \
         content_hash=excluded.content_hash, target_id=excluded.target_id, \
         updated_at=excluded.updated_at",
        &[
            json!(new_id()),
            json!(install_id),
            json!(owner_id),
            json!(kind),
            json!(key),
            json!(hash),
            target_id.map(|t| json!(t)).unwrap_or(Value::Null),
            json!(now.clone()),
            json!(now),
        ],
    )
    .await?;
    Ok(())
}

async fn install_bundle(
    st: &AppState,
    owner_id: &str,
    bundle: &PackageBundle,
    body: &Value,
) -> Result<Value, ApiError> {
    let decision = body["decision"].as_str().unwrap_or("approve");
    if !matches!(decision, "approve" | "deny") {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "decision must be approve or deny",
        ));
    }
    let errors = validate_package(bundle);
    if !errors.is_empty() {
        return Err(validation_error(&errors));
    }
    let existing = existing_install(st, owner_id, &bundle.manifest.name).await?;
    let now = now_rfc3339();

    if decision == "deny" {
        // Deny installs nothing. Record the denial only when it
        // does not clobber a live install (denying an update
        // keeps the installed version untouched).
        if let Some(row) = &existing {
            if row["status"] == "installed" {
                let mut view = install_view(st, row).await?;
                view["decision"] = json!("denied_update_kept_installed");
                return Ok(view);
            }
        }
        let id = existing
            .as_ref()
            .and_then(|r| r["id"].as_str().map(str::to_string))
            .unwrap_or_else(new_id);
        crate::db::execute(
            &st.pool,
            "INSERT INTO package_installs (id, owner_id, name, version, description, \
             bundle_digest, bundle_json, declared_json, granted_json, signer, \
             signer_public_key, signer_fingerprint, signature_status, status, \
             provenance_json, updated_at) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,'denied',?,?) \
             ON CONFLICT(owner_id, name) DO UPDATE SET version=excluded.version, \
             bundle_digest=excluded.bundle_digest, bundle_json=excluded.bundle_json, \
             declared_json=excluded.declared_json, granted_json='[]', \
             signer=excluded.signer, signer_public_key=excluded.signer_public_key, \
             signer_fingerprint=excluded.signer_fingerprint, \
             signature_status=excluded.signature_status, status='denied', \
             provenance_json=excluded.provenance_json, updated_at=excluded.updated_at",
            &[
                json!(id),
                json!(owner_id),
                json!(bundle.manifest.name),
                json!(bundle.manifest.version),
                json!(bundle.manifest.description),
                json!(bundle.digest()),
                json!(serde_json::to_string(bundle).unwrap_or_default()),
                json!(serde_json::to_value(&bundle.manifest.capabilities)
                    .unwrap_or_default()
                    .to_string()),
                json!("[]"),
                bundle
                    .signature
                    .as_ref()
                    .and_then(|s| s.signer.clone())
                    .map(|s| json!(s))
                    .unwrap_or(Value::Null),
                bundle
                    .signature
                    .as_ref()
                    .map(|s| json!(s.public_key))
                    .unwrap_or(Value::Null),
                bundle
                    .signer_fingerprint()
                    .map(|f| json!(f))
                    .unwrap_or(Value::Null),
                json!(bundle.signature_status()),
                json!(json!({"history": [{"event": "denied", "at": now,
                    "version": bundle.manifest.version,
                    "digest": bundle.digest()}]})
                .to_string()),
                json!(now),
            ],
        )
        .await?;
        let row = existing_install(st, owner_id, &bundle.manifest.name)
            .await?
            .ok_or_else(|| not_found("package install"))?;
        let mut view = install_view(st, &row).await?;
        view["decision"] = json!("denied");
        return Ok(view);
    }

    // Approve: signature must verify (tamper/unsigned refused).
    match bundle.signature_status() {
        "valid" => {}
        "unsigned" => {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "package is unsigned; install requires a valid ed25519 signature",
            ))
        }
        _ => {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "package signature is invalid (tampered bundle or wrong key); refusing install",
            ))
        }
    }
    // Granted must not exceed declared (the exceed-effects gate
    // at review time; runtime re-checks against the grant).
    let declared_grants = bundle.manifest.capabilities.grant_ids();
    let granted: Vec<String> = match body.get("granted_capabilities") {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect(),
        _ => declared_grants.clone(),
    };
    let excess = uncovered_grants(&declared_grants, &granted);
    if !excess.is_empty() {
        return Err(err(
            StatusCode::BAD_REQUEST,
            format!(
                "granted capabilities exceed the signed manifest: {}",
                excess.join(", ")
            ),
        ));
    }
    if let Some(row) = &existing {
        if row["status"] == "installed"
            && row["version"] == json!(bundle.manifest.version)
            && row["bundle_digest"] != json!(bundle.digest())
        {
            return Err(err(
                StatusCode::CONFLICT,
                format!(
                    "package {} {} is already installed with a different digest; \
                     versions are immutable, bump the version to update",
                    bundle.manifest.name, bundle.manifest.version
                ),
            ));
        }
    }

    let install_id = existing
        .as_ref()
        .and_then(|r| r["id"].as_str().map(str::to_string))
        .unwrap_or_else(new_id);
    // Insert the install row first (status 'installing', which
    // runtime enforcement refuses) so package_contents/skills
    // foreign keys hold during materialisation.
    crate::db::execute(
        &st.pool,
        "INSERT INTO package_installs (id, owner_id, name, version, description, \
         bundle_digest, bundle_json, declared_json, granted_json, status, \
         provenance_json, updated_at) VALUES (?,?,?,?,?,?,?,?,?,'installing','{}',?) \
         ON CONFLICT(owner_id, name) DO UPDATE SET status='installing', \
         updated_at=excluded.updated_at",
        &[
            json!(install_id),
            json!(owner_id),
            json!(bundle.manifest.name),
            json!(bundle.manifest.version),
            json!(bundle.manifest.description),
            json!(bundle.digest()),
            json!(serde_json::to_string(bundle).unwrap_or_default()),
            json!(serde_json::to_value(&bundle.manifest.capabilities)
                .unwrap_or_default()
                .to_string()),
            json!(serde_json::to_string(&granted).unwrap_or_default()),
            json!(now.clone()),
        ],
    )
    .await?;
    let repo_id = match materialize(st, owner_id, &install_id, bundle).await {
        Ok(repo_id) => repo_id,
        Err(e) => {
            // Roll the row back: delete a fresh install, restore
            // a previous one's status (contents may be partially
            // updated; the owner can remove/reinstall).
            if existing.is_none() {
                let _ = crate::db::execute(
                    &st.pool,
                    "DELETE FROM package_contents WHERE package_install_id = ?",
                    &[json!(install_id)],
                )
                .await;
                let _ = crate::db::execute(
                    &st.pool,
                    "DELETE FROM package_skills WHERE package_install_id = ?",
                    &[json!(install_id)],
                )
                .await;
                let _ = crate::db::execute(
                    &st.pool,
                    "DELETE FROM package_installs WHERE id = ?",
                    &[json!(install_id)],
                )
                .await;
            } else if let Some(prev) = &existing {
                let _ = crate::db::execute(
                    &st.pool,
                    "UPDATE package_installs SET status = ? WHERE id = ?",
                    &[prev["status"].clone(), json!(install_id)],
                )
                .await;
            }
            return Err(e);
        }
    };

    let mut history: Vec<Value> = existing
        .as_ref()
        .and_then(|r| r["provenance_json"]["history"].as_array().cloned())
        .unwrap_or_default();
    history.push(json!({
        "event": if existing.as_ref().is_some_and(|r| r["status"] == "installed") {
            "updated"
        } else {
            "installed"
        },
        "at": now,
        "version": bundle.manifest.version,
        "digest": bundle.digest(),
        "granted_capabilities": granted,
    }));
    crate::db::execute(
        &st.pool,
        "INSERT INTO package_installs (id, owner_id, name, version, description, \
         bundle_digest, bundle_json, declared_json, granted_json, signer, \
         signer_public_key, signer_fingerprint, signature_status, handler_repo_id, \
         status, provenance_json, installed_at, updated_at, removed_at) \
         VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,'installed',?,?,?,NULL) \
         ON CONFLICT(owner_id, name) DO UPDATE SET version=excluded.version, \
         description=excluded.description, bundle_digest=excluded.bundle_digest, \
         bundle_json=excluded.bundle_json, declared_json=excluded.declared_json, \
         granted_json=excluded.granted_json, signer=excluded.signer, \
         signer_public_key=excluded.signer_public_key, \
         signer_fingerprint=excluded.signer_fingerprint, \
         signature_status=excluded.signature_status, \
         handler_repo_id=excluded.handler_repo_id, status='installed', \
         provenance_json=excluded.provenance_json, \
         installed_at=COALESCE(package_installs.installed_at, excluded.installed_at), \
         updated_at=excluded.updated_at, removed_at=NULL",
        &[
            json!(install_id),
            json!(owner_id),
            json!(bundle.manifest.name),
            json!(bundle.manifest.version),
            json!(bundle.manifest.description),
            json!(bundle.digest()),
            json!(serde_json::to_string(bundle).unwrap_or_default()),
            json!(serde_json::to_value(&bundle.manifest.capabilities)
                .unwrap_or_default()
                .to_string()),
            json!(serde_json::to_string(&granted).unwrap_or_default()),
            bundle
                .signature
                .as_ref()
                .and_then(|s| s.signer.clone())
                .map(|s| json!(s))
                .unwrap_or(Value::Null),
            bundle
                .signature
                .as_ref()
                .map(|s| json!(s.public_key))
                .unwrap_or(Value::Null),
            bundle
                .signer_fingerprint()
                .map(|f| json!(f))
                .unwrap_or(Value::Null),
            json!(bundle.signature_status()),
            json!(repo_id),
            json!(json!({
                "manifest_provenance": bundle.manifest.provenance,
                "history": history,
            })
            .to_string()),
            json!(now.clone()),
            json!(now),
        ],
    )
    .await?;
    record_grants(st, owner_id, &bundle.manifest.name, &granted).await?;
    let row = existing_install(st, owner_id, &bundle.manifest.name)
        .await?
        .ok_or_else(|| not_found("package install"))?;
    let mut view = install_view(st, &row).await?;
    view["decision"] = json!("approved");
    Ok(view)
}

/// POST /api/v1/packages/install {bundle, decision,
/// granted_capabilities?} — install = grant review. Approve
/// materialises contents under the granted subset; deny records
/// the denial and installs nothing.
pub async fn install_package(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Json(body): Json<Value>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let bundle = parse_bundle(&body)?;
    let view = install_bundle(&st, &owner_id, &bundle, &body).await?;
    Ok((StatusCode::CREATED, Json(view)).into_response())
}

/// POST /api/v1/packages/{id}/update {bundle, decision,
/// granted_capabilities?} — same review as install, bound to an
/// existing install (bundle name must match).
pub async fn update_package(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let row = fetch_one(
        &st.pool,
        "SELECT * FROM package_installs WHERE id = ? AND owner_id = ?",
        &[json!(id), json!(owner_id)],
    )
    .await?
    .ok_or_else(|| not_found("package install"))?;
    let bundle = parse_bundle(&body)?;
    if bundle.manifest.name != row["name"].as_str().unwrap_or("") {
        return Err(err(
            StatusCode::BAD_REQUEST,
            format!(
                "bundle name {} does not match installed package {}",
                bundle.manifest.name,
                row["name"].as_str().unwrap_or("")
            ),
        ));
    }
    let view = install_bundle(&st, &owner_id, &bundle, &body).await?;
    Ok(Json(view).into_response())
}

/// GET /api/v1/packages — installed/denied/removed with
/// provenance (signer, fingerprint, digest, declared/granted).
pub async fn list_packages(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let rows = fetch_all(
        &st.pool,
        "SELECT * FROM package_installs WHERE owner_id = ? ORDER BY updated_at DESC",
        &[json!(owner_id)],
    )
    .await?;
    let mut items = Vec::new();
    for row in &rows {
        items.push(install_view(&st, row).await?);
    }
    Ok(Json(json!({ "items": items })).into_response())
}

/// GET /api/v1/packages/{id}
pub async fn get_package(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let row = fetch_one(
        &st.pool,
        "SELECT * FROM package_installs WHERE id = ? AND owner_id = ?",
        &[json!(id), json!(owner_id)],
    )
    .await?
    .ok_or_else(|| not_found("package install"))?;
    Ok(Json(install_view(&st, &row).await?).into_response())
}

/// GET /api/v1/packages/{id}/export — the stored signed bundle.
pub async fn export_installed_package(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let row = fetch_one(
        &st.pool,
        "SELECT * FROM package_installs WHERE id = ? AND owner_id = ?",
        &[json!(id), json!(owner_id)],
    )
    .await?
    .ok_or_else(|| not_found("package install"))?;
    Ok(Json(json!({
        "bundle": row["bundle_json"],
        "digest": row["bundle_digest"],
    }))
    .into_response())
}

/// DELETE /api/v1/packages/{id} — remove: archive templates,
/// delete prompts/skills, archive the handler repo, revoke
/// grants. Pinned handler entries are retained (historical
/// revisions keep their snapshots) but runtime enforcement
/// refuses package transitions once removed.
pub async fn remove_package(
    State(st): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Path(id): Path<String>,
) -> ApiResult {
    gate(&st)?;
    let owner_id = owner(&identity)?;
    let row = fetch_one(
        &st.pool,
        "SELECT * FROM package_installs WHERE id = ? AND owner_id = ?",
        &[json!(id), json!(owner_id)],
    )
    .await?
    .ok_or_else(|| not_found("package install"))?;
    let now = now_rfc3339();
    let contents = fetch_all(
        &st.pool,
        "SELECT * FROM package_contents WHERE package_install_id = ?",
        &[json!(id)],
    )
    .await?;
    for c in &contents {
        let Some(target) = c["target_id"].as_str() else {
            continue;
        };
        match c["kind"].as_str().unwrap_or("") {
            "workflow_template" => {
                crate::db::execute(
                    &st.pool,
                    "UPDATE workflow_templates SET archived_at = ?, updated_at = ? \
                     WHERE id = ? AND owner_id = ?",
                    &[
                        json!(now.clone()),
                        json!(now.clone()),
                        json!(target),
                        json!(owner_id),
                    ],
                )
                .await?;
            }
            "prompt" => {
                crate::db::execute(
                    &st.pool,
                    "DELETE FROM saved_prompts WHERE id = ? AND owner_id = ?",
                    &[json!(target), json!(owner_id)],
                )
                .await?;
            }
            "skill" => {
                crate::db::execute(
                    &st.pool,
                    "DELETE FROM package_skills WHERE id = ? AND owner_id = ?",
                    &[json!(target), json!(owner_id)],
                )
                .await?;
            }
            _ => {}
        }
    }
    if let Some(repo_id) = row["handler_repo_id"].as_str() {
        crate::db::execute(
            &st.pool,
            "UPDATE handler_repos SET status = 'archived', archived_at = ?, \
             updated_at = ? WHERE id = ? AND owner_id = ?",
            &[
                json!(now.clone()),
                json!(now.clone()),
                json!(repo_id),
                json!(owner_id),
            ],
        )
        .await?;
    }
    record_grants(&st, &owner_id, row["name"].as_str().unwrap_or(""), &[]).await?;
    let mut history: Vec<Value> = row["provenance_json"]["history"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    history.push(json!({"event": "removed", "at": now,
        "version": row["version"], "digest": row["bundle_digest"]}));
    crate::db::execute(
        &st.pool,
        "UPDATE package_installs SET status = 'removed', granted_json = '[]', \
         removed_at = ?, updated_at = ?, provenance_json = ? WHERE id = ?",
        &[
            json!(now.clone()),
            json!(now),
            json!(json!({
                "manifest_provenance": row["provenance_json"]["manifest_provenance"],
                "history": history,
            })
            .to_string()),
            json!(id),
        ],
    )
    .await?;
    let row = fetch_one(
        &st.pool,
        "SELECT * FROM package_installs WHERE id = ? AND owner_id = ?",
        &[json!(id), json!(owner_id)],
    )
    .await?
    .ok_or_else(|| not_found("package install"))?;
    Ok(Json(install_view(&st, &row).await?).into_response())
}

// ---------- runtime enforcement ----------

/// Runtime exceed-effects gate, called before every transition
/// of a package-installed template revision (and for pinned
/// package handlers): the package must still be installed and
/// the transition's needed capabilities must be covered by the
/// granted subset approved at install review. Granted network
/// still passes through the R4 sandbox network policy in the
/// executor; this gate is the grant ceiling above it.
pub(crate) async fn enforce_package_grant(
    st: &AppState,
    run_id: &str,
    transition: &raxor_workflow::template::TemplateTransition,
) -> Result<(), HandlerFailure> {
    let denied = |msg: String| HandlerFailure {
        error_class: "package_grant_denied".into(),
        message: msg,
        retryable: false,
    };
    let run = fetch_one(
        &st.pool,
        "SELECT owner_id, workflow_template_revision_id FROM workflow_runs WHERE id = ?",
        &[json!(run_id)],
    )
    .await
    .ok()
    .flatten();
    let Some(run) = run else { return Ok(()) };
    let owner_id = run["owner_id"].as_str().unwrap_or("").to_string();
    let revision = fetch_one(
        &st.pool,
        "SELECT provenance_json FROM workflow_template_revisions WHERE id = ?",
        &[run["workflow_template_revision_id"].clone()],
    )
    .await
    .ok()
    .flatten();
    let provenance = revision
        .as_ref()
        .map(|r| r["provenance_json"].clone())
        .unwrap_or(Value::Null);
    let install = if provenance["source"] == "package_install" {
        match provenance["package_install_id"].as_str() {
            Some(id) => fetch_one(
                &st.pool,
                "SELECT * FROM package_installs WHERE id = ? AND owner_id = ?",
                &[json!(id), json!(owner_id)],
            )
            .await
            .ok()
            .flatten(),
            None => None,
        }
    } else if let Some(pin) = &transition.handler_pin {
        fetch_one(
            &st.pool,
            "SELECT * FROM package_installs WHERE handler_repo_id = ? AND owner_id = ?",
            &[json!(pin.registry_id), json!(owner_id)],
        )
        .await
        .ok()
        .flatten()
    } else {
        None
    };
    let Some(install) = install else {
        // Not a package transition — but a package provenance
        // whose install row vanished must fail closed.
        if provenance["source"] == "package_install" {
            return Err(denied(
                "package install record is missing; refusing to run package transition".into(),
            ));
        }
        return Ok(());
    };
    if install["status"] != "installed" {
        return Err(denied(format!(
            "package {} is {} (not installed); refusing to run its transitions",
            install["name"].as_str().unwrap_or(""),
            install["status"].as_str().unwrap_or("")
        )));
    }
    let granted: Vec<String> = install["granted_json"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let needed = match crate::handler_registry::pinned_script_spec(st, &owner_id, transition).await
    {
        Some(spec) => handler_capabilities(&spec).grant_ids(),
        None => transition_capabilities(
            &transition.handler_key,
            transition.handler_schema_version,
            &[],
        )
        .grant_ids(),
    };
    let uncovered = uncovered_grants(&granted, &needed);
    if uncovered.is_empty() {
        Ok(())
    } else {
        Err(denied(format!(
            "package {} transition {} needs capabilities not granted at install: {} \
             (granted: {})",
            install["name"].as_str().unwrap_or(""),
            transition.key,
            uncovered.join(", "),
            granted.join(", ")
        )))
    }
}
