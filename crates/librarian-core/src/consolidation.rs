use crate::db::LocalTrackRecord;
use crate::mount_monitor::is_steam_managed_mount;
use crate::sanitize_path_component;
use crate::staging::{OperationKind, StagedOperationInput, TagFieldDiff};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use unicode_normalization::UnicodeNormalization;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FolderVariantSummary {
    pub folder_path: String,
    pub parent_dir: String,
    pub codec_summary: String,
    pub track_count: usize,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FormatVariantGroup {
    pub id: String,
    pub cluster_key: String,
    pub mount_root: String,
    pub artist: String,
    pub album_title: String,
    pub overlap_ratio: f32,
    pub is_steam_managed: bool,
    pub recommendation: String,
    pub folders: Vec<FolderVariantSummary>,
    pub separate_format_operations: Vec<StagedOperationInput>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SplitReleaseGroup {
    pub id: String,
    pub cluster_key: String,
    pub mount_root: String,
    pub artist: String,
    pub album_title: String,
    pub target_dir: String,
    pub badge: String,
    pub source_dirs: Vec<String>,
    pub track_count: usize,
    pub is_steam_managed: bool,
    pub operations: Vec<StagedOperationInput>,
    #[serde(default)]
    pub ost_target_dir: Option<String>,
    #[serde(default)]
    pub ost_operations: Vec<StagedOperationInput>,
    #[serde(default)]
    pub top_level_target_dir: Option<String>,
    #[serde(default)]
    pub top_level_operations: Vec<StagedOperationInput>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ConsolidationScanReport {
    pub format_variants: Vec<FormatVariantGroup>,
    pub split_releases: Vec<SplitReleaseGroup>,
}

pub fn strip_codec_badge(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    let badges = [
        "[flac]",
        "(flac)",
        "[mp3]",
        "(mp3)",
        "[mp3 320]",
        "(mp3 320)",
        "[wav]",
        "(wav)",
        "[alac]",
        "(alac)",
        "[aac]",
        "(aac)",
        "[24-bit]",
        "(24-bit)",
        "[hi-res]",
        "(hi-res)",
        "[lossless]",
        "(lossless)",
    ];
    loop {
        let lower = s.to_ascii_lowercase();
        let mut stripped = false;
        for b in badges {
            if lower.ends_with(b) {
                let cut = s.len().saturating_sub(b.len());
                s = s[..cut].trim().to_string();
                stripped = true;
                break;
            }
        }
        if !stripped {
            break;
        }
    }
    s
}

pub fn normalize_album_key(raw: &str) -> String {
    let stripped = strip_codec_badge(raw);
    stripped
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

/// Extracts the DJ / compiler artist from a DJ mix album title such as:
/// - `"Club Mix Vol. 2 (disc 1) (Mixed by DJ Example)"` -> `Some("DJ Example")`
/// - `"Dance Compilation 01 (Mixed by DJ Mixer) (disc 1)"` -> `Some("DJ Mixer")`
pub fn extract_dj_mix_artist(album_title: &str) -> Option<String> {
    let lower = album_title.to_ascii_lowercase();
    for marker in [
        "mixed by ",
        "dj mix by ",
        "compiled & mixed by ",
        "compiled and mixed by ",
        "selected & mixed by ",
    ] {
        if let Some(pos) = lower.find(marker) {
            let start = pos + marker.len();
            let rest = &album_title[start..];
            let dj: String = rest
                .chars()
                .take_while(|&c| c != ')' && c != ']' && c != '/')
                .collect();
            let cleaned = dj.trim();
            if cleaned.len() >= 2 {
                return Some(cleaned.to_string());
            }
        }
    }
    None
}

fn is_codec_subfolder_name(dir_name: &str) -> Option<&'static str> {
    let lower = dir_name.trim().to_ascii_lowercase();
    match lower.as_str() {
        "flac" | "lossless" | "24bit" | "24-bit" | "hi-res" => Some("FLAC"),
        "mp3" | "mp3 320" | "mp3-320" | "320" | "320kbps" | "v0" => Some("MP3"),
        "wav" => Some("WAV"),
        "alac" => Some("ALAC"),
        "aac" | "m4a" => Some("AAC"),
        "ogg" | "opus" => Some("OGG/OPUS"),
        _ => None,
    }
}

fn is_generic_skip_album_key(alb_norm: &str) -> bool {
    alb_norm.is_empty()
        || matches!(
            alb_norm,
            "unknown"
                | "unknownalbum"
                | "greatesthits"
                | "bestof"
                | "single"
                | "singles"
                | "live"
                | "anthology"
                | "unplugged"
        )
}

fn trailing_digits(s: &str) -> Option<&str> {
    let idx = s
        .char_indices()
        .rev()
        .take_while(|&(_, c)| c.is_ascii_digit())
        .map(|(i, _)| i)
        .last()?;
    Some(&s[idx..])
}

fn levenshtein_distance(a: &str, b: &str) -> usize {
    let av: Vec<char> = a.chars().collect();
    let bv: Vec<char> = b.chars().collect();
    if av.is_empty() {
        return bv.len();
    }
    if bv.is_empty() {
        return av.len();
    }
    let mut prev: Vec<usize> = (0..=bv.len()).collect();
    let mut curr = vec![0usize; bv.len() + 1];
    for (i, &ca) in av.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in bv.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1)
                .min(curr[j] + 1)
                .min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[bv.len()]
}

fn are_fuzzy_same_album(norm_a: &str, norm_b: &str) -> bool {
    if norm_a.is_empty() || norm_b.is_empty() {
        return false;
    }
    if norm_a == norm_b {
        return true;
    }
    if norm_a.len().min(norm_b.len()) < 8 || norm_a.len().abs_diff(norm_b.len()) > 2 {
        return false;
    }
    if let (Some(da), Some(db)) = (trailing_digits(norm_a), trailing_digits(norm_b)) {
        if da != db {
            return false;
        }
    }
    levenshtein_distance(norm_a, norm_b) <= 2
}

fn compute_track_number_overlap_ratio(by_dir: &HashMap<String, Vec<&LocalTrackRecord>>) -> f32 {
    let sets: Vec<HashSet<(u32, u32)>> = by_dir
        .values()
        .map(|list| {
            list.iter()
                .filter_map(|t| {
                    let tn = t.track_number.filter(|&n| n > 0)?;
                    Some((t.disc_number.unwrap_or(1), tn))
                })
                .collect()
        })
        .collect();
    let mut max_overlap = 0.0f32;
    for i in 0..sets.len() {
        for j in (i + 1)..sets.len() {
            let min_len = sets[i].len().min(sets[j].len());
            if min_len == 0 {
                continue;
            }
            let inter = sets[i].intersection(&sets[j]).count();
            let ratio = inter as f32 / min_len as f32;
            if ratio > max_overlap {
                max_overlap = ratio;
            }
        }
    }
    max_overlap
}

fn normalize_track_slot_key(t: &LocalTrackRecord) -> String {
    let title_norm: String = t
        .title
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect();
    if let Some(tn) = t.track_number.filter(|&n| n > 0) {
        format!("d{}_t{:02}_{}", t.disc_number.unwrap_or(1), tn, title_norm)
    } else {
        title_norm
    }
}

/// Computes maximum pairwise track overlap ratio (`0.0..=1.0`) across folders.
fn compute_folder_overlap_ratio(by_dir: &HashMap<String, Vec<&LocalTrackRecord>>) -> f32 {
    let sets: Vec<HashSet<String>> = by_dir
        .values()
        .map(|list| list.iter().map(|t| normalize_track_slot_key(t)).collect())
        .collect();

    let mut max_overlap = 0.0f32;
    for i in 0..sets.len() {
        for j in (i + 1)..sets.len() {
            let min_len = sets[i].len().min(sets[j].len());
            if min_len == 0 {
                continue;
            }
            let inter = sets[i].intersection(&sets[j]).count();
            let ratio = inter as f32 / min_len as f32;
            if ratio > max_overlap {
                max_overlap = ratio;
            }
        }
    }
    max_overlap
}

/// Scans cached tracks for both:
/// 1. **Parallel Quality Variants / Format Twins** (`overlap >= 25%` or sibling codec folders like `FLAC/` + `MP3/`),
///    which are NEVER smushed together and default to format-separated layout recommendations.
/// 2. **Complementary Split Releases** (`overlap < 25%`), safe to merge into one canonical folder.
pub fn scan_consolidation(
    tracks: &[LocalTrackRecord],
    decisions: &HashSet<String>,
    mount_kinds: &HashMap<String, String>,
) -> ConsolidationScanReport {
    let mut by_key: HashMap<(String, String, String), Vec<&LocalTrackRecord>> = HashMap::new();
    for t in tracks {
        if t.mount_root.trim().is_empty() {
            continue;
        }
        let alb_norm = normalize_album_key(&t.album_title);
        if alb_norm.is_empty() || matches!(alb_norm.as_str(), "unknownalbum" | "single" | "singles") {
            continue;
        }
        let artist_norm = crate::artist_containers::canonicalize_artist_key(&t.effective_artist());
        if artist_norm.is_empty() {
            continue;
        }
        by_key
            .entry((t.mount_root.clone(), artist_norm, alb_norm))
            .or_default()
            .push(t);
    }

    let mut report = ConsolidationScanReport::default();
    let mut claimed_dirs: HashSet<String> = HashSet::new();

    for ((mount_root, artist_norm, alb_norm), group_tracks) in by_key {
        let mut by_dir: HashMap<String, Vec<&LocalTrackRecord>> = HashMap::new();
        for t in &group_tracks {
            let parent = Path::new(&t.path)
                .parent()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default();
            by_dir.entry(parent).or_default().push(t);
        }
        if by_dir.len() < 2 {
            continue;
        }

        let cluster_key = format!("consolidation::{mount_root}::{artist_norm}::{alb_norm}");
        if decisions.contains(&cluster_key) {
            continue;
        }

        let mount_kind = mount_kinds
            .get(&mount_root)
            .map(|s| s.as_str())
            .unwrap_or("user_custom");
        let is_steam = is_steam_managed_mount(mount_kind, &mount_root);

        let overlap_ratio = compute_folder_overlap_ratio(&by_dir);
        let has_codec_subfolders = by_dir.keys().any(|d| {
            Path::new(d)
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(is_codec_subfolder_name)
                .is_some()
        });
        let distinct_codecs: BTreeSet<String> = group_tracks
            .iter()
            .map(|t| t.codec.to_ascii_uppercase())
            .filter(|c| !c.is_empty())
            .collect();

        let display_artist = group_tracks[0].effective_artist();
        let display_album = strip_codec_badge(&group_tracks[0].album_title);
        let id = blake3::hash(cluster_key.as_bytes()).to_hex()[..16].to_string();

        // HARD GUARD: Never smush overlapping format twins or sibling codec folders into one folder!
        if overlap_ratio >= 0.25 || (has_codec_subfolders && distinct_codecs.len() >= 2) {
            let mut folders: Vec<FolderVariantSummary> = by_dir
                .iter()
                .map(|(dir_str, dir_tracks)| {
                    let codecs: BTreeSet<String> = dir_tracks
                        .iter()
                        .map(|t| t.codec.to_ascii_uppercase())
                        .collect();
                    let total_bytes: u64 = dir_tracks
                        .iter()
                        .filter_map(|t| t.file_size)
                        .map(|s| s.max(0) as u64)
                        .sum();
                    let parent_dir = Path::new(dir_str)
                        .parent()
                        .map(|p| p.to_string_lossy().to_string())
                        .unwrap_or_else(|| dir_str.clone());
                    FolderVariantSummary {
                        folder_path: dir_str.clone(),
                        parent_dir,
                        codec_summary: codecs.into_iter().collect::<Vec<_>>().join("+"),
                        track_count: dir_tracks.len(),
                        total_bytes,
                    }
                })
                .collect();
            folders.sort_by(|a, b| a.folder_path.cmp(&b.folder_path));

            // Propose keeping them separated cleanly by format (unless already neatly separated or Steam-managed)
            let mut sep_ops = Vec::new();
            if !is_steam {
                let artist_dir = Path::new(&mount_root).join(sanitize_path_component(&display_artist));
                for (dir_str, dir_tracks) in &by_dir {
                    let dominant_codec = dir_tracks
                        .first()
                        .map(|t| t.codec.to_ascii_uppercase())
                        .filter(|c| !c.is_empty())
                        .unwrap_or_else(|| "AUDIO".to_string());
                    let target_folder = artist_dir.join(format!(
                        "{} [{}]",
                        sanitize_path_component(&display_album),
                        dominant_codec
                    ));
                    let target_folder_str = target_folder.to_string_lossy().to_string();
                    if &target_folder_str != dir_str {
                        for t in dir_tracks {
                            let fname = Path::new(&t.path)
                                .file_name()
                                .map(|n| n.to_string_lossy().to_string())
                                .unwrap_or_default();
                            let dst = target_folder.join(fname).to_string_lossy().to_string();
                            if dst != t.path {
                                sep_ops.push(StagedOperationInput {
                                    kind: OperationKind::MoveRename,
                                    mount_root: mount_root.clone(),
                                    old_path: t.path.clone(),
                                    new_path: Some(dst),
                                    tag_patch: None,
                                    tag_diffs: vec![],
                                    old_art_summary: None,
                                    new_art_summary: None,
                                    signals: vec![format!(
                                        "Format-separated [{dominant_codec}] (overlap {:.0}%)",
                                        overlap_ratio * 100.0
                                    )],
                                });
                            }
                        }
                    }
                }
            }

            let recommendation = if is_steam {
                "Steam-managed format twins (read-only). Keep separate or reveal parent folder; opt-in Migrate to copy FLAC to main library.".to_string()
            } else {
                format!(
                    "Recommended: keep separated by format ({}) — never merge overlapping quality twins into one folder.",
                    distinct_codecs.into_iter().collect::<Vec<_>>().join(" / ")
                )
            };

            for f in &folders {
                claimed_dirs.insert(f.folder_path.clone());
            }
            report.format_variants.push(FormatVariantGroup {
                id,
                cluster_key,
                mount_root,
                artist: display_artist,
                album_title: display_album,
                overlap_ratio,
                is_steam_managed: is_steam,
                recommendation,
                folders,
                separate_format_operations: sep_ops,
            });
            continue;
        }

        // Otherwise (< 25% overlap): safe complementary split release merge!
        if is_steam {
            continue;
        }

        let winning_dir = by_dir
            .iter()
            .max_by(|(pa, ta), (pb, tb)| ta.len().cmp(&tb.len()).then_with(|| pb.cmp(pa)))
            .map(|(p, _)| p.clone())
            .unwrap_or_default();

        let mut operations = Vec::new();
        let mut planned_targets: HashSet<PathBuf> = HashSet::new();
        for t in &group_tracks {
            let p = Path::new(&t.path);
            let cur_dir = p
                .parent()
                .map(|d| d.to_string_lossy().to_string())
                .unwrap_or_default();
            let fname = p
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            let mut dst = Path::new(&winning_dir).join(&fname);
            if cur_dir != winning_dir {
                if planned_targets.contains(&dst) || dst.exists() {
                    let stem = Path::new(&fname)
                        .file_stem()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_else(|| "track".to_string());
                    let ext = p
                        .extension()
                        .map(|e| e.to_string_lossy().to_string())
                        .unwrap_or_else(|| "flac".to_string());
                    for n in 2..=999usize {
                        let cand = Path::new(&winning_dir).join(format!("{stem} ({n}).{ext}"));
                        if !planned_targets.contains(&cand) && !cand.exists() {
                            dst = cand;
                            break;
                        }
                    }
                }
                planned_targets.insert(dst.clone());
            }
            let dst_str = dst.to_string_lossy().to_string();
            let needs_album_fix = t.album_title != display_album;
            if dst_str == t.path && !needs_album_fix {
                continue;
            }

            let mut tag_diffs = Vec::new();
            if needs_album_fix {
                tag_diffs.push(TagFieldDiff {
                    field: "Album".to_string(),
                    old_value: t.album_title.clone(),
                    new_value: display_album.clone(),
                });
            }

            operations.push(StagedOperationInput {
                kind: OperationKind::MoveRename,
                mount_root: mount_root.clone(),
                old_path: t.path.clone(),
                new_path: if dst_str != t.path {
                    Some(dst_str)
                } else {
                    None
                },
                tag_patch: if needs_album_fix {
                    Some(crate::tagging::TagPatch {
                        album: Some(display_album.clone()),
                        ..Default::default()
                    })
                } else {
                    None
                },
                tag_diffs,
                old_art_summary: None,
                new_art_summary: None,
                signals: vec![if distinct_codecs.len() > 1 {
                    "Mixed Codec Merge (0% overlap)".to_string()
                } else {
                    "Split Album Merge".to_string()
                }],
            });
        }

        if operations.is_empty() {
            continue;
        }

        let badge = if distinct_codecs.len() > 1 {
            "Mixed Codec Merge".to_string()
        } else {
            "Split Release Merge".to_string()
        };
        let mut source_dirs: Vec<String> = by_dir.keys().cloned().collect();
        source_dirs.sort();
        for d in &source_dirs {
            claimed_dirs.insert(d.clone());
        }

        report.split_releases.push(SplitReleaseGroup {
            id,
            cluster_key,
            mount_root,
            artist: display_artist,
            album_title: display_album,
            target_dir: winning_dir,
            badge,
            source_dirs,
            track_count: operations.len(),
            is_steam_managed: false,
            operations,
            ost_target_dir: None,
            ost_operations: Vec::new(),
            top_level_target_dir: None,
            top_level_operations: Vec::new(),
        });
    }

    // Pass B: Artist-Scattered Soundtracks & Compilations scattered across >= 3 distinct artist folders!
    let mut by_album_only: HashMap<(String, String), Vec<&LocalTrackRecord>> = HashMap::new();
    for t in tracks {
        if t.mount_root.trim().is_empty() {
            continue;
        }
        let alb_norm = normalize_album_key(&t.album_title);
        if alb_norm.len() < 4
            || matches!(
                alb_norm.as_str(),
                "unknown"
                    | "unknownalbum"
                    | "greatesthits"
                    | "bestof"
                    | "single"
                    | "singles"
                    | "live"
                    | "anthology"
                    | "unplugged"
            )
        {
            continue;
        }
        by_album_only
            .entry((t.mount_root.clone(), alb_norm))
            .or_default()
            .push(t);
    }

    for ((mount_root, alb_norm), group_tracks) in by_album_only {
        let mount_kind = mount_kinds
            .get(&mount_root)
            .map(|s| s.as_str())
            .unwrap_or("user_custom");
        if is_steam_managed_mount(mount_kind, &mount_root) {
            continue;
        }

        let distinct_artists: HashSet<String> = group_tracks
            .iter()
            .map(|t| crate::artist_containers::canonicalize_artist_key(&t.effective_artist()))
            .filter(|a| !a.is_empty() && a != "variousartists")
            .collect();
        let mut by_dir: HashMap<String, Vec<&LocalTrackRecord>> = HashMap::new();
        for t in &group_tracks {
            let parent = Path::new(&t.path)
                .parent()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default();
            by_dir.entry(parent).or_default().push(t);
        }

        if distinct_artists.len() < 3 || by_dir.len() < 3 {
            continue;
        }
        if compute_folder_overlap_ratio(&by_dir) >= 0.25 {
            continue;
        }

        let cluster_key = format!("consolidation_va::{mount_root}::{alb_norm}");
        if decisions.contains(&cluster_key) {
            continue;
        }

        let display_album = strip_codec_badge(&group_tracks[0].album_title);
        let safe_album = sanitize_path_component(&display_album);
        let dj_mix_artist = extract_dj_mix_artist(&display_album);
        let default_va_artist = dj_mix_artist
            .clone()
            .unwrap_or_else(|| "Various Artists".to_string());
        let target_dir_pb = Path::new(&mount_root)
            .join(sanitize_path_component(&default_va_artist))
            .join(&safe_album);

        let mut operations = Vec::new();
        let mut planned_targets: HashSet<PathBuf> = HashSet::new();
        for t in &group_tracks {
            let p = Path::new(&t.path);
            let fname = p
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            let mut dst = target_dir_pb.join(&fname);
            if dst != p && (planned_targets.contains(&dst) || dst.exists()) {
                let stem = Path::new(&fname)
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| "track".to_string());
                let ext = p
                    .extension()
                    .map(|e| e.to_string_lossy().to_string())
                    .unwrap_or_else(|| "mp3".to_string());
                for n in 2..=999usize {
                    let cand = target_dir_pb.join(format!("{stem} ({n}).{ext}"));
                    if !planned_targets.contains(&cand) && !cand.exists() {
                        dst = cand;
                        break;
                    }
                }
            }
            planned_targets.insert(dst.clone());
            let dst_str = dst.to_string_lossy().to_string();
            let cur_aa = t.album_artist.as_deref().unwrap_or("");
            let needs_aa = !cur_aa.eq_ignore_ascii_case(&default_va_artist);
            if dst_str == t.path && !needs_aa {
                continue;
            }
            let mut tag_diffs = Vec::new();
            if needs_aa {
                tag_diffs.push(TagFieldDiff {
                    field: "Album Artist".to_string(),
                    old_value: cur_aa.to_string(),
                    new_value: default_va_artist.clone(),
                });
            }
            operations.push(StagedOperationInput {
                kind: OperationKind::MoveRename,
                mount_root: mount_root.clone(),
                old_path: t.path.clone(),
                new_path: if dst_str != t.path {
                    Some(dst_str)
                } else {
                    None
                },
                tag_patch: if needs_aa {
                    Some(crate::tagging::TagPatch {
                        album_artist: Some(default_va_artist.clone()),
                        album: Some(display_album.clone()),
                        ..Default::default()
                    })
                } else {
                    None
                },
                tag_diffs,
                old_art_summary: None,
                new_art_summary: None,
                signals: vec![if let Some(ref dj) = dj_mix_artist {
                    format!(
                        "DJ Mix by '{}' (scattered across {} track artists)",
                        dj,
                        distinct_artists.len()
                    )
                } else {
                    format!(
                        "Scattered across {} artists / {} folders",
                        distinct_artists.len(),
                        by_dir.len()
                    )
                }],
            });
        }

        if operations.is_empty() {
            continue;
        }

        // For DJ Mix albums (e.g. "Club Mix (disc 1) (Mixed by DJ Example)"), the primary
        // target is `/<DJ Name>/<Album>/` with `Album Artist = <DJ Name>`!
        if let Some(dj_name) = dj_mix_artist {
            let mut source_dirs: Vec<String> = by_dir.keys().cloned().collect();
            source_dirs.sort();
            for d in &source_dirs {
                claimed_dirs.insert(d.clone());
            }
            let id = blake3::hash(cluster_key.as_bytes()).to_hex()[..16].to_string();
            report.split_releases.push(SplitReleaseGroup {
                id,
                cluster_key,
                mount_root,
                artist: format!("{dj_name} (DJ Mix · {} artists)", distinct_artists.len()),
                album_title: display_album,
                target_dir: target_dir_pb.to_string_lossy().to_string(),
                badge: format!("DJ Mix Album ({dj_name})"),
                source_dirs,
                track_count: operations.len(),
                is_steam_managed: false,
                operations,
                ost_target_dir: None,
                ost_operations: Vec::new(),
                top_level_target_dir: None,
                top_level_operations: Vec::new(),
            });
            continue;
        }

        // Also build:
        // 1) A top-level `/<Album>/` container target (OST itself as the top-level directory, not artist!),
        //    setting Album Artist to the OST name so Apple Music / Imp / VLC keep it unified, and
        // 2) An explicit `/Soundtracks/<Album>/` collection target.
        let top_level_dir_pb = Path::new(&mount_root).join(&safe_album);
        let top_level_target_dir = top_level_dir_pb.to_string_lossy().to_string();
        let top_level_operations: Vec<StagedOperationInput> = operations
            .iter()
            .map(|op| {
                let mut cloned = op.clone();
                if let Some(ref np) = op.new_path {
                    if let Some(fname) = Path::new(np).file_name() {
                        cloned.new_path =
                            Some(top_level_dir_pb.join(fname).to_string_lossy().to_string());
                    }
                }
                if let Some(ref mut patch) = cloned.tag_patch {
                    patch.album_artist = Some(display_album.clone());
                }
                for td in &mut cloned.tag_diffs {
                    if td.field == "Album Artist" {
                        td.new_value = display_album.clone();
                    }
                }
                cloned
            })
            .collect();

        let ost_dir_pb = Path::new(&mount_root).join("Soundtracks").join(&safe_album);
        let ost_target_dir = ost_dir_pb.to_string_lossy().to_string();
        let ost_operations: Vec<StagedOperationInput> = operations
            .iter()
            .map(|op| {
                let mut cloned = op.clone();
                if let Some(ref np) = op.new_path {
                    if let Some(fname) = Path::new(np).file_name() {
                        cloned.new_path =
                            Some(ost_dir_pb.join(fname).to_string_lossy().to_string());
                    }
                }
                cloned
            })
            .collect();

        let mut source_dirs: Vec<String> = by_dir.keys().cloned().collect();
        source_dirs.sort();
        for d in &source_dirs {
            claimed_dirs.insert(d.clone());
        }
        let id = blake3::hash(cluster_key.as_bytes()).to_hex()[..16].to_string();
        report.split_releases.push(SplitReleaseGroup {
            id,
            cluster_key,
            mount_root,
            artist: format!("OST / Compilation ({} artists)", distinct_artists.len()),
            album_title: display_album,
            target_dir: top_level_target_dir.clone(),
            badge: "Scattered Soundtrack / Compilation".to_string(),
            source_dirs,
            track_count: operations.len(),
            is_steam_managed: false,
            operations,
            ost_target_dir: Some(ost_target_dir),
            ost_operations,
            top_level_target_dir: Some(top_level_target_dir),
            top_level_operations,
        });
    }

    // Pass C: Shared-Artwork + Fuzzy-Title Split Detector
    // Catches 1-2 char album typos, punctuation differences, and stray guest-artist folders
    // sharing the same embedded cover art and non-overlapping track slots.
    #[derive(Clone)]
    struct DirCandidate<'a> {
        dir_path: String,
        norm_album: String,
        dominant_album: String,
        dominant_album_artist: String,
        tracks: Vec<&'a LocalTrackRecord>,
    }

    let mut tracks_by_mount_dir: HashMap<(String, String), Vec<&LocalTrackRecord>> = HashMap::new();
    for t in tracks {
        if t.mount_root.trim().is_empty() || t.path.trim().is_empty() {
            continue;
        }
        let mount_kind = mount_kinds
            .get(&t.mount_root)
            .map(|s| s.as_str())
            .unwrap_or("user_custom");
        if is_steam_managed_mount(mount_kind, &t.mount_root) {
            continue;
        }
        let raw_parent = Path::new(&t.path)
            .parent()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        let parent: String = raw_parent.nfc().collect();
        if parent.is_empty() {
            continue;
        }
        tracks_by_mount_dir
            .entry((t.mount_root.clone(), parent))
            .or_default()
            .push(t);
    }

    let mut art_memo: HashMap<String, String> = HashMap::new();
    let mut by_mount_art: HashMap<(String, String), Vec<DirCandidate<'_>>> = HashMap::new();

    for ((mount_root, dir_path), dir_tracks) in tracks_by_mount_dir {
        if claimed_dirs.contains(&dir_path) {
            continue;
        }
        let is_codec_leaf = Path::new(&dir_path)
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(is_codec_subfolder_name)
            .is_some();
        if is_codec_leaf {
            continue;
        }

        let mut alb_counts: HashMap<&str, usize> = HashMap::new();
        let mut aa_counts: HashMap<String, usize> = HashMap::new();
        let mut art_counts: HashMap<String, usize> = HashMap::new();
        for t in &dir_tracks {
            let trimmed_alb = t.album_title.trim();
            if !trimmed_alb.is_empty() {
                *alb_counts.entry(trimmed_alb).or_insert(0) += 1;
            }
            let eff = t.effective_artist();
            if !eff.trim().is_empty() {
                *aa_counts.entry(eff).or_insert(0) += 1;
            }
            let raw_h = t
                .art_hash
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .or_else(|| crate::imp_bridge::extract_art_hash_from_url(t.art_url.as_deref()));
            if let Some(rh) = raw_h {
                let ch = crate::tagging::canonicalize_cached_art_hash(&rh, &mut art_memo);
                if !ch.is_empty() {
                    *art_counts.entry(ch).or_insert(0) += 1;
                }
            }
        }

        let Some((dom_alb, _)) = alb_counts
            .into_iter()
            .max_by(|(a, ac), (b, bc)| ac.cmp(bc).then_with(|| b.cmp(a)))
        else {
            continue;
        };
        let norm_album = normalize_album_key(dom_alb);
        if is_generic_skip_album_key(&norm_album) {
            continue;
        }
        let Some((canon_art_hash, _)) = art_counts
            .into_iter()
            .max_by(|(a, ac), (b, bc)| ac.cmp(bc).then_with(|| b.cmp(a)))
        else {
            continue;
        };
        let dominant_album_artist = aa_counts
            .into_iter()
            .max_by(|(a, ac), (b, bc)| ac.cmp(bc).then_with(|| b.cmp(a)))
            .map(|(a, _)| a)
            .unwrap_or_else(|| "Unknown Artist".to_string());

        by_mount_art
            .entry((mount_root, canon_art_hash))
            .or_default()
            .push(DirCandidate {
                dir_path,
                norm_album,
                dominant_album: strip_codec_badge(dom_alb),
                dominant_album_artist,
                tracks: dir_tracks,
            });
    }

    for ((mount_root, canon_art_hash), mut dirs) in by_mount_art {
        // Require 2..=7 directories sharing the art hash (skip generic covers shared by >= 8 dirs)
        if dirs.len() < 2 || dirs.len() >= 8 {
            continue;
        }
        dirs.sort_by(|a, b| a.dir_path.cmp(&b.dir_path));

        let n = dirs.len();
        let mut visited = vec![false; n];
        for start in 0..n {
            if visited[start] {
                continue;
            }
            visited[start] = true;
            let mut queue = vec![start];
            let mut comp_indices = Vec::new();
            while let Some(u) = queue.pop() {
                comp_indices.push(u);
                for v in 0..n {
                    if !visited[v] && are_fuzzy_same_album(&dirs[u].norm_album, &dirs[v].norm_album) {
                        visited[v] = true;
                        queue.push(v);
                    }
                }
            }
            if comp_indices.len() < 2 {
                continue;
            }

            let mut comp_by_dir: HashMap<String, Vec<&LocalTrackRecord>> = HashMap::new();
            for &idx in &comp_indices {
                comp_by_dir.insert(dirs[idx].dir_path.clone(), dirs[idx].tracks.clone());
            }

            if compute_folder_overlap_ratio(&comp_by_dir) >= 0.25
                || compute_track_number_overlap_ratio(&comp_by_dir) >= 0.25
            {
                continue;
            }

            let winner_idx = *comp_indices
                .iter()
                .max_by(|&&ia, &&ib| {
                    dirs[ia]
                        .tracks
                        .len()
                        .cmp(&dirs[ib].tracks.len())
                        .then_with(|| dirs[ia].dominant_album.len().cmp(&dirs[ib].dominant_album.len()))
                        .then_with(|| dirs[ib].dir_path.cmp(&dirs[ia].dir_path))
                })
                .unwrap();

            let winning_dir = dirs[winner_idx].dir_path.clone();
            let winning_album = dirs[winner_idx].dominant_album.clone();
            let winning_album_artist = dirs[winner_idx].dominant_album_artist.clone();

            let cluster_key = format!(
                "consolidation_fuzzy_art::{mount_root}::{canon_art_hash}::{}",
                normalize_album_key(&winning_album)
            );
            if decisions.contains(&cluster_key) {
                continue;
            }

            let mut operations = Vec::new();
            let mut planned_targets: HashSet<PathBuf> = HashSet::new();
            let mut all_comp_tracks: Vec<&LocalTrackRecord> = comp_indices
                .iter()
                .flat_map(|&idx| dirs[idx].tracks.iter().copied())
                .collect();
            all_comp_tracks.sort_by(|a, b| a.path.cmp(&b.path));

            for t in all_comp_tracks {
                let p = Path::new(&t.path);
                let cur_dir: String = p
                    .parent()
                    .map(|d| d.to_string_lossy().nfc().collect())
                    .unwrap_or_default();
                let fname = p
                    .file_name()
                    .map(|nm| nm.to_string_lossy().to_string())
                    .unwrap_or_default();
                let mut dst = Path::new(&winning_dir).join(&fname);
                if cur_dir != winning_dir {
                    if planned_targets.contains(&dst) || dst.exists() {
                        let stem = Path::new(&fname)
                            .file_stem()
                            .map(|s| s.to_string_lossy().to_string())
                            .unwrap_or_else(|| "track".to_string());
                        let ext = p
                            .extension()
                            .map(|e| e.to_string_lossy().to_string())
                            .unwrap_or_else(|| "mp3".to_string());
                        for num in 2..=999usize {
                            let cand = Path::new(&winning_dir).join(format!("{stem} ({num}).{ext}"));
                            if !planned_targets.contains(&cand) && !cand.exists() {
                                dst = cand;
                                break;
                            }
                        }
                    }
                    planned_targets.insert(dst.clone());
                }
                let dst_str = dst.to_string_lossy().to_string();
                let needs_album_fix = t.album_title != winning_album;
                let cur_aa = t.album_artist.as_deref().unwrap_or("");
                let needs_aa_fix = cur_aa != winning_album_artist;
                if dst_str == t.path && !needs_album_fix && !needs_aa_fix {
                    continue;
                }

                let mut tag_diffs = Vec::new();
                if needs_album_fix {
                    tag_diffs.push(TagFieldDiff {
                        field: "Album".to_string(),
                        old_value: t.album_title.clone(),
                        new_value: winning_album.clone(),
                    });
                }
                if needs_aa_fix {
                    tag_diffs.push(TagFieldDiff {
                        field: "Album Artist".to_string(),
                        old_value: cur_aa.to_string(),
                        new_value: winning_album_artist.clone(),
                    });
                }

                let tag_patch = if needs_album_fix || needs_aa_fix {
                    Some(crate::tagging::TagPatch {
                        album: needs_album_fix.then(|| winning_album.clone()),
                        album_artist: needs_aa_fix.then(|| winning_album_artist.clone()),
                        ..Default::default()
                    })
                } else {
                    None
                };

                operations.push(StagedOperationInput {
                    kind: OperationKind::MoveRename,
                    mount_root: mount_root.clone(),
                    old_path: t.path.clone(),
                    new_path: (dst_str != t.path).then_some(dst_str),
                    tag_patch,
                    tag_diffs,
                    old_art_summary: None,
                    new_art_summary: None,
                    signals: vec![
                        "Shared embedded artwork + fuzzy album match + non-overlapping tracks"
                            .to_string(),
                    ],
                });
            }

            if operations.is_empty() {
                continue;
            }

            let mut source_dirs: Vec<String> = comp_indices
                .iter()
                .map(|&idx| dirs[idx].dir_path.clone())
                .collect();
            source_dirs.sort();
            for d in &source_dirs {
                claimed_dirs.insert(d.clone());
            }
            let id = blake3::hash(cluster_key.as_bytes()).to_hex()[..16].to_string();
            report.split_releases.push(SplitReleaseGroup {
                id,
                cluster_key,
                mount_root: mount_root.clone(),
                artist: winning_album_artist,
                album_title: winning_album,
                target_dir: winning_dir,
                badge: "Shared-Art Split / Typo Merge".to_string(),
                source_dirs,
                track_count: operations.len(),
                is_steam_managed: false,
                operations,
                ost_target_dir: None,
                ost_operations: Vec::new(),
                top_level_target_dir: None,
                top_level_operations: Vec::new(),
            });
        }
    }

    report
        .split_releases
        .sort_by_key(|s| std::cmp::Reverse(s.track_count));
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_t(mount: &str, rel: &str, title: &str, tn: u32, codec: &str) -> LocalTrackRecord {
        let full = format!("{mount}/{rel}");
        LocalTrackRecord {
            uri: format!("file://{full}"),
            path: full,
            mount_root: mount.to_string(),
            album_id: None,
            title: title.to_string(),
            artists_json: r#"["Composer"]"#.to_string(),
            album_title: "Game OST".to_string(),
            album_artist: Some("Composer".to_string()),
            release_year: Some(2023),
            track_number: Some(tn),
            disc_number: Some(1),
            duration_ms: 120_000,
            art_url: None,
            art_hash: None,
            codec: codec.to_string(),
            file_mtime: None,
            file_size: Some(10_000_000),
            source_origin: "imp_snapshot".to_string(),
        }
    }

    #[test]
    fn steam_ost_flac_and_mp3_twins_are_never_smushed() {
        let m = "/Users/player/Steam/steamapps/music";
        let tracks = vec![
            mk_t(m, "Game OST/FLAC/01 Intro.flac", "Intro", 1, "flac"),
            mk_t(m, "Game OST/FLAC/02 Boss.flac", "Boss", 2, "flac"),
            mk_t(m, "Game OST/MP3/01 Intro.mp3", "Intro", 1, "mp3"),
            mk_t(m, "Game OST/MP3/02 Boss.mp3", "Boss", 2, "mp3"),
        ];
        let mut kinds = HashMap::new();
        kinds.insert(m.to_string(), "steam_vdf".to_string());

        let rep = scan_consolidation(&tracks, &HashSet::new(), &kinds);
        assert!(rep.split_releases.is_empty(), "Must NEVER smush overlapping FLAC+MP3 twins");
        assert_eq!(rep.format_variants.len(), 1);
        assert!(rep.format_variants[0].is_steam_managed);
        assert!(rep.format_variants[0].separate_format_operations.is_empty());
    }

    #[test]
    fn complementary_mixed_codec_split_offers_safe_merge() {
        let m = "/Volumes/MusicLibrary";
        let tracks = vec![
            mk_t(m, "Composer/Game OST/01 Intro.flac", "Intro", 1, "flac"),
            mk_t(m, "Composer/Game OST/02 Field.flac", "Field", 2, "flac"),
            mk_t(m, "Composer/Game OST (bonus)/03 Credits.mp3", "Credits", 3, "mp3"),
        ];
        let rep = scan_consolidation(&tracks, &HashSet::new(), &HashMap::new());
        assert!(rep.format_variants.is_empty());
        assert_eq!(rep.split_releases.len(), 1);
        assert_eq!(rep.split_releases[0].badge, "Mixed Codec Merge");
    }

    fn mk_custom(
        mount: &str,
        rel: &str,
        artist: &str,
        album_artist: &str,
        album: &str,
        tn: u32,
        art_hash: Option<&str>,
    ) -> LocalTrackRecord {
        let full = format!("{mount}/{rel}");
        LocalTrackRecord {
            uri: format!("file://{full}"),
            path: full,
            mount_root: mount.to_string(),
            album_id: None,
            title: format!("Track {tn}"),
            artists_json: serde_json::to_string(&vec![artist]).unwrap(),
            album_title: album.to_string(),
            album_artist: Some(album_artist.to_string()),
            release_year: Some(2011),
            track_number: Some(tn),
            disc_number: Some(1),
            duration_ms: 150_000,
            art_url: None,
            art_hash: art_hash.map(|s| s.to_string()),
            codec: "mp3".to_string(),
            file_mtime: None,
            file_size: Some(5_000_000),
            source_origin: "direct_scan".to_string(),
        }
    }

    #[test]
    fn shared_art_fuzzy_split_merges_typo_and_guest_artist_tracks() {
        let m = "/Volumes/MusicLibrary";
        let cover = Some("abc1234567890def");
        let tracks = vec![
            mk_custom(m, "Composer Alpha/Orbital Drift 2/01 Intro.mp3", "Composer Alpha", "Composer Alpha", "Orbital Drift 2", 1, cover),
            mk_custom(m, "Composer Alpha/Orbital Drift 2/02 Main.mp3", "Composer Alpha", "Composer Alpha", "Orbital Drift 2", 2, cover),
            mk_custom(m, "Composer Alpha/Orbital Drift 2/03 Outro.mp3", "Composer Alpha", "Composer Alpha", "Orbital Drift 2", 3, cover),
            mk_custom(m, "Composer Alpha/Orbital Drif 2/08 Bonus.mp3", "Composer Alpha", "Composer Alpha", "Orbital Drif 2", 8, cover),
            mk_custom(m, "Guest Beta/Orbital Drif 2/25 Remix.mp3", "Guest Beta", "Guest Beta", "Orbital Drif 2", 25, cover),
        ];

        let rep = scan_consolidation(&tracks, &HashSet::new(), &HashMap::new());
        assert_eq!(rep.split_releases.len(), 1);
        let grp = &rep.split_releases[0];
        assert_eq!(grp.badge, "Shared-Art Split / Typo Merge");
        assert_eq!(grp.album_title, "Orbital Drift 2");
        assert_eq!(grp.artist, "Composer Alpha");
        assert_eq!(grp.track_count, 2);
        for op in &grp.operations {
            assert!(op.new_path.as_deref().unwrap().starts_with("/Volumes/MusicLibrary/Composer Alpha/Orbital Drift 2/"));
            let patch = op.tag_patch.as_ref().unwrap();
            assert_eq!(patch.album.as_deref(), Some("Orbital Drift 2"));
            assert!(patch.artist.is_none(), "Must preserve per-track Artist");
            assert!(patch.composer.is_none(), "Must preserve per-track Composer");
        }
    }

    #[test]
    fn shared_art_fuzzy_split_does_not_merge_numbered_sequels_or_overlapping_twins() {
        let m = "/Volumes/MusicLibrary";
        let cover = Some("deadbeef12345678");
        let sequel_tracks = vec![
            mk_custom(m, "Artist/Orbital Drift 1/01 Track.mp3", "Artist", "Artist", "Orbital Drift 1", 1, cover),
            mk_custom(m, "Artist/Orbital Drift 2/02 Track.mp3", "Artist", "Artist", "Orbital Drift 2", 2, cover),
        ];
        let rep_seq = scan_consolidation(&sequel_tracks, &HashSet::new(), &HashMap::new());
        assert!(rep_seq.split_releases.is_empty(), "Numbered sequels must never merge");

        let overlapping_tracks = vec![
            mk_custom(m, "Artist/Orbital Drift 2/01 Intro.mp3", "Artist", "Artist", "Orbital Drift 2", 1, cover),
            mk_custom(m, "Artist/Orbital Drif 2/01 Intro.mp3", "Artist", "Artist", "Orbital Drif 2", 1, cover),
        ];
        let rep_overlap = scan_consolidation(&overlapping_tracks, &HashSet::new(), &HashMap::new());
        assert!(rep_overlap.split_releases.is_empty(), "Overlapping tracks must never merge");
    }
}
