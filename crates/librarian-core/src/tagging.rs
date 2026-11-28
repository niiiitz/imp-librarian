use anyhow::{Context, Result};
use base64::Engine as _;
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::probe::Probe;
use lofty::tag::{Accessor, ItemKey, Tag};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TrackTagSnapshot {
    pub path: String,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub track_number: Option<u32>,
    pub track_total: Option<u32>,
    pub disc_number: Option<u32>,
    pub disc_total: Option<u32>,
    pub year: Option<u32>,
    pub genre: Option<String>,
    pub composer: Option<String>,
    pub isrc: Option<String>,
    pub has_artwork: bool,
    pub art_mime: Option<String>,
    pub art_bytes_len: usize,
    pub art_hash: Option<String>,
    pub art_preview_data_url: Option<String>,
    pub codec: String,
    pub bitrate_kbps: Option<u32>,
    pub sample_rate_hz: Option<u32>,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TagPatch {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub track_number: Option<u32>,
    pub track_total: Option<u32>,
    pub disc_number: Option<u32>,
    pub disc_total: Option<u32>,
    pub year: Option<u32>,
    pub genre: Option<String>,
    pub composer: Option<String>,
    pub isrc: Option<String>,
    #[serde(default)]
    pub artwork_base64: Option<String>,
    #[serde(default)]
    pub artwork_mime: Option<String>,
    /// Optional local-SSD file path to staged cover artwork bytes (avoids duplicating base64 across N tracks).
    #[serde(default)]
    pub artwork_file_path: Option<String>,
    /// Optional sibling track path from which embedded cover artwork should be copied during Apply.
    #[serde(default)]
    pub copy_artwork_from_path: Option<String>,
    /// Optional explicit secondary directory cover write (`cover.jpg` / `cover.png`).
    /// Defaults to `false` to keep directories clean ("drop folder on VLC" safe).
    #[serde(default)]
    pub write_folder_cover: bool,
}

pub fn read_track_tags(path: &Path) -> Result<TrackTagSnapshot> {
    read_track_tags_inner(path, true)
}

/// Fast tag reader for bulk directory scans: computes the 16-hex `blake3` artwork hash
/// without base64-encoding full cover art images into memory.
pub fn read_track_tags_fast(path: &Path) -> Result<TrackTagSnapshot> {
    read_track_tags_inner(path, false)
}

fn read_track_tags_inner(path: &Path, include_art_data_url: bool) -> Result<TrackTagSnapshot> {
    let tf = Probe::open(path)?
        .guess_file_type()?
        .read()
        .with_context(|| format!("Failed to read audio file {}", path.display()))?;
    let props = tf.properties();
    let tag = tf.primary_tag().or_else(|| tf.first_tag());

    let mut snap = TrackTagSnapshot {
        path: path.to_string_lossy().to_string(),
        codec: path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default(),
        bitrate_kbps: props.audio_bitrate(),
        sample_rate_hz: props.sample_rate(),
        duration_ms: props.duration().as_millis() as u64,
        ..Default::default()
    };

    if let Some(t) = tag {
        snap.title = t.title().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        snap.artist = t.artist().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        snap.album = t.album().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        snap.album_artist = t
            .get_string(&ItemKey::AlbumArtist)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        snap.track_number = t.track();
        snap.track_total = t.track_total();
        snap.disc_number = t.disk();
        snap.disc_total = t.disk_total();
        snap.year = extract_tag_year(t);
        snap.genre = t.genre().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        snap.composer = t
            .get_string(&ItemKey::Composer)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        snap.isrc = t
            .get_string(&ItemKey::Isrc)
            .map(|s| s.trim().to_ascii_uppercase())
            .filter(|s| !s.is_empty());

        if let Some(pic) = t
            .pictures()
            .iter()
            .find(|p| p.pic_type() == PictureType::CoverFront)
            .or_else(|| t.pictures().first())
        {
            let data = pic.data();
            let mime = match pic.mime_type() {
                Some(MimeType::Png) => "image/png",
                Some(MimeType::Gif) => "image/gif",
                _ => "image/jpeg",
            };
            snap.has_artwork = true;
            snap.art_mime = Some(mime.to_string());
            snap.art_bytes_len = data.len();
            snap.art_hash = Some(canonical_artwork_hash(data));
            if include_art_data_url {
                let b64 = base64::engine::general_purpose::STANDARD.encode(data);
                snap.art_preview_data_url = Some(format!("data:{mime};base64,{b64}"));
            }
        }
    }

    Ok(snap)
}

/// Extracts a 4-digit release year `(1000..=2100)` from `tag.year()` or fallback ISO date strings
/// such as MP4 `©day` / ID3 `TDRC` (`"2012-06-12T07:00:00Z"`).
pub fn extract_tag_year(tag: &Tag) -> Option<u32> {
    if let Some(y) = tag.year().filter(|y| (1000..=2100).contains(y)) {
        return Some(y);
    }
    for key in [
        ItemKey::RecordingDate,
        ItemKey::ReleaseDate,
        ItemKey::OriginalReleaseDate,
        ItemKey::Year,
    ] {
        if let Some(raw) = tag.get_string(&key) {
            let trimmed = raw.trim();
            if let Some(prefix) = trimmed.get(..4) {
                if prefix.bytes().all(|b| b.is_ascii_digit()) {
                    if let Ok(parsed) = prefix.parse::<u32>() {
                        if (1000..=2100).contains(&parsed) {
                            return Some(parsed);
                        }
                    }
                }
            }
        }
    }
    None
}

/// Computes a canonical 16-hex `blake3` hash of embedded/cached cover artwork.
/// For PNG images, hashes only critical pixel/header chunks (`IHDR`, `PLTE`, `IDAT`)
/// so identical covers with differing `tIME` or ancillary metadata chunks share the exact same hash.
pub fn canonical_artwork_hash(data: &[u8]) -> String {
    const PNG_SIG: &[u8] = b"\x89PNG\r\n\x1a\n";
    if data.starts_with(PNG_SIG) {
        let mut pos = PNG_SIG.len();
        let mut hasher = blake3::Hasher::new();
        let mut saw_idat = false;
        while let Some(header_end) = pos.checked_add(8) {
            if header_end > data.len() {
                break;
            }
            let chunk_len = u32::from_be_bytes([
                data[pos],
                data[pos + 1],
                data[pos + 2],
                data[pos + 3],
            ]) as usize;
            let ctype = &data[pos + 4..pos + 8];
            let Some(payload_end) = header_end.checked_add(chunk_len) else {
                break;
            };
            let Some(next_pos) = payload_end.checked_add(4) else {
                break;
            };
            if next_pos > data.len() {
                break;
            }
            if matches!(ctype, b"IHDR" | b"PLTE" | b"IDAT") {
                if ctype == b"IDAT" {
                    saw_idat = true;
                }
                hasher.update(ctype);
                hasher.update(&data[header_end..payload_end]);
            }
            pos = next_pos;
        }
        if saw_idat {
            return hasher.finalize().to_hex()[..16].to_string();
        }
    }
    blake3::hash(data).to_hex()[..16].to_string()
}

/// Normalizes a cached `art_hash` using `~/Library/Caches/imp/art` on local SSD so PNGs that
/// differ only in ancillary `tIME` timestamps collapse to the same canonical hash (0 SMB I/O).
pub fn canonicalize_cached_art_hash(raw_hash: &str, memo: &mut HashMap<String, String>) -> String {
    let trimmed = raw_hash.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some(cached) = memo.get(trimmed) {
        return cached.clone();
    }

    let bare = trimmed
        .strip_prefix("simp_art_emb_")
        .or_else(|| trimmed.strip_prefix("simp_art_lib_"))
        .or_else(|| trimmed.strip_prefix("simp_art_dir_"))
        .unwrap_or(trimmed);

    let canonical = if let Some(path) = crate::resolve_local_cached_art_file(trimmed) {
        if let Ok(bytes) = std::fs::read(&path) {
            if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
                canonical_artwork_hash(&bytes)
            } else {
                bare.to_string()
            }
        } else {
            bare.to_string()
        }
    } else {
        bare.to_string()
    };

    memo.insert(trimmed.to_string(), canonical.clone());
    canonical
}

/// Extracts raw embedded cover art bytes + mime type for lossless Undo Journal snapshots.
pub fn extract_embedded_artwork(path: &Path) -> Option<(Vec<u8>, String)> {
    let tf = Probe::open(path).ok()?.guess_file_type().ok()?.read().ok()?;
    let tag = tf.primary_tag().or_else(|| tf.first_tag())?;
    let pic = tag
        .pictures()
        .iter()
        .find(|p| p.pic_type() == PictureType::CoverFront)
        .or_else(|| tag.pictures().first())?;
    let mime = match pic.mime_type() {
        Some(MimeType::Png) => "image/png",
        Some(MimeType::Gif) => "image/gif",
        _ => "image/jpeg",
    };
    Some((pic.data().to_vec(), mime.to_string()))
}

/// Applies `TagPatch` safely. On network/SMB mounts, copies to local SSD temp file,
/// edits & verifies with `lofty`, writes a sibling `.librarian.tmp` on SMB, and atomically renames.
pub fn write_track_tags_safe(
    raw_path: &Path,
    patch: &TagPatch,
    is_network_mount: bool,
) -> Result<()> {
    let resolved_path = crate::apply::resolve_existing_unicode_path(raw_path)
        .unwrap_or_else(|| raw_path.to_path_buf());
    let path = resolved_path.as_path();

    let decoded_art: Option<(Vec<u8>, MimeType)> = if let Some(art_path) = patch
        .artwork_file_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let bytes = std::fs::read(art_path)
            .with_context(|| format!("Failed to read staged artwork file {art_path}"))?;
        let mime = match patch.artwork_mime.as_deref() {
            Some("image/png") => MimeType::Png,
            Some("image/gif") => MimeType::Gif,
            _ => detect_image_mime(&bytes),
        };
        Some((bytes, mime))
    } else if let Some(b64) = patch.artwork_base64.as_deref() {
        let bytes = decode_data_or_base64(b64)?;
        let mime = match patch.artwork_mime.as_deref() {
            Some("image/png") => MimeType::Png,
            Some("image/gif") => MimeType::Gif,
            _ => detect_image_mime(&bytes),
        };
        Some((bytes, mime))
    } else if let Some(donor_raw) = patch.copy_artwork_from_path.as_deref() {
        let donor_pb = crate::apply::resolve_existing_unicode_path(Path::new(donor_raw))
            .unwrap_or_else(|| std::path::PathBuf::from(donor_raw));
        extract_embedded_artwork(&donor_pb).map(|(bytes, mime_str)| {
            let mime = match mime_str.as_str() {
                "image/png" => MimeType::Png,
                "image/gif" => MimeType::Gif,
                _ => detect_image_mime(&bytes),
            };
            (bytes, mime)
        })
    } else {
        None
    };

    if is_network_mount {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("audio");
        let tmp_local = tempfile::Builder::new()
            .prefix("imp_lib_tag_")
            .suffix(&format!(".{ext}"))
            .tempfile()?;
        std::fs::copy(path, tmp_local.path())?;
        apply_lofty_patch(tmp_local.path(), patch, decoded_art.as_ref())?;
        // Verify local edited file parses cleanly before touching SMB
        let _ = read_track_tags(tmp_local.path())?;

        let parent = path.parent().context("Missing parent directory for tag write")?;
        let fname = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "track".to_string());
        let smb_tmp = parent.join(format!(".{fname}.librarian.{}.tmp", crate::now_unix_nanos()));
        std::fs::copy(tmp_local.path(), &smb_tmp)?;
        if let Ok(f) = std::fs::File::open(&smb_tmp) {
            let _ = f.sync_all();
        }
        std::fs::rename(&smb_tmp, path).inspect_err(|_| {
            let _ = std::fs::remove_file(&smb_tmp);
        })?;
    } else {
        apply_lofty_patch(path, patch, decoded_art.as_ref())?;
    }

    if patch.write_folder_cover {
        if let Some((bytes, mime)) = decoded_art {
            if let Some(parent) = path.parent() {
                let ext = if mime == MimeType::Png { "png" } else { "jpg" };
                let cover_path = parent.join(format!("cover.{ext}"));
                let _ = std::fs::write(cover_path, bytes);
            }
        }
    }

    Ok(())
}

/// Restores an exact prior `TrackTagSnapshot` (plus optional prior embedded artwork bytes) for Undo.
pub fn restore_track_tags_exact(
    path: &Path,
    snap: &TrackTagSnapshot,
    prior_art: Option<&(Vec<u8>, String)>,
    is_network_mount: bool,
) -> Result<()> {
    let mut patch = TagPatch {
        title: snap.title.clone(),
        artist: snap.artist.clone(),
        album: snap.album.clone(),
        album_artist: snap.album_artist.clone(),
        track_number: snap.track_number,
        track_total: snap.track_total,
        disc_number: snap.disc_number,
        disc_total: snap.disc_total,
        year: snap.year,
        genre: snap.genre.clone(),
        composer: snap.composer.clone(),
        isrc: snap.isrc.clone(),
        ..Default::default()
    };
    if let Some((bytes, mime)) = prior_art {
        patch.artwork_base64 = Some(base64::engine::general_purpose::STANDARD.encode(bytes));
        patch.artwork_mime = Some(mime.clone());
    }
    write_track_tags_safe(path, &patch, is_network_mount)
}

fn apply_lofty_patch(
    path: &Path,
    patch: &TagPatch,
    art: Option<&(Vec<u8>, MimeType)>,
) -> Result<()> {
    let mut tf = Probe::open(path)?
        .guess_file_type()?
        .read()
        .with_context(|| format!("Failed to read audio tags: {}", path.display()))?;
    let tag_type = tf.file_type().primary_tag_type();
    if tf.primary_tag().is_none() {
        tf.insert_tag(Tag::new(tag_type));
    }
    if let Some(tag) = tf.primary_tag_mut() {
        if let Some(ref v) = patch.title {
            if v.trim().is_empty() {
                tag.remove_title();
            } else {
                tag.set_title(v.trim().to_string());
            }
        }
        if let Some(ref v) = patch.artist {
            if v.trim().is_empty() {
                tag.remove_artist();
            } else {
                tag.set_artist(v.trim().to_string());
            }
        }
        if let Some(ref v) = patch.album {
            if v.trim().is_empty() {
                tag.remove_album();
            } else {
                tag.set_album(v.trim().to_string());
            }
        }
        if let Some(ref v) = patch.album_artist {
            if v.trim().is_empty() {
                tag.remove_key(&ItemKey::AlbumArtist);
            } else {
                tag.insert_text(ItemKey::AlbumArtist, v.trim().to_string());
            }
        }
        if let Some(tn) = patch.track_number {
            tag.set_track(tn);
        }
        if let Some(tt) = patch.track_total {
            tag.set_track_total(tt);
        }
        if let Some(dn) = patch.disc_number {
            tag.set_disk(dn);
        }
        if let Some(dt) = patch.disc_total {
            tag.set_disk_total(dt);
        }
        if let Some(y) = patch.year {
            tag.set_year(y);
        }
        if let Some(ref v) = patch.genre {
            if v.trim().is_empty() {
                tag.remove_genre();
            } else {
                tag.set_genre(v.trim().to_string());
            }
        }
        if let Some(ref v) = patch.composer {
            if v.trim().is_empty() {
                tag.remove_key(&ItemKey::Composer);
            } else {
                tag.insert_text(ItemKey::Composer, v.trim().to_string());
            }
        }
        if let Some(ref v) = patch.isrc {
            if v.trim().is_empty() {
                tag.remove_key(&ItemKey::Isrc);
            } else {
                tag.insert_text(ItemKey::Isrc, v.trim().to_ascii_uppercase());
            }
        }
        if let Some((bytes, mime)) = art {
            tag.remove_picture_type(PictureType::CoverFront);
            let pic = Picture::new_unchecked(
                PictureType::CoverFront,
                Some(mime.clone()),
                None,
                bytes.clone(),
            );
            tag.push_picture(pic);
        }
    }
    tf.save_to_path(path, lofty::config::WriteOptions::default())?;
    Ok(())
}

pub(crate) fn decode_data_or_base64(raw: &str) -> Result<Vec<u8>> {
    let trimmed = raw.trim();
    let payload = if let Some(idx) = trimmed.find("base64,") {
        &trimmed[idx + 7..]
    } else {
        trimmed
    };
    let bytes = base64::engine::general_purpose::STANDARD.decode(payload)?;
    if bytes.is_empty() {
        anyhow::bail!("Artwork image payload is empty");
    }
    Ok(bytes)
}

/// Content-addressed local-SSD storage for staged artwork blobs so multi-track batches
/// store one file on disk instead of duplicating base64 across every track row.
pub fn save_staged_artwork_blob(bytes: &[u8], mime: &str) -> Result<String> {
    if bytes.is_empty() {
        anyhow::bail!("Artwork image payload is empty");
    }
    let dir = crate::librarian_data_dir().join("staged_art");
    std::fs::create_dir_all(&dir)?;
    let hash = blake3::hash(bytes).to_hex()[..16].to_string();
    let ext = match mime.trim().to_ascii_lowercase().as_str() {
        "image/png" => "png",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => "jpg",
    };
    let target = dir.join(format!("{hash}.{ext}"));
    if !target.exists() {
        let tmp = dir.join(format!(".{hash}.{}.tmp", crate::now_unix_nanos()));
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(&tmp, &target).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })?;
    }
    Ok(target.to_string_lossy().to_string())
}

fn detect_image_mime(bytes: &[u8]) -> MimeType {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        MimeType::Png
    } else if bytes.starts_with(b"GIF8") {
        MimeType::Gif
    } else {
        MimeType::Jpeg
    }
}

#[cfg(test)]
pub(crate) fn write_synthetic_wav(path: &Path) {
    // Valid minimal PCM WAV (44-byte header + 1600 zero samples = 100ms @ 16kHz mono)
    let sample_bytes: u32 = 3200;
    let file_size_minus_8: u32 = 36 + sample_bytes;
    let mut buf = Vec::with_capacity((44 + sample_bytes) as usize);
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&file_size_minus_8.to_le_bytes());
    buf.extend_from_slice(b"WAVE");
    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&16u32.to_le_bytes()); // PCM chunk size
    buf.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    buf.extend_from_slice(&1u16.to_le_bytes()); // mono
    buf.extend_from_slice(&16000u32.to_le_bytes()); // sample rate
    buf.extend_from_slice(&32000u32.to_le_bytes()); // byte rate
    buf.extend_from_slice(&2u16.to_le_bytes()); // block align
    buf.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&sample_bytes.to_le_bytes());
    buf.resize(44 + sample_bytes as usize, 0);
    std::fs::write(path, buf).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn staged_network_tag_and_art_write_roundtrips_cleanly() {
        let tmp = TempDir::new().unwrap();
        let wav_path = tmp.path().join("01 - Test.wav");
        write_synthetic_wav(&wav_path);

        // Minimal valid PNG header+bytes for test embedding
        let png_bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x02\x00\x00\x00\x90wS\xde";
        let patch = TagPatch {
            title: Some("Renamed Title".to_string()),
            artist: Some("Test Artist".to_string()),
            album: Some("Test Album".to_string()),
            album_artist: Some("Test Artist".to_string()),
            track_number: Some(1),
            year: Some(2025),
            artwork_base64: Some(base64::engine::general_purpose::STANDARD.encode(png_bytes)),
            artwork_mime: Some("image/png".to_string()),
            write_folder_cover: false,
            ..Default::default()
        };

        write_track_tags_safe(&wav_path, &patch, true).unwrap();
        let snap = read_track_tags(&wav_path).unwrap();
        assert_eq!(snap.title.as_deref(), Some("Renamed Title"));
        assert_eq!(snap.album_artist.as_deref(), Some("Test Artist"));
        assert!(snap.has_artwork);
        assert_eq!(snap.art_mime.as_deref(), Some("image/png"));
        assert!(!tmp.path().join("cover.png").exists());
    }

    fn mk_png_chunk(ctype: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(12 + payload.len());
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        out.extend_from_slice(ctype);
        out.extend_from_slice(payload);
        out.extend_from_slice(&[0u8; 4]); // dummy CRC (not checked by canonical_artwork_hash)
        out
    }

    fn mk_test_png(time_sec: u8, idat_byte: u8) -> Vec<u8> {
        let mut buf = Vec::from(b"\x89PNG\r\n\x1a\n".as_slice());
        buf.extend_from_slice(&mk_png_chunk(b"IHDR", &[0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0]));
        buf.extend_from_slice(&mk_png_chunk(b"tIME", &[0x07, 0xEA, 5, 25, 10, 0, time_sec]));
        buf.extend_from_slice(&mk_png_chunk(b"IDAT", &[idat_byte, 2, 3, 4]));
        buf.extend_from_slice(&mk_png_chunk(b"IEND", &[]));
        buf
    }

    #[test]
    fn canonical_artwork_hash_ignores_png_time_chunks_but_detects_pixel_changes() {
        let png_a = mk_test_png(12, 99);
        let png_b = mk_test_png(45, 99);
        let png_different_pixels = mk_test_png(45, 100);

        assert_eq!(canonical_artwork_hash(&png_a), canonical_artwork_hash(&png_b));
        assert_ne!(
            canonical_artwork_hash(&png_a),
            canonical_artwork_hash(&png_different_pixels)
        );

        let jpeg_like = b"\xFF\xD8\xFF\xE0sample-jpeg-bytes";
        assert_eq!(canonical_artwork_hash(jpeg_like).len(), 16);
    }

    #[test]
    fn staged_artwork_file_path_roundtrips_cleanly() {
        let tmp = TempDir::new().unwrap();
        std::env::set_var("IMP_LIBRARIAN_DATA_DIR", tmp.path());
        let wav_path = tmp.path().join("01 - BlobTest.wav");
        write_synthetic_wav(&wav_path);

        let png_bytes = mk_test_png(30, 77);
        let art_path = save_staged_artwork_blob(&png_bytes, "image/png").unwrap();
        assert!(Path::new(&art_path).is_file());

        let patch = TagPatch {
            title: Some("Blob Title".to_string()),
            artwork_file_path: Some(art_path),
            artwork_mime: Some("image/png".to_string()),
            ..Default::default()
        };
        write_track_tags_safe(&wav_path, &patch, false).unwrap();
        let snap = read_track_tags(&wav_path).unwrap();
        assert!(snap.has_artwork);
        assert_eq!(snap.art_mime.as_deref(), Some("image/png"));
    }

    #[test]
    fn extract_tag_year_handles_iso_dates_and_rejects_invalid() {
        let mut tag_set = Tag::new(lofty::tag::TagType::Id3v2);
        tag_set.set_year(1998);
        assert_eq!(extract_tag_year(&tag_set), Some(1998));

        let mut tag_tdrc = Tag::new(lofty::tag::TagType::Id3v2);
        tag_tdrc.insert_text(ItemKey::RecordingDate, "2012-06-12T07:00:00Z".to_string());
        assert_eq!(extract_tag_year(&tag_tdrc), Some(2012));

        let mut tag_mp4 = Tag::new(lofty::tag::TagType::Mp4Ilst);
        tag_mp4.insert_text(ItemKey::ReleaseDate, "1996-03-01".to_string());
        assert_eq!(extract_tag_year(&tag_mp4), Some(1996));

        let mut tag_orig = Tag::new(lofty::tag::TagType::VorbisComments);
        tag_orig.insert_text(ItemKey::OriginalReleaseDate, "1989".to_string());
        assert_eq!(extract_tag_year(&tag_orig), Some(1989));

        let mut tag_invalid = Tag::new(lofty::tag::TagType::Id3v2);
        tag_invalid.insert_text(ItemKey::RecordingDate, "not-a-year".to_string());
        assert_eq!(extract_tag_year(&tag_invalid), None);

        let mut tag_oob = Tag::new(lofty::tag::TagType::Id3v2);
        tag_oob.insert_text(ItemKey::Year, "9999".to_string());
        assert_eq!(extract_tag_year(&tag_oob), None);
    }
}
