use crate::mount_monitor::MountHealth;
use crate::now_unix_sec;
use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::{Arc, Mutex};
use unicode_normalization::UnicodeNormalization;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MountStateRecord {
    pub mount_root: String,
    pub label: String,
    pub mount_kind: String,
    pub health: String,
    pub fs_type: String,
    pub st_dev: Option<i64>,
    pub is_network: bool,
    pub circuit_tripped: bool,
    pub last_checked_at: i64,
    pub last_online_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalTrackRecord {
    pub uri: String,
    pub path: String,
    pub mount_root: String,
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
    pub art_hash: Option<String>,
    pub codec: String,
    pub file_mtime: Option<i64>,
    pub file_size: Option<i64>,
    pub source_origin: String,
}

impl LocalTrackRecord {
    pub fn parsed_artists(&self) -> Vec<String> {
        serde_json::from_str(&self.artists_json).unwrap_or_default()
    }

    pub fn effective_artist(&self) -> String {
        if let Some(aa) = self.album_artist.as_deref().map(str::trim) {
            if !aa.is_empty() {
                return aa.to_string();
            }
        }
        self.parsed_artists()
            .into_iter()
            .find(|a| !a.trim().is_empty())
            .unwrap_or_else(|| "Unknown Artist".to_string())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StagedOperationRow {
    pub id: String,
    pub kind: String,
    pub mount_root: String,
    pub old_path: String,
    pub new_path: Option<String>,
    pub payload_json: String,
    pub status: String,
    pub error_message: Option<String>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UndoJournalSummaryRow {
    pub journal_id: String,
    pub label: String,
    pub created_at: i64,
    pub entry_count: usize,
    pub journal_path: String,
    pub undone_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConsolidationDecisionRecord {
    pub cluster_key: String,
    pub decision: String,
    pub note: Option<String>,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordingIdentityRow {
    pub path: String,
    pub file_size: i64,
    pub mtime_sec: i64,
    pub decoded_duration_sec: u32,
    pub fingerprint_b64: String,
    pub raw_fingerprint_b64: String,
    pub acoustid_score: Option<f64>,
    pub mb_recording_id: Option<String>,
    pub isrcs_json: String,
    pub canonical_title: Option<String>,
    pub canonical_artist: Option<String>,
    pub confidence: f64,
    pub lookup_status: String,
    pub candidates_json: String,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TrackQueryFilter {
    pub search: Option<String>,
    pub mount_root: Option<String>,
    pub artist: Option<String>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

/// Private SQLite WAL database (`librarian.db`) stored strictly on the local SSD.
#[derive(Clone)]
pub struct LibrarianDb {
    conn: Arc<Mutex<Connection>>,
}

impl LibrarianDb {
    /// Opens or initializes `librarian.db` with WAL mode and all Phase 1–4 tables.
    pub fn open(db_path: &Path) -> Result<Self> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(db_path)?;
        let _ = conn.busy_timeout(std::time::Duration::from_millis(5000));
        conn.execute_batch(
            "
            PRAGMA busy_timeout = 5000;
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA foreign_keys = ON;
            PRAGMA temp_store = MEMORY;
            PRAGMA cache_size = -16000;

            CREATE TABLE IF NOT EXISTS mount_states (
                mount_root       TEXT PRIMARY KEY,
                label            TEXT NOT NULL DEFAULT '',
                mount_kind       TEXT NOT NULL DEFAULT 'user_custom',
                health           TEXT NOT NULL DEFAULT 'online_local',
                fs_type          TEXT NOT NULL DEFAULT '',
                st_dev           INTEGER,
                is_network       INTEGER NOT NULL DEFAULT 0,
                circuit_tripped  INTEGER NOT NULL DEFAULT 0,
                last_checked_at  INTEGER NOT NULL DEFAULT 0,
                last_online_at   INTEGER
            );

            CREATE TABLE IF NOT EXISTS local_index_cache (
                uri              TEXT PRIMARY KEY,
                path             TEXT NOT NULL,
                mount_root       TEXT NOT NULL DEFAULT '',
                album_id         TEXT,
                title            TEXT NOT NULL,
                artists_json     TEXT NOT NULL DEFAULT '[]',
                album_title      TEXT NOT NULL DEFAULT '',
                album_artist     TEXT,
                release_year     INTEGER,
                track_number     INTEGER,
                disc_number      INTEGER,
                duration_ms      INTEGER NOT NULL DEFAULT 0,
                art_url          TEXT,
                art_hash         TEXT,
                codec            TEXT NOT NULL DEFAULT '',
                file_mtime       INTEGER,
                file_size        INTEGER,
                source_origin    TEXT NOT NULL DEFAULT 'imp_snapshot',
                updated_at       INTEGER NOT NULL DEFAULT 0
            );

            CREATE INDEX IF NOT EXISTS idx_local_index_mount ON local_index_cache(mount_root);
            CREATE INDEX IF NOT EXISTS idx_local_index_album_artist ON local_index_cache(album_artist COLLATE NOCASE);
            CREATE INDEX IF NOT EXISTS idx_local_index_path ON local_index_cache(path);

            CREATE TABLE IF NOT EXISTS recording_identities (
                path                   TEXT PRIMARY KEY,
                file_size              INTEGER NOT NULL DEFAULT 0,
                mtime_sec              INTEGER NOT NULL DEFAULT 0,
                decoded_duration_sec   INTEGER NOT NULL DEFAULT 0,
                fingerprint_b64        TEXT NOT NULL DEFAULT '',
                raw_fingerprint_b64    TEXT NOT NULL DEFAULT '',
                acoustid_score         REAL,
                mb_recording_id        TEXT,
                isrcs_json             TEXT NOT NULL DEFAULT '[]',
                canonical_title        TEXT,
                canonical_artist       TEXT,
                confidence             REAL NOT NULL DEFAULT 0.0,
                lookup_status          TEXT NOT NULL DEFAULT 'pending',
                candidates_json        TEXT NOT NULL DEFAULT '[]',
                updated_at             INTEGER NOT NULL DEFAULT 0
            );

            CREATE TABLE IF NOT EXISTS recording_release_memberships (
                mb_recording_id       TEXT NOT NULL,
                release_id            TEXT NOT NULL,
                release_group_id      TEXT,
                provider              TEXT NOT NULL DEFAULT 'musicbrainz',
                album_title           TEXT NOT NULL,
                album_artist          TEXT NOT NULL,
                primary_type          TEXT NOT NULL DEFAULT '',
                secondary_types_json  TEXT NOT NULL DEFAULT '[]',
                track_number          INTEGER,
                disc_number           INTEGER,
                total_tracks          INTEGER,
                release_year          INTEGER,
                art_url               TEXT,
                PRIMARY KEY (mb_recording_id, release_id)
            );

            CREATE TABLE IF NOT EXISTS collection_suggestions (
                suggestion_id    TEXT PRIMARY KEY,
                track_uri        TEXT NOT NULL,
                target_release_id TEXT NOT NULL,
                score            REAL NOT NULL DEFAULT 0.0,
                confidence_tier  TEXT NOT NULL DEFAULT 'review',
                signals_json     TEXT NOT NULL DEFAULT '{}',
                status           TEXT NOT NULL DEFAULT 'proposed',
                updated_at       INTEGER NOT NULL DEFAULT 0
            );

            CREATE TABLE IF NOT EXISTS consolidation_decisions (
                cluster_key      TEXT PRIMARY KEY,
                decision         TEXT NOT NULL,
                note             TEXT,
                updated_at       INTEGER NOT NULL DEFAULT 0
            );

            CREATE TABLE IF NOT EXISTS enrichment_jobs (
                job_id           TEXT PRIMARY KEY,
                track_uri        TEXT NOT NULL,
                kind             TEXT NOT NULL,
                status           TEXT NOT NULL DEFAULT 'pending',
                payload_json     TEXT NOT NULL DEFAULT '{}',
                error_message    TEXT,
                updated_at       INTEGER NOT NULL DEFAULT 0
            );

            CREATE TABLE IF NOT EXISTS staged_operations (
                id               TEXT PRIMARY KEY,
                kind             TEXT NOT NULL,
                mount_root       TEXT NOT NULL DEFAULT '',
                old_path         TEXT NOT NULL,
                new_path         TEXT,
                payload_json     TEXT NOT NULL,
                status           TEXT NOT NULL DEFAULT 'staged',
                error_message    TEXT,
                created_at       INTEGER NOT NULL DEFAULT 0
            );

            CREATE TABLE IF NOT EXISTS undo_journals (
                journal_id       TEXT PRIMARY KEY,
                label            TEXT NOT NULL,
                created_at       INTEGER NOT NULL,
                entry_count      INTEGER NOT NULL DEFAULT 0,
                journal_path     TEXT NOT NULL,
                undone_at        INTEGER
            );

            CREATE TABLE IF NOT EXISTS liberation_tracks (
                library_song_id  TEXT PRIMARY KEY,
                catalog_id       TEXT,
                isrc             TEXT,
                title            TEXT NOT NULL,
                artist           TEXT NOT NULL,
                album            TEXT NOT NULL,
                ownership_class  TEXT NOT NULL DEFAULT 'pending',
                local_path       TEXT,
                blake3_hash      TEXT,
                updated_at       INTEGER NOT NULL DEFAULT 0
            );

            CREATE TABLE IF NOT EXISTS liberation_local_audit (
                file_path        TEXT PRIMARY KEY,
                root_dir         TEXT NOT NULL,
                status           TEXT NOT NULL,
                decoded_duration_ms INTEGER NOT NULL DEFAULT 0,
                sample_rate      INTEGER NOT NULL DEFAULT 0,
                channels         INTEGER NOT NULL DEFAULT 0,
                peak_db          REAL,
                blake3_hash      TEXT,
                audited_at       INTEGER NOT NULL DEFAULT 0
            );
            ",
        )?;
        // Backwards-compatible column migrations for existing recording_identities tables
        let _ = conn.execute(
            "ALTER TABLE recording_identities ADD COLUMN lookup_status TEXT NOT NULL DEFAULT 'pending'",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE recording_identities ADD COLUMN candidates_json TEXT NOT NULL DEFAULT '[]'",
            [],
        );
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub fn upsert_mount_state(&self, rec: &MountStateRecord) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO mount_states (
                mount_root, label, mount_kind, health, fs_type, st_dev,
                is_network, circuit_tripped, last_checked_at, last_online_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(mount_root) DO UPDATE SET
                label = CASE WHEN excluded.label != '' THEN excluded.label ELSE mount_states.label END,
                mount_kind = excluded.mount_kind,
                health = excluded.health,
                fs_type = excluded.fs_type,
                st_dev = excluded.st_dev,
                is_network = excluded.is_network,
                circuit_tripped = excluded.circuit_tripped,
                last_checked_at = excluded.last_checked_at,
                last_online_at = COALESCE(excluded.last_online_at, mount_states.last_online_at)",
            params![
                rec.mount_root,
                rec.label,
                rec.mount_kind,
                rec.health,
                rec.fs_type,
                rec.st_dev,
                if rec.is_network { 1i64 } else { 0i64 },
                if rec.circuit_tripped { 1i64 } else { 0i64 },
                rec.last_checked_at,
                rec.last_online_at,
            ],
        )?;
        Ok(())
    }

    pub fn list_mount_states(&self) -> Result<Vec<MountStateRecord>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT mount_root, label, mount_kind, health, fs_type, st_dev,
                    is_network, circuit_tripped, last_checked_at, last_online_at
             FROM mount_states
             ORDER BY mount_root ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(MountStateRecord {
                mount_root: row.get(0)?,
                label: row.get(1)?,
                mount_kind: row.get(2)?,
                health: row.get(3)?,
                fs_type: row.get(4)?,
                st_dev: row.get(5)?,
                is_network: row.get::<_, i64>(6)? != 0,
                circuit_tripped: row.get::<_, i64>(7)? != 0,
                last_checked_at: row.get(8)?,
                last_online_at: row.get(9)?,
            })
        })?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    /// Replaces cached tracks ONLY for mounts verified online.
    /// Offline mounts (`OfflineUnmounted`) are strictly preserved so unmounted SMB shares never purge cache.
    pub fn replace_mount_tracks_if_online(
        &self,
        mount_root: &str,
        health: MountHealth,
        tracks: &[LocalTrackRecord],
    ) -> Result<usize> {
        if health == MountHealth::OfflineUnmounted {
            return Ok(0);
        }
        let now = now_unix_sec();
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM local_index_cache WHERE mount_root = ?1",
            params![mount_root],
        )?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO local_index_cache (
                    uri, path, mount_root, album_id, title, artists_json, album_title,
                    album_artist, release_year, track_number, disc_number, duration_ms,
                    art_url, art_hash, codec, file_mtime, file_size, source_origin, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)
                 ON CONFLICT(uri) DO UPDATE SET
                    path = excluded.path,
                    mount_root = excluded.mount_root,
                    album_id = excluded.album_id,
                    title = excluded.title,
                    artists_json = excluded.artists_json,
                    album_title = excluded.album_title,
                    album_artist = excluded.album_artist,
                    release_year = excluded.release_year,
                    track_number = excluded.track_number,
                    disc_number = excluded.disc_number,
                    duration_ms = excluded.duration_ms,
                    art_url = excluded.art_url,
                    art_hash = excluded.art_hash,
                    codec = excluded.codec,
                    file_mtime = excluded.file_mtime,
                    file_size = excluded.file_size,
                    source_origin = excluded.source_origin,
                    updated_at = excluded.updated_at",
            )?;
            for t in tracks {
                stmt.execute(params![
                    t.uri,
                    t.path,
                    t.mount_root,
                    t.album_id,
                    t.title,
                    t.artists_json,
                    t.album_title,
                    t.album_artist,
                    t.release_year,
                    t.track_number,
                    t.disc_number,
                    t.duration_ms as i64,
                    t.art_url,
                    t.art_hash,
                    t.codec,
                    t.file_mtime,
                    t.file_size,
                    t.source_origin,
                    now,
                ])?;
            }
        }
        tx.commit()?;
        Ok(tracks.len())
    }

    pub fn upsert_track_batch(&self, tracks: &[LocalTrackRecord]) -> Result<usize> {
        if tracks.is_empty() {
            return Ok(0);
        }
        let now = now_unix_sec();
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO local_index_cache (
                    uri, path, mount_root, album_id, title, artists_json, album_title,
                    album_artist, release_year, track_number, disc_number, duration_ms,
                    art_url, art_hash, codec, file_mtime, file_size, source_origin, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)
                 ON CONFLICT(uri) DO UPDATE SET
                    path = excluded.path,
                    mount_root = excluded.mount_root,
                    album_id = excluded.album_id,
                    title = excluded.title,
                    artists_json = excluded.artists_json,
                    album_title = excluded.album_title,
                    album_artist = excluded.album_artist,
                    release_year = excluded.release_year,
                    track_number = excluded.track_number,
                    disc_number = excluded.disc_number,
                    duration_ms = excluded.duration_ms,
                    art_url = excluded.art_url,
                    art_hash = excluded.art_hash,
                    codec = excluded.codec,
                    file_mtime = excluded.file_mtime,
                    file_size = excluded.file_size,
                    source_origin = excluded.source_origin,
                    updated_at = excluded.updated_at",
            )?;
            for t in tracks {
                stmt.execute(params![
                    t.uri,
                    t.path,
                    t.mount_root,
                    t.album_id,
                    t.title,
                    t.artists_json,
                    t.album_title,
                    t.album_artist,
                    t.release_year,
                    t.track_number,
                    t.disc_number,
                    t.duration_ms as i64,
                    t.art_url,
                    t.art_hash,
                    t.codec,
                    t.file_mtime,
                    t.file_size,
                    t.source_origin,
                    now,
                ])?;
            }
        }
        tx.commit()?;
        Ok(tracks.len())
    }

    pub fn load_mount_track_map(
        &self,
        mount_root: &str,
    ) -> Result<std::collections::HashMap<String, LocalTrackRecord>> {
        let (rows, _) = self.query_tracks(&TrackQueryFilter {
            mount_root: Some(mount_root.to_string()),
            limit: Some(250_000),
            offset: Some(0),
            ..Default::default()
        })?;
        Ok(rows.into_iter().map(|r| (r.path.clone(), r)).collect())
    }

    pub fn prune_missing_mount_paths(
        &self,
        mount_root: &str,
        seen_paths: &std::collections::HashSet<String>,
    ) -> Result<usize> {
        let existing = self.load_mount_track_map(mount_root)?;
        let stale: Vec<String> = existing
            .into_keys()
            .filter(|p| !seen_paths.contains(p))
            .collect();
        self.delete_tracks_by_paths(&stale)
    }

    pub fn upsert_single_track(&self, t: &LocalTrackRecord) -> Result<()> {
        let now = now_unix_sec();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO local_index_cache (
                uri, path, mount_root, album_id, title, artists_json, album_title,
                album_artist, release_year, track_number, disc_number, duration_ms,
                art_url, art_hash, codec, file_mtime, file_size, source_origin, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)
             ON CONFLICT(uri) DO UPDATE SET
                path = excluded.path,
                mount_root = excluded.mount_root,
                album_id = excluded.album_id,
                title = excluded.title,
                artists_json = excluded.artists_json,
                album_title = excluded.album_title,
                album_artist = excluded.album_artist,
                release_year = excluded.release_year,
                track_number = excluded.track_number,
                disc_number = excluded.disc_number,
                duration_ms = excluded.duration_ms,
                art_url = excluded.art_url,
                art_hash = excluded.art_hash,
                codec = excluded.codec,
                file_mtime = excluded.file_mtime,
                file_size = excluded.file_size,
                source_origin = excluded.source_origin,
                updated_at = excluded.updated_at",
            params![
                t.uri,
                t.path,
                t.mount_root,
                t.album_id,
                t.title,
                t.artists_json,
                t.album_title,
                t.album_artist,
                t.release_year,
                t.track_number,
                t.disc_number,
                t.duration_ms as i64,
                t.art_url,
                t.art_hash,
                t.codec,
                t.file_mtime,
                t.file_size,
                t.source_origin,
                now,
            ],
        )?;
        Ok(())
    }

    pub fn delete_tracks_by_paths(&self, paths: &[String]) -> Result<usize> {
        if paths.is_empty() {
            return Ok(0);
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let mut removed = 0usize;
        {
            let mut stmt = tx.prepare("DELETE FROM local_index_cache WHERE path = ?1")?;
            let mut id_stmt = tx.prepare("DELETE FROM recording_identities WHERE path = ?1")?;
            for p in paths {
                removed += stmt.execute(params![p])?;
                let _ = id_stmt.execute(params![p]);
            }
        }
        tx.commit()?;
        Ok(removed)
    }

    pub fn prune_orphan_recording_identities_and_staged_ops(&self) -> Result<(usize, usize)> {
        let conn = self.conn.lock().unwrap();
        let pruned_identities = conn.execute(
            "DELETE FROM recording_identities
             WHERE path NOT IN (SELECT path FROM local_index_cache)",
            [],
        )?;
        let pruned_staged = conn.execute(
            "DELETE FROM staged_operations
             WHERE old_path NOT IN (SELECT path FROM local_index_cache)",
            [],
        )?;
        Ok((pruned_identities, pruned_staged))
    }

    pub fn count_cached_tracks(&self) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        let count: i64 =
            conn.query_row("SELECT COUNT(*) FROM local_index_cache", [], |r| r.get(0))?;
        Ok(count.max(0) as usize)
    }

    pub fn list_all_tracks(&self) -> Result<Vec<LocalTrackRecord>> {
        self.query_tracks(&TrackQueryFilter {
            limit: Some(250_000),
            offset: Some(0),
            ..Default::default()
        })
        .map(|(rows, _)| rows)
    }

    pub fn query_tracks(&self, filter: &TrackQueryFilter) -> Result<(Vec<LocalTrackRecord>, usize)> {
        let conn = self.conn.lock().unwrap();
        let raw_search = filter
            .search
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let search_nfc = raw_search.map(|s| format!("%{}%", s.nfc().collect::<String>().to_lowercase()));
        let search_nfd = raw_search.map(|s| format!("%{}%", s.nfd().collect::<String>().to_lowercase()));
        let mount_root = filter
            .mount_root
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let artist_pat = filter
            .artist
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| format!("%{}%", s.to_lowercase()));

        let total: i64 = conn.query_row(
            "SELECT COUNT(*) FROM local_index_cache
             WHERE (?1 IS NULL OR mount_root = ?1)
               AND (?2 IS NULL OR LOWER(title) LIKE ?2 OR LOWER(album_title) LIKE ?2 OR LOWER(COALESCE(album_artist, '')) LIKE ?2 OR LOWER(artists_json) LIKE ?2 OR LOWER(path) LIKE ?2
                    OR LOWER(title) LIKE ?4 OR LOWER(album_title) LIKE ?4 OR LOWER(COALESCE(album_artist, '')) LIKE ?4 OR LOWER(artists_json) LIKE ?4 OR LOWER(path) LIKE ?4)
               AND (?3 IS NULL OR LOWER(COALESCE(album_artist, '')) LIKE ?3 OR LOWER(artists_json) LIKE ?3)",
            params![mount_root, search_nfc, artist_pat, search_nfd],
            |r| r.get(0),
        )?;

        let limit = filter.limit.unwrap_or(200).clamp(1, 250_000) as i64;
        let offset = filter.offset.unwrap_or(0) as i64;

        let mut stmt = conn.prepare(
            "SELECT uri, path, mount_root, album_id, title, artists_json, album_title,
                    album_artist, release_year, track_number, disc_number, duration_ms,
                    art_url, art_hash, codec, file_mtime, file_size, source_origin
             FROM local_index_cache
             WHERE (?1 IS NULL OR mount_root = ?1)
               AND (?2 IS NULL OR LOWER(title) LIKE ?2 OR LOWER(album_title) LIKE ?2 OR LOWER(COALESCE(album_artist, '')) LIKE ?2 OR LOWER(artists_json) LIKE ?2 OR LOWER(path) LIKE ?2
                    OR LOWER(title) LIKE ?4 OR LOWER(album_title) LIKE ?4 OR LOWER(COALESCE(album_artist, '')) LIKE ?4 OR LOWER(artists_json) LIKE ?4 OR LOWER(path) LIKE ?4)
               AND (?3 IS NULL OR LOWER(COALESCE(album_artist, '')) LIKE ?3 OR LOWER(artists_json) LIKE ?3)
             ORDER BY LOWER(COALESCE(album_artist, '')), LOWER(album_title), COALESCE(disc_number, 1), COALESCE(track_number, 9999), LOWER(title)
             LIMIT ?5 OFFSET ?6",
        )?;
        let rows = stmt.query_map(
            params![mount_root, search_nfc, artist_pat, search_nfd, limit, offset],
            |row| {
                Ok(LocalTrackRecord {
                    uri: row.get(0)?,
                    path: row.get(1)?,
                    mount_root: row.get(2)?,
                    album_id: row.get(3)?,
                    title: row.get(4)?,
                    artists_json: row.get(5)?,
                    album_title: row.get(6)?,
                    album_artist: row.get(7)?,
                    release_year: row.get(8)?,
                    track_number: row.get::<_, Option<i64>>(9)?.map(|v| v.max(0) as u32),
                    disc_number: row.get::<_, Option<i64>>(10)?.map(|v| v.max(0) as u32),
                    duration_ms: row.get::<_, i64>(11)?.max(0) as u64,
                    art_url: row.get(12)?,
                    art_hash: row.get(13)?,
                    codec: row.get(14)?,
                    file_mtime: row.get(15)?,
                    file_size: row.get(16)?,
                    source_origin: row.get(17)?,
                })
            },
        )?;
        Ok((rows.filter_map(Result::ok).collect(), total.max(0) as usize))
    }

    /// Looks up a single track in `local_index_cache` across raw, NFC, and NFD Unicode path forms.
    pub fn find_track_by_path_unicode(&self, raw_path: &str) -> Result<Option<LocalTrackRecord>> {
        let trimmed = raw_path.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let nfc_path: String = trimmed.nfc().collect();
        let nfd_path: String = trimmed.nfd().collect();
        let conn = self.conn.lock().unwrap();
        let res = conn
            .query_row(
                "SELECT uri, path, mount_root, album_id, title, artists_json, album_title,
                        album_artist, release_year, track_number, disc_number, duration_ms,
                        art_url, art_hash, codec, file_mtime, file_size, source_origin
                 FROM local_index_cache
                 WHERE path = ?1 OR path = ?2 OR path = ?3
                 LIMIT 1",
                params![trimmed, nfc_path, nfd_path],
                |row| {
                    Ok(LocalTrackRecord {
                        uri: row.get(0)?,
                        path: row.get(1)?,
                        mount_root: row.get(2)?,
                        album_id: row.get(3)?,
                        title: row.get(4)?,
                        artists_json: row.get(5)?,
                        album_title: row.get(6)?,
                        album_artist: row.get(7)?,
                        release_year: row.get(8)?,
                        track_number: row.get::<_, Option<i64>>(9)?.map(|v| v.max(0) as u32),
                        disc_number: row.get::<_, Option<i64>>(10)?.map(|v| v.max(0) as u32),
                        duration_ms: row.get::<_, i64>(11)?.max(0) as u64,
                        art_url: row.get(12)?,
                        art_hash: row.get(13)?,
                        codec: row.get(14)?,
                        file_mtime: row.get(15)?,
                        file_size: row.get(16)?,
                        source_origin: row.get(17)?,
                    })
                },
            )
            .optional()?;
        Ok(res)
    }

    pub fn insert_staged_operation(&self, row: &StagedOperationRow) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        // Deduplicate by `old_path`: a single file on disk should only have one active staged operation in the queue.
        // If the user clicks "Stage" multiple times (or switches from Tag-Only to Align+Consolidate),
        // replace the prior staged row for the same `old_path` in place.
        conn.execute(
            "DELETE FROM staged_operations WHERE old_path = ?1 AND id != ?2",
            params![row.old_path, row.id],
        )?;
        conn.execute(
            "INSERT INTO staged_operations (
                id, kind, mount_root, old_path, new_path, payload_json, status, error_message, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(id) DO UPDATE SET
                kind = excluded.kind,
                mount_root = excluded.mount_root,
                old_path = excluded.old_path,
                new_path = excluded.new_path,
                payload_json = excluded.payload_json,
                status = excluded.status,
                error_message = excluded.error_message",
            params![
                row.id,
                row.kind,
                row.mount_root,
                row.old_path,
                row.new_path,
                row.payload_json,
                row.status,
                row.error_message,
                row.created_at,
            ],
        )?;
        Ok(())
    }

    pub fn list_staged_operations(&self) -> Result<Vec<StagedOperationRow>> {
        let conn = self.conn.lock().unwrap();
        // Self-heal any legacy duplicate `old_path` rows by keeping the latest row per `old_path`
        let _ = conn.execute(
            "DELETE FROM staged_operations
             WHERE rowid NOT IN (
                 SELECT MAX(rowid) FROM staged_operations GROUP BY old_path
             )",
            [],
        );
        let mut stmt = conn.prepare(
            "SELECT id, kind, mount_root, old_path, new_path, payload_json, status, error_message, created_at
             FROM staged_operations
             ORDER BY created_at ASC, id ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(StagedOperationRow {
                id: row.get(0)?,
                kind: row.get(1)?,
                mount_root: row.get(2)?,
                old_path: row.get(3)?,
                new_path: row.get(4)?,
                payload_json: row.get(5)?,
                status: row.get(6)?,
                error_message: row.get(7)?,
                created_at: row.get(8)?,
            })
        })?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    pub fn update_staged_status(
        &self,
        id: &str,
        status: &str,
        error_message: Option<&str>,
    ) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE staged_operations SET status = ?2, error_message = ?3 WHERE id = ?1",
            params![id, status, error_message],
        )?;
        Ok(())
    }

    pub fn delete_staged_operation(&self, id: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let affected = conn.execute("DELETE FROM staged_operations WHERE id = ?1", params![id])?;
        Ok(affected > 0)
    }

    pub fn clear_staged_operations(&self) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        let affected = conn.execute("DELETE FROM staged_operations", [])?;
        Ok(affected)
    }

    pub fn insert_undo_journal(&self, j: &UndoJournalSummaryRow) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO undo_journals (journal_id, label, created_at, entry_count, journal_path, undone_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                j.journal_id,
                j.label,
                j.created_at,
                j.entry_count as i64,
                j.journal_path,
                j.undone_at,
            ],
        )?;
        Ok(())
    }

    pub fn list_undo_journals(&self) -> Result<Vec<UndoJournalSummaryRow>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT journal_id, label, created_at, entry_count, journal_path, undone_at
             FROM undo_journals
             ORDER BY created_at DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(UndoJournalSummaryRow {
                journal_id: row.get(0)?,
                label: row.get(1)?,
                created_at: row.get(2)?,
                entry_count: row.get::<_, i64>(3)?.max(0) as usize,
                journal_path: row.get(4)?,
                undone_at: row.get(5)?,
            })
        })?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    pub fn get_undo_journal(&self, journal_id: &str) -> Result<Option<UndoJournalSummaryRow>> {
        let conn = self.conn.lock().unwrap();
        let row = conn
            .query_row(
                "SELECT journal_id, label, created_at, entry_count, journal_path, undone_at
                 FROM undo_journals WHERE journal_id = ?1",
                params![journal_id],
                |row| {
                    Ok(UndoJournalSummaryRow {
                        journal_id: row.get(0)?,
                        label: row.get(1)?,
                        created_at: row.get(2)?,
                        entry_count: row.get::<_, i64>(3)?.max(0) as usize,
                        journal_path: row.get(4)?,
                        undone_at: row.get(5)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    pub fn mark_journal_undone(&self, journal_id: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE undo_journals SET undone_at = ?2 WHERE journal_id = ?1",
            params![journal_id, now_unix_sec()],
        )?;
        Ok(())
    }

    pub fn upsert_consolidation_decision(
        &self,
        cluster_key: &str,
        decision: &str,
        note: Option<&str>,
    ) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO consolidation_decisions (cluster_key, decision, note, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(cluster_key) DO UPDATE SET
                decision = excluded.decision,
                note = excluded.note,
                updated_at = excluded.updated_at",
            params![cluster_key, decision, note, now_unix_sec()],
        )?;
        Ok(())
    }

    pub fn list_consolidation_decisions(&self) -> Result<Vec<ConsolidationDecisionRecord>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT cluster_key, decision, note, updated_at FROM consolidation_decisions",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(ConsolidationDecisionRecord {
                cluster_key: row.get(0)?,
                decision: row.get(1)?,
                note: row.get(2)?,
                updated_at: row.get(3)?,
            })
        })?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    pub fn get_tracks_by_paths(&self, paths: &[String]) -> Result<Vec<LocalTrackRecord>> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let all = self.list_all_tracks()?;
        let by_path: std::collections::HashMap<String, LocalTrackRecord> =
            all.into_iter().map(|t| (t.path.clone(), t)).collect();
        let mut out = Vec::with_capacity(paths.len());
        for p in paths {
            if let Some(t) = by_path.get(p) {
                out.push(t.clone());
            } else {
                let p_obj = Path::new(p);
                let title = p_obj
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("Unknown")
                    .to_string();
                let codec = p_obj
                    .extension()
                    .and_then(|s| s.to_str())
                    .unwrap_or("mp3")
                    .to_ascii_lowercase();
                out.push(LocalTrackRecord {
                    uri: format!("file://{p}"),
                    path: p.clone(),
                    mount_root: String::new(),
                    album_id: None,
                    title,
                    artists_json: "[]".to_string(),
                    album_title: "Unknown".to_string(),
                    album_artist: None,
                    release_year: None,
                    track_number: None,
                    disc_number: None,
                    duration_ms: 0,
                    art_url: None,
                    art_hash: None,
                    codec,
                    file_mtime: None,
                    file_size: None,
                    source_origin: "direct_path".to_string(),
                });
            }
        }
        Ok(out)
    }

    /// Lists tracks with missing, generic (`Unknown`, `Unknown Artist`, `track1..N`), or mojibake (`????`) tags.
    pub fn list_unlabeled_tracks(&self, mount_root: Option<&str>) -> Result<Vec<LocalTrackRecord>> {
        let conn = self.conn.lock().unwrap();
        let mount_filter = mount_root.map(str::trim).filter(|s| !s.is_empty());
        let mut stmt = conn.prepare(
            "SELECT uri, path, mount_root, album_id, title, artists_json, album_title,
                    album_artist, release_year, track_number, disc_number, duration_ms,
                    art_url, art_hash, codec, file_mtime, file_size, source_origin
             FROM local_index_cache
             WHERE (?1 IS NULL OR mount_root = ?1)
               AND (
                    LOWER(path) LIKE '%/unknown/%'
                 OR album_artist IS NULL
                 OR TRIM(album_artist) = ''
                 OR LOWER(TRIM(album_artist)) IN ('unknown', 'unknown artist')
                 OR TRIM(album_title) = ''
                 OR LOWER(TRIM(album_title)) IN ('unknown', 'unknown album')
                 OR title LIKE '%????%'
                 OR album_title LIKE '%????%'
                 OR COALESCE(album_artist, '') LIKE '%????%'
                 OR artists_json LIKE '%????%'
                 OR LOWER(TRIM(title)) GLOB 'track[0-9]*'
                 OR LOWER(TRIM(title)) GLOB 'track [0-9]*'
                 OR LOWER(TRIM(title)) GLOB 'audiotrack*'
               )
             ORDER BY LOWER(path) ASC",
        )?;
        let rows = stmt.query_map(params![mount_filter], |row| {
            Ok(LocalTrackRecord {
                uri: row.get(0)?,
                path: row.get(1)?,
                mount_root: row.get(2)?,
                album_id: row.get(3)?,
                title: row.get(4)?,
                artists_json: row.get(5)?,
                album_title: row.get(6)?,
                album_artist: row.get(7)?,
                release_year: row.get(8)?,
                track_number: row.get::<_, Option<i64>>(9)?.map(|v| v.max(0) as u32),
                disc_number: row.get::<_, Option<i64>>(10)?.map(|v| v.max(0) as u32),
                duration_ms: row.get::<_, i64>(11)?.max(0) as u64,
                art_url: row.get(12)?,
                art_hash: row.get(13)?,
                codec: row.get(14)?,
                file_mtime: row.get(15)?,
                file_size: row.get(16)?,
                source_origin: row.get(17)?,
            })
        })?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    pub fn count_unlabeled_tracks(&self, mount_root: Option<&str>) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        let mount_filter = mount_root.map(str::trim).filter(|s| !s.is_empty());
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM local_index_cache
             WHERE (?1 IS NULL OR mount_root = ?1)
               AND (
                    LOWER(path) LIKE '%/unknown/%'
                 OR album_artist IS NULL
                 OR TRIM(album_artist) = ''
                 OR LOWER(TRIM(album_artist)) IN ('unknown', 'unknown artist')
                 OR TRIM(album_title) = ''
                 OR LOWER(TRIM(album_title)) IN ('unknown', 'unknown album')
                 OR title LIKE '%????%'
                 OR album_title LIKE '%????%'
                 OR COALESCE(album_artist, '') LIKE '%????%'
                 OR artists_json LIKE '%????%'
                 OR LOWER(TRIM(title)) GLOB 'track[0-9]*'
                 OR LOWER(TRIM(title)) GLOB 'track [0-9]*'
                 OR LOWER(TRIM(title)) GLOB 'audiotrack*'
               )",
            params![mount_filter],
            |r| r.get(0),
        )?;
        Ok(count.max(0) as usize)
    }

    /// Lists tracks currently marked `lookup_status = 'no_match'` in `recording_identities`.
    /// Never includes tracks that already have a `matched` status.
    pub fn list_unmatched_tracks(&self, mount_root: Option<&str>) -> Result<Vec<LocalTrackRecord>> {
        let conn = self.conn.lock().unwrap();
        let mount_filter = mount_root.map(str::trim).filter(|s| !s.is_empty());
        let mut stmt = conn.prepare(
            "SELECT l.uri, l.path, l.mount_root, l.album_id, l.title, l.artists_json, l.album_title,
                    l.album_artist, l.release_year, l.track_number, l.disc_number, l.duration_ms,
                    l.art_url, l.art_hash, l.codec, l.file_mtime, l.file_size, l.source_origin
             FROM recording_identities r
             JOIN local_index_cache l ON l.path = r.path
             WHERE r.lookup_status = 'no_match'
               AND (?1 IS NULL OR l.mount_root = ?1)
             ORDER BY LOWER(l.path) ASC",
        )?;
        let rows = stmt.query_map(params![mount_filter], |row| {
            Ok(LocalTrackRecord {
                uri: row.get(0)?,
                path: row.get(1)?,
                mount_root: row.get(2)?,
                album_id: row.get(3)?,
                title: row.get(4)?,
                artists_json: row.get(5)?,
                album_title: row.get(6)?,
                album_artist: row.get(7)?,
                release_year: row.get(8)?,
                track_number: row.get::<_, Option<i64>>(9)?.map(|v| v.max(0) as u32),
                disc_number: row.get::<_, Option<i64>>(10)?.map(|v| v.max(0) as u32),
                duration_ms: row.get::<_, i64>(11)?.max(0) as u64,
                art_url: row.get(12)?,
                art_hash: row.get(13)?,
                codec: row.get(14)?,
                file_mtime: row.get(15)?,
                file_size: row.get(16)?,
                source_origin: row.get(17)?,
            })
        })?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    pub fn count_unmatched_tracks(&self, mount_root: Option<&str>) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        let mount_filter = mount_root.map(str::trim).filter(|s| !s.is_empty());
        let count: i64 = conn.query_row(
            "SELECT COUNT(*)
             FROM recording_identities r
             JOIN local_index_cache l ON l.path = r.path
             WHERE r.lookup_status = 'no_match'
               AND (?1 IS NULL OR l.mount_root = ?1)",
            params![mount_filter],
            |r| r.get(0),
        )?;
        Ok(count.max(0) as usize)
    }

    pub fn upsert_recording_identity(&self, row: &RecordingIdentityRow) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO recording_identities (
                path, file_size, mtime_sec, decoded_duration_sec, fingerprint_b64,
                raw_fingerprint_b64, acoustid_score, mb_recording_id, isrcs_json,
                canonical_title, canonical_artist, confidence, lookup_status,
                candidates_json, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
             ON CONFLICT(path) DO UPDATE SET
                file_size = excluded.file_size,
                mtime_sec = excluded.mtime_sec,
                decoded_duration_sec = excluded.decoded_duration_sec,
                fingerprint_b64 = excluded.fingerprint_b64,
                raw_fingerprint_b64 = excluded.raw_fingerprint_b64,
                acoustid_score = excluded.acoustid_score,
                mb_recording_id = excluded.mb_recording_id,
                isrcs_json = excluded.isrcs_json,
                canonical_title = excluded.canonical_title,
                canonical_artist = excluded.canonical_artist,
                confidence = excluded.confidence,
                lookup_status = excluded.lookup_status,
                candidates_json = excluded.candidates_json,
                updated_at = excluded.updated_at",
            params![
                row.path,
                row.file_size,
                row.mtime_sec,
                row.decoded_duration_sec as i64,
                row.fingerprint_b64,
                row.raw_fingerprint_b64,
                row.acoustid_score,
                row.mb_recording_id,
                row.isrcs_json,
                row.canonical_title,
                row.canonical_artist,
                row.confidence,
                row.lookup_status,
                row.candidates_json,
                row.updated_at,
            ],
        )?;
        Ok(())
    }

    pub fn get_recording_identity(&self, path: &str) -> Result<Option<RecordingIdentityRow>> {
        let conn = self.conn.lock().unwrap();
        let row = conn
            .query_row(
                "SELECT path, file_size, mtime_sec, decoded_duration_sec, fingerprint_b64,
                        raw_fingerprint_b64, acoustid_score, mb_recording_id, isrcs_json,
                        canonical_title, canonical_artist, confidence, lookup_status,
                        candidates_json, updated_at
                 FROM recording_identities
                 WHERE path = ?1",
                params![path],
                |row| {
                    Ok(RecordingIdentityRow {
                        path: row.get(0)?,
                        file_size: row.get(1)?,
                        mtime_sec: row.get(2)?,
                        decoded_duration_sec: row.get::<_, i64>(3)?.max(0) as u32,
                        fingerprint_b64: row.get(4)?,
                        raw_fingerprint_b64: row.get(5)?,
                        acoustid_score: row.get(6)?,
                        mb_recording_id: row.get(7)?,
                        isrcs_json: row.get(8)?,
                        canonical_title: row.get(9)?,
                        canonical_artist: row.get(10)?,
                        confidence: row.get(11)?,
                        lookup_status: row.get(12)?,
                        candidates_json: row.get(13)?,
                        updated_at: row.get(14)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    pub fn list_recording_identities(&self) -> Result<Vec<RecordingIdentityRow>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT path, file_size, mtime_sec, decoded_duration_sec, fingerprint_b64,
                    raw_fingerprint_b64, acoustid_score, mb_recording_id, isrcs_json,
                    canonical_title, canonical_artist, confidence, lookup_status,
                    candidates_json, updated_at
             FROM recording_identities
             ORDER BY updated_at DESC, path ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(RecordingIdentityRow {
                path: row.get(0)?,
                file_size: row.get(1)?,
                mtime_sec: row.get(2)?,
                decoded_duration_sec: row.get::<_, i64>(3)?.max(0) as u32,
                fingerprint_b64: row.get(4)?,
                raw_fingerprint_b64: row.get(5)?,
                acoustid_score: row.get(6)?,
                mb_recording_id: row.get(7)?,
                isrcs_json: row.get(8)?,
                canonical_title: row.get(9)?,
                canonical_artist: row.get(10)?,
                confidence: row.get(11)?,
                lookup_status: row.get(12)?,
                candidates_json: row.get(13)?,
                updated_at: row.get(14)?,
            })
        })?;
        Ok(rows.filter_map(Result::ok).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn offline_mount_never_purges_cached_tracks() {
        let tmp = TempDir::new().unwrap();
        let db = LibrarianDb::open(&tmp.path().join("librarian.db")).unwrap();

        let track = LocalTrackRecord {
            uri: "file:///Volumes/MusicShare/Library/Artist/Album/01.flac".to_string(),
            path: "/Volumes/MusicShare/Library/Artist/Album/01.flac".to_string(),
            mount_root: "/Volumes/MusicShare/Library".to_string(),
            album_id: Some("alb-1".to_string()),
            title: "Track One".to_string(),
            artists_json: r#"["Artist"]"#.to_string(),
            album_title: "Album".to_string(),
            album_artist: Some("Artist".to_string()),
            release_year: Some(2024),
            track_number: Some(1),
            disc_number: Some(1),
            duration_ms: 180_000,
            art_url: None,
            art_hash: None,
            codec: "flac".to_string(),
            file_mtime: Some(100),
            file_size: Some(1024),
            source_origin: "imp_snapshot".to_string(),
        };

        let inserted = db
            .replace_mount_tracks_if_online(
                "/Volumes/MusicShare/Library",
                MountHealth::OnlineNetwork,
                &[track],
            )
            .unwrap();
        assert_eq!(inserted, 1);
        assert_eq!(db.count_cached_tracks().unwrap(), 1);

        // Attempting refresh with empty slice while OfflineUnmounted must preserve cache!
        let offline_res = db
            .replace_mount_tracks_if_online(
                "/Volumes/MusicShare/Library",
                MountHealth::OfflineUnmounted,
                &[],
            )
            .unwrap();
        assert_eq!(offline_res, 0);
        assert_eq!(db.count_cached_tracks().unwrap(), 1);
    }

    #[test]
    fn query_tracks_matches_nfc_and_nfd_unicode_paths() {
        let tmp = tempfile::TempDir::new().unwrap();
        let db = LibrarianDb::open(&tmp.path().join("librarian_unicode.db")).unwrap();

        let nfd_folder = "サンフ\u{309A}ル・サントラ";
        let nfc_folder = "サンプル・サントラ";
        let nfd_path = format!("/Volumes/Music/{nfd_folder}/01 テ\u{3099}モ.mp3");
        let nfc_path = format!("/Volumes/Music/{nfc_folder}/01 デモ.mp3");

        let track = LocalTrackRecord {
            uri: format!("file://{nfd_path}"),
            path: nfd_path.clone(),
            mount_root: "/Volumes/Music".to_string(),
            album_id: None,
            title: "テ\u{3099}モ・トラック".to_string(),
            artists_json: r#"["Example Composer"]"#.to_string(),
            album_title: nfd_folder.to_string(),
            album_artist: Some("Example Composer".to_string()),
            release_year: Some(2001),
            track_number: Some(1),
            disc_number: Some(1),
            duration_ms: 120_000,
            art_url: None,
            art_hash: None,
            codec: "mp3".to_string(),
            file_mtime: Some(100),
            file_size: Some(2048),
            source_origin: "direct_scan".to_string(),
        };
        db.upsert_single_track(&track).unwrap();

        let (rows, total) = db
            .query_tracks(&TrackQueryFilter {
                search: Some("サントラ".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(total, 1);
        assert_eq!(rows[0].path, nfd_path);

        let (rows2, total2) = db
            .query_tracks(&TrackQueryFilter {
                search: Some("デモ".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(total2, 1);
        assert_eq!(rows2[0].path, nfd_path);

        let found_nfc = db.find_track_by_path_unicode(&nfc_path).unwrap();
        assert!(found_nfc.is_some());
        assert_eq!(found_nfc.unwrap().path, nfd_path);
    }
}
