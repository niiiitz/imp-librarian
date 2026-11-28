use crate::artist_containers::canonicalize_artist_key;
use crate::consolidation::{extract_dj_mix_artist, normalize_album_key, strip_codec_badge};
use crate::db::LocalTrackRecord;
use crate::mount_monitor::is_steam_managed_mount;
use crate::sanitize_path_component;
use crate::staging::{OperationKind, StagedOperationInput, TagFieldDiff};
use crate::tagging::TagPatch;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollectionTrackDiscrepancy {
    pub path: String,
    pub title: String,
    pub issues: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollectionCoherenceProposal {
    pub id: String,
    pub cluster_key: String,
    pub mount_root: String,
    pub canonical_album: String,
    pub canonical_album_artist: String,
    #[serde(default)]
    pub english_album_hint: Option<String>,
    #[serde(default)]
    pub english_artist_hint: Option<String>,
    pub is_ost_or_compilation: bool,
    pub consensus_year: Option<i32>,
    pub total_tracks: usize,
    pub tracks_needing_update: usize,
    pub missing_album_artist_count: usize,
    pub mismatched_album_artist_count: usize,
    pub missing_year_count: usize,
    pub missing_track_number_count: usize,
    pub missing_disc_number_count: usize,
    pub missing_artwork_count: usize,
    pub has_artwork_donor: bool,
    pub distinct_directories: usize,
    pub summary_line: String,
    pub sample_discrepancies: Vec<CollectionTrackDiscrepancy>,
    /// Tag-only alignment operations (aligns Album Artist, Album Title, Year, Disc/Track #, and copies sibling Artwork).
    pub align_metadata_operations: Vec<StagedOperationInput>,
    /// Full alignment + move into top-level `/<Album>/` OST folder (or `/<Canonical Album Artist>/<Album>/` for single-artist albums).
    pub align_and_consolidate_top_level_operations: Vec<StagedOperationInput>,
    /// Optional English/Romanized alignment + move into `/<English Album>/` (or `/<English Artist>/<English Album>/`).
    #[serde(default)]
    pub align_and_consolidate_english_operations: Vec<StagedOperationInput>,
}

/// Returns `true` if `s` contains any CJK / Japanese Hiragana, Katakana, or Kanji characters.
pub fn has_cjk_or_japanese_chars(s: &str) -> bool {
    s.chars().any(|c| {
        let u = c as u32;
        (0x3040..=0x30FF).contains(&u) // Hiragana & Katakana
            || (0x4E00..=0x9FFF).contains(&u) // CJK Unified Ideographs (Kanji)
            || (0x3400..=0x4DBF).contains(&u) // CJK Extension A
            || (0xFF66..=0xFF9F).contains(&u) // Half-width Katakana
    })
}

/// Translates / normalizes common Japanese soundtrack and compilation suffix terms
/// into English so users can read Japanese soundtrack labels and query MusicBrainz for English release-group titles.
pub fn translate_japanese_music_terms_to_english(raw: &str) -> Option<String> {
    if !has_cjk_or_japanese_chars(raw) {
        return None;
    }
    let mut out = raw.trim().to_string();

    // Generic Japanese soundtrack & compilation terms (longest phrases first)
    let replacements: &[(&str, &str)] = &[
        ("オリジナル・ゲーム・サウンドトラック", "Original Game Soundtrack"),
        ("オリジナル・ゲーム・サントラ", "Original Game Soundtrack"),
        ("オリジナルゲームサントラ", "Original Game Soundtrack"),
        ("オリジナル・サウンドトラック", "Original Soundtrack"),
        ("オリジナルサウンドトラック", "Original Soundtrack"),
        ("サウンド・コレクション", "Sound Collection"),
        ("サウンドコレクション", "Sound Collection"),
        ("サウンドトラック", "Soundtrack"),
        ("サントラ", "OST"),
        ("シングルコレクション", "Single Collection"),
        ("ベスト・アルバム", "Best Album"),
        ("ゲームミュージック", "Game Music"),
    ];

    for (jp, en) in replacements {
        if out.contains(jp) {
            out = out.replace(jp, &format!(" {en} "));
        }
    }

    // Normalize whitespace & full-width spaces
    let cleaned = out
        .replace('　', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");

    if cleaned != raw.trim() {
        Some(cleaned)
    } else {
        None
    }
}

/// Parses `(disc_number, track_number)` from a filename stem like `"2-12 Title"`, `"104 Title"`, or `"07 - Title"`.
pub fn parse_disc_and_track_from_filename(path_str: &str) -> (Option<u32>, Option<u32>) {
    let stem = Path::new(path_str)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .trim();
    if stem.is_empty() {
        return (None, None);
    }

    // Pattern 1: "D-TT Title" or "D-TT-Title" (e.g. "2-12 Paper Mache", "4-60 #47 onward")
    if let Some((left, right)) = stem.split_once('-') {
        let l = left.trim();
        if (1..=2).contains(&l.len()) && l.chars().all(|c| c.is_ascii_digit()) {
            let digits: String = right.chars().take_while(|c| c.is_ascii_digit()).collect();
            if (1..=3).contains(&digits.len()) {
                let d = l.parse::<u32>().ok().filter(|&v| v > 0 && v <= 20);
                let t = digits.parse::<u32>().ok().filter(|&v| v > 0 && v <= 999);
                if d.is_some() && t.is_some() {
                    return (d, t);
                }
            }
        }
    }

    // Pattern 2: Leading track number "01 Title", "12 - Title", "08. Title"
    let leading_digits: String = stem.chars().take_while(|c| c.is_ascii_digit()).collect();
    if (1..=2).contains(&leading_digits.len()) {
        let after = &stem[leading_digits.len()..];
        if after.starts_with(' ')
            || after.starts_with('-')
            || after.starts_with('.')
            || after.starts_with('_')
        {
            if let Ok(tn) = leading_digits.parse::<u32>() {
                if tn > 0 && tn <= 99 {
                    return (None, Some(tn));
                }
            }
        }
    }

    (None, None)
}

fn looks_like_ost_or_compilation_title(album_title: &str) -> bool {
    let lower = album_title.to_ascii_lowercase();
    lower.contains("soundtrack")
        || lower.contains("ost")
        || lower.contains("gamerip")
        || lower.contains("game rip")
        || lower.contains("sound version")
        || lower.contains("sound selection")
        || lower.contains("complete music works")
        || lower.contains("sound & art collection")
        || lower.contains("special music cd")
        || lower.contains("original score")
        || lower.contains("motion picture")
        || lower.contains("[game]")
        || lower.contains("サントラ")
        || lower.contains("サウンドトラック")
        || lower.contains("サウンド・コレクション")
        || lower.contains("サウンドコレクション")
}

fn looks_like_vgm_or_multi_composer_container(artist_or_folder: &str) -> bool {
    let trimmed = artist_or_folder.trim();
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("vgm")
        || lower.ends_with("sound team")
        || lower.ends_with("soundtrack")
        || (trimmed.matches(',').count() >= 2 && trimmed.len() >= 25)
}

/// Extracts `series_parent_title` from multi-volume or multi-disc release titles such as:
/// - `"Game Anthology - Vol. A: Chapter 1"` -> `Some("Game Anthology")`
/// - `"Adventure Original Soundtrack CD 1"` -> `Some("Adventure Original Soundtrack")`
/// - `"Symphony Original Soundtrack (Disc 1)"` -> `Some("Symphony Original Soundtrack")`
/// - `"Double Album (disc 1: Side A)"` -> `Some("Double Album")`
pub fn extract_series_parent_title(album_title: &str) -> Option<String> {
    let mut s = album_title.trim().to_string();

    // 1. Strip trailing parenthetical or bracketed `(Disc 1...)`, `[Disc 2...]`, `(CD 1...)`, `(bonus disc...)`
    for (open_ch, close_ch) in [('(', ')'), ('[', ']')] {
        if s.ends_with(close_ch) {
            if let Some(open_idx) = s.rfind(open_ch) {
                let inside = s[open_idx + 1..s.len() - 1].trim().to_ascii_lowercase();
                if inside.starts_with("disc ")
                    || inside.starts_with("disc:")
                    || inside.starts_with("disk ")
                    || inside.starts_with("cd ")
                    || inside.starts_with("cd1")
                    || inside.starts_with("cd2")
                    || inside.starts_with("cd3")
                    || inside.starts_with("cd4")
                    || inside.starts_with("bonus disc")
                    || inside.starts_with("part ")
                {
                    let base = s[..open_idx].trim().trim_end_matches([',', ':', '-']).trim();
                    if base.len() >= 3 {
                        s = base.to_string();
                    }
                }
            }
        }
    }

    // 2. Strip inline `" - Vol. X..."`, `" - Volume N..."`, `" - Disc N..."`, `" - CD N..."`
    let lower = s.to_ascii_lowercase();
    for marker in [
        " - vol. ",
        " - vol ",
        " - volume ",
        ": vol. ",
        ": volume ",
        ", volume ",
        " volume ",
        " - disc ",
        " - disk ",
        " - cd ",
    ] {
        if let Some(idx) = lower.find(marker) {
            let parent = s[..idx].trim().trim_end_matches([',', ':', '-']).trim();
            if parent.len() >= 3 {
                s = parent.to_string();
                break;
            }
        }
    }

    // 3. Strip trailing `" CD 1"`, `" CD1"`, `" Disk 1"`, `" Disk1"`, `" Disc 1"`
    let lower_after = s.to_ascii_lowercase();
    for suffix_pat in [" cd ", " disk ", " disc ", " cd", " disk", " disc"] {
        if let Some(idx) = lower_after.rfind(suffix_pat) {
            let tail = lower_after[idx + suffix_pat.len()..].trim();
            if !tail.is_empty() && tail.len() <= 3 && tail.chars().all(|c| c.is_ascii_digit()) {
                let parent = s[..idx].trim().trim_end_matches([',', ':', '-']).trim();
                if parent.len() >= 3 {
                    s = parent.to_string();
                    break;
                }
            }
        }
    }

    if s == album_title.trim() {
        return None;
    }

    // Avoid grouping generic non-unique titles across different artists
    let norm = normalize_album_key(&s);
    if matches!(
        norm.as_str(),
        "greatesthits" | "bestof" | "thebestof" | "anthology" | "theanthology" | "live" | "singles"
    ) {
        return None;
    }

    Some(s)
}

/// Extracts the disc number `1..=99` from an album title with a `CD <N>`, `(Disc <N>...)`, `[Disc <N>...]`,
/// `Disk <N>`, or `- disc <N>` suffix. Returns `None` for named `Vol. A` / `Volume 2` series.
pub fn extract_disc_number_from_album_title(album_title: &str) -> Option<u32> {
    let lower = album_title.trim().to_ascii_lowercase();
    for marker in [
        "(disc ",
        "[disc ",
        "(disk ",
        "[disk ",
        "(cd ",
        "[cd ",
        "(cd",
        "[cd",
        " - disc ",
        " - disk ",
        " - cd ",
        " cd ",
        " disk ",
        " disc ",
        " cd",
        " disk",
        " disc",
    ] {
        if let Some(pos) = lower.rfind(marker) {
            let rest = lower[pos + marker.len()..].trim_start_matches([':', ' ']);
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(d) = digits.parse::<u32>() {
                if (1..=99).contains(&d) {
                    return Some(d);
                }
            }
        }
    }
    None
}

/// Formats a filename with a `<disc>-<track:02>` prefix when consolidating multi-disc (`CD 1`, `CD 2`, etc.)
/// folders into a single unified album folder:
/// - `"2-01 Tokyo.mp3"` (with `disc_no = 2`) -> `"2-01 Tokyo.mp3"` (already disc-prefixed)
/// - `"01 Main Theme.mp3"` (with `disc_no = 1`) -> `"1-01 Main Theme.mp3"`
/// - `"Main Theme.mp3"` (with `disc_no = 1`, `track_no = Some(1)`) -> `"1-01 Main Theme.mp3"`
pub fn ensure_disc_prefixed_filename(
    old_path: &str,
    disc_no: u32,
    track_no: Option<u32>,
) -> String {
    let fname = Path::new(old_path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("track.mp3");
    let (fn_disc, _) = parse_disc_and_track_from_filename(old_path);
    if fn_disc == Some(disc_no) {
        return fname.to_string();
    }
    let digits: String = fname.chars().take_while(|c| c.is_ascii_digit()).collect();
    if (1..=2).contains(&digits.len()) {
        let after = &fname[digits.len()..];
        if after.starts_with(' ') || after.starts_with('.') || after.starts_with('_') {
            if let Ok(tn) = digits.parse::<u32>() {
                return format!("{disc_no}-{tn:02}{after}");
            }
        }
    }
    if let Some(tn) = track_no.filter(|&n| n > 0) {
        return format!("{disc_no}-{tn:02} {fname}");
    }
    format!("{disc_no}-{fname}")
}

/// Strips a trailing edition or soundtrack variant suffix like `" (Final)"`, `" Original Soundtrack"`,
/// `" Gamerip"`, `" SOUND & ART COLLECTION"` to identify when multiple OST folders on disk share a common game/OST parent
/// (e.g. `"Arcade OST (Final)"` -> `"Arcade OST"`, or `"Game Title Original Soundtrack"` + `"Game Title Gamerip"` -> `"Game Title"`).
pub fn extract_base_ost_edition_parent(album_title: &str) -> Option<String> {
    let trimmed = album_title.trim();
    if let Some(open) = trimmed.rfind(" (") {
        if trimmed.ends_with(')') {
            let inside = trimmed[open + 2..trimmed.len() - 1]
                .trim()
                .to_ascii_lowercase();
            if matches!(
                inside.as_str(),
                "final"
                    | "complete"
                    | "bonus"
                    | "deluxe"
                    | "remixes"
                    | "extended"
                    | "gamerip"
                    | "game rip"
                    | "ost"
            ) {
                let base = trimmed[..open].trim();
                if base.len() >= 3 {
                    return Some(base.to_string());
                }
            }
        }
    }

    // Also check if stripping `" Original Soundtrack..."`, `" Gamerip"`, `" SOUND & ART COLLECTION"`
    // yields a shared game franchise prefix
    let base_no_disc = extract_series_parent_title(trimmed).unwrap_or_else(|| trimmed.to_string());
    let lower = base_no_disc.to_ascii_lowercase();
    for suffix in [
        " original soundtrack",
        " original sound track",
        " sound & art collection",
        " gamerip",
        " game rip",
    ] {
        if lower.ends_with(suffix) {
            let cut = base_no_disc.len().saturating_sub(suffix.len());
            let game_base = base_no_disc[..cut].trim().trim_end_matches([':', '-']).trim();
            if game_base.len() >= 8 {
                return Some(game_base.to_string());
            }
        }
    }
    None
}

pub fn scan_collection_coherence(
    tracks: &[LocalTrackRecord],
    decisions: &HashSet<String>,
    mount_kinds: &HashMap<String, String>,
) -> Vec<CollectionCoherenceProposal> {
    let mut by_album: HashMap<(String, String), Vec<&LocalTrackRecord>> = HashMap::new();
    for t in tracks {
        if t.mount_root.trim().is_empty() {
            continue;
        }
        let alb_norm = normalize_album_key(&t.album_title);
        if alb_norm.len() < 3
            || matches!(
                alb_norm.as_str(),
                "unknown"
                    | "unknownalbum"
                    | "greatesthits"
                    | "bestof"
                    | "thebestof"
                    | "single"
                    | "singles"
                    | "live"
                    | "anthology"
                    | "collection"
            )
        {
            continue;
        }
        by_album
            .entry((t.mount_root.clone(), alb_norm))
            .or_default()
            .push(t);
    }

    let mut proposals = Vec::new();

    for ((mount_root, alb_norm), group) in by_album {
        if group.len() < 3 {
            continue;
        }
        let mount_kind = mount_kinds
            .get(&mount_root)
            .map(|s| s.as_str())
            .unwrap_or("user_custom");
        if is_steam_managed_mount(mount_kind, &mount_root) {
            continue;
        }

        let cluster_key = format!("coherence::{mount_root}::{alb_norm}");
        if decisions.contains(&cluster_key) {
            continue;
        }

        // 1) Determine canonical Album display title (most frequent clean spelling)
        let mut alb_title_votes: HashMap<String, usize> = HashMap::new();
        for t in &group {
            let clean = strip_codec_badge(t.album_title.trim());
            if !clean.is_empty() {
                *alb_title_votes.entry(clean).or_insert(0) += 1;
            }
        }
        let canonical_album = alb_title_votes
            .into_iter()
            .max_by_key(|(_, c)| *c)
            .map(|(k, _)| k)
            .unwrap_or_else(|| group[0].album_title.clone());

        // 2) Determine if this collection is a multi-artist OST / Compilation or a single-artist Album
        let mut distinct_track_artists: HashSet<String> = HashSet::new();
        let mut aa_votes: HashMap<String, usize> = HashMap::new();
        let mut eff_artist_votes: HashMap<String, usize> = HashMap::new();
        let mut distinct_dirs: HashSet<String> = HashSet::new();

        for t in &group {
            if let Some(parent) = Path::new(&t.path).parent().and_then(|p| p.to_str()) {
                distinct_dirs.insert(parent.to_string());
            }
            let eff = t.effective_artist();
            let eff_key = canonicalize_artist_key(&eff);
            if !eff_key.is_empty() && eff_key != "variousartists" && eff_key != "unknownartist" {
                distinct_track_artists.insert(eff_key);
                *eff_artist_votes.entry(eff).or_insert(0) += 1;
            }
            if let Some(aa) = t.album_artist.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                if !aa.eq_ignore_ascii_case("unknown") && !aa.eq_ignore_ascii_case("unknown artist") {
                    *aa_votes.entry(aa.to_string()).or_insert(0) += 1;
                }
            }
        }

        let dj_mix_artist = extract_dj_mix_artist(&canonical_album);

        let has_vgm_or_multi_composer_aa = aa_votes
            .keys()
            .chain(eff_artist_votes.keys())
            .any(|k| looks_like_vgm_or_multi_composer_container(k));

        let is_ost_or_compilation = dj_mix_artist.is_none()
            && (distinct_track_artists.len() >= 3
                || looks_like_ost_or_compilation_title(&canonical_album)
                || has_vgm_or_multi_composer_aa
                || aa_votes
                    .keys()
                    .any(|k| k.eq_ignore_ascii_case("Various Artists")));

        // Choose canonical Album Artist:
        // - First: if the album title explicitly credits a DJ mixer (e.g. "Club Mix (disc 1) (Mixed by DJ Example)"),
        //   the Album Artist is the DJ and the folder is `/<DJ Name>/<Album>/`!
        // - Second: for multi-artist OSTs or scattered game rips,
        //   if there isn't a single dominant composer owning >= 80% of the tracks, use the OST title
        //   or "Various Artists" so Apple Music / Imp never splits the album into separate tiles!
        let dominant_single_artist = aa_votes
            .iter()
            .chain(eff_artist_votes.iter())
            .max_by_key(|(_, c)| *c)
            .map(|(name, cnt)| (name.clone(), *cnt));

        let canonical_album_artist = if let Some(ref dj) = dj_mix_artist {
            dj.clone()
        } else if distinct_track_artists.len() >= 3 {
            if let Some((ref dom_name, dom_cnt)) = dominant_single_artist {
                if dom_cnt * 100 / group.len() >= 80
                    && !dom_name.eq_ignore_ascii_case("Various Artists")
                {
                    dom_name.clone()
                } else if looks_like_ost_or_compilation_title(&canonical_album) {
                    canonical_album.clone()
                } else {
                    "Various Artists".to_string()
                }
            } else {
                "Various Artists".to_string()
            }
        } else {
            dominant_single_artist
                .map(|(n, _)| n)
                .unwrap_or_else(|| group[0].effective_artist())
        };

        // 3) Consensus release year (most common non-zero year among tracks in the collection)
        let mut year_votes: HashMap<i32, usize> = HashMap::new();
        for t in &group {
            if let Some(yr) = t.release_year.filter(|&y| (1900..=2100).contains(&y)) {
                *year_votes.entry(yr).or_insert(0) += 1;
            }
        }
        let consensus_year = year_votes
            .into_iter()
            .max_by_key(|(_, c)| *c)
            .map(|(y, _)| y);

        // 4) Find a sibling artwork donor track (a track in this collection that already has embedded cover art)
        let artwork_donor_path: Option<String> = group
            .iter()
            .find(|t| t.art_hash.as_deref().map(|h| !h.is_empty()).unwrap_or(false))
            .map(|t| t.path.clone());

        // Check if multi-disc numbering is present in this collection
        let has_multi_disc = group.iter().any(|t| {
            t.disc_number.unwrap_or(0) > 1
                || parse_disc_and_track_from_filename(&t.path).0.unwrap_or(0) > 1
        });

        let mut missing_aa_count = 0usize;
        let mut mismatched_aa_count = 0usize;
        let mut missing_year_count = 0usize;
        let mut missing_tn_count = 0usize;
        let mut missing_dn_count = 0usize;
        let mut missing_art_count = 0usize;
        let mut tracks_needing_update = 0usize;

        let mut sample_discrepancies = Vec::new();
        let mut align_metadata_operations = Vec::new();
        let mut align_and_consolidate_top_level_operations = Vec::new();

        let safe_album_dir = sanitize_path_component(&canonical_album);
        let top_level_folder = if is_ost_or_compilation {
            if let Some(series_parent) = extract_series_parent_title(&canonical_album) {
                let series_parent_dir = Path::new(&mount_root)
                    .join(sanitize_path_component(&series_parent))
                    .join(&safe_album_dir);
                let series_parent_str = series_parent_dir.to_string_lossy().to_string();
                let direct_top_dir = Path::new(&mount_root).join(&safe_album_dir);
                let direct_top_str = direct_top_dir.to_string_lossy().to_string();
                // Only use `/<SeriesParent>/<Album>/` when the album is already inside that parent
                // OR when Pass 2 will actually group multiple sibling volumes/discs; for a standalone
                // 1-disc compilation already sitting at `/<Album (disc 1)>/`, keep it at top level!
                if distinct_dirs.contains(&series_parent_str) || !distinct_dirs.contains(&direct_top_str) {
                    series_parent_dir
                } else {
                    direct_top_dir
                }
            } else if let Some(game_parent) = extract_base_ost_edition_parent(&canonical_album) {
                // If an OST or edition is already intentionally grouped inside its game/franchise
                // parent folder, preserve that parent container!
                let game_parent_dir = Path::new(&mount_root)
                    .join(sanitize_path_component(&game_parent))
                    .join(&safe_album_dir);
                let game_parent_str = game_parent_dir.to_string_lossy().to_string();
                if distinct_dirs.contains(&game_parent_str) {
                    game_parent_dir
                } else {
                    Path::new(&mount_root).join(&safe_album_dir)
                }
            } else {
                Path::new(&mount_root).join(&safe_album_dir)
            }
        } else {
            Path::new(&mount_root)
                .join(sanitize_path_component(&canonical_album_artist))
                .join(&safe_album_dir)
        };

        for t in &group {
            let mut patch = TagPatch::default();
            let mut tag_diffs = Vec::new();
            let mut track_issues = Vec::new();

            // Check Album Title spelling alignment
            if t.album_title.trim() != canonical_album {
                patch.album = Some(canonical_album.clone());
                tag_diffs.push(TagFieldDiff {
                    field: "Album".to_string(),
                    old_value: t.album_title.clone(),
                    new_value: canonical_album.clone(),
                });
                track_issues.push(format!("Album '{}' → '{}'", t.album_title, canonical_album));
            }

            // Check Album Artist alignment
            let cur_aa = t.album_artist.as_deref().map(str::trim).unwrap_or("");
            if cur_aa.is_empty() {
                missing_aa_count += 1;
                patch.album_artist = Some(canonical_album_artist.clone());
                tag_diffs.push(TagFieldDiff {
                    field: "Album Artist".to_string(),
                    old_value: String::new(),
                    new_value: canonical_album_artist.clone(),
                });
                track_issues.push(format!("Missing Album Artist → '{canonical_album_artist}'"));
            } else if cur_aa != canonical_album_artist {
                mismatched_aa_count += 1;
                patch.album_artist = Some(canonical_album_artist.clone());
                tag_diffs.push(TagFieldDiff {
                    field: "Album Artist".to_string(),
                    old_value: cur_aa.to_string(),
                    new_value: canonical_album_artist.clone(),
                });
                track_issues.push(format!(
                    "Album Artist '{cur_aa}' → '{canonical_album_artist}'"
                ));
            }

            // Check Release Year alignment
            let cur_year = t.release_year.filter(|&y| y > 0);
            if cur_year.is_none() {
                missing_year_count += 1;
                if let Some(yr) = consensus_year {
                    patch.year = Some(yr as u32);
                    tag_diffs.push(TagFieldDiff {
                        field: "Year".to_string(),
                        old_value: String::new(),
                        new_value: yr.to_string(),
                    });
                    track_issues.push(format!("Missing Year → {yr}"));
                }
            } else if let (Some(cy), Some(yr)) = (cur_year, consensus_year) {
                if cy != yr {
                    patch.year = Some(yr as u32);
                    tag_diffs.push(TagFieldDiff {
                        field: "Year".to_string(),
                        old_value: cy.to_string(),
                        new_value: yr.to_string(),
                    });
                    track_issues.push(format!("Mismatched Year {cy} → {yr}"));
                }
            }

            // Check Track Number & Disc Number from filename
            let (parsed_disc, parsed_track) = parse_disc_and_track_from_filename(&t.path);
            if t.track_number.unwrap_or(0) == 0 {
                missing_tn_count += 1;
                if let Some(tn) = parsed_track {
                    patch.track_number = Some(tn);
                    tag_diffs.push(TagFieldDiff {
                        field: "Track #".to_string(),
                        old_value: String::new(),
                        new_value: tn.to_string(),
                    });
                    track_issues.push(format!("Missing Track # → {tn} (from filename)"));
                }
            }
            if t.disc_number.unwrap_or(0) == 0 && (has_multi_disc || parsed_disc.is_some()) {
                missing_dn_count += 1;
                let dn = parsed_disc.unwrap_or(1);
                patch.disc_number = Some(dn);
                tag_diffs.push(TagFieldDiff {
                    field: "Disc #".to_string(),
                    old_value: String::new(),
                    new_value: dn.to_string(),
                });
                track_issues.push(format!("Missing Disc # → {dn}"));
            }

            // Check Artwork presence & sibling donor propagation
            let has_art = t.art_hash.as_deref().map(|h| !h.is_empty()).unwrap_or(false);
            let mut new_art_summary = None;
            if !has_art {
                missing_art_count += 1;
                if let Some(ref donor) = artwork_donor_path {
                    patch.copy_artwork_from_path = Some(donor.clone());
                    new_art_summary = Some("Copy embedded cover art from sibling track".to_string());
                    track_issues.push("Embed cover artwork from sibling track".to_string());
                }
            }

            let fname = Path::new(&t.path)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("track.mp3");
            let target_file_path = top_level_folder.join(fname).to_string_lossy().to_string();
            let needs_folder_move = target_file_path != t.path;

            if !tag_diffs.is_empty() || new_art_summary.is_some() {
                tracks_needing_update += 1;
                if sample_discrepancies.len() < 10 {
                    sample_discrepancies.push(CollectionTrackDiscrepancy {
                        path: t.path.clone(),
                        title: t.title.clone(),
                        issues: track_issues.clone(),
                    });
                }

                align_metadata_operations.push(StagedOperationInput {
                    kind: if new_art_summary.is_some() && tag_diffs.is_empty() {
                        OperationKind::ArtEmbed
                    } else {
                        OperationKind::TagEdit
                    },
                    mount_root: mount_root.clone(),
                    old_path: t.path.clone(),
                    new_path: None,
                    tag_patch: Some(patch.clone()),
                    tag_diffs: tag_diffs.clone(),
                    old_art_summary: Some(if has_art {
                        "Embedded".to_string()
                    } else {
                        "Missing".to_string()
                    }),
                    new_art_summary: new_art_summary.clone(),
                    signals: vec![format!("Collection Coherence: '{canonical_album}'")],
                });
            }

            if !tag_diffs.is_empty() || new_art_summary.is_some() || needs_folder_move {
                // When an OST folder is simply bucketed under a Composer / Studio parent folder
                // and has no broken internal tags (`tag_diffs.is_empty() && new_art_summary.is_none()`),
                // keep `tag_patch = None` so `apply_staged_batch` can execute an instant O(1)
                // Whole-Directory Atomic Rename (`std::fs::rename(old_dir, new_dir)`) + prune the empty parent
                // without reading or rewriting every audio file over SMB!
                if is_ost_or_compilation
                    && needs_folder_move
                    && dj_mix_artist.is_none()
                    && sample_discrepancies.len() < 8
                    && track_issues.is_empty()
                {
                    sample_discrepancies.push(CollectionTrackDiscrepancy {
                        path: t.path.clone(),
                        title: t.title.clone(),
                        issues: vec![format!(
                            "Fast folder re-parent to /{}/ (instant directory move, preserves existing track tags)",
                            sanitize_path_component(&canonical_album)
                        )],
                    });
                }

                align_and_consolidate_top_level_operations.push(StagedOperationInput {
                    kind: if needs_folder_move {
                        OperationKind::MoveRename
                    } else if new_art_summary.is_some() && tag_diffs.is_empty() {
                        OperationKind::ArtEmbed
                    } else {
                        OperationKind::TagEdit
                    },
                    mount_root: mount_root.clone(),
                    old_path: t.path.clone(),
                    new_path: if needs_folder_move {
                        Some(target_file_path)
                    } else {
                        None
                    },
                    tag_patch: if !tag_diffs.is_empty() || new_art_summary.is_some() {
                        Some(patch)
                    } else {
                        None
                    },
                    tag_diffs,
                    old_art_summary: Some(if has_art {
                        "Embedded".to_string()
                    } else {
                        "Missing".to_string()
                    }),
                    new_art_summary,
                    signals: vec![format!(
                        "Collection Coherence + Consolidate into '{}'",
                        top_level_folder.display()
                    )],
                });
            }
        }

        // Surface collections where we have actionable metadata fixes, multi-folder consolidation,
        // OR an OST currently bucketed inside a Composer / Studio folder that can be promoted to top-level `/<OST Album>/`!
        if align_metadata_operations.is_empty()
            && distinct_dirs.len() <= 1
            && align_and_consolidate_top_level_operations.is_empty()
        {
            continue;
        }
        if tracks_needing_update == 0 && !align_and_consolidate_top_level_operations.is_empty() {
            tracks_needing_update = align_and_consolidate_top_level_operations.len();
        }

        let mut summary_parts = Vec::new();
        if missing_aa_count + mismatched_aa_count > 0 {
            summary_parts.push(format!(
                "{} Album Artist → '{}'",
                missing_aa_count + mismatched_aa_count,
                canonical_album_artist
            ));
        }
        if let Some(yr) = consensus_year.filter(|_| missing_year_count > 0) {
            summary_parts.push(format!("{missing_year_count} Year → {yr}"));
        }
        if missing_tn_count > 0 {
            summary_parts.push(format!("{missing_tn_count} missing Track #"));
        }
        if missing_dn_count > 0 {
            summary_parts.push(format!("{missing_dn_count} missing Disc #"));
        }
        if missing_art_count > 0 {
            if artwork_donor_path.is_some() {
                summary_parts.push(format!(
                    "{missing_art_count} can copy cover art from sibling track"
                ));
            } else {
                summary_parts.push(format!("{missing_art_count} missing cover art"));
            }
        }
        if distinct_dirs.len() > 1 {
            summary_parts.push(format!("scattered across {} folders", distinct_dirs.len()));
        } else if is_ost_or_compilation && align_metadata_operations.is_empty() && !align_and_consolidate_top_level_operations.is_empty() {
            let actual_parent = align_and_consolidate_top_level_operations[0]
                .old_path
                .strip_prefix(&mount_root)
                .unwrap_or(&align_and_consolidate_top_level_operations[0].old_path)
                .trim_start_matches('/')
                .split('/')
                .next()
                .unwrap_or(&canonical_album_artist);
            summary_parts.push(format!(
                "OST currently nested under '/{actual_parent}/' (Composer/Artist: '{canonical_album_artist}') → promote to top-level '/{}/' (preserving Composer in metadata)",
                sanitize_path_component(&canonical_album)
            ));
        }

        let summary_line = format!(
            "Of {} tracks in '{}', {} have actionable metadata alignment updates ({})",
            group.len(),
            canonical_album,
            tracks_needing_update,
            summary_parts.join(" · ")
        );

        let english_album_hint = translate_japanese_music_terms_to_english(&canonical_album);
        let english_artist_hint = translate_japanese_music_terms_to_english(&canonical_album_artist);
        let mut align_and_consolidate_english_operations = Vec::new();
        if (english_album_hint.is_some() || english_artist_hint.is_some())
            && !align_and_consolidate_top_level_operations.is_empty()
        {
            let eng_album = english_album_hint
                .clone()
                .unwrap_or_else(|| canonical_album.clone());
            let eng_artist = english_artist_hint
                .clone()
                .unwrap_or_else(|| canonical_album_artist.clone());
            let safe_eng_album = sanitize_path_component(&eng_album);
            let eng_target_folder = if is_ost_or_compilation {
                Path::new(&mount_root).join(&safe_eng_album)
            } else {
                Path::new(&mount_root)
                    .join(sanitize_path_component(&eng_artist))
                    .join(&safe_eng_album)
            };
            for op in &align_and_consolidate_top_level_operations {
                let mut eng_op = op.clone();
                let fname = Path::new(&op.old_path)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("track.mp3");
                let eng_dst = eng_target_folder.join(fname).to_string_lossy().to_string();
                let needs_move = eng_dst != op.old_path;
                eng_op.new_path = if needs_move { Some(eng_dst) } else { None };
                if needs_move {
                    eng_op.kind = OperationKind::MoveRename;
                }
                let mut patch = eng_op.tag_patch.unwrap_or_default();
                if eng_album != canonical_album {
                    patch.album = Some(eng_album.clone());
                    eng_op.tag_diffs.retain(|d| d.field != "Album");
                    eng_op.tag_diffs.push(TagFieldDiff {
                        field: "Album".to_string(),
                        old_value: canonical_album.clone(),
                        new_value: eng_album.clone(),
                    });
                }
                if eng_artist != canonical_album_artist {
                    patch.album_artist = Some(eng_artist.clone());
                    eng_op.tag_diffs.retain(|d| d.field != "Album Artist");
                    eng_op.tag_diffs.push(TagFieldDiff {
                        field: "Album Artist".to_string(),
                        old_value: canonical_album_artist.clone(),
                        new_value: eng_artist.clone(),
                    });
                }
                eng_op.tag_patch = if !eng_op.tag_diffs.is_empty() || eng_op.new_art_summary.is_some() {
                    Some(patch)
                } else {
                    None
                };
                align_and_consolidate_english_operations.push(eng_op);
            }
        }
        let id = blake3::hash(cluster_key.as_bytes()).to_hex()[..16].to_string();
        proposals.push(CollectionCoherenceProposal {
            id,
            cluster_key,
            mount_root,
            canonical_album,
            canonical_album_artist,
            english_album_hint,
            english_artist_hint,
            is_ost_or_compilation,
            consensus_year,
            total_tracks: group.len(),
            tracks_needing_update,
            missing_album_artist_count: missing_aa_count,
            mismatched_album_artist_count: mismatched_aa_count,
            missing_year_count,
            missing_track_number_count: missing_tn_count,
            missing_disc_number_count: missing_dn_count,
            missing_artwork_count: missing_art_count,
            has_artwork_donor: artwork_donor_path.is_some(),
            distinct_directories: distinct_dirs.len(),
            summary_line,
            sample_discrepancies,
            align_metadata_operations,
            align_and_consolidate_top_level_operations,
            align_and_consolidate_english_operations,
        });
    }

    type SeriesGroupValue<'a> = (String, Option<String>, Vec<&'a LocalTrackRecord>);
    type FranchiseGroupValue<'a> = (String, HashSet<String>, Vec<&'a LocalTrackRecord>);

    // Pass 2: Multi-Volume & Multi-Disc Series Re-Parenting / Single-Folder Multi-Disc Consolidation
    let mut series_groups: HashMap<(String, String, String), SeriesGroupValue> = HashMap::new();
    // Pass 3: Related Top-Level OST Edition & Game Franchise Grouping
    let mut all_album_keys_on_mount: HashMap<(String, String), String> = HashMap::new();
    let mut franchise_ost_groups: HashMap<(String, String), FranchiseGroupValue> = HashMap::new();

    for t in tracks {
        if t.mount_root.trim().is_empty() {
            continue;
        }
        let ak = normalize_album_key(&t.album_title);
        if !ak.is_empty() {
            all_album_keys_on_mount
                .entry((t.mount_root.clone(), ak))
                .or_insert_with(|| t.album_title.trim().to_string());
        }
        let is_ost = looks_like_ost_or_compilation_title(&t.album_title)
            || t.album_artist
                .as_deref()
                .map(looks_like_vgm_or_multi_composer_container)
                .unwrap_or(false)
            || t.album_artist
                .as_deref()
                .map(|a| a.eq_ignore_ascii_case("Various Artists"))
                .unwrap_or(false);

        if is_ost {
            if let Some(game_base) = extract_base_ost_edition_parent(&t.album_title) {
                let gk = normalize_album_key(&game_base);
                let entry = franchise_ost_groups
                    .entry((t.mount_root.clone(), gk))
                    .or_insert_with(|| (game_base, HashSet::new(), Vec::new()));
                entry.1.insert(
                    extract_series_parent_title(&t.album_title)
                        .unwrap_or_else(|| t.album_title.clone()),
                );
                entry.2.push(t);
            }
        }

        if let Some(series_parent) = extract_series_parent_title(&t.album_title) {
            let sk = normalize_album_key(&series_parent);
            let artist_scope = if is_ost {
                ("ost".to_string(), None)
            } else {
                let art = t
                    .album_artist
                    .clone()
                    .filter(|s| !s.trim().is_empty() && !s.eq_ignore_ascii_case("Various Artists"))
                    .unwrap_or_else(|| t.effective_artist());
                (canonicalize_artist_key(&art), Some(art))
            };
            let entry = series_groups
                .entry((t.mount_root.clone(), artist_scope.0, sk))
                .or_insert_with(|| (series_parent, artist_scope.1, Vec::new()));
            entry.2.push(t);
        }
    }

    for ((mount_root, scope_key, series_key), (series_parent, artist_dir_opt, s_tracks)) in series_groups {
        let is_steam = mount_kinds
            .get(&mount_root)
            .map(|k| is_steam_managed_mount(k, &mount_root))
            .unwrap_or_else(|| is_steam_managed_mount("", &mount_root));
        if is_steam {
            continue;
        }
        let cluster_key = format!("series|{mount_root}|{scope_key}|{series_key}");
        if decisions.contains(&cluster_key) {
            continue;
        }

        let mut distinct_volumes = HashSet::new();
        let mut distinct_dirs = HashSet::new();
        let mut ops = Vec::new();
        let mut samples = Vec::new();

        let parent_dir = if let Some(ref art_name) = artist_dir_opt {
            Path::new(&mount_root)
                .join(sanitize_path_component(art_name))
                .join(sanitize_path_component(&series_parent))
        } else {
            Path::new(&mount_root).join(sanitize_path_component(&series_parent))
        };

        // Determine if this group is a Multi-Disc Album (`CD 1`, `CD 2`, `(Disc 1)`, `(Disc 2)`)
        // that should consolidate all tracks into ONE single folder with `<D>-<TT>` filenames and
        // a unified `Album` tag + `Disc #` metadata, vs. a Named Multi-Volume Series (`Vol. A..W`).
        let parsed_discs: Vec<Option<u32>> = s_tracks
            .iter()
            .map(|t| extract_disc_number_from_album_title(&t.album_title).or(t.disc_number))
            .collect();
        let is_multi_disc_single_folder = s_tracks
            .iter()
            .any(|t| extract_disc_number_from_album_title(&t.album_title).is_some());
        let max_disc_no = parsed_discs.iter().flatten().copied().max().unwrap_or(1);

        for (idx, t) in s_tracks.iter().enumerate() {
            distinct_volumes.insert(t.album_title.clone());
            if let Some(p) = Path::new(&t.path).parent() {
                distinct_dirs.insert(p.to_string_lossy().to_string());
            }

            if is_multi_disc_single_folder {
                let disc_no = parsed_discs[idx].unwrap_or(1);
                let (_, fn_track) = parse_disc_and_track_from_filename(&t.path);
                let eff_track = t.track_number.filter(|&n| n > 0).or(fn_track);
                let new_fname = ensure_disc_prefixed_filename(&t.path, disc_no, eff_track);
                let dst_path = parent_dir.join(&new_fname).to_string_lossy().to_string();

                let mut patch = TagPatch::default();
                let mut diffs = Vec::new();
                if t.album_title.trim() != series_parent {
                    patch.album = Some(series_parent.clone());
                    diffs.push(TagFieldDiff {
                        field: "Album".to_string(),
                        old_value: t.album_title.clone(),
                        new_value: series_parent.clone(),
                    });
                }
                patch.disc_number = Some(disc_no);
                if t.disc_number != Some(disc_no) {
                    diffs.push(TagFieldDiff {
                        field: "Disc #".to_string(),
                        old_value: t.disc_number.map(|d| d.to_string()).unwrap_or_default(),
                        new_value: disc_no.to_string(),
                    });
                }
                if max_disc_no > 1 {
                    patch.disc_total = Some(max_disc_no);
                }
                if let Some(tn) = eff_track {
                    if t.track_number != Some(tn) {
                        patch.track_number = Some(tn);
                        diffs.push(TagFieldDiff {
                            field: "Track #".to_string(),
                            old_value: t.track_number.map(|n| n.to_string()).unwrap_or_default(),
                            new_value: tn.to_string(),
                        });
                    }
                }

                let needs_move = dst_path != t.path;
                if needs_move || !diffs.is_empty() {
                    if samples.len() < 8 {
                        samples.push(CollectionTrackDiscrepancy {
                            path: t.path.clone(),
                            title: format!("[Disc {disc_no}] {}", t.title),
                            issues: vec![format!(
                                "Merge into /{}/{} (Album: '{}', Disc #{}/{})",
                                parent_dir
                                    .strip_prefix(&mount_root)
                                    .unwrap_or(&parent_dir)
                                    .display(),
                                new_fname,
                                series_parent,
                                disc_no,
                                max_disc_no
                            )],
                        });
                    }
                    ops.push(StagedOperationInput {
                        kind: if needs_move {
                            OperationKind::MoveRename
                        } else {
                            OperationKind::TagEdit
                        },
                        mount_root: mount_root.clone(),
                        old_path: t.path.clone(),
                        new_path: if needs_move { Some(dst_path) } else { None },
                        tag_patch: if !diffs.is_empty() { Some(patch) } else { None },
                        tag_diffs: diffs,
                        old_art_summary: None,
                        new_art_summary: None,
                        signals: vec![format!(
                            "Consolidate Multi-Disc Release -> '{}' (Disc {}/{})",
                            series_parent, disc_no, max_disc_no
                        )],
                    });
                }
            } else {
                // Named Multi-Volume Series (e.g. `Vol. A..W` or `Volume 1..2`)
                let vol_dir = parent_dir.join(sanitize_path_component(&t.album_title));
                let fname = Path::new(&t.path)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("track.mp3");
                let dst_path = vol_dir.join(fname).to_string_lossy().to_string();
                if dst_path != t.path {
                    if samples.len() < 8 {
                        samples.push(CollectionTrackDiscrepancy {
                            path: t.path.clone(),
                            title: format!("[{}] {}", t.album_title, t.title),
                            issues: vec![format!(
                                "Group volume under {}/{}/",
                                parent_dir
                                    .strip_prefix(&mount_root)
                                    .unwrap_or(&parent_dir)
                                    .display(),
                                sanitize_path_component(&t.album_title)
                            )],
                        });
                    }
                    ops.push(StagedOperationInput {
                        kind: OperationKind::MoveRename,
                        mount_root: mount_root.clone(),
                        old_path: t.path.clone(),
                        new_path: Some(dst_path),
                        tag_patch: None,
                        tag_diffs: vec![],
                        old_art_summary: None,
                        new_art_summary: None,
                        signals: vec![format!(
                            "Multi-Volume Series Container -> {}",
                            parent_dir.display()
                        )],
                    });
                }
            }
        }

        // Only emit if there are >= 2 distinct discs/volumes (and at least 4 total tracks so 1-track compilation singles aren't grouped)
        if distinct_volumes.len() >= 2 && s_tracks.len() >= 4 && !ops.is_empty() {
            let id = blake3::hash(cluster_key.as_bytes()).to_hex()[..16].to_string();
            let display_container = artist_dir_opt
                .as_ref()
                .map(|a| format!("{a} / {series_parent}"))
                .unwrap_or_else(|| series_parent.clone());
            let summary_line = if is_multi_disc_single_folder {
                format!(
                    "Consolidate {} split CD/Disc folders ({} tracks) into ONE unified album & folder '/{}/' with '<Disc>-<Track>' filenames and Disc # 1..{} metadata",
                    distinct_volumes.len(),
                    ops.len(),
                    display_container,
                    max_disc_no
                )
            } else {
                format!(
                    "Group {} split volume folders ({} tracks) under '/{}/' while keeping each volume subfolder intact",
                    distinct_volumes.len(),
                    ops.len(),
                    display_container
                )
            };
            let english_album_hint = translate_japanese_music_terms_to_english(&series_parent);
            let english_artist_hint = translate_japanese_music_terms_to_english(&display_container);
            proposals.push(CollectionCoherenceProposal {
                id,
                cluster_key,
                mount_root,
                canonical_album: if is_multi_disc_single_folder {
                    format!("{} ({} Discs -> 1 Unified Folder)", series_parent, distinct_volumes.len())
                } else {
                    format!("{} ({} Volumes)", series_parent, distinct_volumes.len())
                },
                canonical_album_artist: display_container,
                english_album_hint,
                english_artist_hint,
                is_ost_or_compilation: artist_dir_opt.is_none(),
                consensus_year: None,
                total_tracks: s_tracks.len(),
                tracks_needing_update: ops.len(),
                missing_album_artist_count: 0,
                mismatched_album_artist_count: 0,
                missing_year_count: 0,
                missing_track_number_count: 0,
                missing_disc_number_count: if is_multi_disc_single_folder { ops.len() } else { 0 },
                missing_artwork_count: 0,
                has_artwork_donor: false,
                distinct_directories: distinct_dirs.len(),
                summary_line,
                sample_discrepancies: samples,
                align_metadata_operations: vec![],
                align_and_consolidate_top_level_operations: ops,
                align_and_consolidate_english_operations: vec![],
            });
        }
    }

    // Pass 3B: Game OST Franchise Siblings (e.g. grouping `Original Soundtrack`, `Gamerip`, and `SOUND & ART COLLECTION`)
    for ((mount_root, game_key), (game_title, distinct_editions, f_tracks)) in franchise_ost_groups {
        if distinct_editions.len() < 2 {
            continue;
        }
        let cluster_key = format!("ost_franchise|{mount_root}|{game_key}");
        if decisions.contains(&cluster_key) {
            continue;
        }
        let parent_dir = Path::new(&mount_root).join(sanitize_path_component(&game_title));
        let mut ops = Vec::new();
        let mut samples = Vec::new();
        let mut distinct_dirs = HashSet::new();

        for t in &f_tracks {
            if let Some(p) = Path::new(&t.path).parent() {
                distinct_dirs.insert(p.to_string_lossy().to_string());
            }
            let ed_subdir = parent_dir.join(sanitize_path_component(&t.album_title));
            let fname = Path::new(&t.path)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("track.mp3");
            let dst_path = ed_subdir.join(fname).to_string_lossy().to_string();
            if dst_path != t.path {
                if samples.len() < 8 {
                    samples.push(CollectionTrackDiscrepancy {
                        path: t.path.clone(),
                        title: format!("[{}] {}", t.album_title, t.title),
                        issues: vec![format!(
                            "Group under /{}/{}/",
                            sanitize_path_component(&game_title),
                            sanitize_path_component(&t.album_title)
                        )],
                    });
                }
                ops.push(StagedOperationInput {
                    kind: OperationKind::MoveRename,
                    mount_root: mount_root.clone(),
                    old_path: t.path.clone(),
                    new_path: Some(dst_path),
                    tag_patch: None,
                    tag_diffs: vec![],
                    old_art_summary: None,
                    new_art_summary: None,
                    signals: vec![format!(
                        "Group Game OST Collection under /{}/",
                        sanitize_path_component(&game_title)
                    )],
                });
            }
        }

        if !ops.is_empty() {
            let id = blake3::hash(cluster_key.as_bytes()).to_hex()[..16].to_string();
            let mut ed_list: Vec<String> = distinct_editions.into_iter().collect();
            ed_list.sort();
            let english_album_hint = translate_japanese_music_terms_to_english(&game_title);
            proposals.push(CollectionCoherenceProposal {
                id,
                cluster_key,
                mount_root,
                canonical_album: format!(
                    "{} ({} OST Collections)",
                    game_title,
                    ed_list.len()
                ),
                canonical_album_artist: game_title.clone(),
                english_album_hint: english_album_hint.clone(),
                english_artist_hint: english_album_hint,
                is_ost_or_compilation: true,
                consensus_year: None,
                total_tracks: f_tracks.len(),
                tracks_needing_update: ops.len(),
                missing_album_artist_count: 0,
                mismatched_album_artist_count: 0,
                missing_year_count: 0,
                missing_track_number_count: 0,
                missing_disc_number_count: 0,
                missing_artwork_count: 0,
                has_artwork_donor: false,
                distinct_directories: distinct_dirs.len(),
                summary_line: format!(
                    "Group {} related '{}' soundtrack folders ({}) into a single top-level '/{}/' parent folder",
                    distinct_dirs.len(),
                    game_title,
                    ed_list.join(" + "),
                    sanitize_path_component(&game_title)
                ),
                sample_discrepancies: samples,
                align_metadata_operations: vec![],
                align_and_consolidate_top_level_operations: ops,
                align_and_consolidate_english_operations: vec![],
            });
        }
    }

    // Pass 3: Related Top-Level OST Editions (e.g. `Game OST (Final)` -> nest inside `/Game OST/Game OST (Final)/`)
    let mut edition_groups: HashMap<(String, String), (String, Vec<&LocalTrackRecord>)> =
        HashMap::new();
    for t in tracks {
        if t.mount_root.trim().is_empty() {
            continue;
        }
        if let Some(base_parent) = extract_base_ost_edition_parent(&t.album_title) {
            let base_key = normalize_album_key(&base_parent);
            if let Some(canonical_base_title) =
                all_album_keys_on_mount.get(&(t.mount_root.clone(), base_key.clone()))
            {
                let entry = edition_groups
                    .entry((t.mount_root.clone(), base_key))
                    .or_insert_with(|| (canonical_base_title.clone(), Vec::new()));
                entry.1.push(t);
            }
        }
    }

    for ((mount_root, base_key), (base_title, ed_tracks)) in edition_groups {
        let cluster_key = format!("ost_edition|{mount_root}|{base_key}");
        if decisions.contains(&cluster_key) {
            continue;
        }
        let parent_dir = Path::new(&mount_root).join(sanitize_path_component(&base_title));
        let mut ops = Vec::new();
        let mut samples = Vec::new();
        let mut distinct_dirs = HashSet::new();

        for t in &ed_tracks {
            if let Some(p) = Path::new(&t.path).parent() {
                distinct_dirs.insert(p.to_string_lossy().to_string());
            }
            let ed_subdir = parent_dir.join(sanitize_path_component(&t.album_title));
            let fname = Path::new(&t.path)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("track.mp3");
            let dst_path = ed_subdir.join(fname).to_string_lossy().to_string();
            if dst_path != t.path {
                if samples.len() < 8 {
                    samples.push(CollectionTrackDiscrepancy {
                        path: t.path.clone(),
                        title: t.title.clone(),
                        issues: vec![format!(
                            "Group under /{}/{}/",
                            sanitize_path_component(&base_title),
                            sanitize_path_component(&t.album_title)
                        )],
                    });
                }
                ops.push(StagedOperationInput {
                    kind: OperationKind::MoveRename,
                    mount_root: mount_root.clone(),
                    old_path: t.path.clone(),
                    new_path: Some(dst_path),
                    tag_patch: None,
                    tag_diffs: vec![],
                    old_art_summary: None,
                    new_art_summary: None,
                    signals: vec![format!(
                        "Group Related OST Edition under /{}/",
                        sanitize_path_component(&base_title)
                    )],
                });
            }
        }

        if !ops.is_empty() {
            let id = blake3::hash(cluster_key.as_bytes()).to_hex()[..16].to_string();
            let edition_title = ed_tracks
                .first()
                .map(|t| t.album_title.clone())
                .unwrap_or_else(|| base_title.clone());
            let english_album_hint = translate_japanese_music_terms_to_english(&base_title);
            proposals.push(CollectionCoherenceProposal {
                id,
                cluster_key,
                mount_root,
                canonical_album: format!("{base_title} + {edition_title}"),
                canonical_album_artist: base_title.clone(),
                english_album_hint: english_album_hint.clone(),
                english_artist_hint: english_album_hint,
                is_ost_or_compilation: true,
                consensus_year: None,
                total_tracks: ed_tracks.len(),
                tracks_needing_update: ops.len(),
                missing_album_artist_count: 0,
                mismatched_album_artist_count: 0,
                missing_year_count: 0,
                missing_track_number_count: 0,
                missing_disc_number_count: 0,
                missing_artwork_count: 0,
                has_artwork_donor: false,
                distinct_directories: distinct_dirs.len() + 1,
                summary_line: format!(
                    "Group top-level '{}' ({} tracks) inside '/{}/{}/' so both '{}' directories share one top-level parent container",
                    edition_title,
                    ops.len(),
                    sanitize_path_component(&base_title),
                    sanitize_path_component(&edition_title),
                    base_title
                ),
                sample_discrepancies: samples,
                align_metadata_operations: vec![],
                align_and_consolidate_top_level_operations: ops,
                align_and_consolidate_english_operations: vec![],
            });
        }
    }

    proposals.sort_by_key(|p| {
        std::cmp::Reverse((
            p.tracks_needing_update,
            p.distinct_directories,
            p.total_tracks,
        ))
    });
    proposals
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coherence_auditor_aligns_album_artist_year_track_no_and_sibling_art() {
        let m = "/Music";
        let t1 = LocalTrackRecord {
            uri: "file:///Music/Band A/Arcade 3 OST/1-01 Intro.mp3".to_string(),
            path: "/Music/Band A/Arcade 3 OST/1-01 Intro.mp3".to_string(),
            mount_root: m.to_string(),
            album_id: None,
            title: "Intro".to_string(),
            artists_json: r#"["Band A"]"#.to_string(),
            album_title: "Arcade 3 OST".to_string(),
            album_artist: Some("Band A".to_string()),
            release_year: Some(2022),
            track_number: Some(1),
            disc_number: Some(1),
            duration_ms: 120_000,
            art_url: None,
            art_hash: Some("abcdef1234567890".to_string()),
            codec: "mp3".to_string(),
            file_mtime: None,
            file_size: None,
            source_origin: "direct_scan".to_string(),
        };
        let t2 = LocalTrackRecord {
            uri: "file:///Music/Band B/Arcade 3 OST/2-05 Boss.mp3".to_string(),
            path: "/Music/Band B/Arcade 3 OST/2-05 Boss.mp3".to_string(),
            artists_json: r#"["Band B"]"#.to_string(),
            album_artist: Some("Band B".to_string()),
            release_year: None,
            track_number: None,
            disc_number: None,
            art_hash: None,
            ..t1.clone()
        };
        let t3 = LocalTrackRecord {
            uri: "file:///Music/Band C/Arcade 3 OST/2-06 Finale.mp3".to_string(),
            path: "/Music/Band C/Arcade 3 OST/2-06 Finale.mp3".to_string(),
            artists_json: r#"["Band C"]"#.to_string(),
            album_artist: None,
            release_year: None,
            track_number: None,
            disc_number: None,
            art_hash: None,
            ..t1.clone()
        };

        let proposals = scan_collection_coherence(&[t1, t2, t3], &HashSet::new(), &HashMap::new());
        assert_eq!(proposals.len(), 1);
        let p = &proposals[0];
        assert!(p.is_ost_or_compilation);
        assert_eq!(p.consensus_year, Some(2022));
        assert!(p.has_artwork_donor);
        assert_eq!(p.tracks_needing_update, 3);
        assert_eq!(p.canonical_album_artist, "Arcade 3 OST");
        assert!(p
            .align_and_consolidate_top_level_operations
            .iter()
            .any(|op| op.new_path.as_deref() == Some("/Music/Arcade 3 OST/2-05 Boss.mp3")));
    }

    #[test]
    fn detects_composer_bucketed_ost_multi_volume_series_and_ost_editions() {
        let m = "/Music";
        let mk = |path: &str, title: &str, album: &str, aa: &str| LocalTrackRecord {
            uri: format!("file://{path}"),
            path: path.to_string(),
            mount_root: m.to_string(),
            album_id: None,
            title: title.to_string(),
            artists_json: format!(r#"["{aa}"]"#),
            album_title: album.to_string(),
            album_artist: Some(aa.to_string()),
            release_year: Some(2014),
            track_number: Some(1),
            disc_number: Some(1),
            duration_ms: 150_000,
            art_url: None,
            art_hash: Some("art123".to_string()),
            codec: "m4a".to_string(),
            file_mtime: None,
            file_size: None,
            source_origin: "direct_scan".to_string(),
        };

        let tracks = vec![
            // 1. OST bucketed under composer folder
            mk("/Music/Lead Composer/Fantasy Quest OST/01 Departure.m4a", "Departure", "Fantasy Quest OST", "Lead Composer"),
            mk("/Music/Lead Composer/Fantasy Quest OST/02 Keepers.m4a", "Keepers", "Fantasy Quest OST", "Lead Composer"),
            mk("/Music/Lead Composer/Fantasy Quest OST/03 Hub.m4a", "Hub", "Fantasy Quest OST", "Lead Composer"),
            // 2. Multi-Volume Series - Vol. A & Vol. B sitting at top level (>= 4 tracks total)
            mk("/Music/Arena Fighter OST - Vol. A_ Stage 1/01 Stage 1.mp3", "Stage 1", "Arena Fighter OST - Vol. A: Stage 1", "Arena Fighter OST - Vol. A: Stage 1"),
            mk("/Music/Arena Fighter OST - Vol. A_ Stage 1/02 Stage 2.mp3", "Stage 2", "Arena Fighter OST - Vol. A: Stage 1", "Arena Fighter OST - Vol. A: Stage 1"),
            mk("/Music/Arena Fighter OST - Vol. B_ Jungle/01 Jungle 1.mp3", "Jungle 1", "Arena Fighter OST - Vol. B: Jungle", "Arena Fighter OST - Vol. B: Jungle"),
            mk("/Music/Arena Fighter OST - Vol. B_ Jungle/02 Jungle 2.mp3", "Jungle 2", "Arena Fighter OST - Vol. B: Jungle", "Arena Fighter OST - Vol. B: Jungle"),
            // 3. Base OST + OST (Final) sitting as separate top-level folders
            mk("/Music/Shooter OST/01 Main Theme.mp3", "Main Theme", "Shooter OST", "Shooter OST"),
            mk("/Music/Shooter OST (Final)/01 Menu.mp3", "Menu", "Shooter OST (Final)", "Shooter OST (Final)"),
            // 4. Multi-Disc CD 1 & CD 2 -> Consolidate into 1 folder with `<D>-<TT>` filenames & unified Album tag!
            mk("/Music/RPG IV Original Soundtrack CD 1/01 Main Theme.mp3", "Main Theme", "RPG IV Original Soundtrack CD 1", "Sound Team"),
            mk("/Music/RPG IV Original Soundtrack CD 1/02 Battle.mp3", "Battle", "RPG IV Original Soundtrack CD 1", "Sound Team"),
            mk("/Music/RPG IV Original Soundtrack CD 2/2-01 City.mp3", "City", "RPG IV Original Soundtrack CD 2", "Sound Team"),
            mk("/Music/RPG IV Original Soundtrack CD 2/02 Dungeon.mp3", "Dungeon", "RPG IV Original Soundtrack CD 2", "Sound Team"),
        ];

        let proposals = scan_collection_coherence(&tracks, &HashSet::new(), &HashMap::new());

        // Check 1: Fantasy Quest OST is promoted from `/Lead Composer/Fantasy Quest OST/` to `/Fantasy Quest OST/` as a pure fast folder move (`tag_patch: None`)
        let fq = proposals
            .iter()
            .find(|p| p.canonical_album == "Fantasy Quest OST")
            .expect("Should detect OST under composer folder");
        assert!(fq.is_ost_or_compilation);
        let op0 = &fq.align_and_consolidate_top_level_operations[0];
        assert_eq!(
            op0.new_path.as_deref(),
            Some("/Music/Fantasy Quest OST/01 Departure.m4a")
        );
        assert!(
            op0.tag_patch.is_none(),
            "Pure folder re-parenting must keep tag_patch = None for O(1) directory rename"
        );

        // Check 2: Arena Fighter OST (2 Volumes) series container
        let series = proposals
            .iter()
            .find(|p| p.cluster_key.starts_with("series|") && p.canonical_album.contains("Arena Fighter OST"))
            .expect("Should detect multi-volume series");
        assert_eq!(
            series.align_and_consolidate_top_level_operations[0]
                .new_path
                .as_deref(),
            Some("/Music/Arena Fighter OST/Arena Fighter OST - Vol. A_ Stage 1/01 Stage 1.mp3")
        );

        // Check 4: Multi-Disc CD 1 & CD 2 consolidated into ONE folder `/Music/RPG IV Original Soundtrack/`
        let rpg = proposals
            .iter()
            .find(|p| p.cluster_key.starts_with("series|") && p.canonical_album.contains("RPG IV Original Soundtrack"))
            .expect("Should detect CD 1 & CD 2 consolidation");
        assert_eq!(
            rpg.align_and_consolidate_top_level_operations[0]
                .new_path
                .as_deref(),
            Some("/Music/RPG IV Original Soundtrack/1-01 Main Theme.mp3")
        );
        let rpg_patch = rpg.align_and_consolidate_top_level_operations[0]
            .tag_patch
            .as_ref()
            .unwrap();
        assert_eq!(
            rpg_patch.album.as_deref(),
            Some("RPG IV Original Soundtrack")
        );
        assert_eq!(rpg_patch.disc_number, Some(1));
        assert_eq!(rpg_patch.disc_total, Some(2));
        assert_eq!(
            rpg.align_and_consolidate_top_level_operations[3]
                .new_path
                .as_deref(),
            Some("/Music/RPG IV Original Soundtrack/2-02 Dungeon.mp3")
        );

        // Check 3: Shooter OST + Shooter OST (Final) grouped under `/Music/Shooter OST/`
        let ed = proposals
            .iter()
            .find(|p| p.cluster_key.starts_with("ost_edition|"))
            .expect("Should detect Base OST + OST (Final) edition pair");
        assert_eq!(
            ed.align_and_consolidate_top_level_operations[0]
                .new_path
                .as_deref(),
            Some("/Music/Shooter OST/Shooter OST (Final)/01 Menu.mp3")
        );
    }
}
