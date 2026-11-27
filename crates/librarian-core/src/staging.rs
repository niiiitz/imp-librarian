use crate::db::{LibrarianDb, StagedOperationRow};
use crate::mount_monitor::{is_steam_managed_mount, probe_mount_with_timeout, MountHealth};
use crate::now_unix_sec;
use crate::tagging::TagPatch;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationKind {
    MoveRename,
    ArtistContainerRebuild,
    TagEdit,
    ArtEmbed,
    SteamCopyMigrate,
}

impl OperationKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            OperationKind::MoveRename => "move_rename",
            OperationKind::ArtistContainerRebuild => "artist_container_rebuild",
            OperationKind::TagEdit => "tag_edit",
            OperationKind::ArtEmbed => "art_embed",
            OperationKind::SteamCopyMigrate => "steam_copy_migrate",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "artist_container_rebuild" => OperationKind::ArtistContainerRebuild,
            "tag_edit" => OperationKind::TagEdit,
            "art_embed" => OperationKind::ArtEmbed,
            "steam_copy_migrate" => OperationKind::SteamCopyMigrate,
            _ => OperationKind::MoveRename,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TagFieldDiff {
    pub field: String,
    pub old_value: String,
    pub new_value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StagedOperationPayload {
    #[serde(default)]
    pub tag_patch: Option<TagPatch>,
    #[serde(default)]
    pub tag_diffs: Vec<TagFieldDiff>,
    #[serde(default)]
    pub old_art_summary: Option<String>,
    #[serde(default)]
    pub new_art_summary: Option<String>,
    #[serde(default)]
    pub signals: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StagedOperationInput {
    pub kind: OperationKind,
    pub mount_root: String,
    pub old_path: String,
    pub new_path: Option<String>,
    pub tag_patch: Option<TagPatch>,
    pub tag_diffs: Vec<TagFieldDiff>,
    pub old_art_summary: Option<String>,
    pub new_art_summary: Option<String>,
    pub signals: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StagedOperationView {
    pub id: String,
    pub kind: OperationKind,
    pub mount_root: String,
    pub old_path: String,
    pub new_path: Option<String>,
    pub payload: StagedOperationPayload,
    pub status: String,
    pub error_message: Option<String>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreflightIssue {
    pub operation_id: String,
    pub severity: String,
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreflightReport {
    pub total_staged: usize,
    pub ready_count: usize,
    pub blocked_count: usize,
    pub active_playback_conflicts: usize,
    pub offline_mount_blocks: usize,
    pub steam_guard_blocks: usize,
    pub issues: Vec<PreflightIssue>,
}

pub fn stage_operations(db: &LibrarianDb, items: &[StagedOperationInput]) -> Result<usize> {
    let now = now_unix_sec();
    let mut added = 0usize;
    let mut seen_old_paths = HashSet::new();
    for item in items {
        let old_trimmed = item.old_path.trim();
        if old_trimmed.is_empty() || !seen_old_paths.insert(old_trimmed.to_string()) {
            continue;
        }
        // Deterministic operation ID per source file path so repeated clicks on "Stage"
        // update the existing queued operation in-place instead of inflating the queue count.
        let path_hash = blake3::hash(old_trimmed.as_bytes()).to_hex();
        let id = format!("op_{}", &path_hash[..24]);
        let mut tag_patch = item.tag_patch.clone();
        if let Some(ref mut patch) = tag_patch {
            let needs_dedup = patch
                .artwork_file_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_none();
            if needs_dedup {
                if let Some(b64) = patch.artwork_base64.as_deref() {
                    if let Ok(bytes) = crate::tagging::decode_data_or_base64(b64) {
                        let mime = patch
                            .artwork_mime
                            .as_deref()
                            .or_else(|| crate::artwork_audit::detect_cover_image_mime(&bytes))
                            .unwrap_or("image/jpeg");
                        if let Ok(blob_path) =
                            crate::tagging::save_staged_artwork_blob(&bytes, mime)
                        {
                            patch.artwork_file_path = Some(blob_path);
                            patch.artwork_mime = Some(mime.to_string());
                            patch.artwork_base64 = None;
                        }
                    }
                }
            }
        }
        let payload = StagedOperationPayload {
            tag_patch,
            tag_diffs: item.tag_diffs.clone(),
            old_art_summary: item.old_art_summary.clone(),
            new_art_summary: item.new_art_summary.clone(),
            signals: item.signals.clone(),
        };
        let row = StagedOperationRow {
            id,
            kind: item.kind.as_str().to_string(),
            mount_root: item.mount_root.clone(),
            old_path: item.old_path.clone(),
            new_path: item.new_path.clone(),
            payload_json: serde_json::to_string(&payload)?,
            status: "staged".to_string(),
            error_message: None,
            created_at: now,
        };
        db.insert_staged_operation(&row)?;
        added += 1;
    }
    Ok(added)
}

pub fn list_staged_views(db: &LibrarianDb) -> Result<Vec<StagedOperationView>> {
    let rows = db.list_staged_operations()?;
    Ok(rows
        .into_iter()
        .map(|r| {
            let payload: StagedOperationPayload =
                serde_json::from_str(&r.payload_json).unwrap_or(StagedOperationPayload {
                    tag_patch: None,
                    tag_diffs: Vec::new(),
                    old_art_summary: None,
                    new_art_summary: None,
                    signals: Vec::new(),
                });
            StagedOperationView {
                id: r.id,
                kind: OperationKind::parse(&r.kind),
                mount_root: r.mount_root,
                old_path: r.old_path,
                new_path: r.new_path,
                payload,
                status: r.status,
                error_message: r.error_message,
                created_at: r.created_at,
            }
        })
        .collect())
}

pub async fn preflight_staged_operations(
    db: &LibrarianDb,
    active_playing_uri: Option<&str>,
) -> Result<PreflightReport> {
    let ops = list_staged_views(db)?;
    let mount_states: HashMap<String, String> = db
        .list_mount_states()?
        .into_iter()
        .map(|m| (m.mount_root, m.mount_kind))
        .collect();

    let mut probed_health: HashMap<String, MountHealth> = HashMap::new();
    for op in &ops {
        if !op.mount_root.is_empty() && !probed_health.contains_key(&op.mount_root) {
            let kind = mount_states
                .get(&op.mount_root)
                .map(|s| s.as_str())
                .unwrap_or("user_custom");
            let probe = probe_mount_with_timeout(&op.mount_root, kind, 3000).await;
            probed_health.insert(op.mount_root.clone(), probe.health);
        }
    }

    let active_playing_path = active_playing_uri.and_then(crate::uri_to_local_path);
    let mut issues = Vec::new();
    let mut blocked_ids = HashSet::new();
    let mut active_playback_conflicts = 0usize;
    let mut offline_mount_blocks = 0usize;
    let mut steam_guard_blocks = 0usize;
    let mut target_paths = HashSet::new();

    for op in &ops {
        let mount_kind = mount_states
            .get(&op.mount_root)
            .map(|s| s.as_str())
            .unwrap_or("user_custom");

        // 1. Steam-managed read-only guard
        if op.kind != OperationKind::SteamCopyMigrate
            && (is_steam_managed_mount(mount_kind, &op.mount_root)
                || is_steam_managed_mount(mount_kind, &op.old_path))
        {
            steam_guard_blocks += 1;
            blocked_ids.insert(op.id.clone());
            issues.push(PreflightIssue {
                operation_id: op.id.clone(),
                severity: "error".to_string(),
                code: "steam_vdf_readonly".to_string(),
                message: "Steam-managed OST mount is read-only. Use explicit Migrate/Copy to Library instead.".to_string(),
            });
            continue;
        }

        // 2. Mount availability check
        if let Some(health) = probed_health.get(&op.mount_root) {
            if !health.is_online() {
                offline_mount_blocks += 1;
                blocked_ids.insert(op.id.clone());
                let _ = db.update_staged_status(
                    &op.id,
                    "waiting_for_mount",
                    Some("Mount is currently offline/unmounted."),
                );
                issues.push(PreflightIssue {
                    operation_id: op.id.clone(),
                    severity: "error".to_string(),
                    code: "mount_offline".to_string(),
                    message: format!("Share '{}' is unmounted.", op.mount_root),
                });
                continue;
            }
        }

        // 3. Imp Active Playback Guard
        if let Some(ref playing) = active_playing_path {
            if playing == &op.old_path {
                active_playback_conflicts += 1;
                blocked_ids.insert(op.id.clone());
                issues.push(PreflightIssue {
                    operation_id: op.id.clone(),
                    severity: "warning".to_string(),
                    code: "active_playback".to_string(),
                    message: "Imp is currently playing this file — skipping until playback advances.".to_string(),
                });
                continue;
            }
        }

        // 4. Source exists & target collision check
        if !Path::new(&op.old_path).exists() {
            blocked_ids.insert(op.id.clone());
            issues.push(PreflightIssue {
                operation_id: op.id.clone(),
                severity: "error".to_string(),
                code: "source_missing".to_string(),
                message: format!("Source file missing: {}", op.old_path),
            });
            continue;
        }

        if let Some(ref dst) = op.new_path {
            if !target_paths.insert(dst.to_ascii_lowercase()) {
                blocked_ids.insert(op.id.clone());
                issues.push(PreflightIssue {
                    operation_id: op.id.clone(),
                    severity: "error".to_string(),
                    code: "batch_collision".to_string(),
                    message: format!("Two staged operations target the same path: {dst}"),
                });
            }
        }
    }

    Ok(PreflightReport {
        total_staged: ops.len(),
        ready_count: ops.len().saturating_sub(blocked_ids.len()),
        blocked_count: blocked_ids.len(),
        active_playback_conflicts,
        offline_mount_blocks,
        steam_guard_blocks,
        issues,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn repeated_staging_of_same_path_updates_in_place_without_inflating_queue() {
        let tmp = TempDir::new().unwrap();
        let db = LibrarianDb::open(&tmp.path().join("librarian.db")).unwrap();
        let op_v1 = StagedOperationInput {
            kind: OperationKind::TagEdit,
            mount_root: "/Music".to_string(),
            old_path: "/Music/Rock Band/Greatest Hits/01 Track One.m4a".to_string(),
            new_path: None,
            tag_patch: Some(TagPatch {
                year: Some(1994),
                ..Default::default()
            }),
            tag_diffs: vec![],
            old_art_summary: None,
            new_art_summary: None,
            signals: vec!["Metadata only".to_string()],
        };
        let op_v2 = StagedOperationInput {
            kind: OperationKind::MoveRename,
            mount_root: "/Music".to_string(),
            old_path: "/Music/Rock Band/Greatest Hits/01 Track One.m4a".to_string(),
            new_path: Some("/Music/Rock Band/Greatest Hits/01 Track One.m4a".to_string()),
            tag_patch: Some(TagPatch {
                year: Some(1994),
                album_artist: Some("Rock Band".to_string()),
                ..Default::default()
            }),
            tag_diffs: vec![],
            old_art_summary: None,
            new_art_summary: None,
            signals: vec!["Align + Consolidate".to_string()],
        };

        stage_operations(&db, &[op_v1]).unwrap();
        assert_eq!(list_staged_views(&db).unwrap().len(), 1);

        // Clicking Stage a second and third time on the same track must update in-place, keeping count == 1!
        stage_operations(&db, std::slice::from_ref(&op_v2)).unwrap();
        stage_operations(&db, &[op_v2]).unwrap();
        let views = list_staged_views(&db).unwrap();
        assert_eq!(views.len(), 1);
        assert_eq!(views[0].kind, OperationKind::MoveRename);
        assert_eq!(views[0].payload.signals, vec!["Align + Consolidate"]);
    }
}
