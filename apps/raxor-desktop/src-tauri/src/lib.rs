// RAXOR app entry (desktop + mobile). Desktop spawns the
// persistent headless raxor-server sidecar; Android has no
// host shell for sidecars, so the mobile build is a thin
// client that connects to a remote raxor-server.
use tauri::Manager;
#[cfg(desktop)]
use tauri_plugin_shell::ShellExt;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_shell::init())
        .setup(|app| {
            #[cfg(desktop)]
            {
                let lake = app
                    .path()
                    .app_data_dir()
                    .map(|d| d.join("lake"))
                    .unwrap_or_else(|_| std::path::PathBuf::from(".raxor-lake"));
                let _ = std::fs::create_dir_all(&lake);
                let sidecar = app
                    .shell()
                    .sidecar("raxor-server")
                    .expect("sidecar configured");
                let (_rx, _child) = sidecar
                    .env("RAXOR_LAKE_DIR", lake.to_string_lossy().to_string())
                    .env("RAXOR_BIND", "127.0.0.1:8787")
                    .spawn()
                    .expect("spawn raxor-server sidecar");
            }
            #[cfg(mobile)]
            let _ = app;
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running RAXOR");
}
