use crate::db::{LibrarianDb, UndoJournalSummaryRow};
use crate::imp_bridge::ImpBridgeClient;
use crate::mount_monitor::{
    is_mount_transport_error, is_steam_managed_mount, probe_mount_with_timeout, MountCircuitBreaker,
    MountHealth,
};
use crate::staging::{list_staged_views, OperationKind, StagedOperationView};
use crate::tagging::{
    extract_embedded_artwork, read_track_tags, restore_track_tags_exact, write_track_tags_safe,
    TrackTagSnapshot,
};
use crate::{librarian_data_dir, now_unix_nanos, now_unix_sec};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use unicode_normalization::UnicodeNormalization;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UndoJournalEntry {
    pub operation_id: String,
    pub kind: OperationKind,
    pub mount_root: String,
    pub old_path: String,
    pub new_path: String,
    pub copied_only: bool,
    pub prior_tags: Option<TrackTagSnapshot>,
    pub prior_art_backup_path: Option<String>,
    pub prior_art_mime: Option<String>,
    pub is_network_mount: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UndoJournal {
    pub journal_id: String,
    pub label: String,
    pub created_at: i64,
    pub entries: Vec<UndoJournalEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApplyBatchReport {
    pub journal_id: Option<String>,
    pub applied_count: usize,
    pub skipped_playback_count: usize,
    pub paused_mount_lost_count: usize,
    pub circuit_breaker_tripped: bool,
    pub imp_sync_status: String,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UndoBatchReport {
    pub journal_id: String,
    pub restored_count: usize,
    pub imp_sync_status: String,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ApplyProgressSnapshot {
    pub active: bool,
    pub total_ops: usize,
    pub processed_ops: usize,
    pub succeeded_ops: usize,
    pub failed_ops: usize,
    pub current_path: String,
    pub message: String,
}

static APPLY_PROGRESS: OnceLock<Mutex<ApplyProgressSnapshot>> = OnceLock::new();

fn apply_progress_lock() -> &'static Mutex<ApplyProgressSnapshot> {
    APPLY_PROGRESS.get_or_init(|| Mutex::new(ApplyProgressSnapshot::default()))
}

pub fn get_apply_progress() -> ApplyProgressSnapshot {
    apply_progress_lock()
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default()
}

fn nfc_str(s: &str) -> String {
    s.nfc().collect()
}

fn nfd_str(s: &str) -> String {
    s.nfd().collect()
}

/// Resolves an on-disk path across NFC / NFD Unicode normalizations (crucial on macOS smbfs),
/// including mixed-form intermediate directory components via deepest-ancestor `read_dir` walk.
pub fn resolve_existing_unicode_path(p: &Path) -> Option<PathBuf> {
    if p.exists() {
        return Some(p.to_path_buf());
    }
    if let Some(s) = p.to_str() {
        let nfd = PathBuf::from(nfd_str(s));
        if nfd.exists() {
            return Some(nfd);
        }
        let nfc = PathBuf::from(nfc_str(s));
        if nfc.exists() {
            return Some(nfc);
        }
    }

    // Mixed NFC/NFD fallback: walk down from the deepest existing ancestor resolving each segment.
    let base = p
        .ancestors()
        .skip(1)
        .find(|a| !a.as_os_str().is_empty() && a.exists())?;
    let rel = p.strip_prefix(base).ok()?;
    let mut cur = base.to_path_buf();
    for comp in rel.components() {
        let std::path::Component::Normal(os_name) = comp else {
            cur.push(comp);
            continue;
        };
        let raw_name = os_name.to_string_lossy();
        let direct = cur.join(os_name);
        if direct.exists() {
            cur = direct;
            continue;
        }
        let nfd_try = cur.join(nfd_str(&raw_name));
        if nfd_try.exists() {
            cur = nfd_try;
            continue;
        }
        let nfc_try = cur.join(nfc_str(&raw_name));
        if nfc_try.exists() {
            cur = nfc_try;
            continue;
        }
        let want_nfc = nfc_str(&raw_name);
        let want_lower = want_nfc.to_lowercase();
        let mut matched: Option<PathBuf> = None;
        let mut ci_fallback: Option<PathBuf> = None;
        if let Ok(rd) = std::fs::read_dir(&cur) {
            for entry in rd.flatten() {
                let entry_name = entry.file_name();
                let entry_nfc = nfc_str(&entry_name.to_string_lossy());
                if entry_nfc == want_nfc {
                    matched = Some(entry.path());
                    break;
                }
                if ci_fallback.is_none() && entry_nfc.to_lowercase() == want_lower {
                    ci_fallback = Some(entry.path());
                }
            }
        }
        cur = matched.or(ci_fallback)?;
    }
    cur.exists().then_some(cur)
}

fn is_junk_metadata_file(name: &str) -> bool {
    name == ".DS_Store" || name == "Thumbs.db" || name == "desktop.ini" || name.starts_with("._")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmptyDirectoryEntry {
    pub path: String,
    pub mount_root: String,
    pub junk_file_count: usize,
}

/// Scans `mount_root` for empty directories (or directories containing ONLY OS junk files
/// like `.DS_Store`, `._*`, `Thumbs.db`, `desktop.ini` or empty subdirectories).
/// Guaranteed NEVER to include any directory that directly or indirectly contains an audio or non-junk file.
pub fn scan_empty_directories(mount_root: &Path) -> Vec<EmptyDirectoryEntry> {
    let Some(resolved_root) = resolve_existing_unicode_path(mount_root) else {
        return Vec::new();
    };
    let root_str = mount_root.to_string_lossy().to_string();
    let mut results = Vec::new();
    scan_empty_dir_recursive(
        &resolved_root,
        &resolved_root,
        &root_str,
        &HashSet::new(),
        &mut results,
    );
    results.sort_by_key(|e| std::cmp::Reverse(e.path.len()));
    results
}

/// SMB-aware empty directory scanner backed by `LibrarianDb`:
/// Uses `local_index_cache` to know which top-level and leaf directories already hold indexed audio tracks,
/// so a 10,000+ track SMB share scans in < 1 second without hanging on 1,500+ network `read_dir` round-trips,
/// while still verifying every candidate empty directory directly on disk before reporting it.
pub fn scan_empty_directories_for_db(
    db: &LibrarianDb,
    mount_root: &Path,
) -> Vec<EmptyDirectoryEntry> {
    let Some(resolved_root) = resolve_existing_unicode_path(mount_root) else {
        return Vec::new();
    };
    let root_str = mount_root.to_string_lossy().to_string();
    let root_nfc = nfc_str(&resolved_root.to_string_lossy());

    let mut known_leaf_dirs = HashSet::new();
    let mut known_top_level_dirs = HashSet::new();
    if let Ok(tracks) = db.list_all_tracks() {
        for t in tracks {
            let p = Path::new(&t.path);
            if let Some(parent) = p.parent() {
                known_leaf_dirs.insert(nfc_str(&parent.to_string_lossy()));
            }
            let t_nfc = nfc_str(&t.path);
            if let Some(rel) = t_nfc.strip_prefix(&root_nfc) {
                let rel_trimmed = rel.trim_start_matches('/');
                if let Some((top_comp, _)) = rel_trimmed.split_once('/') {
                    known_top_level_dirs.insert(top_comp.to_string());
                }
            }
        }
    }

    let Ok(top_entries) = std::fs::read_dir(&resolved_root) else {
        return Vec::new();
    };
    let top_vec: Vec<_> = top_entries.flatten().collect();

    let mut results = Vec::new();
    // If the mount has a large number of top-level directories (> 80, e.g. an SMB library with 600+ artists),
    // only descend into top-level directories that have ZERO indexed audio tracks in `local_index_cache`.
    // For smaller directories (<= 80 top-level entries), inspect all subdirectories using `known_leaf_dirs`.
    let large_share = top_vec.len() > 80 && !known_top_level_dirs.is_empty();

    for entry in top_vec {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_dir() {
            continue;
        }
        let name_nfc = nfc_str(&entry.file_name().to_string_lossy());
        if large_share && known_top_level_dirs.contains(&name_nfc) {
            continue;
        }
        scan_empty_dir_recursive(
            &entry.path(),
            &resolved_root,
            &root_str,
            &known_leaf_dirs,
            &mut results,
        );
    }

    results.sort_by_key(|e| std::cmp::Reverse(e.path.len()));
    results
}

/// Returns `true` if `dir` contains only junk metadata files and empty subdirectories.
fn scan_empty_dir_recursive(
    dir: &Path,
    root: &Path,
    root_str: &str,
    known_leaf_audio_dirs: &HashSet<String>,
    out: &mut Vec<EmptyDirectoryEntry>,
) -> bool {
    let dir_nfc = nfc_str(&dir.to_string_lossy());
    // Fast path for SMB mounts: if this directory is directly known to contain indexed audio files,
    // it cannot be empty — skip reading its 10-100 audio file entries over the network!
    if dir != root && known_leaf_audio_dirs.contains(&dir_nfc) {
        return false;
    }

    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    let mut all_children_empty = true;
    let mut junk_count = 0usize;

    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let Ok(ft) = entry.file_type() else {
            all_children_empty = false;
            continue;
        };
        if ft.is_dir() {
            if !scan_empty_dir_recursive(&entry.path(), root, root_str, known_leaf_audio_dirs, out)
            {
                all_children_empty = false;
            }
        } else if ft.is_file() {
            if is_junk_metadata_file(&name) {
                junk_count += 1;
            } else {
                all_children_empty = false;
            }
        } else {
            all_children_empty = false;
        }
    }

    if all_children_empty && dir != root {
        out.push(EmptyDirectoryEntry {
            path: dir.to_string_lossy().to_string(),
            mount_root: root_str.to_string(),
            junk_file_count: junk_count,
        });
    }
    all_children_empty
}

/// Deletes the user-approved list of empty / junk-only directories bottom-up.
/// Re-verifies each directory contains zero non-junk files right before removal.
pub fn prune_selected_empty_directories(paths: &[String]) -> (usize, Vec<String>) {
    let mut sorted = paths.to_vec();
    sorted.sort_by_key(|p| std::cmp::Reverse(p.len()));

    let mut removed_count = 0usize;
    let mut errors = Vec::new();

    for raw in sorted {
        let p = Path::new(&raw);
        let Some(resolved) = resolve_existing_unicode_path(p) else {
            continue;
        };
        let Ok(entries) = std::fs::read_dir(&resolved) else {
            continue;
        };
        let mut safe_to_remove = true;
        let mut junk_paths = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let path = entry.path();
            if path.is_file() && is_junk_metadata_file(&name) {
                junk_paths.push(path);
            } else {
                safe_to_remove = false;
                break;
            }
        }
        if !safe_to_remove {
            errors.push(format!(
                "Skipped '{}' (contains non-empty children or non-junk files)",
                raw
            ));
            continue;
        }
        for jp in junk_paths {
            let _ = std::fs::remove_file(jp);
        }
        match std::fs::remove_dir(&resolved) {
            Ok(()) => removed_count += 1,
            Err(e) => errors.push(format!("{raw}: {e}")),
        }
    }

    (removed_count, errors)
}

/// Removes junk metadata files and prunes empty ancestor directories up to `stop_root`.
/// Never deletes audio files!
pub fn prune_empty_ancestors(start_dir: &Path, stop_root: &Path) {
    let mut cur = start_dir.to_path_buf();
    while cur.starts_with(stop_root) && cur != stop_root {
        let Ok(entries) = std::fs::read_dir(&cur) else {
            break;
        };
        let mut all_junk = true;
        let mut junk_paths = Vec::new();
        for entry in entries.flatten() {
            let p = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            if p.is_file() && is_junk_metadata_file(&name) {
                junk_paths.push(p);
            } else {
                all_junk = false;
                break;
            }
        }
        if !all_junk {
            break;
        }
        for jp in junk_paths {
            let _ = std::fs::remove_file(jp);
        }
        if std::fs::remove_dir(&cur).is_err() {
            break;
        }
        if let Some(parent) = cur.parent() {
            cur = parent.to_path_buf();
        } else {
            break;
        }
    }
}

/// Ensures `target_dir` exists on disk, resolving existing NFC/NFD directory components on macOS SMB
/// and performing a two-hop rename when an existing directory differs only in ASCII letter casing.
fn ensure_exact_case_dir(target_dir: &Path) -> std::io::Result<PathBuf> {
    let mut cur = PathBuf::new();
    for comp in target_dir.components() {
        use std::path::Component;
        match comp {
            Component::Prefix(p) => cur.push(p.as_os_str()),
            Component::RootDir => cur.push(comp.as_os_str()),
            Component::CurDir | Component::ParentDir => cur.push(comp.as_os_str()),
            Component::Normal(desired_os) => {
                let desired = desired_os.to_string_lossy();
                let desired_nfc = nfc_str(&desired);
                let next_desired = cur.join(desired_os);

                if let Some(existing_next) = resolve_existing_unicode_path(&next_desired) {
                    // Check canonical leaf name to see if it differs only in ASCII letter case
                    // (e.g. `artist` on disk vs `Artist` desired), without needing a slow `read_dir`!
                    if let Ok(canon) = std::fs::canonicalize(&existing_next) {
                        if let Some(actual_name) = canon.file_name().and_then(|n| n.to_str()) {
                            let actual_nfc = nfc_str(actual_name);
                            if actual_nfc != desired_nfc
                                && actual_nfc.eq_ignore_ascii_case(&desired_nfc)
                            {
                                let actual_path = cur.join(actual_name);
                                let tmp_hop = cur.join(format!(
                                    "{actual_name}.__librarian_case_{}__",
                                    now_unix_nanos()
                                ));
                                if std::fs::rename(&actual_path, &tmp_hop).is_ok() {
                                    let _ = std::fs::rename(&tmp_hop, &next_desired);
                                }
                            }
                        }
                    }
                    cur = resolve_existing_unicode_path(&next_desired).unwrap_or(existing_next);
                    continue;
                }

                if let Err(e) = std::fs::create_dir(&next_desired) {
                    if e.kind() == std::io::ErrorKind::AlreadyExists {
                        // macOS smbfs quirk: `Path::exists(".../IAMX")` returns `false` when the cached dentry
                        // is `"Iamx"`, yet Samba returns `EEXIST (os error 17)` on `mkdir(".../IAMX")` because
                        // Samba is case-insensitive! Find the existing case-variant in `cur` and two-hop rename it.
                        if let Ok(entries) = std::fs::read_dir(&cur) {
                            for entry in entries.flatten() {
                                let actual_name = entry.file_name().to_string_lossy().to_string();
                                let actual_nfc = nfc_str(&actual_name);
                                if actual_nfc != desired_nfc
                                    && actual_nfc.eq_ignore_ascii_case(&desired_nfc)
                                {
                                    let actual_path = cur.join(&actual_name);
                                    let tmp_hop = cur.join(format!(
                                        "{actual_name}.__librarian_case_{}__",
                                        now_unix_nanos()
                                    ));
                                    if std::fs::rename(&actual_path, &tmp_hop).is_ok() {
                                        let _ = std::fs::rename(&tmp_hop, &next_desired);
                                    }
                                    break;
                                }
                            }
                        }
                    } else if e.kind() != std::io::ErrorKind::NotFound {
                        return Err(e);
                    } else {
                        std::fs::create_dir_all(&next_desired)?;
                    }
                }
                cur = resolve_existing_unicode_path(&next_desired).unwrap_or(next_desired);
            }
        }
    }
    Ok(resolve_existing_unicode_path(&cur).unwrap_or(cur))
}

/// Moves a file safely. Uses `std::fs::rename` first (same-mount SMB2/3 server-side move),
/// automatically performs a two-hop rename when source and destination differ only in letter case,
/// and falls back to `blake3`-verified copy + remove across filesystems.
pub fn move_file_safe(src: &Path, dst: &Path) -> std::io::Result<()> {
    let actual_src = resolve_existing_unicode_path(src).unwrap_or_else(|| src.to_path_buf());
    let actual_parent = if let Some(parent) = dst.parent() {
        ensure_exact_case_dir(parent)?
    } else {
        PathBuf::new()
    };
    let actual_dst = if let Some(fname) = dst.file_name() {
        if !actual_parent.as_os_str().is_empty() {
            actual_parent.join(fname)
        } else {
            dst.to_path_buf()
        }
    } else {
        dst.to_path_buf()
    };

    // If `ensure_exact_case_dir` just case-renamed an ancestor directory (e.g. `/Iamx` -> `/IAMX`),
    // `actual_src` (`/Iamx/.../01.m4a`) no longer exists at the old casing because it is ALREADY
    // at `actual_dst` (`/IAMX/.../01.m4a`)!
    if resolve_existing_unicode_path(&actual_src).is_none()
        && resolve_existing_unicode_path(&actual_dst).is_some()
    {
        return Ok(());
    }

    // If src and dst already resolve to the exact same on-disk file and exact filename casing
    // (for example after `ensure_exact_case_dir` normalized a parent directory), we are done.
    if let (Ok(cs), Ok(cd)) = (
        std::fs::canonicalize(&actual_src),
        std::fs::canonicalize(&actual_dst),
    ) {
        if cs == cd {
            if let (Some(want_name), Some(actual_name)) = (
                actual_dst.file_name().and_then(|n| n.to_str()),
                cd.file_name().and_then(|n| n.to_str()),
            ) {
                if nfc_str(want_name) == nfc_str(actual_name) {
                    return Ok(());
                }
            }
        }
    }

    let src_s = nfc_str(&actual_src.to_string_lossy());
    let dst_s = nfc_str(&actual_dst.to_string_lossy());
    if src_s != dst_s && src_s.eq_ignore_ascii_case(&dst_s) {
        let tmp_hop =
            actual_src.with_extension(format!("__librarian_case_{}__", now_unix_nanos()));
        std::fs::rename(&actual_src, &tmp_hop)?;
        if let Err(e) = std::fs::rename(&tmp_hop, &actual_dst) {
            let _ = std::fs::rename(&tmp_hop, &actual_src);
            return Err(e);
        }
        return Ok(());
    }

    // If destination already exists as a distinct file (and isn't a case-rename of src),
    // disambiguate the destination filename rather than failing or overwriting!
    let final_dst = if resolve_existing_unicode_path(&actual_dst).is_some()
        && std::fs::canonicalize(&actual_src).ok() != std::fs::canonicalize(&actual_dst).ok()
    {
        // If existing destination has identical blake3 content and src is gone, we're done
        let stem = actual_dst
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Track");
        let ext = actual_dst
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("mp3");
        let mut idx = 2u32;
        loop {
            let cand = actual_parent.join(format!("{stem} ({idx}).{ext}"));
            if resolve_existing_unicode_path(&cand).is_none() {
                break cand;
            }
            idx += 1;
        }
    } else {
        actual_dst
    };

    match std::fs::rename(&actual_src, &final_dst) {
        Ok(()) => Ok(()),
        Err(_) => {
            // Cross-device / cross-share safe copy + blake3 verify + delete source
            let src_hash = hash_file_blake3(&actual_src)?;
            let parent = final_dst.parent().ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::InvalidInput, "Missing destination parent")
            })?;
            let fname = final_dst
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "file".to_string());
            let tmp_dst = parent.join(format!(".{fname}.librarian.{}.tmp", now_unix_nanos()));
            std::fs::copy(&actual_src, &tmp_dst)?;
            let dst_hash = hash_file_blake3(&tmp_dst)?;
            if src_hash != dst_hash {
                let _ = std::fs::remove_file(&tmp_dst);
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "Cross-mount copy failed blake3 integrity verification",
                ));
            }
            std::fs::rename(&tmp_dst, &final_dst)?;
            std::fs::remove_file(&actual_src)?;
            Ok(())
        }
    }
}

fn hash_file_blake3(path: &Path) -> std::io::Result<blake3::Hash> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    std::io::copy(&mut file, &mut hasher)?;
    Ok(hasher.finalize())
}

fn save_undo_artwork_backup(data_dir: &Path, bytes: &[u8], mime: &str) -> Result<String> {
    let hash = blake3::hash(bytes).to_hex()[..16].to_string();
    let ext = if mime == "image/png" { "png" } else { "jpg" };
    let dir = data_dir.join("undo_art");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{hash}.{ext}"));
    if !path.exists() {
        std::fs::write(&path, bytes)?;
    }
    Ok(path.to_string_lossy().to_string())
}

pub async fn apply_staged_batch(
    db: &LibrarianDb,
    bridge: &ImpBridgeClient,
    label: &str,
    operation_ids: Option<&[String]>,
) -> Result<ApplyBatchReport> {
    apply_staged_batch_with_dir(db, bridge, label, operation_ids, &librarian_data_dir()).await
}

pub async fn apply_staged_batch_with_dir(
    db: &LibrarianDb,
    bridge: &ImpBridgeClient,
    label: &str,
    operation_ids: Option<&[String]>,
    data_dir: &Path,
) -> Result<ApplyBatchReport> {
    let all_ops = list_staged_views(db)?;
    let filter_set: Option<HashSet<String>> =
        operation_ids.map(|ids| ids.iter().cloned().collect());
    let selected: Vec<StagedOperationView> = all_ops
        .into_iter()
        .filter(|op| {
            filter_set
                .as_ref()
                .map(|s| s.contains(&op.id))
                .unwrap_or(true)
        })
        .collect();

    let mount_kinds: HashMap<String, String> = db
        .list_mount_states()?
        .into_iter()
        .map(|m| (m.mount_root, m.mount_kind))
        .collect();
    let mut probed: HashMap<String, (MountHealth, bool)> = HashMap::new();
    for op in &selected {
        if !op.mount_root.is_empty() && !probed.contains_key(&op.mount_root) {
            let kind = mount_kinds
                .get(&op.mount_root)
                .map(|s| s.as_str())
                .unwrap_or("user_custom");
            let p = probe_mount_with_timeout(&op.mount_root, kind, 3000).await;
            probed.insert(op.mount_root.clone(), (p.health, p.is_network));
        }
    }

    let active_playing_path = bridge
        .active_playing_uri()
        .as_deref()
        .and_then(crate::uri_to_local_path);
    let breaker = MountCircuitBreaker::new(3);

    let mut journal_entries = Vec::new();
    let mut touched_old_paths = Vec::new();
    let mut touched_new_paths = Vec::new();
    let mut fallback_root: Option<String> = None;
    let mut prune_dirs: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut applied_ids = Vec::new();
    let mut errors = Vec::new();
    let mut skipped_playback_count = 0usize;
    let mut paused_mount_lost_count = 0usize;

    let total_ops = selected.len();
    if let Ok(mut guard) = apply_progress_lock().lock() {
        *guard = ApplyProgressSnapshot {
            active: true,
            total_ops,
            processed_ops: 0,
            succeeded_ops: 0,
            failed_ops: 0,
            current_path: String::new(),
            message: format!("Applying {total_ops} staged operation(s)…"),
        };
    }

    // Pre-fetch existing LocalTrackRecords for pure moves so we don't have to re-open or re-read
    // unchanged audio files over SMB just to update their path in `local_index_cache`!
    let all_old_paths: Vec<String> = selected.iter().map(|op| op.old_path.clone()).collect();
    let existing_tracks_by_path: HashMap<String, crate::db::LocalTrackRecord> = db
        .get_tracks_by_paths(&all_old_paths)
        .unwrap_or_default()
        .into_iter()
        .map(|r| (r.path.clone(), r))
        .collect();

    // Fast-Path 1: Whole-Directory Atomic Rename (`std::fs::rename(src_dir, dst_dir)`)
    // When promoting an entire subfolder (e.g. `/Composer Name/Game Soundtrack/` -> `/Game Soundtrack/`,
    // or re-parenting multi-volume series folders) where `tag_patch.is_none()` and
    // every file in `src_dir` is moving to `dst_dir` with the same filename, rename the directory in ONE
    // O(1) filesystem operation and prune the vacated parent folder!
    let mut dir_move_candidates: HashMap<(PathBuf, PathBuf), Vec<usize>> = HashMap::new();
    for (idx, op) in selected.iter().enumerate() {
        if op.payload.tag_patch.is_some() || op.kind == OperationKind::SteamCopyMigrate {
            continue;
        }
        let Some(ref new_p_str) = op.new_path else {
            continue;
        };
        if active_playing_path.as_deref() == Some(op.old_path.as_str()) {
            continue;
        }
        let src_p = Path::new(&op.old_path);
        let dst_p = Path::new(new_p_str);
        if src_p == dst_p || src_p.file_name() != dst_p.file_name() {
            continue;
        }
        if let (Some(sp), Some(dp)) = (src_p.parent(), dst_p.parent()) {
            if sp != dp {
                dir_move_candidates
                    .entry((sp.to_path_buf(), dp.to_path_buf()))
                    .or_default()
                    .push(idx);
            }
        }
    }

    let mut fast_handled_indices: HashSet<usize> = HashSet::new();
    for ((src_dir, dst_dir), indices) in dir_move_candidates {
        if indices.len() < 2 {
            continue;
        }
        let sample_op = &selected[indices[0]];
        if let Some((health, _)) = probed.get(&sample_op.mount_root) {
            if !health.is_online() {
                continue;
            }
        }
        let Some(actual_src_dir) = resolve_existing_unicode_path(&src_dir) else {
            continue;
        };
        // Destination directory must not already exist on disk for an atomic directory rename
        if resolve_existing_unicode_path(&dst_dir).is_some() {
            continue;
        }
        // Verify that `actual_src_dir` contains ONLY the files in `indices` (plus optional OS junk files)
        let staged_filenames: HashSet<String> = indices
            .iter()
            .filter_map(|&i| {
                Path::new(&selected[i].old_path)
                    .file_name()
                    .map(|n| nfc_str(&n.to_string_lossy()))
            })
            .collect();
        let Ok(dir_entries) = std::fs::read_dir(&actual_src_dir) else {
            continue;
        };
        let mut can_rename_whole_dir = true;
        let mut junk_to_delete = Vec::new();
        for entry in dir_entries.flatten() {
            let fname = entry.file_name().to_string_lossy().to_string();
            let path = entry.path();
            if path.is_file() && is_junk_metadata_file(&fname) {
                junk_to_delete.push(path);
            } else if path.is_file() && staged_filenames.contains(&nfc_str(&fname)) {
                // part of our batch
            } else {
                can_rename_whole_dir = false;
                break;
            }
        }
        if !can_rename_whole_dir {
            continue;
        }

        // Ensure parent of `dst_dir` exists, remove OS junk inside `actual_src_dir`, and atomically rename the directory!
        let parent_ok = if let Some(dst_parent) = dst_dir.parent() {
            ensure_exact_case_dir(dst_parent).ok()
        } else {
            Some(PathBuf::new())
        };
        let Some(actual_dst_parent) = parent_ok else {
            continue;
        };
        let final_dst_dir = if let Some(dir_name) = dst_dir.file_name() {
            if !actual_dst_parent.as_os_str().is_empty() {
                actual_dst_parent.join(dir_name)
            } else {
                dst_dir.clone()
            }
        } else {
            dst_dir.clone()
        };

        for jp in &junk_to_delete {
            let _ = std::fs::remove_file(jp);
        }

        let already_renamed_by_parent_case_fix =
            resolve_existing_unicode_path(&actual_src_dir).is_none()
                && resolve_existing_unicode_path(&final_dst_dir).is_some();

        if already_renamed_by_parent_case_fix
            || std::fs::rename(&actual_src_dir, &final_dst_dir).is_ok()
        {
            // Whole folder moved in 1 atomic operation! Prune empty parent directory.
            let stop_root = Path::new(if sample_op.mount_root.is_empty() {
                "/"
            } else {
                &sample_op.mount_root
            });
            if let Some(src_ancestor) = actual_src_dir.parent() {
                prune_dirs.push((src_ancestor.to_path_buf(), stop_root.to_path_buf()));
            }
            let is_network = probed
                .get(&sample_op.mount_root)
                .map(|(_, net)| *net)
                .unwrap_or(false);

            for &i in &indices {
                let op = &selected[i];
                let dst_str = op.new_path.clone().unwrap_or_else(|| op.old_path.clone());
                fast_handled_indices.insert(i);
                applied_ids.push(op.id.clone());
                touched_old_paths.push(op.old_path.clone());
                touched_new_paths.push(dst_str.clone());
                if fallback_root.is_none() && !op.mount_root.is_empty() {
                    fallback_root = Some(op.mount_root.clone());
                }
                if let Some(mut rec) = existing_tracks_by_path.get(&op.old_path).cloned() {
                    rec.uri = format!("file://{dst_str}");
                    rec.path = dst_str.clone();
                    let _ = db.upsert_single_track(&rec);
                }
                let _ = db.delete_staged_operation(&op.id);
                journal_entries.push(UndoJournalEntry {
                    operation_id: op.id.clone(),
                    kind: op.kind,
                    mount_root: op.mount_root.clone(),
                    old_path: op.old_path.clone(),
                    new_path: dst_str,
                    copied_only: false,
                    prior_tags: None,
                    prior_art_backup_path: None,
                    prior_art_mime: None,
                    is_network_mount: is_network,
                });
            }
            if let Ok(mut guard) = apply_progress_lock().lock() {
                guard.processed_ops += indices.len();
                guard.succeeded_ops += indices.len();
                guard.current_path = final_dst_dir.to_string_lossy().to_string();
                guard.message = format!(
                    "Moved entire directory '{}' -> '{}' ({} tracks in 1 operation)",
                    src_dir.display(),
                    final_dst_dir.display(),
                    indices.len()
                );
            }
        }
    }

    for (idx, op) in selected.into_iter().enumerate() {
        if fast_handled_indices.contains(&idx) {
            continue;
        }
        if let Ok(mut guard) = apply_progress_lock().lock() {
            guard.current_path = op.old_path.clone();
            guard.message = format!(
                "[{}/{}] Applying {}…",
                idx + 1,
                total_ops,
                Path::new(&op.old_path)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or(&op.old_path)
            );
        }

        if breaker.is_tripped() {
            paused_mount_lost_count += 1;
            let _ = db.update_staged_status(
                &op.id,
                "paused_mount_lost",
                Some("Paused by SMB Mount Circuit Breaker after 3 consecutive I/O failures."),
            );
            continue;
        }

        let mount_kind = mount_kinds
            .get(&op.mount_root)
            .map(|s| s.as_str())
            .unwrap_or("user_custom");
        if op.kind != OperationKind::SteamCopyMigrate
            && (is_steam_managed_mount(mount_kind, &op.mount_root)
                || is_steam_managed_mount(mount_kind, &op.old_path))
        {
            errors.push(format!("{}: blocked by Steam read-only guard", op.old_path));
            continue;
        }

        if let Some((health, _)) = probed.get(&op.mount_root) {
            if !health.is_online() {
                paused_mount_lost_count += 1;
                let _ = db.update_staged_status(
                    &op.id,
                    "waiting_for_mount",
                    Some("Mount is currently offline."),
                );
                continue;
            }
        }

        if active_playing_path.as_deref() == Some(op.old_path.as_str()) {
            skipped_playback_count += 1;
            continue;
        }

        let is_network = probed
            .get(&op.mount_root)
            .map(|(_, net)| *net)
            .unwrap_or(false);
        let raw_src_path = PathBuf::from(&op.old_path);
        let raw_dst_path = op
            .new_path
            .as_deref()
            .map(PathBuf::from)
            .unwrap_or_else(|| raw_src_path.clone());

        let resolved_src = resolve_existing_unicode_path(&raw_src_path);
        let resolved_dst = resolve_existing_unicode_path(&raw_dst_path);

        // Self-healing recovery: if a prior Apply run already moved the file to `dst_path`
        // before failing on NFD/NFC tag write, use the already-moved `dst_path` directly!
        let already_moved_to_dst = resolved_src.is_none() && resolved_dst.is_some();
        let src_path = resolved_src
            .or_else(|| resolved_dst.clone())
            .unwrap_or_else(|| raw_src_path.clone());
        let dst_path = raw_dst_path;

        // Only read prior tags & artwork over SMB when we are actually modifying tags!
        // For pure file moves (`tag_patch.is_none()`), skip reading the file completely.
        let prior_tags = if op.payload.tag_patch.is_some() {
            read_track_tags(&src_path).ok()
        } else {
            None
        };
        let (prior_art_backup_path, prior_art_mime) = if op.payload.tag_patch.is_some() {
            if let Some((bytes, mime)) = extract_embedded_artwork(&src_path) {
                match save_undo_artwork_backup(data_dir, &bytes, &mime) {
                    Ok(bp) => (Some(bp), Some(mime)),
                    Err(_) => (None, None),
                }
            } else {
                (None, None)
            }
        } else {
            (None, None)
        };

        let op_res: Result<()> = (|| {
            if op.kind == OperationKind::SteamCopyMigrate {
                if let Some(parent) = dst_path.parent() {
                    let _ = ensure_exact_case_dir(parent)?;
                }
                std::fs::copy(&src_path, &dst_path)?;
                if let Some(ref patch) = op.payload.tag_patch {
                    let target = resolve_existing_unicode_path(&dst_path)
                        .unwrap_or_else(|| dst_path.clone());
                    write_track_tags_safe(&target, patch, is_network)?;
                }
            } else if already_moved_to_dst {
                // File was already moved in a previous partial run; just finish writing its tags!
                if let Some(ref patch) = op.payload.tag_patch {
                    let target = resolve_existing_unicode_path(&dst_path)
                        .unwrap_or_else(|| src_path.clone());
                    write_track_tags_safe(&target, patch, is_network)?;
                }
            } else {
                // Write tags to `src_path` FIRST (so even if a move has an issue, the file stays in place)
                if let Some(ref patch) = op.payload.tag_patch {
                    write_track_tags_safe(&src_path, patch, is_network)?;
                }
                if dst_path != src_path {
                    move_file_safe(&src_path, &dst_path)?;
                    if let (Some(src_parent), root) = (
                        src_path.parent(),
                        Path::new(if op.mount_root.is_empty() {
                            "/"
                        } else {
                            &op.mount_root
                        }),
                    ) {
                        prune_dirs.push((src_parent.to_path_buf(), root.to_path_buf()));
                    }
                }
            }
            Ok(())
        })();

        let mut tag_edited_only_paths = Vec::new();
        match op_res {
            Ok(()) => {
                breaker.record_success();
                if let Ok(mut guard) = apply_progress_lock().lock() {
                    guard.processed_ops += 1;
                    guard.succeeded_ops += 1;
                }
                if fallback_root.is_none() && !op.mount_root.is_empty() {
                    fallback_root = Some(op.mount_root.clone());
                }
                if op.kind != OperationKind::SteamCopyMigrate && dst_path != src_path {
                    touched_old_paths.push(op.old_path.clone());
                } else {
                    tag_edited_only_paths.push(op.old_path.clone());
                }
                touched_new_paths.push(dst_path.to_string_lossy().to_string());
                applied_ids.push(op.id.clone());

                // Refresh local_index_cache entry at the new destination path (or updated tags)
                // and remove the old path from recording_identities so it won't be re-staged!
                let _ = db.delete_tracks_by_paths(std::slice::from_ref(&op.old_path));
                let new_path_str = dst_path.to_string_lossy().to_string();
                if op.payload.tag_patch.is_none() {
                    if let Some(mut rec) = existing_tracks_by_path.get(&op.old_path).cloned() {
                        rec.uri = format!("file://{new_path_str}");
                        rec.path = new_path_str;
                        let _ = db.upsert_single_track(&rec);
                    }
                } else {
                    let final_disk_path = resolve_existing_unicode_path(&dst_path)
                        .unwrap_or_else(|| dst_path.clone());
                    if let Ok(snap) = crate::tagging::read_track_tags_fast(&final_disk_path) {
                        let _ = db.upsert_single_track(&crate::db::LocalTrackRecord {
                            uri: format!("file://{new_path_str}"),
                            path: new_path_str,
                            mount_root: op.mount_root.clone(),
                            album_id: None,
                            title: snap.title.unwrap_or_else(|| "Unknown".to_string()),
                            artists_json: serde_json::to_string(
                                &snap.artist.clone().into_iter().collect::<Vec<_>>(),
                            )
                            .unwrap_or_else(|_| "[]".to_string()),
                            album_title: snap.album.unwrap_or_default(),
                            album_artist: snap.album_artist.or(snap.artist),
                            release_year: snap.year.map(|y| y as i32),
                            track_number: snap.track_number,
                            disc_number: snap.disc_number,
                            duration_ms: snap.duration_ms,
                            art_url: None,
                            art_hash: snap.art_hash,
                            codec: snap.codec,
                            file_mtime: None,
                            file_size: None,
                            source_origin: "applied_librarian".to_string(),
                        });
                    }
                }

                journal_entries.push(UndoJournalEntry {
                    operation_id: op.id.clone(),
                    kind: op.kind,
                    mount_root: op.mount_root.clone(),
                    old_path: op.old_path.clone(),
                    new_path: dst_path.to_string_lossy().to_string(),
                    copied_only: op.kind == OperationKind::SteamCopyMigrate,
                    prior_tags,
                    prior_art_backup_path,
                    prior_art_mime,
                    is_network_mount: is_network,
                });
            }
            Err(e) => {
                if let Ok(mut guard) = apply_progress_lock().lock() {
                    guard.processed_ops += 1;
                    guard.failed_ops += 1;
                }
                let tripped_now = e
                    .downcast_ref::<std::io::Error>()
                    .map(is_mount_transport_error)
                    .unwrap_or(false)
                    && breaker.record_transport_failure();
                let status = if tripped_now {
                    "paused_mount_lost"
                } else {
                    "failed"
                };
                let msg = e.to_string();
                let _ = db.update_staged_status(&op.id, status, Some(&msg));
                errors.push(format!("{}: {msg}", op.old_path));
            }
        }
    }

    if let Ok(mut guard) = apply_progress_lock().lock() {
        guard.active = false;
        guard.current_path.clear();
        guard.message = format!(
            "Finished: {} succeeded, {} failed.",
            guard.succeeded_ops, guard.failed_ops
        );
    }

    for (start, root) in prune_dirs {
        prune_empty_ancestors(&start, &root);
    }

    for id in &applied_ids {
        let _ = db.delete_staged_operation(id);
    }

    let journal_id = if !journal_entries.is_empty() {
        let jid = format!("jrnl_{}", now_unix_nanos());
        let journals_dir = data_dir.join("journals");
        std::fs::create_dir_all(&journals_dir)?;
        let journal_path = journals_dir.join(format!("{jid}.json"));
        let journal = UndoJournal {
            journal_id: jid.clone(),
            label: if label.trim().is_empty() {
                "Librarian Batch".to_string()
            } else {
                label.trim().to_string()
            },
            created_at: now_unix_sec(),
            entries: journal_entries.clone(),
        };
        let tmp_j = journal_path.with_extension("json.tmp");
        std::fs::write(&tmp_j, serde_json::to_string_pretty(&journal)?)?;
        std::fs::rename(&tmp_j, &journal_path)?;

        db.insert_undo_journal(&UndoJournalSummaryRow {
            journal_id: jid.clone(),
            label: journal.label,
            created_at: journal.created_at,
            entry_count: journal.entries.len(),
            journal_path: journal_path.to_string_lossy().to_string(),
            undone_at: None,
        })?;
        Some(jid)
    } else {
        None
    };

    let _ = db.delete_tracks_by_paths(&touched_old_paths);
    let imp_sync_status = bridge
        .notify_paths_refreshed(
            &touched_old_paths,
            &touched_new_paths,
            fallback_root.as_deref(),
        )
        .await
        .unwrap_or_else(|e| format!("sync_error: {e}"));

    Ok(ApplyBatchReport {
        journal_id,
        applied_count: applied_ids.len(),
        skipped_playback_count,
        paused_mount_lost_count,
        circuit_breaker_tripped: breaker.is_tripped(),
        imp_sync_status,
        errors,
    })
}

pub async fn undo_journal_by_id(
    db: &LibrarianDb,
    bridge: &ImpBridgeClient,
    journal_id: &str,
) -> Result<UndoBatchReport> {
    let summary = db
        .get_undo_journal(journal_id)?
        .ok_or_else(|| anyhow::anyhow!("Undo journal '{journal_id}' not found"))?;
    let raw = std::fs::read_to_string(&summary.journal_path)?;
    let journal: UndoJournal = serde_json::from_str(&raw)?;

    let mut restored_count = 0usize;
    let mut old_paths = Vec::new();
    let mut new_paths = Vec::new();
    let mut fallback_root = None;
    let mut errors = Vec::new();
    let mut prune_dirs = Vec::new();

    for entry in journal.entries.iter().rev() {
        let cur_path = PathBuf::from(&entry.new_path);
        let orig_path = PathBuf::from(&entry.old_path);

        if entry.copied_only {
            // Respect zero-deletion policy? Undo removes only the copy that Librarian itself just created!
            if cur_path.exists() {
                if let Err(e) = std::fs::remove_file(&cur_path) {
                    errors.push(format!("{}: {e}", cur_path.display()));
                    continue;
                }
                old_paths.push(entry.new_path.clone());
                restored_count += 1;
            }
            continue;
        }

        let res: Result<()> = (|| {
            if let Some(ref snap) = entry.prior_tags {
                let prior_art = entry
                    .prior_art_backup_path
                    .as_deref()
                    .and_then(|p| std::fs::read(p).ok())
                    .map(|bytes| {
                        (
                            bytes,
                            entry
                                .prior_art_mime
                                .clone()
                                .unwrap_or_else(|| "image/jpeg".to_string()),
                        )
                    });
                restore_track_tags_exact(&cur_path, snap, prior_art.as_ref(), entry.is_network_mount)?;
            }
            if cur_path != orig_path {
                move_file_safe(&cur_path, &orig_path)?;
                if let (Some(p), root) = (
                    cur_path.parent(),
                    Path::new(if entry.mount_root.is_empty() {
                        "/"
                    } else {
                        &entry.mount_root
                    }),
                ) {
                    prune_dirs.push((p.to_path_buf(), root.to_path_buf()));
                }
            }
            Ok(())
        })();

        match res {
            Ok(()) => {
                if fallback_root.is_none() && !entry.mount_root.is_empty() {
                    fallback_root = Some(entry.mount_root.clone());
                }
                if cur_path != orig_path {
                    old_paths.push(entry.new_path.clone());
                }
                new_paths.push(entry.old_path.clone());
                restored_count += 1;
            }
            Err(e) => errors.push(format!("{}: {e}", entry.new_path)),
        }
    }

    for (start, root) in prune_dirs {
        prune_empty_ancestors(&start, &root);
    }

    db.mark_journal_undone(journal_id)?;
    let _ = db.delete_tracks_by_paths(&old_paths);
    let imp_sync_status = bridge
        .notify_paths_refreshed(&old_paths, &new_paths, fallback_root.as_deref())
        .await
        .unwrap_or_else(|e| format!("sync_error: {e}"));

    Ok(UndoBatchReport {
        journal_id: journal_id.to_string(),
        restored_count,
        imp_sync_status,
        errors,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::MountStateRecord;
    use crate::staging::{stage_operations, StagedOperationInput, TagFieldDiff};
    use crate::tagging::{write_synthetic_wav, TagPatch};
    use tempfile::TempDir;

    #[tokio::test]
    async fn apply_two_hop_case_rename_tag_edit_junk_prune_and_undo_roundtrip() {
        let tmp = TempDir::new().unwrap();
        let data_dir = tmp.path().join("lib_data");
        let music_root = tmp.path().join("Music");

        // 1. Misplaced container ("Band, The") with .DS_Store junk
        let old_dir = music_root.join("Band, The").join("AlbumA");
        std::fs::create_dir_all(&old_dir).unwrap();
        let old_file = old_dir.join("01.wav");
        write_synthetic_wav(&old_file);
        std::fs::write(old_dir.join(".DS_Store"), b"junk").unwrap();
        write_track_tags_safe(
            &old_file,
            &TagPatch {
                title: Some("Original Title".into()),
                album_artist: Some("Band, The".into()),
                ..Default::default()
            },
            false,
        )
        .unwrap();

        // 2. Lowercase-only container ("band") to test two-hop case-only dir normalization
        let case_old_dir = music_root.join("band").join("AlbumB");
        std::fs::create_dir_all(&case_old_dir).unwrap();
        let case_old_file = case_old_dir.join("02.wav");
        write_synthetic_wav(&case_old_file);

        let db = LibrarianDb::open(&data_dir.join("librarian.db")).unwrap();
        db.upsert_mount_state(&MountStateRecord {
            mount_root: music_root.to_string_lossy().to_string(),
            label: "Music".into(),
            mount_kind: "user_custom".into(),
            health: "online_local".into(),
            fs_type: "apfs".into(),
            st_dev: None,
            is_network: false,
            circuit_tripped: false,
            last_checked_at: 0,
            last_online_at: Some(0),
        })
        .unwrap();

        let new_file = music_root.join("The Band").join("AlbumA").join("01.wav");
        let case_new_file = music_root.join("Band").join("AlbumB").join("02.wav");
        stage_operations(
            &db,
            &[
                StagedOperationInput {
                    kind: OperationKind::ArtistContainerRebuild,
                    mount_root: music_root.to_string_lossy().to_string(),
                    old_path: old_file.to_string_lossy().to_string(),
                    new_path: Some(new_file.to_string_lossy().to_string()),
                    tag_patch: Some(TagPatch {
                        title: Some("Updated Title".into()),
                        album_artist: Some("The Band".into()),
                        ..Default::default()
                    }),
                    tag_diffs: vec![TagFieldDiff {
                        field: "Album Artist".into(),
                        old_value: "Band, The".into(),
                        new_value: "The Band".into(),
                    }],
                    old_art_summary: None,
                    new_art_summary: None,
                    signals: vec!["Artist container rebuild".into()],
                },
                StagedOperationInput {
                    kind: OperationKind::ArtistContainerRebuild,
                    mount_root: music_root.to_string_lossy().to_string(),
                    old_path: case_old_file.to_string_lossy().to_string(),
                    new_path: Some(case_new_file.to_string_lossy().to_string()),
                    tag_patch: None,
                    tag_diffs: vec![],
                    old_art_summary: None,
                    new_art_summary: None,
                    signals: vec!["Case normalize".into()],
                },
            ],
        )
        .unwrap();

        let bridge = ImpBridgeClient::new("http://127.0.0.1:1"); // offline fallback
        std::env::set_var("IMP_DATA_DIR", tmp.path().join("imp_data"));

        let apply_rep = apply_staged_batch_with_dir(&db, &bridge, "Test Batch", None, &data_dir)
            .await
            .unwrap();
        assert_eq!(apply_rep.applied_count, 2);
        assert!(new_file.exists());
        assert!(!old_dir.exists(), "Empty source dir + .DS_Store should be pruned");

        // Verify exact casing of "Band" directory on disk (works on case-insensitive APFS too)
        let top_names: Vec<String> = std::fs::read_dir(&music_root)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert!(top_names.contains(&"Band".to_string()), "got {:?}", top_names);
        assert!(!top_names.contains(&"band".to_string()), "got {:?}", top_names);

        let updated_tags = read_track_tags(&new_file).unwrap();
        assert_eq!(updated_tags.title.as_deref(), Some("Updated Title"));
        assert_eq!(updated_tags.album_artist.as_deref(), Some("The Band"));

        // Undo!
        let jid = apply_rep.journal_id.unwrap();
        let undo_rep = undo_journal_by_id(&db, &bridge, &jid).await.unwrap();
        assert_eq!(undo_rep.restored_count, 2);
        assert!(old_file.exists());
        let restored = read_track_tags(&old_file).unwrap();
        assert_eq!(restored.title.as_deref(), Some("Original Title"));
        assert_eq!(restored.album_artist.as_deref(), Some("Band, The"));
    }

    #[test]
    fn empty_folder_scanner_finds_nested_empty_and_junk_only_dirs_and_never_touches_audio_dirs() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("ImpLibrary");
        std::fs::create_dir_all(&root).unwrap();

        // 1. Directory with an audio file -> must NEVER be listed as empty
        let active_dir = root.join("Active Artist").join("Album");
        std::fs::create_dir_all(&active_dir).unwrap();
        write_synthetic_wav(&active_dir.join("01.wav"));

        // 2. Empty nested directory with .DS_Store junk -> both child and parent should be found
        let junk_parent = root.join("Old_Artist_Container");
        let junk_child = junk_parent.join("Empty_Album");
        std::fs::create_dir_all(&junk_child).unwrap();
        std::fs::write(junk_child.join(".DS_Store"), b"junk").unwrap();
        std::fs::write(junk_parent.join("._ AppleDouble"), b"junk").unwrap();

        let empty_list = scan_empty_directories(&root);
        let found_paths: Vec<String> = empty_list.iter().map(|e| e.path.clone()).collect();
        assert_eq!(empty_list.len(), 2, "got {:?}", found_paths);
        assert!(
            !found_paths.iter().any(|p| p.contains("Active Artist")),
            "Must never include folder with audio"
        );

        let (removed, errs) = prune_selected_empty_directories(&found_paths);
        assert_eq!(removed, 2, "errors: {:?}", errs);
        assert!(errs.is_empty());
        assert!(!junk_parent.exists());
        assert!(active_dir.join("01.wav").exists());
    }

    #[tokio::test]
    async fn whole_directory_atomic_rename_moves_folder_in_one_op_and_prunes_empty_parent() {
        let tmp = TempDir::new().unwrap();
        let data_dir = tmp.path().join("lib_data");
        let music_root = tmp.path().join("ImpLibrary");
        let composer_dir = music_root.join("Indie Composer");
        let old_ost_dir = composer_dir.join("Pixel Adventure Soundtrack");
        std::fs::create_dir_all(&old_ost_dir).unwrap();

        let f1 = old_ost_dir.join("01 Title Theme.wav");
        let f2 = old_ost_dir.join("02 Final Battle.wav");
        write_synthetic_wav(&f1);
        write_synthetic_wav(&f2);
        std::fs::write(old_ost_dir.join(".DS_Store"), b"junk").unwrap();

        let db = LibrarianDb::open(&data_dir.join("librarian.db")).unwrap();
        db.upsert_mount_state(&MountStateRecord {
            mount_root: music_root.to_string_lossy().to_string(),
            label: "ImpLibrary".into(),
            mount_kind: "user_custom".into(),
            health: "online_local".into(),
            fs_type: "apfs".into(),
            st_dev: None,
            is_network: false,
            circuit_tripped: false,
            last_checked_at: 0,
            last_online_at: Some(0),
        })
        .unwrap();

        let new_ost_dir = music_root.join("Pixel Adventure Soundtrack");
        let dst1 = new_ost_dir.join("01 Title Theme.wav");
        let dst2 = new_ost_dir.join("02 Final Battle.wav");

        stage_operations(
            &db,
            &[
                StagedOperationInput {
                    kind: OperationKind::MoveRename,
                    mount_root: music_root.to_string_lossy().to_string(),
                    old_path: f1.to_string_lossy().to_string(),
                    new_path: Some(dst1.to_string_lossy().to_string()),
                    tag_patch: None,
                    tag_diffs: vec![],
                    old_art_summary: None,
                    new_art_summary: None,
                    signals: vec!["Promote OST".into()],
                },
                StagedOperationInput {
                    kind: OperationKind::MoveRename,
                    mount_root: music_root.to_string_lossy().to_string(),
                    old_path: f2.to_string_lossy().to_string(),
                    new_path: Some(dst2.to_string_lossy().to_string()),
                    tag_patch: None,
                    tag_diffs: vec![],
                    old_art_summary: None,
                    new_art_summary: None,
                    signals: vec!["Promote OST".into()],
                },
            ],
        )
        .unwrap();

        let bridge = ImpBridgeClient::new("http://127.0.0.1:1");
        let rep = apply_staged_batch_with_dir(&db, &bridge, "Promote OST", None, &data_dir)
            .await
            .unwrap();
        assert_eq!(rep.applied_count, 2);
        assert!(dst1.exists() && dst2.exists());
        assert!(
            !composer_dir.exists(),
            "Vacated composer parent directory must be pruned automatically"
        );
    }

    #[test]
    fn resolve_existing_unicode_path_handles_mixed_nfc_and_nfd_components() {
        let tmp = TempDir::new().unwrap();
        let nfc_artist = "サンプル音楽";
        let nfd_album = "ケ\u{3099}ームサントラ";
        let nfc_album = "ゲームサントラ";
        let nfc_file = "01 デモ.wav";
        let nfd_file = "01 テ\u{3099}モ.wav";

        let dir_mixed = tmp.path().join(nfc_artist).join(nfd_album);
        std::fs::create_dir_all(&dir_mixed).unwrap();
        let actual_file = dir_mixed.join(nfc_file);
        std::fs::write(&actual_file, b"ok").unwrap();

        // Query with NFC album + NFD filename (cross-form mismatch on both segments)
        let mixed_query = tmp.path().join(nfc_artist).join(nfc_album).join(nfd_file);
        let resolved = resolve_existing_unicode_path(&mixed_query)
            .expect("should resolve mixed NFC/NFD components via read_dir fallback");
        assert!(resolved.is_file());
    }
}
