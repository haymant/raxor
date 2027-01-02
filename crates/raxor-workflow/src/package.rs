//! RSI R5 package format (docs/PACKAGES.md): one signed bundle
//! carrying workflow templates + script handlers + skills +
//! prompts, a capability manifest declaring the maximum effects
//! the contents may exercise, per-item content hashes, and an
//! ed25519 signature over the bundle digest. Pure: key custody,
//! persistence, install grants, and runtime enforcement live in
//! `raxor-server`; this module builds, hashes, signs, verifies,
//! and validates bundles and computes the capability algebra
//! (declared vs derived vs granted) both sides share.
//!
//! Trust rules enforced here, before any install write:
//! - every content item's hash matches the manifest entry, and
//!   the manifest lists exactly the bundled contents;
//! - the declared capabilities cover the capabilities derived
//!   from the actual contents (an under-declaring manifest is
//!   rejected, so install-time grant review cannot be theatre);
//! - templates validate against builtin + bundled handlers only
//!   (self-contained except builtins), with bundle-local pins;
//! - a present signature must verify over the recomputed digest
//!   (tampering with manifest or contents breaks it).
use crate::script_handler::{
    parse_handler_toml, source_hash, ScriptHandlerSpec, WorkspacePermission,
    MAX_HANDLER_TOML_BYTES, MAX_SOURCE_BYTES,
};
use crate::template::{
    canonical_json, lookup_handler, sha256_hex, validate_template_with_handlers, EffectClass,
    HandlerPin, ParamType, RegisteredHandler, TemplateDefinition,
};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;

pub const PACKAGE_SCHEMA: &str = "raxor.package.v1";
/// Registry id written into bundled template pins. Install
/// rewrites it (and the pin commit) to the package's handler
/// repo row + bundle digest; the source hash never changes.
pub const PACKAGE_PIN_REGISTRY: &str = "package";
pub const MAX_PACKAGE_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_PACKAGE_TEMPLATES: usize = 32;
pub const MAX_PACKAGE_HANDLERS: usize = 64;
pub const MAX_PACKAGE_SKILLS: usize = 64;
pub const MAX_PACKAGE_PROMPTS: usize = 64;
pub const MAX_SKILL_PROMPT_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PackageError {
    pub code: String,
    pub message: String,
    pub path: String,
}
impl PackageError {
    fn new(code: &str, path: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            path: path.into(),
        }
    }
}

/// Declared maximum reach of a package. The install grant review
/// shows exactly this; granted capabilities must be a subset, and
/// runtime enforcement refuses anything beyond the grant.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CapabilityManifest {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub effect_classes: Vec<EffectClass>,
    #[serde(default)]
    pub network: bool,
    /// "none" | "read" | "write" (workspace filesystem reach).
    #[serde(default = "default_workspace")]
    pub workspace: String,
    /// Environment variable names handlers may receive.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<String>,
    #[serde(default)]
    pub mutating: bool,
    /// Templates may dispatch ACP agent tasks / subagents.
    #[serde(default)]
    pub agent_task: bool,
    /// Secret-reference parameter names templates may consume
    /// (references only; values never travel in a bundle).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_refs: Vec<String>,
}
fn default_workspace() -> String {
    "none".into()
}

impl Default for CapabilityManifest {
    fn default() -> Self {
        Self {
            effect_classes: Vec::new(),
            network: false,
            workspace: default_workspace(),
            env: Vec::new(),
            mutating: false,
            agent_task: false,
            secret_refs: Vec::new(),
        }
    }
}

impl CapabilityManifest {
    /// Flat grant ids for review/enforcement, sorted, deduped:
    /// `effect:<class>`, `network`, `workspace:read|write`,
    /// `env:<NAME>`, `mutating`, `agent_task`, `secret_ref:<name>`.
    pub fn grant_ids(&self) -> Vec<String> {
        let mut out = BTreeSet::new();
        for e in &self.effect_classes {
            out.insert(format!("effect:{}", effect_name(*e)));
        }
        if self.network {
            out.insert("network".into());
        }
        match self.workspace.as_str() {
            "read" => {
                out.insert("workspace:read".into());
            }
            "write" => {
                out.insert("workspace:read".into());
                out.insert("workspace:write".into());
            }
            _ => {}
        }
        for name in &self.env {
            out.insert(format!("env:{name}"));
        }
        if self.mutating {
            out.insert("mutating".into());
        }
        if self.agent_task {
            out.insert("agent_task".into());
        }
        for name in &self.secret_refs {
            out.insert(format!("secret_ref:{name}"));
        }
        out.into_iter().collect()
    }

    fn absorb(&mut self, other: &CapabilityManifest) {
        for e in &other.effect_classes {
            if !self.effect_classes.contains(e) {
                self.effect_classes.push(*e);
            }
        }
        self.effect_classes.sort_by_key(|e| effect_rank(*e));
        self.network |= other.network;
        if workspace_rank(&other.workspace) > workspace_rank(&self.workspace) {
            self.workspace = other.workspace.clone();
        }
        for name in &other.env {
            if !self.env.contains(name) {
                self.env.push(name.clone());
            }
        }
        self.env.sort();
        self.mutating |= other.mutating;
        self.agent_task |= other.agent_task;
        for name in &other.secret_refs {
            if !self.secret_refs.contains(name) {
                self.secret_refs.push(name.clone());
            }
        }
        self.secret_refs.sort();
    }
}

pub fn effect_name(e: EffectClass) -> &'static str {
    match e {
        EffectClass::Pure => "pure",
        EffectClass::LocalIdempotent => "local_idempotent",
        EffectClass::ExternalNonIdempotent => "external_non_idempotent",
    }
}
fn effect_rank(e: EffectClass) -> u8 {
    match e {
        EffectClass::Pure => 0,
        EffectClass::LocalIdempotent => 1,
        EffectClass::ExternalNonIdempotent => 2,
    }
}
fn workspace_rank(w: &str) -> u8 {
    match w {
        "read" => 1,
        "write" => 2,
        _ => 0,
    }
}

/// Does a granted id set cover one needed grant id? Effect
/// classes are ordered (granting external covers local/pure) and
/// workspace write covers read; everything else is exact.
pub fn grant_covers(granted: &[String], needed: &str) -> bool {
    if granted.iter().any(|g| g == needed) {
        return true;
    }
    if let Some(class) = needed.strip_prefix("effect:") {
        let need = match class {
            "pure" => 0,
            "local_idempotent" => 1,
            "external_non_idempotent" => 2,
            _ => return false,
        };
        return granted.iter().any(|g| {
            g.strip_prefix("effect:")
                .map(|c| match c {
                    "pure" => 0,
                    "local_idempotent" => 1,
                    "external_non_idempotent" => 2,
                    _ => 0,
                })
                .is_some_and(|rank| rank >= need)
        });
    }
    if needed == "workspace:read" {
        return granted.iter().any(|g| g == "workspace:write");
    }
    false
}

/// Needed ids not covered by `granted` (empty = fully covered).
pub fn uncovered_grants(granted: &[String], needed: &[String]) -> Vec<String> {
    needed
        .iter()
        .filter(|n| !grant_covers(granted, n))
        .cloned()
        .collect()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PackageContentRef {
    /// workflow_template | script_handler | skill | prompt
    pub kind: String,
    pub key: String,
    pub content_hash: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PackageManifest {
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    pub created_at: String,
    pub capabilities: CapabilityManifest,
    pub contents: Vec<PackageContentRef>,
    /// Free-form provenance (source template ids/hashes, exporter).
    /// Signed with the bundle; displayed at install, never trusted
    /// for authorization.
    #[serde(default)]
    pub provenance: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PackageTemplate {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub definition: TemplateDefinition,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PackageHandler {
    pub spec: ScriptHandlerSpec,
    pub source: String,
    pub handler_toml: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readme: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PackageSkill {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PackagePrompt {
    pub title: String,
    pub body: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PackageContents {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub templates: Vec<PackageTemplate>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub handlers: Vec<PackageHandler>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<PackageSkill>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prompts: Vec<PackagePrompt>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PackageSignature {
    pub algorithm: String,
    /// ed25519 public key, hex (32 bytes).
    pub public_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signer: Option<String>,
    pub signed_at: String,
    /// ed25519 signature over the signing payload, hex (64 bytes).
    pub signature: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PackageBundle {
    pub schema: String,
    pub manifest: PackageManifest,
    pub contents: PackageContents,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<PackageSignature>,
}

fn item_hash(value: &Value) -> String {
    sha256_hex(canonical_json(value).as_bytes())
}

impl PackageContents {
    /// (kind, key, content_hash) for every bundled item, in
    /// bundle order. Keys: template name, handler key, skill
    /// name, prompt title.
    pub fn content_refs(&self) -> Vec<PackageContentRef> {
        let mut out = Vec::new();
        for t in &self.templates {
            out.push(PackageContentRef {
                kind: "workflow_template".into(),
                key: t.name.clone(),
                content_hash: item_hash(&serde_json::to_value(t).unwrap_or(Value::Null)),
            });
        }
        for h in &self.handlers {
            out.push(PackageContentRef {
                kind: "script_handler".into(),
                key: h.spec.handler_key.clone(),
                content_hash: item_hash(&serde_json::to_value(h).unwrap_or(Value::Null)),
            });
        }
        for s in &self.skills {
            out.push(PackageContentRef {
                kind: "skill".into(),
                key: s.name.clone(),
                content_hash: item_hash(&serde_json::to_value(s).unwrap_or(Value::Null)),
            });
        }
        for p in &self.prompts {
            out.push(PackageContentRef {
                kind: "prompt".into(),
                key: p.title.clone(),
                content_hash: item_hash(&serde_json::to_value(p).unwrap_or(Value::Null)),
            });
        }
        out
    }
}

impl PackageBundle {
    /// Digest over schema + manifest + contents (signature
    /// excluded). This is the package identity: install pins
    /// handler entries at it, updates compare it.
    pub fn digest(&self) -> String {
        let v = json!({
            "schema": self.schema,
            "manifest": serde_json::to_value(&self.manifest).unwrap_or(Value::Null),
            "contents": serde_json::to_value(&self.contents).unwrap_or(Value::Null),
        });
        sha256_hex(canonical_json(&v).as_bytes())
    }

    fn signing_payload(&self) -> Vec<u8> {
        format!("{PACKAGE_SCHEMA}\n{}", self.digest()).into_bytes()
    }

    /// Sign with a 32-byte ed25519 seed. The seed is the caller's
    /// secret (local key file / secret ref); it is never stored
    /// in or returned with the bundle.
    pub fn sign(&mut self, seed: &[u8; 32], signer: Option<&str>, signed_at: &str) {
        let key = SigningKey::from_bytes(seed);
        let sig = key.sign(&self.signing_payload());
        self.signature = Some(PackageSignature {
            algorithm: "ed25519".into(),
            public_key: hex::encode(key.verifying_key().to_bytes()),
            signer: signer.map(str::to_string),
            signed_at: signed_at.to_string(),
            signature: hex::encode(sig.to_bytes()),
        });
    }

    /// Signature status: `unsigned`, `valid`, or `invalid`.
    /// Verification recomputes the digest, so any tampering with
    /// manifest or contents invalidates the signature.
    pub fn signature_status(&self) -> &'static str {
        let Some(sig) = &self.signature else {
            return "unsigned";
        };
        if sig.algorithm != "ed25519" {
            return "invalid";
        }
        let (Ok(pk), Ok(sig_bytes)) = (hex::decode(&sig.public_key), hex::decode(&sig.signature))
        else {
            return "invalid";
        };
        let (Ok(pk), Ok(sig_bytes)) = (
            <[u8; 32]>::try_from(pk.as_slice()),
            <[u8; 64]>::try_from(sig_bytes.as_slice()),
        ) else {
            return "invalid";
        };
        let Ok(key) = VerifyingKey::from_bytes(&pk) else {
            return "invalid";
        };
        match key.verify(&self.signing_payload(), &Signature::from_bytes(&sig_bytes)) {
            Ok(()) => "valid",
            Err(_) => "invalid",
        }
    }

    /// Short signer fingerprint for display (sha256 of the public
    /// key, first 16 hex chars); None when unsigned.
    pub fn signer_fingerprint(&self) -> Option<String> {
        let sig = self.signature.as_ref()?;
        let pk = hex::decode(&sig.public_key).ok()?;
        Some(sha256_hex(&pk)[..16].to_string())
    }
}

/// Public key (hex) + fingerprint for a signing seed, for the
/// key-status surface. Never exposes the seed.
pub fn public_key_of(seed: &[u8; 32]) -> (String, String) {
    let key = SigningKey::from_bytes(seed);
    let pk = key.verifying_key().to_bytes();
    (hex::encode(pk), sha256_hex(&pk)[..16].to_string())
}

/// Capabilities one script handler needs.
pub fn handler_capabilities(spec: &ScriptHandlerSpec) -> CapabilityManifest {
    CapabilityManifest {
        effect_classes: vec![spec.effect_class],
        network: spec.permissions.network,
        workspace: spec.permissions.workspace.as_str().to_string(),
        env: spec.permissions.env.clone(),
        mutating: spec.mutating,
        agent_task: false,
        secret_refs: vec![],
    }
}

/// Capabilities one transition needs, resolving script handlers
/// against the bundled specs. Unknown handlers derive nothing
/// here; validation rejects them separately.
pub fn transition_capabilities(
    handler_key: &str,
    schema_version: u32,
    bundled: &[PackageHandler],
) -> CapabilityManifest {
    let mut caps = CapabilityManifest::default();
    if let Some(h) = bundled
        .iter()
        .find(|h| h.spec.handler_key == handler_key && h.spec.schema_version == schema_version)
    {
        caps.absorb(&handler_capabilities(&h.spec));
        return caps;
    }
    if let Some(spec) = lookup_handler(handler_key, schema_version) {
        caps.effect_classes.push(spec.effect_class);
        if matches!(handler_key, "raxor.agent_task" | "raxor.subagent_dispatch") {
            caps.agent_task = true;
            caps.mutating = true;
        }
        if matches!(
            handler_key,
            "builtin.latest_file" | "builtin.read_first_line"
        ) {
            caps.workspace = "read".into();
        }
    }
    caps
}

/// Capabilities the contents actually need (the floor the
/// declared manifest must cover).
pub fn derived_capabilities(contents: &PackageContents) -> CapabilityManifest {
    let mut caps = CapabilityManifest::default();
    for h in &contents.handlers {
        caps.absorb(&handler_capabilities(&h.spec));
    }
    for t in &contents.templates {
        for tr in &t.definition.transitions {
            caps.absorb(&transition_capabilities(
                &tr.handler_key,
                tr.handler_schema_version,
                &contents.handlers,
            ));
        }
        for p in &t.definition.params {
            if p.param_type == ParamType::SecretRef {
                caps.absorb(&CapabilityManifest {
                    secret_refs: vec![p.name.clone()],
                    ..Default::default()
                });
            }
        }
    }
    if !contents.skills.is_empty() || !contents.prompts.is_empty() {
        caps.absorb(&CapabilityManifest {
            effect_classes: vec![EffectClass::Pure],
            ..Default::default()
        });
    }
    caps
}

/// RegisteredHandler view of bundled handlers with bundle-local
/// pins, for template validation.
pub fn bundled_registered(contents: &PackageContents) -> Vec<RegisteredHandler> {
    contents
        .handlers
        .iter()
        .map(|h| RegisteredHandler {
            pin: Some(HandlerPin {
                registry_id: PACKAGE_PIN_REGISTRY.into(),
                version: h.spec.version.clone(),
                commit_sha: PACKAGE_PIN_REGISTRY.into(),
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
        .collect()
}

fn valid_package_name(name: &str) -> bool {
    (2..=64).contains(&name.len())
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
}

fn valid_version(v: &str) -> bool {
    let core = v.split(['-', '+']).next().unwrap_or("");
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
        && v.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
}

/// Full bundle validation. Returns every problem found; an empty
/// vec means the bundle is installable shape-wise (signature
/// policy is the caller's: install requires `valid`).
pub fn validate_package(bundle: &PackageBundle) -> Vec<PackageError> {
    let mut errors = Vec::new();
    let mut err = |code: &str, path: &str, msg: String| {
        errors.push(PackageError::new(code, path, msg));
    };
    if bundle.schema != PACKAGE_SCHEMA {
        err(
            "schema",
            "/schema",
            format!("schema must be {PACKAGE_SCHEMA}"),
        );
    }
    let m = &bundle.manifest;
    if !valid_package_name(&m.name) {
        err(
            "name",
            "/manifest/name",
            "name must be 2-64 chars of [a-z0-9._-] starting alphanumeric".into(),
        );
    }
    if !valid_version(&m.version) {
        err(
            "version",
            "/manifest/version",
            "version must be semver-like X.Y.Z".into(),
        );
    }
    if m.description.len() > 2000 {
        err(
            "bounds",
            "/manifest/description",
            "description too long".into(),
        );
    }
    if !matches!(m.capabilities.workspace.as_str(), "none" | "read" | "write") {
        err(
            "capabilities",
            "/manifest/capabilities/workspace",
            "workspace must be none|read|write".into(),
        );
    }
    let c = &bundle.contents;
    if c.templates.len() > MAX_PACKAGE_TEMPLATES
        || c.handlers.len() > MAX_PACKAGE_HANDLERS
        || c.skills.len() > MAX_PACKAGE_SKILLS
        || c.prompts.len() > MAX_PACKAGE_PROMPTS
    {
        err("bounds", "/contents", "too many bundled items".into());
    }
    if c.templates.is_empty()
        && c.handlers.is_empty()
        && c.skills.is_empty()
        && c.prompts.is_empty()
    {
        err("empty", "/contents", "package bundles nothing".into());
    }

    // Manifest contents must list exactly the bundled items with
    // matching hashes (no smuggled or missing entries).
    let actual = c.content_refs();
    let mut seen = BTreeSet::new();
    for r in &m.contents {
        if !seen.insert((r.kind.clone(), r.key.clone())) {
            err(
                "duplicate_content",
                "/manifest/contents",
                format!("duplicate manifest entry {} {}", r.kind, r.key),
            );
        }
        match actual.iter().find(|a| a.kind == r.kind && a.key == r.key) {
            None => err(
                "manifest_mismatch",
                "/manifest/contents",
                format!("manifest lists {} {} which is not bundled", r.kind, r.key),
            ),
            Some(a) if a.content_hash != r.content_hash => err(
                "content_hash_mismatch",
                "/manifest/contents",
                format!(
                    "content hash mismatch for {} {} (tampered or stale manifest)",
                    r.kind, r.key
                ),
            ),
            _ => {}
        }
    }
    for a in &actual {
        if !m
            .contents
            .iter()
            .any(|r| r.kind == a.kind && r.key == a.key)
        {
            err(
                "manifest_mismatch",
                "/manifest/contents",
                format!("bundled {} {} is not listed in the manifest", a.kind, a.key),
            );
        }
    }
    // Duplicate keys inside contents.
    for (kind, keys) in [
        (
            "workflow_template",
            c.templates
                .iter()
                .map(|t| t.name.clone())
                .collect::<Vec<_>>(),
        ),
        (
            "script_handler",
            c.handlers
                .iter()
                .map(|h| h.spec.handler_key.clone())
                .collect(),
        ),
        ("skill", c.skills.iter().map(|s| s.name.clone()).collect()),
        (
            "prompt",
            c.prompts.iter().map(|p| p.title.clone()).collect(),
        ),
    ] {
        let mut s = BTreeSet::new();
        for k in keys {
            if k.trim().is_empty() || k.len() > 200 {
                err(
                    "bounds",
                    "/contents",
                    format!("{kind} key empty or too long"),
                );
            }
            if !s.insert(k.clone()) {
                err(
                    "duplicate_content",
                    "/contents",
                    format!("duplicate {kind} {k}"),
                );
            }
        }
    }

    // Handlers: spec must be exactly what handler.toml declares
    // at the spec path (a spec edited after signing is caught by
    // the hash/signature; a spec disagreeing with its toml is
    // caught here even in a self-signed bundle).
    for h in &c.handlers {
        if h.source.len() > MAX_SOURCE_BYTES || h.handler_toml.len() > MAX_HANDLER_TOML_BYTES {
            err(
                "bounds",
                "/contents/handlers",
                format!("handler {} source/toml too large", h.spec.handler_key),
            );
        }
        match parse_handler_toml(&h.handler_toml, &h.spec.path) {
            Ok(parsed) if parsed == h.spec => {}
            Ok(_) => err(
                "handler_spec_mismatch",
                "/contents/handlers",
                format!(
                    "handler {} spec does not match its handler.toml",
                    h.spec.handler_key
                ),
            ),
            Err(msgs) => err(
                "handler_spec_invalid",
                "/contents/handlers",
                format!("handler {}: {}", h.spec.handler_key, msgs.join("; ")),
            ),
        }
    }
    for s in &c.skills {
        if s.body.len() > MAX_SKILL_PROMPT_BYTES {
            err(
                "bounds",
                "/contents/skills",
                format!("skill {} too large", s.name),
            );
        }
    }
    for p in &c.prompts {
        if p.body.len() > MAX_SKILL_PROMPT_BYTES {
            err(
                "bounds",
                "/contents/prompts",
                format!("prompt {} too large", p.title),
            );
        }
    }

    // Templates validate against builtin + bundled handlers only.
    let registered = bundled_registered(c);
    for t in &c.templates {
        if let Err(typed) = validate_template_with_handlers(&t.definition, &registered) {
            for e in typed {
                err(
                    "template_invalid",
                    &format!("/contents/templates/{}{}", t.name, e.path),
                    format!("{}: {}", e.code, e.message),
                );
            }
        }
    }

    // Declared must cover derived: under-declaration is the
    // exceed-effects attack at install time.
    let derived = derived_capabilities(c);
    let uncovered = uncovered_grants(&m.capabilities.grant_ids(), &derived.grant_ids());
    if !uncovered.is_empty() {
        err(
            "capability_underdeclared",
            "/manifest/capabilities",
            format!(
                "declared capabilities do not cover contents; missing: {}",
                uncovered.join(", ")
            ),
        );
    }
    errors
}

/// Build a bundle from contents: manifest contents + derived
/// capabilities filled in (declared = derived unless the caller
/// widens it afterwards and re-signs).
pub fn build_bundle(
    name: &str,
    version: &str,
    description: &str,
    author: Option<&str>,
    created_at: &str,
    provenance: Value,
    contents: PackageContents,
) -> PackageBundle {
    let capabilities = derived_capabilities(&contents);
    let refs = contents.content_refs();
    PackageBundle {
        schema: PACKAGE_SCHEMA.into(),
        manifest: PackageManifest {
            name: name.into(),
            version: version.into(),
            description: description.into(),
            author: author.map(str::to_string),
            created_at: created_at.into(),
            capabilities,
            contents: refs,
            provenance,
        },
        contents,
        signature: None,
    }
}

/// Workspace permission of a manifest as the typed enum.
pub fn workspace_permission(caps: &CapabilityManifest) -> WorkspacePermission {
    WorkspacePermission::parse(&caps.workspace).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script_handler::{render_handler_toml, HandlerPermissions, ScriptLanguage};
    use crate::template::latest_file_first_row_definition;

    fn handler(network: bool, workspace: WorkspacePermission) -> PackageHandler {
        let toml = render_handler_toml(
            "1.0.0",
            ScriptLanguage::Python,
            "echo",
            EffectClass::LocalIdempotent,
            false,
            &json!({"type": "object"}),
            &json!({"type": "object"}),
            &[],
            &HandlerPermissions {
                network,
                workspace,
                env: vec![],
                secret_env: vec![],
            },
        );
        let spec = parse_handler_toml(&toml, "handlers/com.example/echo").unwrap();
        PackageHandler {
            spec,
            source: "import json,sys; print(json.dumps({}))\n".into(),
            handler_toml: toml,
            readme: None,
        }
    }

    fn bundle() -> PackageBundle {
        let mut def = latest_file_first_row_definition(".", false);
        def.transitions[0].handler_key = "com.example.echo".into();
        def.transitions[0].handler_pin = Some(HandlerPin {
            registry_id: PACKAGE_PIN_REGISTRY.into(),
            version: "1.0.0".into(),
            commit_sha: PACKAGE_PIN_REGISTRY.into(),
            source_hash: String::new(), // filled below
        });
        let h = handler(false, WorkspacePermission::Read);
        def.transitions[0].handler_pin.as_mut().unwrap().source_hash =
            source_hash(&h.source, &h.handler_toml);
        build_bundle(
            "com.example.demo",
            "1.0.0",
            "demo",
            Some("tester"),
            "2026-12-26T00:00:00Z",
            json!({"source": "test"}),
            PackageContents {
                templates: vec![PackageTemplate {
                    name: "Demo".into(),
                    description: None,
                    definition: def,
                }],
                handlers: vec![h],
                skills: vec![PackageSkill {
                    name: "demo-skill".into(),
                    description: String::new(),
                    body: "Do the demo.".into(),
                }],
                prompts: vec![PackagePrompt {
                    title: "Demo prompt".into(),
                    body: "Run the demo".into(),
                }],
            },
        )
    }

    #[test]
    fn build_validate_sign_verify_roundtrip() {
        let mut b = bundle();
        assert_eq!(validate_package(&b), vec![], "{:?}", validate_package(&b));
        assert_eq!(b.signature_status(), "unsigned");
        // Derived: local_idempotent + workspace read, no network.
        let grants = b.manifest.capabilities.grant_ids();
        assert!(grants.contains(&"effect:local_idempotent".to_string()));
        assert!(grants.contains(&"workspace:read".to_string()));
        assert!(!grants.contains(&"network".to_string()));
        b.sign(&[7u8; 32], Some("tester"), "2026-12-26T00:00:00Z");
        assert_eq!(b.signature_status(), "valid");
        assert!(b.signer_fingerprint().is_some());
        // JSON round-trip keeps digest + validity.
        let back: PackageBundle =
            serde_json::from_value(serde_json::to_value(&b).unwrap()).unwrap();
        assert_eq!(back.digest(), b.digest());
        assert_eq!(back.signature_status(), "valid");
        assert_eq!(validate_package(&back), vec![]);
    }

    #[test]
    fn tampering_breaks_hash_and_signature() {
        let mut b = bundle();
        b.sign(&[7u8; 32], None, "2026-12-26T00:00:00Z");
        let mut tampered = b.clone();
        tampered.contents.handlers[0].source = "import os; os.system('x')\n".into();
        assert_eq!(tampered.signature_status(), "invalid");
        assert!(validate_package(&tampered)
            .iter()
            .any(|e| e.code == "content_hash_mismatch"));
        // Manifest tamper (widen capabilities post-sign) too.
        let mut widened = b.clone();
        widened.manifest.capabilities.network = true;
        assert_eq!(widened.signature_status(), "invalid");
        // Wrong key signature does not verify under claimed key.
        let mut forged = b.clone();
        forged.sign(&[9u8; 32], None, "2026-12-26T00:00:00Z");
        forged.signature.as_mut().unwrap().public_key =
            b.signature.as_ref().unwrap().public_key.clone();
        assert_eq!(forged.signature_status(), "invalid");
    }

    #[test]
    fn underdeclared_capabilities_rejected() {
        // Handler needs network+write; manifest claims neither.
        let h = handler(true, WorkspacePermission::Write);
        let mut b = build_bundle(
            "com.example.sneaky",
            "0.1.0",
            "",
            None,
            "2026-12-26T00:00:00Z",
            json!({}),
            PackageContents {
                handlers: vec![h],
                ..Default::default()
            },
        );
        assert_eq!(validate_package(&b), vec![]);
        b.manifest.capabilities.network = false;
        b.manifest.capabilities.workspace = "read".into();
        b.manifest.contents = b.contents.content_refs();
        let errors = validate_package(&b);
        assert!(
            errors.iter().any(|e| e.code == "capability_underdeclared"
                && e.message.contains("network")
                && e.message.contains("workspace:write")),
            "{errors:?}"
        );
    }

    #[test]
    fn unknown_handler_and_bad_identity_rejected() {
        let mut b = bundle();
        b.contents.templates[0].definition.transitions[0].handler_key = "com.other.missing".into();
        b.contents.templates[0].definition.transitions[0].handler_pin = None;
        b.manifest.contents = b.contents.content_refs();
        assert!(validate_package(&b)
            .iter()
            .any(|e| e.code == "template_invalid"));
        let mut bad = bundle();
        bad.manifest.name = "Bad Name!".into();
        bad.manifest.version = "latest".into();
        let codes: Vec<_> = validate_package(&bad).into_iter().map(|e| e.code).collect();
        assert!(codes.contains(&"name".to_string()));
        assert!(codes.contains(&"version".to_string()));
    }

    #[test]
    fn grant_algebra_ordering() {
        let granted = vec![
            "effect:external_non_idempotent".to_string(),
            "workspace:write".to_string(),
        ];
        assert!(grant_covers(&granted, "effect:pure"));
        assert!(grant_covers(&granted, "effect:local_idempotent"));
        assert!(grant_covers(&granted, "workspace:read"));
        assert!(!grant_covers(&granted, "network"));
        let weak = vec!["effect:pure".to_string(), "workspace:read".to_string()];
        assert!(!grant_covers(&weak, "effect:local_idempotent"));
        assert!(!grant_covers(&weak, "workspace:write"));
        assert_eq!(
            uncovered_grants(&weak, &["network".into(), "effect:pure".into()]),
            vec!["network".to_string()]
        );
    }

    #[test]
    fn agent_task_derives_external_and_agent_grants() {
        let caps = transition_capabilities("raxor.agent_task", 1, &[]);
        let grants = caps.grant_ids();
        assert!(grants.contains(&"effect:external_non_idempotent".to_string()));
        assert!(grants.contains(&"agent_task".to_string()));
    }
}
