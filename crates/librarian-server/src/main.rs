use anyhow::Result;
use librarian_core::db::LibrarianDb;
use librarian_core::imp_bridge::ImpBridgeClient;
use librarian_core::librarian_data_dir;
use librarian_server::{spawn_server, AppState};

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info".into()),
        )
        .init();

    let db_path = librarian_data_dir().join("librarian.db");
    let db = LibrarianDb::open(&db_path)?;
    let imp_url = std::env::var("IMP_DAEMON_URL")
        .unwrap_or_else(|_| "http://127.0.0.1:18888".to_string());
    let bridge = ImpBridgeClient::new(&imp_url);
    bridge.spawn_playback_guard_ws();

    let addr = spawn_server(
        AppState {
            db,
            bridge,
            on_focus_window: None,
        },
        18899,
    )
    .await?;
    tracing::info!("imp-librarian headless server listening on http://{addr}");
    tokio::signal::ctrl_c().await?;
    Ok(())
}
