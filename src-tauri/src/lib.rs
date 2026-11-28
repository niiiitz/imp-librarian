use librarian_core::db::LibrarianDb;
use librarian_core::imp_bridge::ImpBridgeClient;
use librarian_core::librarian_data_dir;
use librarian_server::{reveal_in_os_file_manager, spawn_server, AppState};
use std::sync::{Arc, Mutex};
use tauri::Manager;

struct ServerEndpointState {
    base_url: Mutex<String>,
}

#[tauri::command]
fn get_api_base_url(state: tauri::State<'_, ServerEndpointState>) -> String {
    state.base_url.lock().unwrap().clone()
}

#[tauri::command]
fn reveal_path(path: String) -> Result<(), String> {
    reveal_in_os_file_manager(&path).map_err(|e| e.to_string())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info".into()),
        )
        .init();

    let app_handle_slot: Arc<Mutex<Option<tauri::AppHandle>>> = Arc::new(Mutex::new(None));
    let focus_handle_slot = Arc::clone(&app_handle_slot);

    let rt = tokio::runtime::Runtime::new().expect("create tokio runtime");
    let base_url = rt.block_on(async {
        let db_path = librarian_data_dir().join("librarian.db");
        let db = LibrarianDb::open(&db_path).expect("open librarian.db");
        let imp_url = std::env::var("IMP_DAEMON_URL")
            .unwrap_or_else(|_| "http://127.0.0.1:18888".to_string());
        let bridge = ImpBridgeClient::new(&imp_url);
        bridge.spawn_playback_guard_ws();

        let state = AppState {
            db,
            bridge,
            on_focus_window: Some(Arc::new(move || {
                if let Ok(guard) = focus_handle_slot.lock() {
                    if let Some(ref handle) = *guard {
                        let win = handle
                            .get_webview_window("main")
                            .or_else(|| handle.webview_windows().into_values().next());
                        if let Some(w) = win {
                            let _ = w.unminimize();
                            let _ = w.show();
                            let _ = w.set_focus();
                        }
                    }
                }
            })),
        };
        let addr = spawn_server(state, 18899)
            .await
            .expect("bind librarian-server");
        format!("http://{addr}")
    });

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .setup(move |app| {
            if let Ok(mut guard) = app_handle_slot.lock() {
                *guard = Some(app.handle().clone());
            }
            Ok(())
        })
        .manage(ServerEndpointState {
            base_url: Mutex::new(base_url),
        })
        .invoke_handler(tauri::generate_handler![get_api_base_url, reveal_path])
        .run(tauri::generate_context!())
        .expect("error while running Imp Librarian");
}
