use crate::db::{LibrarianDb, LocalTrackRecord, MountStateRecord};
use crate::mount_monitor::{probe_mount_with_timeout, MountHealth};
use crate::{imp_config_dir, imp_data_dir, now_unix_sec, uri_to_local_path};
use anyhow::{Context, Result};
use futures_util::StreamExt;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;
use tokio_tungstenite::connect_async;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanProgressSnapshot {
    pub active: bool,
    pub phase: String,
    pub mount_root: String,
    pub discovered_files: usize,
    pub processed_files: usize,
    pub reused_cached_files: usize,
    pub probed_smb_files: usize,
    pub current_path: String,
    pub message: String,
}

impl Default for ScanProgressSnapshot {
    fn default() -> Self {
        Self {
            active: false,
            phase: "idle".to_string(),
            mount_root: String::new(),
            discovered_files: 0,
            processed_files: 0,
            reused_cached_files: 0,
            probed_smb_files: 0,
            current_path: String::new(),
            message: String::new(),
        }
    }
}

fn scan_progress_slot() -> &'static RwLock<ScanProgressSnapshot> {
    static SLOT: OnceLock<RwLock<ScanProgressSnapshot>> = OnceLock::new();
    SLOT.get_or_init(|| RwLock::new(ScanProgressSnapshot::default()))
}

pub fn get_scan_progress() -> ScanProgressSnapshot {
    scan_progress_slot()
        .read()
        .map(|g| g.clone())
        .unwrap_or_default()
}

fn set_scan_progress(next: ScanProgressSnapshot) {
    if let Ok(mut g) = scan_progress_slot().write() {
        *g = next;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BridgeMode {
    V2,
    V1,
    OfflineLimited,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImpConnectionStatus {
    pub mode: BridgeMode,
    pub imp_reachable: bool,
    pub imp_version: Option<String>,
    pub base_url: String,
    pub active_playing_uri: Option<String>,
    #[serde(default)]
    pub current_track_uri: Option<String>,
    pub cache_health: CacheHealthSummary,
    pub auth: AuthStatusSummary,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CacheHealthSummary {
    pub total_albums: usize,
    pub total_tracks: usize,
    pub missing_art_count: usize,
    pub has_lyrics_count: usize,
    pub has_synced_lyrics_count: usize,
    pub has_factoids_count: usize,
    pub cached_shelves_count: usize,
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AuthStatusSummary {
    pub apple_configured: bool,
    pub apple_has_user_token: bool,
    pub apple_has_dev_token: bool,
    pub apple_expired: bool,
    pub soundcloud_configured: bool,
    pub soundcloud_username: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImpSnapshotMount {
    pub mount_root: String,
    pub label: String,
    pub mount_kind: String,
    pub is_online: bool,
    #[serde(default)]
    pub last_scanned_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImpSnapshotTrack {
    pub uri: String,
    pub path: String,
    pub mount_root: Option<String>,
    pub album_id: Option<String>,
    pub title: String,
    pub artists_json: String,
    pub album_title: String,
    pub album_artist: Option<String>,
    pub release_year: Option<i32>,
    pub track_number: Option<u32>,
    pub disc_number: Option<u32>,
    pub duration_ms: u64,
    pub art_url: Option<String>,
    pub file_mtime: Option<i64>,
    pub file_size: Option<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PendingRefreshEntry {
    #[serde(default)]
    pub old_paths: Vec<String>,
    #[serde(default)]
    pub new_paths: Vec<String>,
    #[serde(default)]
    pub fallback_root: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncSnapshotReport {
    pub source: String,
    pub bridge_mode: BridgeMode,
    pub mounts_probed: usize,
    pub tracks_synced: usize,
    pub offline_mounts_preserved: Vec<String>,
}

#[derive(Clone)]
pub struct ImpBridgeClient {
    base_url: String,
    http: reqwest::Client,
    loaded_track_uri: Arc<RwLock<Option<String>>>,
    is_playing: Arc<AtomicBool>,
}

impl Default for ImpBridgeClient {
    fn default() -> Self {
        Self::new("http://127.0.0.1:18888")
    }
}

impl ImpBridgeClient {
    pub fn new(base_url: &str) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            http,
            loaded_track_uri: Arc::new(RwLock::new(None)),
            is_playing: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn current_track_uri(&self) -> Option<String> {
        self.loaded_track_uri.read().ok().and_then(|g| g.clone())
    }

    pub fn active_playing_uri(&self) -> Option<String> {
        if !self.is_playing.load(Ordering::Acquire) {
            return None;
        }
        self.current_track_uri()
    }

    pub fn set_active_playing_uri(&self, uri: Option<String>) {
        let playing = uri.is_some();
        if let Ok(mut guard) = self.loaded_track_uri.write() {
            *guard = uri;
        }
        self.is_playing.store(playing, Ordering::Release);
    }

    /// Spawns a background WebSocket listener to track Imp's active playing file URI.
    pub fn spawn_playback_guard_ws(&self) {
        let ws_base = self
            .base_url
            .replacen("https://", "wss://", 1)
            .replacen("http://", "ws://", 1);
        let ws_url = format!("{ws_base}/ws");
        let loaded_slot = Arc::clone(&self.loaded_track_uri);
        let playing_flag = Arc::clone(&self.is_playing);

        tokio::spawn(async move {
            loop {
                match connect_async(&ws_url).await {
                    Ok((mut stream, _)) => {
                        while let Some(msg) = stream.next().await {
                            match msg {
                                Ok(tokio_tungstenite::tungstenite::Message::Text(text)) => {
                                    apply_ws_playback_event(&text, &loaded_slot, &playing_flag);
                                }
                                Ok(tokio_tungstenite::tungstenite::Message::Close(_)) | Err(_) => {
                                    break;
                                }
                                _ => {}
                            }
                        }
                        if let Ok(mut g) = loaded_slot.write() {
                            *g = None;
                        }
                        playing_flag.store(false, Ordering::Release);
                    }
                    Err(_) => {
                        if let Ok(mut g) = loaded_slot.write() {
                            *g = None;
                        }
                        playing_flag.store(false, Ordering::Release);
                    }
                }
                tokio::time::sleep(Duration::from_secs(4)).await;
            }
        });
    }

    pub async fn detect_status(&self) -> ImpConnectionStatus {
        let (mode, imp_reachable, imp_version) = self.negotiate_bridge().await;
        let cache_health = self.fetch_cache_health(mode).await;
        let auth = self.probe_auth(imp_reachable, mode).await;
        ImpConnectionStatus {
            mode,
            imp_reachable,
            imp_version,
            base_url: self.base_url.clone(),
            active_playing_uri: self.active_playing_uri(),
            current_track_uri: self.current_track_uri(),
            cache_health,
            auth,
        }
    }

    async fn negotiate_bridge(&self) -> (BridgeMode, bool, Option<String>) {
        let health_url = format!("{}/health", self.base_url);
        let Ok(resp) = self.http.get(&health_url).send().await else {
            return (BridgeMode::OfflineLimited, false, None);
        };
        if !resp.status().is_success() {
            return (BridgeMode::OfflineLimited, false, None);
        }
        let health_json: Value = resp.json().await.unwrap_or(Value::Null);
        let imp_version = health_json
            .get("version")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned);

        let cap_url = format!("{}/api/librarian/capabilities", self.base_url);
        match self.http.get(&cap_url).send().await {
            Ok(cap_resp) if cap_resp.status().is_success() => {
                if let Ok(cap_json) = cap_resp.json::<Value>().await {
                    let ver = cap_json
                        .get("bridge_version")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(1);
                    if ver >= 2 {
                        return (BridgeMode::V2, true, imp_version);
                    }
                }
                (BridgeMode::V1, true, imp_version)
            }
            _ => (BridgeMode::V1, true, imp_version),
        }
    }

    pub async fn fetch_cache_health(&self, mode: BridgeMode) -> CacheHealthSummary {
        match mode {
            BridgeMode::V2 => {
                let url = format!("{}/api/librarian/cache-status", self.base_url);
                if let Ok(resp) = self.http.get(&url).send().await {
                    if let Ok(val) = resp.json::<Value>().await {
                        if val.get("ok").and_then(|v| v.as_bool()) == Some(true) {
                            let lib = val.get("library").unwrap_or(&Value::Null);
                            let sc = val.get("services_cache").unwrap_or(&Value::Null);
                            return CacheHealthSummary {
                                total_albums: lib
                                    .get("total_albums")
                                    .and_then(|v| v.as_u64())
                                    .unwrap_or(0)
                                    as usize,
                                total_tracks: lib
                                    .get("total_tracks")
                                    .and_then(|v| v.as_u64())
                                    .unwrap_or(0)
                                    as usize,
                                missing_art_count: lib
                                    .get("missing_art_count")
                                    .and_then(|v| v.as_u64())
                                    .unwrap_or(0)
                                    as usize,
                                has_lyrics_count: lib
                                    .get("has_lyrics_count")
                                    .and_then(|v| v.as_u64())
                                    .unwrap_or(0)
                                    as usize,
                                has_synced_lyrics_count: lib
                                    .get("has_synced_lyrics_count")
                                    .and_then(|v| v.as_u64())
                                    .unwrap_or(0)
                                    as usize,
                                has_factoids_count: lib
                                    .get("has_factoids_count")
                                    .and_then(|v| v.as_u64())
                                    .unwrap_or(0)
                                    as usize,
                                cached_shelves_count: sc
                                    .get("cached_shelves_count")
                                    .and_then(|v| v.as_u64())
                                    .unwrap_or(0)
                                    as usize,
                                source: "imp_v2_live".to_string(),
                            };
                        }
                    }
                }
                self.fetch_cache_health_v1().await
            }
            BridgeMode::V1 => self.fetch_cache_health_v1().await,
            BridgeMode::OfflineLimited => {
                tokio::task::spawn_blocking(|| read_only_imp_cache_health(&imp_data_dir()))
                    .await
                    .unwrap_or_default()
            }
        }
    }

    async fn fetch_cache_health_v1(&self) -> CacheHealthSummary {
        let mut summary = CacheHealthSummary {
            source: "imp_v1_live".to_string(),
            ..Default::default()
        };
        if let Ok(r) = self
            .http
            .get(format!("{}/api/library/lyrics-status", self.base_url))
            .send()
            .await
        {
            if let Ok(v) = r.json::<Value>().await {
                summary.has_synced_lyrics_count = v
                    .get("synced_uris")
                    .and_then(|a| a.as_array())
                    .map(|a| a.len())
                    .unwrap_or(0);
                summary.has_lyrics_count = v
                    .get("all_lyrics_uris")
                    .and_then(|a| a.as_array())
                    .map(|a| a.len())
                    .unwrap_or(0);
            }
        }
        if let Ok(r) = self
            .http
            .get(format!(
                "{}/api/library/facets?facet=missing_art",
                self.base_url
            ))
            .send()
            .await
        {
            if let Ok(v) = r.json::<Value>().await {
                summary.missing_art_count = v
                    .get("uris")
                    .and_then(|a| a.as_array())
                    .map(|a| a.len())
                    .unwrap_or(0);
            }
        }
        if let Ok(r) = self
            .http
            .get(format!("{}/api/cache/shelves", self.base_url))
            .send()
            .await
        {
            if let Ok(v) = r.json::<Value>().await {
                summary.cached_shelves_count = v
                    .get("shelves")
                    .and_then(|a| a.as_array())
                    .map(|a| a.len())
                    .unwrap_or(0);
            }
        }
        let offline = read_only_imp_cache_health(&imp_data_dir());
        summary.total_albums = offline.total_albums;
        summary.total_tracks = offline.total_tracks;
        summary.has_factoids_count = offline.has_factoids_count;
        summary
    }

    pub async fn probe_auth(&self, imp_reachable: bool, mode: BridgeMode) -> AuthStatusSummary {
        let mut summary = read_settings_vdf_auth(&imp_config_dir().join("settings.vdf"));
        if imp_reachable {
            if mode == BridgeMode::V2 {
                if let Ok(resp) = self
                    .http
                    .get(format!("{}/api/librarian/apple-auth", self.base_url))
                    .send()
                    .await
                {
                    if let Ok(v) = resp.json::<Value>().await {
                        summary.apple_has_dev_token |= v
                            .get("developer_token")
                            .and_then(|t| t.as_str())
                            .map(|s| !s.is_empty())
                            .unwrap_or(false);
                        summary.apple_has_user_token |= v
                            .get("music_user_token")
                            .and_then(|t| t.as_str())
                            .map(|s| !s.is_empty())
                            .unwrap_or(false);
                    }
                }
            }
            if let Ok(resp) = self
                .http
                .get(format!("{}/api/auth/probe", self.base_url))
                .send()
                .await
            {
                if let Ok(v) = resp.json::<Value>().await {
                    let data = v.get("data").unwrap_or(&Value::Null);
                    if let Some(apple) = data.get("apple") {
                        summary.apple_configured |= apple
                            .get("was_connected")
                            .and_then(|b| b.as_bool())
                            .unwrap_or(false);
                        summary.apple_expired = apple
                            .get("expired")
                            .and_then(|b| b.as_bool())
                            .unwrap_or(false);
                    }
                    if let Some(sc) = data.get("soundcloud") {
                        summary.soundcloud_configured |= sc
                            .get("was_connected")
                            .and_then(|b| b.as_bool())
                            .unwrap_or(false);
                        if let Some(u) = sc.get("username").and_then(|u| u.as_str()) {
                            if !u.trim().is_empty() {
                                summary.soundcloud_username = Some(u.trim().to_string());
                            }
                        }
                    }
                }
            }
        }
        summary
    }

    /// Pulls index snapshot from live Imp (or read-only `library.db` fallback), probes mount health
    /// safely, and updates `librarian.db` ONLY for online mounts.
    pub async fn sync_snapshot_into_db(&self, db: &LibrarianDb) -> Result<SyncSnapshotReport> {
        let (mode, imp_reachable, _) = self.negotiate_bridge().await;
        let (source, mounts, raw_tracks) = if imp_reachable {
            match self.fetch_snapshot_http().await {
                Ok((m, t)) => ("imp_snapshot".to_string(), m, t),
                Err(_) => tokio::task::spawn_blocking(|| {
                    read_only_imp_snapshot(&imp_data_dir().join("library.db"))
                })
                .await??,
            }
        } else {
            tokio::task::spawn_blocking(|| {
                read_only_imp_snapshot(&imp_data_dir().join("library.db"))
            })
            .await??
        };

        let mut mount_roots: Vec<(String, String, String)> = mounts
            .iter()
            .map(|m| (m.mount_root.clone(), m.label.clone(), m.mount_kind.clone()))
            .collect();
        let seen_roots: HashSet<String> = mount_roots.iter().map(|(r, _, _)| r.clone()).collect();
        for t in &raw_tracks {
            if let Some(mr) = t
                .mount_root
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if !seen_roots.contains(mr)
                    && !mount_roots.iter().any(|(existing, _, _)| existing == mr)
                {
                    mount_roots.push((mr.to_string(), mr.to_string(), "user_custom".to_string()));
                }
            }
        }

        let mut mount_health_map = std::collections::HashMap::new();
        let mut offline_preserved = Vec::new();
        let now = now_unix_sec();

        for (mount_root, label, mount_kind) in &mount_roots {
            let probe = probe_mount_with_timeout(mount_root, mount_kind, 3000).await;
            let state_rec = MountStateRecord {
                mount_root: mount_root.clone(),
                label: label.clone(),
                mount_kind: mount_kind.clone(),
                health: probe.health.as_str().to_string(),
                fs_type: probe.fs_type.clone(),
                st_dev: probe.st_dev,
                is_network: probe.is_network,
                circuit_tripped: false,
                last_checked_at: now,
                last_online_at: if probe.health.is_online() {
                    Some(now)
                } else {
                    None
                },
            };
            db.upsert_mount_state(&state_rec)?;
            if !probe.health.is_online() {
                offline_preserved.push(mount_root.clone());
            }
            mount_health_map.insert(mount_root.clone(), probe.health);
        }

        // Group tracks by mount_root and replace ONLY online mounts.
        let mut by_mount: std::collections::HashMap<String, Vec<LocalTrackRecord>> =
            std::collections::HashMap::new();
        for mr in &mount_roots {
            by_mount.entry(mr.0.clone()).or_default();
        }
        for t in raw_tracks {
            let mr = t
                .mount_root
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_default();
            let art_hash = extract_art_hash_from_url(t.art_url.as_deref());
            let codec = Path::new(&t.path)
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            by_mount.entry(mr.clone()).or_default().push(LocalTrackRecord {
                uri: t.uri,
                path: t.path,
                mount_root: mr,
                album_id: t.album_id,
                title: t.title,
                artists_json: t.artists_json,
                album_title: t.album_title,
                album_artist: t.album_artist,
                release_year: t.release_year,
                track_number: t.track_number,
                disc_number: t.disc_number,
                duration_ms: t.duration_ms,
                art_url: t.art_url,
                art_hash,
                codec,
                file_mtime: t.file_mtime,
                file_size: t.file_size,
                source_origin: source.clone(),
            });
        }

        let mut total_synced = 0usize;
        for (mr, list) in by_mount {
            if list.is_empty() {
                // Never wipe an already-populated mount in librarian.db when Imp's snapshot has 0 rows for it
                continue;
            }
            let health = mount_health_map
                .get(&mr)
                .copied()
                .unwrap_or(MountHealth::OnlineLocal);
            total_synced += db.replace_mount_tracks_if_online(&mr, health, &list)?;
        }

        Ok(SyncSnapshotReport {
            source,
            bridge_mode: mode,
            mounts_probed: mount_roots.len(),
            tracks_synced: total_synced,
            offline_mounts_preserved: offline_preserved,
        })
    }

    async fn fetch_snapshot_http(&self) -> Result<(Vec<ImpSnapshotMount>, Vec<ImpSnapshotTrack>)> {
        let url = format!("{}/api/library/index-snapshot", self.base_url);
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .context("Failed to reach Imp /api/library/index-snapshot")?;
        if !resp.status().is_success() {
            anyhow::bail!("Imp returned HTTP {} for index-snapshot", resp.status());
        }
        let body: Value = resp.json().await?;
        let mounts: Vec<ImpSnapshotMount> = serde_json::from_value(
            body.get("mounts").cloned().unwrap_or(Value::Array(vec![])),
        )
        .unwrap_or_default();
        let tracks: Vec<ImpSnapshotTrack> = serde_json::from_value(
            body.get("tracks").cloned().unwrap_or(Value::Array(vec![])),
        )
        .unwrap_or_default();
        Ok((mounts, tracks))
    }

    /// Pushes touched `(old_paths, new_paths)` to live Imp, or atomically queues `pending_refresh.json`.
    pub async fn notify_paths_refreshed(
        &self,
        old_paths: &[String],
        new_paths: &[String],
        fallback_root: Option<&str>,
    ) -> Result<String> {
        if old_paths.is_empty() && new_paths.is_empty() {
            return Ok("no_changes".to_string());
        }
        let payload = PendingRefreshEntry {
            old_paths: old_paths.to_vec(),
            new_paths: new_paths.to_vec(),
            fallback_root: fallback_root.map(ToOwned::to_owned),
        };
        let url = format!("{}/api/library/refresh-paths", self.base_url);
        if let Ok(resp) = self.http.post(&url).json(&payload).send().await {
            if resp.status().is_success() {
                return Ok("imp_live_refreshed".to_string());
            }
        }
        let queue_path = imp_data_dir().join("pending_refresh.json");
        append_pending_refresh_atomic(&queue_path, payload)?;
        Ok("queued_pending_refresh".to_string())
    }
}

pub fn extract_art_hash_from_url(art_url: Option<&str>) -> Option<String> {
    let url = art_url?.trim();
    let idx = url.find("simp_art_")?;
    let tail = &url[idx..];
    let stem = tail.split('.').next().unwrap_or(tail);
    if stem.len() > 12 {
        Some(stem.to_string())
    } else {
        None
    }
}

pub fn append_pending_refresh_atomic(
    queue_path: &Path,
    entry: PendingRefreshEntry,
) -> Result<()> {
    if let Some(parent) = queue_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut entries: Vec<PendingRefreshEntry> = if queue_path.is_file() {
        let raw = std::fs::read_to_string(queue_path).unwrap_or_default();
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            Vec::new()
        } else {
            serde_json::from_str::<Vec<PendingRefreshEntry>>(trimmed)
                .or_else(|_| serde_json::from_str::<PendingRefreshEntry>(trimmed).map(|s| vec![s]))
                .unwrap_or_default()
        }
    } else {
        Vec::new()
    };
    entries.push(entry);

    let tmp_path = queue_path.with_extension(format!("tmp.{}", crate::now_unix_nanos()));
    let json = serde_json::to_string_pretty(&entries)?;
    std::fs::write(&tmp_path, json)?;
    std::fs::rename(&tmp_path, queue_path)?;
    Ok(())
}

#[derive(Debug, Default, PartialEq, Eq)]
struct WsPlaybackUpdate {
    track_uri: Option<Option<String>>,
    is_playing: Option<bool>,
}

fn extract_track_uri_field(val: &Value) -> Option<String> {
    val.get("uri")
        .and_then(|u| u.as_str())
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .map(ToOwned::to_owned)
}

fn extract_ws_playback_update(text: &str) -> Option<WsPlaybackUpdate> {
    let val: Value = serde_json::from_str(text).ok()?;
    let event_name = val.get("event").and_then(|e| e.as_str());
    let data = val.get("data");

    if let Some(track) = val
        .get("track")
        .or_else(|| val.get("current_track"))
        .or_else(|| data.and_then(|d| d.get("current_track")))
    {
        let uri = if track.is_null() {
            None
        } else {
            extract_track_uri_field(track)
        };
        let playing = val
            .get("is_playing")
            .and_then(|b| b.as_bool())
            .or_else(|| {
                data.and_then(|d| d.get("is_playing"))
                    .and_then(|b| b.as_bool())
            })
            .unwrap_or(uri.is_some());
        return Some(WsPlaybackUpdate {
            track_uri: Some(uri),
            is_playing: Some(playing),
        });
    }

    match event_name {
        Some("track_changed") => {
            let uri = data
                .and_then(|d| {
                    d.get("metadata")
                        .and_then(extract_track_uri_field)
                        .or_else(|| d.get("track").and_then(extract_track_uri_field))
                        .or_else(|| extract_track_uri_field(d))
                })
                .or_else(|| extract_track_uri_field(&val));
            Some(WsPlaybackUpdate {
                track_uri: Some(uri),
                is_playing: None,
            })
        }
        Some("TrackChanged") => {
            let uri = extract_track_uri_field(&val)
                .or_else(|| data.and_then(extract_track_uri_field));
            let playing = uri.is_some();
            Some(WsPlaybackUpdate {
                track_uri: Some(uri),
                is_playing: Some(playing),
            })
        }
        Some("playback_state_changed") => {
            let playing = data
                .and_then(|d| d.get("is_playing"))
                .and_then(|b| b.as_bool())
                .or_else(|| val.get("is_playing").and_then(|b| b.as_bool()))?;
            Some(WsPlaybackUpdate {
                track_uri: None,
                is_playing: Some(playing),
            })
        }
        Some("end_of_track") => Some(WsPlaybackUpdate {
            track_uri: Some(None),
            is_playing: Some(false),
        }),
        Some("queue_updated") => {
            let empty_queue = data
                .and_then(|d| d.get("queue"))
                .and_then(|q| q.as_array())
                .map(|q| q.is_empty())
                .unwrap_or(false);
            if empty_queue {
                Some(WsPlaybackUpdate {
                    track_uri: Some(None),
                    is_playing: Some(false),
                })
            } else {
                None
            }
        }
        _ => None,
    }
}

fn apply_ws_playback_event(
    text: &str,
    loaded_slot: &RwLock<Option<String>>,
    playing_flag: &AtomicBool,
) {
    if let Some(update) = extract_ws_playback_update(text) {
        if let Some(uri) = update.track_uri {
            if let Ok(mut g) = loaded_slot.write() {
                *g = uri;
            }
        }
        if let Some(playing) = update.is_playing {
            playing_flag.store(playing, Ordering::Release);
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct VdfRoot {
    #[serde(default)]
    services: VdfServices,
}

#[derive(Debug, Default, Deserialize)]
struct VdfServices {
    #[serde(default)]
    apple_music_enabled: bool,
    #[serde(default)]
    apple_private_key_path: String,
    #[serde(default)]
    apple_developer_token: String,
    #[serde(default)]
    apple_music_user_token: String,
    #[serde(default)]
    soundcloud_enabled: bool,
    #[serde(default)]
    soundcloud_username: String,
}

fn read_settings_vdf_auth(path: &Path) -> AuthStatusSummary {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return AuthStatusSummary::default();
    };
    let parsed: VdfRoot = keyvalues_serde::from_str(&raw).unwrap_or_default();
    let has_user_token = !parsed.services.apple_music_user_token.trim().is_empty();
    let has_dev_token = !parsed.services.apple_developer_token.trim().is_empty()
        || !parsed.services.apple_private_key_path.trim().is_empty();
    AuthStatusSummary {
        apple_configured: parsed.services.apple_music_enabled && has_user_token,
        apple_has_user_token: has_user_token,
        apple_has_dev_token: has_dev_token,
        apple_expired: false,
        soundcloud_configured: parsed.services.soundcloud_enabled,
        soundcloud_username: if parsed.services.soundcloud_username.trim().is_empty() {
            None
        } else {
            Some(parsed.services.soundcloud_username.trim().to_string())
        },
    }
}

fn read_only_imp_cache_health(data_dir: &Path) -> CacheHealthSummary {
    let mut summary = CacheHealthSummary {
        source: "imp_sqlite_readonly".to_string(),
        ..Default::default()
    };
    let lib_db = data_dir.join("library.db");
    if lib_db.is_file() {
        if let Ok(conn) = Connection::open_with_flags(
            &lib_db,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        ) {
            summary.total_albums = conn
                .query_row("SELECT COUNT(*) FROM albums", [], |r| r.get::<_, i64>(0))
                .unwrap_or(0)
                .max(0) as usize;
            summary.total_tracks = conn
                .query_row("SELECT COUNT(*) FROM tracks", [], |r| r.get::<_, i64>(0))
                .unwrap_or(0)
                .max(0) as usize;
            summary.missing_art_count = conn
                .query_row(
                    "SELECT COUNT(*) FROM tracks t
                     LEFT JOIN track_properties tp ON tp.uri = t.uri
                     WHERE (t.art_url IS NULL OR t.art_url = '')
                       AND (tp.custom_art_url IS NULL OR tp.custom_art_url = '')
                       AND COALESCE(tp.has_art, 0) = 0",
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap_or(0)
                .max(0) as usize;
            summary.has_lyrics_count = conn
                .query_row(
                    "SELECT COUNT(*) FROM track_properties WHERE (has_lyrics = 1 OR has_synced_lyrics = 1) AND suppress_lyrics = 0",
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap_or(0)
                .max(0) as usize;
            summary.has_synced_lyrics_count = conn
                .query_row(
                    "SELECT COUNT(*) FROM track_properties WHERE has_synced_lyrics = 1 AND suppress_lyrics = 0",
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap_or(0)
                .max(0) as usize;
            summary.has_factoids_count = conn
                .query_row(
                    "SELECT COUNT(*) FROM track_properties WHERE has_factoids = 1 AND suppress_factoids = 0",
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap_or(0)
                .max(0) as usize;
        }
    }
    let sc_db = data_dir.join("servicesCache.db");
    if sc_db.is_file() {
        if let Ok(conn) = Connection::open_with_flags(
            &sc_db,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        ) {
            summary.cached_shelves_count = conn
                .query_row("SELECT COUNT(*) FROM cached_shelves", [], |r| {
                    r.get::<_, i64>(0)
                })
                .unwrap_or(0)
                .max(0) as usize;
        }
    }
    summary
}

pub fn read_only_imp_snapshot(
    lib_db_path: &Path,
) -> Result<(String, Vec<ImpSnapshotMount>, Vec<ImpSnapshotTrack>)> {
    if !lib_db_path.is_file() {
        return Ok(("empty".to_string(), Vec::new(), Vec::new()));
    }
    let conn = Connection::open_with_flags(
        lib_db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;

    let mut mounts = Vec::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT mount_root, label, mount_kind, is_online, last_scanned_at FROM storage_mounts",
    ) {
        if let Ok(rows) = stmt.query_map([], |r| {
            Ok(ImpSnapshotMount {
                mount_root: r.get(0)?,
                label: r.get(1)?,
                mount_kind: r.get(2)?,
                is_online: r.get::<_, i64>(3)? != 0,
                last_scanned_at: r.get(4)?,
            })
        }) {
            mounts.extend(rows.filter_map(Result::ok));
        }
    }

    let mut tracks = Vec::new();
    let mut stmt = conn.prepare(
        "SELECT t.uri, t.mount_root, t.album_id, t.title, t.artists_json, t.album_title,
                a.album_artist, COALESCE(t.release_year, a.release_year), t.track_number,
                t.disc_number, t.duration_ms, t.art_url, t.file_mtime, t.file_size
         FROM tracks t
         LEFT JOIN albums a ON a.id = t.album_id
         WHERE t.source = 'local' AND t.uri LIKE 'file://%'",
    )?;
    let rows = stmt.query_map([], |r| {
        let uri: String = r.get(0)?;
        let path = uri_to_local_path(&uri).unwrap_or_else(|| uri.clone());
        Ok(ImpSnapshotTrack {
            uri,
            path,
            mount_root: r.get(1)?,
            album_id: r.get(2)?,
            title: r.get(3)?,
            artists_json: r.get(4)?,
            album_title: r.get(5)?,
            album_artist: r.get(6)?,
            release_year: r.get(7)?,
            track_number: r.get::<_, Option<i64>>(8)?.map(|v| v.max(0) as u32),
            disc_number: r.get::<_, Option<i64>>(9)?.map(|v| v.max(0) as u32),
            duration_ms: r.get::<_, i64>(10)?.max(0) as u64,
            art_url: r.get(11)?,
            file_mtime: r.get(12)?,
            file_size: r.get(13)?,
        })
    })?;
    tracks.extend(rows.filter_map(Result::ok));

    Ok(("imp_sqlite_readonly".to_string(), mounts, tracks))
}

/// Scans a local or online folder incrementally into `librarian.db`:
/// 1. **Assess Phase**: Fast directory walk (`walkdir` metadata only) + cross-check against existing
///    `librarian.db` and `imp/library.db` rows by `(path, file_size, file_mtime)`.
/// 2. **Hydrate Phase**: Unchanged files are reused in 0 ms without opening over SMB; only new/changed
///    files are probed with `read_track_tags_fast` and committed in incremental batches of 50 tracks.
pub fn scan_directory_into_db(
    db: &LibrarianDb,
    root_dir: &Path,
    mount_kind: &str,
) -> Result<usize> {
    let root_str = root_dir.to_string_lossy().to_string();
    let probe = crate::mount_monitor::probe_mount_sync(&root_str, mount_kind);
    let now = now_unix_sec();
    db.upsert_mount_state(&MountStateRecord {
        mount_root: root_str.clone(),
        label: root_dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&root_str)
            .to_string(),
        mount_kind: mount_kind.to_string(),
        health: probe.health.as_str().to_string(),
        fs_type: probe.fs_type,
        st_dev: probe.st_dev,
        is_network: probe.is_network,
        circuit_tripped: false,
        last_checked_at: now,
        last_online_at: if probe.health.is_online() {
            Some(now)
        } else {
            None
        },
    })?;
    if !probe.health.is_online() {
        anyhow::bail!("Cannot scan unmounted directory: {}", root_str);
    }

    set_scan_progress(ScanProgressSnapshot {
        active: true,
        phase: "assessing".to_string(),
        mount_root: root_str.clone(),
        discovered_files: 0,
        processed_files: 0,
        reused_cached_files: 0,
        probed_smb_files: 0,
        current_path: root_str.clone(),
        message: "Phase 1/2: Assessing directory tree and checking cached file signatures…".to_string(),
    });

    // Load existing cached rows from librarian.db + Imp's read-only library.db so unchanged files skip SMB reads!
    let mut cached_by_path: HashMap<String, LocalTrackRecord> =
        db.load_mount_track_map(&root_str).unwrap_or_default();
    if let Ok((_, _, imp_tracks)) = read_only_imp_snapshot(&imp_data_dir().join("library.db")) {
        for t in imp_tracks {
            if !t.path.starts_with(&root_str) {
                continue;
            }
            if let Some(existing) = cached_by_path.get_mut(&t.path) {
                if existing.release_year.is_none() && t.release_year.is_some() {
                    existing.release_year = t.release_year;
                }
            } else {
                let art_hash = extract_art_hash_from_url(t.art_url.as_deref());
                let codec = Path::new(&t.path)
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|s| s.to_ascii_lowercase())
                    .unwrap_or_default();
                cached_by_path.insert(
                    t.path.clone(),
                    LocalTrackRecord {
                        uri: t.uri,
                        path: t.path,
                        mount_root: root_str.clone(),
                        album_id: t.album_id,
                        title: t.title,
                        artists_json: t.artists_json,
                        album_title: t.album_title,
                        album_artist: t.album_artist,
                        release_year: t.release_year,
                        track_number: t.track_number,
                        disc_number: t.disc_number,
                        duration_ms: t.duration_ms,
                        art_url: t.art_url,
                        art_hash,
                        codec,
                        file_mtime: t.file_mtime,
                        file_size: t.file_size,
                        source_origin: "imp_sqlite_readonly".to_string(),
                    },
                );
            }
        }
    }

    struct DiscoveredFile {
        path: std::path::PathBuf,
        path_str: String,
        ext: String,
        file_size: Option<i64>,
        file_mtime: Option<i64>,
    }

    let mut discovered = Vec::new();
    for entry in walkdir::WalkDir::new(root_dir)
        .follow_links(false)
        .into_iter()
        .filter_map(Result::ok)
    {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let fname = entry.file_name().to_string_lossy();
        if fname.starts_with("._") || fname.starts_with('.') {
            continue;
        }
        let ext = p
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        if !matches!(
            ext.as_str(),
            "flac" | "mp3" | "m4a" | "aac" | "alac" | "ogg" | "opus" | "wav" | "aiff" | "aif"
        ) {
            continue;
        }
        let meta = entry.metadata().ok();
        let file_size = meta.as_ref().map(|m| m.len() as i64);
        let file_mtime = meta
            .as_ref()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64);
        let path_str = p.to_string_lossy().to_string();
        discovered.push(DiscoveredFile {
            path: p.to_path_buf(),
            path_str: path_str.clone(),
            ext,
            file_size,
            file_mtime,
        });
        if discovered.len().is_multiple_of(100) {
            set_scan_progress(ScanProgressSnapshot {
                active: true,
                phase: "assessing".to_string(),
                mount_root: root_str.clone(),
                discovered_files: discovered.len(),
                processed_files: 0,
                reused_cached_files: 0,
                probed_smb_files: 0,
                current_path: path_str,
                message: format!("Phase 1/2: Discovered {} audio files…", discovered.len()),
            });
        }
    }

    let total_discovered = discovered.len();
    let mut seen_paths = HashSet::with_capacity(total_discovered);
    let mut batch: Vec<LocalTrackRecord> = Vec::with_capacity(64);
    let mut processed = 0usize;
    let mut reused = 0usize;
    let mut probed_smb = 0usize;

    for item in discovered {
        seen_paths.insert(item.path_str.clone());
        processed += 1;

        // Check if unchanged in cache!
        if let Some(existing) = cached_by_path.get(&item.path_str) {
            let size_matches = match (existing.file_size, item.file_size) {
                (Some(a), Some(b)) if a > 0 && b > 0 => a == b,
                _ => false,
            };
            let mtime_matches = match (existing.file_mtime, item.file_mtime) {
                (Some(a), Some(b)) if a > 0 && b > 0 => a == b,
                _ => true,
            };
            if size_matches && mtime_matches {
                reused += 1;
                let mut cloned = existing.clone();
                cloned.mount_root = root_str.clone();
                batch.push(cloned);
                if batch.len() >= 250 {
                    db.upsert_track_batch(&batch)?;
                    batch.clear();
                    set_scan_progress(ScanProgressSnapshot {
                        active: true,
                        phase: "hydrating".to_string(),
                        mount_root: root_str.clone(),
                        discovered_files: total_discovered,
                        processed_files: processed,
                        reused_cached_files: reused,
                        probed_smb_files: probed_smb,
                        current_path: item.path_str,
                        message: format!(
                            "Phase 2/2: {processed}/{total_discovered} ({reused} cached, {probed_smb} probed)"
                        ),
                    });
                }
                continue;
            }
        }

        // New or modified file -> fast tag probe (no base64 image encode)
        probed_smb += 1;
        let tags = crate::tagging::read_track_tags_fast(&item.path).ok();
        let uri = format!("file://{}", item.path_str);
        let (
            title,
            artist,
            album_title,
            album_artist,
            release_year,
            track_number,
            disc_number,
            art_hash,
            duration_ms,
        ) = if let Some(t) = tags {
            (
                t.title.unwrap_or_else(|| {
                    item.path
                        .file_stem()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_default()
                }),
                t.artist.unwrap_or_default(),
                t.album.unwrap_or_default(),
                t.album_artist,
                t.year.map(|y| y as i32),
                t.track_number,
                t.disc_number,
                t.art_hash,
                t.duration_ms,
            )
        } else {
            (
                item.path
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default(),
                String::new(),
                String::new(),
                None,
                None,
                None,
                None,
                None,
                0,
            )
        };
        let artists_json = if artist.trim().is_empty() {
            "[]".to_string()
        } else {
            serde_json::to_string(&vec![artist]).unwrap_or_else(|_| "[]".to_string())
        };
        batch.push(LocalTrackRecord {
            uri,
            path: item.path_str.clone(),
            mount_root: root_str.clone(),
            album_id: None,
            title,
            artists_json,
            album_title,
            album_artist,
            release_year,
            track_number,
            disc_number,
            duration_ms,
            art_url: None,
            art_hash,
            codec: item.ext,
            file_mtime: item.file_mtime,
            file_size: item.file_size,
            source_origin: "direct_scan".to_string(),
        });

        if batch.len() >= 50 || probed_smb.is_multiple_of(10) {
            if !batch.is_empty() {
                db.upsert_track_batch(&batch)?;
                batch.clear();
            }
            set_scan_progress(ScanProgressSnapshot {
                active: true,
                phase: "hydrating".to_string(),
                mount_root: root_str.clone(),
                discovered_files: total_discovered,
                processed_files: processed,
                reused_cached_files: reused,
                probed_smb_files: probed_smb,
                current_path: item.path_str,
                message: format!(
                    "Phase 2/2: {processed}/{total_discovered} ({reused} cached, {probed_smb} probed)"
                ),
            });
        }
    }

    if !batch.is_empty() {
        db.upsert_track_batch(&batch)?;
    }
    let _ = db.prune_missing_mount_paths(&root_str, &seen_paths);

    set_scan_progress(ScanProgressSnapshot {
        active: false,
        phase: "complete".to_string(),
        mount_root: root_str,
        discovered_files: total_discovered,
        processed_files: total_discovered,
        reused_cached_files: reused,
        probed_smb_files: probed_smb,
        current_path: String::new(),
        message: format!(
            "Scan complete: {total_discovered} tracks ({reused} reused from cache, {probed_smb} probed)."
        ),
    });

    Ok(total_discovered)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        extract::State,
        http::StatusCode,
        response::IntoResponse,
        routing::{get, post},
        Json, Router,
    };
    use std::sync::atomic::{AtomicBool, Ordering};
    use tempfile::TempDir;

    #[derive(Clone)]
    struct MockImpState {
        v2: bool,
        refreshed: Arc<AtomicBool>,
        mount_root: String,
    }

    async fn mock_health() -> impl IntoResponse {
        Json(serde_json::json!({ "status": "ok", "version": "1.1.2" }))
    }

    async fn mock_caps(State(s): State<MockImpState>) -> impl IntoResponse {
        if s.v2 {
            (
                StatusCode::OK,
                Json(serde_json::json!({ "ok": true, "bridge_version": 2 })),
            )
                .into_response()
        } else {
            StatusCode::NOT_FOUND.into_response()
        }
    }

    async fn mock_snapshot(State(s): State<MockImpState>) -> impl IntoResponse {
        Json(serde_json::json!({
            "ok": true,
            "schema_version": 1,
            "mounts": [{
                "mount_root": s.mount_root,
                "label": "Music",
                "mount_kind": "user_custom",
                "is_online": true,
                "last_scanned_at": 100
            }],
            "tracks": [{
                "uri": format!("file://{}/Artist/Album/01.flac", s.mount_root),
                "path": format!("{}/Artist/Album/01.flac", s.mount_root),
                "mount_root": s.mount_root,
                "album_id": "a1",
                "title": "01",
                "artists_json": r#"["Artist"]"#,
                "album_title": "Album",
                "album_artist": "Artist",
                "release_year": 2024,
                "track_number": 1,
                "disc_number": 1,
                "duration_ms": 180000,
                "art_url": "http://127.0.0.1:18888/art/simp_art_emb_0123456789abcdef.jpg",
                "file_mtime": 1,
                "file_size": 10
            }]
        }))
    }

    async fn mock_refresh(State(s): State<MockImpState>) -> impl IntoResponse {
        s.refreshed.store(true, Ordering::Release);
        Json(serde_json::json!({ "ok": true, "refreshed": 1 }))
    }

    async fn spawn_mock_imp(v2: bool, mount_root: String) -> (String, Arc<AtomicBool>) {
        let refreshed = Arc::new(AtomicBool::new(false));
        let state = MockImpState {
            v2,
            refreshed: Arc::clone(&refreshed),
            mount_root,
        };
        let app = Router::new()
            .route("/health", get(mock_health))
            .route("/api/librarian/capabilities", get(mock_caps))
            .route("/api/library/index-snapshot", get(mock_snapshot))
            .route("/api/library/refresh-paths", post(mock_refresh))
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}"), refreshed)
    }

    #[tokio::test]
    async fn negotiates_v2_and_v1_and_syncs_snapshot() {
        let tmp = TempDir::new().unwrap();
        let mount_dir = tmp.path().join("Music");
        std::fs::create_dir_all(&mount_dir).unwrap();
        let db = LibrarianDb::open(&tmp.path().join("librarian.db")).unwrap();

        let (url_v2, refreshed_v2) =
            spawn_mock_imp(true, mount_dir.to_string_lossy().to_string()).await;
        let client_v2 = ImpBridgeClient::new(&url_v2);
        let status_v2 = client_v2.detect_status().await;
        assert_eq!(status_v2.mode, BridgeMode::V2);
        assert!(status_v2.imp_reachable);

        let report = client_v2.sync_snapshot_into_db(&db).await.unwrap();
        assert_eq!(report.tracks_synced, 1);
        assert_eq!(db.count_cached_tracks().unwrap(), 1);

        let res = client_v2
            .notify_paths_refreshed(&["/old.flac".into()], &["/new.flac".into()], None)
            .await
            .unwrap();
        assert_eq!(res, "imp_live_refreshed");
        assert!(refreshed_v2.load(Ordering::Acquire));

        let (url_v1, _) = spawn_mock_imp(false, mount_dir.to_string_lossy().to_string()).await;
        let client_v1 = ImpBridgeClient::new(&url_v1);
        let status_v1 = client_v1.detect_status().await;
        assert_eq!(status_v1.mode, BridgeMode::V1);
    }

    #[test]
    fn offline_pending_refresh_atomic_append_preserves_prior_entries() {
        let tmp = TempDir::new().unwrap();
        let q_path = tmp.path().join("pending_refresh.json");
        append_pending_refresh_atomic(
            &q_path,
            PendingRefreshEntry {
                old_paths: vec!["/a.flac".into()],
                new_paths: vec!["/b.flac".into()],
                fallback_root: Some("/".into()),
            },
        )
        .unwrap();
        append_pending_refresh_atomic(
            &q_path,
            PendingRefreshEntry {
                old_paths: vec!["/c.flac".into()],
                new_paths: vec!["/d.flac".into()],
                fallback_root: Some("/".into()),
            },
        )
        .unwrap();

        let parsed: Vec<PendingRefreshEntry> =
            serde_json::from_str(&std::fs::read_to_string(&q_path).unwrap()).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].new_paths, vec!["/b.flac"]);
        assert_eq!(parsed[1].new_paths, vec!["/d.flac"]);
    }

    #[test]
    fn ws_playback_guard_tracks_imp_snake_case_events_and_pause_clears_lock() {
        let client = ImpBridgeClient::new("http://127.0.0.1:18888");
        assert_eq!(client.active_playing_uri(), None);
        assert_eq!(client.current_track_uri(), None);

        // 1. Initial Imp StateSnapshot while playing Track A
        let snapshot = r#"{
            "kind": "state_snapshot",
            "is_playing": true,
            "current_track": { "uri": "file:///Music/ArtistA/01.mp3", "title": "One" }
        }"#;
        apply_ws_playback_event(snapshot, &client.loaded_track_uri, &client.is_playing);
        assert_eq!(
            client.active_playing_uri().as_deref(),
            Some("file:///Music/ArtistA/01.mp3")
        );
        assert_eq!(
            client.current_track_uri().as_deref(),
            Some("file:///Music/ArtistA/01.mp3")
        );

        // 2. Switching to Track B via snake_case PlaybackEvent updates both active & current URI
        let track_changed = r#"{
            "kind": "event",
            "event": "track_changed",
            "data": {
                "metadata": { "uri": "file:///Music/ArtistB/02.flac", "title": "Two" },
                "position_ms": 0
            }
        }"#;
        apply_ws_playback_event(track_changed, &client.loaded_track_uri, &client.is_playing);
        assert_eq!(
            client.active_playing_uri().as_deref(),
            Some("file:///Music/ArtistB/02.flac")
        );

        // 3. Pausing clears active_playing_uri lock while keeping current_track_uri for TopBar
        let paused = r#"{
            "kind": "event",
            "event": "playback_state_changed",
            "data": { "is_playing": false, "position_ms": 4200 }
        }"#;
        apply_ws_playback_event(paused, &client.loaded_track_uri, &client.is_playing);
        assert_eq!(client.active_playing_uri(), None);
        assert_eq!(
            client.current_track_uri().as_deref(),
            Some("file:///Music/ArtistB/02.flac")
        );

        // 4. Resuming restores active_playing_uri on Track B
        let resumed = r#"{
            "kind": "event",
            "event": "playback_state_changed",
            "data": { "is_playing": true, "position_ms": 4200 }
        }"#;
        apply_ws_playback_event(resumed, &client.loaded_track_uri, &client.is_playing);
        assert_eq!(
            client.active_playing_uri().as_deref(),
            Some("file:///Music/ArtistB/02.flac")
        );

        // 5. End of track clears both active guard and loaded URI
        let eot = r#"{"kind":"event","event":"end_of_track","data":{"epoch":1}}"#;
        apply_ws_playback_event(eot, &client.loaded_track_uri, &client.is_playing);
        assert_eq!(client.active_playing_uri(), None);
        assert_eq!(client.current_track_uri(), None);
    }
}
