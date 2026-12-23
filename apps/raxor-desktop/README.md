# RAXOR desktop (Tauri v2, macOS first)
Unsigned draft scaffold. Sidecar: `raxor-server` binary placed at
`src-tauri/binaries/raxor-server-<target-triple>` by CI/release script.
Cannot build/sign macOS on the Linux build VM — use the `macos` GitHub
Actions workflow or a Mac. Signing/notarization needs Apple Developer
credentials (see docs/RELEASE-SETUP.md).
