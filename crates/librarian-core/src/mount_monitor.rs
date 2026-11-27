use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MountHealth {
    OnlineLocal,
    OnlineNetwork,
    OfflineUnmounted,
    DegradedSlow,
}

impl MountHealth {
    pub fn as_str(&self) -> &'static str {
        match self {
            MountHealth::OnlineLocal => "online_local",
            MountHealth::OnlineNetwork => "online_network",
            MountHealth::OfflineUnmounted => "offline_unmounted",
            MountHealth::DegradedSlow => "degraded_slow",
        }
    }

    pub fn is_online(&self) -> bool {
        !matches!(self, MountHealth::OfflineUnmounted)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MountProbeResult {
    pub mount_root: String,
    pub health: MountHealth,
    pub fs_type: String,
    pub st_dev: Option<i64>,
    pub is_network: bool,
    pub is_steam_managed: bool,
    pub probe_ms: u64,
    pub message: String,
}

/// Returns true if the mount is managed by Steam (`steam_vdf` or `steamapps/music`).
pub fn is_steam_managed_mount(mount_kind: &str, path: &str) -> bool {
    if mount_kind.trim().eq_ignore_ascii_case("steam_vdf") {
        return true;
    }
    let norm = path.replace('\\', "/").to_ascii_lowercase();
    norm.contains("/steamapps/music") || norm.ends_with("steamapps/music")
}

/// Returns adaptive concurrency limits `(dir_walkers, audio_readers)` based on mount health.
pub fn adaptive_io_concurrency(health: MountHealth) -> (usize, usize) {
    match health {
        MountHealth::OnlineLocal => (4, 8),
        MountHealth::OnlineNetwork => (2, 4),
        MountHealth::DegradedSlow => (1, 2),
        MountHealth::OfflineUnmounted => (0, 0),
    }
}

/// Checks whether a `std::io::Error` indicates a disconnected/stalled SMB or network mount.
pub fn is_mount_transport_error(err: &std::io::Error) -> bool {
    if matches!(
        err.kind(),
        std::io::ErrorKind::TimedOut
            | std::io::ErrorKind::NotConnected
            | std::io::ErrorKind::ConnectionAborted
            | std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::BrokenPipe
    ) {
        return true;
    }
    if let Some(code) = err.raw_os_error() {
        #[cfg(unix)]
        {
            return matches!(
                code,
                libc::ETIMEDOUT | libc::EHOSTDOWN | libc::ENOTCONN | libc::EIO | libc::EHOSTUNREACH
            );
        }
        #[cfg(windows)]
        {
            // ERROR_NETNAME_DELETED (64), ERROR_BAD_NETPATH (53), ERROR_SEM_TIMEOUT (121)
            return matches!(code, 53 | 64 | 121 | 1231);
        }
    }
    false
}

/// Trips after 3 consecutive SMB/network transport failures during an apply batch.
#[derive(Debug)]
pub struct MountCircuitBreaker {
    threshold: usize,
    consecutive_failures: AtomicUsize,
    tripped: AtomicBool,
}

impl Default for MountCircuitBreaker {
    fn default() -> Self {
        Self::new(3)
    }
}

impl MountCircuitBreaker {
    pub fn new(threshold: usize) -> Self {
        Self {
            threshold: threshold.max(1),
            consecutive_failures: AtomicUsize::new(0),
            tripped: AtomicBool::new(false),
        }
    }

    pub fn record_success(&self) {
        self.consecutive_failures.store(0, Ordering::Release);
    }

    /// Records a transport failure; returns `true` when the breaker trips.
    pub fn record_transport_failure(&self) -> bool {
        let count = self.consecutive_failures.fetch_add(1, Ordering::AcqRel) + 1;
        if count >= self.threshold {
            self.tripped.store(true, Ordering::Release);
            return true;
        }
        false
    }

    pub fn is_tripped(&self) -> bool {
        self.tripped.load(Ordering::Acquire)
    }

    pub fn reset(&self) {
        self.consecutive_failures.store(0, Ordering::Release);
        self.tripped.store(false, Ordering::Release);
    }
}

/// Runs a bounded, non-blocking OS mount probe off the async executor thread.
pub async fn probe_mount_with_timeout(
    mount_root: &str,
    mount_kind: &str,
    timeout_ms: u64,
) -> MountProbeResult {
    let root_owned = mount_root.to_string();
    let kind_owned = mount_kind.to_string();
    let is_steam = is_steam_managed_mount(&kind_owned, &root_owned);

    let fut = tokio::task::spawn_blocking(move || probe_mount_sync(&root_owned, &kind_owned));
    match tokio::time::timeout(Duration::from_millis(timeout_ms.max(250)), fut).await {
        Ok(Ok(res)) => res,
        Ok(Err(e)) => MountProbeResult {
            mount_root: mount_root.to_string(),
            health: MountHealth::OfflineUnmounted,
            fs_type: String::new(),
            st_dev: None,
            is_network: looks_like_network_path(mount_root),
            is_steam_managed: is_steam,
            probe_ms: timeout_ms,
            message: format!("Mount probe panicked: {e}"),
        },
        Err(_) => MountProbeResult {
            mount_root: mount_root.to_string(),
            health: MountHealth::OfflineUnmounted,
            fs_type: String::new(),
            st_dev: None,
            is_network: true,
            is_steam_managed: is_steam,
            probe_ms: timeout_ms,
            message: format!(
                "Mount did not respond within {} ms — share appears unreachable or sleeping.",
                timeout_ms
            ),
        },
    }
}

fn looks_like_network_path(path: &str) -> bool {
    let norm = path.replace('\\', "/");
    norm.starts_with("/Volumes/") || norm.starts_with("//") || norm.starts_with("/mnt/")
}

/// Synchronous OS-level mount verification using `statfs` + `st_dev` (zero directory walks).
pub fn probe_mount_sync(mount_root: &str, mount_kind: &str) -> MountProbeResult {
    let started = Instant::now();
    let is_steam = is_steam_managed_mount(mount_kind, mount_root);
    let path = Path::new(mount_root);

    if !path.exists() {
        return MountProbeResult {
            mount_root: mount_root.to_string(),
            health: MountHealth::OfflineUnmounted,
            fs_type: String::new(),
            st_dev: None,
            is_network: looks_like_network_path(mount_root),
            is_steam_managed: is_steam,
            probe_ms: started.elapsed().as_millis() as u64,
            message: "Mount path does not exist or share is unmounted.".to_string(),
        };
    }

    #[cfg(target_os = "macos")]
    {
        probe_macos_mount(mount_root, path, is_steam, started)
    }

    #[cfg(target_os = "linux")]
    {
        probe_linux_mount(mount_root, path, is_steam, started)
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let is_net = mount_root.starts_with("\\\\");
        let elapsed = started.elapsed().as_millis() as u64;
        let health = if is_net && elapsed > 1500 {
            MountHealth::DegradedSlow
        } else if is_net {
            MountHealth::OnlineNetwork
        } else {
            MountHealth::OnlineLocal
        };
        MountProbeResult {
            mount_root: mount_root.to_string(),
            health,
            fs_type: if is_net { "smb".into() } else { "local".into() },
            st_dev: None,
            is_network: is_net,
            is_steam_managed: is_steam,
            probe_ms: elapsed,
            message: "Mount reachable.".to_string(),
        }
    }
}

/// Checks whether a `/Volumes/<share>` path resides on the same `st_dev` as `/Volumes` (empty stub dir).
pub fn is_unmounted_volumes_stub(
    path_str: &str,
    path_dev: u64,
    volumes_dev: Option<u64>,
    fs_type: &str,
) -> bool {
    if !path_str.starts_with("/Volumes/") {
        return false;
    }
    if matches!(fs_type, "smbfs" | "nfs" | "afpfs" | "webdav" | "cifs") {
        return false;
    }
    if let Some(v_dev) = volumes_dev {
        // When a macOS network share is unmounted, `/Volumes/ShareName` can remain as an empty
        // stub directory on the root APFS volume (`path_dev == volumes_dev`) unless it's a real local disk.
        if path_dev == v_dev {
            return true;
        }
    }
    false
}

#[cfg(target_os = "macos")]
fn probe_macos_mount(
    mount_root: &str,
    path: &Path,
    is_steam: bool,
    started: Instant,
) -> MountProbeResult {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;

    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) => {
            return MountProbeResult {
                mount_root: mount_root.to_string(),
                health: MountHealth::OfflineUnmounted,
                fs_type: String::new(),
                st_dev: None,
                is_network: looks_like_network_path(mount_root),
                is_steam_managed: is_steam,
                probe_ms: started.elapsed().as_millis() as u64,
                message: format!("Cannot stat mount path: {e}"),
            };
        }
    };
    let path_dev = meta.dev();
    let volumes_dev = std::fs::metadata("/Volumes").ok().map(|m| m.dev());

    let fs_type = CString::new(path.as_os_str().as_bytes())
        .ok()
        .and_then(|c_path| unsafe {
            let mut stat: libc::statfs = std::mem::zeroed();
            if libc::statfs(c_path.as_ptr(), &mut stat) == 0 {
                let raw: Vec<u8> = stat
                    .f_fstypename
                    .iter()
                    .take_while(|&&c| c != 0)
                    .map(|&c| c as u8)
                    .collect();
                Some(String::from_utf8_lossy(&raw).to_string())
            } else {
                None
            }
        })
        .unwrap_or_default();

    let is_network = matches!(
        fs_type.as_str(),
        "smbfs" | "nfs" | "afpfs" | "webdav" | "cifs"
    );
    let elapsed = started.elapsed().as_millis() as u64;

    if is_unmounted_volumes_stub(mount_root, path_dev, volumes_dev, &fs_type) {
        return MountProbeResult {
            mount_root: mount_root.to_string(),
            health: MountHealth::OfflineUnmounted,
            fs_type,
            st_dev: Some(path_dev as i64),
            is_network: true,
            is_steam_managed: is_steam,
            probe_ms: elapsed,
            message: "Network share is unmounted (empty /Volumes stub directory on local volume)."
                .to_string(),
        };
    }

    let health = if is_network {
        if elapsed > 1500 {
            MountHealth::DegradedSlow
        } else {
            MountHealth::OnlineNetwork
        }
    } else {
        MountHealth::OnlineLocal
    };

    MountProbeResult {
        mount_root: mount_root.to_string(),
        health,
        fs_type,
        st_dev: Some(path_dev as i64),
        is_network,
        is_steam_managed: is_steam,
        probe_ms: elapsed,
        message: if is_network {
            "Network SMB/NAS share mounted and reachable.".to_string()
        } else {
            "Local storage mounted.".to_string()
        },
    }
}

#[cfg(target_os = "linux")]
fn probe_linux_mount(
    mount_root: &str,
    path: &Path,
    is_steam: bool,
    started: Instant,
) -> MountProbeResult {
    use std::os::unix::fs::MetadataExt;

    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) => {
            return MountProbeResult {
                mount_root: mount_root.to_string(),
                health: MountHealth::OfflineUnmounted,
                fs_type: String::new(),
                st_dev: None,
                is_network: looks_like_network_path(mount_root),
                is_steam_managed: is_steam,
                probe_ms: started.elapsed().as_millis() as u64,
                message: format!("Cannot stat mount path: {e}"),
            };
        }
    };

    let mut matched_fs = String::new();
    let mut best_len = 0usize;
    if let Ok(mounts) = std::fs::read_to_string("/proc/mounts") {
        for line in mounts.lines() {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 3 {
                let mnt_point = parts[1];
                let fs_type = parts[2];
                if (mount_root == mnt_point || mount_root.starts_with(&format!("{mnt_point}/")))
                    && mnt_point.len() >= best_len
                {
                    best_len = mnt_point.len();
                    matched_fs = fs_type.to_string();
                }
            }
        }
    }

    let is_network = matches!(
        matched_fs.as_str(),
        "cifs" | "smb3" | "smbfs" | "nfs" | "nfs4" | "fuse.sshfs"
    );
    let elapsed = started.elapsed().as_millis() as u64;
    let health = if is_network {
        if elapsed > 1500 {
            MountHealth::DegradedSlow
        } else {
            MountHealth::OnlineNetwork
        }
    } else {
        MountHealth::OnlineLocal
    };

    MountProbeResult {
        mount_root: mount_root.to_string(),
        health,
        fs_type: matched_fs,
        st_dev: Some(meta.dev() as i64),
        is_network,
        is_steam_managed: is_steam,
        probe_ms: elapsed,
        message: "Mount reachable.".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_unmounted_volumes_stub_directory() {
        assert!(is_unmounted_volumes_stub(
            "/Volumes/MusicShare/Library",
            16777220,
            Some(16777220),
            "apfs",
        ));
        assert!(!is_unmounted_volumes_stub(
            "/Volumes/MusicShare/Library",
            99999999,
            Some(16777220),
            "smbfs",
        ));
        assert!(!is_unmounted_volumes_stub(
            "/Volumes/ExternalSSD/Music",
            88888888,
            Some(16777220),
            "apfs",
        ));
    }

    #[test]
    fn circuit_breaker_trips_at_three_consecutive_failures() {
        let cb = MountCircuitBreaker::new(3);
        assert!(!cb.is_tripped());
        assert!(!cb.record_transport_failure());
        assert!(!cb.record_transport_failure());
        cb.record_success();
        assert!(!cb.record_transport_failure());
        assert!(!cb.record_transport_failure());
        assert!(cb.record_transport_failure());
        assert!(cb.is_tripped());
        cb.reset();
        assert!(!cb.is_tripped());
    }

    #[test]
    fn steam_mount_detection_handles_steam_vdf_and_paths() {
        assert!(is_steam_managed_mount("steam_vdf", "/Users/a/Music"));
        assert!(is_steam_managed_mount(
            "user_custom",
            "/Users/a/Library/Application Support/Steam/steamapps/music/OST"
        ));
        assert!(!is_steam_managed_mount(
            "user_custom",
            "/Volumes/MusicShare/Library"
        ));
    }
}
