use crate::coherence::{
    has_cjk_or_japanese_chars, parse_disc_and_track_from_filename,
    translate_japanese_music_terms_to_english,
};
use crate::consolidation::{extract_dj_mix_artist, strip_codec_badge};
use crate::db::LocalTrackRecord;
use crate::imp_config_dir;
use crate::sanitize_path_component;
use crate::staging::{OperationKind, StagedOperationInput, TagFieldDiff};
use crate::tagging::TagPatch;
use anyhow::{anyhow, Result};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;

const USER_AGENT: &str = "ImpLibrarian/0.1.0 +https://github.com/niiiitz/imp";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogReleaseSummary {
    pub provider: String, // "discogs" | "musicbrainz"
    pub release_id: String,
    pub title: String,
    pub album_artist: String,
    #[serde(default)]
    pub english_title: Option<String>,
    #[serde(default)]
    pub english_artist: Option<String>,
    pub year: Option<u32>,
    pub country: Option<String>,
    pub label: Option<String>,
    pub format: Option<String>,
    pub genre: Option<String>,
    pub track_count: Option<usize>,
    pub thumb_url: Option<String>,
    pub cover_url: Option<String>,
    pub web_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogReleaseTrack {
    pub position: String,
    pub disc_number: Option<u32>,
    pub track_number: Option<u32>,
    pub title: String,
    pub artist: Option<String>,
    pub composer: Option<String>,
    pub duration_sec: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogReleaseDetail {
    pub summary: CatalogReleaseSummary,
    pub tracks: Vec<CatalogReleaseTrack>,
    pub cover_data_url: Option<String>,
    pub cover_mime: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReleaseEnrichmentPreview {
    pub release: CatalogReleaseDetail,
    pub matched_track_count: usize,
    pub total_local_tracks: usize,
    pub align_tags_only_operations: Vec<StagedOperationInput>,
    pub align_and_consolidate_operations: Vec<StagedOperationInput>,
    #[serde(default)]
    pub english_title: Option<String>,
    #[serde(default)]
    pub english_artist: Option<String>,
    #[serde(default)]
    pub align_and_consolidate_english_operations: Vec<StagedOperationInput>,
}

fn read_token_from_dotenv_file(path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let cleaned = trimmed.strip_prefix("export ").unwrap_or(trimmed).trim();
        if let Some((k, v)) = cleaned.split_once('=') {
            let key = k.trim();
            if key == "DISCOGS_TOKEN"
                || key == "IMP_DISCOGS_TOKEN"
                || key == "DISCOGS_PERSONAL_TOKEN"
            {
                let val = v.trim().trim_matches('"').trim_matches('\'').trim();
                if !val.is_empty() {
                    return Some(val.to_string());
                }
            }
        }
    }
    None
}

/// Resolves the user's Discogs Personal Access Token from:
/// 1) explicit override
/// 2) saved UI settings (`~/Library/Application Support/imp-librarian/api_keys.json`)
/// 3) `DISCOGS_TOKEN` / `IMP_DISCOGS_TOKEN` environment variable
/// 4) `.env` in workspace root, parent `imp/.env`, or `imp_config_dir()/.env`
pub fn resolve_discogs_token(override_token: Option<&str>) -> Option<String> {
    if let Some(t) = override_token.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(t.to_string());
    }
    if let Some(saved) = crate::load_saved_api_keys().discogs_token {
        let trimmed = saved.trim().to_string();
        if !trimmed.is_empty() {
            return Some(trimmed);
        }
    }
    for env_name in ["DISCOGS_TOKEN", "IMP_DISCOGS_TOKEN", "DISCOGS_PERSONAL_TOKEN"] {
        if let Ok(val) = std::env::var(env_name) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    let mut candidate_files: Vec<PathBuf> = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        candidate_files.push(cwd.join(".env"));
        if let Some(parent) = cwd.parent() {
            candidate_files.push(parent.join(".env"));
            candidate_files.push(parent.join("imp-librarian").join(".env"));
            candidate_files.push(parent.join("simp").join(".env"));
            candidate_files.push(parent.join("imp").join(".env"));
        }
    }
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if let Some(workspace_root) = manifest_dir.parent().and_then(|p| p.parent()) {
        candidate_files.push(workspace_root.join(".env"));
        if let Some(ws_parent) = workspace_root.parent() {
            candidate_files.push(ws_parent.join("simp").join(".env"));
            candidate_files.push(ws_parent.join("imp").join(".env"));
        }
    }
    candidate_files.push(crate::librarian_data_dir().join(".env"));
    candidate_files.push(imp_config_dir().join(".env"));

    for p in candidate_files {
        if let Some(val) = read_token_from_dotenv_file(&p) {
            return Some(val);
        }
    }
    None
}

/// strips Discogs disambiguation suffix like `"DJ Example (2)"` -> `"DJ Example"`.
pub fn clean_discogs_artist_name(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('*').trim();
    if let Some(open_idx) = trimmed.rfind(" (") {
        if trimmed.ends_with(')') {
            let inside = &trimmed[open_idx + 2..trimmed.len() - 1];
            if !inside.is_empty() && inside.chars().all(|c| c.is_ascii_digit()) {
                return trimmed[..open_idx].trim().to_string();
            }
        }
    }
    trimmed.to_string()
}

/// Parses a Discogs position string such as `"1-01"`, `"CD1-2"`, `"A1"`, `"12.1"`, or `"12"` into `(Option<disc>, Option<track>)`.
/// Note: On Discogs, dot-separated positions like `"12.1"` and `"12.2"` denote sub-tracks of a single CD track,
/// NEVER Disc 12 Track 1/2!
pub fn parse_discogs_position(pos: &str, fallback_index: usize) -> (Option<u32>, Option<u32>) {
    let s = pos
        .trim()
        .trim_start_matches("CD")
        .trim_start_matches("cd")
        .trim_start_matches("Disc")
        .trim_start_matches("disc")
        .trim();
    if s.is_empty() {
        return (None, Some(fallback_index as u32));
    }

    // Only `-` and `:` are multi-disc separators on Discogs (e.g. "1-08", "2:03").
    for sep in ['-', ':'] {
        if let Some((d_str, t_str)) = s.split_once(sep) {
            // Sub-track inside a multi-disc position (e.g. "1-12.1")
            let t_clean = t_str.split('.').next().unwrap_or(t_str).trim();
            if let (Ok(d), Ok(t)) = (d_str.trim().parse::<u32>(), t_clean.parse::<u32>()) {
                if d > 0 && t > 0 {
                    return (Some(d), Some(t));
                }
            }
        }
    }

    // Dot-separated sub-tracks on a single-disc release (e.g. "12.1", "12.2"):
    // Use `fallback_index` (sequential 1-based track index: 12 for "12.1", 13 for "12.2") and `disc = None`!
    if let Some((main_t, _sub_t)) = s.split_once('.') {
        if main_t.trim().parse::<u32>().is_ok() {
            return (None, Some(fallback_index as u32));
        }
    }

    if let Ok(t) = s.parse::<u32>() {
        if t > 0 {
            return (None, Some(t));
        }
    }

    (None, Some(fallback_index as u32))
}

fn parse_duration_mm_ss(raw: &str) -> Option<u32> {
    let (m, s) = raw.trim().split_once(':')?;
    let mins: u32 = m.trim().parse().ok()?;
    let secs: u32 = s.trim().parse().ok()?;
    Some(mins * 60 + secs)
}

fn strip_disc_and_mix_noise_from_album_query(raw: &str) -> String {
    let mut out = strip_codec_badge(raw);
    // Remove "(disc 1)", "(Disc 2)", "(Mixed by ...)" for broader release search hits
    while let Some(open) = out.rfind('(') {
        if let Some(close_rel) = out[open..].find(')') {
            let inside = out[open + 1..open + close_rel].to_ascii_lowercase();
            if inside.starts_with("disc")
                || inside.starts_with("cd")
                || inside.starts_with("mixed by")
                || inside.starts_with("gamerip")
                || inside.starts_with("game rip")
            {
                let before = out[..open].trim_end();
                let after = out[open + close_rel + 1..].trim_start();
                out = format!("{before} {after}").trim().to_string();
                continue;
            }
        }
        break;
    }
    out
}

fn parse_direct_discogs_url_or_id(query: &str) -> Option<(&'static str, String)> {
    let q = query.trim();
    if q.chars().all(|c| c.is_ascii_digit()) && q.len() >= 3 {
        return Some(("release", q.to_string()));
    }
    if let Some(idx) = q.find("/release/") {
        let rest = &q[idx + 9..];
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty() {
            return Some(("release", digits));
        }
    }
    if let Some(idx) = q.find("/master/") {
        let rest = &q[idx + 8..];
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty() {
            return Some(("master", digits));
        }
    }
    None
}

fn build_http_client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent(USER_AGENT)
        .build()?)
}

fn url_encode_param(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

/// Searches Discogs (using `DISCOGS_TOKEN` from `.env`) and MusicBrainz WS2 for releases matching a collection.
/// Also supports pasting a direct `discogs.com/release/12345` URL or numeric Discogs release ID.
pub async fn search_collection_releases(
    album_query: &str,
    artist_query: Option<&str>,
    override_token: Option<&str>,
) -> Result<Vec<CatalogReleaseSummary>> {
    let client = build_http_client()?;
    let token = resolve_discogs_token(override_token);
    let mut results = Vec::new();

    // 1) Check if user pasted a direct Discogs release/master URL or numeric ID
    if let Some((kind, id)) = parse_direct_discogs_url_or_id(album_query) {
        let release_id = if kind == "master" {
            // Resolve master -> main_release
            let url = format!("https://api.discogs.com/masters/{id}");
            let mut req = client.get(&url);
            if let Some(ref tk) = token {
                req = req.header("Authorization", format!("Discogs token={tk}"));
            }
            if let Ok(resp) = req.send().await {
                if let Ok(json) = resp.json::<Value>().await {
                    json.get("main_release")
                        .and_then(|v| v.as_u64())
                        .map(|n| n.to_string())
                        .unwrap_or(id)
                } else {
                    id
                }
            } else {
                id
            }
        } else {
            id
        };
        if let Ok(detail) = fetch_discogs_release_detail(&release_id, token.as_deref(), false).await
        {
            results.push(detail.summary);
            return Ok(results);
        }
    }

    let cleaned_album = strip_disc_and_mix_noise_from_album_query(album_query);
    let dj_hint = extract_dj_mix_artist(album_query);
    let effective_artist = artist_query
        .map(str::trim)
        .filter(|s| {
            let low_s = s.to_ascii_lowercase();
            let low_alb = cleaned_album.to_ascii_lowercase();
            !s.is_empty()
                && !s.eq_ignore_ascii_case("Various Artists")
                && !s.eq_ignore_ascii_case("Unknown Artist")
                && *s != album_query
                && !low_alb.contains(&low_s)
        })
        .or(dj_hint.as_deref());

    // 2) Discogs `/database/search` (when DISCOGS_TOKEN is available)
    if let Some(ref tk) = token {
        let q_str = match effective_artist {
            Some(art) => format!("{art} {cleaned_album}"),
            None => cleaned_album.clone(),
        };
        let search_url = format!(
            "https://api.discogs.com/database/search?q={}&type=release&per_page=8",
            url_encode_param(&q_str)
        );
        if let Ok(resp) = client
            .get(&search_url)
            .header("Authorization", format!("Discogs token={tk}"))
            .send()
            .await
        {
            if let Ok(json) = resp.json::<Value>().await {
                if let Some(arr) = json.get("results").and_then(|v| v.as_array()) {
                    for item in arr.iter().take(8) {
                        let Some(id_num) = item.get("id").and_then(|v| v.as_u64()) else {
                            continue;
                        };
                        let raw_title = item
                            .get("title")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .trim();
                        let (parsed_artist, parsed_title) =
                            if let Some((a, t)) = raw_title.split_once(" - ") {
                                (
                                    clean_discogs_artist_name(a),
                                    t.trim().to_string(),
                                )
                            } else {
                                (
                                    effective_artist.unwrap_or("Various Artists").to_string(),
                                    raw_title.to_string(),
                                )
                            };
                        let year = item
                            .get("year")
                            .and_then(|v| {
                                v.as_str()
                                    .and_then(|s| s.parse::<u32>().ok())
                                    .or_else(|| v.as_u64().map(|n| n as u32))
                            });
                        let country = item
                            .get("country")
                            .and_then(|v| v.as_str())
                            .map(ToOwned::to_owned);
                        let label = item
                            .get("label")
                            .and_then(|v| v.as_array())
                            .and_then(|a| a.first())
                            .and_then(|v| v.as_str())
                            .map(ToOwned::to_owned);
                        let format = item
                            .get("format")
                            .and_then(|v| v.as_array())
                            .map(|a| {
                                a.iter()
                                    .filter_map(|x| x.as_str())
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            });
                        let genre = item
                            .get("style")
                            .or_else(|| item.get("genre"))
                            .and_then(|v| v.as_array())
                            .and_then(|a| a.first())
                            .and_then(|v| v.as_str())
                            .map(ToOwned::to_owned);
                        let thumb_url = item
                            .get("thumb")
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.is_empty())
                            .map(ToOwned::to_owned);
                        let cover_url = item
                            .get("cover_image")
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.is_empty() && !s.ends_with("spacer.gif"))
                            .map(ToOwned::to_owned);
                        let uri_path = item
                            .get("uri")
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        let web_url = if uri_path.starts_with("http") {
                            uri_path.to_string()
                        } else {
                            format!("https://www.discogs.com{uri_path}")
                        };

                        let english_title = translate_japanese_music_terms_to_english(&parsed_title);
                        let english_artist = translate_japanese_music_terms_to_english(&parsed_artist);
                        results.push(CatalogReleaseSummary {
                            provider: "discogs".to_string(),
                            release_id: id_num.to_string(),
                            title: parsed_title,
                            album_artist: parsed_artist,
                            english_title,
                            english_artist,
                            year,
                            country,
                            label,
                            format,
                            genre,
                            track_count: None,
                            thumb_url,
                            cover_url,
                            web_url,
                        });
                    }
                }
            }
        }
    }

    // 3) MusicBrainz WS2 Release Search (always queried so user can compare Discogs vs MusicBrainz)
    // For CJK / Japanese queries, avoid strict quote-phrase matching on full-width spaces (`　`)
    // and strip generic suffixes ("オリジナル・サウンドトラック") if needed so Lucene doesn't over-constrain,
    // and also extract `release-group.title` + artist `sort-name` for English translations!
    let mb_clean_album = cleaned_album
        .replace(['"', '　'], " ")
        .replace("オリジナル・サウンドトラック", "")
        .replace("オリジナルサウンドトラック", "");
    let mb_query = if has_cjk_or_japanese_chars(&cleaned_album) {
        let base = mb_clean_album.trim();
        if base.is_empty() {
            cleaned_album.replace(['"', '　'], " ")
        } else {
            base.to_string()
        }
    } else {
        match effective_artist {
            Some(art) => format!(
                "release:\"{}\" AND artist:\"{}\"",
                mb_clean_album.trim(),
                art.replace('"', "")
            ),
            None => format!("release:\"{}\"", mb_clean_album.trim()),
        }
    };
    let mb_url = format!(
        "https://musicbrainz.org/ws/2/release/?query={}&limit=6&fmt=json",
        url_encode_param(&mb_query)
    );
    if let Ok(resp) = client.get(&mb_url).send().await {
        if let Ok(json) = resp.json::<Value>().await {
            if let Some(arr) = json.get("releases").and_then(|v| v.as_array()) {
                for rel in arr.iter().take(6) {
                    let Some(rel_id) = rel.get("id").and_then(|v| v.as_str()) else {
                        continue;
                    };
                    let title = rel
                        .get("title")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    let rg_title = rel
                        .get("release-group")
                        .and_then(|rg| rg.get("title"))
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && *s != title && !has_cjk_or_japanese_chars(s))
                        .map(ToOwned::to_owned);
                    let mut sort_artist_parts = Vec::new();
                    let artist = rel
                        .get("artist-credit")
                        .and_then(|v| v.as_array())
                        .map(|credits| {
                            let mut s = String::new();
                            for c in credits {
                                if let Some(n) = c.get("name").and_then(|v| v.as_str()) {
                                    s.push_str(n);
                                }
                                if let Some(sn) = c
                                    .get("artist")
                                    .and_then(|a| a.get("sort-name"))
                                    .and_then(|v| v.as_str())
                                {
                                    let romanized = if let Some((last, first)) = sn.split_once(", ") {
                                        format!("{} {}", first.trim(), last.trim())
                                    } else {
                                        sn.trim().to_string()
                                    };
                                    if !romanized.is_empty() && !has_cjk_or_japanese_chars(&romanized) {
                                        sort_artist_parts.push(romanized);
                                    }
                                }
                                if let Some(jp) = c.get("joinphrase").and_then(|v| v.as_str()) {
                                    s.push_str(jp);
                                }
                            }
                            s
                        })
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| "Various Artists".to_string());
                    let year = rel
                        .get("date")
                        .and_then(|v| v.as_str())
                        .and_then(|d| d.get(0..4))
                        .and_then(|y| y.parse::<u32>().ok());
                    let country = rel
                        .get("country")
                        .and_then(|v| v.as_str())
                        .map(ToOwned::to_owned);
                    let track_count = rel
                        .get("track-count")
                        .and_then(|v| v.as_u64())
                        .map(|n| n as usize);
                    let caa_front = format!(
                        "https://coverartarchive.org/release/{rel_id}/front-500"
                    );
                    let english_title = rg_title
                        .or_else(|| translate_japanese_music_terms_to_english(&title));
                    let english_artist = if has_cjk_or_japanese_chars(&artist) && !sort_artist_parts.is_empty() {
                        Some(sort_artist_parts.join(", "))
                    } else {
                        translate_japanese_music_terms_to_english(&artist)
                    };

                    results.push(CatalogReleaseSummary {
                        provider: "musicbrainz".to_string(),
                        release_id: rel_id.to_string(),
                        title,
                        album_artist: artist,
                        english_title,
                        english_artist,
                        year,
                        country,
                        label: None,
                        format: Some("MusicBrainz Release".to_string()),
                        genre: None,
                        track_count,
                        thumb_url: Some(caa_front.clone()),
                        cover_url: Some(caa_front),
                        web_url: format!("https://musicbrainz.org/release/{rel_id}"),
                    });
                }
            }
        }
    }

    Ok(results)
}

/// Fetches full release details (tracklist, per-track artists/composers, DJ mix credits, and cover artwork)
/// from either Discogs (`provider == "discogs"`) or MusicBrainz (`provider == "musicbrainz"`).
pub async fn fetch_catalog_release_detail(
    provider: &str,
    release_id: &str,
    override_token: Option<&str>,
    download_cover: bool,
) -> Result<CatalogReleaseDetail> {
    let token = resolve_discogs_token(override_token);
    if provider.eq_ignore_ascii_case("musicbrainz") {
        fetch_musicbrainz_release_detail(release_id, download_cover).await
    } else {
        fetch_discogs_release_detail(release_id, token.as_deref(), download_cover).await
    }
}

async fn fetch_discogs_release_detail(
    release_id: &str,
    token: Option<&str>,
    download_cover: bool,
) -> Result<CatalogReleaseDetail> {
    let client = build_http_client()?;
    let url = format!("https://api.discogs.com/releases/{}", release_id.trim());
    let mut req = client.get(&url);
    if let Some(tk) = token {
        req = req.header("Authorization", format!("Discogs token={tk}"));
    }
    let resp = req.send().await?;
    if !resp.status().is_success() {
        return Err(anyhow!(
            "Discogs release lookup returned HTTP {}",
            resp.status()
        ));
    }
    let json: Value = resp.json().await?;

    let title = json
        .get("title")
        .and_then(|v| v.as_str())
        .unwrap_or("Unknown Album")
        .trim()
        .to_string();
    let year = json
        .get("year")
        .and_then(|v| v.as_u64())
        .filter(|&y| y > 0)
        .map(|y| y as u32);
    let country = json
        .get("country")
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned);
    let label = json
        .get("labels")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
        .and_then(|l| l.get("name"))
        .and_then(|v| v.as_str())
        .map(clean_discogs_artist_name);
    let genre = json
        .get("styles")
        .or_else(|| json.get("genres"))
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned);

    // Extract Album Artist (if release artists is "Various", check extraartists for `DJ Mix` / `Compiled By`!)
    let release_artists_str = json
        .get("artists")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|a| a.get("name").and_then(|v| v.as_str()))
                .map(clean_discogs_artist_name)
                .collect::<Vec<_>>()
                .join(" & ")
        })
        .unwrap_or_else(|| "Various Artists".to_string());

    let dj_extra_artist = json
        .get("extraartists")
        .and_then(|v| v.as_array())
        .and_then(|arr| {
            arr.iter().find_map(|ea| {
                let role = ea
                    .get("role")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if role.contains("dj mix") || role.contains("compiled by") {
                    ea.get("name")
                        .and_then(|v| v.as_str())
                        .map(clean_discogs_artist_name)
                } else {
                    None
                }
            })
        });

    let album_artist = if release_artists_str.eq_ignore_ascii_case("Various")
        || release_artists_str.eq_ignore_ascii_case("Various Artists")
    {
        dj_extra_artist.unwrap_or_else(|| "Various Artists".to_string())
    } else {
        release_artists_str
    };

    let images = json.get("images").and_then(|v| v.as_array());
    let primary_img = images
        .and_then(|arr| {
            arr.iter()
                .find(|img| img.get("type").and_then(|v| v.as_str()) == Some("primary"))
                .or_else(|| arr.first())
        });
    let cover_url = primary_img
        .and_then(|img| img.get("uri").or_else(|| img.get("resource_url")))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let thumb_url = primary_img
        .and_then(|img| img.get("uri150"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| cover_url.clone());

    let mut tracks = Vec::new();
    if let Some(tracklist) = json.get("tracklist").and_then(|v| v.as_array()) {
        let mut seq_idx = 0usize;
        for tr in tracklist {
            let tr_type = tr
                .get("type_")
                .and_then(|v| v.as_str())
                .unwrap_or("track");
            if tr_type == "heading" {
                continue;
            }
            let tr_title = tr
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if tr_title.is_empty() {
                continue;
            }
            seq_idx += 1;
            let pos_str = tr
                .get("position")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let (disc_no, track_no) = parse_discogs_position(&pos_str, seq_idx);
            let tr_artist = tr
                .get("artists")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|a| a.get("name").and_then(|v| v.as_str()))
                        .map(clean_discogs_artist_name)
                        .collect::<Vec<_>>()
                        .join(" & ")
                })
                .filter(|s| !s.is_empty());

            // Extract track-level Composer / Written-By from `extraartists`
            let tr_composer = tr
                .get("extraartists")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|ea| {
                            let role = ea
                                .get("role")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_ascii_lowercase();
                            if role.contains("composed")
                                || role.contains("written")
                                || role.contains("music by")
                                || role.contains("songwriter")
                            {
                                ea.get("name")
                                    .and_then(|v| v.as_str())
                                    .map(clean_discogs_artist_name)
                            } else {
                                None
                            }
                        })
                        .collect::<Vec<_>>()
                })
                .filter(|v| !v.is_empty())
                .map(|v| v.join(", "));

            let duration_sec = tr
                .get("duration")
                .and_then(|v| v.as_str())
                .and_then(parse_duration_mm_ss);

            tracks.push(CatalogReleaseTrack {
                position: if pos_str.is_empty() {
                    seq_idx.to_string()
                } else {
                    pos_str
                },
                disc_number: disc_no,
                track_number: track_no,
                title: tr_title.to_string(),
                artist: tr_artist,
                composer: tr_composer,
                duration_sec,
            });
        }
    }

    let mut cover_data_url = None;
    let mut cover_mime = None;
    if download_cover {
        if let Some(ref c_url) = cover_url {
            let mut img_req = client.get(c_url);
            if let Some(tk) = token {
                img_req = img_req.header("Authorization", format!("Discogs token={tk}"));
            }
            if let Ok(img_resp) = img_req.send().await {
                if img_resp.status().is_success() {
                    if let Ok(bytes) = img_resp.bytes().await {
                        if bytes.len() > 256 {
                            let mime = if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
                                "image/png"
                            } else {
                                "image/jpeg"
                            };
                            let b64 = STANDARD.encode(&bytes);
                            cover_data_url = Some(format!("data:{mime};base64,{b64}"));
                            cover_mime = Some(mime.to_string());
                        }
                    }
                }
            }
        }
    }

    let web_url = json
        .get("uri")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("https://www.discogs.com/release/{release_id}"));

    let english_title = translate_japanese_music_terms_to_english(&title);
    let english_artist = translate_japanese_music_terms_to_english(&album_artist);
    Ok(CatalogReleaseDetail {
        summary: CatalogReleaseSummary {
            provider: "discogs".to_string(),
            release_id: release_id.to_string(),
            title,
            album_artist,
            english_title,
            english_artist,
            year,
            country,
            label,
            format: Some("Discogs Release".to_string()),
            genre,
            track_count: Some(tracks.len()),
            thumb_url,
            cover_url,
            web_url,
        },
        tracks,
        cover_data_url,
        cover_mime,
    })
}

async fn fetch_musicbrainz_release_detail(
    release_id: &str,
    download_cover: bool,
) -> Result<CatalogReleaseDetail> {
    let client = build_http_client()?;
    let url = format!(
        "https://musicbrainz.org/ws/2/release/{}?inc=recordings+artist-credits+labels+release-groups+aliases&fmt=json",
        release_id.trim()
    );
    let resp = client.get(&url).send().await?;
    if !resp.status().is_success() {
        return Err(anyhow!(
            "MusicBrainz release lookup returned HTTP {}",
            resp.status()
        ));
    }
    let json: Value = resp.json().await?;

    let title = json
        .get("title")
        .and_then(|v| v.as_str())
        .unwrap_or("Unknown Album")
        .trim()
        .to_string();
    let rg_title = json
        .get("release-group")
        .and_then(|rg| rg.get("title"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != title && !has_cjk_or_japanese_chars(s))
        .map(ToOwned::to_owned);
    let mut sort_artist_parts = Vec::new();
    let album_artist = json
        .get("artist-credit")
        .and_then(|v| v.as_array())
        .map(|credits| {
            let mut s = String::new();
            for c in credits {
                if let Some(n) = c.get("name").and_then(|v| v.as_str()) {
                    s.push_str(n);
                }
                if let Some(sn) = c
                    .get("artist")
                    .and_then(|a| a.get("sort-name"))
                    .and_then(|v| v.as_str())
                {
                    let romanized = if let Some((last, first)) = sn.split_once(", ") {
                        format!("{} {}", first.trim(), last.trim())
                    } else {
                        sn.trim().to_string()
                    };
                    if !romanized.is_empty() && !has_cjk_or_japanese_chars(&romanized) {
                        sort_artist_parts.push(romanized);
                    }
                }
                if let Some(jp) = c.get("joinphrase").and_then(|v| v.as_str()) {
                    s.push_str(jp);
                }
            }
            s
        })
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Various Artists".to_string());
    let year = json
        .get("date")
        .and_then(|v| v.as_str())
        .and_then(|d| d.get(0..4))
        .and_then(|y| y.parse::<u32>().ok());
    let country = json
        .get("country")
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned);

    let mut tracks = Vec::new();
    if let Some(media) = json.get("media").and_then(|v| v.as_array()) {
        for (m_idx, medium) in media.iter().enumerate() {
            let disc_no = medium
                .get("position")
                .and_then(|v| v.as_u64())
                .map(|n| n as u32)
                .unwrap_or((m_idx + 1) as u32);
            if let Some(tr_arr) = medium.get("tracks").and_then(|v| v.as_array()) {
                for (t_idx, tr) in tr_arr.iter().enumerate() {
                    let track_no = tr
                        .get("position")
                        .and_then(|v| v.as_u64())
                        .map(|n| n as u32)
                        .unwrap_or((t_idx + 1) as u32);
                    let tr_title = tr
                        .get("title")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    let tr_artist = tr
                        .get("artist-credit")
                        .and_then(|v| v.as_array())
                        .map(|credits| {
                            let mut s = String::new();
                            for c in credits {
                                if let Some(n) = c.get("name").and_then(|v| v.as_str()) {
                                    s.push_str(n);
                                }
                                if let Some(jp) = c.get("joinphrase").and_then(|v| v.as_str()) {
                                    s.push_str(jp);
                                }
                            }
                            s
                        })
                        .filter(|s| !s.trim().is_empty());
                    let duration_sec = tr
                        .get("length")
                        .and_then(|v| v.as_u64())
                        .map(|ms| (ms / 1000) as u32);

                    tracks.push(CatalogReleaseTrack {
                        position: if media.len() > 1 {
                            format!("{disc_no}-{track_no:02}")
                        } else {
                            format!("{track_no:02}")
                        },
                        disc_number: Some(disc_no),
                        track_number: Some(track_no),
                        title: tr_title,
                        artist: tr_artist,
                        composer: None,
                        duration_sec,
                    });
                }
            }
        }
    }

    let caa_url = format!("https://coverartarchive.org/release/{release_id}/front-500");
    let mut cover_data_url = None;
    let mut cover_mime = None;
    if download_cover {
        if let Ok(img_resp) = client.get(&caa_url).send().await {
            if img_resp.status().is_success() {
                if let Ok(bytes) = img_resp.bytes().await {
                    if bytes.len() > 256 {
                        let mime = if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
                            "image/png"
                        } else {
                            "image/jpeg"
                        };
                        let b64 = STANDARD.encode(&bytes);
                        cover_data_url = Some(format!("data:{mime};base64,{b64}"));
                        cover_mime = Some(mime.to_string());
                    }
                }
            }
        }
    }

    let english_title = rg_title.or_else(|| translate_japanese_music_terms_to_english(&title));
    let english_artist = if has_cjk_or_japanese_chars(&album_artist) && !sort_artist_parts.is_empty()
    {
        Some(sort_artist_parts.join(", "))
    } else {
        translate_japanese_music_terms_to_english(&album_artist)
    };
    Ok(CatalogReleaseDetail {
        summary: CatalogReleaseSummary {
            provider: "musicbrainz".to_string(),
            release_id: release_id.to_string(),
            title,
            album_artist,
            english_title,
            english_artist,
            year,
            country,
            label: None,
            format: Some("MusicBrainz Release".to_string()),
            genre: None,
            track_count: Some(tracks.len()),
            thumb_url: Some(caa_url.clone()),
            cover_url: Some(caa_url),
            web_url: format!("https://musicbrainz.org/release/{release_id}"),
        },
        tracks,
        cover_data_url,
        cover_mime,
    })
}

fn norm_title(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

/// Builds a Two-Tier Staged Operation Preview matching `local_tracks` against a `CatalogReleaseDetail`:
/// - **Collection-Level**: `Album`, `Album Artist`, `Year`, `Genre`, and embedded `Cover Artwork`.
/// - **Track-Level**: Matches each local file to its release track slot (by `(disc, track_number)` or normalized title),
///   filling `Track #`, `Disc #`, `Composer` (from Discogs `extraartists`), and track `Artist` / `Title`
///   without ever overwriting an individual track's artist/composer with the compilation's `Album Artist`!
pub fn build_collection_enrichment_preview(
    local_tracks: &[LocalTrackRecord],
    release: CatalogReleaseDetail,
    is_ost_top_level: bool,
) -> ReleaseEnrichmentPreview {
    let mut matched_track_count = 0usize;
    let mut align_tags_only_operations = Vec::new();
    let mut align_and_consolidate_operations = Vec::new();

    // Detect if local tracks all belong to a specific disc (e.g. `Club Mix (disc 1)`)
    let forced_local_disc: Option<u32> = local_tracks.first().and_then(|t| {
        let lower = t.album_title.to_ascii_lowercase();
        for d in 1..=9u32 {
            if lower.contains(&format!("disc {d}")) || lower.contains(&format!("cd {d}")) {
                return Some(d);
            }
        }
        None
    });

    let canonical_album_artist = if let Some(dj) = local_tracks
        .first()
        .and_then(|t| extract_dj_mix_artist(&t.album_title))
    {
        dj
    } else {
        release.summary.album_artist.clone()
    };

    let canonical_album = release.summary.title.clone();
    let mount_root = local_tracks
        .first()
        .map(|t| t.mount_root.clone())
        .unwrap_or_default();

    let safe_album = sanitize_path_component(&canonical_album);
    let target_folder = if is_ost_top_level {
        Path::new(&mount_root).join(&safe_album)
    } else {
        Path::new(&mount_root)
            .join(sanitize_path_component(&canonical_album_artist))
            .join(&safe_album)
    };

    for t in local_tracks {
        let (fn_disc, fn_track) = parse_disc_and_track_from_filename(&t.path);
        let eff_disc = t.disc_number.or(fn_disc).or(forced_local_disc);
        let eff_track = t.track_number.filter(|&n| n > 0).or(fn_track);
        let t_norm = norm_title(&t.title);

        // Find matching track in `release.tracks`
        let matched_rel_track = release
            .tracks
            .iter()
            .find(|rt| {
                if let (Some(lt), Some(rtt)) = (eff_track, rt.track_number) {
                    let disc_ok = match (eff_disc, rt.disc_number) {
                        (Some(ld), Some(rd)) => ld == rd,
                        _ => true,
                    };
                    if disc_ok && lt == rtt {
                        return true;
                    }
                }
                false
            })
            .or_else(|| {
                release.tracks.iter().find(|rt| {
                    let rn = norm_title(&rt.title);
                    !rn.is_empty() && (rn == t_norm || t_norm.contains(&rn) || rn.contains(&t_norm))
                })
            });

        if matched_rel_track.is_some() {
            matched_track_count += 1;
        }

        let mut patch = TagPatch::default();
        let mut tag_diffs = Vec::new();

        // Tier 1: Collection-Level Metadata (`Album Artist`, `Album`, `Year`, `Genre`, `Artwork`)
        let cur_aa = t.album_artist.as_deref().map(str::trim).unwrap_or("");
        if cur_aa != canonical_album_artist {
            patch.album_artist = Some(canonical_album_artist.clone());
            tag_diffs.push(TagFieldDiff {
                field: "Album Artist".to_string(),
                old_value: cur_aa.to_string(),
                new_value: canonical_album_artist.clone(),
            });
        }

        if let Some(yr) = release.summary.year {
            if t.release_year != Some(yr as i32) {
                patch.year = Some(yr);
                tag_diffs.push(TagFieldDiff {
                    field: "Year".to_string(),
                    old_value: t.release_year.map(|y| y.to_string()).unwrap_or_default(),
                    new_value: yr.to_string(),
                });
            }
        }

        if let Some(ref g) = release.summary.genre {
            patch.genre = Some(g.clone());
            tag_diffs.push(TagFieldDiff {
                field: "Genre".to_string(),
                old_value: String::new(),
                new_value: g.clone(),
            });
        }

        // Tier 2: Track-Level Metadata (`Track #`, `Disc #`, `Composer`, `Artist`, `Title`)
        if let Some(rt) = matched_rel_track {
            if let Some(tn) = rt.track_number {
                if t.track_number != Some(tn) {
                    patch.track_number = Some(tn);
                    tag_diffs.push(TagFieldDiff {
                        field: "Track #".to_string(),
                        old_value: t.track_number.map(|n| n.to_string()).unwrap_or_default(),
                        new_value: tn.to_string(),
                    });
                }
            }
            if let Some(dn) = rt.disc_number.or(eff_disc) {
                if t.disc_number != Some(dn) {
                    patch.disc_number = Some(dn);
                    tag_diffs.push(TagFieldDiff {
                        field: "Disc #".to_string(),
                        old_value: t.disc_number.map(|n| n.to_string()).unwrap_or_default(),
                        new_value: dn.to_string(),
                    });
                }
            }
            if let Some(ref comp) = rt.composer {
                patch.composer = Some(comp.clone());
                tag_diffs.push(TagFieldDiff {
                    field: "Composer".to_string(),
                    old_value: String::new(),
                    new_value: comp.clone(),
                });
            }
            // Only update track-level Artist if the release track has a specific track artist
            // AND the local track's current artist is generic or misassigned to the DJ mixer
            if let Some(ref tr_art) = rt.artist {
                let cur_track_art = t
                    .parsed_artists()
                    .into_iter()
                    .next()
                    .unwrap_or_default();
                if (cur_track_art.is_empty()
                    || cur_track_art.eq_ignore_ascii_case("Unknown Artist")
                    || cur_track_art.eq_ignore_ascii_case(&canonical_album_artist))
                    && &cur_track_art != tr_art
                {
                    patch.artist = Some(tr_art.clone());
                    tag_diffs.push(TagFieldDiff {
                        field: "Artist (Track)".to_string(),
                        old_value: cur_track_art,
                        new_value: tr_art.clone(),
                    });
                }
            }
        }

        let has_art = t.art_hash.as_deref().map(|h| !h.is_empty()).unwrap_or(false);
        let mut new_art_summary = None;
        if !has_art {
            if let Some(ref data_url) = release.cover_data_url {
                patch.artwork_base64 = Some(data_url.clone());
                patch.artwork_mime = release.cover_mime.clone();
                new_art_summary = Some(format!(
                    "Embed {} release cover artwork",
                    release.summary.provider
                ));
            }
        }

        let fname = Path::new(&t.path)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("track.mp3");
        let dst_path = target_folder.join(fname).to_string_lossy().to_string();
        let needs_move = !mount_root.is_empty() && dst_path != t.path;

        let signal_label = format!(
            "{} Release #{} ('{}' · {})",
            release.summary.provider.to_uppercase(),
            release.summary.release_id,
            release.summary.title,
            release
                .summary
                .year
                .map(|y| y.to_string())
                .unwrap_or_else(|| "n/a".to_string())
        );

        if !tag_diffs.is_empty() || new_art_summary.is_some() {
            align_tags_only_operations.push(StagedOperationInput {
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
                signals: vec![signal_label.clone()],
            });
        }

        if !tag_diffs.is_empty() || new_art_summary.is_some() || needs_move {
            align_and_consolidate_operations.push(StagedOperationInput {
                kind: if needs_move {
                    OperationKind::MoveRename
                } else if new_art_summary.is_some() && tag_diffs.is_empty() {
                    OperationKind::ArtEmbed
                } else {
                    OperationKind::TagEdit
                },
                mount_root: mount_root.clone(),
                old_path: t.path.clone(),
                new_path: if needs_move { Some(dst_path) } else { None },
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
                signals: vec![signal_label],
            });
        }
    }

    let english_title = release
        .summary
        .english_title
        .clone()
        .or_else(|| translate_japanese_music_terms_to_english(&canonical_album));
    let english_artist = release
        .summary
        .english_artist
        .clone()
        .or_else(|| translate_japanese_music_terms_to_english(&canonical_album_artist));

    let mut align_and_consolidate_english_operations = Vec::new();
    if english_title.is_some() || english_artist.is_some() {
        let eng_album = english_title
            .clone()
            .unwrap_or_else(|| canonical_album.clone());
        let eng_artist = english_artist
            .clone()
            .unwrap_or_else(|| canonical_album_artist.clone());
        let safe_eng_album = sanitize_path_component(&eng_album);
        let eng_target_folder = if is_ost_top_level {
            Path::new(&mount_root).join(&safe_eng_album)
        } else {
            Path::new(&mount_root)
                .join(sanitize_path_component(&eng_artist))
                .join(&safe_eng_album)
        };

        for op in &align_and_consolidate_operations {
            let mut eng_op = op.clone();
            let fname = Path::new(&op.old_path)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("track.mp3");
            let eng_dst = eng_target_folder.join(fname).to_string_lossy().to_string();
            let needs_move = !mount_root.is_empty() && eng_dst != op.old_path;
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
            eng_op.tag_patch = Some(patch);
            align_and_consolidate_english_operations.push(eng_op);
        }
    }

    ReleaseEnrichmentPreview {
        release,
        matched_track_count,
        total_local_tracks: local_tracks.len(),
        align_tags_only_operations,
        align_and_consolidate_operations,
        english_title,
        english_artist,
        align_and_consolidate_english_operations,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeepCatalogMatchedTrack {
    pub path: String,
    pub title: String,
    pub current_album: String,
    pub current_track_number: Option<u32>,
    pub catalog_track_number: Option<u32>,
    pub catalog_disc_number: Option<u32>,
    pub catalog_title: String,
    pub is_from_other_folder: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeepCatalogRecommendation {
    pub id: String,
    pub kind: String, // "compilation_consolidation" | "misplaced_track_in_album"
    pub artist: String,
    pub target_album: String,
    pub provider: String,
    pub release_id: String,
    pub release_year: Option<u32>,
    pub release_web_url: String,
    pub cover_data_url: Option<String>,
    pub catalog_total_tracks: usize,
    pub already_in_target_count: usize,
    pub absorbed_from_other_folders_count: usize,
    pub final_owned_count: usize,
    pub source_albums_absorbed: Vec<String>,
    pub summary_headline: String,
    pub explanation: String,
    pub matched_tracks: Vec<DeepCatalogMatchedTrack>,
    pub operations: Vec<StagedOperationInput>,
}

/// Cleans leading/trailing quotes and noise (e.g. `"'Cryin'''"` -> `"cryin"`) so fuzzy track title
/// comparison matches across studio and compilation tracklists.
pub fn normalize_song_title_for_catalog(raw: &str) -> String {
    let mut s = raw.trim().replace(['\'', '’', '"', '`'], "");
    // Strip trailing "(Live)", "(Remastered)", etc. only if comparing base song identity
    if let Some(open) = s.find(" (") {
        let inside = s[open + 2..].to_ascii_lowercase();
        if inside.starts_with("remaster") || inside.starts_with("lp version") || inside.starts_with("album version") {
            s = s[..open].to_string();
        }
    }
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

pub fn titles_match_catalog(local_title: &str, catalog_title: &str) -> bool {
    if titles_match_single_part(local_title, catalog_title) {
        return true;
    }
    // Many CD releases on MusicBrainz/Discogs combine a final track and its hidden track with " / ".
    // Match if `local_title` matches any part!
    if catalog_title.contains(" / ") {
        for part in catalog_title.split(" / ") {
            if titles_match_single_part(local_title, part) {
                return true;
            }
        }
    }
    false
}

fn titles_match_single_part(local_title: &str, catalog_title: &str) -> bool {
    let ln = normalize_song_title_for_catalog(local_title);
    let cn = normalize_song_title_for_catalog(catalog_title);
    if ln.is_empty() || cn.is_empty() {
        return false;
    }
    if ln == cn {
        return true;
    }
    // Avoid matching "(Live)" recordings to studio tracks
    let local_is_live = local_title.to_ascii_lowercase().contains("(live");
    let cat_is_live = catalog_title.to_ascii_lowercase().contains("(live");
    if local_is_live != cat_is_live {
        return false;
    }
    // Only allow prefix/substring match when both normalized titles are at least 6 chars
    // AND their lengths are within 80% of each other (so "cryin" [5] never falsely matches "youseemecrying" [14]!)
    let min_len = ln.len().min(cn.len());
    let max_len = ln.len().max(cn.len());
    min_len >= 6 && (min_len * 100 / max_len >= 80) && (ln.starts_with(&cn) || cn.starts_with(&ln))
}

/// Evaluates an artist's owned tracks across all their folders against official catalog tracklists
/// (`official_releases`, fetched from Discogs and/or MusicBrainz) to produce Second-Pass Deep Quality recommendations:
/// 1. **`compilation_consolidation` / `studio_album_reassociation`**: When an artist has an anchor album/compilation
///    and 1–4 track studio fragments that belong to that anchor release's official tracklist.
/// 2. **`misplaced_track_in_album`**: When a track sitting inside an album folder does NOT exist on that album's
///    official tracklist, but DOES exist on another official release by the same artist.
pub fn evaluate_artist_catalog_against_releases(
    artist_name: &str,
    artist_tracks: &[LocalTrackRecord],
    official_releases: &[CatalogReleaseDetail],
) -> Vec<DeepCatalogRecommendation> {
    use std::collections::{BTreeSet, HashMap};
    let mut recommendations = Vec::new();
    if artist_tracks.is_empty() || official_releases.is_empty() {
        return recommendations;
    }

    let mount_root = artist_tracks
        .first()
        .map(|t| t.mount_root.clone())
        .unwrap_or_default();

    // Group local tracks by their current normalized album key
    let mut by_local_album: HashMap<String, Vec<&LocalTrackRecord>> = HashMap::new();
    for t in artist_tracks {
        let key = crate::consolidation::normalize_album_key(&t.album_title);
        by_local_album.entry(key).or_default().push(t);
    }

    // 1) Check every official release to see if it can absorb scattered 1..=4 track fragments from other folders
    for rel in official_releases {
        if rel.tracks.len() < 4 {
            continue;
        }
        let rel_key = crate::consolidation::normalize_album_key(&rel.summary.title);
        let rel_lower = rel.summary.title.to_ascii_lowercase();
        let rel_fmt_lower = rel
            .summary
            .format
            .as_deref()
            .unwrap_or("")
            .to_ascii_lowercase();
        let is_compilation_release = rel_fmt_lower.contains("compilation")
            || rel_lower.contains("greatest hits")
            || rel_lower.contains("best of")
            || rel_lower.contains("anthology")
            || rel_lower.contains("collection")
            || rel_lower.contains("chronicle")
            || rel_lower.contains("singles");
        let mut already_in_target = 0usize;
        let mut absorbed_from_other = 0usize;
        let mut source_albums = BTreeSet::new();
        let mut matched_tracks = Vec::new();
        let mut operations = Vec::new();

        let target_folder = Path::new(&mount_root)
            .join(sanitize_path_component(artist_name))
            .join(sanitize_path_component(&rel.summary.title));

        // Pre-compute which catalog track positions are ALREADY present inside the target album folder
        // so we NEVER absorb a duplicate copy of a song from another folder into an album that already has it!
        let mut owned_in_target_positions: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        for t in artist_tracks {
            if crate::consolidation::normalize_album_key(&t.album_title) == rel_key {
                if let Some(cat_track) = rel.tracks.iter().find(|rt| {
                    if !is_compilation_release
                        && rel.tracks.len() > 24
                        && rt.disc_number.unwrap_or(1) > 1
                    {
                        return false;
                    }
                    titles_match_catalog(&t.title, &rt.title)
                }) {
                    owned_in_target_positions.insert(cat_track.position.clone());
                }
            }
        }

        let mut internal_track_no_fixes = 0usize;

        for t in artist_tracks {
            let cur_alb_key = crate::consolidation::normalize_album_key(&t.album_title);
            let cur_album_len = by_local_album.get(&cur_alb_key).map(|v| v.len()).unwrap_or(0);
            let in_target_already = cur_alb_key == rel_key;

            // Only absorb tracks from OTHER folders if that other folder is a small fragment (<= 4 tracks)
            // OR if the track is actually misplaced in its current folder!
            if !in_target_already && cur_album_len > 4 {
                continue;
            }

            let Some(cat_track) = rel
                .tracks
                .iter()
                .find(|rt| {
                    // For non-compilation studio albums that happen to have a multi-disc deluxe edition
                    // (e.g. a 25th Anniversary Box Set with a live concert on Disc 2..5), only match against
                    // Disc 1 (the original studio album tracklist) so live bonus discs don't claim songs from other eras!
                    if !is_compilation_release && rel.tracks.len() > 24 && rt.disc_number.unwrap_or(1) > 1 {
                        return false;
                    }
                    titles_match_catalog(&t.title, &rt.title)
                })
            else {
                continue;
            };

            // Guard against absorbing a duplicate copy of a track that already exists in the target album folder!
            if !in_target_already && owned_in_target_positions.contains(&cat_track.position) {
                continue;
            }

            if in_target_already {
                already_in_target += 1;
                if cat_track.track_number.is_some() && t.track_number != cat_track.track_number {
                    internal_track_no_fixes += 1;
                }
            } else {
                absorbed_from_other += 1;
                source_albums.insert(t.album_title.clone());
            }

            matched_tracks.push(DeepCatalogMatchedTrack {
                path: t.path.clone(),
                title: t.title.clone(),
                current_album: t.album_title.clone(),
                current_track_number: t.track_number,
                catalog_track_number: cat_track.track_number,
                catalog_disc_number: cat_track.disc_number,
                catalog_title: cat_track.title.clone(),
                is_from_other_folder: !in_target_already,
            });

            // Build staged operation to align tags (Album, Album Artist, Year, Track #, Composer, Artwork)
            // and move absorbed tracks into `/<MountRoot>/<Artist>/<TargetAlbum>/<TT> <Title>.<ext>`
            let mut patch = TagPatch::default();
            let mut diffs = Vec::new();

            if t.album_title != rel.summary.title {
                patch.album = Some(rel.summary.title.clone());
                diffs.push(TagFieldDiff {
                    field: "Album".to_string(),
                    old_value: t.album_title.clone(),
                    new_value: rel.summary.title.clone(),
                });
            }
            if t.album_artist.as_deref() != Some(artist_name) {
                patch.album_artist = Some(artist_name.to_string());
                diffs.push(TagFieldDiff {
                    field: "Album Artist".to_string(),
                    old_value: t.album_artist.clone().unwrap_or_default(),
                    new_value: artist_name.to_string(),
                });
            }
            if let Some(yr) = rel.summary.year {
                if t.release_year != Some(yr as i32) {
                    patch.year = Some(yr);
                    diffs.push(TagFieldDiff {
                        field: "Year".to_string(),
                        old_value: t.release_year.map(|y| y.to_string()).unwrap_or_default(),
                        new_value: yr.to_string(),
                    });
                }
            }
            if let Some(tn) = cat_track.track_number {
                if t.track_number != Some(tn) {
                    patch.track_number = Some(tn);
                    diffs.push(TagFieldDiff {
                        field: "Track #".to_string(),
                        old_value: t.track_number.map(|n| n.to_string()).unwrap_or_default(),
                        new_value: tn.to_string(),
                    });
                }
            }
            if let Some(ref comp) = cat_track.composer {
                patch.composer = Some(comp.clone());
                diffs.push(TagFieldDiff {
                    field: "Composer".to_string(),
                    old_value: String::new(),
                    new_value: comp.clone(),
                });
            }

            let has_art = t.art_hash.as_deref().map(|h| !h.is_empty()).unwrap_or(false);
            let mut new_art_summary = None;
            if !has_art {
                if let Some(ref data_url) = rel.cover_data_url {
                    patch.artwork_base64 = Some(data_url.clone());
                    patch.artwork_mime = rel.cover_mime.clone();
                    new_art_summary = Some(format!(
                        "Embed {} cover art",
                        rel.summary.provider.to_uppercase()
                    ));
                }
            }

            let ext = Path::new(&t.path)
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("mp3");
            let clean_song = sanitize_path_component(t.title.trim().trim_matches('\''));
            let new_fname = match cat_track.track_number {
                Some(tn) => format!("{tn:02} {clean_song}.{ext}"),
                None => Path::new(&t.path)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("track.mp3")
                    .to_string(),
            };
            let dst_path = target_folder.join(new_fname).to_string_lossy().to_string();
            let needs_move = !mount_root.is_empty() && dst_path != t.path;

            if !diffs.is_empty() || new_art_summary.is_some() || needs_move {
                operations.push(StagedOperationInput {
                    kind: if needs_move {
                        OperationKind::MoveRename
                    } else {
                        OperationKind::TagEdit
                    },
                    mount_root: mount_root.clone(),
                    old_path: t.path.clone(),
                    new_path: if needs_move { Some(dst_path) } else { None },
                    tag_patch: if !diffs.is_empty() || new_art_summary.is_some() {
                        Some(patch)
                    } else {
                        None
                    },
                    tag_diffs: diffs,
                    old_art_summary: Some(if has_art {
                        "Embedded".to_string()
                    } else {
                        "Missing".to_string()
                    }),
                    new_art_summary,
                    signals: vec![format!(
                        "Deep Catalog Consolidation -> {} ({} #{})",
                        rel.summary.title,
                        rel.summary.provider.to_uppercase(),
                        rel.summary.release_id
                    )],
                });
            }
        }

        let final_owned = already_in_target + absorbed_from_other;

        // Check if any absorbed track came from a 1-track single or stray compilation folder
        let absorbs_stray_single = matched_tracks.iter().any(|mt| {
            if !mt.is_from_other_folder {
                return false;
            }
            let src_key = crate::consolidation::normalize_album_key(&mt.current_album);
            let src_len = by_local_album.get(&src_key).map(|v| v.len()).unwrap_or(0);
            src_len == 1
        });

        // Recommend consolidation / studio-album reassociation when:
        // 1) An existing album/compilation already has >= 3 tracks
        //    and absorbs >= 1 stranded track from a 1..=4 track folder, OR
        // 2) An existing compilation folder has >= 1 track and absorbs >= 3 tracks from 1..=4 track fragments, OR
        // 3) An existing studio album has >= 1 track
        //    and rescues >= 1 track from a 1-track single / third-party compilation folder, OR
        // 4) An established album folder (>= 5 tracks) has tracks with mismatched track numbers
        //    compared to its official Discogs/MusicBrainz tracklist (`internal_track_no_fixes >= 1`)!
        if (already_in_target >= 3 && absorbed_from_other >= 1 && final_owned >= 4)
            || (already_in_target >= 1 && absorbed_from_other >= 3 && final_owned >= 4)
            || (!is_compilation_release
                && already_in_target >= 1
                && absorbed_from_other >= 1
                && absorbs_stray_single
                && final_owned >= 2)
            || (already_in_target >= 5 && internal_track_no_fixes >= 1)
        {
            let src_list: Vec<String> = source_albums.into_iter().collect();
            let rec_kind = if is_compilation_release {
                "compilation_consolidation"
            } else {
                "studio_album_reassociation"
            };
            let action_verb = if is_compilation_release {
                "Consolidate into Compilation"
            } else {
                "Reassociate to Studio Album"
            };
            recommendations.push(DeepCatalogRecommendation {
                id: format!("deep_consol_{}_{}", rel.summary.provider, rel.summary.release_id),
                kind: rec_kind.to_string(),
                artist: artist_name.to_string(),
                target_album: rel.summary.title.clone(),
                provider: rel.summary.provider.clone(),
                release_id: rel.summary.release_id.clone(),
                release_year: rel.summary.year,
                release_web_url: rel.summary.web_url.clone(),
                cover_data_url: rel.cover_data_url.clone(),
                catalog_total_tracks: rel.tracks.len(),
                already_in_target_count: already_in_target,
                absorbed_from_other_folders_count: absorbed_from_other,
                final_owned_count: final_owned,
                source_albums_absorbed: src_list.clone(),
                summary_headline: format!(
                    "{}: {} — '{}' ({} -> {} / {} tracks)",
                    action_verb,
                    artist_name,
                    rel.summary.title,
                    already_in_target,
                    final_owned,
                    rel.tracks.len()
                ),
                explanation: format!(
                    "You already own {} track(s) in '{}' and {} matching track(s) in other small/stray folders ({}). All {} tracks appear on the official {} release '{}' ({}), giving you {}/{} tracks in '{}' with official track numbers.",
                    already_in_target,
                    rel.summary.title,
                    absorbed_from_other,
                    src_list.join(", "),
                    final_owned,
                    rel.summary.provider.to_uppercase(),
                    rel.summary.title,
                    rel.summary.year.map(|y| y.to_string()).unwrap_or_else(|| "n/a".to_string()),
                    final_owned,
                    rel.tracks.len(),
                    rel.summary.title
                ),
                matched_tracks,
                operations,
            });
        }
    }

    // 2) Check B: Misplaced Track in Album (a track sits in an album folder whose official tracklist does NOT contain it!)
    for (alb_key, tracks_in_folder) in &by_local_album {
        let Some(folder_rel) = official_releases
            .iter()
            .find(|r| crate::consolidation::normalize_album_key(&r.summary.title) == *alb_key)
        else {
            continue;
        };
        if folder_rel.tracks.is_empty() {
            continue;
        }
        // Only trust `folder_rel` as the authoritative tracklist for this folder if at least 1 track in the folder actually matches it
        let valid_matches_in_folder = tracks_in_folder
            .iter()
            .filter(|t| {
                folder_rel
                    .tracks
                    .iter()
                    .any(|rt| titles_match_catalog(&t.title, &rt.title))
            })
            .count();
        if valid_matches_in_folder == 0 {
            continue;
        }

        for t in tracks_in_folder {
            let exists_on_current_album = folder_rel
                .tracks
                .iter()
                .any(|rt| titles_match_catalog(&t.title, &rt.title));
            if exists_on_current_album {
                continue;
            }

            // Find which OTHER official release(s) by this artist actually contain this song!
            // Prefer a studio album where track_number matches `t.track_number`, or fallback to any matching release,
            // AND never propose moving into a destination album folder that ALREADY owns this song!
            let mut best_home: Option<(&CatalogReleaseDetail, &CatalogReleaseTrack)> = None;
            for candidate_rel in official_releases {
                let cand_key = crate::consolidation::normalize_album_key(&candidate_rel.summary.title);
                if cand_key == *alb_key {
                    continue;
                }
                if let Some(cat_tr) = candidate_rel
                    .tracks
                    .iter()
                    .find(|rt| titles_match_catalog(&t.title, &rt.title))
                {
                    let already_owned_in_dest = by_local_album
                        .get(&cand_key)
                        .map(|dest_tracks| {
                            dest_tracks
                                .iter()
                                .any(|dt| titles_match_catalog(&dt.title, &cat_tr.title))
                        })
                        .unwrap_or(false);
                    if already_owned_in_dest {
                        continue;
                    }
                    let exact_track_no =
                        t.track_number.is_some() && t.track_number == cat_tr.track_number;
                    if best_home.is_none() || exact_track_no {
                        best_home = Some((candidate_rel, cat_tr));
                        if exact_track_no {
                            break;
                        }
                    }
                }
            }

            if let Some((true_rel, true_tr)) = best_home {
                let target_folder = Path::new(&mount_root)
                    .join(sanitize_path_component(artist_name))
                    .join(sanitize_path_component(&true_rel.summary.title));
                let ext = Path::new(&t.path)
                    .extension()
                    .and_then(|s| s.to_str())
                    .unwrap_or("mp3");
                let clean_title = t.title.trim().trim_matches('\'').to_string();
                let new_fname = match true_tr.track_number {
                    Some(tn) => format!("{tn:02} {}.{ext}", sanitize_path_component(&clean_title)),
                    None => Path::new(&t.path)
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("track.mp3")
                        .to_string(),
                };
                let dst_path = target_folder.join(new_fname).to_string_lossy().to_string();

                let mut patch = TagPatch {
                    title: Some(true_tr.title.clone()),
                    album: Some(true_rel.summary.title.clone()),
                    album_artist: Some(artist_name.to_string()),
                    track_number: true_tr.track_number,
                    year: true_rel.summary.year,
                    composer: true_tr.composer.clone(),
                    ..Default::default()
                };
                let has_art = t.art_hash.as_deref().map(|h| !h.is_empty()).unwrap_or(false);
                if !has_art {
                    patch.artwork_base64 = true_rel.cover_data_url.clone();
                    patch.artwork_mime = true_rel.cover_mime.clone();
                }

                let mut diffs = vec![TagFieldDiff {
                    field: "Album".to_string(),
                    old_value: t.album_title.clone(),
                    new_value: true_rel.summary.title.clone(),
                }];
                if t.title != true_tr.title {
                    diffs.push(TagFieldDiff {
                        field: "Title".to_string(),
                        old_value: t.title.clone(),
                        new_value: true_tr.title.clone(),
                    });
                }
                if let Some(tn) = true_tr.track_number {
                    if t.track_number != Some(tn) {
                        diffs.push(TagFieldDiff {
                            field: "Track #".to_string(),
                            old_value: t.track_number.map(|n| n.to_string()).unwrap_or_default(),
                            new_value: tn.to_string(),
                        });
                    }
                }
                if let Some(yr) = true_rel.summary.year {
                    diffs.push(TagFieldDiff {
                        field: "Year".to_string(),
                        old_value: t.release_year.map(|y| y.to_string()).unwrap_or_default(),
                        new_value: yr.to_string(),
                    });
                }

                recommendations.push(DeepCatalogRecommendation {
                    id: format!(
                        "deep_misplaced_{}_{}",
                        true_rel.summary.release_id,
                        sanitize_path_component(&t.title)
                    ),
                    kind: "misplaced_track_in_album".to_string(),
                    artist: artist_name.to_string(),
                    target_album: true_rel.summary.title.clone(),
                    provider: true_rel.summary.provider.clone(),
                    release_id: true_rel.summary.release_id.clone(),
                    release_year: true_rel.summary.year,
                    release_web_url: true_rel.summary.web_url.clone(),
                    cover_data_url: true_rel.cover_data_url.clone(),
                    catalog_total_tracks: true_rel.tracks.len(),
                    already_in_target_count: by_local_album
                        .get(&crate::consolidation::normalize_album_key(&true_rel.summary.title))
                        .map(|v| v.len())
                        .unwrap_or(0),
                    absorbed_from_other_folders_count: 1,
                    final_owned_count: by_local_album
                        .get(&crate::consolidation::normalize_album_key(&true_rel.summary.title))
                        .map(|v| v.len() + 1)
                        .unwrap_or(1),
                    source_albums_absorbed: vec![t.album_title.clone()],
                    summary_headline: format!(
                        "Misplaced Track: '{}' is not on '{}' -> Move to '{}' (Track #{})",
                        t.title,
                        t.album_title,
                        true_rel.summary.title,
                        true_tr.track_number.unwrap_or(0)
                    ),
                    explanation: format!(
                        "'{}' is currently inside '{}', but the official {} tracklist for '{}' does not contain this song. It matches Track #{} on '{}' ({}).",
                        t.title,
                        t.album_title,
                        folder_rel.summary.provider.to_uppercase(),
                        t.album_title,
                        true_tr.track_number.unwrap_or(0),
                        true_rel.summary.title,
                        true_rel
                            .summary
                            .year
                            .map(|y| y.to_string())
                            .unwrap_or_else(|| "n/a".to_string())
                    ),
                    matched_tracks: vec![DeepCatalogMatchedTrack {
                        path: t.path.clone(),
                        title: t.title.clone(),
                        current_album: t.album_title.clone(),
                        current_track_number: t.track_number,
                        catalog_track_number: true_tr.track_number,
                        catalog_disc_number: true_tr.disc_number,
                        catalog_title: true_tr.title.clone(),
                        is_from_other_folder: true,
                    }],
                    operations: vec![StagedOperationInput {
                        kind: OperationKind::MoveRename,
                        mount_root: mount_root.clone(),
                        old_path: t.path.clone(),
                        new_path: Some(dst_path),
                        tag_patch: Some(patch),
                        tag_diffs: diffs,
                        old_art_summary: None,
                        new_art_summary: None,
                        signals: vec![format!(
                            "Deep Catalog Fix: '{}' not on '{}' -> '{}' Track #{}",
                            t.title,
                            t.album_title,
                            true_rel.summary.title,
                            true_tr.track_number.unwrap_or(0)
                        )],
                    }],
                });
            }
        }
    }

    recommendations
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DeepCatalogScanSummary {
    pub query: Option<String>,
    pub matched_tracks: usize,
    pub matched_artists: usize,
    pub matched_albums: usize,
    pub single_folder_cohesive_albums: usize,
    pub sample_matched_albums: Vec<String>,
    pub note: String,
}

type DeepCandidateBucket = (String, Vec<LocalTrackRecord>, usize, bool);

fn build_deep_catalog_candidates(
    all_tracks: &[LocalTrackRecord],
    query_filter: Option<&str>,
    max_artists: usize,
) -> (Vec<DeepCandidateBucket>, DeepCatalogScanSummary) {
    use std::collections::{BTreeSet, HashMap, HashSet};
    use unicode_normalization::UnicodeNormalization;

    let trimmed_query = query_filter.map(str::trim).filter(|s| !s.is_empty());
    let filter_art_key = trimmed_query.map(crate::artist_containers::canonicalize_artist_key);
    let filter_alb_key = trimmed_query.map(crate::consolidation::normalize_album_key);
    let filter_lower = trimmed_query.map(|s| s.to_ascii_lowercase());

    // 1. Collect tracks grouped into artist (or VA album) buckets, plus matched tracks when filtered
    let mut full_by_bucket: HashMap<String, (String, Vec<LocalTrackRecord>)> = HashMap::new();
    let mut matched_tracks: Vec<&LocalTrackRecord> = Vec::new();
    let mut matched_bucket_keys: HashSet<String> = HashSet::new();

    for t in all_tracks {
        if t.mount_root.trim().is_empty() {
            continue;
        }
        let raw_eff = t
            .album_artist
            .clone()
            .filter(|s| !s.trim().is_empty() && !s.eq_ignore_ascii_case("Various Artists"))
            .unwrap_or_else(|| t.effective_artist());
        let is_generic = raw_eff.trim().is_empty()
            || raw_eff.eq_ignore_ascii_case("Various Artists")
            || raw_eff.eq_ignore_ascii_case("Unknown Artist");

        let (bucket_key, bucket_display) = if is_generic {
            if trimmed_query.is_none() {
                continue;
            }
            let ak = crate::consolidation::normalize_album_key(&t.album_title);
            if ak.is_empty() {
                continue;
            }
            (format!("album::{ak}"), t.album_title.clone())
        } else {
            let ak = crate::artist_containers::canonicalize_artist_key(&raw_eff);
            if ak.is_empty() {
                continue;
            }
            (ak, raw_eff.clone())
        };

        if let Some(q_low) = filter_lower.as_deref() {
            let art_norm = crate::artist_containers::canonicalize_artist_key(&raw_eff);
            let artist_hit = filter_art_key
                .as_deref()
                .is_some_and(|fk| !fk.is_empty() && art_norm.contains(fk))
                || raw_eff.to_ascii_lowercase().contains(q_low);
            let alb_norm = crate::consolidation::normalize_album_key(&t.album_title);
            let album_hit = filter_alb_key
                .as_deref()
                .is_some_and(|ak| !ak.is_empty() && alb_norm.contains(ak))
                || t.album_title.to_ascii_lowercase().contains(q_low);

            if artist_hit || album_hit {
                matched_tracks.push(t);
                matched_bucket_keys.insert(bucket_key.clone());
            }
        }

        let entry = full_by_bucket
            .entry(bucket_key)
            .or_insert_with(|| (bucket_display, Vec::new()));
        entry.1.push(t.clone());
    }

    let mut summary = DeepCatalogScanSummary {
        query: trimmed_query.map(ToOwned::to_owned),
        ..Default::default()
    };

    if let Some(q) = trimmed_query {
        summary.matched_tracks = matched_tracks.len();
        summary.matched_artists = matched_bucket_keys.len();

        let mut album_dirs: HashMap<String, (String, HashSet<String>)> = HashMap::new();
        let mut ordered_titles: BTreeSet<String> = BTreeSet::new();
        for t in &matched_tracks {
            let alb_key = crate::consolidation::normalize_album_key(&t.album_title);
            if alb_key.is_empty() {
                continue;
            }
            let dir: String = std::path::Path::new(&t.path)
                .parent()
                .map(|p| p.to_string_lossy().nfc().collect())
                .unwrap_or_default();
            ordered_titles.insert(t.album_title.clone());
            let e = album_dirs
                .entry(alb_key)
                .or_insert_with(|| (t.album_title.clone(), HashSet::new()));
            if !dir.is_empty() {
                e.1.insert(dir);
            }
        }
        summary.matched_albums = album_dirs.len();
        summary.single_folder_cohesive_albums =
            album_dirs.values().filter(|(_, dirs)| dirs.len() <= 1).count();
        summary.sample_matched_albums = ordered_titles.into_iter().take(5).collect();
        summary.note = if summary.matched_tracks == 0 {
            format!("No artists or albums matching \"{q}\" were found in the local library cache.")
        } else if summary.matched_albums > 0
            && summary.single_folder_cohesive_albums == summary.matched_albums
        {
            format!(
                "Matched {} album(s) ({} tracks) for \"{q}\" — already cohesive in 1 folder each with no cross-folder splits. Use Collections & Metadata Workbench to edit release year or cover art.",
                summary.matched_albums, summary.matched_tracks
            )
        } else {
            format!(
                "Matched {} artist/album bucket(s) and {} album(s) ({} tracks) for \"{q}\".",
                summary.matched_artists, summary.matched_albums, summary.matched_tracks
            )
        };
    }

    // Filter down to matched buckets when a query filter is active
    let active_buckets: HashMap<String, (String, Vec<LocalTrackRecord>)> = if trimmed_query.is_some()
    {
        full_by_bucket
            .into_iter()
            .filter(|(k, _)| matched_bucket_keys.contains(k))
            .collect()
    } else {
        full_by_bucket
    };

    let mut candidate_artists: Vec<(String, Vec<LocalTrackRecord>, usize, bool)> = Vec::new();
    for (key, (display_artist, tracks)) in active_buckets {
        let mut alb_counts: HashMap<String, usize> = HashMap::new();
        for t in &tracks {
            let ak = crate::consolidation::normalize_album_key(&t.album_title);
            if !ak.is_empty() {
                *alb_counts.entry(ak).or_insert(0) += 1;
            }
        }
        if alb_counts.len() < 2 && trimmed_query.is_none() {
            continue;
        }
        let has_anchor = alb_counts.values().any(|&c| c >= 3);
        let small_fragments = alb_counts.values().filter(|&&c| c <= 4).count();
        let exact_match = filter_art_key.as_deref() == Some(key.as_str());
        if trimmed_query.is_some() || (has_anchor && small_fragments >= 1) || small_fragments >= 4 {
            candidate_artists.push((display_artist, tracks, small_fragments, exact_match));
        }
    }
    candidate_artists.sort_by_key(|(_, tracks, frags, exact)| {
        std::cmp::Reverse((*exact, *frags, tracks.len()))
    });
    candidate_artists.truncate(max_artists.max(1));

    if trimmed_query.is_none() {
        summary.matched_artists = candidate_artists.len();
        summary.matched_tracks = candidate_artists.iter().map(|(_, tr, _, _)| tr.len()).sum();
        summary.note = format!(
            "Evaluating {} candidate fragmented artist(s) ({} tracks).",
            summary.matched_artists, summary.matched_tracks
        );
    }

    (candidate_artists, summary)
}

/// Runs a live Deep Catalog Quality Scan for a specific artist or album query
/// (or the top fragmented artists in the library) and returns both recommendations and a match summary.
pub async fn run_deep_catalog_scan_with_summary(
    all_tracks: &[LocalTrackRecord],
    artist_filter: Option<&str>,
    max_artists: usize,
    override_token: Option<&str>,
) -> Result<(Vec<DeepCatalogRecommendation>, DeepCatalogScanSummary)> {
    use std::collections::HashMap;
    let (candidate_artists, summary) =
        build_deep_catalog_candidates(all_tracks, artist_filter, max_artists);

    let max_albums_per_artist = if artist_filter.map(str::trim).is_some_and(|s| !s.is_empty()) {
        14
    } else {
        5
    };
    let mut all_recs = Vec::new();
    for (artist_name, tracks, _, _) in candidate_artists {
        // Distinct album titles currently owned for this artist (sorted by track count descending)
        let mut album_map: HashMap<String, (String, usize)> = HashMap::new();
        for t in &tracks {
            let ak = crate::consolidation::normalize_album_key(&t.album_title);
            if ak.is_empty() {
                continue;
            }
            let e = album_map
                .entry(ak)
                .or_insert_with(|| (t.album_title.clone(), 0));
            e.1 += 1;
        }
        let mut distinct_albums: Vec<(String, usize)> = album_map.into_values().collect();
        // Sort compilation / greatest-hits albums first, then by track count descending
        distinct_albums.sort_by_key(|(title, c)| {
            let lower = title.to_ascii_lowercase();
            let is_comp = lower.contains("greatest hits")
                || lower.contains("best of")
                || lower.contains("anthology")
                || lower.contains("singles")
                || lower.contains("collection")
                || lower.contains("chronicle");
            std::cmp::Reverse((is_comp, *c))
        });

        let has_discogs_token = resolve_discogs_token(override_token).is_some();
        let mut official_releases = Vec::new();
        for (alb_idx, (alb_title, count)) in distinct_albums
            .into_iter()
            .take(max_albums_per_artist)
            .enumerate()
        {
            let lower = alb_title.to_ascii_lowercase();
            let is_comp = lower.contains("greatest hits")
                || lower.contains("best of")
                || lower.contains("anthology")
                || lower.contains("collection")
                || lower.contains("chronicle");
            // Query official catalog tracklists for albums with >= 2 local tracks, compilations with >= 1 track, or when explicitly filtering an artist
            if count < 2 && !is_comp && artist_filter.is_none() {
                continue;
            }
            if alb_idx > 0 {
                // Pace catalog queries politely: 350ms when DISCOGS_TOKEN is active (60 req/min),
                // or 1,150ms when running unauthenticated / MusicBrainz-only (1 req/sec).
                let gap = if has_discogs_token { 350 } else { 1150 };
                tokio::time::sleep(Duration::from_millis(gap)).await;
            }
            if let Ok(summaries) =
                search_collection_releases(&alb_title, Some(&artist_name), override_token).await
            {
                // Pick the best matching summary whose title matches `alb_title`, preferring
                // standard original studio editions (non-Box-Set, earliest year) over 25th-anniversary box sets.
                let want_key = crate::consolidation::normalize_album_key(&alb_title);
                if let Some(best) = summaries
                    .iter()
                    .filter(|s| {
                        let sk = crate::consolidation::normalize_album_key(&s.title);
                        sk == want_key || sk.contains(&want_key) || want_key.contains(&sk)
                    })
                    .max_by_key(|s| {
                        let sk = crate::consolidation::normalize_album_key(&s.title);
                        let exact = if sk == want_key { 100i64 } else { 0 };
                        let fmt = s.format.as_deref().unwrap_or("").to_ascii_lowercase();
                        let non_box = if fmt.contains("box set") { -80i64 } else { 40 };
                        let yr_bonus = s
                            .year
                            .filter(|&y| (1950..=2030).contains(&y))
                            .map(|y| (2035i64 - y as i64).clamp(0, 85))
                            .unwrap_or(0);
                        exact + non_box + yr_bonus
                    })
                    .or_else(|| summaries.first())
                {
                    if let Ok(detail) = fetch_catalog_release_detail(
                        &best.provider,
                        &best.release_id,
                        override_token,
                        false,
                    )
                    .await
                    {
                        official_releases.push(detail);
                    }
                }
            }
        }

        let mut recs =
            evaluate_artist_catalog_against_releases(&artist_name, &tracks, &official_releases);
        all_recs.append(&mut recs);
    }

    Ok((all_recs, summary))
}

/// Runs a live Deep Catalog Quality Scan returning only recommendations.
pub async fn run_deep_catalog_scan(
    all_tracks: &[LocalTrackRecord],
    artist_filter: Option<&str>,
    max_artists: usize,
    override_token: Option<&str>,
) -> Result<Vec<DeepCatalogRecommendation>> {
    let (recs, _) =
        run_deep_catalog_scan_with_summary(all_tracks, artist_filter, max_artists, override_token)
            .await?;
    Ok(recs)
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DeepCatalogScanProgress {
    pub active: bool,
    pub total_artists: usize,
    pub processed_artists: usize,
    pub current_artist: String,
    pub message: String,
    pub recommendations: Vec<DeepCatalogRecommendation>,
    #[serde(default)]
    pub summary: Option<DeepCatalogScanSummary>,
}

static DEEP_SCAN_PROGRESS: std::sync::OnceLock<std::sync::Mutex<DeepCatalogScanProgress>> =
    std::sync::OnceLock::new();
static DEEP_SCAN_CANCEL: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn deep_scan_lock() -> &'static std::sync::Mutex<DeepCatalogScanProgress> {
    DEEP_SCAN_PROGRESS.get_or_init(|| std::sync::Mutex::new(DeepCatalogScanProgress::default()))
}

pub fn get_deep_catalog_scan_progress() -> DeepCatalogScanProgress {
    deep_scan_lock()
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default()
}

pub fn stop_deep_catalog_scan() -> DeepCatalogScanProgress {
    DEEP_SCAN_CANCEL.store(true, std::sync::atomic::Ordering::SeqCst);
    if let Ok(mut g) = deep_scan_lock().lock() {
        g.active = false;
        g.message = format!(
            "Stopped after {}/{} artists ({} recommendations found).",
            g.processed_artists,
            g.total_artists,
            g.recommendations.len()
        );
        return g.clone();
    }
    DeepCatalogScanProgress::default()
}

/// Starts a background Full-Library Deep Catalog Quality Scan across all candidate fragmented artists
/// (or a filtered subset), streaming recommendations into `DEEP_SCAN_PROGRESS` as each artist completes.
pub fn start_background_deep_catalog_scan(
    all_tracks: Vec<LocalTrackRecord>,
    artist_filter: Option<String>,
    max_artists: usize,
    override_token: Option<String>,
) -> DeepCatalogScanProgress {
    use std::sync::atomic::Ordering;

    // If a prior background scan is active, signal it to stop and replace it with the new request
    DEEP_SCAN_CANCEL.store(true, Ordering::SeqCst);

    let (candidates, summary) =
        build_deep_catalog_candidates(&all_tracks, artist_filter.as_deref(), max_artists);
    let selected_artists: Vec<String> = candidates.into_iter().map(|(a, _, _, _)| a).collect();

    let total_artists = selected_artists.len();
    let initial = DeepCatalogScanProgress {
        active: total_artists > 0,
        total_artists,
        processed_artists: 0,
        current_artist: selected_artists.first().cloned().unwrap_or_default(),
        message: if total_artists > 0 {
            format!("Starting Deep Catalog Scan across {total_artists} candidate artist(s)/album(s)…")
        } else if !summary.note.is_empty() {
            summary.note.clone()
        } else {
            "No matching fragmented artists or albums found.".to_string()
        },
        recommendations: Vec::new(),
        summary: Some(summary.clone()),
    };

    if let Ok(mut g) = deep_scan_lock().lock() {
        *g = initial.clone();
    }

    if total_artists == 0 {
        return initial;
    }

    DEEP_SCAN_CANCEL.store(false, Ordering::SeqCst);
    let summary_for_task = summary;
    tokio::spawn(async move {
        for (idx, artist_name) in selected_artists.iter().enumerate() {
            if DEEP_SCAN_CANCEL.load(Ordering::SeqCst) {
                break;
            }
            if let Ok(mut g) = deep_scan_lock().lock() {
                g.current_artist = artist_name.clone();
                g.message = format!(
                    "Auditing {}/{}: {} against Discogs & MusicBrainz… ({} recommendations found)",
                    idx + 1,
                    total_artists,
                    artist_name,
                    g.recommendations.len()
                );
            }

            if let Ok(mut recs) = run_deep_catalog_scan(
                &all_tracks,
                Some(artist_name),
                1,
                override_token.as_deref(),
            )
            .await
            {
                if let Ok(mut g) = deep_scan_lock().lock() {
                    for r in recs.drain(..) {
                        if !g.recommendations.iter().any(|existing| existing.id == r.id) {
                            g.recommendations.push(r);
                        }
                    }
                }
            }

            if let Ok(mut g) = deep_scan_lock().lock() {
                g.processed_artists = idx + 1;
            }

            // Respect Discogs / MusicBrainz rate limits between artists
            tokio::time::sleep(Duration::from_millis(850)).await;
        }

        if let Ok(mut g) = deep_scan_lock().lock() {
            g.active = false;
            g.message = if g.recommendations.is_empty() && !summary_for_task.note.is_empty() {
                summary_for_task.note.clone()
            } else {
                format!(
                    "Completed Deep Catalog Scan of {}/{} artists/albums — found {} recommendations.",
                    g.processed_artists,
                    g.total_artists,
                    g.recommendations.len()
                )
            };
        }
    });

    initial
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_dj_mix_release_and_preserves_track_artists_and_composers() {
        assert_eq!(
            clean_discogs_artist_name("DJ Example (2)*"),
            "DJ Example"
        );
        assert_eq!(parse_discogs_position("1-08", 8), (Some(1), Some(8)));
        assert_eq!(parse_discogs_position("CD2-11", 11), (Some(2), Some(11)));
        assert_eq!(
            parse_discogs_position("12.1", 12),
            (None, Some(12)),
            "Sub-track 12.1 must be Track 12 (not Disc 12 Track 1)"
        );
        assert_eq!(
            parse_discogs_position("12.2", 13),
            (None, Some(13)),
            "Sub-track 12.2 must be Track 13 (not Disc 12 Track 2)"
        );

        let local = vec![
            LocalTrackRecord {
                uri: "file:///Music/Producer A/Club Mix Vol. 2 (disc 1) (Mixed by DJ Example)/07 Horizon.mp3".to_string(),
                path: "/Music/Producer A/Club Mix Vol. 2 (disc 1) (Mixed by DJ Example)/07 Horizon.mp3".to_string(),
                mount_root: "/Music".to_string(),
                album_id: None,
                title: "Horizon".to_string(),
                artists_json: r#"["Producer A"]"#.to_string(),
                album_title: "Club Mix Vol. 2 (disc 1) (Mixed by DJ Example)".to_string(),
                album_artist: Some("Producer A".to_string()),
                release_year: None,
                track_number: Some(7),
                disc_number: None,
                duration_ms: 320_000,
                art_url: None,
                art_hash: None,
                codec: "mp3".to_string(),
                file_mtime: None,
                file_size: None,
                source_origin: "direct_scan".to_string(),
            },
            LocalTrackRecord {
                uri: "file:///Music/DJ Example/Club Mix Vol. 2 (disc 1) (Mixed by DJ Example)/02 Duo B _ Groove Line.mp3".to_string(),
                path: "/Music/DJ Example/Club Mix Vol. 2 (disc 1) (Mixed by DJ Example)/02 Duo B _ Groove Line.mp3".to_string(),
                mount_root: "/Music".to_string(),
                album_id: None,
                title: "Duo B / Groove Line".to_string(),
                artists_json: r#"["DJ Example"]"#.to_string(),
                album_title: "Club Mix Vol. 2 (disc 1) (Mixed by DJ Example)".to_string(),
                album_artist: Some("DJ Example".to_string()),
                release_year: None,
                track_number: Some(2),
                disc_number: None,
                duration_ms: 290_000,
                art_url: None,
                art_hash: None,
                codec: "mp3".to_string(),
                file_mtime: None,
                file_size: None,
                source_origin: "direct_scan".to_string(),
            },
        ];

        let release = CatalogReleaseDetail {
            summary: CatalogReleaseSummary {
                provider: "discogs".to_string(),
                release_id: "12858".to_string(),
                title: "Club Mix Vol. 2".to_string(),
                album_artist: "DJ Example".to_string(),
                english_title: None,
                english_artist: None,
                year: Some(1999),
                country: Some("UK".to_string()),
                label: Some("Label".to_string()),
                format: Some("2xCD, Mixed".to_string()),
                genre: Some("Progressive House".to_string()),
                track_count: Some(2),
                thumb_url: None,
                cover_url: None,
                web_url: "https://www.discogs.com/release/12858".to_string(),
            },
            tracks: vec![
                CatalogReleaseTrack {
                    position: "1-02".to_string(),
                    disc_number: Some(1),
                    track_number: Some(2),
                    title: "Groove Line".to_string(),
                    artist: Some("Duo B".to_string()),
                    composer: Some("C. Writer, D. Writer".to_string()),
                    duration_sec: Some(290),
                },
                CatalogReleaseTrack {
                    position: "1-07".to_string(),
                    disc_number: Some(1),
                    track_number: Some(7),
                    title: "Horizon".to_string(),
                    artist: Some("Producer A".to_string()),
                    composer: Some("Producer A, Co-Writer".to_string()),
                    duration_sec: Some(320),
                },
            ],
            cover_data_url: Some("data:image/jpeg;base64,/9j/4AAQ".to_string()),
            cover_mime: Some("image/jpeg".to_string()),
        };

        let preview = build_collection_enrichment_preview(&local, release, false);
        assert_eq!(preview.matched_track_count, 2);

        // Track 07 (Producer A): Album Artist becomes "DJ Example", Composer is populated,
        // AND its track-level Artist ("Producer A") is NOT overwritten!
        let op_a = &preview.align_and_consolidate_operations[0];
        let patch_a = op_a.tag_patch.as_ref().unwrap();
        assert_eq!(patch_a.album_artist.as_deref(), Some("DJ Example"));
        assert_eq!(patch_a.year, Some(1999));
        assert_eq!(
            patch_a.composer.as_deref(),
            Some("Producer A, Co-Writer")
        );
        assert!(
            patch_a.artist.is_none(),
            "Must NOT overwrite valid track artist Producer A"
        );

        // Track 02 (whose track artist was misassigned to "DJ Example"): gets upgraded to "Duo B"!
        let op_b = &preview.align_and_consolidate_operations[1];
        let patch_b = op_b.tag_patch.as_ref().unwrap();
        assert_eq!(patch_b.artist.as_deref(), Some("Duo B"));
        assert_eq!(patch_b.composer.as_deref(), Some("C. Writer, D. Writer"));
    }

    #[test]
    fn deep_catalog_scan_consolidates_compilation_and_flags_misplaced_track_in_studio_album() {
        let mk_track = |album: &str, no: u32, title: &str| LocalTrackRecord {
            uri: format!("file:///Music/Rock Band/{album}/{no:02} {title}.m4a"),
            path: format!("/Music/Rock Band/{album}/{no:02} {title}.m4a"),
            mount_root: "/Music".to_string(),
            album_id: None,
            title: title.to_string(),
            artists_json: r#"["Rock Band"]"#.to_string(),
            album_title: album.to_string(),
            album_artist: Some("Rock Band".to_string()),
            release_year: None,
            track_number: Some(no),
            disc_number: Some(1),
            duration_ms: 250_000,
            art_url: None,
            art_hash: None,
            codec: "m4a".to_string(),
            file_mtime: None,
            file_size: None,
            source_origin: "direct_scan".to_string(),
        };

        let local_tracks = vec![
            mk_track("Greatest Hits", 1, "Song One"),
            mk_track("Greatest Hits", 2, "Song Two"),
            mk_track("Greatest Hits", 6, "Song Six"),
            mk_track("Greatest Hits", 9, "Song Nine"),
            mk_track("Greatest Hits", 10, "Song Ten"),
            mk_track("Greatest Hits", 11, "Song Eleven"),
            mk_track("Greatest Hits", 12, "Song Twelve"),
            mk_track("Studio Album B", 2, "Track Beta"),
            mk_track("Studio Album B", 5, "Track Gamma"),
            mk_track("Studio Album B", 14, "Track Delta"),
            mk_track("Studio Album C", 3, "Track Epsilon"),
            mk_track("Studio Album C", 9, "Track Zeta"),
            mk_track("Early Album A", 4, "Early Classic 1"),
            mk_track("Early Album A", 6, "Early Classic 2"),
            mk_track("Early Album A", 9, "'BalladHit'''"),
        ];

        let comp_rel = CatalogReleaseDetail {
            summary: CatalogReleaseSummary {
                provider: "discogs".to_string(),
                release_id: "383910".to_string(),
                title: "Greatest Hits".to_string(),
                album_artist: "Rock Band".to_string(),
                english_title: None,
                english_artist: None,
                year: Some(1994),
                country: Some("US".to_string()),
                label: Some("Records".to_string()),
                format: Some("CD, Compilation".to_string()),
                genre: Some("Rock".to_string()),
                track_count: Some(15),
                thumb_url: None,
                cover_url: None,
                web_url: "https://www.discogs.com/release/383910".to_string(),
            },
            tracks: [
                (1, "Song One"),
                (2, "Song Two"),
                (3, "Track Epsilon"),
                (4, "Song Four"),
                (5, "Song Five"),
                (6, "Song Six"),
                (7, "BalladHit'"),
                (8, "Track Delta"),
                (9, "Song Nine"),
                (10, "Song Ten"),
                (11, "Song Eleven"),
                (12, "Song Twelve"),
                (13, "Track Beta"),
                (14, "Track Zeta"),
                (15, "Track Gamma"),
            ]
            .into_iter()
            .map(|(no, t)| CatalogReleaseTrack {
                position: no.to_string(),
                disc_number: Some(1),
                track_number: Some(no),
                title: t.to_string(),
                artist: Some("Rock Band".to_string()),
                composer: None,
                duration_sec: Some(250),
            })
            .collect(),
            cover_data_url: None,
            cover_mime: None,
        };

        let early_rel = CatalogReleaseDetail {
            summary: CatalogReleaseSummary {
                provider: "discogs".to_string(),
                release_id: "370108".to_string(),
                title: "Early Album A".to_string(),
                album_artist: "Rock Band".to_string(),
                english_title: None,
                english_artist: None,
                year: Some(1975),
                country: Some("US".to_string()),
                label: Some("Label".to_string()),
                format: Some("Album".to_string()),
                genre: Some("Rock".to_string()),
                track_count: Some(9),
                thumb_url: None,
                cover_url: None,
                web_url: "https://www.discogs.com/release/370108".to_string(),
            },
            tracks: [
                (1, "Early Track 1"),
                (2, "Early Track 2"),
                (3, "Early Track 3"),
                (4, "Early Classic 1"),
                (5, "Early Track 5"),
                (6, "Early Classic 2"),
                (7, "Early Track 7"),
                (8, "Early Track 8"),
                (9, "Different Song At Nine"),
            ]
            .into_iter()
            .map(|(no, t)| CatalogReleaseTrack {
                position: no.to_string(),
                disc_number: Some(1),
                track_number: Some(no),
                title: t.to_string(),
                artist: Some("Rock Band".to_string()),
                composer: None,
                duration_sec: Some(230),
            })
            .collect(),
            cover_data_url: None,
            cover_mime: None,
        };

        let studio_b_rel = CatalogReleaseDetail {
            summary: CatalogReleaseSummary {
                provider: "discogs".to_string(),
                release_id: "370112".to_string(),
                title: "Studio Album B".to_string(),
                album_artist: "Rock Band".to_string(),
                english_title: None,
                english_artist: None,
                year: Some(1993),
                country: Some("US".to_string()),
                label: Some("Label".to_string()),
                format: Some("Album".to_string()),
                genre: Some("Rock".to_string()),
                track_count: Some(14),
                thumb_url: None,
                cover_url: None,
                web_url: "https://www.discogs.com/release/370112".to_string(),
            },
            tracks: [
                (2, "Track Beta"),
                (5, "Track Gamma"),
                (9, "BalladHit'"),
                (12, "Song Twelve"),
                (14, "Track Delta"),
            ]
            .into_iter()
            .map(|(no, t)| CatalogReleaseTrack {
                position: no.to_string(),
                disc_number: Some(1),
                track_number: Some(no),
                title: t.to_string(),
                artist: Some("Rock Band".to_string()),
                composer: None,
                duration_sec: Some(260),
            })
            .collect(),
            cover_data_url: None,
            cover_mime: None,
        };

        let recs = evaluate_artist_catalog_against_releases(
            "Rock Band",
            &local_tracks,
            &[comp_rel, early_rel, studio_b_rel],
        );

        let comp_consol = recs
            .iter()
            .find(|r| r.kind == "compilation_consolidation" && r.target_album == "Greatest Hits")
            .expect("Should recommend consolidating Greatest Hits from 7 -> 13/15 tracks");
        assert_eq!(comp_consol.already_in_target_count, 7);
        assert_eq!(comp_consol.absorbed_from_other_folders_count, 6);
        assert_eq!(comp_consol.final_owned_count, 13);

        let misplaced = recs
            .iter()
            .find(|r| r.kind == "misplaced_track_in_album")
            .expect("Should flag 'BalladHit''' as misplaced inside Early Album A");
        assert_eq!(misplaced.target_album, "Studio Album B");
        assert!(misplaced.summary_headline.contains("BalladHit"));
    }

    #[test]
    fn deep_catalog_candidates_match_album_titles_and_single_folder_osts() {
        let mk_local = |artist: &str, album: &str, tn: u32, title: &str| -> LocalTrackRecord {
            let dir = format!("/Music/{artist}/{album}");
            let path = format!("{dir}/{tn:02} {title}.m4a");
            LocalTrackRecord {
                uri: format!("file://{path}"),
                path,
                mount_root: "/Music".to_string(),
                album_id: None,
                title: title.to_string(),
                artists_json: format!(r#"["{artist}"]"#),
                album_title: album.to_string(),
                album_artist: Some(artist.to_string()),
                release_year: None,
                track_number: Some(tn),
                disc_number: Some(1),
                duration_ms: 180_000,
                art_url: None,
                art_hash: None,
                codec: "m4a".to_string(),
                file_mtime: None,
                file_size: Some(4_000_000),
                source_origin: "direct_scan".to_string(),
            }
        };
        let tracks = vec![
            mk_local("Rock Band", "Early Album A", 1, "Track One"),
            mk_local("Rock Band", "Early Album A", 2, "Track Two"),
            mk_local("Rock Band", "Studio Album B", 1, "Track Three"),
            mk_local("Various Artists", "Starlight Odyssey Soundtrack", 1, "Opening Theme"),
            mk_local("Various Artists", "Starlight Odyssey Soundtrack", 2, "Ending Theme"),
        ];

        // 1. Search by album title whose album_artist is a different band name
        let (cands, sum) = build_deep_catalog_candidates(&tracks, Some("Studio Album B"), 10);
        assert_eq!(sum.matched_tracks, 1);
        assert_eq!(sum.matched_albums, 1);
        assert_eq!(sum.single_folder_cohesive_albums, 1);
        assert_eq!(cands.len(), 1);
        assert_eq!(cands[0].0, "Rock Band");
        // Full artist bucket is kept so cross-folder album checks still inspect Early Album A too
        assert_eq!(cands[0].1.len(), 3);

        // 2. Search a cohesive single-folder Various Artists OST by title
        let (ost_cands, ost_sum) =
            build_deep_catalog_candidates(&tracks, Some("starlight odyssey"), 10);
        assert_eq!(ost_sum.matched_tracks, 2);
        assert_eq!(ost_sum.matched_albums, 1);
        assert_eq!(ost_sum.single_folder_cohesive_albums, 1);
        assert!(ost_sum.note.contains("already cohesive in 1 folder"));
        assert_eq!(ost_cands.len(), 1);

        // 3. Unmatched query produces clear note and 0 tracks
        let (none_cands, none_sum) =
            build_deep_catalog_candidates(&tracks, Some("nonexistent-query-xyz"), 10);
        assert!(none_cands.is_empty());
        assert_eq!(none_sum.matched_tracks, 0);
        assert!(none_sum.note.contains("No artists or albums matching"));
    }
}
