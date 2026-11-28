use crate::db::LocalTrackRecord;
use crate::tagging::canonicalize_cached_art_hash;
use anyhow::{Context, Result};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::time::Duration;
use unicode_normalization::UnicodeNormalization;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArtworkVariantInfo {
    pub canonical_hash: String,
    pub raw_hash: String,
    pub track_count: usize,
    pub sample_track_path: String,
    pub sample_track_title: String,
    pub is_majority: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollectionCatalogItem {
    pub id: String,
    pub mount_root: String,
    pub dir_path: String,
    pub relative_dir: String,
    pub album_title: String,
    pub album_artist: String,
    pub release_year: Option<i32>,
    /// `"missing"` | `"partial"` | `"mixed"` | `"ok"`
    pub year_status: String,
    pub missing_year_count: usize,
    pub distinct_years: Vec<i32>,
    pub year_outlier_track_paths: Vec<String>,
    pub track_count: usize,
    pub codecs: Vec<String>,
    /// `"missing"` | `"partial"` | `"mixed"` | `"ok"`
    pub art_status: String,
    pub missing_art_count: usize,
    pub distinct_art_count: usize,
    pub majority_art_hash: Option<String>,
    pub majority_canonical_hash: Option<String>,
    pub majority_sample_path: Option<String>,
    pub art_variants: Vec<ArtworkVariantInfo>,
    pub track_paths: Vec<String>,
    pub outlier_track_paths: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CollectionsCatalogReport {
    pub total_collections: usize,
    pub missing_art_collections: usize,
    pub partial_art_collections: usize,
    pub mixed_art_collections: usize,
    pub ok_collections: usize,
    pub missing_year_collections: usize,
    pub partial_year_collections: usize,
    pub mixed_year_collections: usize,
    pub ok_year_collections: usize,
    pub png_time_false_positives_filtered: usize,
    pub filtered_total: usize,
    pub collections: Vec<CollectionCatalogItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FetchedCoverImage {
    pub mime: String,
    pub data_url: String,
    pub byte_len: usize,
    pub staged_art_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoverArtCandidate {
    pub provider: String,
    pub provider_label: String,
    pub id: String,
    pub title: String,
    pub artist: String,
    pub year: Option<i32>,
    pub thumb_url: String,
    pub cover_url: String,
    pub resolution_hint: Option<String>,
    pub web_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MultiSourceCoverSearchResult {
    pub candidates: Vec<CoverArtCandidate>,
    pub sources_queried: Vec<String>,
    pub steamgriddb_configured: bool,
    pub discogs_authenticated: bool,
    pub vgmdb_search_url: String,
}

pub fn resolve_steamgriddb_api_key(override_key: Option<&str>) -> Option<String> {
    if let Some(k) = override_key {
        let trimmed = k.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    if let Ok(k) = std::env::var("STEAMGRIDDB_API_KEY") {
        let trimmed = k.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    crate::load_saved_api_keys().steamgriddb_api_key
}

fn dominant_non_empty<'a>(values: impl Iterator<Item = &'a str>) -> Option<String> {
    let mut counts: HashMap<&'a str, usize> = HashMap::new();
    for v in values {
        let trimmed = v.trim();
        if !trimmed.is_empty() {
            *counts.entry(trimmed).or_insert(0) += 1;
        }
    }
    counts
        .into_iter()
        .max_by(|(a_str, a_cnt), (b_str, b_cnt)| a_cnt.cmp(b_cnt).then_with(|| b_str.cmp(a_str)))
        .map(|(s, _)| s.to_string())
}

fn dominant_year(tracks: &[&LocalTrackRecord]) -> Option<i32> {
    let mut counts: HashMap<i32, usize> = HashMap::new();
    for t in tracks {
        if let Some(y) = t.release_year.filter(|&y| (1900..=2100).contains(&y)) {
            *counts.entry(y).or_insert(0) += 1;
        }
    }
    counts
        .into_iter()
        .max_by(|(ay, ac), (by, bc)| ac.cmp(bc).then_with(|| by.cmp(ay)))
        .map(|(y, _)| y)
}

fn compute_relative_dir(mount_root: &str, dir_path: &str) -> String {
    if mount_root.is_empty() {
        return dir_path.to_string();
    }
    if dir_path == mount_root {
        return "/".to_string();
    }
    dir_path
        .strip_prefix(mount_root)
        .map(|s| s.trim_start_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| dir_path.to_string())
}

fn non_empty_art_hash(t: &LocalTrackRecord) -> Option<String> {
    if let Some(ref h) = t.art_hash {
        let trimmed = h.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    if let Some(h) = crate::imp_bridge::extract_art_hash_from_url(t.art_url.as_deref()) {
        return Some(h);
    }
    None
}

/// Groups cached tracks by `(mount_root, parent_dir)`, canonicalizes PNG artwork hashes
/// (`tIME`-chunk insensitive), and classifies every collection's artwork state.
pub fn build_collections_catalog(tracks: &[LocalTrackRecord]) -> CollectionsCatalogReport {
    let mut by_dir: HashMap<(String, String), Vec<&LocalTrackRecord>> = HashMap::new();
    for t in tracks {
        if t.path.trim().is_empty() {
            continue;
        }
        let parent: String = Path::new(&t.path)
            .parent()
            .map(|p| p.to_string_lossy().nfc().collect())
            .unwrap_or_default();
        if parent.is_empty() {
            continue;
        }
        by_dir
            .entry((t.mount_root.clone(), parent))
            .or_default()
            .push(t);
    }

    let mut memo: HashMap<String, String> = HashMap::new();
    let mut report = CollectionsCatalogReport::default();

    for ((mount_root, dir_path), mut group_tracks) in by_dir {
        group_tracks.sort_by(|a, b| {
            a.disc_number
                .unwrap_or(1)
                .cmp(&b.disc_number.unwrap_or(1))
                .then_with(|| {
                    a.track_number
                        .unwrap_or(u32::MAX)
                        .cmp(&b.track_number.unwrap_or(u32::MAX))
                })
                .then_with(|| a.path.cmp(&b.path))
        });

        let dir_leaf = Path::new(&dir_path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("Unknown Album");
        let album_title = dominant_non_empty(group_tracks.iter().map(|t| t.album_title.as_str()))
            .unwrap_or_else(|| dir_leaf.to_string());
        let album_artist = dominant_non_empty(
            group_tracks
                .iter()
                .filter_map(|t| t.album_artist.as_deref()),
        )
        .or_else(|| {
            let effs: Vec<String> = group_tracks.iter().map(|t| t.effective_artist()).collect();
            dominant_non_empty(effs.iter().map(|s| s.as_str()))
        })
        .unwrap_or_else(|| "Unknown Artist".to_string());

        let release_year = dominant_year(&group_tracks);
        let mut distinct_years_set: BTreeSet<i32> = BTreeSet::new();
        let mut missing_year_count = 0usize;
        for t in &group_tracks {
            if let Some(y) = t.release_year.filter(|&y| (1900..=2100).contains(&y)) {
                distinct_years_set.insert(y);
            } else {
                missing_year_count += 1;
            }
        }
        let distinct_years: Vec<i32> = distinct_years_set.into_iter().collect();
        let year_status = if distinct_years.is_empty() {
            report.missing_year_collections += 1;
            "missing".to_string()
        } else if distinct_years.len() > 1 {
            report.mixed_year_collections += 1;
            "mixed".to_string()
        } else if missing_year_count > 0 {
            report.partial_year_collections += 1;
            "partial".to_string()
        } else {
            report.ok_year_collections += 1;
            "ok".to_string()
        };
        let year_outlier_track_paths: Vec<String> = match release_year {
            Some(dom_y) => group_tracks
                .iter()
                .filter_map(|t| match t.release_year.filter(|&y| (1900..=2100).contains(&y)) {
                    Some(y) if y == dom_y => None,
                    _ => Some(t.path.clone()),
                })
                .collect(),
            None => Vec::new(),
        };

        let codecs: Vec<String> = group_tracks
            .iter()
            .map(|t| t.codec.trim().to_ascii_uppercase())
            .filter(|c| !c.is_empty())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        let mut raw_hashes = std::collections::HashSet::new();
        let mut missing_art_count = 0usize;
        // canonical_hash -> (raw_hash_counts, sample_path, sample_title, total_count)
        let mut variant_accum: HashMap<String, (HashMap<String, usize>, String, String, usize)> =
            HashMap::new();
        let mut track_canon_hashes: Vec<Option<String>> = Vec::with_capacity(group_tracks.len());

        for t in &group_tracks {
            if let Some(raw_h) = non_empty_art_hash(t) {
                raw_hashes.insert(raw_h.clone());
                let canon = canonicalize_cached_art_hash(&raw_h, &mut memo);
                let canon_key = if canon.is_empty() {
                    raw_h.clone()
                } else {
                    canon
                };
                track_canon_hashes.push(Some(canon_key.clone()));
                let entry = variant_accum.entry(canon_key).or_insert_with(|| {
                    (
                        HashMap::new(),
                        t.path.clone(),
                        t.title.clone(),
                        0usize,
                    )
                });
                *entry.0.entry(raw_h).or_insert(0) += 1;
                entry.3 += 1;
            } else {
                missing_art_count += 1;
                track_canon_hashes.push(None);
            }
        }

        if raw_hashes.len() > 1 && variant_accum.len() == 1 {
            report.png_time_false_positives_filtered += 1;
        }

        let mut art_variants: Vec<ArtworkVariantInfo> = variant_accum
            .into_iter()
            .map(
                |(canonical_hash, (raw_counts, sample_track_path, sample_track_title, track_count))| {
                    let best_raw = raw_counts
                        .into_iter()
                        .max_by(|(ra, ca), (rb, cb)| ca.cmp(cb).then_with(|| rb.cmp(ra)))
                        .map(|(r, _)| r)
                        .unwrap_or_else(|| canonical_hash.clone());
                    ArtworkVariantInfo {
                        canonical_hash,
                        raw_hash: best_raw,
                        track_count,
                        sample_track_path,
                        sample_track_title,
                        is_majority: false,
                    }
                },
            )
            .collect();

        art_variants.sort_by(|a, b| {
            b.track_count
                .cmp(&a.track_count)
                .then_with(|| a.canonical_hash.cmp(&b.canonical_hash))
        });

        if let Some(first) = art_variants.first_mut() {
            first.is_majority = true;
        }

        let majority_art_hash = art_variants.first().map(|v| v.raw_hash.clone());
        let majority_canonical_hash = art_variants.first().map(|v| v.canonical_hash.clone());
        let majority_sample_path = art_variants.first().map(|v| v.sample_track_path.clone());

        let art_status = if art_variants.is_empty() {
            report.missing_art_collections += 1;
            "missing".to_string()
        } else if art_variants.len() > 1 {
            report.mixed_art_collections += 1;
            "mixed".to_string()
        } else if missing_art_count > 0 {
            report.partial_art_collections += 1;
            "partial".to_string()
        } else {
            report.ok_collections += 1;
            "ok".to_string()
        };

        let track_paths: Vec<String> = group_tracks.iter().map(|t| t.path.clone()).collect();
        let outlier_track_paths: Vec<String> = match majority_canonical_hash.as_deref() {
            Some(maj) => group_tracks
                .iter()
                .zip(track_canon_hashes.iter())
                .filter_map(|(t, c)| match c.as_deref() {
                    Some(h) if h == maj => None,
                    _ => Some(t.path.clone()),
                })
                .collect(),
            None => Vec::new(),
        };

        let id_input = format!("{mount_root}::{dir_path}");
        let id = blake3::hash(id_input.as_bytes()).to_hex()[..16].to_string();

        report.collections.push(CollectionCatalogItem {
            id,
            mount_root: mount_root.clone(),
            relative_dir: compute_relative_dir(&mount_root, &dir_path),
            dir_path,
            album_title,
            album_artist,
            release_year,
            year_status,
            missing_year_count,
            distinct_years,
            year_outlier_track_paths,
            track_count: group_tracks.len(),
            codecs,
            art_status,
            missing_art_count,
            distinct_art_count: art_variants.len(),
            majority_art_hash,
            majority_canonical_hash,
            majority_sample_path,
            art_variants,
            track_paths,
            outlier_track_paths,
        });
    }

    report.total_collections = report.collections.len();
    report.filtered_total = report.collections.len();
    report
}

fn status_priority(status: &str) -> u8 {
    match status {
        "mixed" => 0,
        "partial" => 1,
        "missing" => 2,
        _ => 3,
    }
}

/// Applies filter (`all`, `needs_art`, `missing`, `partial`, `mixed`, `ok`, `missing_year`, `mixed_year`, `needs_year`),
/// substring search, sort (`tracks_desc`, `alpha`), and pagination while keeping top-level summary counts intact.
pub fn filter_and_paginate_catalog(
    mut report: CollectionsCatalogReport,
    filter: &str,
    search: &str,
    sort: &str,
    limit: usize,
    offset: usize,
) -> CollectionsCatalogReport {
    let f = filter.trim().to_ascii_lowercase();
    let q = search.trim().to_ascii_lowercase();
    let s = sort.trim().to_ascii_lowercase();

    let mut filtered: Vec<CollectionCatalogItem> = report
        .collections
        .into_iter()
        .filter(|c| {
            let status_ok = match f.as_str() {
                "missing" => c.art_status == "missing",
                "partial" => c.art_status == "partial",
                "mixed" => c.art_status == "mixed",
                "ok" => c.art_status == "ok",
                "needs_art" => c.art_status != "ok",
                "missing_year" => c.year_status == "missing",
                "mixed_year" => c.year_status == "mixed" || c.year_status == "partial",
                "needs_year" => c.year_status != "ok",
                _ => true,
            };
            if !status_ok {
                return false;
            }
            if !q.is_empty() {
                let in_title = c.album_title.to_ascii_lowercase().contains(&q);
                let in_artist = c.album_artist.to_ascii_lowercase().contains(&q);
                let in_dir = c.relative_dir.to_ascii_lowercase().contains(&q);
                if !in_title && !in_artist && !in_dir {
                    return false;
                }
            }
            true
        })
        .collect();

    if s == "alpha" {
        filtered.sort_by(|a, b| {
            a.album_title
                .to_ascii_lowercase()
                .cmp(&b.album_title.to_ascii_lowercase())
                .then_with(|| a.album_artist.cmp(&b.album_artist))
        });
    } else {
        let prioritize_issues = f == "all" || f.is_empty() || f == "needs_art";
        filtered.sort_by(|a, b| {
            let prio_cmp = if prioritize_issues {
                status_priority(&a.art_status).cmp(&status_priority(&b.art_status))
            } else {
                std::cmp::Ordering::Equal
            };
            prio_cmp
                .then_with(|| b.track_count.cmp(&a.track_count))
                .then_with(|| {
                    a.album_title
                        .to_ascii_lowercase()
                        .cmp(&b.album_title.to_ascii_lowercase())
                })
        });
    }

    report.filtered_total = filtered.len();
    let safe_limit = limit.clamp(1, 500);
    let end = offset.saturating_add(safe_limit).min(filtered.len());
    report.collections = if offset < filtered.len() {
        filtered[offset..end].to_vec()
    } else {
        Vec::new()
    };
    report
}

pub fn detect_cover_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else if bytes.starts_with(b"GIF8") {
        Some("image/gif")
    } else {
        None
    }
}

/// Fetches a remote HTTP(S) cover image safely (10 MB max, validated image magic bytes)
/// and returns a ready-to-embed `data:<mime>;base64,...` payload.
pub async fn fetch_remote_cover_image(url: &str) -> Result<FetchedCoverImage> {
    let trimmed = url.trim();
    if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
        anyhow::bail!("Image URL must start with http:// or https://");
    }

    const MAX_BYTES: usize = 10 * 1024 * 1024;
    let client = reqwest::Client::builder()
        .user_agent("ImpLibrarian/0.1 (+https://github.com/niiiitz/imp)")
        .timeout(Duration::from_secs(15))
        .build()?;

    let resp = client
        .get(trimmed)
        .send()
        .await
        .with_context(|| format!("Failed to fetch cover image from {trimmed}"))?;

    if !resp.status().is_success() {
        anyhow::bail!("Cover image request returned HTTP {}", resp.status());
    }
    if let Some(cl) = resp.content_length() {
        if cl as usize > MAX_BYTES {
            anyhow::bail!("Cover image exceeds 10 MB safety limit");
        }
    }

    let bytes = resp.bytes().await?;
    if bytes.is_empty() {
        anyhow::bail!("Remote image response was empty");
    }
    if bytes.len() > MAX_BYTES {
        anyhow::bail!("Cover image exceeds 10 MB safety limit");
    }

    let mime = detect_cover_image_mime(&bytes)
        .context("Downloaded payload is not a valid PNG, JPEG, WebP, or GIF image")?;
    let staged_art_path = crate::tagging::save_staged_artwork_blob(&bytes, mime)?;
    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);

    Ok(FetchedCoverImage {
        mime: mime.to_string(),
        data_url: format!("data:{mime};base64,{b64}"),
        byte_len: bytes.len(),
        staged_art_path,
    })
}

/// Validates and stores a local data-URL cover image to `staged_art` on local SSD.
pub fn stage_data_url_cover_image(
    data_url: &str,
    mime_hint: Option<&str>,
) -> Result<FetchedCoverImage> {
    const MAX_BYTES: usize = 10 * 1024 * 1024;
    let bytes = crate::tagging::decode_data_or_base64(data_url)?;
    if bytes.len() > MAX_BYTES {
        anyhow::bail!("Cover image exceeds 10 MB safety limit");
    }
    let mime = detect_cover_image_mime(&bytes)
        .or_else(|| {
            mime_hint
                .map(str::trim)
                .filter(|m| m.starts_with("image/"))
        })
        .context("Uploaded payload is not a valid PNG, JPEG, WebP, or GIF image")?;
    let staged_art_path = crate::tagging::save_staged_artwork_blob(&bytes, mime)?;
    Ok(FetchedCoverImage {
        mime: mime.to_string(),
        data_url: String::new(),
        byte_len: bytes.len(),
        staged_art_path,
    })
}

/// Strips soundtrack/gamerip noise and bracketed tags so game art searches (SteamGridDB)
/// match the underlying game title cleanly.
pub fn strip_vgm_noise_for_game_search(raw: &str) -> String {
    let mut no_brackets = String::with_capacity(raw.len());
    let mut paren_depth = 0usize;
    let mut square_depth = 0usize;
    for ch in raw.chars() {
        match ch {
            '(' => paren_depth += 1,
            ')' => paren_depth = paren_depth.saturating_sub(1),
            '[' => square_depth += 1,
            ']' => square_depth = square_depth.saturating_sub(1),
            _ if paren_depth == 0 && square_depth == 0 => no_brackets.push(ch),
            _ => {}
        }
    }

    let mut cleaned = no_brackets.replace(':', " ").replace(" - ", " ");
    let noise_phrases = [
        "complete music works",
        "original sound version",
        "original soundtrack",
        "sound & art collection",
        "sound selection",
        "sound collection",
        "music collection",
        "soundtrack",
        "game rip",
        "gamerip",
        "ost",
        "disk1",
        "disk 1",
        "disc 1",
    ];
    for phrase in noise_phrases {
        let lower = cleaned.to_ascii_lowercase();
        if let Some(idx) = lower.find(phrase) {
            let mut next = String::with_capacity(cleaned.len());
            next.push_str(&cleaned[..idx]);
            next.push(' ');
            next.push_str(&cleaned[idx + phrase.len()..]);
            cleaned = next;
        }
    }

    let final_str = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if final_str.trim().len() >= 2 {
        final_str
    } else {
        raw.trim().to_string()
    }
}

fn parse_itunes_results(
    json: &serde_json::Value,
    provider: &str,
    provider_label: &str,
) -> Vec<CoverArtCandidate> {
    let Some(items) = json.get("results").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let id = item
            .get("collectionId")
            .and_then(|v| v.as_u64())
            .map(|n| n.to_string())
            .unwrap_or_default();
        let title = item
            .get("collectionName")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let artist = item
            .get("artistName")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let raw_art = item
            .get("artworkUrl100")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if title.is_empty() || raw_art.is_empty() {
            continue;
        }
        let thumb_url = raw_art
            .replace("100x100bb", "300x300bb")
            .replace("100x100-75", "300x300bb");
        let cover_url = raw_art
            .replace("100x100bb", "1200x1200bb")
            .replace("100x100-75", "1200x1200bb");
        let year = item
            .get("releaseDate")
            .and_then(|v| v.as_str())
            .and_then(|s| s.get(..4))
            .and_then(|y| y.parse::<i32>().ok());
        let web_url = item
            .get("collectionViewUrl")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned);

        out.push(CoverArtCandidate {
            provider: provider.to_string(),
            provider_label: provider_label.to_string(),
            id: if id.is_empty() { title.clone() } else { id },
            title,
            artist,
            year,
            thumb_url,
            cover_url,
            resolution_hint: Some("1200×1200".to_string()),
            web_url,
        });
    }
    out
}

fn parse_deezer_results(json: &serde_json::Value) -> Vec<CoverArtCandidate> {
    let Some(items) = json.get("data").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let id = item
            .get("id")
            .and_then(|v| v.as_u64())
            .map(|n| n.to_string())
            .unwrap_or_default();
        let title = item
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let artist = item
            .get("artist")
            .and_then(|a| a.get("name"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let cover_url = item
            .get("cover_xl")
            .or_else(|| item.get("cover_big"))
            .or_else(|| item.get("cover_medium"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let thumb_url = item
            .get("cover_medium")
            .or_else(|| item.get("cover_big"))
            .and_then(|v| v.as_str())
            .unwrap_or(&cover_url)
            .trim()
            .to_string();
        if title.is_empty() || cover_url.is_empty() {
            continue;
        }
        let web_url = item
            .get("link")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned);

        out.push(CoverArtCandidate {
            provider: "deezer".to_string(),
            provider_label: "Deezer".to_string(),
            id: if id.is_empty() { title.clone() } else { id },
            title,
            artist,
            year: None,
            thumb_url,
            cover_url,
            resolution_hint: Some("1000×1000".to_string()),
            web_url,
        });
    }
    out
}

fn parse_steamgriddb_assets(
    json: &serde_json::Value,
    game_name: &str,
    kind_label: &str,
) -> Vec<CoverArtCandidate> {
    let Some(items) = json.get("data").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let mime = item.get("mime").and_then(|v| v.as_str()).unwrap_or("");
        let cover_url = item
            .get("url")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if cover_url.is_empty()
            || mime.eq_ignore_ascii_case("image/vnd.microsoft.icon")
            || cover_url.to_ascii_lowercase().ends_with(".ico")
        {
            continue;
        }
        let thumb_url = item
            .get("thumb")
            .and_then(|v| v.as_str())
            .unwrap_or(&cover_url)
            .trim()
            .to_string();
        let id = item
            .get("id")
            .and_then(|v| v.as_u64())
            .map(|n| n.to_string())
            .unwrap_or_default();
        let w = item.get("width").and_then(|v| v.as_u64());
        let h = item.get("height").and_then(|v| v.as_u64());
        let res_hint = match (w, h) {
            (Some(w), Some(h)) => Some(format!("{w}×{h} {kind_label}")),
            _ => Some(kind_label.to_string()),
        };

        out.push(CoverArtCandidate {
            provider: "steamgriddb".to_string(),
            provider_label: "SteamGridDB".to_string(),
            id: if id.is_empty() { cover_url.clone() } else { id },
            title: game_name.to_string(),
            artist: kind_label.to_string(),
            year: None,
            thumb_url,
            cover_url,
            resolution_hint: res_hint,
            web_url: Some("https://www.steamgriddb.com".to_string()),
        });
    }
    out
}

async fn search_itunes(
    client: &reqwest::Client,
    query: &str,
    country: &str,
    provider: &str,
    provider_label: &str,
) -> Vec<CoverArtCandidate> {
    let Ok(resp) = client
        .get("https://itunes.apple.com/search")
        .query(&[
            ("term", query),
            ("entity", "album"),
            ("country", country),
            ("limit", "6"),
        ])
        .send()
        .await
    else {
        return Vec::new();
    };
    if !resp.status().is_success() {
        return Vec::new();
    }
    let Ok(json) = resp.json::<serde_json::Value>().await else {
        return Vec::new();
    };
    parse_itunes_results(&json, provider, provider_label)
}

async fn search_deezer(client: &reqwest::Client, query: &str) -> Vec<CoverArtCandidate> {
    let Ok(resp) = client
        .get("https://api.deezer.com/search/album")
        .query(&[("q", query), ("limit", "6")])
        .send()
        .await
    else {
        return Vec::new();
    };
    if !resp.status().is_success() {
        return Vec::new();
    }
    let Ok(json) = resp.json::<serde_json::Value>().await else {
        return Vec::new();
    };
    parse_deezer_results(&json)
}

async fn search_steamgriddb(
    client: &reqwest::Client,
    raw_query: &str,
    api_key: &str,
) -> Vec<CoverArtCandidate> {
    let clean_game = strip_vgm_noise_for_game_search(raw_query);
    let encoded_term: String =
        url::form_urlencoded::byte_serialize(clean_game.as_bytes()).collect();
    let ac_url = format!("https://www.steamgriddb.com/api/v2/search/autocomplete/{encoded_term}");
    let auth_header = format!("Bearer {api_key}");

    let Ok(resp) = client
        .get(&ac_url)
        .header("Authorization", &auth_header)
        .send()
        .await
    else {
        return Vec::new();
    };
    if !resp.status().is_success() {
        return Vec::new();
    }
    let Ok(json) = resp.json::<serde_json::Value>().await else {
        return Vec::new();
    };
    let Some(games) = json.get("data").and_then(|v| v.as_array()) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for game in games.iter().take(2) {
        let Some(gid) = game.get("id").and_then(|v| v.as_u64()) else {
            continue;
        };
        let gname = game
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or(&clean_game)
            .to_string();

        let grids_url = format!(
            "https://www.steamgriddb.com/api/v2/grids/game/{gid}?dimensions=1024x1024,512x512"
        );
        let icons_url = format!("https://www.steamgriddb.com/api/v2/icons/game/{gid}");

        let (grids_res, icons_res) = tokio::join!(
            client
                .get(&grids_url)
                .header("Authorization", &auth_header)
                .send(),
            client
                .get(&icons_url)
                .header("Authorization", &auth_header)
                .send(),
        );

        if let Ok(r) = grids_res {
            if r.status().is_success() {
                if let Ok(j) = r.json::<serde_json::Value>().await {
                    out.extend(parse_steamgriddb_assets(&j, &gname, "Square Grid"));
                }
            }
        }
        if let Ok(r) = icons_res {
            if r.status().is_success() {
                if let Ok(j) = r.json::<serde_json::Value>().await {
                    out.extend(parse_steamgriddb_assets(&j, &gname, "Game Icon"));
                }
            }
        }
        if out.len() >= 6 {
            break;
        }
    }
    out.truncate(6);
    out
}

pub use crate::internet_archive::{
    parse_archive_org_identifier, parse_archive_search_docs, pick_best_archive_cover_file,
    sanitize_archive_lucene_terms, search_internet_archive,
};

/// Strips a leading `artist` prefix from `query` when combined searches (e.g., studio + OST title)
/// miss catalog matches keyed purely by title.
pub fn strip_leading_artist_from_query(query: &str, artist: Option<&str>) -> Option<String> {
    let q = query.trim();
    let art = artist?.trim();
    if art.len() < 2 || q.len() <= art.len() {
        return None;
    }
    let q_low = q.to_ascii_lowercase();
    let a_low = art.to_ascii_lowercase();
    if !q_low.starts_with(&a_low) {
        return None;
    }
    let rest = q[art.len()..]
        .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '-' | ':' | '/'))
        .trim();
    if rest.len() >= 2 && rest.to_ascii_lowercase() != q_low {
        Some(rest.to_string())
    } else {
        None
    }
}

/// Concurrently queries iTunes (US + JP), Deezer, Internet Archive, optional SteamGridDB, and Discogs/MusicBrainz
/// for high-resolution square cover art candidates, plus returns a safe VGMdb browser search URL.
pub async fn search_multi_source_covers(
    query: &str,
    artist: Option<&str>,
    discogs_token: Option<&str>,
) -> MultiSourceCoverSearchResult {
    let trimmed = query.trim();
    let fallback_title = strip_leading_artist_from_query(trimmed, artist).or_else(|| {
        let stripped = strip_vgm_noise_for_game_search(trimmed);
        (stripped.len() >= 3 && stripped != trimmed).then_some(stripped)
    });
    let encoded_vgmdb: String = url::form_urlencoded::byte_serialize(trimmed.as_bytes()).collect();
    let vgmdb_search_url = format!("https://vgmdb.net/search?q={encoded_vgmdb}");

    let steam_key = resolve_steamgriddb_api_key(None);
    let steamgriddb_configured = steam_key.is_some();
    let discogs_authenticated = crate::discogs::resolve_discogs_token(discogs_token).is_some();

    let mut sources_queried = vec![
        "iTunes US".to_string(),
        "iTunes JP".to_string(),
        "Deezer".to_string(),
        "Internet Archive".to_string(),
        if discogs_authenticated {
            "Discogs + MusicBrainz".to_string()
        } else {
            "MusicBrainz".to_string()
        },
    ];
    if steamgriddb_configured {
        sources_queried.insert(0, "SteamGridDB".to_string());
    }

    let client = match reqwest::Client::builder()
        .user_agent("ImpLibrarian/0.1 (+https://github.com/niiiitz/imp)")
        .timeout(Duration::from_secs(10))
        .build()
    {
        Ok(c) => c,
        Err(_) => {
            return MultiSourceCoverSearchResult {
                candidates: Vec::new(),
                sources_queried,
                steamgriddb_configured,
                discogs_authenticated,
                vgmdb_search_url,
            };
        }
    };

    let (mut us_res, mut jp_res, dz_res, ia_res, sg_res, catalog_res) = tokio::join!(
        search_itunes(&client, trimmed, "us", "itunes_us", "iTunes US"),
        search_itunes(&client, trimmed, "jp", "itunes_jp", "iTunes JP"),
        search_deezer(&client, trimmed),
        search_internet_archive(&client, trimmed, fallback_title.as_deref()),
        async {
            if let Some(ref k) = steam_key {
                search_steamgriddb(&client, trimmed, k).await
            } else {
                Vec::new()
            }
        },
        async {
            tokio::time::timeout(
                Duration::from_secs(8),
                crate::discogs::search_collection_releases(trimmed, artist, discogs_token),
            )
            .await
            .ok()
            .and_then(|r| r.ok())
        },
    );

    if us_res.is_empty() && jp_res.is_empty() {
        if let Some(ref ft) = fallback_title {
            let (fu, fj) = tokio::join!(
                search_itunes(&client, ft, "us", "itunes_us", "iTunes US"),
                search_itunes(&client, ft, "jp", "itunes_jp", "iTunes JP"),
            );
            us_res = fu;
            jp_res = fj;
        }
    }

    let mut seen_itunes_ids = std::collections::HashSet::new();
    let mut seen_cover_urls = std::collections::HashSet::new();
    let mut candidates = Vec::new();

    let mut push_unique = |cand: CoverArtCandidate| {
        if cand.cover_url.is_empty() || !seen_cover_urls.insert(cand.cover_url.clone()) {
            return;
        }
        candidates.push(cand);
    };

    for c in sg_res {
        push_unique(c);
    }
    for c in us_res {
        seen_itunes_ids.insert(c.id.clone());
        push_unique(c);
    }
    for c in jp_res {
        if !seen_itunes_ids.contains(&c.id) {
            push_unique(c);
        }
    }
    for c in dz_res {
        push_unique(c);
    }
    for c in ia_res {
        push_unique(c);
    }
    if let Some(releases) = catalog_res {
        for r in releases {
            let Some(cover_url) = r.cover_url.clone().or_else(|| r.thumb_url.clone()) else {
                continue;
            };
            let thumb_url = r.thumb_url.clone().unwrap_or_else(|| cover_url.clone());
            let (provider, provider_label) = if r.provider == "discogs" {
                ("discogs".to_string(), "Discogs".to_string())
            } else {
                ("musicbrainz".to_string(), "MusicBrainz".to_string())
            };
            push_unique(CoverArtCandidate {
                provider,
                provider_label,
                id: r.release_id,
                title: r.title,
                artist: r.album_artist,
                year: r.year.map(|y| y as i32),
                thumb_url,
                cover_url,
                resolution_hint: None,
                web_url: Some(r.web_url),
            });
        }
    }

    MultiSourceCoverSearchResult {
        candidates,
        sources_queried,
        steamgriddb_configured,
        discogs_authenticated,
        vgmdb_search_url,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchYearMatch {
    pub collection_id: String,
    pub mount_root: String,
    pub dir_path: String,
    pub relative_dir: String,
    pub album_title: String,
    pub album_artist: String,
    pub track_count: usize,
    pub track_paths: Vec<String>,
    pub matched_year: i32,
    pub matched_title: String,
    pub matched_artist: String,
    pub provider: String,
    pub provider_label: String,
    pub confidence: f32,
    pub high_confidence: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BatchYearLookupProgress {
    pub active: bool,
    pub total_collections: usize,
    pub processed_collections: usize,
    pub matched_count: usize,
    pub high_confidence_count: usize,
    pub current_album: String,
    pub message: String,
    pub matches: Vec<BatchYearMatch>,
}

static BATCH_YEAR_PROGRESS: std::sync::OnceLock<std::sync::Mutex<BatchYearLookupProgress>> =
    std::sync::OnceLock::new();
static BATCH_YEAR_CANCEL: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn batch_year_lock() -> &'static std::sync::Mutex<BatchYearLookupProgress> {
    BATCH_YEAR_PROGRESS.get_or_init(|| std::sync::Mutex::new(BatchYearLookupProgress::default()))
}

pub fn get_batch_year_lookup_progress() -> BatchYearLookupProgress {
    batch_year_lock()
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default()
}

pub fn stop_batch_year_lookup() -> BatchYearLookupProgress {
    BATCH_YEAR_CANCEL.store(true, std::sync::atomic::Ordering::SeqCst);
    if let Ok(mut g) = batch_year_lock().lock() {
        g.active = false;
        g.message = format!(
            "Stopped after {}/{} collections ({} matched, {} high-confidence).",
            g.processed_collections, g.total_collections, g.matched_count, g.high_confidence_count
        );
        return g.clone();
    }
    BatchYearLookupProgress::default()
}

fn word_token_similarity(raw_a: &str, raw_b: &str) -> f32 {
    let tok = |s: &str| -> std::collections::HashSet<String> {
        s.to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(ToOwned::to_owned)
            .collect()
    };
    let set_a = tok(raw_a);
    let set_b = tok(raw_b);
    if set_a.is_empty() || set_b.is_empty() {
        return 0.0;
    }
    let inter = set_a.intersection(&set_b).count() as f32;
    let union = set_a.union(&set_b).count() as f32;
    if union == 0.0 {
        0.0
    } else {
        inter / union
    }
}

fn field_similarity(raw_a: &str, key_a: &str, raw_b: &str, key_b: &str) -> f32 {
    if key_a.is_empty() || key_b.is_empty() {
        return 0.0;
    }
    if key_a == key_b {
        return 1.0;
    }
    let jaccard = word_token_similarity(raw_a, raw_b);
    let contained = (key_a.contains(key_b) || key_b.contains(key_a))
        && key_a.len().min(key_b.len()) >= 4;
    if contained {
        jaccard.max(0.82)
    } else {
        jaccard
    }
}

fn is_generic_or_self_artist(album_artist: &str, album_title: &str) -> bool {
    let art_key = crate::artist_containers::canonicalize_artist_key(album_artist);
    let alb_key = crate::artist_containers::canonicalize_artist_key(album_title);
    art_key.is_empty()
        || art_key == "variousartists"
        || art_key == "variousartist"
        || art_key == "unknownartist"
        || art_key == "soundtracks"
        || art_key == "soundtrack"
        || (!alb_key.is_empty() && art_key == alb_key)
}

/// Scores how well a remote release candidate matches a local collection's title, artist, and valid year.
/// Returns a confidence in `[0.0, 1.0]` (`0.0` when year is missing/invalid or title is unrelated).
pub fn score_year_candidate(
    album_title: &str,
    album_artist: &str,
    cand_title: &str,
    cand_artist: &str,
    cand_year: Option<i32>,
) -> f32 {
    let Some(y) = cand_year else {
        return 0.0;
    };
    if !(1900..=2100).contains(&y) {
        return 0.0;
    }
    let alb_norm = crate::consolidation::normalize_album_key(album_title);
    let cand_alb_norm = crate::consolidation::normalize_album_key(cand_title);
    let title_sim = field_similarity(album_title, &alb_norm, cand_title, &cand_alb_norm);
    if title_sim < 0.35 {
        return 0.0;
    }

    if is_generic_or_self_artist(album_artist, album_title) {
        if alb_norm == cand_alb_norm {
            return 0.90;
        }
        return (title_sim * 0.88).clamp(0.0, 0.88);
    }

    let art_norm = crate::artist_containers::canonicalize_artist_key(album_artist);
    let cand_art_norm = crate::artist_containers::canonicalize_artist_key(cand_artist);
    let art_sim = field_similarity(album_artist, &art_norm, cand_artist, &cand_art_norm);
    (0.65 * title_sim + 0.35 * art_sim).clamp(0.0, 1.0)
}

/// Starts a background job looking up release years for collections with `year_status == "missing"`.
/// Never modifies files directly; matched results are staged explicitly by the user.
pub fn start_batch_year_lookup(
    tracks: Vec<LocalTrackRecord>,
    max_collections: usize,
    search_filter: Option<String>,
    discogs_token: Option<String>,
) -> BatchYearLookupProgress {
    use std::sync::atomic::Ordering;

    BATCH_YEAR_CANCEL.store(true, Ordering::SeqCst);

    let report = build_collections_catalog(&tracks);
    let q = search_filter
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .to_ascii_lowercase();
    let mut targets: Vec<CollectionCatalogItem> = report
        .collections
        .into_iter()
        .filter(|c| {
            if c.year_status != "missing" {
                return false;
            }
            if q.is_empty() {
                return true;
            }
            c.album_title.to_ascii_lowercase().contains(&q)
                || c.album_artist.to_ascii_lowercase().contains(&q)
                || c.relative_dir.to_ascii_lowercase().contains(&q)
        })
        .collect();
    targets.sort_by(|a, b| {
        b.track_count
            .cmp(&a.track_count)
            .then_with(|| a.album_title.to_ascii_lowercase().cmp(&b.album_title.to_ascii_lowercase()))
    });
    targets.truncate(max_collections.clamp(1, 200));

    let total_collections = targets.len();
    let initial = BatchYearLookupProgress {
        active: total_collections > 0,
        total_collections,
        processed_collections: 0,
        matched_count: 0,
        high_confidence_count: 0,
        current_album: targets.first().map(|c| c.album_title.clone()).unwrap_or_default(),
        message: if total_collections > 0 {
            format!("Starting Batch Year Lookup for {total_collections} missing-year album(s)…")
        } else {
            "No missing-year collections matched.".to_string()
        },
        matches: Vec::new(),
    };

    if let Ok(mut g) = batch_year_lock().lock() {
        *g = initial.clone();
    }

    if total_collections == 0 {
        return initial;
    }

    BATCH_YEAR_CANCEL.store(false, Ordering::SeqCst);
    tokio::spawn(async move {
        let client = reqwest::Client::builder()
            .user_agent("ImpLibrarian/0.1 (+https://github.com/niiiitz/imp)")
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        for (idx, item) in targets.iter().enumerate() {
            if BATCH_YEAR_CANCEL.load(Ordering::SeqCst) {
                break;
            }
            if let Ok(mut g) = batch_year_lock().lock() {
                g.current_album = item.album_title.clone();
                g.message = format!(
                    "Looking up {}/{}: {} ({} matched so far)…",
                    idx + 1,
                    total_collections,
                    item.album_title,
                    g.matched_count
                );
            }

            let generic_art = is_generic_or_self_artist(&item.album_artist, &item.album_title);
            let query = if generic_art {
                item.album_title.clone()
            } else {
                format!("{} {}", item.album_artist, item.album_title)
            };

            type BestYearCand = (f32, i32, String, String, String, String);
            let mut best: Option<BestYearCand> = None;
            fn consider_cand(
                item: &CollectionCatalogItem,
                best: &mut Option<BestYearCand>,
                title: &str,
                artist: &str,
                year: Option<i32>,
                prov: &str,
                label: &str,
            ) {
                let conf =
                    score_year_candidate(&item.album_title, &item.album_artist, title, artist, year);
                if conf < 0.55 {
                    return;
                }
                let Some(yr) = year else {
                    return;
                };
                let replace = match best {
                    None => true,
                    Some((prev_c, prev_y, _, _, _, _)) => {
                        conf > *prev_c + 0.02 || ((conf - *prev_c).abs() <= 0.02 && yr < *prev_y)
                    }
                };
                if replace {
                    *best = Some((
                        conf,
                        yr,
                        title.to_string(),
                        artist.to_string(),
                        prov.to_string(),
                        label.to_string(),
                    ));
                }
            }

            for c in search_itunes(&client, &query, "us", "itunes_us", "iTunes US").await {
                consider_cand(item, &mut best, &c.title, &c.artist, c.year, &c.provider, &c.provider_label);
            }

            if best.as_ref().map(|b| b.0 < 0.78).unwrap_or(true)
                && !BATCH_YEAR_CANCEL.load(Ordering::SeqCst)
            {
                for c in search_itunes(&client, &item.album_title, "jp", "itunes_jp", "iTunes JP").await {
                    consider_cand(item, &mut best, &c.title, &c.artist, c.year, &c.provider, &c.provider_label);
                }
            }

            if best.as_ref().map(|b| b.0 < 0.78).unwrap_or(true)
                && !BATCH_YEAR_CANCEL.load(Ordering::SeqCst)
            {
                let artist_opt = if generic_art {
                    None
                } else {
                    Some(item.album_artist.as_str())
                };
                if let Ok(Ok(releases)) = tokio::time::timeout(
                    Duration::from_secs(8),
                    crate::discogs::search_collection_releases(
                        &item.album_title,
                        artist_opt,
                        discogs_token.as_deref(),
                    ),
                )
                .await
                {
                    for r in releases {
                        let label = if r.provider == "discogs" {
                            "Discogs"
                        } else {
                            "MusicBrainz"
                        };
                        consider_cand(
                            item,
                            &mut best,
                            &r.title,
                            &r.album_artist,
                            r.year.map(|y| y as i32),
                            &r.provider,
                            label,
                        );
                    }
                }
            }

            if best.as_ref().map(|b| b.0 < 0.78).unwrap_or(true)
                && !BATCH_YEAR_CANCEL.load(Ordering::SeqCst)
            {
                for c in search_internet_archive(&client, &item.album_title, None).await {
                    let slug_title = c.id.replace(['-', '_'], " ");
                    let slug_conf = score_year_candidate(
                        &item.album_title,
                        &item.album_artist,
                        &slug_title,
                        &c.artist,
                        c.year,
                    );
                    let title_conf = score_year_candidate(
                        &item.album_title,
                        &item.album_artist,
                        &c.title,
                        &c.artist,
                        c.year,
                    );
                    let match_title = if slug_conf > title_conf {
                        slug_title
                    } else {
                        c.title
                    };
                    consider_cand(
                        item,
                        &mut best,
                        &match_title,
                        &c.artist,
                        c.year,
                        &c.provider,
                        &c.provider_label,
                    );
                }
            }

            if let Ok(mut g) = batch_year_lock().lock() {
                g.processed_collections = idx + 1;
                if let Some((conf, yr, mtitle, martist, prov, label)) = best {
                    let hi = conf >= 0.78;
                    g.matched_count += 1;
                    if hi {
                        g.high_confidence_count += 1;
                    }
                    g.matches.push(BatchYearMatch {
                        collection_id: item.id.clone(),
                        mount_root: item.mount_root.clone(),
                        dir_path: item.dir_path.clone(),
                        relative_dir: item.relative_dir.clone(),
                        album_title: item.album_title.clone(),
                        album_artist: item.album_artist.clone(),
                        track_count: item.track_count,
                        track_paths: item.track_paths.clone(),
                        matched_year: yr,
                        matched_title: mtitle,
                        matched_artist: martist,
                        provider: prov,
                        provider_label: label,
                        confidence: conf,
                        high_confidence: hi,
                    });
                }
            }

            tokio::time::sleep(Duration::from_millis(350)).await;
        }

        if let Ok(mut g) = batch_year_lock().lock() {
            g.active = false;
            g.message = format!(
                "Completed Batch Year Lookup ({}/{} collections) — {} matched ({} high-confidence).",
                g.processed_collections,
                g.total_collections,
                g.matched_count,
                g.high_confidence_count
            );
        }
    });

    initial
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tagging::canonical_artwork_hash;

    fn mk_rec(
        dir: &str,
        file: &str,
        album: &str,
        artist: &str,
        tn: u32,
        art_hash: Option<&str>,
    ) -> LocalTrackRecord {
        let path = format!("/Volumes/MusicLibrary/{dir}/{file}");
        LocalTrackRecord {
            uri: format!("file://{path}"),
            path,
            mount_root: "/Volumes/MusicLibrary".to_string(),
            album_id: None,
            title: format!("Track {tn}"),
            artists_json: format!(r#"["{artist}"]"#),
            album_title: album.to_string(),
            album_artist: Some(artist.to_string()),
            release_year: Some(2024),
            track_number: Some(tn),
            disc_number: Some(1),
            duration_ms: 180_000,
            art_url: None,
            art_hash: art_hash.map(|s| s.to_string()),
            codec: "m4a".to_string(),
            file_mtime: None,
            file_size: Some(4_000_000),
            source_origin: "direct_scan".to_string(),
        }
    }

    #[test]
    fn classifies_missing_partial_mixed_and_ok_collections() {
        let tracks = vec![
            // 1. Missing art
            mk_rec("Artist A/NoCover", "01.m4a", "No Cover", "Artist A", 1, None),
            mk_rec("Artist A/NoCover", "02.m4a", "No Cover", "Artist A", 2, None),
            // 2. Partial art
            mk_rec("Artist B/HalfCover", "01.m4a", "Half Cover", "Artist B", 1, Some("aaaa1111bbbb2222")),
            mk_rec("Artist B/HalfCover", "02.m4a", "Half Cover", "Artist B", 2, None),
            // 3. Mixed art (2 vs 1 majority)
            mk_rec("Artist C/MixedCover", "01.m4a", "Mixed Cover", "Artist C", 1, Some("1111111111111111")),
            mk_rec("Artist C/MixedCover", "02.m4a", "Mixed Cover", "Artist C", 2, Some("1111111111111111")),
            mk_rec("Artist C/MixedCover", "03.m4a", "Mixed Cover", "Artist C", 3, Some("9999999999999999")),
            // 4. Clean art
            mk_rec("Artist D/CleanCover", "01.m4a", "Clean Cover", "Artist D", 1, Some("cccc3333dddd4444")),
        ];

        let rep = build_collections_catalog(&tracks);
        assert_eq!(rep.total_collections, 4);
        assert_eq!(rep.missing_art_collections, 1);
        assert_eq!(rep.partial_art_collections, 1);
        assert_eq!(rep.mixed_art_collections, 1);
        assert_eq!(rep.ok_collections, 1);

        let mixed = rep
            .collections
            .iter()
            .find(|c| c.album_title == "Mixed Cover")
            .unwrap();
        assert_eq!(mixed.distinct_art_count, 2);
        assert_eq!(mixed.art_variants[0].canonical_hash, "1111111111111111");
        assert!(mixed.art_variants[0].is_majority);
        assert_eq!(mixed.outlier_track_paths.len(), 1);
        assert!(mixed.outlier_track_paths[0].ends_with("03.m4a"));

        let only_mixed = filter_and_paginate_catalog(rep, "mixed", "", "tracks_desc", 50, 0);
        assert_eq!(only_mixed.filtered_total, 1);
        assert_eq!(only_mixed.collections[0].album_title, "Mixed Cover");
    }

    #[test]
    fn png_time_chunk_suppression_canonicalizes_matching_pixels() {
        let mut png_a = Vec::from(b"\x89PNG\r\n\x1a\n".as_slice());
        let mk = |t: &[u8; 4], p: &[u8]| {
            let mut v = Vec::new();
            v.extend_from_slice(&(p.len() as u32).to_be_bytes());
            v.extend_from_slice(t);
            v.extend_from_slice(p);
            v.extend_from_slice(&[0u8; 4]);
            v
        };
        png_a.extend_from_slice(&mk(b"IHDR", &[0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0]));
        png_a.extend_from_slice(&mk(b"tIME", &[0x07, 0xEA, 5, 25, 1, 2, 3]));
        png_a.extend_from_slice(&mk(b"IDAT", &[10, 20, 30]));
        let mut png_b = Vec::from(b"\x89PNG\r\n\x1a\n".as_slice());
        png_b.extend_from_slice(&mk(b"IHDR", &[0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0]));
        png_b.extend_from_slice(&mk(b"tIME", &[0x07, 0xEA, 5, 25, 9, 8, 7]));
        png_b.extend_from_slice(&mk(b"IDAT", &[10, 20, 30]));

        assert_eq!(canonical_artwork_hash(&png_a), canonical_artwork_hash(&png_b));
    }

    #[test]
    fn strips_vgm_noise_and_parses_multi_source_cover_payloads() {
        assert_eq!(
            strip_vgm_noise_for_game_search("Pixel Quest (Wii U Game Rip) Original Soundtrack Disc 1"),
            "Pixel Quest"
        );
        assert_eq!(
            strip_vgm_noise_for_game_search("[Game] Starlight Valley: Complete Music Works"),
            "Starlight Valley"
        );

        let itunes_json = serde_json::json!({
            "results": [{
                "collectionId": 123456,
                "collectionName": "Orbital Drift OST",
                "artistName": "Sample Composer",
                "releaseDate": "2020-07-15T07:00:00Z",
                "artworkUrl100": "https://is1-ssl.mzstatic.com/image/thumb/x/100x100bb.jpg",
                "collectionViewUrl": "https://music.apple.com/us/album/123456"
            }]
        });
        let it = parse_itunes_results(&itunes_json, "itunes_us", "iTunes US");
        assert_eq!(it.len(), 1);
        assert_eq!(it[0].year, Some(2020));
        assert!(it[0].cover_url.contains("1200x1200bb.jpg"));
        assert!(it[0].thumb_url.contains("300x300bb.jpg"));

        let deezer_json = serde_json::json!({
            "data": [{
                "id": 9876,
                "title": "Orbital Drift",
                "artist": { "name": "Sample Band" },
                "cover_medium": "https://cdn-images.dzcdn.net/images/cover/abc/250x250.jpg",
                "cover_xl": "https://cdn-images.dzcdn.net/images/cover/abc/1000x1000.jpg",
                "link": "https://www.deezer.com/album/9876"
            }]
        });
        let dz = parse_deezer_results(&deezer_json);
        assert_eq!(dz.len(), 1);
        assert_eq!(dz[0].artist, "Sample Band");
        assert!(dz[0].cover_url.ends_with("1000x1000.jpg"));

        let sgdb_json = serde_json::json!({
            "data": [
                { "id": 1, "url": "https://cdn2.steamgriddb.com/icon/bad.ico", "mime": "image/vnd.microsoft.icon" },
                { "id": 2, "url": "https://cdn2.steamgriddb.com/grid/good.png", "thumb": "https://cdn2.steamgriddb.com/grid/thumb.png", "width": 1024, "height": 1024, "mime": "image/png" }
            ]
        });
        let sg = parse_steamgriddb_assets(&sgdb_json, "Pixel Quest", "Square Grid");
        assert_eq!(sg.len(), 1);
        assert_eq!(sg[0].id, "2");
        assert_eq!(sg[0].resolution_hint.as_deref(), Some("1024×1024 Square Grid"));
    }

    #[test]
    fn classifies_year_status_and_scores_year_candidates() {
        let mut tracks = Vec::new();
        // Missing year collection
        let mut m1 = mk_rec("Band X/NoYear", "01.m4a", "No Year Album", "Band X", 1, Some("aaaa"));
        m1.release_year = None;
        let mut m2 = mk_rec("Band X/NoYear", "02.m4a", "No Year Album", "Band X", 2, Some("aaaa"));
        m2.release_year = None;
        tracks.extend([m1, m2]);

        // Partial year collection (1 has 2005, 1 missing)
        let mut p1 = mk_rec("Band Y/PartialYear", "01.m4a", "Partial Year", "Band Y", 1, Some("bbbb"));
        p1.release_year = Some(2005);
        let mut p2 = mk_rec("Band Y/PartialYear", "02.m4a", "Partial Year", "Band Y", 2, Some("bbbb"));
        p2.release_year = None;
        tracks.extend([p1, p2]);

        // Mixed year collection (2 have 1999, 1 has 2010)
        let mut x1 = mk_rec("Band Z/MixedYear", "01.m4a", "Mixed Year", "Band Z", 1, Some("cccc"));
        x1.release_year = Some(1999);
        let mut x2 = mk_rec("Band Z/MixedYear", "02.m4a", "Mixed Year", "Band Z", 2, Some("cccc"));
        x2.release_year = Some(1999);
        let mut x3 = mk_rec("Band Z/MixedYear", "03.m4a", "Mixed Year", "Band Z", 3, Some("cccc"));
        x3.release_year = Some(2010);
        tracks.extend([x1, x2, x3]);

        // Clean year collection
        let ok1 = mk_rec("Band W/CleanYear", "01.m4a", "Clean Year", "Band W", 1, Some("dddd"));
        tracks.push(ok1);

        let rep = build_collections_catalog(&tracks);
        assert_eq!(rep.missing_year_collections, 1);
        assert_eq!(rep.partial_year_collections, 1);
        assert_eq!(rep.mixed_year_collections, 1);
        assert_eq!(rep.ok_year_collections, 1);

        let mixed = rep
            .collections
            .iter()
            .find(|c| c.album_title == "Mixed Year")
            .unwrap();
        assert_eq!(mixed.year_status, "mixed");
        assert_eq!(mixed.release_year, Some(1999));
        assert_eq!(mixed.distinct_years, vec![1999, 2010]);
        assert_eq!(mixed.year_outlier_track_paths.len(), 1);
        assert!(mixed.year_outlier_track_paths[0].ends_with("03.m4a"));

        let missing_filtered =
            filter_and_paginate_catalog(rep.clone(), "missing_year", "", "tracks_desc", 50, 0);
        assert_eq!(missing_filtered.filtered_total, 1);
        assert_eq!(missing_filtered.collections[0].album_title, "No Year Album");

        let mixed_filtered =
            filter_and_paginate_catalog(rep.clone(), "mixed_year", "", "tracks_desc", 50, 0);
        assert_eq!(mixed_filtered.filtered_total, 2);

        let needs_filtered =
            filter_and_paginate_catalog(rep, "needs_year", "", "tracks_desc", 50, 0);
        assert_eq!(needs_filtered.filtered_total, 3);

        // Year candidate confidence scoring
        let exact = score_year_candidate(
            "Sample Studio Album",
            "Example Band",
            "Sample Studio Album",
            "Example Band",
            Some(2004),
        );
        assert!(exact >= 0.99);

        let ost = score_year_candidate(
            "Orbital Drift Soundtrack",
            "Orbital Drift Soundtrack",
            "Orbital Drift Soundtrack",
            "Game Composer",
            Some(2020),
        );
        assert!(ost >= 0.78);

        assert_eq!(
            score_year_candidate("Sample Studio Album", "Example Band", "Unrelated Record", "Other Artist", Some(2004)),
            0.0
        );
        assert_eq!(
            score_year_candidate("Sample Studio Album", "Example Band", "Sample Studio Album", "Example Band", Some(1700)),
            0.0
        );
    }

    #[test]
    fn parses_internet_archive_urls_docs_cover_files_and_strips_artist_prefix() {
        assert_eq!(
            parse_archive_org_identifier("https://archive.org/details/sample-ost-2009?tab=1#reviews"),
            Some("sample-ost-2009".to_string())
        );
        assert_eq!(
            parse_archive_org_identifier("https://archive.org/metadata/sample_ost_id/"),
            Some("sample_ost_id".to_string())
        );
        assert_eq!(parse_archive_org_identifier("Sample Game Soundtrack"), None);

        assert_eq!(
            strip_leading_artist_from_query(
                "Game Studio Sample Game Original Soundtrack",
                Some("Game Studio"),
            ),
            Some("Sample Game Original Soundtrack".to_string())
        );
        assert_eq!(
            strip_leading_artist_from_query("Sample Game Original Soundtrack", Some("Game Studio")),
            None
        );

        let search_json = serde_json::json!({
            "response": {
                "docs": [{
                    "identifier": "sample-game-ost",
                    "title": "Sample Game Original Soundtrack",
                    "creator": ["Composer A", "Composer B"],
                    "year": 2009,
                    "date": "2009-12-16T00:00:00Z"
                }]
            }
        });
        let docs = parse_archive_search_docs(&search_json);
        assert_eq!(docs.len(), 1);
        assert_eq!(docs[0].provider, "internet_archive");
        assert_eq!(docs[0].year, Some(2009));
        assert_eq!(docs[0].artist, "Composer A, Composer B");
        assert_eq!(
            docs[0].thumb_url,
            "https://archive.org/services/img/sample-game-ost"
        );
        assert_eq!(
            docs[0].web_url.as_deref(),
            Some("https://archive.org/details/sample-game-ost")
        );

        let files_json = serde_json::json!({
            "result": [
                { "name": "__ia_thumb.jpg", "size": "20817", "format": "Item Tile" },
                { "name": "cover_thumb.jpg", "size": "11475", "format": "JPEG Thumb" },
                { "name": "Front Cover.jpg", "size": "252411", "format": "JPEG" }
            ]
        });
        let picked = pick_best_archive_cover_file("sample-game-ost", &files_json).unwrap();
        assert_eq!(
            picked.0,
            "https://archive.org/download/sample-game-ost/Front%20Cover.jpg"
        );
        assert_eq!(picked.1.as_deref(), Some("246 KB Archive"));
    }
}
