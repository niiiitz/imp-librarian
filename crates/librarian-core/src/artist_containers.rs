use crate::db::LocalTrackRecord;
use crate::mount_monitor::is_steam_managed_mount;
use crate::sanitize_path_component;
use crate::staging::{OperationKind, StagedOperationInput, TagFieldDiff};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceFolderSummary {
    pub folder_path: String,
    pub display_name: String,
    pub track_count: usize,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PathDiffPreview {
    pub uri: String,
    pub old_path: String,
    pub new_path: String,
    pub old_album_artist: Option<String>,
    pub new_album_artist: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArtistRebuildProposal {
    pub id: String,
    pub cluster_key: String,
    pub mount_root: String,
    pub canonical_artist: String,
    pub target_artist_dir: String,
    pub source_folders: Vec<SourceFolderSummary>,
    pub track_count: usize,
    pub reasons: Vec<String>,
    pub sample_diffs: Vec<PathDiffPreview>,
    pub all_operations: Vec<StagedOperationInput>,
    pub is_steam_managed: bool,
}

/// Extracts `(primary_prefix, collaborator_suffix)` around collaboration separators (` _ `, ` / `, ` feat. `, ` vs. `).
fn extract_collab_parts(raw: &str) -> Option<(String, String)> {
    let trimmed = raw.trim().trim_matches('"').trim_matches('_').trim();
    for sep in [
        " _ ",
        " / ",
        " feat. ",
        " feat ",
        " ft. ",
        " ft ",
        " featuring ",
        " vs. ",
        " vs ",
    ] {
        if let Some(idx) = trimmed.to_ascii_lowercase().find(sep) {
            let prefix = trimmed[..idx].trim();
            let suffix = trimmed[idx + sep.len()..].trim();
            if prefix.len() >= 2 && suffix.len() >= 2 {
                return Some((prefix.to_string(), suffix.to_string()));
            }
        }
    }
    None
}

fn extract_primary_collab_prefix(raw: &str) -> Option<String> {
    extract_collab_parts(raw).map(|(p, _)| p)
}

/// Canonicalizes an artist name for split-folder matching:
/// - folds accents/diacritics, lowercases
/// - flips `"Band, The"` -> `"band"` and strips leading `"the "`
/// - strips `feat.` / `ft.` / `featuring` suffixes
/// - normalizes `&` -> `and` and strips punctuation
pub fn canonicalize_artist_key(raw: &str) -> String {
    let mut s = fold_latin_accents(raw.trim().trim_matches('"').trim_matches('_').trim())
        .to_ascii_lowercase();

    // Strip featured artist suffixes so "Artist A feat. Guest" matches "Artist A"
    for marker in [" feat. ", " feat ", " ft. ", " ft ", " featuring ", " (feat", " [feat"] {
        if let Some(idx) = s.find(marker) {
            if idx > 1 {
                s = s[..idx].trim().to_string();
            }
        }
    }

    if let Some(base) = s.strip_suffix(", the") {
        s = base.trim().to_string();
    } else if let Some(base) = s.strip_prefix("the ") {
        if base.trim().len() >= 2 {
            s = base.trim().to_string();
        }
    }

    s = s.replace('&', " and ");
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .collect::<String>()
}

fn fold_latin_accents(input: &str) -> String {
    input
        .chars()
        .map(|c| match c {
            'á' | 'à' | 'â' | 'ä' | 'ã' | 'å' | 'ā' => 'a',
            'Á' | 'À' | 'Â' | 'Ä' | 'Ã' | 'Å' | 'Ā' => 'A',
            'é' | 'è' | 'ê' | 'ë' | 'ē' => 'e',
            'É' | 'È' | 'Ê' | 'Ë' | 'Ē' => 'E',
            'í' | 'ì' | 'î' | 'ï' | 'ī' => 'i',
            'Í' | 'Ì' | 'Î' | 'Ï' | 'Ī' => 'I',
            'ó' | 'ò' | 'ô' | 'ö' | 'õ' | 'ø' | 'ō' => 'o',
            'Ó' | 'Ò' | 'Ô' | 'Ö' | 'Õ' | 'Ø' | 'Ō' => 'O',
            'ú' | 'ù' | 'û' | 'ü' | 'ū' => 'u',
            'Ú' | 'Ù' | 'Û' | 'Ü' | 'Ū' => 'U',
            'ñ' => 'n',
            'Ñ' => 'N',
            'ç' => 'c',
            'Ç' => 'C',
            'ý' | 'ÿ' => 'y',
            'Ÿ' => 'Y',
            other => other,
        })
        .collect()
}

fn is_generic_container_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "" | "unknown"
            | "unknown artist"
            | "various"
            | "various artists"
            | "va"
            | "compilations"
            | "unsorted"
            | "downloads"
            | "music"
    )
}

fn score_artist_display_name(raw: &str, count: usize) -> i64 {
    let trimmed = raw.trim();
    if trimmed.is_empty() || is_generic_container_name(trimmed) {
        return -10_000;
    }
    let mut score = (count as i64) * 10;
    // Prefer "The Band" over "Band, The" or all-lowercase
    if trimmed.ends_with(", The") || trimmed.ends_with(", the") {
        score -= 15;
    }
    if trimmed.chars().any(|c| c.is_ascii_uppercase()) {
        score += 5;
    }
    if !trimmed.to_ascii_lowercase().contains("feat") {
        score += 12;
    }
    score
}

/// Scans cached tracks for misplaced or split artist container folders.
/// Operates purely on `librarian.db` rows (zero SMB I/O).
pub fn scan_artist_containers(
    tracks: &[LocalTrackRecord],
    decisions: &HashSet<String>,
    mount_kinds: &HashMap<String, String>,
) -> Vec<ArtistRebuildProposal> {
    // Group by mount_root
    let mut by_mount: HashMap<&str, Vec<&LocalTrackRecord>> = HashMap::new();
    for t in tracks {
        if t.mount_root.trim().is_empty() {
            continue;
        }
        by_mount.entry(t.mount_root.as_str()).or_default().push(t);
    }

    let mut proposals = Vec::new();

    for (mount_root, mount_tracks) in by_mount {
        let mount_kind = mount_kinds
            .get(mount_root)
            .map(|s| s.as_str())
            .unwrap_or("user_custom");
        let is_steam = is_steam_managed_mount(mount_kind, mount_root);
        if is_steam {
            // Keep Steam OST containers read-only in this scanner.
            continue;
        }
        let mount_path = Path::new(mount_root);

        // Map top-level container folders and inspect each track's true canonical artist.
        // Group tracks by (canonical_artist_key) when at least one track sits in a split/misplaced container.
        struct TrackPlacement<'a> {
            track: &'a LocalTrackRecord,
            top_folder_name: String,
            top_folder_path: PathBuf,
            album_dir_rel: PathBuf,
            canonical_key: String,
            display_artist: String,
            reason: Option<String>,
        }

        let mut placements: Vec<TrackPlacement<'_>> = Vec::new();
        let mut container_key_counts: HashMap<String, HashSet<String>> = HashMap::new();

        // Pre-index:
        // 1) All top-level artist folder keys that do NOT contain collaboration separators
        // 2) Owned album counts per `(base_artist_key, album_key)` so if a collaboration folder
        //    has an album where the collaborator already owns tracks of that album on disk
        //    (while the first artist owns 0), we route it to the album owner!
        // 3) Distinct top-level artist folders per `album_key` so multi-artist OSTs scattered across
        //    >= 4 artist folders are handled as whole OST collections in Consolidation rather than
        //    piecemeal 1-track Artist Container moves!
        let mut base_folder_keys: HashMap<String, String> = HashMap::new();
        let mut base_artist_album_counts: HashMap<(String, String), usize> = HashMap::new();
        let mut album_distinct_top_folders: HashMap<String, HashSet<String>> = HashMap::new();

        for t in &mount_tracks {
            if let Ok(rel) = Path::new(&t.path).strip_prefix(mount_path) {
                if let Some(first) = rel.components().next() {
                    let top_name = first.as_os_str().to_string_lossy().to_string();
                    let alb_key = crate::consolidation::normalize_album_key(&t.album_title);
                    if !alb_key.is_empty()
                        && !matches!(
                            alb_key.as_str(),
                            "unknown" | "unknownalbum" | "greatesthits" | "bestof"
                        )
                    {
                        album_distinct_top_folders
                            .entry(alb_key.clone())
                            .or_default()
                            .insert(canonicalize_artist_key(&top_name));
                    }
                    if !is_generic_container_name(&top_name)
                        && extract_primary_collab_prefix(&top_name).is_none()
                    {
                        let k = canonicalize_artist_key(&top_name);
                        if !k.is_empty() {
                            base_folder_keys.entry(k.clone()).or_insert_with(|| {
                                top_name.trim_matches('_').trim_matches('"').to_string()
                            });
                            if !alb_key.is_empty() {
                                *base_artist_album_counts.entry((k, alb_key)).or_insert(0) += 1;
                            }
                        }
                    }
                }
            }
        }

        for t in mount_tracks {
            let p = Path::new(&t.path);
            let Ok(rel) = p.strip_prefix(mount_path) else {
                continue;
            };
            let comps: Vec<String> = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().to_string())
                .collect();
            if comps.len() < 2 {
                // File directly at mount root (no artist container!)
                let disp = t.effective_artist();
                let key = canonicalize_artist_key(&disp);
                if key.is_empty() || is_generic_container_name(&disp) {
                    continue;
                }
                let alb_rel = PathBuf::from(sanitize_path_component(if t.album_title.trim().is_empty() {
                    "Unknown Album"
                } else {
                    &t.album_title
                }));
                placements.push(TrackPlacement {
                    track: t,
                    top_folder_name: "<root>".to_string(),
                    top_folder_path: mount_path.to_path_buf(),
                    album_dir_rel: alb_rel,
                    canonical_key: key,
                    display_artist: disp,
                    reason: Some("Loose file at mount root".to_string()),
                });
                continue;
            }

            let top_name = comps[0].clone();
            let top_path = mount_path.join(&top_name);
            let top_key = canonicalize_artist_key(&top_name);
            let disp_artist = t.effective_artist();
            let tag_key = canonicalize_artist_key(&disp_artist);

            // Detect flat "Artist - Album" top-level folder
            if let Some((left_artist, right_album)) = top_name.split_once(" - ") {
                let left_key = canonicalize_artist_key(left_artist);
                if !left_key.is_empty() && left_key == tag_key && comps.len() == 2 {
                    let alb_rel = PathBuf::from(sanitize_path_component(right_album));
                    container_key_counts
                        .entry(left_key.clone())
                        .or_default()
                        .insert(top_name.clone());
                    placements.push(TrackPlacement {
                        track: t,
                        top_folder_name: top_name,
                        top_folder_path: top_path,
                        album_dir_rel: alb_rel,
                        canonical_key: left_key,
                        display_artist: disp_artist,
                        reason: Some("Flat 'Artist - Album' folder".to_string()),
                    });
                    continue;
                }
            }

            // Determine album-relative subpath beneath the top-level container
            let album_rel: PathBuf = if comps.len() >= 3 {
                comps[1..comps.len() - 1].iter().collect()
            } else {
                PathBuf::from(sanitize_path_component(if t.album_title.trim().is_empty() {
                    "Unknown Album"
                } else {
                    &t.album_title
                }))
            };

            // Case 1: Stranded inside Unknown Artist / Various Artists / Unsorted despite non-generic artist tag
            if is_generic_container_name(&top_name) {
                if !tag_key.is_empty() && !is_generic_container_name(&disp_artist) {
                    // Only rescue out of Various Artists if the album folder itself belongs to one artist
                    // (handled cleanly by counting unique artists per album folder below).
                    placements.push(TrackPlacement {
                        track: t,
                        top_folder_name: top_name.clone(),
                        top_folder_path: top_path,
                        album_dir_rel: album_rel,
                        canonical_key: tag_key.clone(),
                        display_artist: disp_artist,
                        reason: Some(format!("Misplaced in '{}'", top_name)),
                    });
                }
                continue;
            }

            // Case 2: Normal artist folder (check for splits / feat. leaks /collab ` _ ` splits / quote wrappers)
            let alb_key = crate::consolidation::normalize_album_key(&t.album_title);
            let is_scattered_multi_artist_ost = !alb_key.is_empty()
                && album_distinct_top_folders
                    .get(&alb_key)
                    .map(|s| s.len() >= 4)
                    .unwrap_or(false);

            let collab_prefix_match = if is_scattered_multi_artist_ost {
                // Do not propose 1-off artist container moves for tracks that belong to a large
                // multi-artist OST across many artist folders; let Consolidation
                // group the entire OST into one soundtrack folder instead!
                None
            } else {
                extract_collab_parts(&top_name)
                    .or_else(|| extract_collab_parts(&disp_artist))
                    .and_then(|(pref, suff)| {
                        let pk = canonicalize_artist_key(&pref);
                        let sk = canonicalize_artist_key(&suff);
                        let p_owned = base_artist_album_counts
                            .get(&(pk.clone(), alb_key.clone()))
                            .copied()
                            .unwrap_or(0);
                        let s_owned = base_artist_album_counts
                            .get(&(sk.clone(), alb_key.clone()))
                            .copied()
                            .unwrap_or(0);
                        // If the secondary/collaborator artist already owns this album on disk,
                        // route to the album owner!
                        if s_owned > p_owned {
                            if let Some(canonical_name) = base_folder_keys.get(&sk) {
                                return Some((sk, canonical_name.clone()));
                            }
                        }
                        base_folder_keys
                            .get(&pk)
                            .map(|canonical_name| (pk, canonical_name.clone()))
                    })
            };

            let has_wrapping_noise = (top_name.starts_with('_') && top_name.ends_with('_'))
                || (disp_artist.starts_with('"') && disp_artist.ends_with('"'));

            let (chosen_key, resolved_display, reason) = if let Some((pk, primary_name)) =
                collab_prefix_match
            {
                (
                    pk,
                    primary_name.clone(),
                    Some(format!(
                        "Collaboration folder '{}' → primary artist '{}'",
                        top_name, primary_name
                    )),
                )
            } else if !tag_key.is_empty()
                && !is_generic_container_name(&disp_artist)
                && tag_key != top_key
                && top_name.to_ascii_lowercase().contains("feat")
            {
                (
                    tag_key.clone(),
                    disp_artist.clone(),
                    Some("Featured-artist container split".to_string()),
                )
            } else if has_wrapping_noise {
                let clean_disp = disp_artist
                    .trim()
                    .trim_matches('"')
                    .trim_matches('_')
                    .trim()
                    .to_string();
                (
                    top_key.clone(),
                    clean_disp,
                    Some("Strip wrapping quotes / underscores from artist container".to_string()),
                )
            } else if !top_key.is_empty() {
                (top_key.clone(), disp_artist.clone(), None)
            } else {
                (tag_key.clone(), disp_artist.clone(), None)
            };

            if chosen_key.is_empty() {
                continue;
            }
            container_key_counts
                .entry(chosen_key.clone())
                .or_default()
                .insert(top_name.clone());

            placements.push(TrackPlacement {
                track: t,
                top_folder_name: top_name,
                top_folder_path: top_path,
                album_dir_rel: album_rel,
                canonical_key: chosen_key,
                display_artist: resolved_display,
                reason,
            });
        }

        // Filter out multi-artist compilations inside `Various Artists` so true VA albums stay in `Various Artists`!
        let mut va_album_artists: HashMap<(String, PathBuf), HashSet<String>> = HashMap::new();
        for pl in &placements {
            if pl.top_folder_name.eq_ignore_ascii_case("various artists")
                || pl.top_folder_name.eq_ignore_ascii_case("various")
            {
                va_album_artists
                    .entry((pl.top_folder_name.clone(), pl.album_dir_rel.clone()))
                    .or_default()
                    .insert(pl.canonical_key.clone());
            }
        }

        // Group placements by canonical_key
        let mut by_artist_key: HashMap<String, Vec<TrackPlacement<'_>>> = HashMap::new();
        for pl in placements {
            if (pl.top_folder_name.eq_ignore_ascii_case("various artists")
                || pl.top_folder_name.eq_ignore_ascii_case("various"))
                && va_album_artists
                    .get(&(pl.top_folder_name.clone(), pl.album_dir_rel.clone()))
                    .map(|s| s.len() > 1)
                    .unwrap_or(false)
            {
                // True multi-artist compilation — keep inside Various Artists!
                continue;
            }
            by_artist_key
                .entry(pl.canonical_key.clone())
                .or_default()
                .push(pl);
        }

        for (artist_key, group) in by_artist_key {
            let distinct_containers: HashSet<&str> = group
                .iter()
                .map(|p| p.top_folder_name.as_str())
                .collect();
            let has_explicit_misplacement = group.iter().any(|p| p.reason.is_some());

            if distinct_containers.len() <= 1 && !has_explicit_misplacement {
                continue;
            }

            let cluster_key = format!("artist_container::{mount_root}::{artist_key}");
            if decisions.contains(&cluster_key) {
                continue;
            }

            // Choose winning canonical artist folder name
            let mut folder_counts: HashMap<String, usize> = HashMap::new();
            let mut tag_counts: HashMap<String, usize> = HashMap::new();
            for p in &group {
                if p.reason.is_none() && !is_generic_container_name(&p.top_folder_name) {
                    *folder_counts.entry(p.top_folder_name.clone()).or_insert(0) += 1;
                }
                if !is_generic_container_name(&p.display_artist) {
                    *tag_counts.entry(p.display_artist.clone()).or_insert(0) += 1;
                }
            }

            let canonical_artist = folder_counts
                .into_iter()
                .chain(tag_counts)
                .max_by(|(a_name, a_cnt), (b_name, b_cnt)| {
                    score_artist_display_name(a_name, *a_cnt)
                        .cmp(&score_artist_display_name(b_name, *b_cnt))
                        .then_with(|| b_name.cmp(a_name))
                })
                .map(|(n, _)| n)
                .unwrap_or_else(|| group[0].display_artist.clone());

            let safe_artist_dir = sanitize_path_component(&canonical_artist);
            let target_artist_dir = mount_path.join(&safe_artist_dir);

            let mut source_map: HashMap<String, (String, usize, String)> = HashMap::new();
            let mut all_ops = Vec::new();
            let mut reasons_set: HashSet<String> = HashSet::new();

            for p in &group {
                let file_name = Path::new(&p.track.path)
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| "track.audio".to_string());
                let dst_path = target_artist_dir.join(&p.album_dir_rel).join(&file_name);
                let dst_str = dst_path.to_string_lossy().to_string();

                let needs_tag_update = p
                    .track
                    .album_artist
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or("")
                    != canonical_artist;

                if dst_str == p.track.path && !needs_tag_update {
                    continue;
                }

                let reason = p.reason.clone().unwrap_or_else(|| {
                    if p.top_folder_name != safe_artist_dir {
                        format!(
                            "Split folder '{}' → '{}'",
                            p.top_folder_name, safe_artist_dir
                        )
                    } else {
                        "Align Album Artist metadata".to_string()
                    }
                });
                reasons_set.insert(reason.clone());

                let src_key = p.top_folder_path.to_string_lossy().to_string();
                let entry = source_map.entry(src_key).or_insert((
                    p.top_folder_name.clone(),
                    0usize,
                    reason.clone(),
                ));
                entry.1 += 1;

                let mut tag_diffs = Vec::new();
                if needs_tag_update {
                    tag_diffs.push(TagFieldDiff {
                        field: "Album Artist".to_string(),
                        old_value: p.track.album_artist.clone().unwrap_or_default(),
                        new_value: canonical_artist.clone(),
                    });
                }

                all_ops.push(StagedOperationInput {
                    kind: OperationKind::ArtistContainerRebuild,
                    mount_root: mount_root.to_string(),
                    old_path: p.track.path.clone(),
                    new_path: if dst_str != p.track.path {
                        Some(dst_str)
                    } else {
                        None
                    },
                    tag_patch: if needs_tag_update {
                        Some(crate::tagging::TagPatch {
                            album_artist: Some(canonical_artist.clone()),
                            ..Default::default()
                        })
                    } else {
                        None
                    },
                    tag_diffs,
                    old_art_summary: None,
                    new_art_summary: None,
                    signals: vec![reason],
                });
            }

            if all_ops.is_empty() {
                continue;
            }

            let source_folders: Vec<SourceFolderSummary> = source_map
                .into_iter()
                .map(|(folder_path, (display_name, track_count, reason))| {
                    SourceFolderSummary {
                        folder_path,
                        display_name,
                        track_count,
                        reason,
                    }
                })
                .collect();

            let sample_diffs: Vec<PathDiffPreview> = all_ops
                .iter()
                .take(8)
                .map(|op| PathDiffPreview {
                    uri: format!("file://{}", op.old_path),
                    old_path: op.old_path.clone(),
                    new_path: op.new_path.clone().unwrap_or_else(|| op.old_path.clone()),
                    old_album_artist: op
                        .tag_diffs
                        .first()
                        .map(|d| d.old_value.clone()),
                    new_album_artist: canonical_artist.clone(),
                })
                .collect();

            let id = blake3::hash(cluster_key.as_bytes()).to_hex()[..16].to_string();
            proposals.push(ArtistRebuildProposal {
                id,
                cluster_key,
                mount_root: mount_root.to_string(),
                canonical_artist,
                target_artist_dir: target_artist_dir.to_string_lossy().to_string(),
                source_folders,
                track_count: all_ops.len(),
                reasons: reasons_set.into_iter().collect(),
                sample_diffs,
                all_operations: all_ops,
                is_steam_managed: false,
            });
        }
    }

    proposals.sort_by_key(|p| std::cmp::Reverse(p.track_count));
    proposals
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_track(mount: &str, rel_path: &str, artist: &str, album_artist: Option<&str>, album: &str) -> LocalTrackRecord {
        let full = format!("{mount}/{rel_path}");
        LocalTrackRecord {
            uri: format!("file://{full}"),
            path: full,
            mount_root: mount.to_string(),
            album_id: None,
            title: "Track".to_string(),
            artists_json: serde_json::to_string(&vec![artist]).unwrap(),
            album_title: album.to_string(),
            album_artist: album_artist.map(ToOwned::to_owned),
            release_year: Some(2020),
            track_number: Some(1),
            disc_number: Some(1),
            duration_ms: 180_000,
            art_url: None,
            art_hash: None,
            codec: "flac".to_string(),
            file_mtime: None,
            file_size: None,
            source_origin: "imp_snapshot".to_string(),
        }
    }

    #[test]
    fn detects_split_band_and_unknown_artist_and_preserves_true_va() {
        let m = "/Volumes/MusicLibrary";
        let tracks = vec![
            mk_track(m, "The Band/Studio Album A/01.flac", "The Band", Some("The Band"), "Studio Album A"),
            mk_track(m, "The Band/Studio Album A/02.flac", "The Band", Some("The Band"), "Studio Album A"),
            mk_track(m, "Band, The/Studio Album B/01.flac", "The Band", Some("Band, The"), "Studio Album B"),
            mk_track(m, "Unknown Artist/Studio Album C/01.flac", "The Band", Some("The Band"), "Studio Album C"),
            // True Various Artists compilation should NOT be split out!
            mk_track(m, "Various Artists/Compilation 01/01.flac", "Artist A", Some("Various Artists"), "Compilation 01"),
            mk_track(m, "Various Artists/Compilation 01/02.flac", "Artist B", Some("Various Artists"), "Compilation 01"),
        ];

        let proposals = scan_artist_containers(&tracks, &HashSet::new(), &HashMap::new());
        assert_eq!(proposals.len(), 1);
        let p = &proposals[0];
        assert_eq!(p.canonical_artist, "The Band");
        assert_eq!(p.target_artist_dir, "/Volumes/MusicLibrary/The Band");
        assert!(p.all_operations.iter().any(|op| {
            op.old_path.contains("Band, The/Studio Album B/01.flac")
                && op.new_path.as_deref() == Some("/Volumes/MusicLibrary/The Band/Studio Album B/01.flac")
        }));
        assert!(p.all_operations.iter().any(|op| {
            op.old_path.contains("Unknown Artist/Studio Album C/01.flac")
                && op.new_path.as_deref() == Some("/Volumes/MusicLibrary/The Band/Studio Album C/01.flac")
        }));
    }

    #[test]
    fn detects_feat_leak_and_flat_artist_album_folder() {
        let m = "/Music";
        let tracks = vec![
            mk_track(m, "Synth Duo/Album One/01.flac", "Synth Duo", Some("Synth Duo"), "Album One"),
            mk_track(m, "Synth Duo feat. Guest/Single/01.flac", "Synth Duo", Some("Synth Duo"), "Single"),
            mk_track(m, "Synth Duo - Album Two/01.flac", "Synth Duo", Some("Synth Duo"), "Album Two"),
        ];
        let proposals = scan_artist_containers(&tracks, &HashSet::new(), &HashMap::new());
        assert_eq!(proposals.len(), 1);
        assert_eq!(proposals[0].canonical_artist, "Synth Duo");
        assert_eq!(proposals[0].track_count, 2);
    }

    #[test]
    fn collab_folder_routes_to_album_owner_and_skips_scattered_multi_artist_ost() {
        let m = "/Music";
        let tracks = vec![
            mk_track(m, "Vocalist B/Shared Album/05.mp3", "Vocalist B", Some("Vocalist B"), "Shared Album"),
            mk_track(m, "Vocalist B/Shared Album/06.mp3", "Vocalist B", Some("Vocalist B"), "Shared Album"),
            mk_track(m, "Producer A/Solo Album/03.mp3", "Producer A", Some("Producer A"), "Solo Album"),
            mk_track(m, "Producer A _ Vocalist B/Shared Album/03.mp3", "Producer A / Vocalist B", Some("Producer A / Vocalist B"), "Shared Album"),
            // Scattered multi-artist OST across 4 distinct artist folders
            mk_track(m, "Composer 1/Arcade Soundtrack/01.mp3", "Composer 1", Some("Composer 1"), "Arcade Soundtrack"),
            mk_track(m, "Composer 2/Arcade Soundtrack/02.mp3", "Composer 2", Some("Composer 2"), "Arcade Soundtrack"),
            mk_track(m, "Composer 3/Arcade Soundtrack/03.mp3", "Composer 3", Some("Composer 3"), "Arcade Soundtrack"),
            mk_track(m, "Composer 4 vs Guest/Arcade Soundtrack/04.mp3", "Composer 4 vs Guest", Some("Composer 4 vs Guest"), "Arcade Soundtrack"),
        ];
        let proposals = scan_artist_containers(&tracks, &HashSet::new(), &HashMap::new());
        assert_eq!(proposals.len(), 1);
        assert_eq!(proposals[0].canonical_artist, "Vocalist B");
        assert_eq!(proposals[0].track_count, 1);
    }
}
