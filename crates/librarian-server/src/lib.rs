use anyhow::Result;
use axum::{
    body::Body,
    extract::{DefaultBodyLimit, Path as AxumPath, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Json, Router,
};
use librarian_core::apply::{
    apply_staged_batch, get_apply_progress, prune_selected_empty_directories,
    resolve_existing_unicode_path, scan_empty_directories_for_db, undo_journal_by_id,
};
use librarian_core::artist_containers::scan_artist_containers;
use librarian_core::artwork_audit::{
    build_collections_catalog, detect_cover_image_mime, fetch_remote_cover_image,
    filter_and_paginate_catalog, get_batch_year_lookup_progress, resolve_steamgriddb_api_key,
    search_multi_source_covers, stage_data_url_cover_image, start_batch_year_lookup,
    stop_batch_year_lookup,
};
use librarian_core::coherence::scan_collection_coherence;
use librarian_core::consolidation::{
    extract_dj_mix_artist, normalize_album_key, scan_consolidation,
};
use librarian_core::db::{LibrarianDb, MountStateRecord, TrackQueryFilter};
use librarian_core::discogs::{
    build_collection_enrichment_preview, fetch_catalog_release_detail,
    get_deep_catalog_scan_progress, resolve_discogs_token, run_deep_catalog_scan_with_summary,
    search_collection_releases, start_background_deep_catalog_scan, stop_deep_catalog_scan,
};
use librarian_core::identity::{
    get_batch_identify_progress, identify_track_with_context, resolve_acoustid_api_key,
    start_batch_identify, start_second_pass_unmatched_rescue, stop_batch_identify,
};
use librarian_core::imp_bridge::{get_scan_progress, scan_directory_into_db, ImpBridgeClient};
use librarian_core::mount_monitor::probe_mount_with_timeout;
use librarian_core::staging::{
    list_staged_views, preflight_staged_operations, stage_operations, OperationKind,
    StagedOperationInput,
};
use librarian_core::tagging::{extract_embedded_artwork, read_track_tags};
use librarian_core::{
    load_saved_api_keys, now_unix_sec, resolve_local_cached_art_file, sanitize_path_component,
    save_api_keys, ApiKeySettings,
};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use tower_http::cors::CorsLayer;
use tower_http::services::{ServeDir, ServeFile};

pub type FocusWindowHook = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone)]
pub struct AppState {
    pub db: LibrarianDb,
    pub bridge: ImpBridgeClient,
    pub on_focus_window: Option<FocusWindowHook>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FocusTrackRequest {
    pub seq: u64,
    pub target_tab: String,
    pub track: librarian_core::db::LocalTrackRecord,
}

static PENDING_FOCUS_TRACK: OnceLock<Mutex<Option<FocusTrackRequest>>> = OnceLock::new();
static FOCUS_SEQ_COUNTER: AtomicU64 = AtomicU64::new(0);

fn pending_focus_lock() -> &'static Mutex<Option<FocusTrackRequest>> {
    PENDING_FOCUS_TRACK.get_or_init(|| Mutex::new(None))
}

pub fn build_router(state: AppState) -> Router {
    let mut router = Router::new()
        .route("/api/status", get(status_handler))
        .route(
            "/api/settings/api-keys",
            get(get_api_keys_handler).post(save_api_keys_handler),
        )
        .route("/api/sync/snapshot", post(sync_snapshot_handler))
        .route("/api/scan/folder", post(scan_folder_handler))
        .route("/api/scan/progress", get(scan_progress_handler))
        .route("/api/mounts", get(mounts_handler))
        .route("/api/mounts/probe", post(mounts_probe_handler))
        .route("/api/inventory", get(inventory_handler))
        .route("/api/artist-containers/scan", get(artist_containers_scan_handler))
        .route("/api/consolidation/scan", get(consolidation_scan_handler))
        .route("/api/collections/audit", get(collections_audit_handler))
        .route("/api/collections/catalog", get(collections_catalog_handler))
        .route("/api/collections/art", get(collections_art_handler))
        .route(
            "/api/collections/fetch-image",
            post(collections_fetch_image_handler),
        )
        .route(
            "/api/collections/stage-image",
            post(collections_stage_image_handler),
        )
        .route(
            "/api/collections/search-covers",
            post(collections_search_covers_handler),
        )
        .route(
            "/api/collections/year-lookup/start",
            post(collections_year_lookup_start_handler),
        )
        .route(
            "/api/collections/year-lookup/status",
            get(collections_year_lookup_status_handler),
        )
        .route(
            "/api/collections/year-lookup/stop",
            post(collections_year_lookup_stop_handler),
        )
        .route("/api/collections/lookup", post(collections_lookup_handler))
        .route(
            "/api/collections/preview-release",
            post(collections_preview_release_handler),
        )
        .route(
            "/api/collections/deep-scan",
            post(collections_deep_scan_handler),
        )
        .route(
            "/api/collections/deep-scan/start",
            post(collections_deep_scan_start_handler),
        )
        .route(
            "/api/collections/deep-scan/status",
            get(collections_deep_scan_status_handler),
        )
        .route(
            "/api/collections/deep-scan/stop",
            post(collections_deep_scan_stop_handler),
        )
        .route("/api/library/import-folder", post(library_import_folder_handler))
        .route("/api/decisions", post(decisions_handler))
        .route("/api/tracks/tags", get(track_tags_handler))
        .route("/api/tracks/audio", get(track_audio_handler))
        .route("/api/tracks/identify", post(track_identify_handler))
        .route("/api/tracks/resolve", post(track_resolve_handler))
        .route("/api/focus-track", post(focus_track_handler))
        .route("/api/focus-track/pending", get(focus_track_pending_handler))
        .route("/api/identity/batch/start", post(batch_identify_start_handler))
        .route("/api/identity/batch/status", get(batch_identify_status_handler))
        .route("/api/identity/batch/stop", post(batch_identify_stop_handler))
        .route("/api/identity/unlabeled-count", get(unlabeled_count_handler))
        .route("/api/staging", get(staging_list_handler))
        .route("/api/staging/add", post(staging_add_handler))
        .route("/api/staging/:id", delete(staging_delete_handler))
        .route("/api/staging/clear", post(staging_clear_handler))
        .route("/api/staging/preflight", post(staging_preflight_handler))
        .route("/api/staging/apply", post(staging_apply_handler))
        .route("/api/staging/apply-progress", get(staging_apply_progress_handler))
        .route("/api/journals", get(journals_list_handler))
        .route("/api/journals/:id/undo", post(journal_undo_handler))
        .route("/api/fs/reveal", post(fs_reveal_handler))
        .route("/api/fs/empty-folders", get(fs_empty_folders_handler))
        .route(
            "/api/fs/empty-folders/delete",
            post(fs_empty_folders_delete_handler),
        )
        .layer(DefaultBodyLimit::max(64 * 1024 * 1024))
        .layer(CorsLayer::permissive())
        .with_state(state);
    if let Some(ui_dir) = resolve_static_ui_dir() {
        router = router.fallback_service(
            ServeDir::new(&ui_dir).fallback(ServeFile::new(ui_dir.join("index.html"))),
        );
    }
    router
}

fn resolve_static_ui_dir() -> Option<PathBuf> {
    if let Ok(raw) = std::env::var("IMP_LIBRARIAN_UI_DIR") {
        let p = PathBuf::from(raw.trim());
        if p.join("index.html").is_file() {
            return Some(p);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(bin_dir) = exe.parent() {
            if let Some(share_dir) = bin_dir.parent() {
                let sibling = share_dir.join("ui");
                if sibling.join("index.html").is_file() {
                    return Some(sibling);
                }
            }
            let same_dir = bin_dir.join("ui");
            if same_dir.join("index.html").is_file() {
                return Some(same_dir);
            }
        }
    }
    None
}

/// Binds and spawns the local Axum HTTP server on `127.0.0.1:<port>` (or port 0 fallback).
pub async fn spawn_server(state: AppState, preferred_port: u16) -> Result<SocketAddr> {
    let app = build_router(state);
    let listener = match tokio::net::TcpListener::bind(("127.0.0.1", preferred_port)).await {
        Ok(l) => l,
        Err(_) => tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?,
    };
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        if let Err(e) = axum::serve(listener, app).await {
            tracing::error!("librarian-server error: {e}");
        }
    });
    Ok(addr)
}

async fn status_handler(State(state): State<AppState>) -> impl IntoResponse {
    let conn_status = state.bridge.detect_status().await;
    let cached_tracks = state.db.count_cached_tracks().unwrap_or(0);
    let mounts = state.db.list_mount_states().unwrap_or_default();
    let staged_count = state.db.list_staged_operations().map(|v| v.len()).unwrap_or(0);
    let scan_progress = get_scan_progress();
    let discogs_configured = resolve_discogs_token(None).is_some();
    let acoustid_configured = resolve_acoustid_api_key(None).is_some();
    let steamgriddb_configured = resolve_steamgriddb_api_key(None).is_some();
    Json(serde_json::json!({
        "ok": true,
        "imp": conn_status,
        "cached_tracks": cached_tracks,
        "mounts": mounts,
        "staged_count": staged_count,
        "scan_progress": scan_progress,
        "discogs_configured": discogs_configured,
        "acoustid_configured": acoustid_configured,
        "steamgriddb_configured": steamgriddb_configured,
    }))
}

async fn get_api_keys_handler() -> impl IntoResponse {
    let discogs_configured = resolve_discogs_token(None).is_some();
    let acoustid_configured = resolve_acoustid_api_key(None).is_some();
    let steamgriddb_configured = resolve_steamgriddb_api_key(None).is_some();
    let saved = load_saved_api_keys();
    Json(serde_json::json!({
        "ok": true,
        "discogs_configured": discogs_configured,
        "acoustid_configured": acoustid_configured,
        "steamgriddb_configured": steamgriddb_configured,
        "has_saved_discogs_token": saved.discogs_token.is_some(),
        "has_saved_acoustid_key": saved.acoustid_api_key.is_some(),
        "has_saved_steamgriddb_key": saved.steamgriddb_api_key.is_some(),
    }))
}

#[derive(Deserialize, Default)]
struct SaveApiKeysBody {
    discogs_token: Option<String>,
    acoustid_api_key: Option<String>,
    steamgriddb_api_key: Option<String>,
}

async fn save_api_keys_handler(Json(body): Json<SaveApiKeysBody>) -> impl IntoResponse {
    let mut current = load_saved_api_keys();
    if let Some(dt) = body.discogs_token {
        let trimmed = dt.trim();
        current.discogs_token = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        };
    }
    if let Some(ak) = body.acoustid_api_key {
        let trimmed = ak.trim();
        current.acoustid_api_key = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        };
    }
    if let Some(sg) = body.steamgriddb_api_key {
        let trimmed = sg.trim();
        current.steamgriddb_api_key = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        };
    }
    let res = save_api_keys(&ApiKeySettings {
        discogs_token: current.discogs_token,
        acoustid_api_key: current.acoustid_api_key,
        steamgriddb_api_key: current.steamgriddb_api_key,
    });
    match res {
        Ok(()) => Json(serde_json::json!({
            "ok": true,
            "discogs_configured": resolve_discogs_token(None).is_some(),
            "acoustid_configured": resolve_acoustid_api_key(None).is_some(),
            "steamgriddb_configured": resolve_steamgriddb_api_key(None).is_some(),
        })),
        Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
    }
}

async fn scan_progress_handler(State(state): State<AppState>) -> impl IntoResponse {
    let cached_tracks = state.db.count_cached_tracks().unwrap_or(0);
    Json(serde_json::json!({
        "ok": true,
        "progress": get_scan_progress(),
        "cached_tracks": cached_tracks,
    }))
}

#[derive(Deserialize)]
struct TrackIdentifyBody {
    path: String,
    acoustid_api_key: Option<String>,
}

async fn track_identify_handler(
    State(state): State<AppState>,
    Json(body): Json<TrackIdentifyBody>,
) -> impl IntoResponse {
    let p = Path::new(body.path.trim());
    match identify_track_with_context(&state.db, p, body.acoustid_api_key.as_deref()).await {
        Ok(report) => Json(serde_json::json!({ "ok": true, "report": report })),
        Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
    }
}

#[derive(Deserialize, Default)]
struct BatchIdentifyStartBody {
    mode: Option<String>,
    paths: Option<Vec<String>>,
    mount_root: Option<String>,
    fetch_isrc: Option<bool>,
    force_refresh: Option<bool>,
    acoustid_api_key: Option<String>,
}

async fn batch_identify_start_handler(
    State(state): State<AppState>,
    Json(body): Json<BatchIdentifyStartBody>,
) -> impl IntoResponse {
    let mode = body
        .mode
        .unwrap_or_else(|| "unlabeled".to_string())
        .to_ascii_lowercase();
    if mode == "unmatched_rescue" {
        return match start_second_pass_unmatched_rescue(state.db.clone()) {
            Ok(progress) => Json(serde_json::json!({ "ok": true, "progress": progress })),
            Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
        };
    }

    let tracks_res = if mode == "selected" {
        let paths = body.paths.unwrap_or_default();
        if paths.is_empty() {
            return Json(serde_json::json!({
                "ok": false,
                "error": "No selected track paths were provided for batch identification."
            }));
        }
        state.db.get_tracks_by_paths(&paths)
    } else {
        state.db.list_unlabeled_tracks(body.mount_root.as_deref())
    };

    let tracks = match tracks_res {
        Ok(t) => t,
        Err(e) => return Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
    };

    if tracks.is_empty() {
        return Json(serde_json::json!({
            "ok": false,
            "error": "No matching tracks found to identify."
        }));
    }

    match start_batch_identify(
        state.db.clone(),
        tracks,
        mode,
        body.fetch_isrc.unwrap_or(false),
        body.force_refresh.unwrap_or(false),
        body.acoustid_api_key,
    ) {
        Ok(progress) => Json(serde_json::json!({ "ok": true, "progress": progress })),
        Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
    }
}

async fn batch_identify_status_handler(State(state): State<AppState>) -> impl IntoResponse {
    let progress = get_batch_identify_progress(Some(&state.db));
    let unlabeled_count = state.db.count_unlabeled_tracks(None).unwrap_or(0);
    let unmatched_count = state.db.count_unmatched_tracks(None).unwrap_or(0);
    Json(serde_json::json!({
        "ok": true,
        "progress": progress,
        "unlabeled_count": unlabeled_count,
        "unmatched_count": unmatched_count,
    }))
}

async fn batch_identify_stop_handler() -> impl IntoResponse {
    let progress = stop_batch_identify();
    Json(serde_json::json!({
        "ok": true,
        "progress": progress,
    }))
}

async fn unlabeled_count_handler(
    State(state): State<AppState>,
    Query(params): Query<HashMap<String, String>>,
) -> impl IntoResponse {
    let mount_root = params.get("mount_root").map(String::as_str);
    let unlabeled_count = state.db.count_unlabeled_tracks(mount_root).unwrap_or(0);
    Json(serde_json::json!({
        "ok": true,
        "unlabeled_count": unlabeled_count,
    }))
}

async fn sync_snapshot_handler(State(state): State<AppState>) -> impl IntoResponse {
    match state.bridge.sync_snapshot_into_db(&state.db).await {
        Ok(report) => Json(serde_json::json!({ "ok": true, "report": report })),
        Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
    }
}

#[derive(Deserialize)]
struct ScanFolderBody {
    path: String,
}

async fn scan_folder_handler(
    State(state): State<AppState>,
    Json(body): Json<ScanFolderBody>,
) -> impl IntoResponse {
    let db = state.db.clone();
    let path = PathBuf::from(body.path.trim());
    let res = tokio::task::spawn_blocking(move || scan_directory_into_db(&db, &path, "user_custom"))
        .await;
    match res {
        Ok(Ok(count)) => Json(serde_json::json!({ "ok": true, "tracks_scanned": count })),
        Ok(Err(e)) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
        Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
    }
}

async fn mounts_handler(State(state): State<AppState>) -> impl IntoResponse {
    match state.db.list_mount_states() {
        Ok(mounts) => Json(serde_json::json!({ "ok": true, "mounts": mounts })),
        Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
    }
}

async fn mounts_probe_handler(State(state): State<AppState>) -> impl IntoResponse {
    let existing = state.db.list_mount_states().unwrap_or_default();
    let mut updated = Vec::new();
    let now = now_unix_sec();
    for mut m in existing {
        let probe = probe_mount_with_timeout(&m.mount_root, &m.mount_kind, 3000).await;
        m.health = probe.health.as_str().to_string();
        m.fs_type = probe.fs_type;
        m.st_dev = probe.st_dev;
        m.is_network = probe.is_network;
        m.last_checked_at = now;
        if probe.health.is_online() {
            m.last_online_at = Some(now);
        }
        let _ = state.db.upsert_mount_state(&m);
        updated.push(m);
    }
    Json(serde_json::json!({ "ok": true, "mounts": updated }))
}

async fn inventory_handler(
    State(state): State<AppState>,
    Query(params): Query<HashMap<String, String>>,
) -> impl IntoResponse {
    let filter = TrackQueryFilter {
        search: params.get("search").cloned(),
        mount_root: params.get("mount_root").cloned(),
        artist: params.get("artist").cloned(),
        limit: params.get("limit").and_then(|v| v.parse().ok()),
        offset: params.get("offset").and_then(|v| v.parse().ok()),
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || db.query_tracks(&filter)).await;
    match res {
        Ok(Ok((tracks, total))) => Json(serde_json::json!({
            "ok": true,
            "total": total,
            "tracks": tracks,
        })),
        Ok(Err(e)) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
        Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
    }
}

fn load_decision_and_mount_maps(db: &LibrarianDb) -> (HashSet<String>, HashMap<String, String>) {
    let decisions: HashSet<String> = db
        .list_consolidation_decisions()
        .unwrap_or_default()
        .into_iter()
        .filter(|d| d.decision == "dismissed")
        .map(|d| d.cluster_key)
        .collect();
    let mount_kinds: HashMap<String, String> = db
        .list_mount_states()
        .unwrap_or_default()
        .into_iter()
        .map(|m| (m.mount_root, m.mount_kind))
        .collect();
    (decisions, mount_kinds)
}

async fn artist_containers_scan_handler(State(state): State<AppState>) -> impl IntoResponse {
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<_> {
        let tracks = db.list_all_tracks()?;
        let (decisions, mount_kinds) = load_decision_and_mount_maps(&db);
        Ok(scan_artist_containers(&tracks, &decisions, &mount_kinds))
    })
    .await;
    match res {
        Ok(Ok(proposals)) => Json(serde_json::json!({ "ok": true, "proposals": proposals })),
        Ok(Err(e)) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
        Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
    }
}

async fn consolidation_scan_handler(State(state): State<AppState>) -> impl IntoResponse {
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<_> {
        let tracks = db.list_all_tracks()?;
        let (decisions, mount_kinds) = load_decision_and_mount_maps(&db);
        Ok(scan_consolidation(&tracks, &decisions, &mount_kinds))
    })
    .await;
    match res {
        Ok(Ok(report)) => Json(serde_json::json!({ "ok": true, "report": report })),
        Ok(Err(e)) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
        Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
    }
}

async fn collections_audit_handler(State(state): State<AppState>) -> impl IntoResponse {
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<_> {
        let tracks = db.list_all_tracks()?;
        let (decisions, mount_kinds) = load_decision_and_mount_maps(&db);
        Ok(scan_collection_coherence(&tracks, &decisions, &mount_kinds))
    })
    .await;
    match res {
        Ok(Ok(proposals)) => Json(serde_json::json!({ "ok": true, "proposals": proposals })),
        Ok(Err(e)) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
        Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
    }
}

#[derive(Deserialize)]
struct CollectionLookupBody {
    album: String,
    artist: Option<String>,
    discogs_token: Option<String>,
}

async fn collections_lookup_handler(Json(body): Json<CollectionLookupBody>) -> impl IntoResponse {
    let has_token = resolve_discogs_token(body.discogs_token.as_deref()).is_some();
    match search_collection_releases(
        &body.album,
        body.artist.as_deref(),
        body.discogs_token.as_deref(),
    )
    .await
    {
        Ok(releases) => Json(serde_json::json!({
            "ok": true,
            "discogs_authenticated": has_token,
            "releases": releases,
        })),
        Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
    }
}

#[derive(Deserialize)]
struct CollectionPreviewReleaseBody {
    provider: String,
    release_id: String,
    album_title: String,
    mount_root: Option<String>,
    is_ost_top_level: Option<bool>,
    discogs_token: Option<String>,
}

async fn collections_preview_release_handler(
    State(state): State<AppState>,
    Json(body): Json<CollectionPreviewReleaseBody>,
) -> impl IntoResponse {
    let target_key = normalize_album_key(&body.album_title);
    let all_tracks = match state.db.list_all_tracks() {
        Ok(t) => t,
        Err(e) => return Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
    };
    let album_tracks: Vec<_> = all_tracks
        .into_iter()
        .filter(|t| {
            let mount_ok = body
                .mount_root
                .as_deref()
                .map(|m| m.is_empty() || t.mount_root == m)
                .unwrap_or(true);
            mount_ok && normalize_album_key(&t.album_title) == target_key
        })
        .collect();

    if album_tracks.is_empty() {
        return Json(serde_json::json!({
            "ok": false,
            "error": format!("No local tracks found matching album '{}'", body.album_title),
        }));
    }

    let detail = match fetch_catalog_release_detail(
        &body.provider,
        &body.release_id,
        body.discogs_token.as_deref(),
        true,
    )
    .await
    {
        Ok(d) => d,
        Err(e) => return Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
    };

    let preview = build_collection_enrichment_preview(
        &album_tracks,
        detail,
        body.is_ost_top_level.unwrap_or(false),
    );
    Json(serde_json::json!({
        "ok": true,
        "preview": preview,
    }))
}

#[derive(Deserialize, Default)]
struct CollectionsDeepScanBody {
    #[serde(alias = "query")]
    artist_filter: Option<String>,
    max_artists: Option<usize>,
    discogs_token: Option<String>,
}

async fn collections_deep_scan_handler(
    State(state): State<AppState>,
    Json(body): Json<CollectionsDeepScanBody>,
) -> impl IntoResponse {
    let all_tracks = match state.db.list_all_tracks() {
        Ok(t) => t,
        Err(e) => return Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
    };
    let max_artists = body.max_artists.unwrap_or(5).clamp(1, 25);
    match run_deep_catalog_scan_with_summary(
        &all_tracks,
        body.artist_filter.as_deref(),
        max_artists,
        body.discogs_token.as_deref(),
    )
    .await
    {
        Ok((recommendations, summary)) => Json(serde_json::json!({
            "ok": true,
            "recommendations": recommendations,
            "summary": summary,
        })),
        Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
    }
}

async fn collections_deep_scan_start_handler(
    State(state): State<AppState>,
    Json(body): Json<CollectionsDeepScanBody>,
) -> impl IntoResponse {
    let all_tracks = match state.db.list_all_tracks() {
        Ok(t) => t,
        Err(e) => return Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
    };
    let max_artists = body.max_artists.unwrap_or(150).clamp(1, 500);
    let progress = start_background_deep_catalog_scan(
        all_tracks,
        body.artist_filter,
        max_artists,
        body.discogs_token,
    );
    Json(serde_json::json!({
        "ok": true,
        "progress": progress,
    }))
}

async fn collections_deep_scan_status_handler() -> impl IntoResponse {
    Json(serde_json::json!({
        "ok": true,
        "progress": get_deep_catalog_scan_progress(),
    }))
}

async fn collections_deep_scan_stop_handler() -> impl IntoResponse {
    Json(serde_json::json!({
        "ok": true,
        "progress": stop_deep_catalog_scan(),
    }))
}

#[derive(Deserialize)]
struct LibraryImportFolderBody {
    source_path: String,
    target_mount_root: Option<String>,
    stage_move_to_managed_root: Option<bool>,
}

async fn library_import_folder_handler(
    State(state): State<AppState>,
    Json(body): Json<LibraryImportFolderBody>,
) -> impl IntoResponse {
    let src = PathBuf::from(body.source_path.trim());
    if !src.exists() {
        return Json(serde_json::json!({
            "ok": false,
            "error": format!("Source folder does not exist: {}", src.display()),
        }));
    }
    let mounts = state.db.list_mount_states().unwrap_or_default();
    let managed_root = body
        .target_mount_root
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            mounts
                .iter()
                .find(|m| m.health.starts_with("online"))
                .map(|m| m.mount_root.clone())
        })
        .or_else(|| mounts.first().map(|m| m.mount_root.clone()))
        .unwrap_or_else(|| "/Volumes/MusicLibrary".to_string());

    let db = state.db.clone();
    let src_clone = src.clone();
    let scanned_count = match tokio::task::spawn_blocking(move || {
        scan_directory_into_db(&db, &src_clone, "user_custom")
    })
    .await
    {
        Ok(Ok(c)) => c,
        Ok(Err(e)) => return Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
        Err(e) => return Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
    };

    let mut staged_count = 0usize;
    if body.stage_move_to_managed_root.unwrap_or(false) {
        let src_prefix = src.to_string_lossy().to_string();
        if let Ok(all_tracks) = state.db.list_all_tracks() {
            let mut ops = Vec::new();
            for t in all_tracks.into_iter().filter(|t| t.path.starts_with(&src_prefix)) {
                let album = if t.album_title.trim().is_empty() {
                    "Unknown Album".to_string()
                } else {
                    t.album_title.trim().to_string()
                };
                let dj = extract_dj_mix_artist(&album);
                let alb_lower = album.to_ascii_lowercase();
                let is_ost = dj.is_none()
                    && (alb_lower.contains("soundtrack")
                        || alb_lower.contains(" ost")
                        || alb_lower.contains("gamerip")
                        || alb_lower.contains("game rip")
                        || t.album_artist
                            .as_deref()
                            .map(|a| a.eq_ignore_ascii_case("Various Artists"))
                            .unwrap_or(false));
                let container = if let Some(dj_art) = dj {
                    dj_art
                } else if is_ost {
                    album.clone()
                } else {
                    t.album_artist
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .or_else(|| t.parsed_artists().into_iter().next())
                        .unwrap_or_else(|| "Unknown Artist".to_string())
                };
                let fname = Path::new(&t.path)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("track.mp3");
                let dst = if is_ost {
                    Path::new(&managed_root)
                        .join(sanitize_path_component(&album))
                        .join(fname)
                } else {
                    Path::new(&managed_root)
                        .join(sanitize_path_component(&container))
                        .join(sanitize_path_component(&album))
                        .join(fname)
                };
                let dst_str = dst.to_string_lossy().to_string();
                if dst_str != t.path {
                    ops.push(StagedOperationInput {
                        kind: OperationKind::MoveRename,
                        mount_root: managed_root.clone(),
                        old_path: t.path.clone(),
                        new_path: Some(dst_str),
                        tag_patch: None,
                        tag_diffs: vec![],
                        old_art_summary: None,
                        new_art_summary: None,
                        signals: vec![format!("Import to managed root ({managed_root})")],
                    });
                }
            }
            if !ops.is_empty() {
                staged_count = stage_operations(&state.db, &ops).unwrap_or(0);
            }
        }
    }

    Json(serde_json::json!({
        "ok": true,
        "tracks_scanned": scanned_count,
        "managed_root": managed_root,
        "staged_count": staged_count,
    }))
}

async fn fs_empty_folders_handler(
    State(state): State<AppState>,
    Query(params): Query<HashMap<String, String>>,
) -> impl IntoResponse {
    let mount_root = params
        .get("mount_root")
        .cloned()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            state
                .db
                .list_mount_states()
                .ok()
                .and_then(|ms| {
                    ms.iter()
                        .find(|m| m.health.starts_with("online"))
                        .or_else(|| ms.first())
                        .map(|m| m.mount_root.clone())
                })
        })
        .unwrap_or_else(|| "/Volumes/MusicLibrary".to_string());

    let root_clone = mount_root.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || {
        scan_empty_directories_for_db(&db, Path::new(&root_clone))
    })
    .await;
    match res {
        Ok(folders) => Json(serde_json::json!({
            "ok": true,
            "mount_root": mount_root,
            "empty_folders": folders,
        })),
        Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
    }
}

#[derive(Deserialize)]
struct DeleteEmptyFoldersBody {
    paths: Vec<String>,
}

async fn fs_empty_folders_delete_handler(
    Json(body): Json<DeleteEmptyFoldersBody>,
) -> impl IntoResponse {
    let paths = body.paths;
    let res = tokio::task::spawn_blocking(move || prune_selected_empty_directories(&paths)).await;
    match res {
        Ok((removed_count, errors)) => Json(serde_json::json!({
            "ok": true,
            "removed_count": removed_count,
            "errors": errors,
        })),
        Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
    }
}

#[derive(Deserialize)]
struct DecisionBody {
    cluster_key: String,
    decision: String,
    note: Option<String>,
}

async fn decisions_handler(
    State(state): State<AppState>,
    Json(body): Json<DecisionBody>,
) -> impl IntoResponse {
    match state
        .db
        .upsert_consolidation_decision(&body.cluster_key, &body.decision, body.note.as_deref())
    {
        Ok(()) => Json(serde_json::json!({ "ok": true })),
        Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
    }
}

async fn track_tags_handler(Query(params): Query<HashMap<String, String>>) -> impl IntoResponse {
    let raw_path = params.get("path").cloned().unwrap_or_default();
    if raw_path.trim().is_empty() {
        return Json(serde_json::json!({ "ok": false, "error": "Missing path parameter" }));
    }
    let pb = resolve_existing_unicode_path(Path::new(&raw_path))
        .unwrap_or_else(|| PathBuf::from(&raw_path));
    let res = tokio::task::spawn_blocking(move || read_track_tags(&pb)).await;
    match res {
        Ok(Ok(tags)) => Json(serde_json::json!({ "ok": true, "tags": tags })),
        Ok(Err(e)) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
        Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
    }
}

/// Streams local or SMB audio files with HTTP Range support so the UI `<audio>` element can play & seek.
async fn track_audio_handler(
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    use std::io::{Read, Seek, SeekFrom};
    let raw_path = params.get("path").cloned().unwrap_or_default();
    if raw_path.trim().is_empty() {
        return (StatusCode::BAD_REQUEST, "Missing path parameter").into_response();
    }
    let resolved = resolve_existing_unicode_path(Path::new(&raw_path))
        .unwrap_or_else(|| PathBuf::from(&raw_path));
    let ext = resolved
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("mp3")
        .to_ascii_lowercase();
    let content_type = match ext.as_str() {
        "flac" => "audio/flac",
        "m4a" | "aac" | "mp4" => "audio/mp4",
        "ogg" | "opus" => "audio/ogg",
        "wav" => "audio/wav",
        _ => "audio/mpeg",
    };

    let range_hdr = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);

    let read_res = tokio::task::spawn_blocking(move || -> Result<(Vec<u8>, u64, u64, u64, bool)> {
        let mut file = std::fs::File::open(&resolved)?;
        let total_len = file.metadata()?.len();
        if total_len == 0 {
            return Ok((Vec::new(), 0, 0, 0, false));
        }
        if let Some(ref rh) = range_hdr {
            if let Some(spec) = rh.strip_prefix("bytes=") {
                if let Some((start_s, end_s)) = spec.split_once('-') {
                    let start = start_s.trim().parse::<u64>().unwrap_or(0).min(total_len - 1);
                    let max_chunk = 4 * 1024 * 1024; // 4 MiB max per range chunk over SMB
                    let end = end_s
                        .trim()
                        .parse::<u64>()
                        .unwrap_or_else(|_| (start + max_chunk - 1).min(total_len - 1))
                        .min(total_len - 1);
                    let len = (end.saturating_sub(start) + 1) as usize;
                    file.seek(SeekFrom::Start(start))?;
                    let mut buf = vec![0u8; len];
                    file.read_exact(&mut buf)?;
                    return Ok((buf, start, end, total_len, true));
                }
            }
        }
        let mut buf = Vec::with_capacity(total_len as usize);
        file.read_to_end(&mut buf)?;
        Ok((buf, 0, total_len.saturating_sub(1), total_len, false))
    })
    .await;

    match read_res {
        Ok(Ok((bytes, start, end, total, is_partial))) => {
            let status = if is_partial {
                StatusCode::PARTIAL_CONTENT
            } else {
                StatusCode::OK
            };
            let mut builder = Response::builder()
                .status(status)
                .header(header::CONTENT_TYPE, content_type)
                .header(header::ACCEPT_RANGES, "bytes")
                .header(header::CONTENT_LENGTH, bytes.len());
            if is_partial {
                builder = builder.header(
                    header::CONTENT_RANGE,
                    format!("bytes {start}-{end}/{total}"),
                );
            }
            builder.body(Body::from(bytes)).unwrap_or_else(|_| {
                (StatusCode::INTERNAL_SERVER_ERROR, "Response build error").into_response()
            })
        }
        Ok(Err(e)) => (StatusCode::NOT_FOUND, format!("Audio file unavailable: {e}")).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn staging_list_handler(State(state): State<AppState>) -> impl IntoResponse {
    match list_staged_views(&state.db) {
        Ok(items) => Json(serde_json::json!({ "ok": true, "items": items })),
        Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
    }
}

#[derive(Deserialize)]
struct StagingAddBody {
    items: Vec<StagedOperationInput>,
}

async fn staging_add_handler(
    State(state): State<AppState>,
    Json(body): Json<StagingAddBody>,
) -> impl IntoResponse {
    match stage_operations(&state.db, &body.items) {
        Ok(added) => Json(serde_json::json!({ "ok": true, "added": added })),
        Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
    }
}

async fn staging_delete_handler(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> impl IntoResponse {
    match state.db.delete_staged_operation(&id) {
        Ok(removed) => Json(serde_json::json!({ "ok": true, "removed": removed })),
        Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
    }
}

async fn staging_clear_handler(State(state): State<AppState>) -> impl IntoResponse {
    match state.db.clear_staged_operations() {
        Ok(cleared) => Json(serde_json::json!({ "ok": true, "cleared": cleared })),
        Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
    }
}

async fn staging_preflight_handler(State(state): State<AppState>) -> impl IntoResponse {
    let active_uri = state.bridge.active_playing_uri();
    match preflight_staged_operations(&state.db, active_uri.as_deref()).await {
        Ok(report) => Json(serde_json::json!({ "ok": true, "report": report })),
        Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
    }
}

#[derive(Deserialize, Default)]
struct StagingApplyBody {
    label: Option<String>,
    operation_ids: Option<Vec<String>>,
}

async fn staging_apply_handler(
    State(state): State<AppState>,
    Json(body): Json<StagingApplyBody>,
) -> impl IntoResponse {
    let label = body.label.as_deref().unwrap_or("Librarian Batch");
    match apply_staged_batch(
        &state.db,
        &state.bridge,
        label,
        body.operation_ids.as_deref(),
    )
    .await
    {
        Ok(report) => Json(serde_json::json!({ "ok": true, "report": report })),
        Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
    }
}

async fn staging_apply_progress_handler() -> impl IntoResponse {
    Json(serde_json::json!({
        "ok": true,
        "progress": get_apply_progress(),
    }))
}

async fn journals_list_handler(State(state): State<AppState>) -> impl IntoResponse {
    match state.db.list_undo_journals() {
        Ok(journals) => Json(serde_json::json!({ "ok": true, "journals": journals })),
        Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
    }
}

async fn journal_undo_handler(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> impl IntoResponse {
    match undo_journal_by_id(&state.db, &state.bridge, &id).await {
        Ok(report) => Json(serde_json::json!({ "ok": true, "report": report })),
        Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
    }
}

#[derive(Deserialize)]
struct RevealPathBody {
    path: String,
}

async fn fs_reveal_handler(Json(body): Json<RevealPathBody>) -> impl IntoResponse {
    let target = body.path.trim().to_string();
    if target.is_empty() {
        return Json(serde_json::json!({ "ok": false, "error": "Empty path" }));
    }
    let res = tokio::task::spawn_blocking(move || reveal_in_os_file_manager(&target)).await;
    match res {
        Ok(Ok(())) => Json(serde_json::json!({ "ok": true })),
        Ok(Err(e)) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
        Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
    }
}

/// Opens the OS file manager highlighting the file or opening the parent folder.
/// Resolves NFC/NFD Unicode variations and falls back to the nearest existing parent directory
/// when macOS `smbfs` cannot `stat()` an NFD-decomposed leaf filename on a remote NAS.
pub fn reveal_in_os_file_manager(path_str: &str) -> Result<()> {
    let raw_p = PathBuf::from(path_str);
    let resolved_file = resolve_existing_unicode_path(&raw_p);
    let resolved_parent = raw_p.parent().and_then(resolve_existing_unicode_path);

    #[cfg(target_os = "macos")]
    {
        let mut cmd = std::process::Command::new("open");
        if let Some(ref f) = resolved_file {
            if f.is_file() {
                cmd.arg("-R").arg(f);
            } else {
                cmd.arg(f);
            }
        } else if let Some(ref dir) = resolved_parent {
            // File has an SMB server NFD filename that macOS smbfs cannot stat directly;
            // open the containing album folder in Finder so the user sees the file immediately!
            cmd.arg(dir);
        } else {
            return Err(anyhow::anyhow!("Neither file nor parent folder exists on disk: {path_str}"));
        }
        cmd.spawn()?;
        Ok(())
    }
    #[cfg(target_os = "windows")]
    {
        let mut cmd = std::process::Command::new("explorer");
        if let Some(ref f) = resolved_file {
            if f.is_file() {
                cmd.arg(format!("/select,{}", f.to_string_lossy()));
            } else {
                cmd.arg(f);
            }
        } else if let Some(ref dir) = resolved_parent {
            cmd.arg(dir);
        } else {
            cmd.arg(path_str);
        }
        cmd.spawn()?;
        Ok(())
    }
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        let target = if let Some(ref f) = resolved_file {
            if f.is_dir() {
                f.clone()
            } else {
                f.parent().unwrap_or(f).to_path_buf()
            }
        } else if let Some(ref dir) = resolved_parent {
            dir.clone()
        } else if raw_p.is_file() {
            raw_p.parent().unwrap_or(&raw_p).to_path_buf()
        } else {
            raw_p
        };
        std::process::Command::new("xdg-open").arg(target).spawn()?;
        Ok(())
    }
}

#[derive(Deserialize, Default)]
struct CollectionsCatalogQuery {
    filter: Option<String>,
    search: Option<String>,
    sort: Option<String>,
    limit: Option<usize>,
    offset: Option<usize>,
}

async fn collections_catalog_handler(
    State(state): State<AppState>,
    Query(q): Query<CollectionsCatalogQuery>,
) -> impl IntoResponse {
    let tracks = match state.db.list_all_tracks() {
        Ok(t) => t,
        Err(e) => return Json(serde_json::json!({ "ok": false, "error": e.to_string() })).into_response(),
    };
    let filter = q.filter.unwrap_or_else(|| "all".to_string());
    let search = q.search.unwrap_or_default();
    let sort = q.sort.unwrap_or_else(|| "tracks_desc".to_string());
    let limit = q.limit.unwrap_or(120).clamp(1, 500);
    let offset = q.offset.unwrap_or(0);

    let res = tokio::task::spawn_blocking(move || {
        let report = build_collections_catalog(&tracks);
        filter_and_paginate_catalog(report, &filter, &search, &sort, limit, offset)
    })
    .await;

    match res {
        Ok(report) => Json(serde_json::json!({ "ok": true, "report": report })).into_response(),
        Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })).into_response(),
    }
}

#[derive(Deserialize, Default)]
struct CollectionsArtQuery {
    hash: Option<String>,
    path: Option<String>,
}

async fn collections_art_handler(
    State(state): State<AppState>,
    Query(q): Query<CollectionsArtQuery>,
) -> Response {
    if let Some(raw_hash) = q.hash.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let hash_owned = raw_hash.to_string();
        if let Ok(Some((bytes, mime))) = tokio::task::spawn_blocking(move || {
            let p = resolve_local_cached_art_file(&hash_owned)?;
            let bytes = std::fs::read(&p).ok()?;
            let mime = detect_cover_image_mime(&bytes).unwrap_or("image/jpeg");
            Some((bytes, mime))
        })
        .await
        {
            return (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, mime),
                    (header::CACHE_CONTROL, "public, max-age=3600"),
                ],
                Body::from(bytes),
            )
                .into_response();
        }
    }

    if let Some(raw_path) = q.path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        // Verify this path is a known tracked audio file in librarian.db before reading tags off disk
        let is_known_track = state
            .db
            .list_all_tracks()
            .map(|list| list.iter().any(|t| t.path == raw_path))
            .unwrap_or(false);
        if is_known_track {
            let path_owned = raw_path.to_string();
            if let Ok(Some((bytes, mime))) = tokio::task::spawn_blocking(move || {
                let resolved = resolve_existing_unicode_path(Path::new(&path_owned))
                    .unwrap_or_else(|| PathBuf::from(&path_owned));
                extract_embedded_artwork(&resolved)
            })
            .await
            {
                let mime_hdr = match mime.as_str() {
                    "image/png" => "image/png",
                    "image/webp" => "image/webp",
                    "image/gif" => "image/gif",
                    _ => "image/jpeg",
                };
                return (
                    StatusCode::OK,
                    [
                        (header::CONTENT_TYPE, mime_hdr),
                        (header::CACHE_CONTROL, "public, max-age=3600"),
                    ],
                    Body::from(bytes),
                )
                    .into_response();
            }
        }
    }

    (StatusCode::NOT_FOUND, "Artwork not found").into_response()
}

#[derive(Deserialize)]
struct CollectionsFetchImageBody {
    url: String,
}

async fn collections_fetch_image_handler(
    Json(body): Json<CollectionsFetchImageBody>,
) -> impl IntoResponse {
    match fetch_remote_cover_image(&body.url).await {
        Ok(img) => Json(serde_json::json!({
            "ok": true,
            "mime": img.mime,
            "data_url": img.data_url,
            "byte_len": img.byte_len,
            "staged_art_path": img.staged_art_path,
        })),
        Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
    }
}

#[derive(Deserialize)]
struct CollectionsStageImageBody {
    data_url: String,
    mime: Option<String>,
}

async fn collections_stage_image_handler(
    Json(body): Json<CollectionsStageImageBody>,
) -> impl IntoResponse {
    match stage_data_url_cover_image(&body.data_url, body.mime.as_deref()) {
        Ok(img) => Json(serde_json::json!({
            "ok": true,
            "mime": img.mime,
            "byte_len": img.byte_len,
            "staged_art_path": img.staged_art_path,
        })),
        Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
    }
}

#[derive(Deserialize)]
struct CollectionsSearchCoversBody {
    query: String,
    artist: Option<String>,
    discogs_token: Option<String>,
}

async fn collections_search_covers_handler(
    Json(body): Json<CollectionsSearchCoversBody>,
) -> impl IntoResponse {
    let trimmed = body.query.trim();
    if trimmed.is_empty() {
        return Json(serde_json::json!({ "ok": false, "error": "Query must not be empty" }));
    }
    let res = search_multi_source_covers(
        trimmed,
        body.artist.as_deref(),
        body.discogs_token.as_deref(),
    )
    .await;
    Json(serde_json::json!({
        "ok": true,
        "result": res,
    }))
}

#[derive(Deserialize, Default)]
struct CollectionsYearLookupStartBody {
    max_collections: Option<usize>,
    search: Option<String>,
    discogs_token: Option<String>,
}

async fn collections_year_lookup_start_handler(
    State(state): State<AppState>,
    Json(body): Json<CollectionsYearLookupStartBody>,
) -> impl IntoResponse {
    let tracks = match state.db.list_all_tracks() {
        Ok(t) => t,
        Err(e) => return Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
    };
    let max_collections = body.max_collections.unwrap_or(50).clamp(1, 200);
    let progress = start_batch_year_lookup(
        tracks,
        max_collections,
        body.search,
        body.discogs_token,
    );
    Json(serde_json::json!({
        "ok": true,
        "progress": progress,
    }))
}

async fn collections_year_lookup_status_handler() -> impl IntoResponse {
    Json(serde_json::json!({
        "ok": true,
        "progress": get_batch_year_lookup_progress(),
    }))
}

async fn collections_year_lookup_stop_handler() -> impl IntoResponse {
    Json(serde_json::json!({
        "ok": true,
        "progress": stop_batch_year_lookup(),
    }))
}

#[allow(dead_code)]
fn _unused_mount_record(_r: MountStateRecord) {}

#[derive(Deserialize)]
struct TrackResolveBody {
    #[serde(alias = "uri")]
    path: String,
}

#[derive(Deserialize)]
struct FocusTrackBody {
    #[serde(alias = "uri")]
    path: String,
    target_tab: Option<String>,
}

#[derive(Deserialize, Default)]
struct FocusPendingQuery {
    after_seq: Option<u64>,
}

/// Looks up a track by path or `file://` URI in `librarian.db` (across NFC/NFD Unicode forms),
/// falling back to probing tags directly from disk and importing into `local_index_cache`.
pub fn resolve_or_import_track(
    db: &LibrarianDb,
    raw: &str,
) -> Result<(librarian_core::db::LocalTrackRecord, bool)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        anyhow::bail!("Track path or URI must not be empty");
    }
    let local_path = librarian_core::uri_to_local_path(trimmed).unwrap_or_else(|| trimmed.to_string());
    if let Some(existing) = db.find_track_by_path_unicode(&local_path)? {
        return Ok((existing, false));
    }

    let disk_path = resolve_existing_unicode_path(Path::new(&local_path))
        .ok_or_else(|| anyhow::anyhow!("Audio file not found on disk: {local_path}"))?;
    if !disk_path.is_file() {
        anyhow::bail!("Target is not a file: {}", disk_path.display());
    }

    let snap = librarian_core::tagging::read_track_tags_fast(&disk_path)?;
    let meta = std::fs::metadata(&disk_path).ok();
    let file_size = meta.as_ref().map(|m| m.len() as i64);
    let file_mtime = meta
        .as_ref()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64);

    let disk_path_str = disk_path.to_string_lossy().to_string();
    let mounts = db.list_mount_states().unwrap_or_default();
    let mount_root = mounts
        .iter()
        .filter(|m| !m.mount_root.is_empty() && disk_path_str.starts_with(&m.mount_root))
        .max_by_key(|m| m.mount_root.len())
        .map(|m| m.mount_root.clone())
        .unwrap_or_else(|| {
            disk_path
                .parent()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default()
        });

    let title = snap.title.unwrap_or_else(|| {
        disk_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Unknown Title")
            .to_string()
    });
    let artists_json = snap
        .artist
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(|a| serde_json::to_string(&vec![a]).unwrap_or_else(|_| "[]".to_string()))
        .unwrap_or_else(|| "[]".to_string());

    let rec = librarian_core::db::LocalTrackRecord {
        uri: format!("file://{disk_path_str}"),
        path: disk_path_str,
        mount_root,
        album_id: None,
        title,
        artists_json,
        album_title: snap.album.unwrap_or_default(),
        album_artist: snap.album_artist.or(snap.artist),
        release_year: snap.year.map(|y| y as i32),
        track_number: snap.track_number,
        disc_number: snap.disc_number,
        duration_ms: snap.duration_ms,
        art_url: None,
        art_hash: snap.art_hash,
        codec: snap.codec,
        file_mtime,
        file_size,
        source_origin: "direct_probe".to_string(),
    };
    db.upsert_single_track(&rec)?;
    Ok((rec, true))
}

async fn track_resolve_handler(
    State(state): State<AppState>,
    Json(body): Json<TrackResolveBody>,
) -> impl IntoResponse {
    let db = state.db.clone();
    let raw = body.path;
    let res = tokio::task::spawn_blocking(move || resolve_or_import_track(&db, &raw)).await;
    match res {
        Ok(Ok((track, imported_now))) => Json(serde_json::json!({
            "ok": true,
            "track": track,
            "imported_now": imported_now,
        })),
        Ok(Err(e)) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
        Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
    }
}

async fn focus_track_handler(
    State(state): State<AppState>,
    Json(body): Json<FocusTrackBody>,
) -> impl IntoResponse {
    let db = state.db.clone();
    let raw = body.path;
    let target_tab = match body.target_tab.as_deref() {
        Some("artwork") => "artwork".to_string(),
        _ => "editor".to_string(),
    };
    let res = tokio::task::spawn_blocking(move || resolve_or_import_track(&db, &raw)).await;
    match res {
        Ok(Ok((track, imported_now))) => {
            let seq = FOCUS_SEQ_COUNTER.fetch_add(1, Ordering::SeqCst) + 1;
            let req = FocusTrackRequest {
                seq,
                target_tab,
                track,
            };
            if let Ok(mut guard) = pending_focus_lock().lock() {
                *guard = Some(req.clone());
            }
            if let Some(ref hook) = state.on_focus_window {
                hook();
            }
            Json(serde_json::json!({
                "ok": true,
                "imported_now": imported_now,
                "request": req,
            }))
        }
        Ok(Err(e)) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
        Err(e) => Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
    }
}

async fn focus_track_pending_handler(Query(q): Query<FocusPendingQuery>) -> impl IntoResponse {
    let after = q.after_seq.unwrap_or(0);
    let pending = pending_focus_lock()
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .filter(|req| req.seq > after);
    Json(serde_json::json!({
        "ok": true,
        "request": pending,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use librarian_core::tagging::{write_track_tags_safe, TagPatch};

    fn write_min_wav(path: &Path) {
        let mut buf = Vec::with_capacity(44 + 320);
        let sample_bytes: u32 = 320;
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&(36 + sample_bytes).to_le_bytes());
        buf.extend_from_slice(b"WAVEfmt ");
        buf.extend_from_slice(&16u32.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&16000u32.to_le_bytes());
        buf.extend_from_slice(&32000u32.to_le_bytes());
        buf.extend_from_slice(&2u16.to_le_bytes());
        buf.extend_from_slice(&16u16.to_le_bytes());
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&sample_bytes.to_le_bytes());
        buf.resize(44 + sample_bytes as usize, 0);
        std::fs::write(path, buf).unwrap();
    }

    #[test]
    fn resolve_or_import_track_probes_unindexed_file_on_the_fly() {
        let tmp = std::env::temp_dir().join(format!(
            "imp_lib_srv_test_{}",
            librarian_core::now_unix_nanos()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let db = LibrarianDb::open(&tmp.join("srv_test.db")).unwrap();
        let wav_path = tmp.join("02 Sample Tune.wav");
        write_min_wav(&wav_path);
        write_track_tags_safe(
            &wav_path,
            &TagPatch {
                title: Some("Sample Tune".to_string()),
                artist: Some("Sample Composer".to_string()),
                album: Some("Sample Album".to_string()),
                year: Some(1999),
                ..Default::default()
            },
            false,
        )
        .unwrap();

        let uri = format!("file://{}", wav_path.display());
        let (rec, imported_now) = resolve_or_import_track(&db, &uri).unwrap();
        assert!(imported_now);
        assert_eq!(rec.title, "Sample Tune");
        assert_eq!(rec.album_title, "Sample Album");
        assert_eq!(rec.release_year, Some(1999));

        // Second lookup hits librarian.db cache immediately
        let (rec2, imported_now2) = resolve_or_import_track(&db, &uri).unwrap();
        assert!(!imported_now2);
        assert_eq!(rec2.path, rec.path);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
