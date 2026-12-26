//! RSI R7 federated marketplace index format
//! (docs/MARKETPLACE.md): a static JSON index
//! (`raxor.marketplace-index.v1`) published in a git repo, as a
//! local file, or over plain http(s) — no central hosting. Each
//! entry points at an R5 signed bundle (inline, a path relative
//! to the index, or a URL). The index itself is *untrusted
//! discovery metadata*: name/version/digest/signer claims in the
//! index are cross-checked against the fetched bundle at refresh
//! time, and provenance shown in the UI comes from the bundle
//! (signer, digest, declared capabilities), never from index
//! claims alone. Discovery never installs; install is the R5
//! grant review over the exact bundle bytes the index referenced.
//!
//! This module is pure: index parsing/validation, trust labels,
//! declared-effects summaries, search/filter matching, and
//! version comparison. Fetching (git/file/http), caching, and
//! the API live in `raxor-server::marketplace`.
use crate::package::{CapabilityManifest, PackageBundle};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const INDEX_SCHEMA: &str = "raxor.marketplace-index.v1";
pub const DEFAULT_INDEX_PATH: &str = "raxor-index.json";
/// Caps so a hostile or broken index cannot exhaust the server:
/// index document, entries per index, tags per entry.
pub const MAX_INDEX_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_INDEX_ENTRIES: usize = 500;
pub const MAX_ENTRY_TAGS: usize = 32;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MarketplaceIndex {
    pub schema: String,
    /// Human name for this index (display only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generated_at: Option<String>,
    #[serde(default)]
    pub packages: Vec<IndexEntry>,
}

/// Where an entry's R5 bundle lives. Exactly one of the three
/// fields is set (validated):
/// - `bundle`: the bundle JSON inline in the index;
/// - `path`: relative path next to the index (in the same git
///   repo at the same ref, beside the index file, or resolved
///   against the index URL);
/// - `url`: absolute http(s) URL of the bundle JSON.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BundleRef {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

impl BundleRef {
    pub fn kind(&self) -> &'static str {
        if self.bundle.is_some() {
            "inline"
        } else if self.path.is_some() {
            "path"
        } else if self.url.is_some() {
            "url"
        } else {
            "missing"
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IndexEntry {
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub homepage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    /// Index-claimed bundle digest (sha256 hex). Optional; when
    /// present it must match the fetched bundle or the entry is
    /// flagged `digest_mismatch` and is not installable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    /// Index-claimed signer fingerprint. Display cross-check
    /// only; the bundle's own signature decides trust.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signer_fingerprint: Option<String>,
    pub bundle: BundleRef,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IndexError {
    pub code: String,
    pub message: String,
    pub path: String,
}

impl IndexError {
    fn new(code: &str, path: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            path: path.into(),
        }
    }
}

/// A relative bundle/index path inside a repo or beside an index
/// file: no absolute paths, no `..`, no backslashes, no control
/// characters, no empty segments. This is what keeps a hostile
/// index from reading outside its own repo/directory.
pub fn validate_relative_path(path: &str) -> Result<(), String> {
    let path = path.trim();
    if path.is_empty() || path.len() > 512 {
        return Err("path is required (max 512 chars)".into());
    }
    if path.starts_with('/') || path.starts_with('\\') || path.contains('\\') {
        return Err(format!(
            "path {path:?} must be relative with '/' separators"
        ));
    }
    if path.chars().any(|c| c.is_control()) {
        return Err(format!("path {path:?} contains control characters"));
    }
    for seg in path.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(format!(
                "path {path:?} must not contain empty, '.' or '..' segments"
            ));
        }
    }
    Ok(())
}

fn valid_package_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 200
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '/'))
        && !name.starts_with(['.', '-', '/'])
}

fn valid_version(version: &str) -> bool {
    let core = version.split(['-', '+']).next().unwrap_or("");
    let parts: Vec<&str> = core.split('.').collect();
    (1..=4).contains(&parts.len())
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
        && version.len() <= 64
        && version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
}

/// Parse + validate an index document. Structural problems with
/// the document as a whole (wrong schema, oversize, too many
/// entries) are fatal `Err`; per-entry problems are collected so
/// one broken entry does not hide the rest of the index — the
/// server caches those entries with their errors and marks them
/// not installable.
pub fn parse_index(text: &str) -> Result<(MarketplaceIndex, Vec<IndexError>), Vec<IndexError>> {
    if text.len() > MAX_INDEX_BYTES {
        return Err(vec![IndexError::new(
            "index_too_large",
            "",
            format!("index exceeds {MAX_INDEX_BYTES} bytes"),
        )]);
    }
    let index: MarketplaceIndex = serde_json::from_str(text).map_err(|e| {
        vec![IndexError::new(
            "index_parse",
            "",
            format!("index does not match {INDEX_SCHEMA}: {e}"),
        )]
    })?;
    if index.schema != INDEX_SCHEMA {
        return Err(vec![IndexError::new(
            "index_schema",
            "schema",
            format!("schema must be {INDEX_SCHEMA}, got {:?}", index.schema),
        )]);
    }
    if index.packages.len() > MAX_INDEX_ENTRIES {
        return Err(vec![IndexError::new(
            "index_too_many_entries",
            "packages",
            format!(
                "index lists {} packages; cap is {MAX_INDEX_ENTRIES}",
                index.packages.len()
            ),
        )]);
    }
    let mut errors = Vec::new();
    let mut seen: Vec<(String, String)> = Vec::new();
    for (i, entry) in index.packages.iter().enumerate() {
        let at = format!("packages[{i}]");
        if !valid_package_name(&entry.name) {
            errors.push(IndexError::new(
                "entry_name",
                &at,
                format!("package name {:?} is invalid", entry.name),
            ));
        }
        if !valid_version(&entry.version) {
            errors.push(IndexError::new(
                "entry_version",
                &at,
                format!(
                    "version {:?} is not a dotted-numeric version",
                    entry.version
                ),
            ));
        }
        if entry.description.len() > 2000 {
            errors.push(IndexError::new(
                "entry_description",
                &at,
                "description exceeds 2000 chars",
            ));
        }
        if entry.tags.len() > MAX_ENTRY_TAGS
            || entry.tags.iter().any(|t| t.is_empty() || t.len() > 64)
        {
            errors.push(IndexError::new(
                "entry_tags",
                &at,
                format!("tags must be 1..=64 chars, at most {MAX_ENTRY_TAGS}"),
            ));
        }
        if let Some(digest) = &entry.digest {
            if digest.len() != 64 || !digest.chars().all(|c| c.is_ascii_hexdigit()) {
                errors.push(IndexError::new(
                    "entry_digest",
                    &at,
                    "digest must be 64 hex chars (sha256)",
                ));
            }
        }
        let refs = [
            entry.bundle.bundle.is_some(),
            entry.bundle.path.is_some(),
            entry.bundle.url.is_some(),
        ]
        .iter()
        .filter(|b| **b)
        .count();
        if refs != 1 {
            errors.push(IndexError::new(
                "entry_bundle_ref",
                &at,
                "bundle must set exactly one of bundle (inline), path, or url",
            ));
        }
        if let Some(path) = &entry.bundle.path {
            if let Err(e) = validate_relative_path(path) {
                errors.push(IndexError::new("entry_bundle_path", &at, e));
            }
        }
        if let Some(url) = &entry.bundle.url {
            if !(url.starts_with("https://") || url.starts_with("http://"))
                || url.len() > 2048
                || url.chars().any(|c| c.is_control() || c == ' ')
            {
                errors.push(IndexError::new(
                    "entry_bundle_url",
                    &at,
                    "bundle url must be an http(s) URL (max 2048 chars)",
                ));
            }
        }
        let key = (entry.name.clone(), entry.version.clone());
        if seen.contains(&key) {
            errors.push(IndexError::new(
                "entry_duplicate",
                &at,
                format!("duplicate entry {} {}", entry.name, entry.version),
            ));
        } else {
            seen.push(key);
        }
    }
    Ok((index, errors))
}

/// Errors belonging to one entry (`packages[i]`), for caching an
/// entry with exactly its own problems.
pub fn entry_errors(errors: &[IndexError], index: usize) -> Vec<IndexError> {
    let at = format!("packages[{index}]");
    errors.iter().filter(|e| e.path == at).cloned().collect()
}

/// Trust label for a fetched bundle, relative to this server's
/// own signing key. This is the label the UI shows; it never
/// upgrades an unknown signer to trusted — approval at grant
/// review is the owner's explicit TOFU decision (R5/X6).
pub fn trust_label(bundle: &PackageBundle, local_fingerprint: Option<&str>) -> &'static str {
    match bundle.signature_status() {
        "valid" => match (bundle.signer_fingerprint(), local_fingerprint) {
            (Some(fp), Some(local)) if fp == local => "signed_local_key",
            _ => "signed_unknown_signer",
        },
        "unsigned" => "unsigned",
        _ => "invalid_signature",
    }
}

pub fn trust_label_text(label: &str) -> &'static str {
    match label {
        "signed_local_key" => "signed · this server's key",
        "signed_unknown_signer" => "signed · unknown signer (verify fingerprint)",
        "unsigned" => "UNSIGNED — install refused",
        "invalid_signature" => "SIGNATURE INVALID — install refused",
        _ => "unknown trust state",
    }
}

/// One-line declared-effects summary from the signed manifest:
/// the effect classes + reach the grant review will ask about.
pub fn declared_effects_summary(caps: &CapabilityManifest) -> String {
    let grants = caps.grant_ids();
    if grants.is_empty() {
        "no effects declared (pure data)".into()
    } else {
        grants.join(", ")
    }
}

/// Numeric dotted-version comparison (pre-release suffixes are
/// ignored for ordering, same rule as R5 install relations).
pub fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
    let tuple = |v: &str| -> Vec<u64> {
        v.split(['-', '+'])
            .next()
            .unwrap_or("")
            .split('.')
            .map(|p| p.parse().unwrap_or(0))
            .collect()
    };
    let (ta, tb) = (tuple(a), tuple(b));
    for i in 0..ta.len().max(tb.len()) {
        let ord = ta.get(i).unwrap_or(&0).cmp(tb.get(i).unwrap_or(&0));
        if ord != std::cmp::Ordering::Equal {
            return ord;
        }
    }
    std::cmp::Ordering::Equal
}

/// Cross-check index claims against the fetched bundle. Returns
/// mismatch errors; any mismatch makes the entry not
/// installable (the index is advertising something other than
/// what it delivers).
pub fn cross_check(entry: &IndexEntry, bundle: &PackageBundle) -> Vec<IndexError> {
    let mut errors = Vec::new();
    if entry.name != bundle.manifest.name {
        errors.push(IndexError::new(
            "name_mismatch",
            "",
            format!(
                "index names {} but the bundle is {}",
                entry.name, bundle.manifest.name
            ),
        ));
    }
    if entry.version != bundle.manifest.version {
        errors.push(IndexError::new(
            "version_mismatch",
            "",
            format!(
                "index lists version {} but the bundle is {}",
                entry.version, bundle.manifest.version
            ),
        ));
    }
    if let Some(digest) = &entry.digest {
        if !digest.eq_ignore_ascii_case(&bundle.digest()) {
            errors.push(IndexError::new(
                "digest_mismatch",
                "",
                "index digest does not match the fetched bundle digest",
            ));
        }
    }
    if let Some(fp) = &entry.signer_fingerprint {
        match bundle.signer_fingerprint() {
            Some(actual) if actual.eq_ignore_ascii_case(fp) => {}
            _ => errors.push(IndexError::new(
                "signer_mismatch",
                "",
                "index signer fingerprint does not match the bundle signer",
            )),
        }
    }
    errors
}

/// Discovery search/filter over cached entries. All fields are
/// optional; text search matches name/description/author/tags.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EntryFilter {
    pub query: Option<String>,
    pub tag: Option<String>,
    /// Declared effect class, e.g. `pure`, `local_idempotent`,
    /// `external_non_idempotent`.
    pub effect: Option<String>,
    pub network: Option<bool>,
    /// `none` | `read` | `write` (declared workspace reach).
    pub workspace: Option<String>,
    pub trust: Option<String>,
    pub installable_only: bool,
}

/// The cached-entry facts discovery filtering matches against.
pub struct EntryFacts<'a> {
    pub name: &'a str,
    pub description: &'a str,
    pub author: Option<&'a str>,
    pub tags: &'a [String],
    pub caps: &'a CapabilityManifest,
    pub trust: &'a str,
    pub installable: bool,
}

pub fn entry_matches(filter: &EntryFilter, facts: &EntryFacts<'_>) -> bool {
    let EntryFacts {
        name,
        description,
        author,
        tags,
        caps,
        trust,
        installable,
    } = *facts;
    if filter.installable_only && !installable {
        return false;
    }
    if let Some(tag) = &filter.tag {
        if !tags.iter().any(|t| t.eq_ignore_ascii_case(tag)) {
            return false;
        }
    }
    if let Some(effect) = &filter.effect {
        let declared: Vec<String> = caps
            .effect_classes
            .iter()
            .map(|e| crate::package::effect_name(*e).to_string())
            .collect();
        if !declared.iter().any(|e| e == effect) {
            return false;
        }
    }
    if let Some(network) = filter.network {
        if caps.network != network {
            return false;
        }
    }
    if let Some(workspace) = &filter.workspace {
        if &caps.workspace != workspace {
            return false;
        }
    }
    if let Some(trust_filter) = &filter.trust {
        // `signed` matches either signed label.
        let ok = if trust_filter == "signed" {
            trust.starts_with("signed")
        } else {
            trust == trust_filter
        };
        if !ok {
            return false;
        }
    }
    if let Some(query) = &filter.query {
        let q = query.trim().to_lowercase();
        if !q.is_empty() {
            let haystack = format!(
                "{} {} {} {}",
                name.to_lowercase(),
                description.to_lowercase(),
                author.unwrap_or("").to_lowercase(),
                tags.join(" ").to_lowercase()
            );
            if !q.split_whitespace().all(|word| haystack.contains(word)) {
                return false;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::{build_bundle, PackageContents, PackagePrompt};
    use serde_json::json;

    fn bundle(name: &str, version: &str, sign: Option<[u8; 32]>) -> PackageBundle {
        let mut b = build_bundle(
            name,
            version,
            "demo",
            Some("alice"),
            "2026-12-26T00:00:00Z",
            json!({"source": "test"}),
            PackageContents {
                prompts: vec![PackagePrompt {
                    title: "Hi".into(),
                    body: "hello".into(),
                }],
                ..Default::default()
            },
        );
        if let Some(seed) = sign {
            b.sign(&seed, Some("alice"), "2026-12-26T00:00:00Z");
        }
        b
    }

    fn entry(name: &str, version: &str) -> IndexEntry {
        IndexEntry {
            name: name.into(),
            version: version.into(),
            description: "demo pack".into(),
            author: Some("alice".into()),
            tags: vec!["demo".into()],
            homepage: None,
            license: None,
            digest: None,
            signer_fingerprint: None,
            bundle: BundleRef {
                path: Some(format!("packages/{name}.json")),
                ..Default::default()
            },
        }
    }

    #[test]
    fn parse_index_accepts_valid_and_collects_entry_errors() {
        let good = entry("com.example.greet", "1.0.0");
        let mut bad = entry("com.example.bad", "not-a-version");
        bad.bundle.path = Some("../escape.json".into());
        let dup = entry("com.example.greet", "1.0.0");
        let index = MarketplaceIndex {
            schema: INDEX_SCHEMA.into(),
            name: Some("demo index".into()),
            description: None,
            generated_at: None,
            packages: vec![good, bad, dup],
        };
        let text = serde_json::to_string(&index).unwrap();
        let (parsed, errors) = parse_index(&text).unwrap();
        assert_eq!(parsed.packages.len(), 3);
        let codes: Vec<&str> = errors.iter().map(|e| e.code.as_str()).collect();
        assert!(codes.contains(&"entry_version"), "{codes:?}");
        assert!(codes.contains(&"entry_bundle_path"), "{codes:?}");
        assert!(codes.contains(&"entry_duplicate"), "{codes:?}");
        assert!(entry_errors(&errors, 0).is_empty());
        assert_eq!(entry_errors(&errors, 1).len(), 2);
    }

    #[test]
    fn parse_index_rejects_wrong_schema_and_garbage() {
        assert!(parse_index("{}").is_err());
        assert!(parse_index("not json").is_err());
        let wrong = json!({"schema": "other.v1", "packages": []}).to_string();
        let err = parse_index(&wrong).unwrap_err();
        assert_eq!(err[0].code, "index_schema");
    }

    #[test]
    fn relative_paths_cannot_escape() {
        assert!(validate_relative_path("packages/a.json").is_ok());
        assert!(validate_relative_path("raxor-index.json").is_ok());
        for bad in ["../a.json", "/etc/passwd", "a//b.json", "a/./b", "a\\b", ""] {
            assert!(validate_relative_path(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn trust_labels_cover_signed_unknown_unsigned_invalid() {
        let signed = bundle("com.example.x", "1.0.0", Some([7u8; 32]));
        let fp = signed.signer_fingerprint().unwrap();
        assert_eq!(trust_label(&signed, Some(&fp)), "signed_local_key");
        assert_eq!(trust_label(&signed, Some("0000")), "signed_unknown_signer");
        assert_eq!(trust_label(&signed, None), "signed_unknown_signer");
        let unsigned = bundle("com.example.x", "1.0.0", None);
        assert_eq!(trust_label(&unsigned, None), "unsigned");
        let mut tampered = signed.clone();
        tampered.manifest.description = "tampered".into();
        assert_eq!(trust_label(&tampered, None), "invalid_signature");
        assert!(trust_label_text("unsigned").contains("refused"));
    }

    #[test]
    fn cross_check_flags_mismatched_claims() {
        let b = bundle("com.example.x", "1.2.0", Some([7u8; 32]));
        let mut e = entry("com.example.x", "1.2.0");
        e.digest = Some(b.digest());
        e.signer_fingerprint = b.signer_fingerprint();
        assert!(cross_check(&e, &b).is_empty());
        e.digest = Some("0".repeat(64));
        e.version = "9.9.9".into();
        let codes: Vec<String> = cross_check(&e, &b).into_iter().map(|x| x.code).collect();
        assert!(codes.contains(&"digest_mismatch".to_string()), "{codes:?}");
        assert!(codes.contains(&"version_mismatch".to_string()), "{codes:?}");
    }

    #[test]
    fn version_ordering_and_filter_matching() {
        use std::cmp::Ordering::*;
        assert_eq!(compare_versions("1.10.0", "1.9.9"), Greater);
        assert_eq!(compare_versions("2.0", "2.0.0"), Equal);
        assert_eq!(compare_versions("0.9", "1.0"), Less);

        let caps = CapabilityManifest {
            network: true,
            workspace: "read".into(),
            ..Default::default()
        };
        let tags = vec!["Greeting".to_string()];
        let f = EntryFilter {
            query: Some("greet alice".into()),
            tag: Some("greeting".into()),
            network: Some(true),
            workspace: Some("read".into()),
            trust: Some("signed".into()),
            installable_only: true,
            ..Default::default()
        };
        let facts = |trust: &'static str, installable: bool| EntryFacts {
            name: "com.example.greet",
            description: "a greeting pack",
            author: Some("alice"),
            tags: &tags,
            caps: &caps,
            trust,
            installable,
        };
        assert!(entry_matches(&f, &facts("signed_unknown_signer", true)));
        assert!(!entry_matches(&f, &facts("unsigned", false)));
        assert_eq!(declared_effects_summary(&caps), "network, workspace:read");
    }
}
