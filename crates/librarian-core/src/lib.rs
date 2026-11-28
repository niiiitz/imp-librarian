pub mod apply;
pub mod artist_containers;
pub mod artwork_audit;
pub mod coherence;
pub mod consolidation;
pub mod db;
pub mod discogs;
pub mod identity;
pub mod imp_bridge;
pub mod internet_archive;
pub mod mount_monitor;
pub mod staging;
pub mod tagging;

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ApiKeySettings {
    #[serde(default)]
    pub discogs_token: Option<String>,
    #[serde(default)]
    pub acoustid_api_key: Option<String>,
    #[serde(default)]
    pub steamgriddb_api_key: Option<String>,
}

pub fn api_keys_config_path() -> PathBuf {
    librarian_data_dir().join("api_keys.json")
}

pub fn load_saved_api_keys() -> ApiKeySettings {
    std::fs::read_to_string(api_keys_config_path())
        .ok()
        .and_then(|s| serde_json::from_str::<ApiKeySettings>(&s).ok())
        .unwrap_or_default()
}

pub fn save_api_keys(settings: &ApiKeySettings) -> std::io::Result<()> {
    let dir = librarian_data_dir();
    std::fs::create_dir_all(&dir)?;
    let cleaned = ApiKeySettings {
        discogs_token: settings
            .discogs_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned),
        acoustid_api_key: settings
            .acoustid_api_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned),
        steamgriddb_api_key: settings
            .steamgriddb_api_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned),
    };
    let json = serde_json::to_string_pretty(&cleaned).unwrap_or_else(|_| "{}".to_string());
    std::fs::write(api_keys_config_path(), json)
}

/// Current Unix timestamp in seconds.
pub fn now_unix_sec() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Current Unix timestamp in nanoseconds (used for unique journal/staging IDs).
pub fn now_unix_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

fn resolve_data_dir_with_exe(
    env_override: Option<&str>,
    exe_path: Option<&Path>,
    fallback_local_dir: Option<PathBuf>,
) -> PathBuf {
    if let Some(trimmed) = env_override.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(trimmed);
    }
    if let Some(exe_dir) = exe_path.and_then(|p| p.parent()) {
        if exe_dir.join("portable.txt").is_file() {
            return exe_dir.join("data");
        }
    }
    fallback_local_dir
        .unwrap_or_else(|| PathBuf::from("."))
        .join("imp-librarian")
}

/// Canonical local-SSD data directory for `imp-librarian` (`librarian.db`, journals, undo art).
/// Uses `<exe_dir>/data` when `portable.txt` sits beside the executable, and otherwise OS app data.
/// Never placed on SMB shares so SQLite WAL remains safe from network-FS locking issues.
pub fn librarian_data_dir() -> PathBuf {
    let env_override = std::env::var("IMP_LIBRARIAN_DATA_DIR").ok();
    let exe_path = std::env::current_exe().ok();
    resolve_data_dir_with_exe(env_override.as_deref(), exe_path.as_deref(), dirs::data_local_dir())
}

/// Resolves Imp's local data directory (`imp`, falling back to legacy `simp` if `imp` does not exist).
pub fn imp_data_dir() -> PathBuf {
    if let Ok(override_dir) = std::env::var("IMP_DATA_DIR") {
        let trimmed = override_dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    let base = dirs::data_local_dir().unwrap_or_else(|| PathBuf::from("."));
    let primary = base.join("imp");
    if primary.exists() {
        return primary;
    }
    let legacy = base.join("simp");
    if legacy.exists() {
        return legacy;
    }
    primary
}

/// Resolves Imp's config directory (`imp`, falling back to legacy `simp`).
pub fn imp_config_dir() -> PathBuf {
    if let Ok(override_dir) = std::env::var("IMP_CONFIG_DIR") {
        let trimmed = override_dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
    let primary = base.join("imp");
    if primary.exists() {
        return primary;
    }
    let legacy = base.join("simp");
    if legacy.exists() {
        return legacy;
    }
    primary
}

/// Resolves Imp's artwork cache directory (`imp/art`, falling back to legacy `simp/art`).
pub fn imp_art_cache_dir() -> PathBuf {
    let base = dirs::cache_dir().unwrap_or_else(std::env::temp_dir);
    let primary = base.join("imp").join("art");
    if primary.exists() {
        return primary;
    }
    let legacy = base.join("simp").join("art");
    if legacy.exists() {
        return legacy;
    }
    primary
}

/// Resolves an `art_hash` stored in `librarian.db` (either 16-hex or `simp_art_{emb,lib,dir}_{hash}`)
/// to a cached image file inside Imp's local SSD artwork cache directory (`~/Library/Caches/imp/art`).
pub fn resolve_local_cached_art_file(raw_hash: &str) -> Option<PathBuf> {
    let trimmed = raw_hash.trim();
    if trimmed.is_empty()
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return None;
    }

    let dir = imp_art_cache_dir();
    if !dir.is_dir() {
        return None;
    }

    let exts = ["png", "jpg", "jpeg", "webp", "gif"];
    if trimmed.starts_with("simp_art_") {
        for ext in exts {
            let p = dir.join(format!("{trimmed}.{ext}"));
            if p.is_file() {
                return Some(p);
            }
        }
    }

    let bare = trimmed
        .strip_prefix("simp_art_emb_")
        .or_else(|| trimmed.strip_prefix("simp_art_lib_"))
        .or_else(|| trimmed.strip_prefix("simp_art_dir_"))
        .unwrap_or(trimmed);

    for prefix in ["simp_art_emb_", "simp_art_lib_", "simp_art_dir_"] {
        for ext in exts {
            let p = dir.join(format!("{prefix}{bare}.{ext}"));
            if p.is_file() {
                return Some(p);
            }
        }
    }

    None
}

/// Sanitizes a path component safely across macOS, Linux, and Windows.
pub fn sanitize_path_component(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => ' ',
            other => other,
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "Unknown".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Normalizes a local URI (`file:///...`) into an OS filesystem path string.
pub fn uri_to_local_path(uri: &str) -> Option<String> {
    let trimmed = uri.trim();
    if let Some(rest) = trimmed.strip_prefix("file://") {
        if let Ok(parsed) = url::Url::parse(trimmed) {
            if let Ok(pb) = parsed.to_file_path() {
                return Some(pb.to_string_lossy().to_string());
            }
        }
        return Some(rest.to_string());
    }
    if trimmed.starts_with('/') || (trimmed.len() >= 3 && trimmed.as_bytes()[1] == b':') {
        return Some(trimmed.to_string());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::resolve_data_dir_with_exe;
    use tempfile::TempDir;

    #[test]
    fn portable_marker_uses_sibling_data_dir_and_env_override_wins() {
        let tmp = TempDir::new().unwrap();
        let exe_path = tmp.path().join("imp-librarian.exe");
        let fallback = tmp.path().join("local-app-data");

        assert_eq!(
            resolve_data_dir_with_exe(None, Some(&exe_path), Some(fallback.clone())),
            fallback.join("imp-librarian")
        );

        std::fs::write(tmp.path().join("portable.txt"), "portable\n").unwrap();
        assert_eq!(
            resolve_data_dir_with_exe(None, Some(&exe_path), Some(fallback.clone())),
            tmp.path().join("data")
        );

        let override_dir = tmp.path().join("custom-override");
        assert_eq!(
            resolve_data_dir_with_exe(
                Some(&override_dir.to_string_lossy()),
                Some(&exe_path),
                Some(fallback),
            ),
            override_dir
        );
    }
}
