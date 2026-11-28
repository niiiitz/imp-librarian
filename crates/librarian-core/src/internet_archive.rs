//! Native Rust Internet Archive (`archive.org`) Search, Artwork & Tracklist Resolver.
//!
//! ### Attribution & Provenance
//! Aligns with Imp's `internet_archive_api.rs` conventions — including Lucene query syntax for
//! `advancedsearch.php`, `/metadata/{id}?cnt=0` view-counter hygiene, derivative grouping, and
//! optional `LOW` IAS3 key authorization — inspired by:
//! - **Jake Johnson (`@jjjake`)** and contributors to [`jjjake/internetarchive`](https://github.com/jjjake/internetarchive)
//! - **Internet Archive Developer Documentation** (<https://archive.org/developers/md-read.html>)

use crate::artwork_audit::CoverArtCandidate;
use crate::discogs::CatalogReleaseTrack;
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

pub const IA_USER_AGENT: &str =
    "ImpLibrarian/0.1 (+https://github.com/niiiitz/imp; inspired-by-jjjake-internetarchive)";

fn optional_ia_auth_header() -> Option<String> {
    let ak = std::env::var("IA_ACCESS_KEY").ok()?;
    let sk = std::env::var("IA_SECRET_KEY").ok()?;
    let ak = ak.trim();
    let sk = sk.trim();
    if ak.is_empty() || sk.is_empty() {
        None
    } else {
        Some(format!("LOW {ak}:{sk}"))
    }
}

fn apply_ia_headers(mut req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    req = req.header("User-Agent", IA_USER_AGENT);
    if let Some(auth) = optional_ia_auth_header() {
        req = req.header("Authorization", auth);
    }
    req
}

/// Extracts an Internet Archive item identifier from pasted URLs like
/// `https://archive.org/details/<identifier>`, `/metadata/<identifier>`, or `/download/<identifier>`.
pub fn parse_archive_org_identifier(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return None;
    }
    let parsed = url::Url::parse(trimmed).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host != "archive.org" && !host.ends_with(".archive.org") {
        return None;
    }
    let mut segs = parsed.path_segments()?;
    let kind = segs.next()?;
    if !matches!(kind, "details" | "metadata" | "download") {
        return None;
    }
    let id = segs.next()?.trim();
    if id.len() >= 2
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        Some(id.to_string())
    } else {
        None
    }
}

fn percent_encode_archive_path(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for b in name.as_bytes() {
        let ch = *b as char;
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '~' | '/') {
            out.push(ch);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

/// Strips Lucene / Solr special characters so colons, brackets, or punctuation in OST titles
/// do not break `archive.org/advancedsearch.php` parsing.
pub fn sanitize_archive_lucene_terms(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if matches!(
                c,
                '(' | ')'
                    | '['
                    | ']'
                    | '{'
                    | '}'
                    | '"'
                    | '^'
                    | '~'
                    | '*'
                    | '?'
                    | ':'
                    | '\\'
                    | '/'
                    | '+'
                    | '!'
                    | '-'
            ) {
                ' '
            } else {
                c
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Builds an Internet Archive Lucene audio search query filtering out borrow-only book collections.
pub fn build_audio_search_lucene_query(term: &str) -> Option<String> {
    let clean = sanitize_archive_lucene_terms(term);
    if clean.len() < 2 {
        return None;
    }
    Some(format!(
        "({clean}) AND (mediatype:etree OR mediatype:audio) AND -collection:inlibrary AND -collection:printdisabled"
    ))
}

/// Builds a bot-hygienic `?cnt=0` Archive.org metadata endpoint URL (avoids inflating view counters).
pub fn build_metadata_url(identifier: &str, files_only: bool) -> String {
    let encoded_id = percent_encode_archive_path(identifier.trim());
    if files_only {
        format!("https://archive.org/metadata/{encoded_id}/files?cnt=0")
    } else {
        format!("https://archive.org/metadata/{encoded_id}?cnt=0")
    }
}

fn is_private_archive_file(item: &serde_json::Value) -> bool {
    item.get("private")
        .and_then(|v| v.as_bool().or_else(|| v.as_str().map(|s| s == "true" || s == "1")))
        .unwrap_or(false)
}

fn parse_archive_year(val: Option<&serde_json::Value>) -> Option<i32> {
    let v = val?;
    if let Some(n) = v.as_i64() {
        let y = n as i32;
        return (1900..=2100).contains(&y).then_some(y);
    }
    if let Some(s) = v.as_str() {
        let prefix = s.trim().get(..4)?;
        if prefix.bytes().all(|b| b.is_ascii_digit()) {
            let y = prefix.parse::<i32>().ok()?;
            return (1900..=2100).contains(&y).then_some(y);
        }
    }
    None
}

fn parse_archive_creator(val: Option<&serde_json::Value>) -> String {
    match val {
        Some(serde_json::Value::String(s)) => s.trim().to_string(),
        Some(serde_json::Value::Array(arr)) => arr
            .iter()
            .filter_map(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .take(3)
            .collect::<Vec<_>>()
            .join(", "),
        _ => String::new(),
    }
}

/// Picks the best full-resolution image file from an Internet Archive `/metadata/<id>/files` or full metadata
/// payload, ignoring private entries, `__ia_thumb.jpg`, and `*_thumb.*` generated thumbnails.
pub fn pick_best_archive_cover_file(
    identifier: &str,
    files_json: &serde_json::Value,
) -> Option<(String, Option<String>)> {
    let arr = files_json
        .get("result")
        .or_else(|| files_json.get("files"))
        .and_then(|v| v.as_array())?;

    let mut best: Option<(u8, u64, String)> = None;
    for item in arr {
        if is_private_archive_file(item) {
            continue;
        }
        let Some(name) = item.get("name").and_then(|v| v.as_str()).map(str::trim) else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        let leaf = lower.rsplit('/').next().unwrap_or(&lower);
        let is_img = leaf.ends_with(".jpg")
            || leaf.ends_with(".jpeg")
            || leaf.ends_with(".png")
            || leaf.ends_with(".webp");
        if !is_img || leaf == "__ia_thumb.jpg" || leaf.contains("_thumb.") {
            continue;
        }
        let fmt = item
            .get("format")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if fmt.contains("thumb") || fmt == "item tile" {
            continue;
        }

        let size: u64 = item
            .get("size")
            .and_then(|v| {
                v.as_u64()
                    .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
            })
            .unwrap_or(0);
        let name_score: u8 = if leaf.contains("cover")
            || leaf.contains("front")
            || leaf.contains("folder")
            || leaf.contains("jacket")
            || leaf.contains("booklet")
        {
            2
        } else if size >= 4096 {
            1
        } else {
            0
        };
        let replace = match &best {
            None => true,
            Some((ps, psz, _)) => name_score > *ps || (name_score == *ps && size > *psz),
        };
        if replace {
            best = Some((name_score, size, name.to_string()));
        }
    }

    best.map(|(_, size, name)| {
        let encoded = percent_encode_archive_path(name.trim_start_matches('/'));
        let url = format!("https://archive.org/download/{identifier}/{encoded}");
        let hint = if size >= 1024 {
            Some(format!("{} KB Archive", size / 1024))
        } else {
            Some("Archive Original".to_string())
        };
        (url, hint)
    })
}

/// Parses Internet Archive `/advancedsearch.php` `response.docs` JSON into cover candidates.
pub fn parse_archive_search_docs(json: &serde_json::Value) -> Vec<CoverArtCandidate> {
    let Some(docs) = json
        .get("response")
        .and_then(|r| r.get("docs"))
        .and_then(|v| v.as_array())
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for doc in docs {
        let id = doc
            .get("identifier")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if id.is_empty() {
            continue;
        }
        let title = doc
            .get("title")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&id)
            .to_string();
        let artist = {
            let parsed = parse_archive_creator(doc.get("creator"));
            if parsed.is_empty() {
                "Internet Archive".to_string()
            } else {
                parsed
            }
        };
        let year =
            parse_archive_year(doc.get("year")).or_else(|| parse_archive_year(doc.get("date")));
        let thumb_url = format!("https://archive.org/services/img/{id}");
        out.push(CoverArtCandidate {
            provider: "internet_archive".to_string(),
            provider_label: "Internet Archive".to_string(),
            id: id.clone(),
            title,
            artist,
            year,
            thumb_url: thumb_url.clone(),
            cover_url: thumb_url,
            resolution_hint: None,
            web_url: Some(format!("https://archive.org/details/{id}")),
        });
    }
    out
}

fn parse_archive_duration_sec(val: Option<&serde_json::Value>) -> Option<u32> {
    let v = val?;
    if let Some(secs) = v.as_f64() {
        return (secs > 0.0).then_some(secs.round() as u32);
    }
    let s = v.as_str()?.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(secs) = s.parse::<f64>() {
        return (secs > 0.0).then_some(secs.round() as u32);
    }
    let parts: Vec<&str> = s.split(':').collect();
    match parts.len() {
        2 => {
            let m = parts[0].trim().parse::<u32>().ok()?;
            let sec = parts[1].trim().parse::<f64>().ok()?.round() as u32;
            Some(m * 60 + sec)
        }
        3 => {
            let h = parts[0].trim().parse::<u32>().ok()?;
            let m = parts[1].trim().parse::<u32>().ok()?;
            let sec = parts[2].trim().parse::<f64>().ok()?.round() as u32;
            Some(h * 3600 + m * 60 + sec)
        }
        _ => None,
    }
}

fn parse_track_number_field(raw: Option<&serde_json::Value>) -> Option<u32> {
    let v = raw?;
    if let Some(n) = v.as_u64() {
        return (n > 0).then_some(n as u32);
    }
    let s = v.as_str()?.trim();
    let head = s.split('/').next()?.trim();
    head.parse::<u32>().ok().filter(|&n| n > 0)
}

/// Extracts a deduplicated audio tracklist from an Internet Archive `/metadata/<id>` JSON payload
/// (deduplicating `.mp3`/`.flac`/`.m4a` derivatives of the same source stem).
pub fn parse_archive_tracklist(root: &serde_json::Value) -> Vec<CatalogReleaseTrack> {
    let Some(files) = root
        .get("files")
        .or_else(|| root.get("result"))
        .and_then(|v| v.as_array())
    else {
        return Vec::new();
    };

    // stem -> (priority_rank, CatalogReleaseTrack)
    let mut by_stem: HashMap<String, (u8, CatalogReleaseTrack)> = HashMap::new();
    let mut order: Vec<String> = Vec::new();

    for f in files {
        if is_private_archive_file(f) {
            continue;
        }
        let Some(name) = f.get("name").and_then(|v| v.as_str()).map(str::trim) else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        let rank: u8 = if lower.ends_with(".flac") {
            3
        } else if lower.ends_with(".m4a") || lower.ends_with(".alac") {
            2
        } else if lower.ends_with(".mp3") {
            1
        } else if lower.ends_with(".ogg") || lower.ends_with(".opus") || lower.ends_with(".wav") {
            0
        } else {
            continue;
        };

        let stem_key = Path::new(
            f.get("original")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(name),
        )
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(name)
        .to_ascii_lowercase();

        let title = f
            .get("title")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| {
                Path::new(name)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or(name)
                    .to_string()
            });
        let track_number = parse_track_number_field(f.get("track"));
        let artist = {
            let a = parse_archive_creator(f.get("creator").or_else(|| f.get("artist")));
            (!a.is_empty()).then_some(a)
        };
        let duration_sec = parse_archive_duration_sec(f.get("length"));
        let position = track_number
            .map(|n| n.to_string())
            .unwrap_or_else(|| (order.len() + 1).to_string());

        let track = CatalogReleaseTrack {
            position,
            disc_number: Some(1),
            track_number,
            title,
            artist,
            composer: None,
            duration_sec,
        };

        if let Some((prev_rank, prev_track)) = by_stem.get_mut(&stem_key) {
            if rank > *prev_rank {
                *prev_rank = rank;
                *prev_track = track;
            }
        } else {
            order.push(stem_key.clone());
            by_stem.insert(stem_key, (rank, track));
        }
    }

    let mut tracks: Vec<CatalogReleaseTrack> = order
        .into_iter()
        .filter_map(|k| by_stem.remove(&k).map(|(_, t)| t))
        .collect();
    tracks.sort_by(|a, b| {
        a.track_number
            .unwrap_or(u32::MAX)
            .cmp(&b.track_number.unwrap_or(u32::MAX))
            .then_with(|| a.title.cmp(&b.title))
    });
    tracks
}

async fn query_archive_search(client: &reqwest::Client, term: &str) -> Vec<CoverArtCandidate> {
    let Some(q_expr) = build_audio_search_lucene_query(term) else {
        return Vec::new();
    };
    let req = apply_ia_headers(client.get("https://archive.org/advancedsearch.php")).query(&[
        ("q", q_expr.as_str()),
        ("fl[]", "identifier"),
        ("fl[]", "title"),
        ("fl[]", "creator"),
        ("fl[]", "year"),
        ("fl[]", "date"),
        ("sort[]", "downloads desc"),
        ("rows", "6"),
        ("output", "json"),
    ]);
    let Ok(resp) = req.send().await else {
        return Vec::new();
    };
    if !resp.status().is_success() {
        return Vec::new();
    }
    let Ok(json) = resp.json::<serde_json::Value>().await else {
        return Vec::new();
    };
    parse_archive_search_docs(&json)
}

/// Searches Internet Archive for matching audio releases (or resolves a pasted `archive.org/details/...` URL),
/// using `?cnt=0` metadata calls and upgrading top hits from item tiles to full-resolution cover images.
pub async fn search_internet_archive(
    client: &reqwest::Client,
    query: &str,
    fallback_title: Option<&str>,
) -> Vec<CoverArtCandidate> {
    if let Some(id) = parse_archive_org_identifier(query) {
        let url = build_metadata_url(&id, false);
        if let Ok(Ok(resp)) =
            tokio::time::timeout(Duration::from_secs(6), apply_ia_headers(client.get(&url)).send())
                .await
        {
            if resp.status().is_success() {
                if let Ok(json) = resp.json::<serde_json::Value>().await {
                    let meta = json.get("metadata").unwrap_or(&json);
                    let title = meta
                        .get("title")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&id)
                        .to_string();
                    let artist = {
                        let parsed = parse_archive_creator(meta.get("creator"));
                        if parsed.is_empty() {
                            "Internet Archive".to_string()
                        } else {
                            parsed
                        }
                    };
                    let year = parse_archive_year(meta.get("year"))
                        .or_else(|| parse_archive_year(meta.get("date")));
                    let thumb_url = format!("https://archive.org/services/img/{id}");
                    let (cover_url, resolution_hint) = pick_best_archive_cover_file(&id, &json)
                        .unwrap_or_else(|| (thumb_url.clone(), None));
                    return vec![CoverArtCandidate {
                        provider: "internet_archive".to_string(),
                        provider_label: "Internet Archive".to_string(),
                        id: id.clone(),
                        title,
                        artist,
                        year,
                        thumb_url,
                        cover_url,
                        resolution_hint,
                        web_url: Some(format!("https://archive.org/details/{id}")),
                    }];
                }
            }
        }
        return Vec::new();
    }

    let mut cands = query_archive_search(client, query).await;
    if cands.is_empty() {
        if let Some(ft) = fallback_title
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != query)
        {
            cands = query_archive_search(client, ft).await;
        }
    }
    if cands.is_empty() {
        let base = fallback_title.unwrap_or(query);
        let stripped = crate::artwork_audit::strip_vgm_noise_for_game_search(base);
        if stripped.len() >= 3 && stripped != base && stripped != query {
            cands = query_archive_search(client, &stripped).await;
        }
    }

    let top_n = cands.len().min(3);
    let futs = (0..top_n).map(|i| {
        let id = cands[i].id.clone();
        async move {
            let url = build_metadata_url(&id, true);
            let resp = tokio::time::timeout(
                Duration::from_secs(4),
                apply_ia_headers(client.get(&url)).send(),
            )
            .await
            .ok()?
            .ok()?;
            if !resp.status().is_success() {
                return None;
            }
            let json = resp.json::<serde_json::Value>().await.ok()?;
            pick_best_archive_cover_file(&id, &json)
        }
    });
    let upgraded = futures_util::future::join_all(futs).await;
    for (i, res) in upgraded.into_iter().enumerate() {
        if let Some((full_url, hint)) = res {
            cands[i].cover_url = full_url;
            cands[i].resolution_hint = hint;
        }
    }

    cands
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_urls_queries_docs_cover_files_and_tracklist() {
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
            sanitize_archive_lucene_terms("Game Title: The Complete [OST]!"),
            "Game Title The Complete OST"
        );
        assert_eq!(
            build_audio_search_lucene_query("Sample Title: Edition"),
            Some(
                "(Sample Title Edition) AND (mediatype:etree OR mediatype:audio) AND -collection:inlibrary AND -collection:printdisabled"
                    .to_string()
            )
        );
        assert_eq!(
            build_metadata_url("sample-item", false),
            "https://archive.org/metadata/sample-item?cnt=0"
        );
        assert_eq!(
            build_metadata_url("sample-item", true),
            "https://archive.org/metadata/sample-item/files?cnt=0"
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
        assert_eq!(docs[0].year, Some(2009));
        assert_eq!(docs[0].artist, "Composer A, Composer B");

        let files_json = serde_json::json!({
            "metadata": { "identifier": "sample-game-ost", "title": "Sample Game OST" },
            "files": [
                { "name": "secret_cover.jpg", "size": "999999", "format": "JPEG", "private": "true" },
                { "name": "__ia_thumb.jpg", "size": "20817", "format": "Item Tile" },
                { "name": "cover_thumb.jpg", "size": "11475", "format": "JPEG Thumb" },
                { "name": "Front Cover.jpg", "size": "252411", "format": "JPEG" },
                { "name": "01_theme.mp3", "original": "01_theme.flac", "title": "Main Theme", "track": "1/12", "length": "185.2" },
                { "name": "01_theme.flac", "title": "Main Theme", "track": "1/12", "length": "185.2" },
                { "name": "02_boss.mp3", "title": "Boss Theme", "track": "2", "length": "03:20" }
            ]
        });
        let picked = pick_best_archive_cover_file("sample-game-ost", &files_json).unwrap();
        assert_eq!(
            picked.0,
            "https://archive.org/download/sample-game-ost/Front%20Cover.jpg"
        );
        assert_eq!(picked.1.as_deref(), Some("246 KB Archive"));

        let tracks = parse_archive_tracklist(&files_json);
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].track_number, Some(1));
        assert_eq!(tracks[0].title, "Main Theme");
        assert_eq!(tracks[0].duration_sec, Some(185));
        assert_eq!(tracks[1].track_number, Some(2));
        assert_eq!(tracks[1].duration_sec, Some(200));
    }
}
