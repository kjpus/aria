use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use sha2::{Digest, Sha256};
use tokio::fs::{self, File};
use tokio::io::AsyncWriteExt;
use tokio::sync::{Notify, RwLock};

use crate::error::RemoteStorageError;
use crate::traits::RemoteStorageBackend;

static TMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Cache status metadata for UI and monitoring.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteCacheStatus {
    pub cache_dir: String,
    pub total_cached_tracks: usize,
    pub total_cached_bytes: u64,
    pub window_size: usize,
}

#[derive(Debug, Clone)]
struct CacheEntry {
    file_path: PathBuf,
    size_bytes: u64,
    last_accessed: Instant,
}

/// Thread-safe in-memory LRU remote audio cache manager.
/// Audio files are stored locally under `remote_cache/<track_id>.<ext>`.
/// Writes are atomic (.tmp_<pid>_<nonce> renamed only on complete write + SHA-256 verification).
#[derive(Clone)]
pub struct RemoteCacheManager {
    cache_dir: PathBuf,
    window_size: usize,
    entries: Arc<RwLock<HashMap<String, CacheEntry>>>,
    in_flight: Arc<Mutex<HashMap<String, Arc<Notify>>>>,
}

impl RemoteCacheManager {
    pub fn new(cache_dir: PathBuf, window_size: usize) -> Self {
        Self {
            cache_dir,
            window_size: window_size.max(1),
            entries: Arc::new(RwLock::new(HashMap::new())),
            in_flight: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Resolves the default local cache directory:
    /// `%LOCALAPPDATA%/Aria/remote_cache` on Windows, or standard cache on Linux/macOS.
    pub fn default_cache_dir() -> Result<PathBuf, RemoteStorageError> {
        #[cfg(target_os = "android")]
        let base_dir = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/data/data/com.aria.player"))
            .join("cache");

        #[cfg(not(target_os = "android"))]
        let base_dir = dirs::data_local_dir()
            .or_else(|| std::env::current_dir().ok().map(|dir| dir.join(".cache")))
            .ok_or_else(|| {
                RemoteStorageError::ProviderError("Could not resolve local app data directory".into())
            })?;

        Ok(base_dir.join("Aria").join("remote_cache"))
    }

    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    pub fn window_size(&self) -> usize {
        self.window_size
    }

    /// Checks if a track is completely cached on disk.
    pub async fn is_track_cached(&self, track_id: &str) -> bool {
        self.get_cached_path(track_id).await.is_some()
    }

    /// Non-blocking in-memory lookup for hot paths (e.g. playback publisher loop).
    /// Returns `None` without waiting if the entry map is currently write-locked or
    /// the track has not yet been indexed in memory.
    pub fn try_get_cached_path_in_memory(&self, track_id: &str) -> Option<PathBuf> {
        let entries = self.entries.try_read().ok()?;
        let entry = entries.get(track_id)?;
        Some(entry.file_path.clone())
    }

    /// Returns the cached file path for a track if available.
    pub async fn get_cached_path(&self, track_id: &str) -> Option<PathBuf> {
        {
            let mut entries = self.entries.write().await;
            if let Some(entry) = entries.get_mut(track_id) {
                if entry.file_path.exists() {
                    entry.last_accessed = Instant::now();
                    return Some(entry.file_path.clone());
                }
            }
        }

        // Check on disk if not found in memory entries (e.g. after app reload or pre-existing cache)
        let clean_track_id: String = track_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let trimmed_track_id = clean_track_id.trim_matches('_');
        let effective_track_id = if trimmed_track_id.is_empty() {
            "track"
        } else {
            trimmed_track_id
        };

        if let Ok(mut dir) = tokio::fs::read_dir(&self.cache_dir).await {
            while let Ok(Some(entry)) = dir.next_entry().await {
                let file_name = entry.file_name();
                let name_str = file_name.to_string_lossy();
                if name_str.starts_with(".tmp") || name_str.contains(".tmp_") {
                    continue;
                }
                let path = entry.path();
                if path.file_stem().and_then(|s| s.to_str()) == Some(effective_track_id)
                    && path.is_file()
                {
                    if let Ok(meta) = entry.metadata().await {
                        let mut entries = self.entries.write().await;
                        entries.insert(
                            track_id.to_string(),
                            CacheEntry {
                                file_path: path.clone(),
                                size_bytes: meta.len(),
                                last_accessed: Instant::now(),
                            },
                        );
                        return Some(path);
                    }
                }
            }
        }

        None
    }

    /// Ensures the track is downloaded from the backend into cache.
    /// If already present, returns the local path immediately.
    /// If not present:
    /// 1. Reads raw bytes from `backend.read_bytes(remote_path)`
    /// 2. Verifies SHA-256 checksum if provided
    /// 3. Writes atomically to `.tmp_<pid>` and renames to target file
    /// 4. Records into in-memory LRU tracking and triggers eviction of items outside active window
    pub async fn get_or_download_track(
        &self,
        backend: &dyn RemoteStorageBackend,
        remote_path: &str,
        track_id: &str,
        expected_checksum_sha256: Option<&str>,
        active_window_track_ids: &[String],
    ) -> Result<PathBuf, RemoteStorageError> {
        loop {
            // 1. Fast check if already cached
            if let Some(path) = self.get_cached_path(track_id).await {
                aria_domain::log_diagnostic(
                    aria_domain::DiagnosticSubsystem::Download,
                    aria_domain::DiagnosticLogLevel::Debug,
                    format!("Cache HIT for track '{track_id}' -> {}", path.display()),
                    None,
                );
                return Ok(path);
            }

            // 2. Check if another task is already downloading this track
            let notify = {
                let mut in_flight = self.in_flight.lock().unwrap();
                if let Some(notify) = in_flight.get(track_id) {
                    Some(notify.clone())
                } else {
                    in_flight.insert(track_id.to_string(), Arc::new(Notify::new()));
                    None
                }
            };

            if let Some(notify) = notify {
                aria_domain::log_diagnostic(
                    aria_domain::DiagnosticSubsystem::Download,
                    aria_domain::DiagnosticLogLevel::Info,
                    format!("Track '{track_id}' already downloading in-flight; waiting for completion..."),
                    None,
                );
                // Wait for the in-flight download to finish or abort
                notify.notified().await;
                // If it succeeded, it is now in cache:
                if let Some(path) = self.get_cached_path(track_id).await {
                    return Ok(path);
                }
                // If not in cache (e.g. prior download failed or was cancelled), loop back and try downloading
                continue;
            }

            // 3. We are the active downloader: create RAII guard for cleanup on completion or cancellation
            struct InFlightGuard {
                in_flight: Arc<Mutex<HashMap<String, Arc<Notify>>>>,
                track_id: String,
            }

            impl Drop for InFlightGuard {
                fn drop(&mut self) {
                    let notify = {
                        let mut in_flight = self.in_flight.lock().unwrap();
                        in_flight.remove(&self.track_id)
                    };
                    if let Some(notify) = notify {
                        notify.notify_waiters();
                    }
                }
            }

            let _guard = InFlightGuard {
                in_flight: self.in_flight.clone(),
                track_id: track_id.to_string(),
            };

            return self
                .download_and_cache_internal(
                    backend,
                    remote_path,
                    track_id,
                    expected_checksum_sha256,
                    active_window_track_ids,
                )
                .await;
        }
    }

    async fn download_and_cache_internal(
        &self,
        backend: &dyn RemoteStorageBackend,
        remote_path: &str,
        track_id: &str,
        expected_checksum_sha256: Option<&str>,
        active_window_track_ids: &[String],
    ) -> Result<PathBuf, RemoteStorageError> {
        // 1. Ensure cache dir exists
        fs::create_dir_all(&self.cache_dir)
            .await
            .map_err(RemoteStorageError::Io)?;

        // Determine target file extension from remote path (default: .flac, strictly alphanumeric)
        let ext = Path::new(remote_path)
            .extension()
            .and_then(|e| e.to_str())
            .filter(|e| !e.is_empty() && e.chars().all(|c| c.is_ascii_alphanumeric()))
            .unwrap_or("flac");

        // Sanitize track_id to ensure it cannot escape cache directory
        let clean_track_id: String = track_id
            .chars()
            .map(|ch| match ch {
                'a'..='z' | 'A'..='Z' | '0'..='9' | '_' | '-' => ch,
                _ => '_',
            })
            .collect();
        let trimmed_track_id = clean_track_id.trim_matches('_');
        let effective_track_id = if trimmed_track_id.is_empty() {
            "track"
        } else {
            trimmed_track_id
        };

        let target_file_name = format!("{effective_track_id}.{ext}");
        let target_path = self.cache_dir.join(&target_file_name);

        if target_path.parent() != Some(&self.cache_dir) {
            return Err(RemoteStorageError::ProviderError(
                "Invalid cache target path: traversal attempt detected".into(),
            ));
        }

        // Check if file is already on disk from previous session
        if target_path.exists() {
            let metadata = fs::metadata(&target_path)
                .await
                .map_err(RemoteStorageError::Io)?;
            let size = metadata.len();
            let mut entries = self.entries.write().await;
            entries.insert(
                track_id.to_string(),
                CacheEntry {
                    file_path: target_path.clone(),
                    size_bytes: size,
                    last_accessed: Instant::now(),
                },
            );
            return Ok(target_path);
        }

        // 3. Download from remote backend
        aria_domain::log_diagnostic(
            aria_domain::DiagnosticSubsystem::Download,
            aria_domain::DiagnosticLogLevel::Info,
            format!("Starting remote download: '{remote_path}' (id: '{track_id}')"),
            None,
        );
        let download_start = Instant::now();
        let bytes = match backend.read_bytes(remote_path).await {
            Ok(b) => b,
            Err(err) => {
                aria_domain::log_diagnostic(
                    aria_domain::DiagnosticSubsystem::Download,
                    aria_domain::DiagnosticLogLevel::Error,
                    format!("Failed downloading '{remote_path}': {err}"),
                    None,
                );
                return Err(err);
            }
        };
        let download_duration = download_start.elapsed();
        let mb = bytes.len() as f64 / 1_048_576.0;
        let speed_mb_s = mb / download_duration.as_secs_f64().max(0.001);
        aria_domain::log_diagnostic(
            aria_domain::DiagnosticSubsystem::Download,
            aria_domain::DiagnosticLogLevel::Info,
            format!(
                "Downloaded '{remote_path}': {:.2} MB in {:.2}s ({:.2} MB/s)",
                mb,
                download_duration.as_secs_f64(),
                speed_mb_s
            ),
            None,
        );

        // 4. Validate checksum if present
        if let Some(expected) = expected_checksum_sha256 {
            let mut hasher = Sha256::new();
            hasher.update(&bytes);
            let calculated = format!("{:x}", hasher.finalize());
            if !calculated.eq_ignore_ascii_case(expected) {
                aria_domain::log_diagnostic(
                    aria_domain::DiagnosticSubsystem::Download,
                    aria_domain::DiagnosticLogLevel::Error,
                    format!(
                        "Checksum MISMATCH for '{remote_path}' (expected {expected}, got {calculated})"
                    ),
                    None,
                );
                return Err(RemoteStorageError::ChecksumMismatch {
                    file: remote_path.to_string(),
                    expected: expected.to_string(),
                    calculated,
                });
            } else {
                aria_domain::log_diagnostic(
                    aria_domain::DiagnosticSubsystem::Download,
                    aria_domain::DiagnosticLogLevel::Debug,
                    format!("SHA-256 verified for '{remote_path}'"),
                    None,
                );
            }
        }

        // 5. Atomic write: write to temp file with unique nonce, then rename
        let nonce = TMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp_file_name = format!("{target_file_name}.tmp_{}_{nonce}", std::process::id());
        let temp_path = self.cache_dir.join(temp_file_name);

        {
            let mut file = File::create(&temp_path)
                .await
                .map_err(RemoteStorageError::Io)?;
            file.write_all(&bytes).await.map_err(RemoteStorageError::Io)?;
            file.flush().await.map_err(RemoteStorageError::Io)?;
        }

        fs::rename(&temp_path, &target_path)
            .await
            .map_err(RemoteStorageError::Io)?;

        let size_bytes = bytes.len() as u64;
        aria_domain::log_diagnostic(
            aria_domain::DiagnosticSubsystem::Download,
            aria_domain::DiagnosticLogLevel::Info,
            format!("Cached track '{track_id}' to: {}", target_path.display()),
            None,
        );

        // 6. Record in LRU entries
        {
            let mut entries = self.entries.write().await;
            entries.insert(
                track_id.to_string(),
                CacheEntry {
                    file_path: target_path.clone(),
                    size_bytes,
                    last_accessed: Instant::now(),
                },
            );
        }

        // 7. Evict tracks outside the active window if cache exceeds window_size
        self.evict_outside_window(active_window_track_ids).await;

        Ok(target_path)
    }

    /// Evicts cached tracks that are NOT part of the currently active window
    /// in least-recently-accessed order until cache count <= window_size.
    pub async fn evict_outside_window(&self, active_window_track_ids: &[String]) {
        let active_set: std::collections::HashSet<&str> =
            active_window_track_ids.iter().map(|s| s.as_str()).collect();

        let mut entries = self.entries.write().await;
        if entries.len() <= self.window_size {
            return;
        }

        // Candidates for eviction: tracks NOT in the active window
        let mut candidates: Vec<(String, Instant, PathBuf)> = entries
            .iter()
            .filter(|(id, _)| !active_set.contains(id.as_str()))
            .map(|(id, entry)| (id.clone(), entry.last_accessed, entry.file_path.clone()))
            .collect();

        // Sort by last_accessed ascending (oldest first)
        candidates.sort_by_key(|(_, accessed, _)| *accessed);

        for (id, _, path) in candidates {
            if entries.len() <= self.window_size {
                break;
            }

            if path.exists() {
                let _ = std::fs::remove_file(&path);
            }
            entries.remove(&id);
        }
    }

    /// Returns cache statistics.
    pub async fn get_status(&self) -> RemoteCacheStatus {
        let entries = self.entries.read().await;
        let total_cached_tracks = entries.len();
        let total_cached_bytes = entries.values().map(|e| e.size_bytes).sum();

        RemoteCacheStatus {
            cache_dir: self.cache_dir.display().to_string(),
            total_cached_tracks,
            total_cached_bytes,
            window_size: self.window_size,
        }
    }

    /// Clears all files in the cache.
    pub async fn clear(&self) -> Result<(), RemoteStorageError> {
        let mut entries = self.entries.write().await;
        entries.clear();

        if self.cache_dir.exists() {
            let mut read_dir = fs::read_dir(&self.cache_dir)
                .await
                .map_err(RemoteStorageError::Io)?;
            while let Ok(Some(entry)) = read_dir.next_entry().await {
                let path = entry.path();
                if path.is_file() {
                    let _ = fs::remove_file(path).await;
                }
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backends::filesystem::FilesystemBackend;

    #[tokio::test]
    async fn test_cache_sliding_window_eviction() {
        let temp_dir = std::env::temp_dir().join(format!("aria_cache_test_{}", std::process::id()));
        let remote_dir = temp_dir.join("remote");
        let cache_dir = temp_dir.join("cache");

        std::fs::create_dir_all(&remote_dir).unwrap();

        // Set up mock remote backend with 5 audio files
        let backend = FilesystemBackend::new(&remote_dir);
        for i in 1..=5 {
            let file_name = format!("track_{i}.flac");
            backend
                .write_bytes(&file_name, format!("FLAC DATA FOR TRACK {i}").as_bytes())
                .await
                .unwrap();
        }

        // Cache manager with window size 3
        let cache_manager = RemoteCacheManager::new(cache_dir.clone(), 3);

        // Download track 1 (active window: [track_1])
        let p1 = cache_manager
            .get_or_download_track(&backend, "track_1.flac", "trk_1", None, &["trk_1".into()])
            .await
            .unwrap();
        assert!(p1.exists());

        // Download track 2 (active window: [trk_1, trk_2])
        let p2 = cache_manager
            .get_or_download_track(
                &backend,
                "track_2.flac",
                "trk_2",
                None,
                &["trk_1".into(), "trk_2".into()],
            )
            .await
            .unwrap();
        assert!(p2.exists());

        // Download track 3 (active window: [trk_1, trk_2, trk_3])
        let p3 = cache_manager
            .get_or_download_track(
                &backend,
                "track_3.flac",
                "trk_3",
                None,
                &["trk_1".into(), "trk_2".into(), "trk_3".into()],
            )
            .await
            .unwrap();
        assert!(p3.exists());

        let status = cache_manager.get_status().await;
        assert_eq!(status.total_cached_tracks, 3);

        // Window slides forward: active window is now [trk_2, trk_3, trk_4]
        // Track 4 is downloaded; Track 1 is outside the window and oldest, so it should be evicted
        let p4 = cache_manager
            .get_or_download_track(
                &backend,
                "track_4.flac",
                "trk_4",
                None,
                &["trk_2".into(), "trk_3".into(), "trk_4".into()],
            )
            .await
            .unwrap();
        assert!(p4.exists());

        let status_after_slide = cache_manager.get_status().await;
        assert_eq!(status_after_slide.total_cached_tracks, 3);

        // trk_1 should be evicted from disk and memory
        assert!(!p1.exists());
        assert!(!cache_manager.is_track_cached("trk_1").await);

        // trk_2, trk_3, trk_4 remain
        assert!(cache_manager.is_track_cached("trk_2").await);
        assert!(cache_manager.is_track_cached("trk_3").await);
        assert!(cache_manager.is_track_cached("trk_4").await);
    }

    #[tokio::test]
    async fn test_cache_checksum_mismatch_rejected() {
        let temp_dir = std::env::temp_dir().join(format!("aria_cache_test_bad_{}", std::process::id()));
        let remote_dir = temp_dir.join("remote");
        let cache_dir = temp_dir.join("cache");

        std::fs::create_dir_all(&remote_dir).unwrap();

        let backend = FilesystemBackend::new(&remote_dir);
        backend
            .write_bytes("corrupted.flac", b"REAL DATA")
            .await
            .unwrap();

        let cache_manager = RemoteCacheManager::new(cache_dir, 3);

        // Expect incorrect checksum
        let bad_checksum = "0000000000000000000000000000000000000000000000000000000000000000";
        let res = cache_manager
            .get_or_download_track(
                &backend,
                "corrupted.flac",
                "trk_bad",
                Some(bad_checksum),
                &[],
            )
            .await;

        assert!(res.is_err());
        assert!(!cache_manager.is_track_cached("trk_bad").await);
    }

    #[tokio::test]
    async fn test_cache_ignores_tmp_suffix_and_prefix_collisions() {
        let temp_dir = std::env::temp_dir().join(format!(
            "aria_cache_test_collision_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();

        // Write an in-progress temp file for trk_1 and a completed file for trk_10
        std::fs::write(temp_dir.join("trk_1.flac.tmp_999_1"), b"partial download").unwrap();
        std::fs::write(temp_dir.join("trk_10.flac"), b"different track").unwrap();

        let cache_manager = RemoteCacheManager::new(temp_dir.clone(), 5);
        assert_eq!(cache_manager.get_cached_path("trk_1").await, None);
        assert!(cache_manager.get_cached_path("trk_10").await.is_some());

        // Once the real trk_1.flac exists, it matches exactly
        std::fs::write(temp_dir.join("trk_1.flac"), b"real track 1").unwrap();
        let matched = cache_manager
            .get_cached_path("trk_1")
            .await
            .expect("should match trk_1.flac");
        assert_eq!(matched.file_name().and_then(|n| n.to_str()), Some("trk_1.flac"));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
