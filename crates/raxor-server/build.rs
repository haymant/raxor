//! Embed the built web UI into the single binary
//! (docs/DISTRIBUTION.md). No include_dir/rust-embed dependency
//! (not in Cargo.lock / offline cache): walk the dist dir at
//! build time and generate a static table of include_bytes!.
//!
//! Source dir: $RAXOR_EMBED_UI_DIR, else ../../apps/raxor-ui/dist
//! relative to this crate. When absent (fresh clone, crates.io
//! package), the table is empty and the server falls back to
//! $RAXOR_UI_DIR at runtime — `raxor --proxy` then serves API
//! only until the UI is built and the binary rebuilt:
//!   pnpm --filter @raxor/ui-app build && cargo build --release -p raxor-server
use std::path::{Path, PathBuf};

const MAX_TOTAL_BYTES: u64 = 128 * 1024 * 1024;

fn mime(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "text/javascript",
        Some("css") => "text/css",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("avif") => "image/avif",
        Some("ico") => "image/x-icon",
        Some("json" | "map") => "application/json",
        Some("webmanifest") => "application/manifest+json",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("ttf") => "font/ttf",
        Some("txt") => "text/plain; charset=utf-8",
        Some("wasm") => "application/wasm",
        _ => "application/octet-stream",
    }
}

fn walk(dir: &Path, root: &Path, out: &mut Vec<(String, PathBuf)>, total: &mut u64) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let path = e.path();
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            walk(&path, root, out, total);
        } else if ft.is_file() {
            *total += e.metadata().map(|m| m.len()).unwrap_or(0);
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, path));
        }
    }
}

fn main() {
    println!("cargo:rerun-if-env-changed=RAXOR_EMBED_UI_DIR");
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let dist = std::env::var_os("RAXOR_EMBED_UI_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| manifest.join("../../apps/raxor-ui/dist"));
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let mut files = Vec::new();
    let mut total = 0u64;
    if dist.join("index.html").is_file() {
        println!("cargo:rerun-if-changed={}", dist.display());
        walk(&dist, &dist, &mut files, &mut total);
        if total > MAX_TOTAL_BYTES {
            println!("cargo:warning=UI dist is {total} bytes (> {MAX_TOTAL_BYTES}); not embedding");
            files.clear();
        }
    } else {
        // Re-run once the UI is built.
        println!("cargo:rerun-if-changed={}", dist.display());
    }
    let mut code = String::from(
        "/// (path, mime, bytes) for the embedded web UI; empty when\n\
         /// the UI was not built before this binary.\n\
         pub static EMBEDDED_UI: &[(&str, &str, &[u8])] = &[\n",
    );
    for (rel, path) in &files {
        let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.clone());
        code.push_str(&format!(
            "    ({rel:?}, {:?}, include_bytes!({:?})),\n",
            mime(path),
            abs.to_string_lossy()
        ));
    }
    code.push_str("];\n");
    std::fs::write(out_dir.join("embedded_ui.rs"), code).unwrap();
}
