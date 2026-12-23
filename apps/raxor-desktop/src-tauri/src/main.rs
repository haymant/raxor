// RAXOR desktop: persistent headless raxor-server sidecar + webview UI.
// The server is authoritative; the webview is a thin AG-UI client.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use tauri::Manager;
use tauri_plugin_shell::ShellExt;

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_shell::init())
        .setup(|app| {
            let lake = app
                .path()
                .app_data_dir()
                .map(|d| d.join("lake"))
                .unwrap_or_else(|_| std::path::PathBuf::from(".raxor-lake"));
            let _ = std::fs::create_dir_all(&lake);
            let sidecar = app.shell().sidecar("raxor-server").expect("sidecar configured");
            let (_rx, _child) = sidecar
                .env("RAXOR_LAKE_DIR", lake.to_string_lossy().to_string())
                .env("RAXOR_BIND", "127.0.0.1:8787")
                .spawn()
                .expect("spawn raxor-server sidecar");
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running RAXOR desktop");
}
