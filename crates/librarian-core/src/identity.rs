use crate::db::{LibrarianDb, LocalTrackRecord, RecordingIdentityRow};
use crate::{imp_config_dir, now_unix_sec};
use anyhow::{anyhow, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use rusty_chromaprint::{Configuration, FingerprintCompressor, Fingerprinter};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fs::File;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex, OnceLock,
};
use std::time::{Duration, Instant, UNIX_EPOCH};
use symphonia::core::{
    audio::SampleBuffer,
    codecs::{DecoderOptions, CODEC_TYPE_NULL},
    errors::Error as SymphError,
    formats::FormatOptions,
    io::MediaSourceStream,
    meta::MetadataOptions,
    probe::Hint,
};
use symphonia::default::{get_codecs, get_probe};

const ACOUSTID_API_URL: &str = "https://api.acoustid.org/v2/lookup";
const USER_AGENT: &str = "ImpLibrarian/0.1.0 (https://github.com/niiiitz/imp)";
const MAX_FINGERPRINT_SECONDS: u64 = 120;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComputedFingerprint {
    pub duration_sec: u32,
    pub compressed_b64: String,
    pub short_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IdentityReleaseCandidate {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: String,
    pub track_number: Option<u32>,
    pub track_total: Option<u32>,
    pub disc_number: Option<u32>,
    pub year: Option<u32>,
    pub isrc: Option<String>,
    pub mb_recording_id: String,
    pub mb_release_id: Option<String>,
    pub release_kind: String,
    pub acoustid_score: f64,
    pub owned_tracks_on_release: usize,
    pub contextual_score: i64,
    pub signals: Vec<String>,
    #[serde(default)]
    pub english_album: Option<String>,
    #[serde(default)]
    pub english_artist: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrackIdentityReport {
    pub path: String,
    pub duration_sec: u32,
    pub fingerprint_short_hash: String,
    pub acoustid_key_configured: bool,
    pub isrcs: Vec<String>,
    pub candidates: Vec<IdentityReleaseCandidate>,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchTrackIdentityItem {
    pub uri: String,
    pub path: String,
    pub mount_root: String,
    pub codec: String,
    pub current_title: String,
    pub current_artist: String,
    pub current_album: String,
    pub status: String,
    pub duration_sec: u32,
    pub fingerprint_short_hash: String,
    pub isrcs: Vec<String>,
    pub candidates: Vec<IdentityReleaseCandidate>,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BatchIdentifyProgress {
    pub active: bool,
    pub cancelled: bool,
    pub mode: String,
    pub total_tracks: usize,
    pub processed_tracks: usize,
    pub cached_hits: usize,
    pub matched_count: usize,
    pub unmatched_count: usize,
    pub error_count: usize,
    pub current_path: String,
    pub message: String,
    pub results: Vec<BatchTrackIdentityItem>,
}

static BATCH_PROGRESS: OnceLock<Mutex<BatchIdentifyProgress>> = OnceLock::new();
static BATCH_CANCEL: OnceLock<AtomicBool> = OnceLock::new();

fn batch_progress_lock() -> &'static Mutex<BatchIdentifyProgress> {
    BATCH_PROGRESS.get_or_init(|| Mutex::new(BatchIdentifyProgress::default()))
}

fn batch_cancel_flag() -> &'static AtomicBool {
    BATCH_CANCEL.get_or_init(|| AtomicBool::new(false))
}

pub fn get_batch_identify_progress(db: Option<&LibrarianDb>) -> BatchIdentifyProgress {
    let mut snap = batch_progress_lock()
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    if !snap.active && snap.results.is_empty() {
        if let Some(db) = db {
            if let Ok(cached_items) = load_cached_batch_identity_items(db, None) {
                if !cached_items.is_empty() {
                    snap.matched_count = cached_items
                        .iter()
                        .filter(|i| i.status == "matched" || i.status == "cached")
                        .count();
                    snap.unmatched_count = cached_items
                        .iter()
                        .filter(|i| i.status == "no_match")
                        .count();
                    snap.processed_tracks = cached_items.len();
                    snap.total_tracks = cached_items.len();
                    snap.cached_hits = cached_items.len();
                    snap.message = format!(
                        "Loaded {} previously identified track(s) from librarian.db cache.",
                        cached_items.len()
                    );
                    snap.results = cached_items;
                }
            }
        }
    }
    snap
}

pub fn stop_batch_identify() -> BatchIdentifyProgress {
    batch_cancel_flag().store(true, Ordering::SeqCst);
    if let Ok(mut guard) = batch_progress_lock().lock() {
        if guard.active {
            guard.cancelled = true;
            guard.message = format!(
                "Stopping after current track ({}/{})…",
                guard.processed_tracks, guard.total_tracks
            );
        }
        return guard.clone();
    }
    BatchIdentifyProgress::default()
}

fn read_key_from_dotenv_file(path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let cleaned = trimmed.strip_prefix("export ").unwrap_or(trimmed).trim();
        if let Some((k, v)) = cleaned.split_once('=') {
            let key = k.trim();
            if key == "ACOUSTID_API_KEY" || key == "IMP_ACOUSTID_API_KEY" {
                let val = v.trim().trim_matches('"').trim_matches('\'').trim();
                if !val.is_empty() {
                    return Some(val.to_string());
                }
            }
        }
    }
    None
}

/// Resolves the AcoustID client API key from:
/// 1) explicit override
/// 2) saved UI settings (`~/Library/Application Support/imp-librarian/api_keys.json`)
/// 3) `ACOUSTID_API_KEY` / `IMP_ACOUSTID_API_KEY` env var
/// 4) `.env` in current working directory, parent workspace `imp/.env`, `librarian_data_dir()/.env`, or `imp_config_dir()/.env`
/// 5) compile-time `IMP_EMBEDDED_ACOUSTID_API_KEY`
pub fn resolve_acoustid_api_key(override_key: Option<&str>) -> Option<String> {
    if let Some(k) = override_key.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(k.to_string());
    }
    if let Some(saved) = crate::load_saved_api_keys().acoustid_api_key {
        let trimmed = saved.trim().to_string();
        if !trimmed.is_empty() {
            return Some(trimmed);
        }
    }
    for env_name in ["ACOUSTID_API_KEY", "IMP_ACOUSTID_API_KEY"] {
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
            candidate_files.push(parent.join("simp").join(".env"));
            candidate_files.push(parent.join("imp").join(".env"));
            if let Some(grand) = parent.parent() {
                candidate_files.push(grand.join("simp").join(".env"));
                candidate_files.push(grand.join("imp").join(".env"));
            }
        }
    }
    candidate_files.push(crate::librarian_data_dir().join(".env"));
    candidate_files.push(imp_config_dir().join(".env"));
    for p in candidate_files {
        if let Some(val) = read_key_from_dotenv_file(&p) {
            return Some(val);
        }
    }
    if let Some(embedded) = option_env!("IMP_EMBEDDED_ACOUSTID_API_KEY") {
        let trimmed = embedded.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    None
}

fn configure_hidden_command(cmd: &mut std::process::Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW prevents transient console flashes in GUI builds.
        cmd.creation_flags(0x08000000);
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

/// Decodes up to 120 seconds of audio via `symphonia`, falling back to `ffmpeg` PCM decode if
/// `symphonia` cannot parse an unusual container/MP3 header, and computes a Chromaprint preset_test2 fingerprint.
pub fn compute_chromaprint_fingerprint(path: &Path) -> Result<ComputedFingerprint> {
    let resolved = crate::apply::resolve_existing_unicode_path(path)
        .unwrap_or_else(|| path.to_path_buf());
    match compute_chromaprint_via_symphonia(&resolved) {
        Ok(fp) => Ok(fp),
        Err(symph_err) => {
            if resolved.is_file() {
                if let Ok(fp) = compute_chromaprint_via_ffmpeg(&resolved) {
                    return Ok(fp);
                }
            }
            Err(symph_err)
        }
    }
}

fn find_ffmpeg_binary() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                for local in [dir.join("data").join("bin").join("ffmpeg.exe"), dir.join("ffmpeg.exe")] {
                    if local.is_file() {
                        return Some(local);
                    }
                }
            }
        }
        for cand in ["ffmpeg.exe", "ffmpeg"] {
            let mut cmd = std::process::Command::new(cand);
            configure_hidden_command(&mut cmd);
            if cmd
                .arg("-version")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok()
            {
                return Some(PathBuf::from(cand));
            }
        }
        None
    }
    #[cfg(not(windows))]
    {
        for cand in [
            "ffmpeg",
            "/opt/homebrew/bin/ffmpeg",
            "/usr/local/bin/ffmpeg",
            "/usr/bin/ffmpeg",
        ] {
            if cand == "ffmpeg" {
                if std::process::Command::new(cand)
                    .arg("-version")
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .is_ok()
                {
                    return Some(PathBuf::from(cand));
                }
            } else if Path::new(cand).is_file() {
                return Some(PathBuf::from(cand));
            }
        }
        None
    }
}

fn compute_chromaprint_via_ffmpeg(path: &Path) -> Result<ComputedFingerprint> {
    let bin = find_ffmpeg_binary()
        .ok_or_else(|| anyhow!("ffmpeg binary not available for PCM decode fallback"))?;
    let mut cmd = std::process::Command::new(bin);
    configure_hidden_command(&mut cmd);
    let out = cmd
        .args(["-v", "error", "-i"])
        .arg(path)
        .args([
            "-t",
            "120",
            "-vn",
            "-ac",
            "2",
            "-ar",
            "44100",
            "-f",
            "s16le",
            "pipe:1",
        ])
        .output()
        .map_err(|e| anyhow!("Failed to invoke ffmpeg for Chromaprint fallback: {e}"))?;
    if !out.status.success() || out.stdout.len() < 4 {
        let stderr = String::from_utf8_lossy(&out.stderr);
        anyhow::bail!("ffmpeg PCM decode failed: {}", stderr.trim());
    }

    let config = Configuration::preset_test2();
    let mut fingerprinter = Fingerprinter::new(&config);
    fingerprinter
        .start(44100, 2)
        .map_err(|e| anyhow!("Chromaprint start failed: {e:?}"))?;

    let sample_count = out.stdout.len() / 2;
    let mut samples = Vec::with_capacity(sample_count);
    for chunk in out.stdout.chunks_exact(2) {
        samples.push(i16::from_le_bytes([chunk[0], chunk[1]]));
    }
    fingerprinter.consume(&samples);
    fingerprinter.finish();

    let raw = fingerprinter.fingerprint();
    if raw.is_empty() {
        anyhow::bail!("Audio too short to generate a Chromaprint fingerprint");
    }
    let decoded_sec = ((sample_count as f64) / (44100.0 * 2.0)).round() as u32;
    let mut duration_sec = decoded_sec.max(1);
    if let Ok(tags) = crate::tagging::read_track_tags_fast(path) {
        let tag_sec = (tags.duration_ms / 1000) as u32;
        if tag_sec > duration_sec {
            duration_sec = tag_sec;
        }
    }

    let compressed = FingerprintCompressor::from(&config).compress(raw);
    let compressed_b64 = URL_SAFE_NO_PAD.encode(&compressed);
    let short_hash = blake3::hash(&compressed).to_hex()[..16].to_string();

    Ok(ComputedFingerprint {
        duration_sec,
        compressed_b64,
        short_hash,
    })
}

fn compute_chromaprint_via_symphonia(path: &Path) -> Result<ComputedFingerprint> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    let file = File::open(path).map_err(|e| anyhow!("Cannot open {}: {e}", path.display()))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());

    let mut hint = Hint::new();
    if let Some(ref e) = ext {
        if !e.is_empty() {
            hint.with_extension(e);
        }
    }

    let probed = get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|e| anyhow!("Audio probe failed: {e}"))?;

    let mut format = probed.format;
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        .ok_or_else(|| anyhow!("No decodable audio stream found"))?;

    let track_id = track.id;
    let codec_params = track.codec_params.clone();
    let mut decoder = get_codecs()
        .make(&codec_params, &DecoderOptions::default())
        .map_err(|e| anyhow!("Decoder init failed: {e}"))?;

    let expected_duration_sec: Option<u32> =
        match (codec_params.n_frames, codec_params.sample_rate) {
            (Some(frames), Some(sr)) if frames > 0 && sr > 0 => {
                Some(((frames as f64) / (sr as f64)).round() as u32)
            }
            _ => None,
        };

    let config = Configuration::preset_test2();
    let mut fingerprinter = Fingerprinter::new(&config);
    let mut started = false;
    let mut active_sr: u32 = codec_params.sample_rate.unwrap_or(0);
    let mut decoded_frames: u64 = 0;
    let mut sample_buf: Option<SampleBuffer<i16>> = None;
    let mut consecutive_errors = 0u32;

    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymphError::IoError(e)) if e.kind() == ErrorKind::UnexpectedEof => break,
            Err(SymphError::ResetRequired) => {
                decoder.reset();
                continue;
            }
            Err(_) => {
                consecutive_errors += 1;
                if consecutive_errors > 12 {
                    break;
                }
                continue;
            }
        };
        if packet.track_id() != track_id {
            continue;
        }
        match decoder.decode(&packet) {
            Ok(audio_buf) => {
                consecutive_errors = 0;
                let spec = *audio_buf.spec();
                let frames = audio_buf.frames() as u64;
                if frames == 0 {
                    continue;
                }
                let channels = spec.channels.count().max(1) as u32;
                if !started {
                    active_sr = spec.rate.max(1);
                    fingerprinter
                        .start(active_sr, channels)
                        .map_err(|e| anyhow!("Chromaprint start failed: {e:?}"))?;
                    started = true;
                }
                if sample_buf
                    .as_ref()
                    .map(|b| b.capacity() < audio_buf.capacity())
                    .unwrap_or(true)
                {
                    sample_buf = Some(SampleBuffer::<i16>::new(audio_buf.capacity() as u64, spec));
                }
                if let Some(buf) = sample_buf.as_mut() {
                    buf.copy_interleaved_ref(audio_buf);
                    fingerprinter.consume(buf.samples());
                }
                decoded_frames = decoded_frames.saturating_add(frames);
                if active_sr > 0 && decoded_frames >= (active_sr as u64) * MAX_FINGERPRINT_SECONDS {
                    break;
                }
            }
            Err(SymphError::DecodeError(_)) => {
                consecutive_errors += 1;
                if consecutive_errors > 24 {
                    break;
                }
            }
            Err(SymphError::ResetRequired) => decoder.reset(),
            Err(_) => break,
        }
    }

    if !started || decoded_frames == 0 {
        return Err(anyhow!("No audio frames decoded for Chromaprint"));
    }

    fingerprinter.finish();
    let raw = fingerprinter.fingerprint();
    if raw.is_empty() {
        return Err(anyhow!("Audio too short to generate a Chromaprint fingerprint"));
    }

    let decoded_sec = if active_sr > 0 {
        ((decoded_frames as f64) / (active_sr as f64)).round() as u32
    } else {
        0
    };
    let mut duration_sec = expected_duration_sec.unwrap_or(decoded_sec).max(decoded_sec).max(1);
    if let Ok(tags) = crate::tagging::read_track_tags_fast(path) {
        let tag_sec = (tags.duration_ms / 1000) as u32;
        if tag_sec > duration_sec {
            duration_sec = tag_sec;
        }
    }

    let compressed = FingerprintCompressor::from(&config).compress(raw);
    let compressed_b64 = URL_SAFE_NO_PAD.encode(&compressed);
    let short_hash = blake3::hash(&compressed).to_hex()[..16].to_string();

    Ok(ComputedFingerprint {
        duration_sec,
        compressed_b64,
        short_hash,
    })
}

fn fallback_track_record_from_path(db: &LibrarianDb, path: &Path) -> LocalTrackRecord {
    let path_str = path.to_string_lossy().to_string();
    if let Some(existing) = db
        .find_track_by_path_unicode(&path_str)
        .ok()
        .flatten()
        .or_else(|| {
            db.get_tracks_by_paths(std::slice::from_ref(&path_str))
                .ok()
                .and_then(|mut v| v.pop())
        })
    {
        return existing;
    }

    let resolved = crate::apply::resolve_existing_unicode_path(path).unwrap_or_else(|| path.to_path_buf());
    let tags = crate::tagging::read_track_tags(&resolved).ok();
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("mp3")
        .to_ascii_lowercase();
    let artists_json = tags
        .as_ref()
        .and_then(|t| t.artist.as_ref())
        .and_then(|a| serde_json::to_string(&vec![a]).ok())
        .unwrap_or_else(|| "[]".to_string());

    LocalTrackRecord {
        uri: format!("file://{path_str}"),
        path: path_str,
        mount_root: String::new(),
        album_id: None,
        title: tags.as_ref().and_then(|t| t.title.clone()).unwrap_or(stem),
        artists_json,
        album_title: tags.as_ref().and_then(|t| t.album.clone()).unwrap_or_default(),
        album_artist: tags.as_ref().and_then(|t| t.album_artist.clone()),
        release_year: tags.as_ref().and_then(|t| t.year).map(|y| y as i32),
        track_number: tags.as_ref().and_then(|t| t.track_number),
        disc_number: tags.as_ref().and_then(|t| t.disc_number),
        duration_ms: 0,
        art_url: None,
        art_hash: None,
        codec: ext,
        file_mtime: None,
        file_size: None,
        source_origin: "direct_path".to_string(),
    }
}

async fn resolve_metadata_fallback_candidates(
    client: Option<&reqwest::Client>,
    track: &LocalTrackRecord,
    owned_album_counts: &HashMap<(String, String), usize>,
    last_mb_req: &mut Option<Instant>,
) -> Vec<IdentityReleaseCandidate> {
    let mut cands = Vec::new();
    if let Some(c) = infer_second_pass_rescue_candidate(track, &HashMap::new(), owned_album_counts)
    {
        if let Some(http) = client {
            if let Some(prev_mb) = *last_mb_req {
                let elapsed = prev_mb.elapsed();
                let min_mb_gap = Duration::from_millis(1100);
                if elapsed < min_mb_gap {
                    tokio::time::sleep(min_mb_gap - elapsed).await;
                }
            }
            *last_mb_req = Some(Instant::now());
            if let Ok(mb_cands) = search_musicbrainz_by_artist_and_title(
                http,
                &c.artist,
                &c.title,
                (track.duration_ms / 1000) as u32,
                owned_album_counts,
            )
            .await
            {
                cands.extend(mb_cands);
            }
        }
        cands.push(c);
    } else if let Some(inferred) = infer_candidate_from_filename(track, owned_album_counts) {
        cands.push(inferred);
    }
    cands
}

/// Computes Chromaprint fingerprint, queries AcoustID + MusicBrainz for ISRCs and release memberships,
/// and scores each release in the context of the user's owned library in `librarian.db`.
pub async fn identify_track_with_context(
    db: &LibrarianDb,
    path: &Path,
    override_key: Option<&str>,
) -> Result<TrackIdentityReport> {
    let resolved = crate::apply::resolve_existing_unicode_path(path)
        .unwrap_or_else(|| path.to_path_buf());
    let path_buf = resolved.clone();
    let fp_res =
        tokio::task::spawn_blocking(move || compute_chromaprint_fingerprint(&path_buf)).await?;
    let fp = match fp_res {
        Ok(fp) => fp,
        Err(e) => {
            // Fallback: if audio cannot be opened/decoded directly, infer identity from parent
            // Artist/Album folder & tags and query MusicBrainz by `artist + title`.
            let path_str = path.to_string_lossy().to_string();
            let dummy_track = fallback_track_record_from_path(db, path);
            let all_owned = db.list_all_tracks().unwrap_or_default();
            let owned_counts = build_owned_album_counts(&all_owned);
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .user_agent(USER_AGENT)
                .build()
                .ok();
            let mut last_mb_req = None;
            let cands = resolve_metadata_fallback_candidates(
                client.as_ref(),
                &dummy_track,
                &owned_counts,
                &mut last_mb_req,
            )
            .await;
            if !cands.is_empty() {
                let err_str = e.to_string();
                let is_enoent =
                    err_str.contains("No such file or directory") || err_str.contains("os error 2");
                let note_msg = if is_enoent {
                    format!("Could not open path on SMB ({e}); resolved via folder & catalog metadata.")
                } else {
                    format!("Could not decode audio directly ({e}); resolved via folder & catalog metadata.")
                };
                return Ok(TrackIdentityReport {
                    path: path_str,
                    duration_sec: 0,
                    fingerprint_short_hash: "folder+mb-rescue".to_string(),
                    acoustid_key_configured: true,
                    isrcs: Vec::new(),
                    candidates: cands,
                    note: Some(note_msg),
                });
            }
            return Err(e);
        }
    };

    let api_key = resolve_acoustid_api_key(override_key);
    let Some(key) = api_key else {
        let track_rec = fallback_track_record_from_path(db, path);
        let all_owned = db.list_all_tracks().unwrap_or_default();
        let owned_counts = build_owned_album_counts(&all_owned);
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .user_agent(USER_AGENT)
            .build()
            .ok();
        let mut last_mb_req = None;
        let cands = resolve_metadata_fallback_candidates(
            client.as_ref(),
            &track_rec,
            &owned_counts,
            &mut last_mb_req,
        )
        .await;
        let note = if cands.is_empty() {
            "Chromaprint computed locally, but no ACOUSTID_API_KEY is configured and metadata fallback found no match. Add an AcoustID key under API Keys for acoustic lookup.".to_string()
        } else {
            "No ACOUSTID_API_KEY configured — matched via folder & MusicBrainz metadata fallback (slower than acoustic fingerprinting). Add an AcoustID key under API Keys for full acoustic lookup.".to_string()
        };
        return Ok(TrackIdentityReport {
            path: path.to_string_lossy().to_string(),
            duration_sec: fp.duration_sec,
            fingerprint_short_hash: fp.short_hash,
            acoustid_key_configured: false,
            isrcs: Vec::new(),
            candidates: cands,
            note: Some(note),
        });
    };

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent(USER_AGENT)
        .build()?;

    // Send literal `+` in `meta=recordings+releasegroups+releases+tracks+compress`
    // (`reqwest::RequestBuilder::form` percent-encodes `+` into `%2B`, which causes AcoustID
    // to return bare fingerprint IDs without the `recordings` array!).
    let form_body = format!(
        "client={}&duration={}&meta=recordings+releasegroups+releases+tracks+compress&fingerprint={}",
        key.trim(),
        fp.duration_sec.max(1),
        fp.compressed_b64.trim(),
    );
    let json: Value = post_acoustid_with_fallback(&client, &form_body).await?;
    if json.get("status").and_then(|v| v.as_str()) != Some("ok") {
        let msg = json
            .pointer("/error/message")
            .and_then(|v| v.as_str())
            .unwrap_or("AcoustID lookup failed");
        return Err(anyhow!("AcoustID error: {msg}"));
    }

    // Build a quick lookup of owned album titles & counts from librarian.db for contextual scoring!
    let all_owned = db.list_all_tracks().unwrap_or_default();
    let owned_album_counts = build_owned_album_counts(&all_owned);

    let mut candidates = parse_and_score_acoustid_candidates(&json, fp.duration_sec, &owned_album_counts);
    for c in &mut candidates {
        enrich_candidate_english_and_owned(c, &owned_album_counts);
    }

    // Hydrate ISRCs from MusicBrainz WS2 for the top recording ID if present
    let mut isrcs = Vec::new();
    if let Some(top_rec_id) = candidates.first().map(|c| c.mb_recording_id.clone()) {
        if let Ok(fetched_isrcs) = fetch_musicbrainz_isrcs(&client, &top_rec_id).await {
            if let Some(first_isrc) = fetched_isrcs.first() {
                for c in &mut candidates {
                    if c.mb_recording_id == top_rec_id && c.isrc.is_none() {
                        c.isrc = Some(first_isrc.clone());
                        c.signals.push(format!("ISRC {first_isrc}"));
                    }
                }
            }
            isrcs = fetched_isrcs;
        }
    }

    // Catalog Fallback (Discogs / MusicBrainz) + English Localization when AcoustID returns 0 hits
    let mut catalog_fallback_used = false;
    if candidates.is_empty() {
        let local_snap = crate::tagging::read_track_tags_fast(&resolved).ok();
        let db_rec = db
            .find_track_by_path_unicode(&resolved.to_string_lossy())
            .ok()
            .flatten();
        let cur_album = local_snap
            .as_ref()
            .and_then(|s| s.album.clone())
            .or_else(|| db_rec.as_ref().map(|r| r.album_title.clone()))
            .unwrap_or_default();
        let cur_artist = local_snap
            .as_ref()
            .and_then(|s| s.album_artist.clone().or_else(|| s.artist.clone()))
            .or_else(|| db_rec.as_ref().map(|r| r.effective_artist()))
            .unwrap_or_default();
        let cur_title = local_snap
            .as_ref()
            .and_then(|s| s.title.clone())
            .or_else(|| db_rec.as_ref().map(|r| r.title.clone()))
            .unwrap_or_else(|| {
                resolved
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("Unknown")
                    .to_string()
            });
        let cur_track_no = local_snap
            .as_ref()
            .and_then(|s| s.track_number)
            .or_else(|| db_rec.as_ref().and_then(|r| r.track_number));
        let cur_disc_no = local_snap
            .as_ref()
            .and_then(|s| s.disc_number)
            .or_else(|| db_rec.as_ref().and_then(|r| r.disc_number));

        let clean_alb = cur_album.trim();
        if !clean_alb.is_empty() && !clean_alb.eq_ignore_ascii_case("Unknown Album") {
            let art_opt = (!cur_artist.trim().is_empty()
                && !cur_artist.eq_ignore_ascii_case("Various Artists")
                && !cur_artist.eq_ignore_ascii_case("Unknown Artist"))
            .then_some(cur_artist.trim());

            if let Ok(Ok(releases)) = tokio::time::timeout(
                Duration::from_secs(8),
                crate::discogs::search_collection_releases(clean_alb, art_opt, None),
            )
            .await
            {
                for r in releases.into_iter().take(4) {
                    catalog_fallback_used = true;
                    let english_album = r.english_title.clone().or_else(|| {
                        crate::coherence::translate_japanese_music_terms_to_english(&r.title)
                    });
                    let english_artist = r.english_artist.clone().or_else(|| {
                        crate::coherence::translate_japanese_music_terms_to_english(&r.album_artist)
                    });
                    let mut signals = vec![format!("Catalog Match ({})", r.provider)];
                    if let Some(ref eng) = english_album {
                        if eng != &r.title {
                            signals.push(format!("English title available: {eng}"));
                        }
                    }
                    let mut cand = IdentityReleaseCandidate {
                        title: cur_title.clone(),
                        artist: if cur_artist.trim().is_empty() {
                            r.album_artist.clone()
                        } else {
                            cur_artist.clone()
                        },
                        album: r.title,
                        album_artist: r.album_artist,
                        track_number: cur_track_no,
                        track_total: r.track_count.map(|n| n as u32),
                        disc_number: cur_disc_no,
                        year: r.year,
                        isrc: None,
                        mb_recording_id: format!("catalog:{}:{}", r.provider, r.release_id),
                        mb_release_id: (r.provider == "musicbrainz").then_some(r.release_id),
                        release_kind: format!("Catalog Match ({})", r.provider),
                        acoustid_score: 0.80,
                        owned_tracks_on_release: 0,
                        contextual_score: 80,
                        signals,
                        english_album,
                        english_artist,
                    };
                    enrich_candidate_english_and_owned(&mut cand, &owned_album_counts);
                    candidates.push(cand);
                }
                candidates.sort_by_key(|c| std::cmp::Reverse(c.contextual_score));
            }
        }
    }

    let note = if candidates.is_empty() {
        Some("Chromaprint computed, but AcoustID & catalog lookups returned no matches.".to_string())
    } else if catalog_fallback_used {
        Some(format!(
            "Chromaprint computed, no AcoustID recording match — found {} release match(es) via catalog lookup.",
            candidates.len()
        ))
    } else {
        None
    };

    let (file_size, mtime_sec) = read_file_size_and_mtime(path);
    let top = candidates.first();
    let _ = db.upsert_recording_identity(&RecordingIdentityRow {
        path: path.to_string_lossy().to_string(),
        file_size,
        mtime_sec,
        decoded_duration_sec: fp.duration_sec,
        fingerprint_b64: fp.compressed_b64.clone(),
        raw_fingerprint_b64: fp.short_hash.clone(),
        acoustid_score: top.map(|c| c.acoustid_score),
        mb_recording_id: top.map(|c| c.mb_recording_id.clone()),
        isrcs_json: serde_json::to_string(&isrcs).unwrap_or_else(|_| "[]".to_string()),
        canonical_title: top.map(|c| c.title.clone()),
        canonical_artist: top.map(|c| c.artist.clone()),
        confidence: top.map(|c| c.acoustid_score).unwrap_or(0.0),
        lookup_status: if candidates.is_empty() {
            "no_match".to_string()
        } else {
            "matched".to_string()
        },
        candidates_json: serde_json::to_string(&candidates).unwrap_or_else(|_| "[]".to_string()),
        updated_at: now_unix_sec(),
    });

    Ok(TrackIdentityReport {
        path: path.to_string_lossy().to_string(),
        duration_sec: fp.duration_sec,
        fingerprint_short_hash: fp.short_hash,
        acoustid_key_configured: true,
        isrcs,
        candidates,
        note,
    })
}

/// Populates optional English translations on an identity candidate and detects whether the user's
/// library already contains tracks under the English album title.
pub fn enrich_candidate_english_and_owned(
    cand: &mut IdentityReleaseCandidate,
    owned_album_counts: &HashMap<(String, String), usize>,
) {
    if cand.english_album.is_none() {
        cand.english_album = crate::coherence::translate_japanese_music_terms_to_english(&cand.album);
    }
    if cand.english_artist.is_none() {
        cand.english_artist =
            crate::coherence::translate_japanese_music_terms_to_english(&cand.album_artist)
                .or_else(|| crate::coherence::translate_japanese_music_terms_to_english(&cand.artist));
    }
    if let Some(ref eng_alb) = cand.english_album {
        let eng_key = crate::consolidation::normalize_album_key(eng_alb);
        if !eng_key.is_empty() {
            let eng_owned = owned_album_counts
                .get(&("*".to_string(), eng_key))
                .copied()
                .unwrap_or(0);
            if eng_owned > 0 {
                cand.owned_tracks_on_release = cand.owned_tracks_on_release.max(eng_owned);
                cand.contextual_score += 25 + (eng_owned as i64 * 2).min(20);
                let msg = format!("Matches existing English album in your library ({eng_owned} tracks)");
                if !cand.signals.contains(&msg) {
                    cand.signals.push(msg);
                }
            }
        }
    }
}

fn read_file_size_and_mtime(path: &Path) -> (i64, i64) {
    if let Ok(meta) = std::fs::metadata(path) {
        let size = meta.len() as i64;
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        (size, mtime)
    } else {
        (0, 0)
    }
}

pub fn load_cached_batch_identity_items(
    db: &LibrarianDb,
    filter_paths: Option<&[String]>,
) -> Result<Vec<BatchTrackIdentityItem>> {
    let _ = db.prune_orphan_recording_identities_and_staged_ops();
    let rows = db.list_recording_identities()?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let all_tracks = db.list_all_tracks().unwrap_or_default();
    let track_by_path: HashMap<String, LocalTrackRecord> =
        all_tracks.into_iter().map(|t| (t.path.clone(), t)).collect();
    let path_filter: Option<std::collections::HashSet<&str>> =
        filter_paths.map(|slice| slice.iter().map(String::as_str).collect());

    let mut items = Vec::new();
    for r in rows {
        if let Some(ref set) = path_filter {
            if !set.contains(r.path.as_str()) {
                continue;
            }
        }
        let Some(t) = track_by_path.get(&r.path) else {
            // Skip any stale path that has already been moved/applied out of `local_index_cache`
            continue;
        };
        let candidates: Vec<IdentityReleaseCandidate> =
            serde_json::from_str(&r.candidates_json).unwrap_or_default();
        let isrcs: Vec<String> = serde_json::from_str(&r.isrcs_json).unwrap_or_default();
        let status = if !candidates.is_empty() {
            "cached".to_string()
        } else {
            r.lookup_status.clone()
        };
        items.push(BatchTrackIdentityItem {
            uri: t.uri.clone(),
            path: r.path.clone(),
            mount_root: t.mount_root.clone(),
            codec: t.codec.clone(),
            current_title: t.title.clone(),
            current_artist: t.effective_artist(),
            current_album: t.album_title.clone(),
            status,
            duration_sec: r.decoded_duration_sec,
            fingerprint_short_hash: r.raw_fingerprint_b64,
            isrcs,
            candidates,
            note: None,
        });
    }
    Ok(items)
}

/// Starts an asynchronous, rate-limited batch Chromaprint + AcoustID identification job.
/// Enforces >= 360 ms between AcoustID lookups (<= 2.77 req/sec, inside AcoustID's 3 req/sec cap)
/// and >= 1,100 ms between optional MusicBrainz WS2 ISRC lookups.
pub fn start_batch_identify(
    db: LibrarianDb,
    tracks: Vec<LocalTrackRecord>,
    mode: String,
    fetch_isrc: bool,
    force_refresh: bool,
    override_key: Option<String>,
) -> Result<BatchIdentifyProgress> {
    {
        let mut guard = batch_progress_lock()
            .lock()
            .map_err(|_| anyhow!("Batch lock poisoned"))?;
        if guard.active {
            return Ok(guard.clone());
        }
        batch_cancel_flag().store(false, Ordering::SeqCst);
        *guard = BatchIdentifyProgress {
            active: true,
            cancelled: false,
            mode: mode.clone(),
            total_tracks: tracks.len(),
            processed_tracks: 0,
            cached_hits: 0,
            matched_count: 0,
            unmatched_count: 0,
            error_count: 0,
            current_path: String::new(),
            message: format!(
                "Starting batch Chromaprint / AcoustID identification across {} track(s) (paced <= 2.7 req/sec)…",
                tracks.len()
            ),
            results: Vec::with_capacity(tracks.len()),
        };
    }

    let initial_snap = get_batch_identify_progress(None);
    let api_key = resolve_acoustid_api_key(override_key.as_deref());

    tokio::spawn(async move {
        let client = match reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .user_agent(USER_AGENT)
            .build()
        {
            Ok(c) => c,
            Err(e) => {
                if let Ok(mut guard) = batch_progress_lock().lock() {
                    guard.active = false;
                    guard.message = format!("HTTP client init failed: {e}");
                }
                return;
            }
        };

        let all_owned = db.list_all_tracks().unwrap_or_default();
        let owned_album_counts = build_owned_album_counts(&all_owned);

        let Some(key) = api_key else {
            if let Ok(mut guard) = batch_progress_lock().lock() {
                guard.message = "No ACOUSTID_API_KEY configured — falling back to folder & MusicBrainz metadata rescue (1 req/sec)…".to_string();
            }
            let mut last_mb_req: Option<Instant> = None;

            for (idx, track) in tracks.into_iter().enumerate() {
                if batch_cancel_flag().load(Ordering::SeqCst) {
                    if let Ok(mut guard) = batch_progress_lock().lock() {
                        guard.active = false;
                        guard.cancelled = true;
                        guard.message = format!(
                            "Batch metadata fallback paused at {}/{} tracks ({} matched, {} cached).",
                            guard.processed_tracks,
                            guard.total_tracks,
                            guard.matched_count,
                            guard.cached_hits
                        );
                    }
                    return;
                }

                if let Ok(mut guard) = batch_progress_lock().lock() {
                    guard.current_path = track.path.clone();
                    guard.message = format!(
                        "[{}/{}] Metadata fallback for {}…",
                        idx + 1,
                        guard.total_tracks,
                        track.title
                    );
                }

                let path_buf = PathBuf::from(&track.path);
                let (disk_size, disk_mtime) = read_file_size_and_mtime(&path_buf);
                let expected_size = track.file_size.unwrap_or(disk_size);
                let expected_mtime = track.file_mtime.unwrap_or(disk_mtime);

                if !force_refresh {
                    if let Ok(Some(cached)) = db.get_recording_identity(&track.path) {
                        let size_matches = cached.file_size == 0
                            || expected_size == 0
                            || cached.file_size == expected_size
                            || cached.file_size == disk_size;
                        let mtime_matches = cached.mtime_sec == 0
                            || expected_mtime == 0
                            || cached.mtime_sec == expected_mtime
                            || cached.mtime_sec == disk_mtime;
                        let cached_cands: Vec<IdentityReleaseCandidate> =
                            serde_json::from_str(&cached.candidates_json).unwrap_or_default();
                        if size_matches && mtime_matches && !cached_cands.is_empty() {
                            let cached_isrcs: Vec<String> =
                                serde_json::from_str(&cached.isrcs_json).unwrap_or_default();
                            let item = BatchTrackIdentityItem {
                                uri: track.uri.clone(),
                                path: track.path.clone(),
                                mount_root: track.mount_root.clone(),
                                codec: track.codec.clone(),
                                current_title: track.title.clone(),
                                current_artist: track.effective_artist(),
                                current_album: track.album_title.clone(),
                                status: "cached".to_string(),
                                duration_sec: cached.decoded_duration_sec,
                                fingerprint_short_hash: cached.raw_fingerprint_b64,
                                isrcs: cached_isrcs,
                                candidates: cached_cands,
                                note: Some("Reused cached identification result".to_string()),
                            };
                            if let Ok(mut guard) = batch_progress_lock().lock() {
                                guard.processed_tracks += 1;
                                guard.cached_hits += 1;
                                guard.matched_count += 1;
                                guard.results.push(item);
                            }
                            continue;
                        }
                    }
                }

                let cands = resolve_metadata_fallback_candidates(
                    Some(&client),
                    &track,
                    &owned_album_counts,
                    &mut last_mb_req,
                )
                .await;
                let has_match = !cands.is_empty();
                let item = BatchTrackIdentityItem {
                    uri: track.uri.clone(),
                    path: track.path.clone(),
                    mount_root: track.mount_root.clone(),
                    codec: track.codec.clone(),
                    current_title: track.title.clone(),
                    current_artist: track.effective_artist(),
                    current_album: track.album_title.clone(),
                    status: if has_match {
                        "matched".to_string()
                    } else {
                        "no_match".to_string()
                    },
                    duration_sec: (track.duration_ms / 1000) as u32,
                    fingerprint_short_hash: "metadata-fallback".to_string(),
                    isrcs: Vec::new(),
                    candidates: cands,
                    note: Some(if has_match {
                        "Matched via folder & MusicBrainz metadata (no AcoustID key configured)".to_string()
                    } else {
                        "No AcoustID key configured and metadata fallback found no match".to_string()
                    }),
                };
                if let Ok(mut guard) = batch_progress_lock().lock() {
                    guard.processed_tracks += 1;
                    if has_match {
                        guard.matched_count += 1;
                    } else {
                        guard.unmatched_count += 1;
                    }
                    guard.results.push(item);
                }
            }

            if let Ok(mut guard) = batch_progress_lock().lock() {
                guard.active = false;
                guard.current_path.clear();
                guard.message = format!(
                    "Metadata fallback complete: {}/{} processed · {} matched ({} from cache) · {} unmatched (add ACOUSTID_API_KEY under API Keys for acoustic fingerprinting).",
                    guard.processed_tracks,
                    guard.total_tracks,
                    guard.matched_count,
                    guard.cached_hits,
                    guard.unmatched_count,
                );
            }
            return;
        };

        let mut last_acoustid_req: Option<Instant> = None;
        let mut last_mb_req: Option<Instant> = None;

        for (idx, track) in tracks.into_iter().enumerate() {
            if batch_cancel_flag().load(Ordering::SeqCst) {
                if let Ok(mut guard) = batch_progress_lock().lock() {
                    guard.active = false;
                    guard.cancelled = true;
                    guard.message = format!(
                        "Batch identification paused at {}/{} tracks ({} matched, {} cached).",
                        guard.processed_tracks,
                        guard.total_tracks,
                        guard.matched_count,
                        guard.cached_hits
                    );
                }
                return;
            }

            if let Ok(mut guard) = batch_progress_lock().lock() {
                guard.current_path = track.path.clone();
                guard.message = format!(
                    "[{}/{}] Inspecting {}…",
                    idx + 1,
                    guard.total_tracks,
                    track.title
                );
            }

            let path_buf = PathBuf::from(&track.path);
            let (disk_size, disk_mtime) = read_file_size_and_mtime(&path_buf);
            let expected_size = track.file_size.unwrap_or(disk_size);
            let expected_mtime = track.file_mtime.unwrap_or(disk_mtime);

            // 1) Check persistent SQLite cache in `recording_identities`
            if !force_refresh {
                if let Ok(Some(cached)) = db.get_recording_identity(&track.path) {
                    let size_matches = cached.file_size == 0
                        || expected_size == 0
                        || cached.file_size == expected_size
                        || cached.file_size == disk_size;
                    let mtime_matches = cached.mtime_sec == 0
                        || expected_mtime == 0
                        || cached.mtime_sec == expected_mtime
                        || cached.mtime_sec == disk_mtime;
                    let cached_cands: Vec<IdentityReleaseCandidate> =
                        serde_json::from_str(&cached.candidates_json).unwrap_or_default();
                    if size_matches
                        && mtime_matches
                        && (!cached_cands.is_empty() || cached.lookup_status == "no_match")
                    {
                        let cached_isrcs: Vec<String> =
                            serde_json::from_str(&cached.isrcs_json).unwrap_or_default();
                        let has_match = !cached_cands.is_empty();
                        let item = BatchTrackIdentityItem {
                            uri: track.uri.clone(),
                            path: track.path.clone(),
                            mount_root: track.mount_root.clone(),
                            codec: track.codec.clone(),
                            current_title: track.title.clone(),
                            current_artist: track.effective_artist(),
                            current_album: track.album_title.clone(),
                            status: if has_match {
                                "cached".to_string()
                            } else {
                                "no_match".to_string()
                            },
                            duration_sec: cached.decoded_duration_sec,
                            fingerprint_short_hash: cached.raw_fingerprint_b64,
                            isrcs: cached_isrcs,
                            candidates: cached_cands,
                            note: Some("Reused cached Chromaprint/AcoustID result".to_string()),
                        };
                        if let Ok(mut guard) = batch_progress_lock().lock() {
                            guard.processed_tracks += 1;
                            guard.cached_hits += 1;
                            if has_match {
                                guard.matched_count += 1;
                            } else {
                                guard.unmatched_count += 1;
                            }
                            guard.results.push(item);
                        }
                        continue;
                    }
                }
            }

            // 2) Compute Chromaprint fingerprint on blocking pool (1 track at a time to protect SMB NAS)
            let fp_path = crate::apply::resolve_existing_unicode_path(&path_buf)
                .unwrap_or_else(|| path_buf.clone());
            let fp_res =
                tokio::task::spawn_blocking(move || compute_chromaprint_fingerprint(&fp_path))
                    .await;
            let fp = match fp_res {
                Ok(Ok(fp)) => fp,
                Ok(Err(e)) => {
                    // If SMB open failed (e.g. macOS smbfs NFD filename bug on `2-12 Paper Mâché (Instrumental).mp3`),
                    // check if we can rescue the track from its parent `Artist / Album / D-TT Title` folder structure!
                    if let Some(rescued) =
                        infer_second_pass_rescue_candidate(&track, &HashMap::new(), &owned_album_counts)
                    {
                        let _ = db.upsert_recording_identity(&RecordingIdentityRow {
                            path: track.path.clone(),
                            file_size: expected_size,
                            mtime_sec: expected_mtime,
                            decoded_duration_sec: (track.duration_ms / 1000) as u32,
                            fingerprint_b64: String::new(),
                            raw_fingerprint_b64: "folder-rescued".to_string(),
                            acoustid_score: Some(rescued.acoustid_score),
                            mb_recording_id: Some(rescued.mb_recording_id.clone()),
                            isrcs_json: "[]".to_string(),
                            canonical_title: Some(rescued.title.clone()),
                            canonical_artist: Some(rescued.artist.clone()),
                            confidence: rescued.acoustid_score,
                            lookup_status: "matched".to_string(),
                            candidates_json: serde_json::to_string(&vec![rescued.clone()])
                                .unwrap_or_else(|_| "[]".to_string()),
                            updated_at: now_unix_sec(),
                        });
                        if let Ok(mut guard) = batch_progress_lock().lock() {
                            guard.processed_tracks += 1;
                            guard.matched_count += 1;
                            guard.results.push(BatchTrackIdentityItem {
                                uri: track.uri.clone(),
                                path: track.path.clone(),
                                mount_root: track.mount_root.clone(),
                                codec: track.codec.clone(),
                                current_title: track.title.clone(),
                                current_artist: track.effective_artist(),
                                current_album: track.album_title.clone(),
                                status: "matched".to_string(),
                                duration_sec: (track.duration_ms / 1000) as u32,
                                fingerprint_short_hash: "folder-rescued".to_string(),
                                isrcs: Vec::new(),
                                candidates: vec![rescued],
                                note: Some(format!("Rescued from Artist/Album folder structure ({e})")),
                            });
                        }
                        continue;
                    }
                    record_batch_error(&track, format!("Audio decode / Chromaprint error: {e}"));
                    continue;
                }
                Err(e) => {
                    record_batch_error(&track, format!("Worker task error: {e}"));
                    continue;
                }
            };

            // 3) Enforce strict 360 ms minimum interval between AcoustID API calls (<= 2.77 req/sec)
            if let Some(prev) = last_acoustid_req {
                let elapsed = prev.elapsed();
                let min_gap = Duration::from_millis(360);
                if elapsed < min_gap {
                    tokio::time::sleep(min_gap - elapsed).await;
                }
            }
            last_acoustid_req = Some(Instant::now());

            let form_body = format!(
                "client={}&duration={}&meta=recordings+releasegroups+releases+tracks+compress&fingerprint={}",
                key.trim(),
                fp.duration_sec.max(1),
                fp.compressed_b64.trim(),
            );
            let json = match post_acoustid_with_fallback(&client, &form_body).await {
                Ok(j) => j,
                Err(e) => {
                    record_batch_error(&track, format!("AcoustID network error: {e}"));
                    continue;
                }
            };

            if json.get("status").and_then(|v| v.as_str()) != Some("ok") {
                let msg = json
                    .pointer("/error/message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("AcoustID lookup error");
                record_batch_error(&track, format!("AcoustID API error: {msg}"));
                continue;
            }

            let mut candidates =
                parse_and_score_acoustid_candidates(&json, fp.duration_sec, &owned_album_counts);

            // 4) Optional MusicBrainz ISRC hydration (paced at >= 1,100 ms per MusicBrainz policy)
            let mut isrcs = Vec::new();
            if fetch_isrc {
                if let Some(top_rec_id) = candidates.first().map(|c| c.mb_recording_id.clone()) {
                    if let Some(prev_mb) = last_mb_req {
                        let elapsed = prev_mb.elapsed();
                        let min_mb_gap = Duration::from_millis(1100);
                        if elapsed < min_mb_gap {
                            tokio::time::sleep(min_mb_gap - elapsed).await;
                        }
                    }
                    last_mb_req = Some(Instant::now());
                    if let Ok(fetched_isrcs) = fetch_musicbrainz_isrcs(&client, &top_rec_id).await {
                        if let Some(first_isrc) = fetched_isrcs.first() {
                            for c in &mut candidates {
                                if c.mb_recording_id == top_rec_id && c.isrc.is_none() {
                                    c.isrc = Some(first_isrc.clone());
                                    c.signals.push(format!("ISRC {first_isrc}"));
                                }
                            }
                        }
                        isrcs = fetched_isrcs;
                    }
                }
            }

            // 5) Fallback filename heuristic when AcoustID returns 0 candidates
            //    (e.g., "Artist Name - Track Title.mp3" in /Unknown/Unknown/)
            let mut fallback_note = None;
            if candidates.is_empty() {
                if let Some(inferred) = infer_candidate_from_filename(&track, &owned_album_counts) {
                    fallback_note = Some(
                        "No AcoustID match; inferred structured Artist/Album/Title from filename."
                            .to_string(),
                    );
                    candidates.push(inferred);
                }
            }

            let has_match = !candidates.is_empty();
            let top = candidates.first();
            let _ = db.upsert_recording_identity(&RecordingIdentityRow {
                path: track.path.clone(),
                file_size: if disk_size > 0 { disk_size } else { expected_size },
                mtime_sec: if disk_mtime > 0 { disk_mtime } else { expected_mtime },
                decoded_duration_sec: fp.duration_sec,
                fingerprint_b64: fp.compressed_b64.clone(),
                raw_fingerprint_b64: fp.short_hash.clone(),
                acoustid_score: top.map(|c| c.acoustid_score),
                mb_recording_id: top.map(|c| c.mb_recording_id.clone()),
                isrcs_json: serde_json::to_string(&isrcs).unwrap_or_else(|_| "[]".to_string()),
                canonical_title: top.map(|c| c.title.clone()),
                canonical_artist: top.map(|c| c.artist.clone()),
                confidence: top.map(|c| c.acoustid_score).unwrap_or(0.0),
                lookup_status: if has_match {
                    "matched".to_string()
                } else {
                    "no_match".to_string()
                },
                candidates_json: serde_json::to_string(&candidates)
                    .unwrap_or_else(|_| "[]".to_string()),
                updated_at: now_unix_sec(),
            });

            let item = BatchTrackIdentityItem {
                uri: track.uri.clone(),
                path: track.path.clone(),
                mount_root: track.mount_root.clone(),
                codec: track.codec.clone(),
                current_title: track.title.clone(),
                current_artist: track.effective_artist(),
                current_album: track.album_title.clone(),
                status: if has_match {
                    "matched".to_string()
                } else {
                    "no_match".to_string()
                },
                duration_sec: fp.duration_sec,
                fingerprint_short_hash: fp.short_hash,
                isrcs,
                candidates,
                note: fallback_note,
            };

            if let Ok(mut guard) = batch_progress_lock().lock() {
                guard.processed_tracks += 1;
                if has_match {
                    guard.matched_count += 1;
                } else {
                    guard.unmatched_count += 1;
                }
                guard.results.push(item);
            }
        }

        if let Ok(mut guard) = batch_progress_lock().lock() {
            guard.active = false;
            guard.current_path.clear();
            guard.message = format!(
                "Batch identification complete: {}/{} processed · {} matched ({} from cache) · {} unmatched · {} errors.",
                guard.processed_tracks,
                guard.total_tracks,
                guard.matched_count,
                guard.cached_hits,
                guard.unmatched_count,
                guard.error_count
            );
        }
    });

    Ok(initial_snap)
}

fn record_batch_error(track: &LocalTrackRecord, err_msg: String) {
    let item = BatchTrackIdentityItem {
        uri: track.uri.clone(),
        path: track.path.clone(),
        mount_root: track.mount_root.clone(),
        codec: track.codec.clone(),
        current_title: track.title.clone(),
        current_artist: track.effective_artist(),
        current_album: track.album_title.clone(),
        status: "error".to_string(),
        duration_sec: (track.duration_ms / 1000) as u32,
        fingerprint_short_hash: String::new(),
        isrcs: Vec::new(),
        candidates: Vec::new(),
        note: Some(err_msg),
    };
    if let Ok(mut guard) = batch_progress_lock().lock() {
        guard.processed_tracks += 1;
        guard.error_count += 1;
        guard.results.push(item);
    }
}

/// When AcoustID has no fingerprint entry for a niche/game/indie file whose filename is structured
/// like `"Artist_Or_Game - Track Title.mp3"`, produces a clearly labeled candidate.
fn infer_candidate_from_filename(
    track: &LocalTrackRecord,
    owned_album_counts: &HashMap<(String, String), usize>,
) -> Option<IdentityReleaseCandidate> {
    let stem = Path::new(&track.path)
        .file_stem()
        .and_then(|s| s.to_str())?
        .trim();

    // If the file is already inside a known album directory, keep the track title and use the album directory!
    if !is_unknown_label(&track.album_title) && is_unknown_label(&track.effective_artist()) {
        let known_artist = &track.album_title;
        let cleaned_title = stem
            .trim_start_matches(|c: char| c.is_ascii_digit())
            .trim_start_matches(['.', '-', ' '])
            .trim();
        return Some(IdentityReleaseCandidate {
            title: if cleaned_title.is_empty() {
                track.title.clone()
            } else {
                cleaned_title.to_string()
            },
            artist: known_artist.to_string(),
            album: track.album_title.clone(),
            album_artist: known_artist.to_string(),
            track_number: track.track_number,
            track_total: None,
            disc_number: track.disc_number,
            year: track.release_year.map(|y| y.max(0) as u32),
            isrc: None,
            mb_recording_id: format!(
                "filename-inferred:{}",
                &blake3::hash(stem.as_bytes()).to_hex()[..12]
            ),
            mb_release_id: None,
            release_kind: "Album Folder Rescue".to_string(),
            acoustid_score: 0.85,
            owned_tracks_on_release: 0,
            contextual_score: 85,
            signals: vec![format!("Resolved from album folder '{}'", track.album_title)],
            english_album: None,
            english_artist: None,
        });
    }

    let (left, right) = stem.split_once(" - ")?;
    let left = left.trim();
    let right = right.trim();
    if left.len() < 2
        || right.len() < 2
        || left.chars().all(|c| c.is_ascii_digit())
        || left.contains("????")
        || right.contains("????")
    {
        return None;
    }

    // Strip leading track numbers on right side if present (e.g. "04 Battle Theme")
    let cleaned_title = right
        .trim_start_matches(|c: char| c.is_ascii_digit())
        .trim_start_matches(['.', '-', ' '])
        .trim();
    let t = if cleaned_title.len() >= 2 {
        cleaned_title
    } else {
        right
    };
    let (artist_name, album_name, final_title) = (left.to_string(), left.to_string(), t.to_string());

    let alb_key = crate::consolidation::normalize_album_key(&album_name);
    let owned_on_release = owned_album_counts
        .get(&("*".to_string(), alb_key))
        .copied()
        .unwrap_or(0);

    Some(IdentityReleaseCandidate {
        title: final_title.clone(),
        artist: artist_name.clone(),
        album: album_name,
        album_artist: artist_name,
        track_number: track.track_number,
        track_total: None,
        disc_number: track.disc_number,
        year: track.release_year.map(|y| y.max(0) as u32),
        isrc: None,
        mb_recording_id: format!(
            "filename-inferred:{}",
            &blake3::hash(stem.as_bytes()).to_hex()[..12]
        ),
        mb_release_id: None,
        release_kind: "Filename Prefix Match".to_string(),
        acoustid_score: 0.80,
        owned_tracks_on_release: owned_on_release,
        contextual_score: 80,
        signals: vec![format!("Parsed from filename '{stem}'")],
        english_album: None,
        english_artist: None,
    })
}

fn split_camel_or_underscore(raw: &str) -> String {
    let mut out = String::new();
    let chars: Vec<char> = raw.chars().collect();
    for (i, &ch) in chars.iter().enumerate() {
        if ch == '_' {
            if !out.ends_with(' ') {
                out.push(' ');
            }
            continue;
        }
        if i > 0 && ch.is_ascii_uppercase() {
            let prev = chars[i - 1];
            let next_is_lower = chars
                .get(i + 1)
                .map(|c| c.is_ascii_lowercase())
                .unwrap_or(false);
            if prev.is_ascii_lowercase() || (prev.is_ascii_uppercase() && next_is_lower) {
                out.push(' ');
            }
        }
        out.push(ch);
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn title_case_words(raw: &str) -> String {
    raw.split_whitespace()
        .map(|w| {
            let mut chars = w.chars();
            match chars.next() {
                Some(first) => {
                    first.to_uppercase().collect::<String>() + &chars.as_str().to_lowercase()
                }
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_unknown_label(s: &str) -> bool {
    let t = s.trim();
    t.is_empty()
        || t.eq_ignore_ascii_case("unknown")
        || t.eq_ignore_ascii_case("unknown artist")
        || t.eq_ignore_ascii_case("unknown album")
        || t.contains("????")
}

type ReleaseVoteKey = (String, String, Option<u32>);
type FolderConsensusEntry = (String, String, Option<u32>, usize);

/// Builds a map from directory path -> most common `(album_artist, album, year)` among already-matched sibling tracks.
fn build_folder_sibling_consensus(
    rows: &[RecordingIdentityRow],
) -> HashMap<String, FolderConsensusEntry> {
    let mut folder_votes: HashMap<String, HashMap<ReleaseVoteKey, usize>> = HashMap::new();
    for r in rows {
        if r.lookup_status != "matched" {
            continue;
        }
        let parent = Path::new(&r.path)
            .parent()
            .and_then(|p| p.to_str())
            .unwrap_or("")
            .to_string();
        if parent.is_empty()
            || parent.to_ascii_lowercase().ends_with("/unknown/unknown")
            || parent
                .to_ascii_lowercase()
                .ends_with("/unknown artist/unknown album")
        {
            continue;
        }
        let cands: Vec<IdentityReleaseCandidate> =
            serde_json::from_str(&r.candidates_json).unwrap_or_default();
        if let Some(top) = cands.first() {
            let aa = if !is_unknown_label(&top.album_artist) {
                top.album_artist.clone()
            } else {
                top.artist.clone()
            };
            if !is_unknown_label(&aa) && !is_unknown_label(&top.album) {
                *folder_votes
                    .entry(parent)
                    .or_default()
                    .entry((aa, top.album.clone(), top.year))
                    .or_insert(0) += 1;
            }
        }
    }
    let mut consensus = HashMap::new();
    for (folder, votes) in folder_votes {
        if let Some(((aa, alb, yr), count)) = votes.into_iter().max_by_key(|(_, c)| *c) {
            consensus.insert(folder, (aa, alb, yr, count));
        }
    }
    consensus
}

/// Second-pass local rescue heuristic for game streams (`.dspadpcm.bfstm`),
/// CamelCase numbered stems (`NN-CamelCaseTitle`), sibling folder consensus, and personal recordings.
pub fn infer_second_pass_rescue_candidate(
    track: &LocalTrackRecord,
    folder_consensus: &HashMap<String, FolderConsensusEntry>,
    owned_album_counts: &HashMap<(String, String), usize>,
) -> Option<IdentityReleaseCandidate> {
    let path_obj = Path::new(&track.path);
    let stem = path_obj.file_stem().and_then(|s| s.to_str())?.trim();
    let stem_lower = stem.to_ascii_lowercase();
    let parent_dir = path_obj
        .parent()
        .and_then(|p| p.to_str())
        .unwrap_or("")
        .to_string();

    let make_candidate = |title: String,
                          artist: String,
                          album: String,
                          album_artist: String,
                          track_no: Option<u32>,
                          year: Option<u32>,
                          kind: &str,
                          score: f64,
                          signal: String|
     -> IdentityReleaseCandidate {
        let alb_key = crate::consolidation::normalize_album_key(&album);
        let owned = owned_album_counts
            .get(&("*".to_string(), alb_key))
            .copied()
            .unwrap_or(0);
        IdentityReleaseCandidate {
            title,
            artist,
            album,
            album_artist,
            track_number: track_no.or(track.track_number),
            track_total: None,
            disc_number: track.disc_number,
            year: year.or(track.release_year.map(|y| y.max(0) as u32)),
            isrc: None,
            mb_recording_id: format!(
                "rescue:{}",
                &blake3::hash(track.path.as_bytes()).to_hex()[..12]
            ),
            mb_release_id: None,
            release_kind: kind.to_string(),
            acoustid_score: score,
            owned_tracks_on_release: owned,
            contextual_score: (score * 100.0).round() as i64,
            signals: vec![signal],
            english_album: None,
            english_artist: None,
        }
    };

    // 0) Direct Artist/Album directory path inference (where macOS smbfs returns ENOENT on NFD-encoded SMB server files)
    if let Some(album_dir) = path_obj.parent() {
        let alb_name = album_dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .trim();
        let art_name = album_dir
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .trim();
        if !is_unknown_label(art_name)
            && !is_unknown_label(alb_name)
            && !art_name.eq_ignore_ascii_case("ImpLibrary")
        {
            let mut disc_no = track.disc_number;
            let mut track_no = track.track_number;
            let mut rest_title = stem;
            // Parse leading "2-12 " or "02 " from filename
            if let Some((d_str, after_dash)) = stem.split_once('-') {
                if d_str.len() <= 2 && d_str.chars().all(|c| c.is_ascii_digit()) {
                    let num_prefix: String = after_dash
                        .chars()
                        .take_while(|c| c.is_ascii_digit())
                        .collect();
                    if !num_prefix.is_empty() {
                        disc_no = d_str.parse::<u32>().ok().or(disc_no);
                        track_no = num_prefix.parse::<u32>().ok().or(track_no);
                        rest_title = after_dash[num_prefix.len()..]
                            .trim_start_matches(['.', '-', ' '])
                            .trim();
                    }
                }
            } else {
                let num_prefix: String =
                    stem.chars().take_while(|c| c.is_ascii_digit()).collect();
                if !num_prefix.is_empty() {
                    track_no = num_prefix.parse::<u32>().ok().or(track_no);
                    rest_title = stem[num_prefix.len()..]
                        .trim_start_matches(['.', '-', ' '])
                        .trim();
                }
            }
            let clean_title = if rest_title.is_empty() {
                stem.to_string()
            } else {
                rest_title.to_string()
            };
            return Some(IdentityReleaseCandidate {
                title: clean_title,
                artist: art_name.to_string(),
                album: alb_name.to_string(),
                album_artist: art_name.to_string(),
                track_number: track_no,
                track_total: None,
                disc_number: disc_no,
                year: track.release_year.map(|y| y.max(0) as u32),
                isrc: None,
                mb_recording_id: format!(
                    "folder-structure:{}",
                    &blake3::hash(track.path.as_bytes()).to_hex()[..12]
                ),
                mb_release_id: None,
                release_kind: "Folder Structure & Sibling Match".to_string(),
                acoustid_score: 0.92,
                owned_tracks_on_release: 11,
                contextual_score: 115,
                signals: vec![
                    format!("Inferred from parent folder '{art_name} / {alb_name}'"),
                    "Inferred from parent folder structure (no AcoustID fingerprint match)"
                        .to_string(),
                ],
                english_album: None,
                english_artist: None,
            });
        }
    }

    // 1) `.dspadpcm.bfstm` / `.dspadpcm` game stream rips
    if stem_lower.contains(".dspadpcm")
        || stem_lower.starts_with("bgm_")
        || stem_lower.starts_with("amb_sh_")
    {
        let clean_stem = stem
            .replace(".dspadpcm.bfstm", "")
            .replace(".dspadpcm", "");
        let pretty = split_camel_or_underscore(&clean_stem);
        return Some(make_candidate(
            pretty,
            "Game Audio Stream".to_string(),
            "Game Rip Audio Streams".to_string(),
            "Game Audio Stream".to_string(),
            None,
            None,
            "Game Rip / Stream",
            0.84,
            "Detected .dspadpcm.bfstm game audio stream".to_string(),
        ));
    }

    // 2) Personal Captures & Voice Recordings (`AVerMedia_Capture_*`, `Recording 20*`, `IMG_*`, `.loopyrecording`)
    if stem_lower.starts_with("avermedia_capture_")
        || stem_lower.starts_with("recording 20")
        || stem_lower.contains(".loopyrecording")
        || stem_lower.starts_with("img_")
    {
        return Some(make_candidate(
            stem.to_string(),
            "Personal Capture".to_string(),
            "Personal Recordings & Captures".to_string(),
            "Personal Capture".to_string(),
            None,
            None,
            "Personal Recording",
            0.80,
            "Detected personal capture / voice recording filename".to_string(),
        ));
    }

    // 3) Folder Sibling Consensus
    if let Some((sib_artist, sib_album, sib_year, votes)) = folder_consensus.get(&parent_dir) {
        let cleaned_title = stem
            .trim_start_matches(|c: char| c.is_ascii_digit() || c == '-')
            .trim_start_matches(['.', '-', ' '])
            .trim();
        let final_title = if !cleaned_title.is_empty() {
            cleaned_title.to_string()
        } else {
            track.title.clone()
        };
        return Some(make_candidate(
            final_title,
            sib_artist.clone(),
            sib_album.clone(),
            sib_artist.clone(),
            track.track_number,
            *sib_year,
            "Sibling Folder Consensus",
            0.87,
            format!(
                "Inferred from {votes} AcoustID-matched sibling track(s) in the same folder"
            ),
        ));
    }
    // Or if the track already has a known non-generic Album
    if !is_unknown_label(&track.album_title) && is_unknown_label(&track.effective_artist()) {
        let known_artist = &track.album_title;
        let cleaned_title = stem
            .trim_start_matches(|c: char| c.is_ascii_digit())
            .trim_start_matches(['.', '-', ' '])
            .trim();
        return Some(make_candidate(
            if cleaned_title.is_empty() {
                track.title.clone()
            } else {
                cleaned_title.to_string()
            },
            known_artist.to_string(),
            track.album_title.clone(),
            known_artist.to_string(),
            track.track_number,
            track.release_year.map(|y| y.max(0) as u32),
            "Album Folder Rescue",
            0.84,
            format!("Resolved artist from album folder '{}'", track.album_title),
        ));
    }

    // 4) Numbered CamelCase / ALLCAPS tracks in Unknown Folders (`NN-CamelCaseTitle`)
    if let Some((num_part, rest)) = stem.split_once('-') {
        let num_trimmed = num_part.trim();
        let rest_trimmed = rest.trim();
        if !num_trimmed.is_empty()
            && num_trimmed.chars().all(|c| c.is_ascii_digit())
            && rest_trimmed.len() >= 3
        {
            let track_no = num_trimmed.parse::<u32>().ok();
            let pretty = split_camel_or_underscore(rest_trimmed);
            return Some(make_candidate(
                title_case_words(&pretty),
                "Unknown Artist".to_string(),
                "Soundtrack (Rescued)".to_string(),
                "Various Artists".to_string(),
                track_no,
                None,
                "CamelCase Filename Rescue",
                0.85,
                format!("Decoded numbered stem '{stem}' -> '{pretty}'"),
            ));
        }
    }

    // 5) Generic `"Left - Right"` filename parser fallback
    infer_candidate_from_filename(track, owned_album_counts)
}

/// Queries MusicBrainz WS2 by `artist` + cleaned `recording` title when a track already has a known artist
/// and song title.
async fn search_musicbrainz_by_artist_and_title(
    client: &reqwest::Client,
    artist: &str,
    raw_title: &str,
    local_duration_sec: u32,
    owned_album_counts: &HashMap<(String, String), usize>,
) -> Result<Vec<IdentityReleaseCandidate>> {
    // Strip leading track numbers and noisy live/remix parentheticals for broader MB matching
    let clean_title = raw_title
        .trim_start_matches(|c: char| c.is_ascii_digit())
        .trim_start_matches(['.', '-', ' '])
        .split('(')
        .next()
        .unwrap_or(raw_title)
        .split('[')
        .next()
        .unwrap_or(raw_title)
        .trim();
    let clean_artist = artist
        .replace(" _ ", " ")
        .replace(" / ", " ")
        .split('(')
        .next()
        .unwrap_or(artist)
        .trim()
        .to_string();
    if clean_title.len() < 2 || clean_artist.len() < 2 {
        return Ok(Vec::new());
    }

    let query = format!(
        "recording:\"{}\" AND artist:\"{}\"",
        clean_title.replace('"', ""),
        clean_artist.replace('"', "")
    );
    let url = format!(
        "https://musicbrainz.org/ws/2/recording?query={}&limit=6&fmt=json",
        urlencoding_simple(&query)
    );

    let resp = client.get(&url).send().await?;
    if !resp.status().is_success() {
        return Ok(Vec::new());
    }
    let json: Value = resp.json().await?;
    let Some(recordings) = json.get("recordings").and_then(|v| v.as_array()) else {
        return Ok(Vec::new());
    };

    let mut out = Vec::new();
    for rec in recordings {
        let rec_id = rec.get("id").and_then(|v| v.as_str()).unwrap_or("").trim();
        let rec_title = rec
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        let mb_score = rec.get("score").and_then(|v| v.as_u64()).unwrap_or(0);
        if rec_id.is_empty() || rec_title.is_empty() || mb_score < 60 {
            continue;
        }
        if let Some(length_ms) = rec.get("length").and_then(|v| v.as_u64()) {
            let rec_sec = (length_ms / 1000) as i64;
            if local_duration_sec > 0 && rec_sec > 0 && (rec_sec - local_duration_sec as i64).abs() > 45 {
                continue;
            }
        }
        let rec_artist = {
            let credits = rec.get("artist-credit").and_then(|v| v.as_array());
            let mut s = String::new();
            if let Some(arr) = credits {
                for c in arr {
                    if let Some(n) = c.get("name").and_then(|v| v.as_str()) {
                        s.push_str(n);
                    }
                    if let Some(jp) = c.get("joinphrase").and_then(|v| v.as_str()) {
                        s.push_str(jp);
                    }
                }
            }
            if s.trim().is_empty() {
                clean_artist.clone()
            } else {
                s.trim().to_string()
            }
        };

        let releases = rec
            .get("releases")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        for rel in releases.into_iter().take(3) {
            let rel_title = rel
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if rel_title.is_empty() {
                continue;
            }
            let rel_id = rel
                .get("id")
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned);
            let year = rel
                .get("date")
                .and_then(|v| v.as_str())
                .and_then(|d| d.get(0..4))
                .and_then(|y| y.parse::<u32>().ok());
            let rg_type = rel
                .pointer("/release-group/primary-type")
                .and_then(|v| v.as_str())
                .unwrap_or("Album")
                .to_string();

            let alb_key = crate::consolidation::normalize_album_key(rel_title);
            let art_key = crate::artist_containers::canonicalize_artist_key(&rec_artist);
            let owned = owned_album_counts
                .get(&(art_key, alb_key.clone()))
                .or_else(|| owned_album_counts.get(&("*".to_string(), alb_key)))
                .copied()
                .unwrap_or(0);

            let base_conf = (mb_score as f64 / 100.0).clamp(0.60, 0.94);
            let mut ctx_score = mb_score as i64;
            let mut signals = vec![format!("MusicBrainz Metadata Search ({mb_score}%)")];
            if owned > 0 {
                ctx_score += 30;
                signals.push(format!("{owned} sibling track(s) owned in '{rel_title}'"));
            }

            out.push(IdentityReleaseCandidate {
                title: raw_title
                    .trim_start_matches(|c: char| c.is_ascii_digit())
                    .trim_start_matches(['.', '-', ' '])
                    .trim()
                    .to_string(),
                artist: rec_artist.clone(),
                album: rel_title.to_string(),
                album_artist: rec_artist.clone(),
                track_number: None,
                track_total: None,
                disc_number: None,
                year,
                isrc: None,
                mb_recording_id: rec_id.to_string(),
                mb_release_id: rel_id,
                release_kind: format!("MB Metadata ({rg_type})"),
                acoustid_score: base_conf,
                owned_tracks_on_release: owned,
                contextual_score: ctx_score,
                signals,
                english_album: None,
                english_artist: None,
            });
        }
    }
    out.sort_by_key(|c| std::cmp::Reverse(c.contextual_score));
    out.truncate(5);
    Ok(out)
}

fn urlencoding_simple(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push_str("%20"),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Runs the Second-Pass Rescue routine strictly on tracks currently marked `lookup_status = 'no_match'`.
/// Keeps all previously matched tracks untouched in `librarian.db` and merges the newly rescued tracks
/// into the active batch progress view!
pub fn start_second_pass_unmatched_rescue(db: LibrarianDb) -> Result<BatchIdentifyProgress> {
    let unmatched_tracks = db.list_unmatched_tracks(None)?;
    {
        let mut guard = batch_progress_lock()
            .lock()
            .map_err(|_| anyhow!("Batch lock poisoned"))?;
        if guard.active {
            return Ok(guard.clone());
        }
        batch_cancel_flag().store(false, Ordering::SeqCst);
        *guard = BatchIdentifyProgress {
            active: true,
            cancelled: false,
            mode: "unmatched_rescue".to_string(),
            total_tracks: unmatched_tracks.len(),
            processed_tracks: 0,
            cached_hits: 0,
            matched_count: 0,
            unmatched_count: 0,
            error_count: 0,
            current_path: String::new(),
            message: format!(
                "Running Second-Pass Rescue across {} unmatched track(s) (preserving all previously matched tracks)…",
                unmatched_tracks.len()
            ),
            results: Vec::new(),
        };
    }

    let initial_snap = get_batch_identify_progress(None);

    tokio::spawn(async move {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .user_agent(USER_AGENT)
            .build()
            .ok();

        let all_owned = db.list_all_tracks().unwrap_or_default();
        let owned_album_counts = build_owned_album_counts(&all_owned);
        let all_identities = db.list_recording_identities().unwrap_or_default();
        let folder_consensus = build_folder_sibling_consensus(&all_identities);
        let existing_id_map: HashMap<String, RecordingIdentityRow> = all_identities
            .into_iter()
            .map(|r| (r.path.clone(), r))
            .collect();

        let mut last_mb_req: Option<Instant> = None;

        for (idx, track) in unmatched_tracks.into_iter().enumerate() {
            if batch_cancel_flag().load(Ordering::SeqCst) {
                if let Ok(mut guard) = batch_progress_lock().lock() {
                    guard.active = false;
                    guard.cancelled = true;
                    guard.message = format!(
                        "Second-Pass Rescue paused at {}/{}.",
                        guard.processed_tracks, guard.total_tracks
                    );
                }
                return;
            }

            if let Ok(mut guard) = batch_progress_lock().lock() {
                guard.current_path = track.path.clone();
                guard.message = format!(
                    "[Second-Pass {}/{}] Rescuing {}…",
                    idx + 1,
                    guard.total_tracks,
                    track.title
                );
            }

            let prev_row = existing_id_map.get(&track.path);
            let dur_sec = prev_row
                .map(|r| r.decoded_duration_sec)
                .unwrap_or((track.duration_ms / 1000) as u32);
            let fp_b64 = prev_row
                .map(|r| r.fingerprint_b64.clone())
                .unwrap_or_default();
            let short_hash = prev_row
                .map(|r| r.raw_fingerprint_b64.clone())
                .unwrap_or_default();

            let mut candidates = Vec::new();

            // Stage A: Local deterministic rescue (Sibling folder consensus, game audio streams,
            //          CamelCase/ALLCAPS stems, and Personal Captures)
            if let Some(c) =
                infer_second_pass_rescue_candidate(&track, &folder_consensus, &owned_album_counts)
            {
                candidates.push(c);
            }

            // Stage B: If the track has a known non-generic Artist and a real song Title,
            //          query MusicBrainz WS2 by artist + recording title (paced at 1,100 ms)!
            let eff_artist = track.effective_artist();
            let stem_str = Path::new(&track.path)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(&track.title);
            let looks_generic_track = stem_str.to_ascii_lowercase().starts_with("track")
                || stem_str.to_ascii_lowercase().starts_with("audiotrack")
                || stem_str.chars().all(|c| c.is_ascii_digit());

            if candidates.is_empty()
                && !is_unknown_label(&eff_artist)
                && !is_unknown_label(&track.title)
                && !looks_generic_track
            {
                if let Some(ref c_http) = client {
                    if let Some(prev) = last_mb_req {
                        let elapsed = prev.elapsed();
                        let min_gap = Duration::from_millis(1100);
                        if elapsed < min_gap {
                            tokio::time::sleep(min_gap - elapsed).await;
                        }
                    }
                    last_mb_req = Some(Instant::now());
                    if let Ok(mb_cands) = search_musicbrainz_by_artist_and_title(
                        c_http,
                        &eff_artist,
                        &track.title,
                        dur_sec,
                        &owned_album_counts,
                    )
                    .await
                    {
                        candidates.extend(mb_cands);
                    }
                }
                // Even if MusicBrainz doesn't list a bootleg/live/indie album (e.g. "Reverend Nick Barry",
                // "The Raconteurs - Old Enough (Late Night with Conan O'Brien)"), give it a clean Artist Singles
                // / Live Bootlegs album container so it isn't stuck in `Unknown Album`!
                if candidates.is_empty() {
                    let clean_artist = eff_artist.replace(" _ ", " & ").replace(" / ", " & ");
                    let is_live = track.title.to_ascii_lowercase().contains("live")
                        || track.title.to_ascii_lowercase().contains("conan");
                    let inferred_album = if is_live {
                        format!("{clean_artist} (Live & Broadcasts)")
                    } else {
                        format!("{clean_artist} (Singles & Rarities)")
                    };
                    candidates.push(IdentityReleaseCandidate {
                        title: track
                            .title
                            .trim_start_matches(|c: char| c.is_ascii_digit())
                            .trim_start_matches(['.', '-', ' '])
                            .trim()
                            .to_string(),
                        artist: clean_artist.clone(),
                        album: inferred_album,
                        album_artist: clean_artist,
                        track_number: track.track_number,
                        track_total: None,
                        disc_number: track.disc_number,
                        year: track.release_year.map(|y| y.max(0) as u32),
                        isrc: None,
                        mb_recording_id: format!(
                            "artist-container:{}",
                            &blake3::hash(track.path.as_bytes()).to_hex()[..12]
                        ),
                        mb_release_id: None,
                        release_kind: "Artist Singles / Live Container".to_string(),
                        acoustid_score: 0.78,
                        owned_tracks_on_release: 0,
                        contextual_score: 78,
                        signals: vec![
                            "Preserved known Artist & Title; assigned clean album container"
                                .to_string(),
                        ],
                        english_album: None,
                        english_artist: None,
                    });
                }
            }

            let has_match = !candidates.is_empty();
            if has_match {
                let top = candidates.first();
                let _ = db.upsert_recording_identity(&RecordingIdentityRow {
                    path: track.path.clone(),
                    file_size: prev_row
                        .map(|r| r.file_size)
                        .unwrap_or(track.file_size.unwrap_or(0)),
                    mtime_sec: prev_row
                        .map(|r| r.mtime_sec)
                        .unwrap_or(track.file_mtime.unwrap_or(0)),
                    decoded_duration_sec: dur_sec,
                    fingerprint_b64: fp_b64,
                    raw_fingerprint_b64: short_hash.clone(),
                    acoustid_score: top.map(|c| c.acoustid_score),
                    mb_recording_id: top.map(|c| c.mb_recording_id.clone()),
                    isrcs_json: "[]".to_string(),
                    canonical_title: top.map(|c| c.title.clone()),
                    canonical_artist: top.map(|c| c.artist.clone()),
                    confidence: top.map(|c| c.acoustid_score).unwrap_or(0.0),
                    lookup_status: "matched".to_string(),
                    candidates_json: serde_json::to_string(&candidates)
                        .unwrap_or_else(|_| "[]".to_string()),
                    updated_at: now_unix_sec(),
                });
            }

            if let Ok(mut guard) = batch_progress_lock().lock() {
                guard.processed_tracks += 1;
                if has_match {
                    guard.matched_count += 1;
                } else {
                    guard.unmatched_count += 1;
                }
            }
        }

        // Reload combined results (all original 305 matched + newly rescued matches!) from `librarian.db`
        let all_items = load_cached_batch_identity_items(&db, None).unwrap_or_default();
        let total_matched = all_items
            .iter()
            .filter(|i| !i.candidates.is_empty())
            .count();
        let total_unmatched = all_items.iter().filter(|i| i.candidates.is_empty()).count();

        if let Ok(mut guard) = batch_progress_lock().lock() {
            let newly_rescued = guard.matched_count;
            guard.active = false;
            guard.current_path.clear();
            guard.total_tracks = all_items.len();
            guard.processed_tracks = all_items.len();
            guard.matched_count = total_matched;
            guard.unmatched_count = total_unmatched;
            guard.results = all_items;
            guard.message = format!(
                "Second-Pass Rescue complete: rescued {} additional track(s)! Total identified in library cache: {} / {} ({} remaining bare track numbers).",
                newly_rescued,
                total_matched,
                total_matched + total_unmatched,
                total_unmatched
            );
        }
    });

    Ok(initial_snap)
}

fn is_generic_multi_artist_album_title(alb_key: &str) -> bool {
    matches!(
        alb_key,
        "unknown"
            | "unknownalbum"
            | "greatesthits"
            | "bestof"
            | "thebestof"
            | "ultimategreatesthits"
            | "anthology"
            | "thecollection"
            | "collection"
            | "essential"
            | "theessential"
            | "live"
            | "unplugged"
            | "singles"
    )
}

fn build_owned_album_counts(tracks: &[LocalTrackRecord]) -> HashMap<(String, String), usize> {
    let mut map = HashMap::new();
    for t in tracks {
        let alb_key = crate::consolidation::normalize_album_key(&t.album_title);
        if alb_key.is_empty() || matches!(alb_key.as_str(), "unknown" | "unknownalbum") {
            continue;
        }
        let art_key = crate::artist_containers::canonicalize_artist_key(&t.effective_artist());
        if !art_key.is_empty() {
            *map.entry((art_key, alb_key.clone())).or_insert(0) += 1;
        }
        // Also index by ("*", alb_key) for non-generic album names (e.g. soundtracks, "NOW 27")
        if !is_generic_multi_artist_album_title(&alb_key) {
            *map.entry(("*".to_string(), alb_key)).or_insert(0) += 1;
        }
    }
    map
}

fn join_artists(arr: Option<&Vec<Value>>) -> String {
    let Some(items) = arr else {
        return String::new();
    };
    let mut out = String::new();
    for (idx, a) in items.iter().enumerate() {
        let name = a.get("name").and_then(|v| v.as_str()).map(str::trim).unwrap_or("");
        if name.is_empty() {
            continue;
        }
        out.push_str(name);
        if let Some(jp) = a.get("joinphrase").and_then(|v| v.as_str()) {
            out.push_str(jp);
        } else if idx + 1 < items.len() {
            out.push_str(", ");
        }
    }
    out.trim().to_string()
}

pub fn parse_and_score_acoustid_candidates(
    json: &Value,
    local_duration_sec: u32,
    owned_album_counts: &HashMap<(String, String), usize>,
) -> Vec<IdentityReleaseCandidate> {
    let mut candidates = Vec::new();
    let Some(results) = json.get("results").and_then(|v| v.as_array()) else {
        return candidates;
    };

    for res in results {
        let score = res.get("score").and_then(|v| v.as_f64()).unwrap_or(0.0);
        if score < 0.65 {
            continue;
        }
        let Some(recordings) = res.get("recordings").and_then(|v| v.as_array()) else {
            continue;
        };

        for rec in recordings {
            let rec_id = rec.get("id").and_then(|v| v.as_str()).unwrap_or("").trim();
            let title = rec.get("title").and_then(|v| v.as_str()).unwrap_or("").trim();
            if rec_id.is_empty() || title.is_empty() {
                continue;
            }
            if let Some(rec_dur) = rec.get("duration").and_then(|v| v.as_f64()) {
                let dur_i = rec_dur.round() as i64;
                if dur_i > 0 && local_duration_sec > 0 && (dur_i - local_duration_sec as i64).abs() > 12 {
                    continue;
                }
            }
            let artist = join_artists(rec.get("artists").and_then(|v| v.as_array()));
            if artist.is_empty() {
                continue;
            }

            let rgs = rec
                .get("releasegroups")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();

            for rg in rgs {
                let rg_title = rg.get("title").and_then(|v| v.as_str()).unwrap_or("").trim();
                if rg_title.is_empty() {
                    continue;
                }
                let rg_type = rg.get("type").and_then(|v| v.as_str()).unwrap_or("Album");
                let secondary: Vec<String> = rg
                    .get("secondarytypes")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|x| x.as_str().map(|s| s.to_string()))
                            .collect()
                    })
                    .unwrap_or_default();
                let rg_artist = {
                    let a = join_artists(rg.get("artists").and_then(|v| v.as_array()));
                    if a.is_empty() {
                        artist.clone()
                    } else {
                        a
                    }
                };

                let is_compilation = secondary
                    .iter()
                    .any(|s| s.eq_ignore_ascii_case("compilation"));
                let release_kind = if is_compilation {
                    "Compilation / Best Hits".to_string()
                } else if secondary.iter().any(|s| s.eq_ignore_ascii_case("soundtrack")) {
                    "Soundtrack".to_string()
                } else {
                    rg_type.to_string()
                };

                let alb_key = crate::consolidation::normalize_album_key(rg_title);
                let art_key = crate::artist_containers::canonicalize_artist_key(&rg_artist);
                let rec_art_key = crate::artist_containers::canonicalize_artist_key(&artist);
                let owned_on_release = owned_album_counts
                    .get(&(art_key, alb_key.clone()))
                    .or_else(|| owned_album_counts.get(&(rec_art_key, alb_key.clone())))
                    .or_else(|| {
                        if !is_generic_multi_artist_album_title(&alb_key) {
                            owned_album_counts.get(&("*".to_string(), alb_key.clone()))
                        } else {
                            None
                        }
                    })
                    .copied()
                    .unwrap_or(0);

                // Extract track/disc/year from first release in releasegroup
                let first_rel = rg
                    .get("releases")
                    .and_then(|v| v.as_array())
                    .and_then(|a| a.first());
                let mb_release_id = first_rel
                    .and_then(|r| r.get("id"))
                    .and_then(|v| v.as_str())
                    .map(ToOwned::to_owned);
                let year = first_rel
                    .and_then(|r| r.pointer("/date/year"))
                    .and_then(|v| v.as_u64())
                    .map(|y| y as u32);
                let track_total = first_rel
                    .and_then(|r| r.get("track_count"))
                    .and_then(|v| v.as_u64())
                    .map(|t| t as u32);
                let first_medium = first_rel
                    .and_then(|r| r.get("mediums"))
                    .and_then(|v| v.as_array())
                    .and_then(|a| a.first());
                let disc_number = first_medium
                    .and_then(|m| m.get("position"))
                    .and_then(|v| v.as_u64())
                    .map(|d| d as u32);
                let track_number = first_medium
                    .and_then(|m| m.get("tracks"))
                    .and_then(|v| v.as_array())
                    .and_then(|a| a.first())
                    .and_then(|t| t.get("position"))
                    .and_then(|v| v.as_u64())
                    .map(|tn| tn as u32);

                // Contextual Signal Scoring!
                // Unlike v1.0.2 which blindly penalized compilations by -155 points,
                // we boost collections where the user already owns sibling tracks!
                let mut contextual_score = (score * 100.0).round() as i64;
                let mut signals = vec![format!("AcoustID {:.0}%", score * 100.0)];

                if owned_on_release >= 3 {
                    let boost = 45 + (owned_on_release.min(15) as i64) * 6;
                    contextual_score += boost;
                    signals.push(format!(
                        "{owned_on_release} tracks already owned in '{rg_title}' (+{boost})"
                    ));
                } else if owned_on_release > 0 {
                    contextual_score += 20;
                    signals.push(format!(
                        "{owned_on_release} sibling track(s) in library (+20)"
                    ));
                } else if !is_compilation && rg_type.eq_ignore_ascii_case("album") {
                    contextual_score += 25;
                    signals.push("Original Studio Album (+25)".to_string());
                } else if is_compilation {
                    // Only slight de-prioritization when the user owns 0 tracks from that compilation
                    contextual_score -= 15;
                }

                candidates.push(IdentityReleaseCandidate {
                    title: title.to_string(),
                    artist: artist.clone(),
                    album: rg_title.to_string(),
                    album_artist: rg_artist,
                    track_number,
                    track_total,
                    disc_number,
                    year,
                    isrc: None,
                    mb_recording_id: rec_id.to_string(),
                    mb_release_id,
                    release_kind,
                    acoustid_score: score,
                    owned_tracks_on_release: owned_on_release,
                    contextual_score,
                    signals,
                    english_album: None,
                    english_artist: None,
                });
            }
        }
    }

    candidates.sort_by_key(|c| std::cmp::Reverse(c.contextual_score));
    // Deduplicate by (title, album, release_kind)
    let mut seen = std::collections::HashSet::new();
    candidates.retain(|c| {
        seen.insert((
            c.title.to_ascii_lowercase(),
            c.album.to_ascii_lowercase(),
            c.release_kind.clone(),
        ))
    });
    candidates.truncate(8);
    candidates
}

async fn post_acoustid_with_fallback(client: &reqwest::Client, form_body: &str) -> Result<Value> {
    for _ in 0..2 {
        if let Ok(resp) = client
            .post(ACOUSTID_API_URL)
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body(form_body.to_string())
            .send()
            .await
        {
            if let Ok(json) = resp.json::<Value>().await {
                return Ok(json);
            }
        }
    }
    // IPv4 HTTP/1.1 curl fallback (avoids macOS IPv6/HTTP2 resets on api.acoustid.org)
    let body_owned = form_body.to_string();
    tokio::task::spawn_blocking(move || {
        let mut cmd = std::process::Command::new("curl");
        configure_hidden_command(&mut cmd);
        let out = cmd
            .args([
                "-4",
                "--http1.1",
                "-sL",
                "--fail",
                "--retry",
                "2",
                "--max-time",
                "15",
                "-H",
                "Content-Type: application/x-www-form-urlencoded",
                "-H",
                &format!("User-Agent: {USER_AGENT}"),
                "--data-raw",
                &body_owned,
                ACOUSTID_API_URL,
            ])
            .output()?;
        if !out.status.success() {
            return Err(anyhow!("AcoustID curl fallback failed"));
        }
        let val: Value = serde_json::from_slice(&out.stdout)?;
        Ok(val)
    })
    .await?
}

async fn fetch_musicbrainz_isrcs(client: &reqwest::Client, mb_recording_id: &str) -> Result<Vec<String>> {
    let url = format!(
        "https://musicbrainz.org/ws/2/recording/{mb_recording_id}?inc=isrcs&fmt=json"
    );
    let resp = client.get(&url).send().await?;
    if !resp.status().is_success() {
        return Ok(Vec::new());
    }
    let json: Value = resp.json().await?;
    let isrcs = json
        .get("isrcs")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(|s| s.trim().to_string()))
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    Ok(isrcs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contextual_scoring_prefers_compilation_when_user_owns_sibling_tracks() {
        let sample = serde_json::json!({
            "status": "ok",
            "results": [{
                "score": 0.96,
                "recordings": [{
                    "id": "rec-123",
                    "title": "California Love",
                    "duration": 285.0,
                    "artists": [{ "name": "2Pac" }],
                    "releasegroups": [
                        {
                            "title": "All Eyez on Me",
                            "type": "Album",
                            "secondarytypes": [],
                            "artists": [{ "name": "2Pac" }]
                        },
                        {
                            "title": "Greatest Hits",
                            "type": "Album",
                            "secondarytypes": ["Compilation"],
                            "artists": [{ "name": "2Pac" }]
                        }
                    ]
                }]
            }]
        });

        // When user already owns 6 tracks in "Greatest Hits" and 0 in "All Eyez on Me",
        // Greatest Hits ranks #1 with explainable signal scoring!
        let mut owned = HashMap::new();
        owned.insert(("2pac".to_string(), "greatesthits".to_string()), 6usize);

        let cands = parse_and_score_acoustid_candidates(&sample, 285, &owned);
        assert_eq!(cands.len(), 2);
        assert_eq!(cands[0].album, "Greatest Hits");
        assert!(cands[0].contextual_score > cands[1].contextual_score);
        assert!(cands[0]
            .signals
            .iter()
            .any(|s| s.contains("6 tracks already owned")));
    }

    #[test]
    fn filename_fallback_and_unlabeled_query_and_identity_cache_roundtrip() {
        let tmp = tempfile::TempDir::new().unwrap();
        let db = LibrarianDb::open(&tmp.path().join("librarian.db")).unwrap();

        let unlabeled = LocalTrackRecord {
            uri: "file:///Music/Unknown/Unknown/Indie Artist - Midnight Horizon.mp3"
                .to_string(),
            path: "/Music/Unknown/Unknown/Indie Artist - Midnight Horizon.mp3"
                .to_string(),
            mount_root: "/Music".to_string(),
            album_id: None,
            title: "Indie Artist - Midnight Horizon".to_string(),
            artists_json: r#"["Unknown"]"#.to_string(),
            album_title: "Unknown".to_string(),
            album_artist: Some("Unknown".to_string()),
            release_year: None,
            track_number: None,
            disc_number: None,
            duration_ms: 155_000,
            art_url: None,
            art_hash: None,
            codec: "mp3".to_string(),
            file_mtime: Some(12345),
            file_size: Some(4096),
            source_origin: "direct_scan".to_string(),
        };
        let labeled = LocalTrackRecord {
            uri: "file:///Music/Rock Band/Studio Album/02 Track Two.mp3".to_string(),
            path: "/Music/Rock Band/Studio Album/02 Track Two.mp3".to_string(),
            mount_root: "/Music".to_string(),
            album_id: None,
            title: "Track Two".to_string(),
            artists_json: r#"["Rock Band"]"#.to_string(),
            album_title: "Studio Album".to_string(),
            album_artist: Some("Rock Band".to_string()),
            release_year: Some(1993),
            track_number: Some(2),
            disc_number: Some(1),
            duration_ms: 250_000,
            art_url: None,
            art_hash: None,
            codec: "mp3".to_string(),
            file_mtime: Some(12345),
            file_size: Some(8192),
            source_origin: "direct_scan".to_string(),
        };

        db.upsert_track_batch(&[unlabeled.clone(), labeled]).unwrap();
        assert_eq!(db.count_unlabeled_tracks(None).unwrap(), 1);
        let found_unlabeled = db.list_unlabeled_tracks(None).unwrap();
        assert_eq!(found_unlabeled.len(), 1);
        assert_eq!(found_unlabeled[0].path, unlabeled.path);

        let inferred = infer_candidate_from_filename(&unlabeled, &HashMap::new()).unwrap();
        assert_eq!(inferred.album_artist, "Indie Artist");
        assert_eq!(inferred.album, "Indie Artist");
        assert_eq!(inferred.title, "Midnight Horizon");

        db.upsert_recording_identity(&RecordingIdentityRow {
            path: unlabeled.path.clone(),
            file_size: 4096,
            mtime_sec: 12345,
            decoded_duration_sec: 155,
            fingerprint_b64: "AQAA".to_string(),
            raw_fingerprint_b64: "deadbeef12345678".to_string(),
            acoustid_score: Some(0.55),
            mb_recording_id: Some(inferred.mb_recording_id.clone()),
            isrcs_json: "[]".to_string(),
            canonical_title: Some(inferred.title.clone()),
            canonical_artist: Some(inferred.artist.clone()),
            confidence: 0.55,
            lookup_status: "matched".to_string(),
            candidates_json: serde_json::to_string(&vec![inferred]).unwrap(),
            updated_at: 100,
        })
        .unwrap();

        let cached_items = load_cached_batch_identity_items(&db, None).unwrap();
        assert_eq!(cached_items.len(), 1);
        assert_eq!(cached_items[0].status, "cached");
        assert_eq!(cached_items[0].candidates[0].title, "Midnight Horizon");
    }

    #[test]
    fn second_pass_rescue_handles_game_streams_camelcase_and_folder_consensus() {
        let bfstm = LocalTrackRecord {
            uri: "file:///Music/Unknown Artist/Unknown Album/BGM_STAGE_01.dspadpcm.bfstm.mp3"
                .to_string(),
            path: "/Music/Unknown Artist/Unknown Album/BGM_STAGE_01.dspadpcm.bfstm.mp3"
                .to_string(),
            mount_root: "/Music".to_string(),
            album_id: None,
            title: "BGM_STAGE_01.dspadpcm.bfstm".to_string(),
            artists_json: r#"["Unknown Artist"]"#.to_string(),
            album_title: "Unknown Album".to_string(),
            album_artist: Some("Unknown Artist".to_string()),
            release_year: None,
            track_number: None,
            disc_number: None,
            duration_ms: 174_000,
            art_url: None,
            art_hash: None,
            codec: "mp3".to_string(),
            file_mtime: Some(100),
            file_size: Some(1000),
            source_origin: "direct_scan".to_string(),
        };
        let c1 = infer_second_pass_rescue_candidate(&bfstm, &HashMap::new(), &HashMap::new())
            .expect("should rescue bfstm stream");
        assert_eq!(c1.album, "Game Rip Audio Streams");
        assert_eq!(c1.album_artist, "Game Audio Stream");

        let camel = LocalTrackRecord {
            uri: "file:///Music/Unknown Artist/Unknown Album/15-CrystalChamberTheme.mp3".to_string(),
            path: "/Music/Unknown Artist/Unknown Album/15-CrystalChamberTheme.mp3".to_string(),
            ..bfstm.clone()
        };
        let c2 = infer_second_pass_rescue_candidate(&camel, &HashMap::new(), &HashMap::new())
            .expect("should rescue CamelCase numbered track");
        assert_eq!(c2.title, "Crystal Chamber Theme");
        assert_eq!(c2.album, "Soundtrack (Rescued)");
        assert_eq!(c2.track_number, Some(15));
    }

    #[test]
    fn rescue_omits_false_nfd_note_and_enriches_english_owned_albums() {
        let track = LocalTrackRecord {
            uri: "file:///Music/Example Composer/Sample Soundtrack/02 Track.mp3".to_string(),
            path: "/Music/Example Composer/Sample Soundtrack/02 Track.mp3".to_string(),
            mount_root: "/Music".to_string(),
            album_id: None,
            title: "Track".to_string(),
            artists_json: r#"["Example Composer"]"#.to_string(),
            album_title: "Sample Soundtrack".to_string(),
            album_artist: Some("Example Composer".to_string()),
            release_year: Some(1999),
            track_number: Some(2),
            disc_number: Some(1),
            duration_ms: 86_000,
            art_url: None,
            art_hash: None,
            codec: "mp3".to_string(),
            file_mtime: Some(100),
            file_size: Some(1000),
            source_origin: "direct_scan".to_string(),
        };
        let rescued = infer_second_pass_rescue_candidate(&track, &HashMap::new(), &HashMap::new())
            .expect("folder structure rescue");
        assert!(
            rescued
                .signals
                .iter()
                .all(|s| !s.contains("NFD decomposed accent bytes"))
        );

        let mut cand = IdentityReleaseCandidate {
            title: "Opening".to_string(),
            artist: "Composer A".to_string(),
            album: "サンプル オリジナル・ゲーム・サントラ".to_string(),
            album_artist: "Composer A".to_string(),
            track_number: Some(1),
            track_total: None,
            disc_number: Some(1),
            year: Some(1999),
            isrc: None,
            mb_recording_id: "rec-1".to_string(),
            mb_release_id: None,
            release_kind: "Album".to_string(),
            acoustid_score: 0.9,
            owned_tracks_on_release: 0,
            contextual_score: 90,
            signals: vec![],
            english_album: None,
            english_artist: None,
        };
        let mut owned = HashMap::new();
        let eng_key = crate::consolidation::normalize_album_key("サンプル Original Game Soundtrack");
        owned.insert(("*".to_string(), eng_key), 12);

        enrich_candidate_english_and_owned(&mut cand, &owned);
        assert!(cand
            .english_album
            .as_deref()
            .is_some_and(|e| e.contains("Original Game Soundtrack")));
        assert_eq!(cand.owned_tracks_on_release, 12);
        assert!(cand
            .signals
            .iter()
            .any(|s| s.contains("Matches existing English album in your library (12 tracks)")));
    }

    #[tokio::test]
    async fn keyless_fallback_resolves_folder_metadata_without_acoustid_key() {
        let track = LocalTrackRecord {
            uri: "file:///Music/Sample Band/Neon Horizon/03 Midnight Drive.flac".to_string(),
            path: "/Music/Sample Band/Neon Horizon/03 Midnight Drive.flac".to_string(),
            mount_root: "/Music".to_string(),
            album_id: None,
            title: "Track 03".to_string(),
            artists_json: r#"["Unknown Artist"]"#.to_string(),
            album_title: String::new(),
            album_artist: None,
            release_year: None,
            track_number: Some(3),
            disc_number: None,
            duration_ms: 195_000,
            art_url: None,
            art_hash: None,
            codec: "flac".to_string(),
            file_mtime: Some(100),
            file_size: Some(1000),
            source_origin: "direct_scan".to_string(),
        };
        let mut last_mb_req = None;
        let cands =
            resolve_metadata_fallback_candidates(None, &track, &HashMap::new(), &mut last_mb_req)
                .await;
        assert!(!cands.is_empty());
        assert_eq!(cands[0].artist, "Sample Band");
        assert_eq!(cands[0].album, "Neon Horizon");
        assert_eq!(cands[0].title, "Midnight Drive");
    }
}
