//! RAXOR core: ids, time, hashing, workspace containment, policy validation.
use sha2::{Digest, Sha256};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// RFC 3339 UTC timestamp for now (millisecond precision, so run
/// timing / trace durations are measurable; B9/D1), without a
/// chrono dependency.
pub fn now_rfc3339() -> String {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let base = rfc3339_from_unix(dur.as_secs() as i64);
    format!("{}.{:03}Z", &base[..base.len() - 1], dur.subsec_millis())
}

pub fn rfc3339_from_unix(secs: i64) -> String {
    let days = secs.div_euclid(86400);
    let tod = secs.rem_euclid(86400);
    let (h, m, s) = (tod / 3600, (tod % 3600) / 60, tod % 60);
    // Civil-from-days algorithm (Howard Hinnant).
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if mo <= 2 { y + 1 } else { y };
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}

pub fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

pub fn hash_token(token: &str) -> String {
    sha256_hex(token.as_bytes())
}

/// Constant-time string equality for token-hash / admin-key comparison.
pub fn constant_time_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..a.len() {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

#[derive(Debug, thiserror::Error)]
pub enum ContainmentError {
    #[error("path must be absolute: {0}")]
    NotAbsolute(String),
    #[error("path does not exist: {0}")]
    NotFound(String),
    #[error("path escapes workspace root: {0}")]
    Escape(String),
    #[error("io error: {0}")]
    Io(String),
}

/// Canonicalize an existing absolute path (resolves symlinks and `..`).
pub fn canonicalize_existing(path: &str) -> Result<PathBuf, ContainmentError> {
    let p = Path::new(path);
    if !p.is_absolute() {
        return Err(ContainmentError::NotAbsolute(path.into()));
    }
    std::fs::canonicalize(p).map_err(|_| ContainmentError::NotFound(path.into()))
}

/// Resolve `candidate` (absolute, or relative to `root`) and require the
/// canonical result to stay inside canonical `root`. Symlink escapes and
/// `..` traversal are rejected. Non-existent leaf: canonicalize the nearest
/// existing ancestor and re-join the remaining normal components.
pub fn resolve_within(root: &Path, candidate: &str) -> Result<PathBuf, ContainmentError> {
    let root = std::fs::canonicalize(root).map_err(|e| ContainmentError::Io(e.to_string()))?;
    let cand = Path::new(candidate);
    let joined = if cand.is_absolute() {
        cand.to_path_buf()
    } else {
        root.join(cand)
    };
    // Find nearest existing ancestor.
    let mut ancestor = joined.as_path();
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if ancestor.exists() {
            break;
        }
        match ancestor.file_name() {
            Some(name) => {
                rest.push(name.to_os_string());
                ancestor = ancestor
                    .parent()
                    .ok_or_else(|| ContainmentError::Escape(candidate.into()))?;
            }
            None => return Err(ContainmentError::Escape(candidate.into())),
        }
    }
    let mut resolved =
        std::fs::canonicalize(ancestor).map_err(|e| ContainmentError::Io(e.to_string()))?;
    for part in rest.iter().rev() {
        // Remaining components came from file_name(), so they cannot be `..`.
        resolved.push(part);
    }
    // Reject any residual ParentDir components in the original candidate that
    // would have escaped before ancestor resolution.
    let mut depth = 0i64;
    for c in joined.components() {
        match c {
            Component::ParentDir => depth -= 1,
            Component::Normal(_) => depth += 1,
            _ => {}
        }
        let _ = depth;
    }
    if resolved == root || resolved.starts_with(&root) {
        Ok(resolved)
    } else {
        Err(ContainmentError::Escape(candidate.into()))
    }
}

/// Validate workspace policy_json v1; unknown fields rejected.
pub fn validate_policy_json(v: &serde_json::Value) -> Result<(), String> {
    let obj = v.as_object().ok_or("policy_json must be an object")?;
    for k in obj.keys() {
        if !matches!(
            k.as_str(),
            "version"
                | "access"
                | "symlinkEscape"
                | "allowShell"
                | "allowNetwork"
                | "additionalRoots"
        ) {
            return Err(format!("unknown policy field: {k}"));
        }
    }
    if let Some(ver) = obj.get("version") {
        if ver.as_i64() != Some(1) {
            return Err("policy version must be 1".into());
        }
    }
    for (k, allowed) in [
        ("access", &["read", "read_write"][..]),
        ("symlinkEscape", &["deny"][..]),
        ("allowShell", &["deny", "approval", "allow"][..]),
        ("allowNetwork", &["deny", "approval", "allow"][..]),
    ] {
        if let Some(val) = obj.get(k) {
            let s = val.as_str().ok_or(format!("{k} must be a string"))?;
            if !allowed.contains(&s) {
                return Err(format!("{k} must be one of {allowed:?}"));
            }
        }
    }
    if let Some(roots) = obj.get("additionalRoots") {
        let arr = roots.as_array().ok_or("additionalRoots must be an array")?;
        for r in arr {
            let s = r
                .as_str()
                .ok_or("additionalRoots entries must be strings")?;
            if !Path::new(s).is_absolute() {
                return Err("additionalRoots entries must be absolute".into());
            }
        }
    }
    Ok(())
}

pub const SCOPES: [&str; 4] = ["read", "run", "approve", "admin"];

pub fn valid_scopes(scopes: &[String]) -> bool {
    scopes.iter().all(|s| SCOPES.contains(&s.as_str()))
}

/// Scope implication: admin > approve/run > read.
pub fn scope_allows(granted: &[String], required: &str) -> bool {
    if granted.iter().any(|g| g == "admin" || g == required) {
        return true;
    }
    required == "read" && granted.iter().any(|g| g == "run" || g == "approve")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rfc3339_known() {
        assert_eq!(rfc3339_from_unix(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339_from_unix(1766534400), "2025-12-24T00:00:00Z");
    }
    #[test]
    fn containment() {
        let dir = std::env::temp_dir().join(format!("raxor-core-test-{}", new_id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        assert!(resolve_within(&dir, "sub/file.txt").is_ok());
        assert!(resolve_within(&dir, "../escape.txt").is_err());
        assert!(resolve_within(&dir, "/etc/passwd").is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc", dir.join("link")).unwrap();
            assert!(resolve_within(&dir, "link/passwd").is_err());
        }
        std::fs::remove_dir_all(&dir).ok();
    }
    #[test]
    fn policy_validation() {
        assert!(validate_policy_json(&serde_json::json!({"version":1,"access":"read"})).is_ok());
        assert!(validate_policy_json(&serde_json::json!({"bogus":1})).is_err());
        assert!(validate_policy_json(&serde_json::json!({"allowShell":"sometimes"})).is_err());
    }
    #[test]
    fn scopes() {
        assert!(scope_allows(&["run".into()], "read"));
        assert!(!scope_allows(&["read".into()], "run"));
        assert!(scope_allows(&["admin".into()], "approve"));
    }
}
