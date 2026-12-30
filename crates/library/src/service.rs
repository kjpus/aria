use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap, HashSet},
    fs::File as StdFile,
    io::BufReader,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        Arc,
    },
};

use aria_domain::{
    canonical_field_mapping_format, default_catalog_rules, log_diagnostic, AppEvent,
    AudioPropertiesSnapshot, CatalogRule, DiagnosticLogLevel, DiagnosticSubsystem,
    FieldExportRequest, FolderImportResult, LibraryEvent, LibraryFieldMapping, LibraryRoot,
    LibraryRootMode, LibraryRootUpdate, LibrarySnapshot, LibraryTracksDelta, ScanProgress,
    ScannedTrack, TagInventoryEntry, TrackTagEditRequest, TrackTagEditUpdate, PORTABLE_INDEX_DIR,
};
use chrono::Utc;
use lofty::{
    aac::AacFile,
    config::{ParseOptions, WriteOptions},
    file::{AudioFile, FileType, TaggedFile, TaggedFileExt},
    flac::FlacFile,
    id3::v2::Id3v2Tag,
    iff::{aiff::AiffFile, wav::WavFile},
    mp4::{Atom, AtomData, AtomIdent, Ilst, Mp4File},
    mpeg::MpegFile,
    ogg::{OggPictureStorage, OpusFile, SpeexFile, VorbisComments, VorbisFile},
    picture::{MimeType, Picture, PictureType},
    probe::Probe,
    properties::FileProperties,
    read_from_path,
    tag::{ItemKey, ItemValue, MergeTag, SplitTag, TagExt, TagItem, TagType},
};
use regex::Regex;
use sha2::{Digest, Sha256};
use tokio::{
    sync::{broadcast, Mutex, RwLock},
    task::spawn_blocking,
};
use walkdir::WalkDir;

use crate::{
    portable_index::{
        export_portable_index, import_portable_index_with_compiled_rules, load_portable_index_stats,
        path_belongs_to_root, portable_index_gz_path, portable_index_json_path, read_file_stat,
    },
    LibraryError,
};

const CONTENT_HASHED_ART_PREFIX: &str = "cover-";
static ART_TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Default)]
pub struct LibraryService {
    state: Arc<RwLock<LibrarySnapshot>>,
    write_lock: Arc<Mutex<()>>,
    pending_index_exports: Arc<std::sync::Mutex<HashSet<String>>>,
    index_export_lock: Arc<Mutex<()>>,
}

#[derive(Default)]
struct InventoryAccumulator {
    occurrences: u64,
    example_values: Vec<String>,
}

struct ScanArtifacts {
    tracks: Vec<ScannedTrack>,
    tag_inventory: Vec<TagInventoryEntry>,
    indexed_files: u64,
    root_index_timestamps: HashMap<String, String>,
}

struct IncrementalScanResult {
    artifacts: ScanArtifacts,
    new_tracks: u64,
    updated_tracks: u64,
    unchanged_tracks: u64,
    removed_tracks: u64,
    failed_files: u64,
    changed_paths: Vec<String>,
}

pub(crate) struct CompiledCatalogRule {
    regex: Regex,
    composer_hints: Vec<String>,
    is_single_letter_label: bool,
}

const CATALOG_TITLE_SOURCE_TAGS: &[&str] = &["TITLE", "©NAM", "TIT2", "INAM", "NAME"];
const CATALOG_WORK_SOURCE_TAGS: &[&str] = &["WORK", "©WRK", "TIT1", "----:com.apple.iTunes:WORK"];
const CATALOG_ALBUM_SOURCE_TAGS: &[&str] = &["ALBUM", "©ALB", "TALB", "IPRD"];
const CATALOG_SOURCE_TAG_TIERS: &[&[&str]] = &[
    CATALOG_TITLE_SOURCE_TAGS,
    CATALOG_WORK_SOURCE_TAGS,
    CATALOG_ALBUM_SOURCE_TAGS,
];
const COMPOSER_SOURCE_TAGS: &[&str] = &[
    "COMPOSER",
    "©WRT",
    "TCOM",
    "IMUS",
    "WORKCOMPOSER",
    "COMPOSERSORT",
    "----:com.apple.iTunes:COMPOSER",
];

fn remap_tracks_preserving_synthetic_fields(
    tracks: &mut [ScannedTrack],
    mappings: &[LibraryFieldMapping],
    catalog_rules: &[CompiledCatalogRule],
) {
    for track in tracks {
        if track.raw_tags.is_empty() {
            continue;
        }
        let album_path = track.mapped_fields.get("album_path").cloned();
        track.mapped_fields =
            map_fields(&track.raw_tags, mappings, &track.audio.format, catalog_rules);
        if let Some(ap) = album_path {
            track.mapped_fields.insert("album_path".to_string(), ap);
        }
    }
}

impl LibraryService {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_snapshot(mut snapshot: LibrarySnapshot) -> Self {
        snapshot.is_scanning = false;
        if snapshot.catalog_rules.is_empty() {
            snapshot.catalog_rules = default_catalog_rules();
        }

        let mappings = snapshot.field_mappings.clone();
        let catalog_rules = compile_catalog_rules(&snapshot.catalog_rules);
        remap_tracks_preserving_synthetic_fields(&mut snapshot.tracks, &mappings, &catalog_rules);

        Self {
            state: Arc::new(RwLock::new(snapshot)),
            write_lock: Arc::new(Mutex::new(())),
            pending_index_exports: Arc::new(std::sync::Mutex::new(HashSet::new())),
            index_export_lock: Arc::new(Mutex::new(())),
        }
    }

    pub fn snapshot_now(&self) -> LibrarySnapshot {
        self.state
            .try_read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    pub fn roots_now(&self) -> Vec<LibraryRoot> {
        self.state
            .try_read()
            .map(|guard| guard.roots.clone())
            .unwrap_or_default()
    }

    pub fn track_by_id_now(&self, track_id: &str) -> Option<ScannedTrack> {
        self.state.try_read().ok().and_then(|guard| {
            guard
                .tracks
                .iter()
                .find(|track| track.id == track_id)
                .cloned()
        })
    }

    pub async fn snapshot(&self) -> LibrarySnapshot {
        self.state.read().await.clone()
    }

    pub async fn track_by_id(&self, track_id: &str) -> Option<ScannedTrack> {
        self.state
            .read()
            .await
            .tracks
            .iter()
            .find(|track| track.id == track_id)
            .cloned()
    }

    pub async fn find_local_equivalent_path(&self, remote_track_id: &str) -> Option<String> {
        let state = self.state.read().await;
        let remote_meta = state.tracks.iter().find(|t| t.id == remote_track_id)?;
        state
            .tracks
            .iter()
            .find(|t| {
                !t.path.starts_with("remote://")
                    && (t.file_name == remote_meta.file_name
                        || (t.mapped_fields.get("title") == remote_meta.mapped_fields.get("title")
                            && t.mapped_fields.get("album")
                                == remote_meta.mapped_fields.get("album")
                            && t.mapped_fields.get("track_number")
                                == remote_meta.mapped_fields.get("track_number")
                            && t.mapped_fields.get("disk_number")
                                == remote_meta.mapped_fields.get("disk_number")))
                    && Path::new(&t.path).exists()
            })
            .map(|t| t.path.clone())
    }

    pub async fn add_root(&self, path: String) -> Result<LibrarySnapshot, LibraryError> {
        self.add_root_with_options(path, LibraryRootMode::LocalScan, None)
            .await
    }

    pub async fn add_root_with_options(
        &self,
        path: String,
        mode: LibraryRootMode,
        export_index: Option<bool>,
    ) -> Result<LibrarySnapshot, LibraryError> {
        let normalized = normalize_root_path(&path);
        if normalized.is_empty() {
            return Err(LibraryError::EmptyRoot);
        }

        let label = Path::new(&normalized)
            .file_name()
            .and_then(|segment| segment.to_str())
            .map(|segment| segment.to_string())
            .unwrap_or_else(|| normalized.clone());

        let effective_export_index = match mode {
            LibraryRootMode::LocalScan => export_index.unwrap_or(true),
            LibraryRootMode::PortableIndex => false,
        };

        let mut state = self.state.write().await;
        if state
            .roots
            .iter()
            .any(|root| root_paths_equal(&root.path, &normalized))
        {
            return Err(LibraryError::DuplicateRoot);
        }

        state.roots.push(LibraryRoot {
            path: normalized,
            label,
            mode,
            export_index: effective_export_index,
            index_updated_at: None,
        });

        Ok(state.clone())
    }

    pub async fn update_root(
        &self,
        update: LibraryRootUpdate,
    ) -> Result<LibrarySnapshot, LibraryError> {
        let normalized = normalize_root_path(&update.path);
        let mut state = self.state.write().await;
        if state.is_scanning {
            return Err(LibraryError::AlreadyScanning);
        }

        let Some(root) = state
            .roots
            .iter_mut()
            .find(|root| root_paths_equal(&root.path, &normalized))
        else {
            return Err(LibraryError::RootNotFound { path: update.path });
        };

        if let Some(new_mode) = update.mode {
            let prev_mode = root.mode;
            root.mode = new_mode;
            match new_mode {
                LibraryRootMode::PortableIndex => {
                    root.export_index = false;
                }
                LibraryRootMode::LocalScan => {
                    if prev_mode == LibraryRootMode::PortableIndex && update.export_index.is_none()
                    {
                        root.export_index = true;
                    }
                }
            }
        }

        if let Some(export_index) = update.export_index {
            root.export_index = match root.mode {
                LibraryRootMode::LocalScan => export_index,
                LibraryRootMode::PortableIndex => false,
            };
        }

        Ok(state.clone())
    }

    pub async fn remove_root(&self, path: String) -> LibrarySnapshot {
        let normalized = normalize_root_path(&path);
        let mut state = self.state.write().await;
        state
            .roots
            .retain(|root| !root_paths_equal(&root.path, &normalized));

        let remaining_roots: Vec<String> = state.roots.iter().map(|r| r.path.clone()).collect();
        state.tracks.retain(|track| {
            if track.path.starts_with("remote://") {
                return true;
            }
            if !path_belongs_to_root(&normalized, &track.path) {
                return true;
            }
            remaining_roots
                .iter()
                .any(|other_root| path_belongs_to_root(other_root, &track.path))
        });

        state.tag_inventory = build_tag_inventory(&state.tracks);
        state.indexed_files = state.tracks.len() as u64;
        state.clone()
    }

    pub async fn clear(&self) -> LibrarySnapshot {
        let mut state = self.state.write().await;
        state.is_scanning = false;
        state.roots.clear();
        state.indexed_files = 0;
        state.last_scan_at = None;
        state.tag_inventory.clear();
        state.tracks.clear();
        state.clone()
    }

    pub async fn merge_remote_tracks(
        &self,
        mut remote_tracks: Vec<ScannedTrack>,
    ) -> LibrarySnapshot {
        let mut state = self.state.write().await;

        let mappings = state.field_mappings.clone();
        let catalog_rules = compile_catalog_rules(&state.catalog_rules);
        remap_tracks_preserving_synthetic_fields(&mut remote_tracks, &mappings, &catalog_rules);

        // For any remote album folders being refreshed, prune superseded remote track IDs
        // (e.g. tracks whose title/composer/album changed on another device).
        let mut refreshed_folders: HashSet<String> = HashSet::new();
        let mut incoming_ids: HashSet<String> = HashSet::new();
        for track in &remote_tracks {
            incoming_ids.insert(track.id.clone());
            if track.path.starts_with("remote://") {
                if let Some((folder, _)) = track.path.rsplit_once('/') {
                    refreshed_folders.insert(folder.to_string());
                }
            }
        }
        if !refreshed_folders.is_empty() {
            state.tracks.retain(|existing| {
                if existing.path.starts_with("remote://") {
                    if let Some((folder, _)) = existing.path.rsplit_once('/') {
                        if refreshed_folders.contains(folder) && !incoming_ids.contains(&existing.id)
                        {
                            return false;
                        }
                    }
                }
                true
            });
        }

        let mut track_indices: HashMap<String, usize> = state
            .tracks
            .iter()
            .enumerate()
            .map(|(i, t)| (t.id.clone(), i))
            .collect();

        for new_track in remote_tracks {
            if let Some(&pos) = track_indices.get(&new_track.id) {
                if state.tracks[pos].path.starts_with("remote://") {
                    state.tracks[pos] = new_track;
                }
            } else {
                let new_pos = state.tracks.len();
                track_indices.insert(new_track.id.clone(), new_pos);
                state.tracks.push(new_track);
            }
        }
        state.tag_inventory = build_tag_inventory(&state.tracks);
        state.indexed_files = state.tracks.len() as u64;
        state.clone()
    }

    pub async fn remove_remote_tracks_for_target(&self, target_id: &str) -> LibrarySnapshot {
        let prefix = format!("remote://{target_id}/");
        let mut state = self.state.write().await;
        state.tracks.retain(|t| !t.path.starts_with(&prefix));
        state.tag_inventory = build_tag_inventory(&state.tracks);
        state.indexed_files = state.tracks.len() as u64;
        state.clone()
    }

    pub async fn prune_remote_tracks_not_in_folders(
        &self,
        target_id: &str,
        valid_folders: &HashSet<String>,
    ) -> (LibrarySnapshot, Vec<String>) {
        let prefix = format!("remote://{target_id}/");
        let mut state = self.state.write().await;
        let mut removed_ids = Vec::new();
        state.tracks.retain(|t| {
            if let Some(rel) = t.path.strip_prefix(&prefix) {
                let folder_key = match rel.rsplit_once('/') {
                    Some((folder, _)) => folder,
                    None => rel,
                };
                if valid_folders.contains(folder_key) {
                    return true;
                }
                removed_ids.push(t.id.clone());
                false
            } else {
                true
            }
        });
        if !removed_ids.is_empty() {
            state.tag_inventory = build_tag_inventory(&state.tracks);
            state.indexed_files = state.tracks.len() as u64;
        }
        (state.clone(), removed_ids)
    }

    pub async fn update_track_path(&self, track_id: &str, new_path: &str) {
        let mut state = self.state.write().await;
        if let Some(track) = state.tracks.iter_mut().find(|t| t.id == track_id) {
            track.path = new_path.to_string();
        }
    }

    pub async fn set_field_mappings(&self, mappings: Vec<LibraryFieldMapping>) -> LibrarySnapshot {
        let mut state = self.state.write().await;
        state.field_mappings = mappings
            .into_iter()
            .filter(|mapping| !mapping.key.trim().is_empty() && !mapping.label.trim().is_empty())
            .map(|mut mapping| {
                mapping.format = canonical_field_mapping_format(&mapping.format);
                mapping.tag_priorities = mapping
                    .tag_priorities
                    .into_iter()
                    .map(|tag| normalize_tag_name(&tag))
                    .filter(|tag| !tag.is_empty())
                    .collect();
                mapping
            })
            .collect();

        let mappings = state.field_mappings.clone();
        let catalog_rules = compile_catalog_rules(&state.catalog_rules);
        remap_tracks_preserving_synthetic_fields(&mut state.tracks, &mappings, &catalog_rules);

        state.clone()
    }

    pub async fn set_catalog_rules(
        &self,
        rules: Vec<CatalogRule>,
    ) -> Result<LibrarySnapshot, LibraryError> {
        let sanitized_rules = sanitize_catalog_rules(rules);
        validate_catalog_rules(&sanitized_rules)?;

        let mut state = self.state.write().await;
        state.catalog_rules = sanitized_rules;

        let mappings = state.field_mappings.clone();
        let catalog_rules = compile_catalog_rules(&state.catalog_rules);
        remap_tracks_preserving_synthetic_fields(&mut state.tracks, &mappings, &catalog_rules);

        Ok(state.clone())
    }

    pub async fn start_scan(
        &self,
        events: broadcast::Sender<AppEvent>,
    ) -> Result<(), LibraryError> {
        self.start_scan_with_options(events, false).await
    }

    pub async fn start_scan_with_options(
        &self,
        events: broadcast::Sender<AppEvent>,
        force_full: bool,
    ) -> Result<(), LibraryError> {
        let mut state = self.state.write().await;
        if state.is_scanning {
            return Err(LibraryError::AlreadyScanning);
        }

        state.is_scanning = true;
        let started_snapshot = state.clone();
        let roots = state.roots.clone();
        let existing_tracks = state.tracks.clone();
        let mappings = state.field_mappings.clone();
        let catalog_rules = state.catalog_rules.clone();
        drop(state);

        let _ = events.send(AppEvent::Library(LibraryEvent::SnapshotChanged(
            started_snapshot,
        )));

        let state = self.state.clone();
        tokio::spawn(async move {
            let cache_root = album_art_cache_root();

            let progress_events = events.clone();
            let scan_result = spawn_blocking(move || {
                scan_library_mixed(
                    &roots,
                    &existing_tracks,
                    &mappings,
                    &catalog_rules,
                    &cache_root,
                    &progress_events,
                    force_full,
                )
            })
            .await;

            match scan_result {
                Ok(Ok(artifacts)) => {
                    let completed_snapshot = {
                        let mut state = state.write().await;
                        for root in &mut state.roots {
                            if let Some(ts) = artifacts
                                .root_index_timestamps
                                .get(&canonical_path_dedupe_key(Path::new(&root.path)))
                            {
                                root.index_updated_at = Some(ts.clone());
                            }
                        }

                        let has_remote =
                            state.tracks.iter().any(|t| t.path.starts_with("remote://"));
                        let (final_tracks, final_inventory, final_count) = if has_remote {
                            let mut combined_tracks = artifacts.tracks;
                            for track in &state.tracks {
                                if track.path.starts_with("remote://")
                                    && !combined_tracks.iter().any(|t| t.id == track.id)
                                {
                                    combined_tracks.push(track.clone());
                                }
                            }
                            let count = combined_tracks.len() as u64;
                            let inv = build_tag_inventory(&combined_tracks);
                            (combined_tracks, inv, count)
                        } else {
                            (
                                artifacts.tracks,
                                artifacts.tag_inventory,
                                artifacts.indexed_files,
                            )
                        };

                        state.is_scanning = false;
                        state.indexed_files = final_count;
                        state.last_scan_at = Some(Utc::now().to_rfc3339());
                        state.tag_inventory = final_inventory;
                        state.tracks = final_tracks;
                        state.clone()
                    };

                    let _ = events.send(AppEvent::Library(LibraryEvent::SnapshotChanged(
                        completed_snapshot,
                    )));
                }
                _ => {
                    let failed_snapshot = {
                        let mut state = state.write().await;
                        state.is_scanning = false;
                        state.clone()
                    };

                    let _ = events.send(AppEvent::Library(LibraryEvent::SnapshotChanged(
                        failed_snapshot,
                    )));
                }
            }
        });

        Ok(())
    }

    /// Scans (for `LocalScan`, incrementally by default) or imports from portable index
    /// (for `PortableIndex`) a single root, merging its tracks into the existing library
    /// without rescanning other roots.
    pub async fn refresh_root(
        &self,
        path: String,
        events: broadcast::Sender<AppEvent>,
    ) -> Result<(), LibraryError> {
        self.refresh_root_with_options(path, events, false).await
    }

    pub async fn refresh_root_with_options(
        &self,
        path: String,
        events: broadcast::Sender<AppEvent>,
        force_full: bool,
    ) -> Result<(), LibraryError> {
        let normalized = normalize_root_path(&path);
        let mut state = self.state.write().await;
        if state.is_scanning {
            return Err(LibraryError::AlreadyScanning);
        }

        let Some(target_root) = state
            .roots
            .iter()
            .find(|root| root_paths_equal(&root.path, &normalized))
            .cloned()
        else {
            return Err(LibraryError::RootNotFound { path });
        };

        // Fail fast before setting is_scanning if a PortableIndex root has no index file on disk.
        if target_root.mode == LibraryRootMode::PortableIndex {
            let root_path = Path::new(&target_root.path);
            if !portable_index_gz_path(root_path).is_file()
                && !portable_index_json_path(root_path).is_file()
            {
                return Err(LibraryError::PortableIndexNotFound {
                    path: target_root.path,
                });
            }
        }

        state.is_scanning = true;
        let started_snapshot = state.clone();
        let existing_tracks = state.tracks.clone();
        let mappings = state.field_mappings.clone();
        let catalog_rules = state.catalog_rules.clone();
        drop(state);

        let _ = events.send(AppEvent::Library(LibraryEvent::SnapshotChanged(
            started_snapshot,
        )));

        let state = self.state.clone();
        tokio::spawn(async move {
            let cache_root = album_art_cache_root();
            let progress_events = events.clone();
            let root_for_task = target_root.clone();

            let refresh_result = spawn_blocking(move || {
                refresh_single_root(
                    &root_for_task,
                    &existing_tracks,
                    &mappings,
                    &catalog_rules,
                    &cache_root,
                    &progress_events,
                    force_full,
                )
            })
            .await;

            match refresh_result {
                Ok(Ok((root_tracks, updated_index_ts))) => {
                    let completed_snapshot = {
                        let mut state = state.write().await;

                        if let Some(ts) = updated_index_ts {
                            if let Some(root) = state
                                .roots
                                .iter_mut()
                                .find(|r| root_paths_equal(&r.path, &target_root.path))
                            {
                                root.index_updated_at = Some(ts);
                            }
                        }

                        let other_roots: Vec<String> = state
                            .roots
                            .iter()
                            .filter(|r| !root_paths_equal(&r.path, &target_root.path))
                            .map(|r| r.path.clone())
                            .collect();

                        // Keep all remote:// tracks and tracks outside target_root (or covered by another root)
                        let mut merged: Vec<ScannedTrack> = state
                            .tracks
                            .iter()
                            .filter(|track| {
                                if track.path.starts_with("remote://") {
                                    return true;
                                }
                                if !path_belongs_to_root(&target_root.path, &track.path) {
                                    return true;
                                }
                                other_roots
                                    .iter()
                                    .any(|other| path_belongs_to_root(other, &track.path))
                            })
                            .cloned()
                            .collect();

                        let mut seen_local_keys: HashSet<String> = merged
                            .iter()
                            .filter(|t| !t.path.starts_with("remote://"))
                            .map(|t| canonical_path_dedupe_key(Path::new(&t.path)))
                            .collect();

                        for track in root_tracks {
                            let key = canonical_path_dedupe_key(Path::new(&track.path));
                            if seen_local_keys.insert(key) {
                                merged.push(track);
                            } else if let Some(existing) = merged.iter_mut().find(|t| {
                                !t.path.starts_with("remote://")
                                    && canonical_path_dedupe_key(Path::new(&t.path))
                                        == canonical_path_dedupe_key(Path::new(&track.path))
                            }) {
                                *existing = track;
                            }
                        }

                        merged.sort_by(|left, right| left.path.cmp(&right.path));
                        let tag_inventory = build_tag_inventory(&merged);
                        let indexed_files = merged.len() as u64;

                        state.is_scanning = false;
                        state.indexed_files = indexed_files;
                        state.last_scan_at = Some(Utc::now().to_rfc3339());
                        state.tag_inventory = tag_inventory;
                        state.tracks = merged;
                        state.clone()
                    };

                    let _ = events.send(AppEvent::Library(LibraryEvent::SnapshotChanged(
                        completed_snapshot,
                    )));
                }
                Ok(Err(err)) => {
                    log_diagnostic(
                        DiagnosticSubsystem::Storage,
                        DiagnosticLogLevel::Error,
                        format!(
                            "Failed to refresh library directory '{}': {err}",
                            target_root.path
                        ),
                        None,
                    );
                    let failed_snapshot = {
                        let mut state = state.write().await;
                        state.is_scanning = false;
                        state.clone()
                    };

                    let _ = events.send(AppEvent::Library(LibraryEvent::SnapshotChanged(
                        failed_snapshot,
                    )));
                }
                Err(_) => {
                    let failed_snapshot = {
                        let mut state = state.write().await;
                        state.is_scanning = false;
                        state.clone()
                    };

                    let _ = events.send(AppEvent::Library(LibraryEvent::SnapshotChanged(
                        failed_snapshot,
                    )));
                }
            }
        });

        Ok(())
    }

    /// Incrementally scans a single subfolder inside an existing `LocalScan` library root
    /// and merges its tracks without walking or rescanning the rest of the library.
    pub async fn import_folder(
        &self,
        path: String,
        events: Option<broadcast::Sender<AppEvent>>,
    ) -> Result<FolderImportResult, LibraryError> {
        let cache_root = album_art_cache_root();
        self.import_folder_with_cache_root(path, cache_root, events)
            .await
    }

    async fn import_folder_with_cache_root(
        &self,
        path: String,
        cache_root: PathBuf,
        events: Option<broadcast::Sender<AppEvent>>,
    ) -> Result<FolderImportResult, LibraryError> {
        let normalized = normalize_root_path(&path);
        if normalized.is_empty() || !Path::new(&normalized).is_dir() {
            return Err(LibraryError::InvalidFolderPath { path });
        }

        let _write_guard = self.write_lock.lock().await;

        let (started_snapshot, existing_tracks, mappings, catalog_rules, covering_local_roots) = {
            let mut state = self.state.write().await;
            if state.is_scanning {
                return Err(LibraryError::AlreadyScanning);
            }

            let covering_local_roots: Vec<LibraryRoot> = state
                .roots
                .iter()
                .filter(|root| {
                    root.mode == LibraryRootMode::LocalScan
                        && folder_within_root(&root.path, &normalized)
                })
                .cloned()
                .collect();

            if covering_local_roots.is_empty() {
                if let Some(indexed_root) = state.roots.iter().find(|root| {
                    root.mode == LibraryRootMode::PortableIndex
                        && folder_within_root(&root.path, &normalized)
                }) {
                    return Err(LibraryError::PortableIndexReadOnly {
                        path: indexed_root.path.clone(),
                    });
                }
                return Err(LibraryError::FolderOutsideRoots { path: normalized });
            }

            state.is_scanning = true;
            (
                state.clone(),
                state.tracks.clone(),
                state.field_mappings.clone(),
                state.catalog_rules.clone(),
                covering_local_roots,
            )
        };

        if let Some(ref tx) = events {
            let _ = tx.send(AppEvent::Library(LibraryEvent::SnapshotChanged(
                started_snapshot,
            )));
        }

        let folder_root = LibraryRoot {
            path: normalized.clone(),
            label: Path::new(&normalized)
                .file_name()
                .and_then(|segment| segment.to_str())
                .map(|segment| segment.to_string())
                .unwrap_or_else(|| normalized.clone()),
            mode: LibraryRootMode::LocalScan,
            export_index: false,
            index_updated_at: None,
        };
        let progress_events = events.clone();
        let stat_roots = covering_local_roots.clone();

        let scan_result = spawn_blocking(move || {
            scan_library_incremental(
                std::slice::from_ref(&folder_root),
                &existing_tracks,
                &mappings,
                &catalog_rules,
                &cache_root,
                progress_events.as_ref(),
                "importing-folder",
                false,
                &stat_roots,
            )
        })
        .await;

        let incremental = match scan_result {
            Ok(Ok(res)) => res,
            Ok(Err(err)) => {
                let failed_snapshot = {
                    let mut state = self.state.write().await;
                    state.is_scanning = false;
                    state.clone()
                };
                if let Some(ref tx) = events {
                    let _ = tx.send(AppEvent::Library(LibraryEvent::SnapshotChanged(
                        failed_snapshot,
                    )));
                }
                return Err(err);
            }
            Err(_) => {
                let failed_snapshot = {
                    let mut state = self.state.write().await;
                    state.is_scanning = false;
                    state.clone()
                };
                if let Some(ref tx) = events {
                    let _ = tx.send(AppEvent::Library(LibraryEvent::SnapshotChanged(
                        failed_snapshot,
                    )));
                }
                return Err(LibraryError::ScanFailure);
            }
        };

        let folder_tracks = incremental.artifacts.tracks;
        let has_changes = incremental.new_tracks > 0
            || incremental.updated_tracks > 0
            || incremental.removed_tracks > 0;

        {
            let mut state = self.state.write().await;
            let mut merged: Vec<ScannedTrack> = state
                .tracks
                .iter()
                .filter(|track| {
                    if track.path.starts_with("remote://") {
                        return true;
                    }
                    !path_belongs_to_root(&normalized, &track.path)
                })
                .cloned()
                .collect();

            let mut seen_local_keys: HashSet<String> = merged
                .iter()
                .filter(|t| !t.path.starts_with("remote://"))
                .map(|t| canonical_path_dedupe_key(Path::new(&t.path)))
                .collect();

            for track in folder_tracks {
                let key = canonical_path_dedupe_key(Path::new(&track.path));
                if seen_local_keys.insert(key) {
                    merged.push(track);
                } else if let Some(existing) = merged.iter_mut().find(|t| {
                    !t.path.starts_with("remote://")
                        && canonical_path_dedupe_key(Path::new(&t.path))
                            == canonical_path_dedupe_key(Path::new(&track.path))
                }) {
                    *existing = track;
                }
            }

            merged.sort_by(|left, right| left.path.cmp(&right.path));
            let tag_inventory = build_tag_inventory(&merged);
            let indexed_files = merged.len() as u64;

            state.is_scanning = false;
            state.indexed_files = indexed_files;
            state.last_scan_at = Some(Utc::now().to_rfc3339());
            state.tag_inventory = tag_inventory;
            state.tracks = merged;
        }

        if has_changes {
            self.schedule_auto_export_roots_covering_folder(&normalized)
                .await;
        }

        let completed_snapshot = self.state.read().await.clone();
        if let Some(ref tx) = events {
            let _ = tx.send(AppEvent::Library(LibraryEvent::SnapshotChanged(
                completed_snapshot.clone(),
            )));
        }

        Ok(FolderImportResult {
            snapshot: completed_snapshot,
            folder_path: normalized,
            imported_tracks: incremental.new_tracks,
            updated_tracks: incremental.updated_tracks,
            unchanged_tracks: incremental.unchanged_tracks,
            removed_tracks: incremental.removed_tracks,
            failed_files: incremental.failed_files,
        })
    }

    /// Exports `_aria_index/index.json.gz` and deduplicated artwork for a single `LocalScan` root.
    pub async fn export_root_index(&self, path: String) -> Result<LibrarySnapshot, LibraryError> {
        let normalized = normalize_root_path(&path);
        let _write_guard = self.write_lock.lock().await;
        let snapshot = self.state.read().await.clone();
        if snapshot.is_scanning {
            return Err(LibraryError::AlreadyScanning);
        }

        let Some(root) = snapshot
            .roots
            .iter()
            .find(|r| root_paths_equal(&r.path, &normalized))
            .cloned()
        else {
            return Err(LibraryError::RootNotFound { path });
        };

        if root.mode == LibraryRootMode::PortableIndex {
            return Err(LibraryError::PortableIndexReadOnly { path: root.path });
        }

        let root_path_buf = PathBuf::from(&root.path);
        let tracks = snapshot.tracks.clone();
        let result = spawn_blocking(move || export_portable_index(&root_path_buf, &tracks))
            .await
            .map_err(|_| LibraryError::PortableIndexWriteFailure {
                path: root.path.clone(),
                message: "portable index export worker panicked".into(),
            })??;

        let mut state = self.state.write().await;
        if let Some(stored_root) = state
            .roots
            .iter_mut()
            .find(|r| root_paths_equal(&r.path, &root.path))
        {
            stored_root.index_updated_at = Some(result.generated_at);
        }

        Ok(state.clone())
    }

    pub async fn read_track_raw_tags(
        &self,
        path: String,
    ) -> Result<BTreeMap<String, Vec<String>>, LibraryError> {
        let requested_path = PathBuf::from(path);
        spawn_blocking(move || read_raw_tags_from_path(&requested_path))
            .await
            .map_err(|_| LibraryError::TrackReadFailure)?
    }

    pub async fn export_field_to_tag(
        &self,
        request: FieldExportRequest,
    ) -> Result<LibrarySnapshot, LibraryError> {
        let track_paths = dedupe_preserve_order(
            request
                .track_paths
                .into_iter()
                .map(|path| path.trim().to_string())
                .filter(|path| !path.is_empty())
                .collect(),
        );
        let field_key = request.field_key.trim().to_string();
        let tag_name = request.tag_name.trim().to_string();

        if track_paths.is_empty() {
            return Err(LibraryError::EmptyFieldExportSelection);
        }

        if field_key.is_empty() {
            return Err(LibraryError::InvalidFieldExportField);
        }

        if tag_name.is_empty() {
            return Err(LibraryError::InvalidFieldExportTag);
        }

        let _write_guard = self.write_lock.lock().await;

        let (track_lookup, mappings, compiled_catalog_rules) = {
            let state = self.state.read().await;
            if state.is_scanning {
                return Err(LibraryError::AlreadyScanning);
            }
            ensure_tracks_writable(&state.roots, &track_paths)?;

            let field_exists = state
                .field_mappings
                .iter()
                .any(|mapping| mapping.key == field_key)
                || state
                    .tracks
                    .iter()
                    .any(|track| track.mapped_fields.contains_key(&field_key));

            if !field_exists {
                return Err(LibraryError::InvalidFieldExportField);
            }

            let target_set: HashSet<&str> = track_paths.iter().map(String::as_str).collect();
            let lookup = state
                .tracks
                .iter()
                .filter(|track| target_set.contains(track.path.as_str()))
                .map(|track| (track.path.clone(), track.clone()))
                .collect::<HashMap<_, _>>();
            (
                lookup,
                state.field_mappings.clone(),
                compile_catalog_rules(&state.catalog_rules),
            )
        };
        let cache_root = album_art_cache_root();

        let (updated_tracks, batch_error) = spawn_blocking(move || {
            export_field_to_tag_from_tracks(
                &track_lookup,
                &track_paths,
                &field_key,
                &tag_name,
                &mappings,
                &compiled_catalog_rules,
                &cache_root,
            )
        })
        .await
        .map_err(|_| LibraryError::FieldExportRefreshFailure)?;

        if !updated_tracks.is_empty() {
            let updated_paths: Vec<String> =
                updated_tracks.iter().map(|track| track.path.clone()).collect();
            let updated_track_lookup = updated_tracks
                .into_iter()
                .map(|track| (track.path.clone(), track))
                .collect::<HashMap<_, _>>();

            {
                let mut state = self.state.write().await;
                for track in &mut state.tracks {
                    if let Some(updated) = updated_track_lookup.get(&track.path) {
                        *track = updated.clone();
                    }
                }
                state.tag_inventory = build_tag_inventory(&state.tracks);
            }

            self.schedule_auto_export_affected_roots(&updated_paths)
                .await;
        }

        if let Some(err) = batch_error {
            return Err(err);
        }

        Ok(self.state.read().await.clone())
    }

    pub async fn edit_track_tags(
        &self,
        request: TrackTagEditRequest,
    ) -> Result<LibrarySnapshot, LibraryError> {
        let track_paths = dedupe_preserve_order(
            request
                .track_paths
                .into_iter()
                .map(|path| path.trim().to_string())
                .filter(|path| !path.is_empty())
                .collect(),
        );

        if track_paths.is_empty() {
            return Err(LibraryError::EmptyTrackTagEditSelection);
        }

        let updates = sanitize_track_tag_edit_updates(request.updates)?;
        let _write_guard = self.write_lock.lock().await;
        if updates.is_empty() {
            return Ok(self.state.read().await.clone());
        }

        let (track_lookup, mappings, compiled_catalog_rules) = {
            let state = self.state.read().await;
            if state.is_scanning {
                return Err(LibraryError::AlreadyScanning);
            }
            ensure_tracks_writable(&state.roots, &track_paths)?;

            let target_set: HashSet<&str> = track_paths.iter().map(String::as_str).collect();
            let lookup = state
                .tracks
                .iter()
                .filter(|track| target_set.contains(track.path.as_str()))
                .map(|track| (track.path.clone(), track.clone()))
                .collect::<HashMap<_, _>>();
            (
                lookup,
                state.field_mappings.clone(),
                compile_catalog_rules(&state.catalog_rules),
            )
        };
        let cache_root = album_art_cache_root();

        let (updated_tracks, batch_error) = spawn_blocking(move || {
            edit_track_tags_from_tracks(
                &track_lookup,
                &track_paths,
                &updates,
                &mappings,
                &compiled_catalog_rules,
                &cache_root,
            )
        })
        .await
        .map_err(|_| LibraryError::FieldExportRefreshFailure)?;

        if !updated_tracks.is_empty() {
            let updated_paths: Vec<String> =
                updated_tracks.iter().map(|track| track.path.clone()).collect();
            let updated_track_lookup = updated_tracks
                .into_iter()
                .map(|track| (track.path.clone(), track))
                .collect::<HashMap<_, _>>();

            {
                let mut state = self.state.write().await;
                for track in &mut state.tracks {
                    if let Some(updated) = updated_track_lookup.get(&track.path) {
                        *track = updated.clone();
                    }
                }
                state.tag_inventory = build_tag_inventory(&state.tracks);
            }

            self.schedule_auto_export_affected_roots(&updated_paths)
                .await;
        }

        if let Some(err) = batch_error {
            return Err(err);
        }

        Ok(self.state.read().await.clone())
    }

    pub async fn rescan_tracks(
        &self,
        track_paths: Vec<String>,
    ) -> Result<LibraryTracksDelta, LibraryError> {
        let cache_root = album_art_cache_root();
        self.rescan_tracks_with_cache_root(track_paths, cache_root)
            .await
    }

    async fn rescan_tracks_with_cache_root(
        &self,
        track_paths: Vec<String>,
        cache_root: PathBuf,
    ) -> Result<LibraryTracksDelta, LibraryError> {
        let track_paths = dedupe_preserve_order(
            track_paths
                .into_iter()
                .map(|path| path.trim().to_string())
                .filter(|path| !path.is_empty() && !path.starts_with("remote://"))
                .collect(),
        );

        if track_paths.is_empty() {
            return Err(LibraryError::EmptyRescanSelection);
        }

        let _write_guard = self.write_lock.lock().await;
        let (existing_paths, mappings, compiled_catalog_rules) = {
            let state = self.state.read().await;
            if state.is_scanning {
                return Err(LibraryError::AlreadyScanning);
            }
            ensure_tracks_writable(&state.roots, &track_paths)?;

            let target_set: HashSet<&str> = track_paths.iter().map(String::as_str).collect();
            let existing = state
                .tracks
                .iter()
                .filter(|track| target_set.contains(track.path.as_str()))
                .map(|track| track.path.clone())
                .collect::<HashSet<_>>();
            (
                existing,
                state.field_mappings.clone(),
                compile_catalog_rules(&state.catalog_rules),
            )
        };

        let (updated_tracks, batch_error) = spawn_blocking(move || {
            rescan_tracks_from_disk(
                &existing_paths,
                &track_paths,
                &mappings,
                &compiled_catalog_rules,
                &cache_root,
            )
        })
        .await
        .map_err(|_| LibraryError::ScanFailure)?;

        let mut tag_inventory = Vec::new();
        if !updated_tracks.is_empty() {
            let updated_paths: Vec<String> =
                updated_tracks.iter().map(|track| track.path.clone()).collect();
            let updated_track_lookup = updated_tracks
                .iter()
                .map(|track| (track.path.clone(), track.clone()))
                .collect::<HashMap<_, _>>();

            {
                let mut state = self.state.write().await;
                for track in &mut state.tracks {
                    if let Some(updated) = updated_track_lookup.get(&track.path) {
                        *track = updated.clone();
                    }
                }
                state.tag_inventory = build_tag_inventory(&state.tracks);
                tag_inventory = state.tag_inventory.clone();
            }

            self.schedule_auto_export_affected_roots(&updated_paths)
                .await;
        }

        if let Some(err) = batch_error {
            return Err(err);
        }

        Ok(LibraryTracksDelta {
            tracks: updated_tracks,
            tag_inventory,
        })
    }

    async fn schedule_auto_export_affected_roots(&self, updated_track_paths: &[String]) {
        if updated_track_paths.is_empty() {
            return;
        }

        let affected_root_paths: Vec<String> = {
            let state = self.state.read().await;
            state
                .roots
                .iter()
                .filter(|root| {
                    root.mode == LibraryRootMode::LocalScan
                        && root.export_index
                        && updated_track_paths
                            .iter()
                            .any(|tp| path_belongs_to_root(&root.path, tp))
                })
                .map(|root| root.path.clone())
                .collect()
        };

        self.spawn_background_index_exports(affected_root_paths);
    }

    async fn schedule_auto_export_roots_covering_folder(&self, folder_path: &str) {
        let affected_root_paths: Vec<String> = {
            let state = self.state.read().await;
            state
                .roots
                .iter()
                .filter(|root| {
                    root.mode == LibraryRootMode::LocalScan
                        && root.export_index
                        && folder_within_root(&root.path, folder_path)
                })
                .map(|root| root.path.clone())
                .collect()
        };

        self.spawn_background_index_exports(affected_root_paths);
    }

    fn spawn_background_index_exports(&self, root_paths: Vec<String>) {
        if root_paths.is_empty() {
            return;
        }

        let should_spawn = {
            let mut pending = self
                .pending_index_exports
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let was_empty = pending.is_empty();
            for path in root_paths {
                pending.insert(path);
            }
            was_empty
        };

        if !should_spawn {
            return;
        }

        let service = self.clone();
        tokio::spawn(async move {
            service.drain_pending_index_exports().await;
        });
    }

    async fn drain_pending_index_exports(&self) {
        let _guard = self.index_export_lock.lock().await;

        loop {
            let root_paths: Vec<String> = {
                let mut pending = self
                    .pending_index_exports
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if pending.is_empty() {
                    break;
                }
                pending.drain().collect()
            };

            let (active_roots, all_tracks) = {
                let state = self.state.read().await;
                let active: Vec<String> = state
                    .roots
                    .iter()
                    .filter(|root| {
                        root.mode == LibraryRootMode::LocalScan
                            && root.export_index
                            && root_paths
                                .iter()
                                .any(|queued| root_paths_equal(&root.path, queued))
                    })
                    .map(|root| root.path.clone())
                    .collect();
                if active.is_empty() {
                    continue;
                }
                (active, state.tracks.clone())
            };

            let updated_timestamps = spawn_blocking(move || {
                let mut timestamps: Vec<(String, String)> = Vec::new();
                for root_path in active_roots {
                    match export_portable_index(Path::new(&root_path), &all_tracks) {
                        Ok(res) => {
                            timestamps.push((root_path, res.generated_at));
                        }
                        Err(err) => {
                            log_diagnostic(
                                DiagnosticSubsystem::Storage,
                                DiagnosticLogLevel::Warn,
                                format!(
                                    "Skipped automatic portable index update for '{root_path}': {err}"
                                ),
                                None,
                            );
                        }
                    }
                }
                timestamps
            })
            .await
            .unwrap_or_default();

            if !updated_timestamps.is_empty() {
                let mut state = self.state.write().await;
                for (root_path, ts) in updated_timestamps {
                    if let Some(root) = state
                        .roots
                        .iter_mut()
                        .find(|r| root_paths_equal(&r.path, &root_path))
                    {
                        root.index_updated_at = Some(ts);
                    }
                }
            }
        }
    }

    #[cfg(test)]
    async fn flush_pending_index_exports(&self) {
        self.drain_pending_index_exports().await;
    }
}

fn folder_within_root(root_path: &str, folder_path: &str) -> bool {
    root_paths_equal(root_path, folder_path) || path_belongs_to_root(root_path, folder_path)
}

fn ensure_tracks_writable(
    roots: &[LibraryRoot],
    track_paths: &[String],
) -> Result<(), LibraryError> {
    for track_path in track_paths {
        let in_local_scan = roots.iter().any(|root| {
            root.mode == LibraryRootMode::LocalScan && path_belongs_to_root(&root.path, track_path)
        });
        if in_local_scan {
            continue;
        }
        if let Some(indexed_root) = roots.iter().find(|root| {
            root.mode == LibraryRootMode::PortableIndex
                && path_belongs_to_root(&root.path, track_path)
        }) {
            return Err(LibraryError::PortableIndexReadOnly {
                path: indexed_root.path.clone(),
            });
        }
    }
    Ok(())
}

fn scan_library_mixed(
    roots: &[LibraryRoot],
    existing_tracks: &[ScannedTrack],
    mappings: &[LibraryFieldMapping],
    catalog_rules: &[CatalogRule],
    cache_root: &Path,
    events: &broadcast::Sender<AppEvent>,
    force_full: bool,
) -> Result<ScanArtifacts, LibraryError> {
    let compiled_catalog_rules = compile_catalog_rules(catalog_rules);
    let local_roots: Vec<LibraryRoot> = roots
        .iter()
        .filter(|r| r.mode == LibraryRootMode::LocalScan)
        .cloned()
        .collect();
    let indexed_roots: Vec<LibraryRoot> = roots
        .iter()
        .filter(|r| r.mode == LibraryRootMode::PortableIndex)
        .cloned()
        .collect();

    let mut root_index_timestamps: HashMap<String, String> = HashMap::new();
    let mut combined_tracks: Vec<ScannedTrack> = Vec::new();
    let mut seen_keys: HashSet<String> = HashSet::new();

    // 1. Scan LocalScan roots (incrementally unless force_full is requested)
    if !local_roots.is_empty() {
        let local_scan = scan_library_incremental(
            &local_roots,
            existing_tracks,
            mappings,
            catalog_rules,
            cache_root,
            Some(events),
            "indexing",
            force_full,
            &local_roots,
        )?;
        let local_artifacts = local_scan.artifacts;

        for root in &local_roots {
            if root.export_index {
                let root_path = Path::new(&root.path);
                let index_missing = !portable_index_gz_path(root_path).is_file();
                let root_changed = local_scan
                    .changed_paths
                    .iter()
                    .any(|p| path_belongs_to_root(&root.path, p));

                if force_full || index_missing || root_changed {
                    match export_portable_index(root_path, &local_artifacts.tracks) {
                        Ok(res) => {
                            root_index_timestamps.insert(
                                canonical_path_dedupe_key(root_path),
                                res.generated_at,
                            );
                        }
                        Err(err) => {
                            log_diagnostic(
                                DiagnosticSubsystem::Storage,
                                DiagnosticLogLevel::Warn,
                                format!(
                                    "Could not export portable index for '{}': {err}",
                                    root.path
                                ),
                                None,
                            );
                        }
                    }
                }
            }
        }

        for track in local_artifacts.tracks {
            let key = canonical_path_dedupe_key(Path::new(&track.path));
            if seen_keys.insert(key) {
                combined_tracks.push(track);
            }
        }
    }

    // 2. Import PortableIndex roots without scanning audio files on disk
    for root in &indexed_roots {
        match import_portable_index_with_compiled_rules(
            Path::new(&root.path),
            mappings,
            &compiled_catalog_rules,
            cache_root,
            Some(events),
        ) {
            Ok(imported) => {
                root_index_timestamps.insert(
                    canonical_path_dedupe_key(Path::new(&root.path)),
                    imported.generated_at,
                );
                for track in imported.tracks {
                    let key = canonical_path_dedupe_key(Path::new(&track.path));
                    if seen_keys.insert(key) {
                        combined_tracks.push(track);
                    }
                }
            }
            Err(err) => {
                log_diagnostic(
                    DiagnosticSubsystem::Storage,
                    DiagnosticLogLevel::Warn,
                    format!(
                        "Could not refresh portable index for '{}' (keeping cached tracks): {err}",
                        root.path
                    ),
                    None,
                );
                // Preserve previously cached tracks for this root if the cloud drive is temporarily offline
                for track in existing_tracks {
                    if path_belongs_to_root(&root.path, &track.path) {
                        let key = canonical_path_dedupe_key(Path::new(&track.path));
                        if seen_keys.insert(key) {
                            combined_tracks.push(track.clone());
                        }
                    }
                }
            }
        }
    }

    combined_tracks.sort_by(|left, right| left.path.cmp(&right.path));
    let tag_inventory = build_tag_inventory(&combined_tracks);
    let indexed_files = combined_tracks.len() as u64;

    Ok(ScanArtifacts {
        tracks: combined_tracks,
        tag_inventory,
        indexed_files,
        root_index_timestamps,
    })
}

fn refresh_single_root(
    root: &LibraryRoot,
    existing_tracks: &[ScannedTrack],
    mappings: &[LibraryFieldMapping],
    catalog_rules: &[CatalogRule],
    cache_root: &Path,
    events: &broadcast::Sender<AppEvent>,
    force_full: bool,
) -> Result<(Vec<ScannedTrack>, Option<String>), LibraryError> {
    match root.mode {
        LibraryRootMode::LocalScan => {
            let scan = scan_library_incremental(
                std::slice::from_ref(root),
                existing_tracks,
                mappings,
                catalog_rules,
                cache_root,
                Some(events),
                "indexing",
                force_full,
                std::slice::from_ref(root),
            )?;
            let mut updated_ts = None;
            if root.export_index {
                let root_path = Path::new(&root.path);
                let index_missing = !portable_index_gz_path(root_path).is_file();
                let root_changed = !scan.changed_paths.is_empty();
                if force_full || index_missing || root_changed {
                    match export_portable_index(root_path, &scan.artifacts.tracks) {
                        Ok(res) => {
                            updated_ts = Some(res.generated_at);
                        }
                        Err(err) => {
                            log_diagnostic(
                                DiagnosticSubsystem::Storage,
                                DiagnosticLogLevel::Warn,
                                format!(
                                    "Could not export portable index for '{}': {err}",
                                    root.path
                                ),
                                None,
                            );
                        }
                    }
                }
            }
            Ok((scan.artifacts.tracks, updated_ts))
        }
        LibraryRootMode::PortableIndex => {
            let compiled = compile_catalog_rules(catalog_rules);
            let imported = import_portable_index_with_compiled_rules(
                Path::new(&root.path),
                mappings,
                &compiled,
                cache_root,
                Some(events),
            )?;
            Ok((imported.tracks, Some(imported.generated_at)))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn scan_library_incremental(
    roots: &[LibraryRoot],
    existing_tracks: &[ScannedTrack],
    mappings: &[LibraryFieldMapping],
    catalog_rules: &[CatalogRule],
    cache_root: &Path,
    events: Option<&broadcast::Sender<AppEvent>>,
    phase: &str,
    force_full: bool,
    portable_stat_roots: &[LibraryRoot],
) -> Result<IncrementalScanResult, LibraryError> {
    let compiled_catalog_rules = compile_catalog_rules(catalog_rules);
    let audio_files = discover_audio_files(roots);
    let discovered_files = audio_files.len() as u64;

    let mut existing_by_key: HashMap<String, &ScannedTrack> = HashMap::new();
    let mut needs_stat_backfill = false;
    for track in existing_tracks {
        if track.path.starts_with("remote://") {
            continue;
        }
        let key = canonical_path_dedupe_key(Path::new(&track.path));
        if !force_full
            && (track.file_size_bytes.is_none() || track.modified_unix_secs.is_none())
            && roots
                .iter()
                .any(|r| path_belongs_to_root(&r.path, &track.path))
        {
            needs_stat_backfill = true;
        }
        existing_by_key.insert(key, track);
    }

    let mut backfill_stats: HashMap<String, (Option<u64>, Option<i64>)> = HashMap::new();
    if !force_full && needs_stat_backfill {
        for stat_root in portable_stat_roots {
            for (k, v) in load_portable_index_stats(Path::new(&stat_root.path)) {
                backfill_stats.entry(k).or_insert(v);
            }
        }
    }

    let mut art_exists_cache: HashMap<String, bool> = HashMap::new();
    let mut failed_files = 0_u64;
    let mut new_tracks = 0_u64;
    let mut updated_tracks = 0_u64;
    let mut unchanged_tracks = 0_u64;
    let mut changed_paths: Vec<String> = Vec::new();
    let mut discovered_keys: HashSet<String> = HashSet::with_capacity(audio_files.len());
    let mut tracks = Vec::with_capacity(audio_files.len());

    std::fs::create_dir_all(cache_root).ok();

    for (index, path) in audio_files.iter().enumerate() {
        let key = canonical_path_dedupe_key(path);
        discovered_keys.insert(key.clone());

        let existing = existing_by_key.get(&key).copied();
        let mut reused_track: Option<ScannedTrack> = None;

        if !force_full {
            if let Some(prev) = existing {
                let art_ok = match prev.album_art_path.as_deref() {
                    Some(art) => *art_exists_cache
                        .entry(art.to_string())
                        .or_insert_with(|| Path::new(art).exists()),
                    None => true,
                };

                let needs_mp4_duration_heal = prev.audio.duration_ms == 0
                    && matches!(prev.audio.format.to_ascii_uppercase().as_str(), "M4A" | "MP4");

                if art_ok && !needs_mp4_duration_heal {
                    let disk_stat = read_file_stat(path);
                    let baseline = if prev.file_size_bytes.is_some()
                        && prev.modified_unix_secs.is_some()
                    {
                        (prev.file_size_bytes, prev.modified_unix_secs)
                    } else if let Some(&idx_stat) = backfill_stats.get(&key) {
                        idx_stat
                    } else {
                        (None, None)
                    };

                    let unchanged_or_legacy_baseline = match baseline {
                        (Some(base_size), Some(base_mtime)) => {
                            disk_stat == (Some(base_size), Some(base_mtime))
                        }
                        // Legacy row with no recorded file stat yet: keep cached tags without
                        // forcing a full re-scan and record the current stat for future scans.
                        _ => true,
                    };

                    if unchanged_or_legacy_baseline {
                        let mut kept = prev.clone();
                        kept.file_size_bytes = disk_stat.0;
                        kept.modified_unix_secs = disk_stat.1;
                        reused_track = Some(kept);
                    }
                }
            }
        }

        if let Some(kept) = reused_track {
            tracks.push(kept);
            unchanged_tracks += 1;
        } else {
            match scan_single_track(path, mappings, &compiled_catalog_rules, cache_root) {
                Ok(track) => {
                    changed_paths.push(track.path.clone());
                    tracks.push(track);
                    if existing.is_some() {
                        updated_tracks += 1;
                    } else {
                        new_tracks += 1;
                    }
                }
                Err(_) => {
                    failed_files += 1;
                }
            }
        }

        let processed_files = (index + 1) as u64;
        if let Some(tx) = events {
            if processed_files == discovered_files || processed_files.is_multiple_of(25) {
                let _ = tx.send(AppEvent::Library(LibraryEvent::ScanProgress(
                    ScanProgress {
                        phase: phase.into(),
                        processed_files,
                        discovered_files,
                        failed_files,
                    },
                )));
            }
        }
    }

    let mut removed_tracks = 0_u64;
    for track in existing_tracks {
        if track.path.starts_with("remote://") {
            continue;
        }
        if !roots
            .iter()
            .any(|r| path_belongs_to_root(&r.path, &track.path))
        {
            continue;
        }
        let key = canonical_path_dedupe_key(Path::new(&track.path));
        if !discovered_keys.contains(&key) {
            removed_tracks += 1;
            changed_paths.push(track.path.clone());
        }
    }

    log_diagnostic(
        DiagnosticSubsystem::Storage,
        DiagnosticLogLevel::Info,
        format!(
            "{} scan finished: {} new, {} updated, {} unchanged, {} removed ({} failed)",
            if force_full { "Full" } else { "Incremental" },
            new_tracks,
            updated_tracks,
            unchanged_tracks,
            removed_tracks,
            failed_files
        ),
        None,
    );

    tracks.sort_by(|left, right| left.path.cmp(&right.path));

    let tag_inventory = build_tag_inventory(&tracks);

    Ok(IncrementalScanResult {
        artifacts: ScanArtifacts {
            indexed_files: tracks.len() as u64,
            tracks,
            tag_inventory,
            root_index_timestamps: HashMap::new(),
        },
        new_tracks,
        updated_tracks,
        unchanged_tracks,
        removed_tracks,
        failed_files,
        changed_paths,
    })
}

#[cfg(test)]
fn scan_library(
    roots: &[LibraryRoot],
    mappings: &[LibraryFieldMapping],
    catalog_rules: &[CatalogRule],
    cache_root: &Path,
    events: &broadcast::Sender<AppEvent>,
) -> Result<ScanArtifacts, LibraryError> {
    Ok(scan_library_incremental(
        roots,
        &[],
        mappings,
        catalog_rules,
        cache_root,
        Some(events),
        "indexing",
        true,
        roots,
    )?
    .artifacts)
}

pub fn album_art_cache_root() -> PathBuf {
    #[cfg(target_os = "android")]
    let base_dir = aria_domain::android_cache_dir();

    #[cfg(not(target_os = "android"))]
    let base_dir = dirs::data_local_dir()
        .or_else(dirs::cache_dir)
        .unwrap_or_else(std::env::temp_dir);

    base_dir.join("Aria").join("album-art")
}

fn should_skip_entry(entry: &walkdir::DirEntry) -> bool {
    let name = entry.file_name().to_string_lossy();
    if name.starts_with('.') {
        return true;
    }

    let name_lower = name.to_lowercase();
    if name_lower == "$recycle.bin"
        || name_lower == "system volume information"
        || name_lower == PORTABLE_INDEX_DIR
    {
        return true;
    }

    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if let Ok(metadata) = entry.metadata() {
            let attrs = metadata.file_attributes();
            // 0x2 = FILE_ATTRIBUTE_HIDDEN, 0x4 = FILE_ATTRIBUTE_SYSTEM
            if (attrs & 0x2) != 0 || (attrs & 0x4) != 0 {
                return true;
            }
        }
    }

    false
}

fn discover_audio_files(roots: &[LibraryRoot]) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut seen = HashSet::new();

    for root in roots {
        let walker = WalkDir::new(&root.path)
            .follow_links(true)
            .into_iter()
            .filter_entry(|entry| {
                if entry.depth() == 0 {
                    return true;
                }
                !should_skip_entry(entry)
            })
            .filter_map(Result::ok);

        for entry in walker {
            let path = entry.path();
            if entry.file_type().is_file() && is_supported_audio_file(path) {
                let dedupe_key = canonical_path_dedupe_key(path);
                if seen.insert(dedupe_key) {
                    files.push(path.to_path_buf());
                }
            }
        }
    }

    files
}

pub(crate) fn canonical_path_dedupe_key(path: &Path) -> String {
    let raw = path.to_string_lossy();
    #[cfg(target_os = "windows")]
    {
        raw.replace('/', "\\").to_lowercase()
    }
    #[cfg(not(target_os = "windows"))]
    {
        raw.into_owned()
    }
}

fn is_supported_audio_file(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| ext.to_ascii_lowercase()),
        Some(ext)
            if matches!(
                ext.as_str(),
                "flac" | "mp3" | "m4a" | "aac" | "mp4" | "ogg" | "opus" | "wav" | "aiff" | "aif"
            )
    )
}

fn scan_single_track(
    path: &Path,
    mappings: &[LibraryFieldMapping],
    catalog_rules: &[CompiledCatalogRule],
    cache_root: &Path,
) -> Result<ScannedTrack, LibraryError> {
    let parsed = parse_audio_file_single_pass(path, Some(cache_root), true)?;
    let mapped_fields = map_fields(
        &parsed.raw_tags,
        mappings,
        &path
            .extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| ext.to_ascii_uppercase())
            .unwrap_or_else(|| "UNKNOWN".into()),
        catalog_rules,
    );
    let album_art_path = parsed
        .embedded_art_path
        .or_else(|| find_sidecar_album_art(path));
    let properties = &parsed.properties;
    let mut duration_ms = properties.duration().as_millis() as u64;
    if duration_ms == 0 {
        let is_mp4 = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("m4a") || ext.eq_ignore_ascii_case("mp4"));
        if is_mp4 {
            if let Some(mp4_ms) = probe_mp4_container_duration_ms(path) {
                duration_ms = mp4_ms;
            }
        }
    }
    if duration_ms == 0 {
        if let Some(probed_ms) = probe_duration_ms_with_symphonia(path) {
            duration_ms = probed_ms;
        }
    }

    let (file_size_bytes, modified_unix_secs) = read_file_stat(path);

    Ok(ScannedTrack {
        id: path.to_string_lossy().into_owned(),
        path: path.to_string_lossy().into_owned(),
        file_name: path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_string(),
        album_art_path: album_art_path.map(|art| art.to_string_lossy().into_owned()),
        file_size_bytes,
        modified_unix_secs,
        audio: AudioPropertiesSnapshot {
            format: path
                .extension()
                .and_then(|ext| ext.to_str())
                .map(|ext| ext.to_ascii_uppercase())
                .unwrap_or_else(|| "UNKNOWN".into()),
            duration_ms,
            sample_rate: properties.sample_rate(),
            bit_depth: properties.bit_depth(),
            channels: properties.channels(),
        },
        raw_tags: parsed.raw_tags,
        mapped_fields,
    })
}

struct ParsedAudioFile {
    raw_tags: BTreeMap<String, Vec<String>>,
    properties: FileProperties,
    embedded_art_path: Option<PathBuf>,
}

fn merge_extra_raw_tags(
    raw_tags: &mut BTreeMap<String, Vec<String>>,
    extra: BTreeMap<String, Vec<String>>,
) {
    for (key, values) in extra {
        raw_tags.entry(key).or_default().extend(values);
    }
    normalize_raw_tag_values(raw_tags);
}

/// Reads audio tags, properties, and (when `cache_root` is provided) content-hashed
/// embedded artwork in a single buffered file pass.
fn parse_audio_file_single_pass(
    path: &Path,
    cache_root: Option<&Path>,
    read_properties: bool,
) -> Result<ParsedAudioFile, LibraryError> {
    use std::io::{Seek, SeekFrom};

    let extract_art = cache_root.is_some();
    let file = StdFile::open(path).map_err(|_| LibraryError::ScanFailure)?;
    let mut reader = BufReader::new(file);

    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase());

    let parse_with_cover = ParseOptions::new()
        .read_properties(read_properties)
        .read_cover_art(extract_art);
    let parse_without_cover = ParseOptions::new()
        .read_properties(read_properties)
        .read_cover_art(false);

    match extension.as_deref() {
        Some("flac") => {
            if let Ok(flac) = FlacFile::read_from(&mut reader, parse_with_cover) {
                let mut vorbis_extra = BTreeMap::new();
                if let Some(vorbis_comments) = flac.vorbis_comments() {
                    merge_vorbis_comments(&mut vorbis_extra, vorbis_comments);
                }
                let embedded_art_path = cache_root.and_then(|root| {
                    choose_embedded_cover(flac.pictures())
                        .and_then(|pic| cache_embedded_picture(root, pic))
                });
                let tagged_file: TaggedFile = flac.into();
                let mut raw_tags = collect_raw_tags(&tagged_file);
                merge_extra_raw_tags(&mut raw_tags, vorbis_extra);
                let properties = tagged_file.properties().clone();
                return Ok(ParsedAudioFile {
                    raw_tags,
                    properties,
                    embedded_art_path,
                });
            }
            let _ = reader.seek(SeekFrom::Start(0));
        }
        Some("m4a") | Some("mp4") => {
            if let Ok(mp4) = Mp4File::read_from(&mut reader, parse_with_cover) {
                let mut ilst_extra = BTreeMap::new();
                let embedded_art_path = if let Some(ilst) = mp4.ilst() {
                    merge_mp4_ilst_tags(&mut ilst_extra, ilst);
                    cache_root.and_then(|root| cache_first_mp4_picture_content_hashed(root, ilst))
                } else {
                    None
                };
                let tagged_file: TaggedFile = mp4.into();
                let mut raw_tags = collect_raw_tags(&tagged_file);
                merge_extra_raw_tags(&mut raw_tags, ilst_extra);
                let properties = tagged_file.properties().clone();
                return Ok(ParsedAudioFile {
                    raw_tags,
                    properties,
                    embedded_art_path,
                });
            }
            let _ = reader.seek(SeekFrom::Start(0));
        }
        Some("ogg") => {
            if let Ok(vorbis) = VorbisFile::read_from(&mut reader, parse_without_cover) {
                let mut vorbis_extra = BTreeMap::new();
                merge_vorbis_comments(&mut vorbis_extra, vorbis.vorbis_comments());
                let tagged_file: TaggedFile = vorbis.into();
                let mut raw_tags = collect_raw_tags(&tagged_file);
                merge_extra_raw_tags(&mut raw_tags, vorbis_extra);
                let properties = tagged_file.properties().clone();
                return Ok(ParsedAudioFile {
                    raw_tags,
                    properties,
                    embedded_art_path: None,
                });
            }
            let _ = reader.seek(SeekFrom::Start(0));
        }
        Some("opus") => {
            if let Ok(opus) = OpusFile::read_from(&mut reader, parse_without_cover) {
                let mut vorbis_extra = BTreeMap::new();
                merge_vorbis_comments(&mut vorbis_extra, opus.vorbis_comments());
                let tagged_file: TaggedFile = opus.into();
                let mut raw_tags = collect_raw_tags(&tagged_file);
                merge_extra_raw_tags(&mut raw_tags, vorbis_extra);
                let properties = tagged_file.properties().clone();
                return Ok(ParsedAudioFile {
                    raw_tags,
                    properties,
                    embedded_art_path: None,
                });
            }
            let _ = reader.seek(SeekFrom::Start(0));
        }
        Some("spx") | Some("speex") => {
            if let Ok(speex) = SpeexFile::read_from(&mut reader, parse_without_cover) {
                let mut vorbis_extra = BTreeMap::new();
                merge_vorbis_comments(&mut vorbis_extra, speex.vorbis_comments());
                let tagged_file: TaggedFile = speex.into();
                let mut raw_tags = collect_raw_tags(&tagged_file);
                merge_extra_raw_tags(&mut raw_tags, vorbis_extra);
                let properties = tagged_file.properties().clone();
                return Ok(ParsedAudioFile {
                    raw_tags,
                    properties,
                    embedded_art_path: None,
                });
            }
            let _ = reader.seek(SeekFrom::Start(0));
        }
        _ => {}
    }

    let tagged_file = Probe::new(reader)
        .options(parse_without_cover)
        .guess_file_type()
        .ok()
        .and_then(|probe| probe.read().ok())
        .or_else(|| read_from_path(path).ok())
        .ok_or(LibraryError::ScanFailure)?;
    let raw_tags = collect_raw_tags(&tagged_file);
    let properties = tagged_file.properties().clone();
    Ok(ParsedAudioFile {
        raw_tags,
        properties,
        embedded_art_path: None,
    })
}

/// Lightweight ISO BMFF (`moov` -> `trak`/`mdia`/`mdhd` or `mvhd`) duration reader.
/// Handles ALAC and AAC `.m4a`/`.mp4` files (32-bit and 64-bit box sizes, v0 and v1
/// duration headers) in microseconds without scanning audio packets.
fn probe_mp4_container_duration_ms(path: &Path) -> Option<u64> {
    use std::io::{Read, Seek, SeekFrom};

    fn parse_mvhd_or_mdhd_ms(data: &[u8]) -> Option<u64> {
        let version = *data.first()?;
        let (timescale, duration): (u32, u64) = match version {
            0 => {
                if data.len() < 20 {
                    return None;
                }
                let ts = u32::from_be_bytes([data[12], data[13], data[14], data[15]]);
                let dur = u32::from_be_bytes([data[16], data[17], data[18], data[19]]) as u64;
                (ts, dur)
            }
            1 => {
                if data.len() < 32 {
                    return None;
                }
                let ts = u32::from_be_bytes([data[20], data[21], data[22], data[23]]);
                let dur = u64::from_be_bytes([
                    data[24], data[25], data[26], data[27], data[28], data[29], data[30], data[31],
                ]);
                (ts, dur)
            }
            _ => return None,
        };
        if timescale == 0 || duration == 0 || duration == u64::MAX {
            return None;
        }
        let ms = ((duration as u128).saturating_mul(1000) + (timescale as u128 / 2))
            / (timescale as u128);
        u64::try_from(ms).ok().filter(|&v| v > 0)
    }

    fn walk_boxes(
        file: &mut StdFile,
        start: u64,
        end: u64,
        depth: u8,
        mvhd_ms: &mut Option<u64>,
        mdhd_ms: &mut Option<u64>,
    ) {
        if depth > 6 {
            return;
        }
        let mut pos = start;
        let mut hdr = [0u8; 8];
        while pos.saturating_add(8) <= end {
            if file.seek(SeekFrom::Start(pos)).is_err() || file.read_exact(&mut hdr).is_err() {
                break;
            }
            let size32 = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as u64;
            let atom_type = &hdr[4..8];
            let (box_size, header_len) = if size32 == 1 {
                let mut ext = [0u8; 8];
                if file.read_exact(&mut ext).is_err() {
                    break;
                }
                (u64::from_be_bytes(ext), 16u64)
            } else if size32 == 0 {
                (end.saturating_sub(pos), 8u64)
            } else {
                (size32, 8u64)
            };

            if box_size < header_len || pos.saturating_add(box_size) > end {
                break;
            }

            let payload_start = pos + header_len;
            let payload_end = pos + box_size;

            match atom_type {
                b"moov" | b"trak" | b"mdia" => {
                    walk_boxes(file, payload_start, payload_end, depth + 1, mvhd_ms, mdhd_ms);
                }
                b"mvhd" if mvhd_ms.is_none() => {
                    let read_len = (payload_end - payload_start).min(36) as usize;
                    let mut buf = vec![0u8; read_len];
                    if file.read_exact(&mut buf).is_ok() {
                        *mvhd_ms = parse_mvhd_or_mdhd_ms(&buf);
                    }
                }
                b"mdhd" => {
                    let read_len = (payload_end - payload_start).min(36) as usize;
                    let mut buf = vec![0u8; read_len];
                    if file.read_exact(&mut buf).is_ok() {
                        if let Some(ms) = parse_mvhd_or_mdhd_ms(&buf) {
                            *mdhd_ms = Some(mdhd_ms.map_or(ms, |prev| prev.max(ms)));
                        }
                    }
                }
                _ => {}
            }

            pos = payload_end;
        }
    }

    let mut file = StdFile::open(path).ok()?;
    let file_len = file.metadata().ok()?.len();
    let mut mvhd_ms = None;
    let mut mdhd_ms = None;
    walk_boxes(&mut file, 0, file_len, 0, &mut mvhd_ms, &mut mdhd_ms);
    mdhd_ms.or(mvhd_ms)
}

fn probe_duration_ms_with_symphonia(path: &Path) -> Option<u64> {
    use symphonia::{
        core::{
            errors::Error as SymphoniaError,
            formats::FormatOptions,
            io::MediaSourceStream,
            meta::MetadataOptions,
            probe::Hint,
        },
        default::get_probe,
    };

    let file = std::fs::File::open(path).ok()?;
    let stream = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(extension) = path.extension().and_then(|value| value.to_str()) {
        if !extension.is_empty() {
            hint.with_extension(extension);
        }
    }

    let probed = get_probe()
        .format(
            &hint,
            stream,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .ok()?;
    let mut format = probed.format;
    let track = format.default_track()?.clone();

    if let Some(n_frames) = track.codec_params.n_frames {
        if n_frames > 0 {
            if let Some(time_base) = track.codec_params.time_base {
                let time = time_base.calc_time(n_frames);
                let ms = time
                    .seconds
                    .saturating_mul(1000)
                    .saturating_add((time.frac * 1000.0).round() as u64);
                if ms > 0 {
                    return Some(ms);
                }
            }
            if let Some(sample_rate) = track.codec_params.sample_rate {
                if sample_rate > 0 {
                    let ms = ((n_frames as f64 / sample_rate as f64) * 1000.0).round() as u64;
                    if ms > 0 {
                        return Some(ms);
                    }
                }
            }
        }
    }

    let track_id = track.id;
    let time_base = track.codec_params.time_base;
    let sample_rate = track.codec_params.sample_rate;
    let mut total_units: u64 = 0;
    let mut max_end_ts: u64 = 0;

    loop {
        match format.next_packet() {
            Ok(packet) => {
                if packet.track_id() != track_id {
                    continue;
                }
                let dur = packet.dur();
                total_units = total_units.saturating_add(dur);
                max_end_ts = max_end_ts.max(packet.ts().saturating_add(dur));
            }
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(_) => break,
        }
    }

    let effective_units = if total_units > 0 {
        total_units
    } else {
        max_end_ts
    };
    if effective_units == 0 {
        return None;
    }

    if let Some(tb) = time_base {
        let time = tb.calc_time(effective_units);
        let ms = time
            .seconds
            .saturating_mul(1000)
            .saturating_add((time.frac * 1000.0).round() as u64);
        if ms > 0 {
            return Some(ms);
        }
    }

    let sample_rate = sample_rate?;
    if sample_rate == 0 {
        return None;
    }
    let ms = ((effective_units as f64 / sample_rate as f64) * 1000.0).round() as u64;
    (ms > 0).then_some(ms)
}

fn rescan_tracks_from_disk(
    existing_paths: &HashSet<String>,
    track_paths: &[String],
    mappings: &[LibraryFieldMapping],
    catalog_rules: &[CompiledCatalogRule],
    cache_root: &Path,
) -> (Vec<ScannedTrack>, Option<LibraryError>) {
    let count = track_paths.len();
    if count == 0 {
        return (Vec::new(), None);
    }

    let worker_count = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 8)
        .min(count);

    let results: Vec<Result<ScannedTrack, LibraryError>> = if worker_count <= 1 {
        track_paths
            .iter()
            .map(|track_path| {
                if !existing_paths.contains(track_path) {
                    return Err(LibraryError::FieldExportTrackNotFound {
                        path: track_path.clone(),
                    });
                }
                let path = PathBuf::from(track_path);
                scan_single_track(&path, mappings, catalog_rules, cache_root).map_err(|_| {
                    LibraryError::TrackRescanFailure {
                        path: track_path.clone(),
                    }
                })
            })
            .collect()
    } else {
        let next_idx = AtomicUsize::new(0);
        let slots: Vec<std::sync::Mutex<Option<Result<ScannedTrack, LibraryError>>>> =
            (0..count).map(|_| std::sync::Mutex::new(None)).collect();

        std::thread::scope(|scope| {
            for _ in 0..worker_count {
                scope.spawn(|| loop {
                    let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                    if idx >= count {
                        break;
                    }
                    let track_path = &track_paths[idx];
                    let outcome = if !existing_paths.contains(track_path) {
                        Err(LibraryError::FieldExportTrackNotFound {
                            path: track_path.clone(),
                        })
                    } else {
                        let path = PathBuf::from(track_path);
                        scan_single_track(&path, mappings, catalog_rules, cache_root).map_err(
                            |_| LibraryError::TrackRescanFailure {
                                path: track_path.clone(),
                            },
                        )
                    };
                    *slots[idx]
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(outcome);
                });
            }
        });

        slots
            .into_iter()
            .filter_map(|slot| {
                slot.into_inner()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
            })
            .collect()
    };

    let mut updated_tracks = Vec::with_capacity(count);
    let mut first_error = None;
    for outcome in results {
        match outcome {
            Ok(refreshed_track) => updated_tracks.push(refreshed_track),
            Err(err) => {
                if first_error.is_none() {
                    first_error = Some(err);
                }
            }
        }
    }

    (updated_tracks, first_error)
}

fn collect_raw_tags(tagged_file: &lofty::file::TaggedFile) -> BTreeMap<String, Vec<String>> {
    let mut raw_tags: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for tag in tagged_file.tags() {
        collect_raw_tags_from_tag(tag, &mut raw_tags);
    }

    normalize_raw_tag_values(&mut raw_tags);
    raw_tags
}

fn collect_raw_tags_from_tag(tag: &lofty::tag::Tag, raw_tags: &mut BTreeMap<String, Vec<String>>) {
    let tag_type = tag.tag_type();
    for item in tag.items() {
        let key = resolve_item_key_name(item.key(), tag_type);
        let values = item_value_strings(item.value());
        if values.is_empty() {
            continue;
        }

        raw_tags.entry(key).or_default().extend(values);
    }
}

fn read_raw_tags_from_path(path: &Path) -> Result<BTreeMap<String, Vec<String>>, LibraryError> {
    parse_audio_file_single_pass(path, None, false)
        .map(|parsed| parsed.raw_tags)
        .map_err(|_| LibraryError::TrackReadFailure)
}

fn sanitize_track_tag_edit_updates(
    updates: Vec<TrackTagEditUpdate>,
) -> Result<Vec<TrackTagEditUpdate>, LibraryError> {
    let mut sanitized_updates: Vec<TrackTagEditUpdate> = Vec::new();

    for update in updates {
        let tag_name = normalize_tag_name(&update.tag_name);
        if tag_name.is_empty() {
            return Err(LibraryError::InvalidTrackTagEdit);
        }

        let values = dedupe_preserve_order(
            update
                .values
                .into_iter()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
                .collect(),
        );

        if let Some(existing) = sanitized_updates
            .iter_mut()
            .find(|existing| existing.tag_name == tag_name)
        {
            existing.values = values;
            continue;
        }

        sanitized_updates.push(TrackTagEditUpdate { tag_name, values });
    }

    Ok(sanitized_updates)
}

fn export_field_to_tag_from_tracks(
    track_lookup: &HashMap<String, ScannedTrack>,
    track_paths: &[String],
    field_key: &str,
    tag_name: &str,
    mappings: &[LibraryFieldMapping],
    catalog_rules: &[CompiledCatalogRule],
    cache_root: &Path,
) -> (Vec<ScannedTrack>, Option<LibraryError>) {
    let mut updated_tracks = Vec::with_capacity(track_paths.len());

    for track_path in track_paths {
        let Some(track) = track_lookup.get(track_path) else {
            return (
                updated_tracks,
                Some(LibraryError::FieldExportTrackNotFound {
                    path: track_path.clone(),
                }),
            );
        };

        let values = track.mapped_fields.get(field_key).cloned().unwrap_or_default();
        let path = PathBuf::from(track_path);

        if let Err(err) = write_tag_updates_to_path(&path, &[(tag_name, values.as_slice())]) {
            return (updated_tracks, Some(err));
        }

        match scan_single_track(&path, mappings, catalog_rules, cache_root) {
            Ok(refreshed_track) => updated_tracks.push(refreshed_track),
            Err(_) => {
                return (
                    updated_tracks,
                    Some(LibraryError::FieldExportTrackRefreshFailure {
                        path: track_path.clone(),
                    }),
                );
            }
        }
    }

    (updated_tracks, None)
}

fn edit_track_tags_from_tracks(
    track_lookup: &HashMap<String, ScannedTrack>,
    track_paths: &[String],
    updates: &[TrackTagEditUpdate],
    mappings: &[LibraryFieldMapping],
    catalog_rules: &[CompiledCatalogRule],
    cache_root: &Path,
) -> (Vec<ScannedTrack>, Option<LibraryError>) {
    let mut updated_tracks = Vec::with_capacity(track_paths.len());
    let update_pairs: Vec<(&str, &[String])> = updates
        .iter()
        .map(|u| (u.tag_name.as_str(), u.values.as_slice()))
        .collect();

    for track_path in track_paths {
        if !track_lookup.contains_key(track_path) {
            return (
                updated_tracks,
                Some(LibraryError::FieldExportTrackNotFound {
                    path: track_path.clone(),
                }),
            );
        }

        let path = PathBuf::from(track_path);
        if let Err(err) = write_tag_updates_to_path(&path, &update_pairs) {
            return (updated_tracks, Some(err));
        }

        match scan_single_track(&path, mappings, catalog_rules, cache_root) {
            Ok(refreshed_track) => updated_tracks.push(refreshed_track),
            Err(_) => {
                return (
                    updated_tracks,
                    Some(LibraryError::FieldExportTrackRefreshFailure {
                        path: track_path.clone(),
                    }),
                );
            }
        }
    }

    (updated_tracks, None)
}

fn write_tag_updates_to_path(
    path: &Path,
    updates: &[(&str, &[String])],
) -> Result<(), LibraryError> {
    let Some(file_type) = path.extension().and_then(FileType::from_ext) else {
        return Err(LibraryError::FieldExportWriteFailure {
            path: path.to_string_lossy().into_owned(),
            message: "unsupported audio format".into(),
        });
    };

    let write_err = |message: String| LibraryError::FieldExportWriteFailure {
        path: path.to_string_lossy().into_owned(),
        message,
    };

    match file_type {
        FileType::Aac => {
            let mut audio = {
                let mut file = StdFile::open(path).map_err(|e| write_err(e.to_string()))?;
                AacFile::read_from(&mut file, tag_write_parse_options())
                    .map_err(|e| write_err(e.to_string()))?
            };
            for (tag_name, values) in updates {
                apply_id3v2_export(&mut audio, values, tag_name);
            }
            audio
                .save_to_path(path, WriteOptions::default())
                .map_err(|e| write_err(e.to_string()))?;
        }
        FileType::Aiff => {
            let mut audio = {
                let mut file = StdFile::open(path).map_err(|e| write_err(e.to_string()))?;
                AiffFile::read_from(&mut file, tag_write_parse_options())
                    .map_err(|e| write_err(e.to_string()))?
            };
            for (tag_name, values) in updates {
                apply_id3v2_export(&mut audio, values, tag_name);
            }
            audio
                .save_to_path(path, WriteOptions::default())
                .map_err(|e| write_err(e.to_string()))?;
        }
        FileType::Flac => {
            let mut audio = {
                let mut file = StdFile::open(path).map_err(|e| write_err(e.to_string()))?;
                FlacFile::read_from(&mut file, tag_write_parse_options())
                    .map_err(|e| write_err(e.to_string()))?
            };
            for (tag_name, values) in updates {
                apply_vorbis_export(&mut audio, values, tag_name);
            }
            audio
                .save_to_path(path, WriteOptions::default())
                .map_err(|e| write_err(e.to_string()))?;
        }
        FileType::Mpeg => {
            let mut audio = {
                let mut file = StdFile::open(path).map_err(|e| write_err(e.to_string()))?;
                MpegFile::read_from(&mut file, tag_write_parse_options())
                    .map_err(|e| write_err(e.to_string()))?
            };
            for (tag_name, values) in updates {
                apply_id3v2_export(&mut audio, values, tag_name);
            }
            audio
                .save_to_path(path, WriteOptions::default())
                .map_err(|e| write_err(e.to_string()))?;
        }
        FileType::Mp4 => {
            let mut audio = {
                let mut file = StdFile::open(path).map_err(|e| write_err(e.to_string()))?;
                Mp4File::read_from(&mut file, tag_write_parse_options())
                    .map_err(|e| write_err(e.to_string()))?
            };
            for (tag_name, values) in updates {
                apply_ilst_export(&mut audio, values, tag_name);
            }
            audio
                .save_to_path(path, WriteOptions::default())
                .map_err(|e| write_err(e.to_string()))?;
        }
        FileType::Opus => {
            let mut audio = {
                let mut file = StdFile::open(path).map_err(|e| write_err(e.to_string()))?;
                OpusFile::read_from(&mut file, tag_write_parse_options())
                    .map_err(|e| write_err(e.to_string()))?
            };
            for (tag_name, values) in updates {
                apply_vorbis_export(&mut audio, values, tag_name);
            }
            audio
                .save_to_path(path, WriteOptions::default())
                .map_err(|e| write_err(e.to_string()))?;
        }
        FileType::Vorbis => {
            let mut audio = {
                let mut file = StdFile::open(path).map_err(|e| write_err(e.to_string()))?;
                VorbisFile::read_from(&mut file, tag_write_parse_options())
                    .map_err(|e| write_err(e.to_string()))?
            };
            for (tag_name, values) in updates {
                apply_vorbis_export(&mut audio, values, tag_name);
            }
            audio
                .save_to_path(path, WriteOptions::default())
                .map_err(|e| write_err(e.to_string()))?;
        }
        FileType::Speex => {
            let mut audio = {
                let mut file = StdFile::open(path).map_err(|e| write_err(e.to_string()))?;
                SpeexFile::read_from(&mut file, tag_write_parse_options())
                    .map_err(|e| write_err(e.to_string()))?
            };
            for (tag_name, values) in updates {
                apply_vorbis_export(&mut audio, values, tag_name);
            }
            audio
                .save_to_path(path, WriteOptions::default())
                .map_err(|e| write_err(e.to_string()))?;
        }
        FileType::Wav => {
            let mut audio = {
                let mut file = StdFile::open(path).map_err(|e| write_err(e.to_string()))?;
                WavFile::read_from(&mut file, tag_write_parse_options())
                    .map_err(|e| write_err(e.to_string()))?
            };
            for (tag_name, values) in updates {
                apply_id3v2_export(&mut audio, values, tag_name);
            }
            audio
                .save_to_path(path, WriteOptions::default())
                .map_err(|e| write_err(e.to_string()))?;
        }
        _ => {
            return Err(write_err("unsupported audio format".into()));
        }
    }

    Ok(())
}

fn apply_id3v2_export<T>(file: &mut T, values: &[String], tag_name: &str)
where
    T: Id3v2TagContainer,
{
    let should_remove = if let Some(tag) = file.id3v2_tag_mut() {
        write_values_to_id3v2_tag(tag, tag_name, values);
        tag.is_empty()
    } else {
        false
    };

    if should_remove {
        file.remove_id3v2_tag();
        return;
    }

    if file.id3v2_tag_mut().is_some() || values.is_empty() {
        return;
    }

    let mut tag = Id3v2Tag::new();
    write_values_to_id3v2_tag(&mut tag, tag_name, values);
    if !tag.is_empty() {
        file.set_id3v2_tag(tag);
    }
}

fn apply_vorbis_export<T>(file: &mut T, values: &[String], tag_name: &str)
where
    T: VorbisTagContainer,
{
    let should_remove = if let Some(tag) = file.vorbis_tag_mut() {
        write_values_to_vorbis_tag(tag, tag_name, values);
        tag.is_empty()
    } else {
        false
    };

    if should_remove {
        file.remove_vorbis_tag();
        return;
    }

    if file.vorbis_tag_mut().is_some() || values.is_empty() {
        return;
    }

    let mut tag = VorbisComments::new();
    write_values_to_vorbis_tag(&mut tag, tag_name, values);
    if !tag.is_empty() {
        file.set_vorbis_tag(tag);
    }
}

fn apply_ilst_export<T>(file: &mut T, values: &[String], tag_name: &str)
where
    T: IlstTagContainer,
{
    let should_remove = if let Some(tag) = file.ilst_tag_mut() {
        write_values_to_ilst_tag(tag, tag_name, values);
        tag.is_empty()
    } else {
        false
    };

    if should_remove {
        file.remove_ilst_tag();
        return;
    }

    if file.ilst_tag_mut().is_some() || values.is_empty() {
        return;
    }

    let mut tag = Ilst::new();
    write_values_to_ilst_tag(&mut tag, tag_name, values);
    if !tag.is_empty() {
        file.set_ilst_tag(tag);
    }
}

fn write_values_to_id3v2_tag(tag: &mut Id3v2Tag, tag_name: &str, values: &[String]) {
    if let Some(item_key) = ItemKey::from_key(TagType::Id3v2, tag_name) {
        let (remainder, mut generic_tag) = std::mem::take(tag).split_tag();
        apply_values_to_generic_tag(&mut generic_tag, item_key, values);
        *tag = remainder.merge_tag(generic_tag);
        return;
    }

    tag.remove_user_text(tag_name);
    if !values.is_empty() {
        tag.insert_user_text(tag_name.to_string(), join_single_slot_values(values));
    }
}

fn write_values_to_vorbis_tag(tag: &mut VorbisComments, tag_name: &str, values: &[String]) {
    let key = tag_name.to_string();
    let _ = tag.remove(&key).count();
    for value in values {
        tag.push(key.clone(), value.clone());
    }
}

fn write_values_to_ilst_tag(tag: &mut Ilst, tag_name: &str, values: &[String]) {
    if let Some(item_key) = resolve_mp4_item_key(tag_name) {
        let (remainder, mut generic_tag) = std::mem::take(tag).split_tag();
        apply_values_to_generic_tag(&mut generic_tag, item_key, values);
        *tag = remainder.merge_tag(generic_tag);
        return;
    }

    if let Some(fourcc_ident) = resolve_mp4_fourcc_ident(tag, tag_name) {
        let normalized_target = normalize_tag_name(tag_name);
        tag.retain(|atom| match atom.ident() {
            AtomIdent::Fourcc(existing) => decode_mp4_fourcc(existing)
                .map(|decoded| normalize_tag_name(&decoded) != normalized_target)
                .unwrap_or(true),
            AtomIdent::Freeform { .. } => true,
        });

        if let Some((first_value, remaining_values)) = values.split_first() {
            tag.replace_atom(Atom::new(
                fourcc_ident.clone(),
                AtomData::UTF8(first_value.clone()),
            ));
            for value in remaining_values {
                tag.insert(Atom::new(
                    fourcc_ident.clone(),
                    AtomData::UTF8(value.clone()),
                ));
            }
        }
        return;
    }

    let ident = parse_mp4_freeform_ident(tag_name);
    // Remove any existing freeform atoms matching (mean, name) case-insensitively
    // so legacy uppercased `COM.APPLE.ITUNES` atoms do not remain as duplicates.
    if let AtomIdent::Freeform { ref mean, ref name } = ident {
        tag.retain(|atom| {
            !matches!(
                atom.ident(),
                AtomIdent::Freeform {
                    mean: existing_mean,
                    name: existing_name,
                } if existing_mean.eq_ignore_ascii_case(mean)
                    && existing_name.eq_ignore_ascii_case(name)
            )
        });
    }
    let _ = tag.remove(&ident);

    if let Some((first_value, remaining_values)) = values.split_first() {
        tag.replace_atom(Atom::new(ident.clone(), AtomData::UTF8(first_value.clone())));
        for value in remaining_values {
            tag.insert(Atom::new(ident.clone(), AtomData::UTF8(value.clone())));
        }
    }
}

fn resolve_mp4_item_key(tag_name: &str) -> Option<ItemKey> {
    ItemKey::from_key(TagType::Mp4Ilst, tag_name).or_else(|| {
        let lower = tag_name.to_ascii_lowercase();
        if lower != tag_name {
            ItemKey::from_key(TagType::Mp4Ilst, &lower)
        } else {
            None
        }
    })
}

fn resolve_mp4_fourcc_ident(tag: &Ilst, tag_name: &str) -> Option<AtomIdent<'static>> {
    let normalized_target = normalize_tag_name(tag_name);
    for atom in tag {
        if let AtomIdent::Fourcc(existing) = atom.ident() {
            if decode_mp4_fourcc(existing)
                .is_some_and(|decoded| normalize_tag_name(&decoded) == normalized_target)
            {
                return Some(AtomIdent::Fourcc(*existing));
            }
        }
    }

    let trimmed = tag_name.trim();
    if let Some(rest) = trimmed.strip_prefix('©') {
        let bytes = rest.as_bytes();
        if bytes.len() == 3 && bytes.iter().all(|byte| byte.is_ascii_graphic()) {
            return Some(AtomIdent::Fourcc([
                0xA9,
                bytes[0].to_ascii_lowercase(),
                bytes[1].to_ascii_lowercase(),
                bytes[2].to_ascii_lowercase(),
            ]));
        }
    }

    None
}

fn apply_values_to_generic_tag(
    tag: &mut lofty::tag::Tag,
    item_key: ItemKey,
    values: &[String],
) {
    tag.remove_key(item_key);
    for value in values {
        tag.push(TagItem::new(item_key, ItemValue::Text(value.clone())));
    }
}

fn join_single_slot_values(values: &[String]) -> String {
    values.join("; ")
}

fn parse_mp4_freeform_ident(tag_name: &str) -> AtomIdent<'static> {
    if let Some(remainder) = tag_name.strip_prefix("----:") {
        let mut parts = remainder.splitn(2, ':');
        let mean = parts.next().unwrap_or_default().trim();
        let name = parts.next().unwrap_or_default().trim();

        if !mean.is_empty() && !name.is_empty() {
            let canonical_mean = if mean.eq_ignore_ascii_case("com.apple.iTunes") {
                "com.apple.iTunes"
            } else {
                mean
            };
            return AtomIdent::Freeform {
                mean: Cow::Owned(canonical_mean.to_string()),
                name: Cow::Owned(name.to_string()),
            };
        }
    }

    AtomIdent::Freeform {
        mean: Cow::Owned("com.apple.iTunes".to_string()),
        name: Cow::Owned(tag_name.to_string()),
    }
}

fn tag_write_parse_options() -> ParseOptions {
    ParseOptions::new()
        .read_properties(false)
        .read_cover_art(true)
}

trait Id3v2TagContainer {
    fn id3v2_tag_mut(&mut self) -> Option<&mut Id3v2Tag>;
    fn set_id3v2_tag(&mut self, tag: Id3v2Tag);
    fn remove_id3v2_tag(&mut self);
}

impl Id3v2TagContainer for AacFile {
    fn id3v2_tag_mut(&mut self) -> Option<&mut Id3v2Tag> {
        self.id3v2_mut()
    }

    fn set_id3v2_tag(&mut self, tag: Id3v2Tag) {
        let _ = self.set_id3v2(tag);
    }

    fn remove_id3v2_tag(&mut self) {
        let _ = self.remove_id3v2();
    }
}

impl Id3v2TagContainer for AiffFile {
    fn id3v2_tag_mut(&mut self) -> Option<&mut Id3v2Tag> {
        self.id3v2_mut()
    }

    fn set_id3v2_tag(&mut self, tag: Id3v2Tag) {
        let _ = self.set_id3v2(tag);
    }

    fn remove_id3v2_tag(&mut self) {
        let _ = self.remove_id3v2();
    }
}

impl Id3v2TagContainer for MpegFile {
    fn id3v2_tag_mut(&mut self) -> Option<&mut Id3v2Tag> {
        self.id3v2_mut()
    }

    fn set_id3v2_tag(&mut self, tag: Id3v2Tag) {
        let _ = self.set_id3v2(tag);
    }

    fn remove_id3v2_tag(&mut self) {
        let _ = self.remove_id3v2();
    }
}

impl Id3v2TagContainer for WavFile {
    fn id3v2_tag_mut(&mut self) -> Option<&mut Id3v2Tag> {
        self.id3v2_mut()
    }

    fn set_id3v2_tag(&mut self, tag: Id3v2Tag) {
        let _ = self.set_id3v2(tag);
    }

    fn remove_id3v2_tag(&mut self) {
        let _ = self.remove_id3v2();
    }
}

trait VorbisTagContainer {
    fn vorbis_tag_mut(&mut self) -> Option<&mut VorbisComments>;
    fn set_vorbis_tag(&mut self, tag: VorbisComments);
    fn remove_vorbis_tag(&mut self);
}

impl VorbisTagContainer for FlacFile {
    fn vorbis_tag_mut(&mut self) -> Option<&mut VorbisComments> {
        self.vorbis_comments_mut()
    }

    fn set_vorbis_tag(&mut self, tag: VorbisComments) {
        let _ = self.set_vorbis_comments(tag);
    }

    fn remove_vorbis_tag(&mut self) {
        let _ = self.remove_vorbis_comments();
    }
}

impl VorbisTagContainer for OpusFile {
    fn vorbis_tag_mut(&mut self) -> Option<&mut VorbisComments> {
        Some(self.vorbis_comments_mut())
    }

    fn set_vorbis_tag(&mut self, tag: VorbisComments) {
        let _ = self.set_vorbis_comments(tag);
    }

    fn remove_vorbis_tag(&mut self) {
        let _ = self.remove_vorbis_comments();
    }
}

impl VorbisTagContainer for SpeexFile {
    fn vorbis_tag_mut(&mut self) -> Option<&mut VorbisComments> {
        Some(self.vorbis_comments_mut())
    }

    fn set_vorbis_tag(&mut self, tag: VorbisComments) {
        let _ = self.set_vorbis_comments(tag);
    }

    fn remove_vorbis_tag(&mut self) {
        let _ = self.remove_vorbis_comments();
    }
}

impl VorbisTagContainer for VorbisFile {
    fn vorbis_tag_mut(&mut self) -> Option<&mut VorbisComments> {
        Some(self.vorbis_comments_mut())
    }

    fn set_vorbis_tag(&mut self, tag: VorbisComments) {
        let _ = self.set_vorbis_comments(tag);
    }

    fn remove_vorbis_tag(&mut self) {
        let _ = self.remove_vorbis_comments();
    }
}

trait IlstTagContainer {
    fn ilst_tag_mut(&mut self) -> Option<&mut Ilst>;
    fn set_ilst_tag(&mut self, tag: Ilst);
    fn remove_ilst_tag(&mut self);
}

impl IlstTagContainer for Mp4File {
    fn ilst_tag_mut(&mut self) -> Option<&mut Ilst> {
        self.ilst_mut()
    }

    fn set_ilst_tag(&mut self, tag: Ilst) {
        let _ = self.set_ilst(tag);
    }

    fn remove_ilst_tag(&mut self) {
        let _ = self.remove_ilst();
    }
}

fn decode_mp4_fourcc(fourcc: &[u8; 4]) -> Option<String> {
    if !fourcc
        .iter()
        .all(|&byte| (0x20..=0x7E).contains(&byte) || byte >= 0xA0)
    {
        return None;
    }
    Some(fourcc.iter().map(|&byte| byte as char).collect())
}

fn merge_mp4_ilst_tags(raw_tags: &mut BTreeMap<String, Vec<String>>, ilst: &Ilst) {
    for atom in ilst {
        let key = match atom.ident() {
            AtomIdent::Freeform { mean, name } => {
                normalize_tag_name(&format!("----:{mean}:{name}"))
            }
            AtomIdent::Fourcc(fourcc) => {
                let Some(decoded) = decode_mp4_fourcc(fourcc) else {
                    continue;
                };
                normalize_tag_name(&decoded)
            }
        };

        let mut extracted = Vec::new();
        for data in atom.data() {
            match data {
                AtomData::UTF8(text) | AtomData::UTF16(text) => {
                    extracted.extend(split_multi_value(text));
                }
                _ => {}
            }
        }
        if !extracted.is_empty() {
            raw_tags.entry(key).or_default().extend(extracted);
        }
    }
}

fn merge_vorbis_comments(
    raw_tags: &mut BTreeMap<String, Vec<String>>,
    vorbis_comments: &VorbisComments,
) {
    for (key, value) in vorbis_comments.items() {
        let values = split_multi_value(value);
        if values.is_empty() {
            continue;
        }

        raw_tags
            .entry(normalize_tag_name(key))
            .or_default()
            .extend(values);
    }
}

fn normalize_raw_tag_values(raw_tags: &mut BTreeMap<String, Vec<String>>) {
    for values in raw_tags.values_mut() {
        *values = dedupe_preserve_order(std::mem::take(values));
    }
}

fn resolve_item_key_name(key: ItemKey, tag_type: TagType) -> String {
    let fallback = format!("{key:?}");

    key.map_key(tag_type)
        .map(normalize_tag_name)
        .unwrap_or_else(|| {
            fallback
                .strip_prefix("Unknown(\"")
                .and_then(|value| value.strip_suffix("\")"))
                .map(normalize_tag_name)
                .unwrap_or_else(|| normalize_tag_name(&fallback))
        })
}

fn item_value_strings(value: &ItemValue) -> Vec<String> {
    let text = match value {
        ItemValue::Text(text) => text.to_string(),
        ItemValue::Locator(locator) => locator.to_string(),
        ItemValue::Binary(_) => return Vec::new(),
    };

    split_multi_value(&text)
}

fn split_multi_value(value: &str) -> Vec<String> {
    let separators = [";", " / ", " | ", "\u{0}"];
    let mut values = vec![value.trim().to_string()];

    for separator in separators {
        values = values
            .into_iter()
            .flat_map(|segment| {
                if segment.contains(separator) {
                    segment
                        .split(separator)
                        .map(|part| part.trim().to_string())
                        .collect::<Vec<_>>()
                } else {
                    vec![segment]
                }
            })
            .collect();
    }

    dedupe_preserve_order(
        values
            .into_iter()
            .filter(|value| !value.is_empty())
            .collect::<Vec<_>>(),
    )
}

fn dedupe_preserve_order(values: Vec<String>) -> Vec<String> {
    let mut seen = Vec::new();
    let mut deduped = Vec::new();

    for value in values {
        let normalized = value.to_ascii_lowercase();
        if seen.iter().any(|existing| existing == &normalized) {
            continue;
        }
        seen.push(normalized);
        deduped.push(value);
    }

    deduped
}

fn normalize_tag_name(tag: &str) -> String {
    let trimmed = tag.trim();
    if let Some(remainder) = trimmed.strip_prefix("----:") {
        if let Some((mean, name)) = remainder.split_once(':') {
            let mean_trimmed = mean.trim();
            let canonical_mean = if mean_trimmed.eq_ignore_ascii_case("com.apple.iTunes") {
                "com.apple.iTunes"
            } else {
                mean_trimmed
            };
            return format!("----:{canonical_mean}:{}", name.trim().to_ascii_uppercase());
        }
    }
    trimmed.to_ascii_uppercase()
}

fn normalize_root_path(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    #[cfg(target_os = "windows")]
    let normalized = trimmed.replace('/', "\\");
    #[cfg(not(target_os = "windows"))]
    let normalized = trimmed.to_string();

    if normalized.len() <= 3 {
        return normalized;
    }

    normalized.trim_end_matches(['\\', '/']).to_string()
}

fn root_paths_equal(left: &str, right: &str) -> bool {
    #[cfg(target_os = "windows")]
    {
        normalize_root_path(left).to_lowercase() == normalize_root_path(right).to_lowercase()
    }

    #[cfg(not(target_os = "windows"))]
    {
        normalize_root_path(left) == normalize_root_path(right)
    }
}

fn merge_inventory(
    inventory: &mut HashMap<String, InventoryAccumulator>,
    raw_tags: &BTreeMap<String, Vec<String>>,
) {
    for (tag, values) in raw_tags {
        let entry = inventory.entry(tag.clone()).or_default();
        entry.occurrences += 1;

        for value in values {
            if entry.example_values.len() >= 3 {
                break;
            }
            if !entry
                .example_values
                .iter()
                .any(|existing| existing == value)
            {
                entry.example_values.push(value.clone());
            }
        }
    }
}

fn build_tag_inventory(tracks: &[ScannedTrack]) -> Vec<TagInventoryEntry> {
    let mut inventory: HashMap<String, InventoryAccumulator> = HashMap::new();

    for track in tracks {
        merge_inventory(&mut inventory, &track.raw_tags);
    }

    let mut entries = inventory
        .into_iter()
        .map(|(tag, accumulator)| TagInventoryEntry {
            tag,
            occurrences: accumulator.occurrences,
            example_values: accumulator.example_values,
        })
        .collect::<Vec<_>>();

    entries.sort_by(|left, right| {
        right
            .occurrences
            .cmp(&left.occurrences)
            .then_with(|| left.tag.cmp(&right.tag))
    });

    entries
}

pub(crate) fn map_fields(
    raw_tags: &BTreeMap<String, Vec<String>>,
    mappings: &[LibraryFieldMapping],
    track_format: &str,
    catalog_rules: &[CompiledCatalogRule],
) -> BTreeMap<String, Vec<String>> {
    let mut mapped = BTreeMap::new();
    let normalized_track_format = canonical_field_mapping_format(track_format);

    let default_mappings = mappings
        .iter()
        .filter(|mapping| canonical_field_mapping_format(&mapping.format) == "DEFAULT");
    let format_mappings = mappings.iter().filter(|mapping| {
        canonical_field_mapping_format(&mapping.format) == normalized_track_format
            && normalized_track_format != "DEFAULT"
    });

    for mapping in default_mappings.chain(format_mappings) {
        let mut resolved_values = Vec::new();

        for source_tag in &mapping.tag_priorities {
            let normalized = normalize_tag_name(source_tag);
            if let Some(values) = lookup_raw_tag_values(raw_tags, &normalized) {
                if !values.is_empty() {
                    resolved_values = values.clone();
                    break;
                }
            }
        }

        if resolved_values.is_empty() && mapping.key == "catalog" {
            resolved_values = extract_catalog_numbers(raw_tags, catalog_rules);
        }

        mapped.insert(mapping.key.clone(), dedupe_preserve_order(resolved_values));
    }

    mapped
}

fn lookup_raw_tag_values<'a>(
    raw_tags: &'a BTreeMap<String, Vec<String>>,
    normalized_key: &str,
) -> Option<&'a Vec<String>> {
    raw_tags.get(normalized_key).or_else(|| {
        raw_tags
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(normalized_key))
            .map(|(_, v)| v)
    })
}

fn extract_catalog_numbers(
    raw_tags: &BTreeMap<String, Vec<String>>,
    catalog_rules: &[CompiledCatalogRule],
) -> Vec<String> {
    let mut values = Vec::new();

    for tier in CATALOG_SOURCE_TAG_TIERS {
        let mut tier_source_values: Vec<&str> = Vec::new();
        for source in *tier {
            if let Some(source_values) = lookup_raw_tag_values(raw_tags, source) {
                for value in source_values {
                    if !value.trim().is_empty() {
                        tier_source_values.push(value.as_str());
                    }
                }
            }
        }

        if tier_source_values.is_empty() {
            continue;
        }

        let mut source_matches = Vec::new();
        for rule in catalog_rules {
            if !catalog_rule_matches_composer(raw_tags, rule) {
                continue;
            }

            for source_value in &tier_source_values {
                source_matches.extend(extract_catalog_matches_from_value(
                    source_value,
                    &rule.regex,
                ));
            }
        }

        if !source_matches.is_empty() {
            values.extend(source_matches);
            break;
        }
    }

    dedupe_preserve_order(values)
}

fn extract_catalog_matches_from_value(source_value: &str, regex: &Regex) -> Vec<String> {
    let mut segments = source_value
        .split([':', '：'])
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>();

    if segments.is_empty() {
        segments.push(source_value);
    }

    for segment in segments.into_iter().rev() {
        let matches = collect_catalog_matches(segment, regex);

        if !matches.is_empty() {
            return matches;
        }
    }

    collect_catalog_matches(source_value, regex)
}

fn collect_catalog_matches(value: &str, regex: &Regex) -> Vec<String> {
    regex
        .find_iter(value)
        .filter(|matched| !match_is_followed_by_catalog_range(value, matched.end()))
        .map(|matched| matched.as_str().trim().to_string())
        .collect()
}

fn match_is_followed_by_catalog_range(value: &str, match_end: usize) -> bool {
    let suffix = value[match_end..].trim_start();
    let mut chars = suffix.chars();

    match chars.next() {
        Some('-' | '–' | '—') => {}
        _ => return false,
    }

    chars
        .as_str()
        .trim_start()
        .chars()
        .next()
        .is_some_and(|character| character.is_ascii_digit())
}

fn sanitize_catalog_rules(rules: Vec<CatalogRule>) -> Vec<CatalogRule> {
    let sanitized = rules
        .into_iter()
        .filter_map(|rule| {
            let label = normalize_catalog_label(&rule.label);
            if label.is_empty() {
                return None;
            }

            let composers = dedupe_preserve_order(
                rule.composers
                    .into_iter()
                    .map(|composer| composer.trim().to_string())
                    .filter(|composer| !composer.is_empty())
                    .collect(),
            );

            Some(CatalogRule {
                label,
                composers,
                enabled: rule.enabled,
            })
        })
        .collect::<Vec<_>>();

    if sanitized.is_empty() {
        default_catalog_rules()
    } else {
        sanitized
    }
}

fn validate_catalog_rules(rules: &[CatalogRule]) -> Result<(), LibraryError> {
    for rule in rules {
        let label = normalize_catalog_label(&rule.label);
        if label.is_empty() {
            return Err(LibraryError::InvalidCatalogRule {
                label: rule.label.clone(),
                message: "catalog label cannot be empty".into(),
            });
        }

        let _ = build_catalog_label_regex(&label)?;
    }

    Ok(())
}

pub(crate) fn compile_catalog_rules(rules: &[CatalogRule]) -> Vec<CompiledCatalogRule> {
    rules
        .iter()
        .filter(|rule| rule.enabled)
        .filter_map(|rule| {
            let regex = build_catalog_label_regex(&rule.label).ok()?;
            let composer_hints = rule
                .composers
                .iter()
                .map(|composer| deunicode::deunicode(composer.trim()).to_ascii_lowercase())
                .filter(|composer| !composer.is_empty())
                .collect::<Vec<_>>();
            let alnum_len = rule.label.chars().filter(|c| c.is_alphanumeric()).count();

            Some(CompiledCatalogRule {
                regex,
                composer_hints,
                is_single_letter_label: alnum_len <= 1,
            })
        })
        .collect()
}

fn build_catalog_label_regex(label: &str) -> Result<Regex, LibraryError> {
    let normalized = normalize_catalog_label(label);
    if normalized.is_empty() {
        return Err(LibraryError::InvalidCatalogRule {
            label: label.to_string(),
            message: "catalog label cannot be empty".into(),
        });
    }

    let prefix = catalog_label_regex_prefix(&normalized);
    if prefix.is_empty() {
        return Err(LibraryError::InvalidCatalogRule {
            label: normalized,
            message: "catalog label must contain letters or numbers".into(),
        });
    }

    Regex::new(&format!(
        r"(?i)\b{prefix}\s*(?:(?:XXXII|XXXI|XXX|XXIX|XXVIII|XXVII|XXVI|XXV|XXIV|XXIII|XXII|XXI|XX|XIX|XVIII|XVII|XVI|XV|XIV|XIII|XII|XI|X|IX|VIII|VII|VI|V|IV|III|II|I)[ab]?\s*:?\s*)?\d+[A-Za-z]?(?:\s*[:.]\s*[A-Za-z0-9]+)?(?:\s*No\.?\s*\d+)?\b"
    ))
    .map_err(|error| LibraryError::InvalidCatalogRule {
        label: normalized,
        message: error.to_string(),
    })
}

fn catalog_label_regex_prefix(label: &str) -> String {
    if label.eq_ignore_ascii_case("op") || label.eq_ignore_ascii_case("opus") {
        String::from(r"(?:Op\.?|Opus)")
    } else {
        let trimmed = label.trim_end_matches('.').trim();
        if trimmed.is_empty() {
            return String::new();
        }
        format!(r"{}\.?", regex::escape(trimmed))
    }
}

fn normalize_catalog_label(label: &str) -> String {
    let trimmed = label.trim();
    if trimmed.eq_ignore_ascii_case("opus") {
        "Op".into()
    } else {
        trimmed.to_string()
    }
}

fn catalog_rule_matches_composer(
    raw_tags: &BTreeMap<String, Vec<String>>,
    rule: &CompiledCatalogRule,
) -> bool {
    if rule.composer_hints.is_empty() {
        return true;
    }

    let composer_values = COMPOSER_SOURCE_TAGS
        .iter()
        .filter_map(|tag| lookup_raw_tag_values(raw_tags, tag))
        .flat_map(|values| values.iter())
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>();

    if composer_values.is_empty() {
        // Explicit multi-letter labels (e.g. HWV, BWV, WAB) can still match when composer is untagged,
        // while ambiguous single-letter labels (K, D, S.) require an explicit composer match.
        return !rule.is_single_letter_label;
    }

    composer_values.iter().any(|value| {
        let normalized = deunicode::deunicode(value).to_ascii_lowercase();
        rule.composer_hints
            .iter()
            .any(|hint| normalized.contains(hint))
    })
}

#[cfg(test)]
fn find_album_art(track_path: &Path, cache_root: &Path) -> Option<PathBuf> {
    match track_path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| extension.to_ascii_lowercase())
        .as_deref()
    {
        Some("flac") => {
            if let Ok(file) = StdFile::open(track_path) {
                let mut reader = BufReader::new(file);
                if let Ok(flac) = FlacFile::read_from(&mut reader, cover_art_parse_options()) {
                    if let Some(picture) = choose_embedded_cover(flac.pictures()) {
                        if let Some(embedded_art) = cache_embedded_picture(cache_root, picture) {
                            return Some(embedded_art);
                        }
                    }
                }
            }
        }
        Some("m4a") | Some("mp4") => {
            if let Ok(file) = StdFile::open(track_path) {
                let mut reader = BufReader::new(file);
                if let Ok(mp4) = Mp4File::read_from(&mut reader, cover_art_parse_options()) {
                    if let Some(ilst) = mp4.ilst() {
                        if let Some(embedded_art) =
                            cache_first_mp4_picture_content_hashed(cache_root, ilst)
                        {
                            return Some(embedded_art);
                        }
                    }
                }
            }
        }
        _ => {}
    }

    find_sidecar_album_art(track_path)
}

#[cfg(test)]
fn cache_first_mp4_picture(_track_path: &Path, cache_root: &Path, ilst: &Ilst) -> Option<PathBuf> {
    cache_first_mp4_picture_content_hashed(cache_root, ilst)
}

fn cache_first_mp4_picture_content_hashed(cache_root: &Path, ilst: &Ilst) -> Option<PathBuf> {
    let mut pictures = ilst.pictures()?;
    let picture = pictures.find(|picture| !picture.data().is_empty())?;
    cache_embedded_picture(cache_root, picture)
}

fn cache_embedded_picture(cache_root: &Path, picture: &Picture) -> Option<PathBuf> {
    let image_bytes = picture.data();
    if image_bytes.is_empty() {
        return None;
    }

    let extension = picture_extension(picture, image_bytes)?;
    let cache_path = content_hashed_cover_cache_path(image_bytes, cache_root, extension);
    let expected_len = image_bytes.len() as u64;

    if std::fs::metadata(&cache_path)
        .ok()
        .is_some_and(|metadata| metadata.is_file() && metadata.len() == expected_len)
    {
        return Some(cache_path);
    }

    std::fs::create_dir_all(cache_root).ok()?;
    let seq = ART_TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(
        "{}.tmp.{}.{seq}",
        cache_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("cover"),
        std::process::id()
    );
    let tmp_path = cache_root.join(tmp_name);
    if std::fs::write(&tmp_path, image_bytes).is_ok() {
        if std::fs::rename(&tmp_path, &cache_path).is_ok() {
            return Some(cache_path);
        }
        let _ = std::fs::remove_file(&tmp_path);
        // Another worker thread may have finished writing the exact same content-hashed image.
        if std::fs::metadata(&cache_path)
            .ok()
            .is_some_and(|metadata| metadata.is_file() && metadata.len() == expected_len)
        {
            return Some(cache_path);
        }
    }

    std::fs::write(&cache_path, image_bytes).ok()?;
    Some(cache_path)
}

fn choose_embedded_cover(pictures: &[(Picture, lofty::picture::PictureInformation)]) -> Option<&Picture> {
    pictures
        .iter()
        .filter(|(picture, _)| !picture.data().is_empty())
        .min_by_key(|(picture, _)| embedded_cover_priority(picture.pic_type()))
        .map(|(picture, _)| picture)
}

fn embedded_cover_priority(picture_type: PictureType) -> u8 {
    match picture_type {
        PictureType::CoverFront => 0,
        PictureType::Media => 1,
        PictureType::Illustration => 2,
        PictureType::Artist => 3,
        PictureType::Band => 4,
        PictureType::Other => 5,
        _ => 6,
    }
}

fn picture_extension(picture: &Picture, image_bytes: &[u8]) -> Option<&'static str> {
    match picture.mime_type() {
        Some(MimeType::Jpeg) => Some("jpg"),
        Some(MimeType::Png) => Some("png"),
        Some(MimeType::Tiff) => Some("tif"),
        Some(MimeType::Bmp) => Some("bmp"),
        Some(MimeType::Gif) => Some("gif"),
        Some(MimeType::Unknown(mime)) if mime.eq_ignore_ascii_case("image/webp") => Some("webp"),
        Some(MimeType::Unknown(_)) | None | Some(_) => guess_image_extension(image_bytes),
    }
}

fn guess_image_extension(image_bytes: &[u8]) -> Option<&'static str> {
    if image_bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("jpg")
    } else if image_bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some("png")
    } else if image_bytes.len() >= 12
        && &image_bytes[0..4] == b"RIFF"
        && &image_bytes[8..12] == b"WEBP"
    {
        Some("webp")
    } else if image_bytes.starts_with(b"GIF87a") || image_bytes.starts_with(b"GIF89a") {
        Some("gif")
    } else if image_bytes.starts_with(b"BM") {
        Some("bmp")
    } else if image_bytes.starts_with(b"II*\0") || image_bytes.starts_with(b"MM\0*") {
        Some("tif")
    } else {
        None
    }
}

fn content_hashed_cover_cache_path(
    image_bytes: &[u8],
    cache_root: &Path,
    extension: &str,
) -> PathBuf {
    let digest = Sha256::digest(image_bytes);
    let mut hex_prefix = String::with_capacity(16);
    for byte in digest.iter().take(8) {
        use std::fmt::Write as _;
        let _ = write!(hex_prefix, "{byte:02x}");
    }
    cache_root.join(format!(
        "{CONTENT_HASHED_ART_PREFIX}{hex_prefix}.{extension}"
    ))
}

fn find_sidecar_album_art(track_path: &Path) -> Option<PathBuf> {
    const ART_FILES: &[&str] = &[
        "cover.jpg",
        "folder.jpg",
        "front.jpg",
        "cover.jpeg",
        "folder.jpeg",
        "front.jpeg",
        "cover.png",
        "folder.png",
        "front.png",
        "cover.webp",
        "folder.webp",
        "front.webp",
    ];

    let mut candidates = Vec::new();
    if let Some(current_dir) = track_path.parent() {
        candidates.push(current_dir.to_path_buf());

        if let Some(parent_dir) = current_dir.parent() {
            let current_name = current_dir
                .file_name()
                .and_then(|segment| segment.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase();

            if current_name.starts_with("disc ")
                || current_name.starts_with("disc_")
                || current_name.starts_with("cd ")
                || current_name.starts_with("cd")
            {
                candidates.push(parent_dir.to_path_buf());
            }
        }
    }

    for directory in candidates {
        for art_name in ART_FILES {
            let candidate = directory.join(art_name);
            if sidecar_art_is_usable(&candidate) {
                return Some(candidate);
            }
        }
    }

    None
}

fn sidecar_art_is_usable(path: &Path) -> bool {
    std::fs::metadata(path)
        .ok()
        .is_some_and(|metadata| metadata.is_file() && metadata.len() > 0)
}

#[cfg(test)]
fn cover_art_parse_options() -> ParseOptions {
    ParseOptions::new()
        .read_properties(false)
        .read_cover_art(true)
}

#[cfg(test)]
mod tests {
    use super::{
        cache_first_mp4_picture, collect_raw_tags_from_tag, compile_catalog_rules,
        discover_audio_files, extract_catalog_numbers, find_album_art, map_fields,
        merge_mp4_ilst_tags, normalize_raw_tag_values, normalize_tag_name,
        parse_mp4_freeform_ident, scan_library, scan_single_track, write_values_to_id3v2_tag,
        write_values_to_ilst_tag, write_values_to_vorbis_tag, LibraryService,
    };
    use crate::LibraryError;
    use std::{
        borrow::Cow,
        collections::BTreeMap,
        path::{Path, PathBuf},
        time::{SystemTime, UNIX_EPOCH},
    };

    use aria_domain::{
        default_catalog_rules, default_field_mappings, AppEvent, AudioPropertiesSnapshot,
        LibraryEvent, LibraryRoot, LibraryRootMode, LibrarySnapshot, ScannedTrack,
    };
    use lofty::{
        config::WriteOptions,
        file::AudioFile,
        flac::FlacFile,
        id3::v2::{FrameId, Id3v2Tag},
        iff::wav::RiffInfoList,
        mp4::{Atom, AtomData, AtomIdent, DataType, Ilst},
        ogg::{OggPictureStorage, VorbisComments},
        picture::{MimeType, Picture, PictureType},
        tag::{Tag, TagExt},
    };
    use tokio::sync::broadcast;

    fn write_minimal_flac(path: &Path, comments: &[(&str, &str)], picture: Option<Picture>) {
        // Minimal valid 42-byte FLAC file: "fLaC" + last STREAMINFO block (44.1 kHz, 2ch, 16-bit, 44100 samples)
        let mut flac_bytes = Vec::with_capacity(42);
        flac_bytes.extend_from_slice(b"fLaC");
        flac_bytes.extend_from_slice(&[0x80, 0x00, 0x00, 0x22]); // last block = true, type = STREAMINFO (0), len = 34
        flac_bytes.extend_from_slice(&4096u16.to_be_bytes()); // min block size
        flac_bytes.extend_from_slice(&4096u16.to_be_bytes()); // max block size
        flac_bytes.extend_from_slice(&[0u8; 6]); // min/max frame size
        // 20-bit sample rate (44100 = 0x0AC44), 3-bit channels-1 (1), 5-bit bps-1 (15), 36-bit total samples (44100)
        let packed: u64 = (44100u64 << 44) | (1u64 << 41) | (15u64 << 36) | 44100u64;
        flac_bytes.extend_from_slice(&packed.to_be_bytes());
        flac_bytes.extend_from_slice(&[0u8; 16]); // MD5
        std::fs::write(path, &flac_bytes).expect("minimal flac should be written");

        let mut vorbis = VorbisComments::new();
        for (key, value) in comments {
            vorbis.push((*key).to_string(), (*value).to_string());
        }
        vorbis
            .save_to_path(path, WriteOptions::default())
            .expect("vorbis comments should save to minimal flac");

        if let Some(pic) = picture {
            let mut file = std::fs::File::open(path).expect("flac should open for picture update");
            let mut flac = FlacFile::read_from(&mut file, lofty::config::ParseOptions::new())
                .expect("minimal flac should parse");
            drop(file);
            flac.insert_picture(pic, None)
                .expect("picture should insert into flac");
            lofty::file::AudioFile::save_to_path(&flac, path, WriteOptions::default())
                .expect("flac with picture should save");
        }
    }

    fn write_minimal_mp3(path: &Path, frames: &[(&str, &str)]) {
        // Minimal valid MPEG-1 Layer III stream (2 consecutive 128 kbps, 44.1 kHz, stereo frames = 834 bytes)
        let mut mp3_bytes = vec![0u8; 834];
        for offset in [0usize, 417usize] {
            mp3_bytes[offset] = 0xFF;
            mp3_bytes[offset + 1] = 0xFB;
            mp3_bytes[offset + 2] = 0x90;
            mp3_bytes[offset + 3] = 0x00;
        }
        std::fs::write(path, &mp3_bytes).expect("minimal mp3 should be written");

        let mut id3 = Id3v2Tag::new();
        for (key, value) in frames {
            write_values_to_id3v2_tag(&mut id3, key, &[(*value).to_string()]);
        }
        id3.save_to_path(path, WriteOptions::default())
            .expect("id3 tag should save to minimal mp3");
    }

    fn write_minimal_wav(path: &Path, entries: &[(&str, &str)]) {
        // Minimal valid PCM WAV file (44.1 kHz, 16-bit, stereo, 4 frames)
        let data_len: u32 = 16;
        let riff_len: u32 = 36 + data_len;
        let mut wav_bytes = Vec::with_capacity(44 + data_len as usize);
        wav_bytes.extend_from_slice(b"RIFF");
        wav_bytes.extend_from_slice(&riff_len.to_le_bytes());
        wav_bytes.extend_from_slice(b"WAVE");
        wav_bytes.extend_from_slice(b"fmt ");
        wav_bytes.extend_from_slice(&16u32.to_le_bytes());
        wav_bytes.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav_bytes.extend_from_slice(&2u16.to_le_bytes()); // stereo
        wav_bytes.extend_from_slice(&44100u32.to_le_bytes()); // sample rate
        wav_bytes.extend_from_slice(&(44100u32 * 4).to_le_bytes()); // byte rate
        wav_bytes.extend_from_slice(&4u16.to_le_bytes()); // block align
        wav_bytes.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
        wav_bytes.extend_from_slice(b"data");
        wav_bytes.extend_from_slice(&data_len.to_le_bytes());
        wav_bytes.extend_from_slice(&vec![0u8; data_len as usize]);
        std::fs::write(path, &wav_bytes).expect("minimal wav should be written");

        let mut info = RiffInfoList::new();
        for (key, value) in entries {
            info.insert((*key).to_string(), (*value).to_string());
        }
        info.save_to_path(path, WriteOptions::default())
            .expect("riff info should save to minimal wav");
    }

    #[test]
    fn can_scan_library_across_flac_mp3_and_wav_fixtures() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock should be after unix epoch")
            .as_nanos();
        let temp_root = std::env::temp_dir().join(format!("aria-fixture-scan-{unique}"));
        let library_root = temp_root.join("music");
        let cache_root = temp_root.join("cache");
        std::fs::create_dir_all(&library_root).expect("fixture dir should be created");

        write_minimal_flac(
            &library_root.join("01-bach.flac"),
            &[
                ("ALBUM", "Goldberg Variations"),
                ("TITLE", "Aria, BWV 988"),
                ("COMPOSER", "Johann Sebastian Bach"),
                ("PERFORMER", "Glenn Gould"),
            ],
            None,
        );
        write_minimal_mp3(
            &library_root.join("02-handel.mp3"),
            &[
                ("TALB", "Water Music"),
                ("TIT2", "Suite No. 1 in F Major, HWV 348"),
                ("TCOM", "Georg Friedrich Händel"),
                ("TPE1", "The English Concert"),
            ],
        );
        write_minimal_wav(
            &library_root.join("03-mozart.wav"),
            &[
                ("IPRD", "Symphonies Nos. 40 & 41"),
                ("INAM", "Symphony No. 41 in C Major, K. 551"),
                ("IART", "Berlin Philharmonic"),
            ],
        );

        let (events, _) = broadcast::channel(64);
        let artifacts = scan_library(
            &[LibraryRoot {
                path: library_root.to_string_lossy().into_owned(),
                label: "Fixture Library".into(),
                mode: LibraryRootMode::LocalScan,
                export_index: false,
                index_updated_at: None,
            }],
            &default_field_mappings(),
            &default_catalog_rules(),
            &cache_root,
            &events,
        )
        .expect("fixture library should scan");

        assert_eq!(artifacts.tracks.len(), 3, "expected all 3 format fixtures to scan");
        assert!(
            artifacts.tag_inventory.iter().any(|entry| entry.tag == "ALBUM"),
            "expected ALBUM tag in inventory"
        );

        let flac = artifacts
            .tracks
            .iter()
            .find(|t| t.file_name == "01-bach.flac")
            .expect("flac fixture should be scanned");
        assert_eq!(flac.mapped_fields.get("album"), Some(&vec!["Goldberg Variations".into()]));
        assert_eq!(flac.mapped_fields.get("catalog"), Some(&vec!["BWV 988".into()]));

        let mp3 = artifacts
            .tracks
            .iter()
            .find(|t| t.file_name == "02-handel.mp3")
            .expect("mp3 fixture should be scanned");
        assert_eq!(mp3.mapped_fields.get("album"), Some(&vec!["Water Music".into()]));
        assert_eq!(mp3.mapped_fields.get("composer"), Some(&vec!["Georg Friedrich Händel".into()]));
        assert_eq!(mp3.mapped_fields.get("catalog"), Some(&vec!["HWV 348".into()]));

        let wav = artifacts
            .tracks
            .iter()
            .find(|t| t.file_name == "03-mozart.wav")
            .expect("wav fixture should be scanned");
        assert_eq!(wav.mapped_fields.get("album"), Some(&vec!["Symphonies Nos. 40 & 41".into()]));
        assert_eq!(
            wav.mapped_fields.get("title"),
            Some(&vec!["Symphony No. 41 in C Major, K. 551".into()])
        );

        let _ = std::fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn preserves_custom_flac_vorbis_fields_during_scan() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock should be after unix epoch")
            .as_nanos();
        let temp_root = std::env::temp_dir().join(format!("aria-flac-custom-tags-{unique}"));
        let cache_root = temp_root.join("cache");
        std::fs::create_dir_all(&temp_root).expect("temp dir should be created");

        let flac_path = temp_root.join("05-berg-concerto.flac");
        write_minimal_flac(
            &flac_path,
            &[
                ("ALBUM", "Brahms & Berg: Violin Concertos"),
                ("TITLE", "Violin Concerto: II. Allegro - Adagio"),
                ("COMPOSER", "Alban Berg"),
                ("ENSEMBLE", "Vienna Philharmonic"),
                ("CONDUCTOR", "Daniel Harding"),
            ],
            None,
        );

        let track = scan_single_track(
            &flac_path,
            &default_field_mappings(),
            &compile_catalog_rules(&default_catalog_rules()),
            &cache_root,
        )
        .expect("flac fixture should scan");

        assert!(
            track.raw_tags.contains_key("ENSEMBLE"),
            "expected ENSEMBLE raw tag to be preserved"
        );
        assert_eq!(
            track.mapped_fields.get("ensemble"),
            Some(&vec!["Vienna Philharmonic".to_string()]),
            "expected ensemble field mapping to resolve"
        );

        let _ = std::fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn discover_audio_files_skips_hidden_and_system_dirs() {
        let temp_dir = std::env::temp_dir().join(format!(
            "discover-audio-files-test-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&temp_dir).unwrap();

        // Create standard folder
        let normal_dir = temp_dir.join("music");
        std::fs::create_dir_all(&normal_dir).unwrap();
        std::fs::write(normal_dir.join("song.mp3"), b"").unwrap();

        // Create skipped folders (by name)
        let recycle_dir = temp_dir.join("$RECYCLE.BIN");
        std::fs::create_dir_all(&recycle_dir).unwrap();
        std::fs::write(recycle_dir.join("trash.mp3"), b"").unwrap();

        let sys_vol_dir = temp_dir.join("System Volume Information");
        std::fs::create_dir_all(&sys_vol_dir).unwrap();
        std::fs::write(sys_vol_dir.join("sys.mp3"), b"").unwrap();

        // Create dot folder
        let dot_dir = temp_dir.join(".hidden");
        std::fs::create_dir_all(&dot_dir).unwrap();
        std::fs::write(dot_dir.join("hidden_song.mp3"), b"").unwrap();

        let roots = vec![LibraryRoot {
            path: temp_dir.to_string_lossy().into_owned(),
            label: "Temp".into(),
            mode: LibraryRootMode::LocalScan,
            export_index: false,
            index_updated_at: None,
        }];

        let discovered = super::discover_audio_files(&roots);

        // Verify only the normal song.mp3 is discovered
        assert_eq!(discovered.len(), 1);
        assert_eq!(
            discovered[0].file_name().unwrap().to_string_lossy(),
            "song.mp3"
        );

        // Cleanup
        std::fs::remove_dir_all(&temp_dir).unwrap();
    }

    #[test]
    fn maps_mp4_standard_and_freeform_atoms_end_to_end() {
        let mut ilst = Ilst::new();
        ilst.insert(Atom::new(
            AtomIdent::Fourcc(*b"\xa9alb"),
            AtomData::UTF8("Bach Cantatas, Vol. 30".into()),
        ));
        ilst.insert(Atom::new(
            AtomIdent::Fourcc(*b"\xa9nam"),
            AtomData::UTF8("Cantata BWV 51: Jauchzet Gott in allen Landen".into()),
        ));
        ilst.insert(Atom::new(
            AtomIdent::Fourcc(*b"\xa9wrt"),
            AtomData::UTF8("Johann Sebastian Bach".into()),
        ));
        ilst.insert(Atom::new(
            AtomIdent::Fourcc(*b"\xa9ART"),
            AtomData::UTF8("Carolyn Sampson".into()),
        ));
        ilst.insert(Atom::new(
            AtomIdent::Fourcc(*b"\xa9day"),
            AtomData::UTF8("2005".into()),
        ));
        ilst.insert(Atom::new(
            AtomIdent::Fourcc(*b"trkn"),
            AtomData::Unknown {
                code: DataType::Reserved,
                data: vec![0, 0, 0, 1, 0, 12, 0, 0],
            },
        ));
        ilst.insert(Atom::new(
            AtomIdent::Fourcc(*b"disk"),
            AtomData::Unknown {
                code: DataType::Reserved,
                data: vec![0, 0, 0, 1, 0, 2],
            },
        ));
        ilst.insert(Atom::new(
            AtomIdent::Freeform {
                mean: Cow::Borrowed("com.apple.iTunes"),
                name: Cow::Borrowed("ENSEMBLE"),
            },
            AtomData::UTF8("Bach Collegium Japan".into()),
        ));
        ilst.insert(Atom::new(
            AtomIdent::Fourcc(*b"\xa9con"),
            AtomData::UTF8("Masaaki Suzuki".into()),
        ));
        ilst.insert(Atom::new(
            AtomIdent::Freeform {
                mean: Cow::Borrowed("com.apple.iTunes"),
                name: Cow::Borrowed("GENRE"),
            },
            AtomData::UTF8("Classical".into()),
        ));
        ilst.insert(Atom::new(
            AtomIdent::Freeform {
                mean: Cow::Borrowed("com.apple.iTunes"),
                name: Cow::Borrowed("GENRE"),
            },
            AtomData::UTF8("Vocal".into()),
        ));
        ilst.insert(Atom::new(
            AtomIdent::Fourcc(*b"isrc"),
            AtomData::UTF8("SEAEN0451010".into()),
        ));

        let mut raw_tags = BTreeMap::new();
        let generic_tag: Tag = ilst.clone().into();
        collect_raw_tags_from_tag(&generic_tag, &mut raw_tags);
        merge_mp4_ilst_tags(&mut raw_tags, &ilst);
        normalize_raw_tag_values(&mut raw_tags);

        let mapped = map_fields(
            &raw_tags,
            &default_field_mappings(),
            "MP4",
            &compile_catalog_rules(&default_catalog_rules()),
        );

        assert_eq!(mapped.get("album"), Some(&vec!["Bach Cantatas, Vol. 30".into()]));
        assert_eq!(
            mapped.get("title"),
            Some(&vec!["Cantata BWV 51: Jauchzet Gott in allen Landen".into()])
        );
        assert_eq!(
            mapped.get("composer"),
            Some(&vec!["Johann Sebastian Bach".into()])
        );
        assert_eq!(mapped.get("soloist"), Some(&vec!["Carolyn Sampson".into()]));
        assert_eq!(
            mapped.get("ensemble"),
            Some(&vec!["Bach Collegium Japan".into()]),
            "raw_tags were: {raw_tags:?}"
        );
        assert_eq!(
            mapped.get("conductor"),
            Some(&vec!["Masaaki Suzuki".into()]),
            "raw_tags were: {raw_tags:?}"
        );
        assert_eq!(
            mapped.get("genre"),
            Some(&vec!["Classical".into(), "Vocal".into()]),
            "raw_tags were: {raw_tags:?}"
        );
        assert_eq!(raw_tags.get("ISRC"), Some(&vec!["SEAEN0451010".into()]));
        assert_eq!(mapped.get("year"), Some(&vec!["2005".into()]));
        assert_eq!(mapped.get("catalog"), Some(&vec!["BWV 51".into()]));
    }

    #[test]
    fn embedded_mp4_picture_is_cached_when_present() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock should be after unix epoch")
            .as_nanos();
        let temp_root = std::env::temp_dir().join(format!("aria-mp4-art-test-{unique}"));
        let cache_root = temp_root.join("cache");
        let track_path = temp_root.join("track.m4a");
        std::fs::create_dir_all(&temp_root).expect("temp directory should be created");
        std::fs::write(&track_path, b"placeholder").expect("placeholder track should be written");

        let mut ilst = Ilst::new();
        ilst.insert_picture(
            Picture::unchecked(vec![0xFF, 0xD8, 0xFF, 0xD9])
                .pic_type(PictureType::Other)
                .mime_type(MimeType::Jpeg)
                .build(),
        );

        let album_art = cache_first_mp4_picture(&track_path, &cache_root, &ilst)
            .expect("expected embedded mp4 art to be cached");

        assert!(album_art.starts_with(&cache_root));
        assert_eq!(album_art.extension().and_then(|extension| extension.to_str()), Some("jpg"));
        assert!(
            std::fs::metadata(&album_art)
                .map(|metadata| metadata.len() > 0)
                .unwrap_or(false),
            "expected cached embedded art to be non-empty"
        );

        std::fs::remove_dir_all(&temp_root).ok();
    }

    #[test]
    fn embedded_flac_art_wins_over_empty_sidecar() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock should be after unix epoch")
            .as_nanos();
        let temp_root = std::env::temp_dir().join(format!("aria-flac-art-test-{unique}"));
        let cache_root = temp_root.join("cache");
        std::fs::create_dir_all(&temp_root).expect("temp directory should be created");

        let flac_path = temp_root.join("01-allegro.flac");
        let embedded_pic = Picture::unchecked(vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0xFF, 0xD9])
            .pic_type(PictureType::CoverFront)
            .mime_type(MimeType::Jpeg)
            .build();
        write_minimal_flac(
            &flac_path,
            &[("ALBUM", "Bach Keyboard Concertos")],
            Some(embedded_pic),
        );
        // Empty sidecar file should NOT override embedded FLAC art
        std::fs::write(temp_root.join("cover.jpg"), []).expect("empty sidecar should be written");

        let album_art = find_album_art(&flac_path, &cache_root)
            .expect("flac fixture should resolve embedded album art");

        assert!(
            album_art.starts_with(&cache_root),
            "expected embedded FLAC art to be cached before any sidecar fallback"
        );
        assert!(
            std::fs::metadata(&album_art)
                .map(|metadata| metadata.len() > 0)
                .unwrap_or(false),
            "expected cached embedded art to be non-empty"
        );

        let _ = std::fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn sidecar_lookup_skips_zero_byte_files() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock should be after unix epoch")
            .as_nanos();
        let temp_root = std::env::temp_dir().join(format!("aria-sidecar-test-{unique}"));
        let cache_root = temp_root.join("cache");
        std::fs::create_dir_all(&temp_root).expect("temp directory should be created");

        let track_path = temp_root.join("track.mp3");
        std::fs::write(&track_path, b"not audio but good enough for path lookup")
            .expect("track placeholder should be written");
        std::fs::write(temp_root.join("cover.jpg"), [])
            .expect("empty cover placeholder should be written");
        std::fs::write(
            temp_root.join("front.png"),
            [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0],
        )
        .expect("fallback art should be written");

        let album_art = find_album_art(&track_path, &cache_root)
            .expect("expected non-empty fallback sidecar to be selected");

        assert_eq!(album_art, temp_root.join("front.png"));

        std::fs::remove_dir_all(&temp_root).ok();
    }

    #[test]
    fn mp4_sidecar_is_used_when_embedded_art_is_missing() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock should be after unix epoch")
            .as_nanos();
        let temp_root = std::env::temp_dir().join(format!("aria-mp4-sidecar-test-{unique}"));
        let cache_root = temp_root.join("cache");
        std::fs::create_dir_all(&temp_root).expect("temp directory should be created");

        let track_path = temp_root.join("track.m4a");
        std::fs::write(&track_path, b"not a real mp4 but enough to force sidecar fallback")
            .expect("track placeholder should be written");
        std::fs::write(temp_root.join("cover.jpg"), [0xFF, 0xD8, 0xFF, 0xD9])
            .expect("sidecar art should be written");

        let album_art = find_album_art(&track_path, &cache_root)
            .expect("expected sidecar art fallback for mp4 track without embedded art");

        assert_eq!(album_art, temp_root.join("cover.jpg"));

        std::fs::remove_dir_all(&temp_root).ok();
    }

    #[test]
    fn embedded_flac_webp_art_is_extracted_and_cached() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock should be after unix epoch")
            .as_nanos();
        let temp_root = std::env::temp_dir().join(format!("aria-flac-webp-art-test-{unique}"));
        let cache_root = temp_root.join("cache");
        std::fs::create_dir_all(&temp_root).expect("temp directory should be created");

        let flac_path = temp_root.join("01-trout.flac");
        let webp_bytes = b"RIFF\x14\x00\x00\x00WEBPVP8 \x08\x00\x00\x00\x00\x00\x00\x00".to_vec();
        let embedded_pic = Picture::unchecked(webp_bytes.clone())
            .pic_type(PictureType::CoverFront)
            .mime_type(MimeType::Unknown("image/webp".into()))
            .build();
        write_minimal_flac(
            &flac_path,
            &[("ALBUM", "Trout Quintet")],
            Some(embedded_pic),
        );

        let album_art = find_album_art(&flac_path, &cache_root)
            .expect("flac fixture with embedded WebP art should resolve cover");

        assert!(album_art.starts_with(&cache_root));
        assert_eq!(
            album_art.extension().and_then(|ext| ext.to_str()),
            Some("webp")
        );
        assert_eq!(
            std::fs::read(&album_art).expect("cached webp cover should be readable"),
            webp_bytes
        );

        let _ = std::fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn sidecar_webp_art_is_discovered() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock should be after unix epoch")
            .as_nanos();
        let temp_root = std::env::temp_dir().join(format!("aria-sidecar-webp-test-{unique}"));
        let cache_root = temp_root.join("cache");
        std::fs::create_dir_all(&temp_root).expect("temp directory should be created");

        let track_path = temp_root.join("track.mp3");
        std::fs::write(&track_path, b"not audio").expect("track placeholder should be written");
        std::fs::write(
            temp_root.join("cover.webp"),
            b"RIFF\x14\x00\x00\x00WEBPVP8 \x08\x00\x00\x00\x00\x00\x00\x00",
        )
        .expect("webp sidecar should be written");

        let album_art = find_album_art(&track_path, &cache_root)
            .expect("expected cover.webp sidecar to be discovered");

        assert_eq!(album_art, temp_root.join("cover.webp"));

        let _ = std::fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn composer_aware_catalog_rules_extract_wab_for_bruckner() {
        let rules = compile_catalog_rules(&default_catalog_rules());
        let raw_tags = BTreeMap::from([
            ("COMPOSER".into(), vec!["Anton Bruckner".into()]),
            (
                "TITLE".into(),
                vec!["Symphony No. 4 in E-flat major, WAB 104".into()],
            ),
        ]);

        let values = extract_catalog_numbers(&raw_tags, &rules);

        assert_eq!(values, vec!["WAB 104"]);
    }

    #[test]
    fn composer_aware_catalog_rules_skip_wab_when_composer_does_not_match() {
        let rules = compile_catalog_rules(&default_catalog_rules());
        let raw_tags = BTreeMap::from([
            ("COMPOSER".into(), vec!["Wolfgang Amadeus Mozart".into()]),
            ("TITLE".into(), vec!["Symphony in C major, WAB 104".into()]),
        ]);

        let values = extract_catalog_numbers(&raw_tags, &rules);

        assert!(values.is_empty());
    }

    #[test]
    fn composer_aware_catalog_rules_allow_explicit_label_when_composer_is_missing() {
        let rules = compile_catalog_rules(&default_catalog_rules());
        let raw_tags = BTreeMap::from([(
            "TITLE".into(),
            vec![
                "Messiah, HWV 56, Pt. 1: No. 20, Aria. He Shall Feed His Flock Like a Shepherd (Alto/Soprano)"
                    .into(),
            ],
        )]);

        let values = extract_catalog_numbers(&raw_tags, &rules);

        assert_eq!(values, vec!["HWV 56"]);
    }

    #[test]
    fn catalog_rules_respect_source_tag_priority_before_falling_back_to_album() {
        let rules = compile_catalog_rules(&default_catalog_rules());
        let raw_tags = BTreeMap::from([
            ("COMPOSER".into(), vec!["Johann Sebastian Bach".into()]),
            (
                "TITLE".into(),
                vec!["Keyboard Partita No. 2 in C Minor, BWV 826: I. Sinfonia".into()],
            ),
            ("ALBUM".into(), vec!["Bach: 6 Partitas, BWV 825-830".into()]),
        ]);

        let values = extract_catalog_numbers(&raw_tags, &rules);

        assert_eq!(values, vec!["BWV 826"]);
    }

    #[test]
    fn catalog_rules_prefer_last_matching_title_segment_for_track_catalogs() {
        let rules = compile_catalog_rules(&default_catalog_rules());
        let raw_tags = BTreeMap::from([
            ("COMPOSER".into(), vec!["Johann Sebastian Bach".into()]),
            (
                "TITLE".into(),
                vec![
                    "Das Wohltemperierte Klavier: Book 1, BWV 846-869: Präludium Es-Dur, BWV 852"
                        .into(),
                ],
            ),
        ]);

        let values = extract_catalog_numbers(&raw_tags, &rules);

        assert_eq!(values, vec!["BWV 852"]);
    }

    #[test]
    fn catch_all_op_rule_applies_when_no_composer_specific_label_matches() {
        let rules = compile_catalog_rules(&default_catalog_rules());
        let raw_tags = BTreeMap::from([
            ("COMPOSER".into(), vec!["Ludwig van Beethoven".into()]),
            (
                "TITLE".into(),
                vec!["Piano Sonata No. 23 in F minor, Op. 57".into()],
            ),
        ]);

        let values = extract_catalog_numbers(&raw_tags, &rules);

        assert_eq!(values, vec!["Op. 57"]);
    }

    #[test]
    fn haydn_hob_catalog_extracts_sectioned_catalog_number() {
        let rules = compile_catalog_rules(&default_catalog_rules());
        let raw_tags = BTreeMap::from([
            ("COMPOSER".into(), vec!["Joseph Haydn".into()]),
            (
                "TITLE".into(),
                vec!["String Quartet in C major, Hob. IIIb:2".into()],
            ),
        ]);

        let values = extract_catalog_numbers(&raw_tags, &rules);

        assert_eq!(values, vec!["Hob. IIIb:2"]);
    }

    #[test]
    fn haydn_hob_catalog_allows_missing_colon_before_number() {
        let rules = compile_catalog_rules(&default_catalog_rules());
        let raw_tags = BTreeMap::from([
            ("COMPOSER".into(), vec!["Franz Joseph Haydn".into()]),
            (
                "TITLE".into(),
                vec!["Piano Sonata in E-flat major, Hob. XVI 52".into()],
            ),
        ]);

        let values = extract_catalog_numbers(&raw_tags, &rules);

        assert_eq!(values, vec!["Hob. XVI 52"]);
    }

    #[test]
    fn id3v2_export_updates_known_frame_values() {
        let mut tag = Id3v2Tag::new();
        write_values_to_id3v2_tag(
            &mut tag,
            "TCOM",
            &["Claude Debussy".into(), "Maurice Ravel".into()],
        );

        let frame_id = FrameId::new("TCOM").expect("TCOM should be a valid frame id");
        let composers = tag
            .get_text(&frame_id)
            .expect("composer frame should be written")
            .split('\0')
            .collect::<Vec<_>>();
        assert_eq!(composers, vec!["Claude Debussy", "Maurice Ravel"]);
    }

    #[test]
    fn id3v2_export_uses_user_text_for_custom_tags() {
        let mut tag = Id3v2Tag::new();
        write_values_to_id3v2_tag(
            &mut tag,
            "CATALOG",
            &["BWV 1007".into(), "BWV 1008".into()],
        );

        assert_eq!(tag.get_user_text("CATALOG"), Some("BWV 1007; BWV 1008"));
    }

    #[test]
    fn vorbis_export_replaces_target_tag_with_all_values() {
        let mut tag = VorbisComments::new();
        tag.push("CATALOGNUMBER".into(), "OLD 1".into());
        tag.push("CATALOGNUMBER".into(), "OLD 2".into());

        write_values_to_vorbis_tag(
            &mut tag,
            "CATALOGNUMBER",
            &["HOB. XVI 52".into(), "OP. 57".into()],
        );

        let values = tag.get_all("CATALOGNUMBER").collect::<Vec<_>>();
        assert_eq!(values, vec!["HOB. XVI 52", "OP. 57"]);
    }

    #[test]
    fn mp4_freeform_ident_parser_preserves_explicit_mean_and_name() {
        let ident = parse_mp4_freeform_ident("----:com.apple.iTunes:CATALOGNUMBER");

        assert!(matches!(
            ident,
            AtomIdent::Freeform { mean, name }
                if mean == "com.apple.iTunes" && name == "CATALOGNUMBER"
        ));

        let canonicalized = parse_mp4_freeform_ident("----:COM.APPLE.ITUNES:ENSEMBLE");
        assert!(matches!(
            canonicalized,
            AtomIdent::Freeform { mean, name }
                if mean == "com.apple.iTunes" && name == "ENSEMBLE"
        ));
    }

    #[test]
    fn normalize_tag_name_preserves_mp4_itunes_mean_case() {
        assert_eq!(
            normalize_tag_name("----:com.apple.iTunes:ENSEMBLE"),
            "----:com.apple.iTunes:ENSEMBLE"
        );
        assert_eq!(
            normalize_tag_name("----:COM.APPLE.ITUNES:conductor"),
            "----:com.apple.iTunes:CONDUCTOR"
        );
        assert_eq!(normalize_tag_name("©alb"), "©ALB");
    }

    #[test]
    fn ilst_export_replaces_legacy_uppercased_freeform_atom_without_duplicates() {
        let mut tag = Ilst::new();
        tag.insert(Atom::new(
            AtomIdent::Freeform {
                mean: Cow::Owned("COM.APPLE.ITUNES".into()),
                name: Cow::Owned("ENSEMBLE".into()),
            },
            AtomData::UTF8("Old Orchestra".into()),
        ));

        write_values_to_ilst_tag(
            &mut tag,
            "----:com.apple.iTunes:ENSEMBLE",
            &["Berliner Philharmoniker".into()],
        );

        let matching: Vec<_> = (&tag)
            .into_iter()
            .filter(|atom| {
                matches!(
                    atom.ident(),
                    AtomIdent::Freeform { mean, name }
                        if mean.eq_ignore_ascii_case("com.apple.iTunes")
                            && name.eq_ignore_ascii_case("ENSEMBLE")
                )
            })
            .collect();
        assert_eq!(matching.len(), 1);
        assert!(matches!(
            matching[0].ident(),
            AtomIdent::Freeform { mean, name }
                if mean == "com.apple.iTunes" && name == "ENSEMBLE"
        ));
    }

    #[test]
    fn ilst_export_writes_and_clears_mp4_fourcc_conductor_atom() {
        let mut tag = Ilst::new();
        write_values_to_ilst_tag(&mut tag, "©CON", &["Masaaki Suzuki".into()]);

        let con_atoms: Vec<_> = (&tag)
            .into_iter()
            .filter(|atom| matches!(atom.ident(), AtomIdent::Fourcc(fourcc) if fourcc == b"\xa9con"))
            .collect();
        assert_eq!(con_atoms.len(), 1);
        assert_eq!(
            con_atoms[0].data().collect::<Vec<_>>(),
            vec![&AtomData::UTF8("Masaaki Suzuki".into())]
        );

        // Clearing removes the FourCC atom cleanly
        write_values_to_ilst_tag(&mut tag, "©CON", &[]);
        let remaining = (&tag)
            .into_iter()
            .filter(|atom| matches!(atom.ident(), AtomIdent::Fourcc(fourcc) if fourcc == b"\xa9con"))
            .count();
        assert_eq!(remaining, 0);
    }

    #[test]
    fn id3v2_and_mp4_mappings_and_catalog_extraction_work_out_of_the_box() {
        let mappings = aria_domain::default_field_mappings();
        let rules = compile_catalog_rules(&default_catalog_rules());

        // MP3 with native ID3v2 frame IDs + non-ASCII composer (Händel)
        let mp3_raw = BTreeMap::from([
            ("TALB".into(), vec!["Messiah".into()]),
            ("TIT2".into(), vec!["Messiah, HWV 56: Hallelujah".into()]),
            ("TCOM".into(), vec!["Georg Friedrich Händel".into()]),
            ("TPE3".into(), vec!["John Eliot Gardiner".into()]),
            ("TPE1".into(), vec!["Monteverdi Choir".into()]),
            ("TDRC".into(), vec!["1983".into()]),
            ("TPOS".into(), vec!["1/2".into()]),
            ("TRCK".into(), vec!["12".into()]),
        ]);
        let mp3_mapped = map_fields(&mp3_raw, &mappings, "MP3", &rules);
        assert_eq!(mp3_mapped.get("album"), Some(&vec!["Messiah".to_string()]));
        assert_eq!(mp3_mapped.get("composer"), Some(&vec!["Georg Friedrich Händel".to_string()]));
        assert_eq!(mp3_mapped.get("conductor"), Some(&vec!["John Eliot Gardiner".to_string()]));
        assert_eq!(mp3_mapped.get("catalog"), Some(&vec!["HWV 56".to_string()]));
        assert_eq!(mp3_mapped.get("year"), Some(&vec!["1983".to_string()]));
        assert_eq!(mp3_mapped.get("track_number"), Some(&vec!["12".to_string()]));

        // MP4 with native atoms (©NAM, ©WRT)
        let mp4_raw = BTreeMap::from([
            ("©ALB".into(), vec!["Mozart Piano Concertos".into()]),
            ("©NAM".into(), vec!["Piano Concerto No. 20 in D Minor, K. 466: I. Allegro".into()]),
            ("©WRT".into(), vec!["Wolfgang Amadeus Mozart".into()]),
        ]);
        let mp4_mapped = map_fields(&mp4_raw, &mappings, "MP4", &rules);
        assert_eq!(mp4_mapped.get("catalog"), Some(&vec!["K. 466".to_string()]));

        // Ambiguous single-letter catalog (K) must NOT match when composer is missing
        let untagged_raw = BTreeMap::from([("TITLE".into(), vec!["Track K 466".into()])]);
        let untagged_catalog = extract_catalog_numbers(&untagged_raw, &rules);
        assert!(untagged_catalog.is_empty());
    }

    #[tokio::test]
    async fn set_field_mappings_and_catalog_rules_preserve_remote_album_path_and_empty_raw_tags() {
        let mut remote_with_raw = ScannedTrack {
            id: "remote_1".into(),
            path: "remote://t1/Bach/01.flac".into(),
            ..Default::default()
        };
        remote_with_raw.audio.format = "FLAC".into();
        remote_with_raw.raw_tags.insert("ALBUM".into(), vec!["Goldberg".into()]);
        remote_with_raw
            .mapped_fields
            .insert("album_path".into(), vec!["Bach/Goldberg".into()]);

        let mut remote_without_raw = ScannedTrack {
            id: "remote_2".into(),
            path: "remote://t1/Mozart/01.flac".into(),
            ..Default::default()
        };
        remote_without_raw.audio.format = "FLAC".into();
        remote_without_raw
            .mapped_fields
            .insert("album".into(), vec!["Requiem".into()]);
        remote_without_raw
            .mapped_fields
            .insert("album_path".into(), vec!["Mozart/Requiem".into()]);

        let snapshot = LibrarySnapshot {
            tracks: vec![remote_with_raw, remote_without_raw],
            ..Default::default()
        };
        let service = LibraryService::with_snapshot(snapshot);

        let after_mappings = service
            .set_field_mappings(aria_domain::default_field_mappings())
            .await;
        assert_eq!(
            after_mappings.tracks[0].mapped_fields.get("album_path"),
            Some(&vec!["Bach/Goldberg".to_string()])
        );
        assert_eq!(
            after_mappings.tracks[1].mapped_fields.get("album"),
            Some(&vec!["Requiem".to_string()])
        );
        assert_eq!(
            after_mappings.tracks[1].mapped_fields.get("album_path"),
            Some(&vec!["Mozart/Requiem".to_string()])
        );

        let after_rules = service
            .set_catalog_rules(default_catalog_rules())
            .await
            .expect("set catalog rules");
        assert_eq!(
            after_rules.tracks[0].mapped_fields.get("album_path"),
            Some(&vec!["Bach/Goldberg".to_string()])
        );
        assert_eq!(
            after_rules.tracks[1].mapped_fields.get("album"),
            Some(&vec!["Requiem".to_string()])
        );
    }

    #[test]
    fn discover_audio_files_deduplicates_overlapping_roots() {
        let base = std::env::temp_dir().join(format!(
            "aria_overlap_roots_test_{}",
            std::process::id()
        ));
        let sub = base.join("Bach");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&sub).unwrap();
        let track = sub.join("01.flac");
        std::fs::write(&track, b"stub").unwrap();

        let roots = vec![
            LibraryRoot {
                path: base.to_string_lossy().to_string(),
                label: "base".into(),
                mode: LibraryRootMode::LocalScan,
                export_index: false,
                index_updated_at: None,
            },
            LibraryRoot {
                path: sub.to_string_lossy().to_string(),
                label: "sub".into(),
                mode: LibraryRootMode::LocalScan,
                export_index: false,
                index_updated_at: None,
            },
        ];
        let discovered = discover_audio_files(&roots);
        assert_eq!(discovered.len(), 1);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn rescan_tracks_reimports_external_tag_and_art_changes() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock should be after unix epoch")
            .as_nanos();
        let temp_root = std::env::temp_dir().join(format!("aria-rescan-album-test-{unique}"));
        let cache_root = temp_root.join("cache");
        std::fs::create_dir_all(&temp_root).expect("temp directory should be created");

        let track1_path = temp_root.join("01-prelude.flac");
        let track2_path = temp_root.join("02-fugue.flac");
        let initial_art = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0xAA, 0xFF, 0xD9];
        let updated_art = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0xBB, 0xCC, 0xFF, 0xD9];

        write_minimal_flac(
            &track1_path,
            &[
                ("ALBUM", "Old Album Title"),
                ("TITLE", "Prelude in C major"),
                ("COMPOSER", "Bach"),
            ],
            Some(
                Picture::unchecked(initial_art.clone())
                    .pic_type(PictureType::CoverFront)
                    .mime_type(MimeType::Jpeg)
                    .build(),
            ),
        );
        write_minimal_flac(
            &track2_path,
            &[
                ("ALBUM", "Old Album Title"),
                ("TITLE", "Fugue in C major"),
                ("COMPOSER", "Bach"),
            ],
            None,
        );

        let mappings = aria_domain::default_field_mappings();
        let catalog_rules = compile_catalog_rules(&default_catalog_rules());
        let initial_t1 = scan_single_track(&track1_path, &mappings, &catalog_rules, &cache_root)
            .expect("initial track 1 scan should succeed");
        let initial_t2 = scan_single_track(&track2_path, &mappings, &catalog_rules, &cache_root)
            .expect("initial track 2 scan should succeed");

        let art_path = PathBuf::from(
            initial_t1
                .album_art_path
                .clone()
                .expect("expected initial embedded art"),
        );
        assert_eq!(std::fs::read(&art_path).unwrap(), initial_art);

        let service = LibraryService::with_snapshot(LibrarySnapshot {
            field_mappings: mappings,
            catalog_rules: default_catalog_rules(),
            tracks: vec![initial_t1, initial_t2],
            ..Default::default()
        });

        // Simulate external tagger editing track 1 (tags + embedded cover art) and track 2
        write_minimal_flac(
            &track1_path,
            &[
                ("ALBUM", "Well-Tempered Clavier Book I"),
                ("TITLE", "Prelude No. 1 in C major, BWV 846"),
                ("COMPOSER", "Johann Sebastian Bach"),
                ("SOLOIST", "Sviatoslav Richter"),
            ],
            Some(
                Picture::unchecked(updated_art.clone())
                    .pic_type(PictureType::CoverFront)
                    .mime_type(MimeType::Jpeg)
                    .build(),
            ),
        );
        write_minimal_flac(
            &track2_path,
            &[
                ("ALBUM", "Well-Tempered Clavier Book I"),
                ("TITLE", "Fugue No. 1 in C major, BWV 846"),
                ("COMPOSER", "Johann Sebastian Bach"),
                ("SOLOIST", "Sviatoslav Richter"),
            ],
            None,
        );

        let refreshed = service
            .rescan_tracks_with_cache_root(
                vec![
                    track1_path.to_string_lossy().into_owned(),
                    track2_path.to_string_lossy().into_owned(),
                ],
                cache_root.clone(),
            )
            .await
            .expect("rescanning album tracks should succeed");

        let t1 = refreshed
            .tracks
            .iter()
            .find(|t| t.path == track1_path.to_string_lossy())
            .expect("track 1 should still be present");
        let t2 = refreshed
            .tracks
            .iter()
            .find(|t| t.path == track2_path.to_string_lossy())
            .expect("track 2 should still be present");

        assert_eq!(
            t1.mapped_fields.get("album"),
            Some(&vec!["Well-Tempered Clavier Book I".to_string()])
        );
        assert_eq!(
            t1.mapped_fields.get("composer"),
            Some(&vec!["Johann Sebastian Bach".to_string()])
        );
        assert_eq!(
            t1.mapped_fields.get("soloist"),
            Some(&vec!["Sviatoslav Richter".to_string()])
        );
        assert_eq!(
            t1.mapped_fields.get("catalog"),
            Some(&vec!["BWV 846".to_string()])
        );
        assert_eq!(
            t2.mapped_fields.get("soloist"),
            Some(&vec!["Sviatoslav Richter".to_string()])
        );
        let refreshed_art_path = PathBuf::from(
            t1.album_art_path
                .clone()
                .expect("expected refreshed embedded art"),
        );
        assert_ne!(
            refreshed_art_path, art_path,
            "content-hashed artwork path should change when embedded art changes"
        );
        assert_eq!(
            std::fs::read(&refreshed_art_path).unwrap(),
            updated_art,
            "rescan should cache updated embedded artwork"
        );
        assert!(
            refreshed
                .tag_inventory
                .iter()
                .any(|entry| entry.tag == "SOLOIST" && entry.occurrences == 2),
            "tag inventory should reflect newly imported tags"
        );

        // Remote-only selection should be rejected cleanly
        let remote_err = service
            .rescan_tracks_with_cache_root(
                vec!["remote://target-1/Bach/01.flac".into()],
                cache_root.clone(),
            )
            .await
            .expect_err("remote-only rescan should fail");
        assert!(matches!(remote_err, LibraryError::EmptyRescanSelection));

        // Missing file reports TrackRescanFailure while still updating readable sibling tracks
        std::fs::remove_file(&track2_path).expect("track 2 should be removable");
        write_minimal_flac(
            &track1_path,
            &[
                ("ALBUM", "Well-Tempered Clavier Book I (Revised)"),
                ("TITLE", "Prelude No. 1 in C major, BWV 846"),
                ("COMPOSER", "Johann Sebastian Bach"),
            ],
            None,
        );
        let partial_err = service
            .rescan_tracks_with_cache_root(
                vec![
                    track1_path.to_string_lossy().into_owned(),
                    track2_path.to_string_lossy().into_owned(),
                ],
                cache_root.clone(),
            )
            .await
            .expect_err("missing file should report rescan failure");
        assert!(matches!(partial_err, LibraryError::TrackRescanFailure { .. }));
        let after_partial = service.snapshot().await;
        let t1_after_partial = after_partial
            .tracks
            .iter()
            .find(|t| t.path == track1_path.to_string_lossy())
            .expect("track 1 should still exist");
        assert_eq!(
            t1_after_partial.mapped_fields.get("album"),
            Some(&vec!["Well-Tempered Clavier Book I (Revised)".to_string()])
        );

        let _ = std::fs::remove_dir_all(&temp_root);
    }

    #[tokio::test]
    async fn merge_remote_tracks_prunes_superseded_ids_in_refreshed_folders() {
        let old_track = ScannedTrack {
            id: "trk_old".into(),
            path: "remote://t1/Bach/Goldberg/01 - Old Title.flac".into(),
            ..Default::default()
        };
        let other_album_track = ScannedTrack {
            id: "trk_other".into(),
            path: "remote://t1/Mozart/Requiem/01 - Introitus.flac".into(),
            ..Default::default()
        };
        let local_track = ScannedTrack {
            id: "C:\\Music\\local.flac".into(),
            path: "C:\\Music\\local.flac".into(),
            ..Default::default()
        };

        let service = LibraryService::with_snapshot(LibrarySnapshot {
            tracks: vec![old_track, other_album_track, local_track],
            ..Default::default()
        });

        let renamed_track = ScannedTrack {
            id: "trk_new".into(),
            path: "remote://t1/Bach/Goldberg/01 - New Title.flac".into(),
            ..Default::default()
        };

        let merged = service.merge_remote_tracks(vec![renamed_track]).await;
        let ids: Vec<&str> = merged.tracks.iter().map(|t| t.id.as_str()).collect();
        assert!(!ids.contains(&"trk_old"), "superseded remote track ID in refreshed folder should be removed");
        assert!(ids.contains(&"trk_new"), "new remote track ID should be added");
        assert!(ids.contains(&"trk_other"), "remote tracks in other folders must remain");
        assert!(ids.contains(&"C:\\Music\\local.flac"), "local tracks must remain");
    }

    #[test]
    fn probe_duration_ms_with_symphonia_reads_wav_fixture_duration() {
        let wav_path = std::env::temp_dir().join(format!(
            "aria_library_symphonia_duration_{}.wav",
            std::process::id()
        ));
        let sample_rate: u32 = 44_100;
        let channels: u16 = 2;
        let bits_per_sample: u16 = 16;
        let num_frames: u32 = 88_200; // 2.0 seconds
        let byte_rate = sample_rate * u32::from(channels) * u32::from(bits_per_sample / 8);
        let block_align = channels * (bits_per_sample / 8);
        let data_size = num_frames * u32::from(block_align);
        let riff_size = 36 + data_size;

        let mut bytes = Vec::with_capacity((44 + data_size) as usize);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&riff_size.to_le_bytes());
        bytes.extend_from_slice(b"WAVE");
        bytes.extend_from_slice(b"fmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&channels.to_le_bytes());
        bytes.extend_from_slice(&sample_rate.to_le_bytes());
        bytes.extend_from_slice(&byte_rate.to_le_bytes());
        bytes.extend_from_slice(&block_align.to_le_bytes());
        bytes.extend_from_slice(&bits_per_sample.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_size.to_le_bytes());
        bytes.resize(44 + data_size as usize, 0u8);
        std::fs::write(&wav_path, bytes).expect("should write wav fixture");

        let probed = super::probe_duration_ms_with_symphonia(&wav_path);
        assert_eq!(probed, Some(2_000));

        let _ = std::fs::remove_file(&wav_path);
    }

    #[tokio::test]
    async fn mixed_local_and_portable_roots_merge_prune_and_protect_readonly_tags() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let test_base = std::env::temp_dir().join(format!(
            "aria_mixed_roots_test_{}_{unique}",
            std::process::id()
        ));
        let local_root = test_base.join("local");
        let cloud_root = test_base.join("cloud_mount");
        let cache_root = test_base.join("cache");
        std::fs::create_dir_all(&local_root).unwrap();
        std::fs::create_dir_all(&cloud_root).unwrap();

        // Create a real WAV fixture in local_root (and a decoy file inside _aria_index to ensure skip)
        let local_wav = local_root.join("01-local.wav");
        write_minimal_wav(
            &local_wav,
            &[
                ("IPRD", "Local Album"),
                ("INAM", "Local Symphony"),
                ("IART", "Local Ensemble"),
            ],
        );
        let ignored_dir = local_root.join(aria_domain::PORTABLE_INDEX_DIR);
        std::fs::create_dir_all(&ignored_dir).unwrap();
        std::fs::write(ignored_dir.join("ignored.mp3"), b"stub").unwrap();

        // Write a portable index into cloud_root (with NO audio files on disk)
        let cloud_index_dir = cloud_root.join(aria_domain::PORTABLE_INDEX_DIR);
        std::fs::create_dir_all(&cloud_index_dir).unwrap();
        let cloud_index = aria_domain::PortableLibraryIndex {
            version: aria_domain::PORTABLE_INDEX_VERSION,
            generated_at: "2026-12-13T12:00:00Z".into(),
            tracks: vec![aria_domain::PortableTrackEntry {
                relative_path: "Beethoven/01-cloud.flac".into(),
                file_name: "01-cloud.flac".into(),
                file_size_bytes: Some(4096),
                modified_unix_secs: Some(1_700_000_000),
                art_file: None,
                audio: AudioPropertiesSnapshot {
                    format: "FLAC".into(),
                    duration_ms: 300_000,
                    sample_rate: Some(44_100),
                    bit_depth: Some(16),
                    channels: Some(2),
                },
                raw_tags: BTreeMap::from([
                    ("ALBUM".into(), vec!["Cloud Album".into()]),
                    ("TITLE".into(), vec!["Symphony No. 5, Op. 67".into()]),
                    ("COMPOSER".into(), vec!["Ludwig van Beethoven".into()]),
                ]),
            }],
        };
        std::fs::write(
            cloud_index_dir.join(aria_domain::PORTABLE_INDEX_FILE_JSON),
            serde_json::to_vec(&cloud_index).unwrap(),
        )
        .unwrap();

        let service = LibraryService::new();
        service
            .add_root_with_options(
                local_root.to_string_lossy().into_owned(),
                LibraryRootMode::LocalScan,
                Some(true),
            )
            .await
            .expect("add local root");
        service
            .add_root_with_options(
                cloud_root.to_string_lossy().into_owned(),
                LibraryRootMode::PortableIndex,
                None,
            )
            .await
            .expect("add portable root");

        // Also merge a remote:// track to confirm it survives mixed scans and root removals
        service
            .merge_remote_tracks(vec![ScannedTrack {
                id: "remote-1".into(),
                path: "remote://gdrive_1/Mozart/01.flac".into(),
                file_name: "01.flac".into(),
                album_art_path: None,
                file_size_bytes: None,
                modified_unix_secs: None,
                audio: AudioPropertiesSnapshot::default(),
                raw_tags: BTreeMap::new(),
                mapped_fields: BTreeMap::from([("title".into(), vec!["Remote Track".into()])]),
            }])
            .await;

        let (events, mut rx) = broadcast::channel(64);
        service.start_scan(events).await.expect("start mixed scan");

        // Wait for completed SnapshotChanged with is_scanning == false
        let final_snapshot = loop {
            match rx.recv().await {
                Ok(AppEvent::Library(LibraryEvent::SnapshotChanged(snap)))
                    if !snap.is_scanning =>
                {
                    break snap;
                }
                Ok(_) => continue,
                Err(_) => panic!("event channel closed before scan completed"),
            }
        };

        assert_eq!(final_snapshot.tracks.len(), 3, "expected local + cloud + remote track");
        assert!(
            local_root
                .join(aria_domain::PORTABLE_INDEX_DIR)
                .join(aria_domain::PORTABLE_INDEX_FILE_GZ)
                .is_file(),
            "LocalScan root with export_index=true should auto-export index.json.gz"
        );

        let cloud_track = final_snapshot
            .tracks
            .iter()
            .find(|t| t.file_name == "01-cloud.flac")
            .expect("cloud track should be imported");
        assert_eq!(
            cloud_track.mapped_fields.get("catalog"),
            Some(&vec!["Op. 67".to_string()])
        );

        // Editing tags on a PortableIndex track must be rejected as read-only
        let edit_err = service
            .edit_track_tags(aria_domain::TrackTagEditRequest {
                track_paths: vec![cloud_track.path.clone()],
                updates: vec![aria_domain::TrackTagEditUpdate {
                    tag_name: "TITLE".into(),
                    values: vec!["Edited".into()],
                }],
            })
            .await;
        assert!(
            matches!(edit_err, Err(LibraryError::PortableIndexReadOnly { .. })),
            "expected PortableIndexReadOnly error, got: {edit_err:?}"
        );

        // Removing the cloud root immediately prunes only cloud tracks, keeping local + remote
        let after_remove = service
            .remove_root(cloud_root.to_string_lossy().into_owned())
            .await;
        assert_eq!(after_remove.roots.len(), 1);
        assert_eq!(after_remove.tracks.len(), 2);
        assert!(after_remove.tracks.iter().any(|t| t.file_name == "01-local.wav"));
        assert!(after_remove.tracks.iter().any(|t| t.path.starts_with("remote://")));

        let _ = std::fs::remove_dir_all(&test_base);
        let _ = std::fs::remove_dir_all(&cache_root);
    }

    #[tokio::test]
    async fn incremental_scan_skips_unchanged_baselines_legacy_detects_modified_and_supports_force_full() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let test_base = std::env::temp_dir().join(format!(
            "aria_incremental_scan_test_{}_{unique}",
            std::process::id()
        ));
        let root_dir = test_base.join("library");
        let cache_root = test_base.join("cache");
        std::fs::create_dir_all(&root_dir).unwrap();

        let existing_wav = root_dir.join("01-existing.wav");
        let modified_wav = root_dir.join("02-modified.wav");
        write_minimal_wav(
            &existing_wav,
            &[("IPRD", "Disk Album"), ("INAM", "Disk Title")],
        );
        write_minimal_wav(
            &modified_wav,
            &[("IPRD", "Mod Album"), ("INAM", "Original Title")],
        );

        let (mod_size, mod_mtime) = super::read_file_stat(&modified_wav);
        assert!(mod_size.is_some() && mod_mtime.is_some());

        // Seed library with:
        // - 01-existing.wav as a legacy row (no file_size_bytes/modified_unix_secs) with a sentinel tag
        // - 02-modified.wav with stale file_size_bytes so incremental scan detects modification
        let existing_track = ScannedTrack {
            id: existing_wav.to_string_lossy().into_owned(),
            path: existing_wav.to_string_lossy().into_owned(),
            file_name: "01-existing.wav".into(),
            album_art_path: None,
            file_size_bytes: None,
            modified_unix_secs: None,
            audio: AudioPropertiesSnapshot {
                format: "WAV".into(),
                duration_ms: 1000,
                sample_rate: Some(44_100),
                bit_depth: Some(16),
                channels: Some(2),
            },
            raw_tags: BTreeMap::from([
                ("ALBUM".into(), vec!["Cached Album".into()]),
                ("TITLE".into(), vec!["Cached Sentinel".into()]),
            ]),
            mapped_fields: BTreeMap::new(),
        };
        let stale_modified_track = ScannedTrack {
            id: modified_wav.to_string_lossy().into_owned(),
            path: modified_wav.to_string_lossy().into_owned(),
            file_name: "02-modified.wav".into(),
            album_art_path: None,
            file_size_bytes: Some(mod_size.unwrap().saturating_add(17)),
            modified_unix_secs: mod_mtime,
            audio: AudioPropertiesSnapshot {
                format: "WAV".into(),
                duration_ms: 1000,
                sample_rate: Some(44_100),
                bit_depth: Some(16),
                channels: Some(2),
            },
            raw_tags: BTreeMap::from([("TITLE".into(), vec!["Stale Title".into()])]),
            mapped_fields: BTreeMap::new(),
        };

        let root_cfg = LibraryRoot {
            path: root_dir.to_string_lossy().into_owned(),
            label: "library".into(),
            mode: LibraryRootMode::LocalScan,
            export_index: false,
            index_updated_at: None,
        };
        let service = LibraryService::with_snapshot(LibrarySnapshot {
            roots: vec![root_cfg.clone()],
            tracks: vec![existing_track, stale_modified_track],
            ..Default::default()
        });

        // 1. First incremental scan:
        //    - legacy 01-existing.wav is baselined without re-reading disk tags
        //    - 02-modified.wav is re-read because size changed
        let snap_before = service.snapshot().await;
        let first_res = super::scan_library_incremental(
            std::slice::from_ref(&root_cfg),
            &snap_before.tracks,
            &snap_before.field_mappings,
            &snap_before.catalog_rules,
            &cache_root,
            None,
            "indexing",
            false,
            std::slice::from_ref(&root_cfg),
        )
        .expect("first incremental scan");
        assert_eq!(first_res.unchanged_tracks, 1);
        assert_eq!(first_res.updated_tracks, 1);
        assert_eq!(first_res.new_tracks, 0);
        assert_eq!(first_res.removed_tracks, 0);

        let t1 = first_res
            .artifacts
            .tracks
            .iter()
            .find(|t| t.file_name == "01-existing.wav")
            .unwrap();
        assert_eq!(
            t1.raw_tags.get("TITLE"),
            Some(&vec!["Cached Sentinel".to_string()]),
            "legacy track should be baselined without re-reading disk"
        );
        assert!(t1.file_size_bytes.is_some() && t1.modified_unix_secs.is_some());

        let t2 = first_res
            .artifacts
            .tracks
            .iter()
            .find(|t| t.file_name == "02-modified.wav")
            .unwrap();
        assert_eq!(
            t2.mapped_fields.get("title"),
            Some(&vec!["Original Title".to_string()]),
            "modified track should be re-read from disk"
        );

        // 2. Add a new file and remove 02-modified.wav; second incremental scan detects both while keeping t1 unchanged
        let new_wav = root_dir.join("03-new.wav");
        write_minimal_wav(
            &new_wav,
            &[("IPRD", "New Album"), ("INAM", "Brand New")],
        );
        std::fs::remove_file(&modified_wav).unwrap();

        let second_res = super::scan_library_incremental(
            std::slice::from_ref(&root_cfg),
            &first_res.artifacts.tracks,
            &snap_before.field_mappings,
            &snap_before.catalog_rules,
            &cache_root,
            None,
            "indexing",
            false,
            std::slice::from_ref(&root_cfg),
        )
        .expect("second incremental scan");
        assert_eq!(second_res.new_tracks, 1);
        assert_eq!(second_res.unchanged_tracks, 1);
        assert_eq!(second_res.updated_tracks, 0);
        assert_eq!(second_res.removed_tracks, 1);
        let t1_again = second_res
            .artifacts
            .tracks
            .iter()
            .find(|t| t.file_name == "01-existing.wav")
            .unwrap();
        assert_eq!(
            t1_again.raw_tags.get("TITLE"),
            Some(&vec!["Cached Sentinel".to_string()]),
            "unchanged baselined track should still skip disk read"
        );

        // 3. Full rescan (force_full = true) re-reads 01-existing.wav from disk
        let full_res = super::scan_library_incremental(
            std::slice::from_ref(&root_cfg),
            &second_res.artifacts.tracks,
            &snap_before.field_mappings,
            &snap_before.catalog_rules,
            &cache_root,
            None,
            "indexing",
            true,
            std::slice::from_ref(&root_cfg),
        )
        .expect("full rescan");
        assert_eq!(full_res.unchanged_tracks, 0);
        assert_eq!(full_res.updated_tracks, 2);
        let t1_full = full_res
            .artifacts
            .tracks
            .iter()
            .find(|t| t.file_name == "01-existing.wav")
            .unwrap();
        assert_eq!(
            t1_full.mapped_fields.get("title"),
            Some(&vec!["Disk Title".to_string()]),
            "force_full must re-read tags from disk"
        );

        let _ = std::fs::remove_dir_all(&test_base);
        let _ = std::fs::remove_dir_all(&cache_root);
    }

    #[tokio::test]
    async fn import_folder_imports_subfolder_without_scanning_siblings_and_enforces_root_boundaries() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let test_base = std::env::temp_dir().join(format!(
            "aria_import_folder_test_{}_{unique}",
            std::process::id()
        ));
        let root_dir = test_base.join("music");
        let album_a = root_dir.join("AlbumA");
        let album_b = root_dir.join("AlbumB");
        let cloud_root = test_base.join("cloud");
        let cloud_sub = cloud_root.join("Bach");
        let outside_dir = test_base.join("outside");
        let cache_root = test_base.join("cache");

        std::fs::create_dir_all(&album_a).unwrap();
        std::fs::create_dir_all(&album_b).unwrap();
        std::fs::create_dir_all(&cloud_sub).unwrap();
        std::fs::create_dir_all(&outside_dir).unwrap();

        let track_a_path = album_a.join("01-a.wav");
        let track_b_path = album_b.join("01-b.wav");
        write_minimal_wav(&track_a_path, &[("IPRD", "Album A"), ("INAM", "Track A Disk")]);
        write_minimal_wav(&track_b_path, &[("IPRD", "Album B"), ("INAM", "Track B Disk")]);

        // Seed track A with a sentinel title so we can verify AlbumA is never touched
        let seeded_track_a = ScannedTrack {
            id: track_a_path.to_string_lossy().into_owned(),
            path: track_a_path.to_string_lossy().into_owned(),
            file_name: "01-a.wav".into(),
            album_art_path: None,
            file_size_bytes: None,
            modified_unix_secs: None,
            audio: AudioPropertiesSnapshot {
                format: "WAV".into(),
                duration_ms: 1000,
                sample_rate: Some(44_100),
                bit_depth: Some(16),
                channels: Some(2),
            },
            raw_tags: BTreeMap::from([
                ("ALBUM".into(), vec!["Album A".into()]),
                ("TITLE".into(), vec!["Untouched Sentinel A".into()]),
            ]),
            mapped_fields: BTreeMap::new(),
        };

        let service = LibraryService::with_snapshot(LibrarySnapshot {
            roots: vec![
                LibraryRoot {
                    path: root_dir.to_string_lossy().into_owned(),
                    label: "music".into(),
                    mode: LibraryRootMode::LocalScan,
                    export_index: true,
                    index_updated_at: None,
                },
                LibraryRoot {
                    path: cloud_root.to_string_lossy().into_owned(),
                    label: "cloud".into(),
                    mode: LibraryRootMode::PortableIndex,
                    export_index: false,
                    index_updated_at: None,
                },
            ],
            tracks: vec![seeded_track_a],
            ..Default::default()
        });

        // 1. Import AlbumB inside the local root
        let import_res = service
            .import_folder_with_cache_root(
                album_b.to_string_lossy().into_owned(),
                cache_root.clone(),
                None,
            )
            .await
            .expect("import AlbumB");

        assert_eq!(import_res.imported_tracks, 1);
        assert_eq!(import_res.updated_tracks, 0);
        assert_eq!(import_res.unchanged_tracks, 0);
        assert_eq!(import_res.removed_tracks, 0);
        assert_eq!(import_res.snapshot.roots.len(), 2, "must not add subfolder as a new root");
        assert_eq!(import_res.snapshot.tracks.len(), 2);

        let track_a = import_res
            .snapshot
            .tracks
            .iter()
            .find(|t| t.file_name == "01-a.wav")
            .unwrap();
        assert_eq!(
            track_a.raw_tags.get("TITLE"),
            Some(&vec!["Untouched Sentinel A".to_string()]),
            "sibling folder tracks must not be rescanned"
        );
        let track_b = import_res
            .snapshot
            .tracks
            .iter()
            .find(|t| t.file_name == "01-b.wav")
            .unwrap();
        assert_eq!(
            track_b.mapped_fields.get("title"),
            Some(&vec!["Track B Disk".to_string()])
        );
        service.flush_pending_index_exports().await;
        assert!(
            root_dir
                .join(aria_domain::PORTABLE_INDEX_DIR)
                .join(aria_domain::PORTABLE_INDEX_FILE_GZ)
                .is_file(),
            "parent root portable index should be updated after folder import"
        );

        // 2. Re-importing the same unchanged subfolder reports 1 unchanged, 0 new
        let repeat_res = service
            .import_folder_with_cache_root(
                album_b.to_string_lossy().into_owned(),
                cache_root.clone(),
                None,
            )
            .await
            .expect("repeat import AlbumB");
        assert_eq!(repeat_res.imported_tracks, 0);
        assert_eq!(repeat_res.unchanged_tracks, 1);

        // 3. Removing track B and re-importing AlbumB prunes only track B
        std::fs::remove_file(&track_b_path).unwrap();
        let prune_res = service
            .import_folder_with_cache_root(
                album_b.to_string_lossy().into_owned(),
                cache_root.clone(),
                None,
            )
            .await
            .expect("prune AlbumB");
        assert_eq!(prune_res.removed_tracks, 1);
        assert_eq!(prune_res.snapshot.tracks.len(), 1);
        assert_eq!(prune_res.snapshot.tracks[0].file_name, "01-a.wav");

        // 4. Reject subfolders inside PortableIndex roots as read-only
        let cloud_err = service
            .import_folder_with_cache_root(
                cloud_sub.to_string_lossy().into_owned(),
                cache_root.clone(),
                None,
            )
            .await;
        assert!(
            matches!(cloud_err, Err(LibraryError::PortableIndexReadOnly { .. })),
            "expected PortableIndexReadOnly, got {cloud_err:?}"
        );

        // 5. Reject folders outside configured roots
        let outside_err = service
            .import_folder_with_cache_root(
                outside_dir.to_string_lossy().into_owned(),
                cache_root.clone(),
                None,
            )
            .await;
        assert!(
            matches!(outside_err, Err(LibraryError::FolderOutsideRoots { .. })),
            "expected FolderOutsideRoots, got {outside_err:?}"
        );

        let _ = std::fs::remove_dir_all(&test_base);
        let _ = std::fs::remove_dir_all(&cache_root);
    }

    #[test]
    fn probe_mp4_container_duration_reads_v0_mvhd_and_v1_mdhd() {
        fn box_bytes(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
            let total = (8 + payload.len()) as u32;
            let mut out = Vec::with_capacity(total as usize);
            out.extend_from_slice(&total.to_be_bytes());
            out.extend_from_slice(kind);
            out.extend_from_slice(payload);
            out
        }

        // Build a synthetic MP4 with v0 mvhd (10.0s) and v1 mdhd (245.5s at 44100 Hz)
        let mut mvhd_payload = vec![0u8; 20];
        mvhd_payload[0] = 0; // version 0
        mvhd_payload[12..16].copy_from_slice(&1000u32.to_be_bytes());
        mvhd_payload[16..20].copy_from_slice(&10_000u32.to_be_bytes());
        let mvhd = box_bytes(b"mvhd", &mvhd_payload);

        let mut mdhd_payload = vec![0u8; 32];
        mdhd_payload[0] = 1; // version 1
        mdhd_payload[20..24].copy_from_slice(&44100u32.to_be_bytes());
        mdhd_payload[24..32].copy_from_slice(&(44100u64 * 245 + 22050).to_be_bytes());
        let mdhd = box_bytes(b"mdhd", &mdhd_payload);
        let mdia = box_bytes(b"mdia", &mdhd);
        let trak = box_bytes(b"trak", &mdia);

        let mut moov_inner = Vec::new();
        moov_inner.extend_from_slice(&mvhd);
        moov_inner.extend_from_slice(&trak);
        let moov = box_bytes(b"moov", &moov_inner);
        let ftyp = box_bytes(b"ftyp", b"M4A \0\0\0\0M4A mp42");

        let mut file_bytes = Vec::new();
        file_bytes.extend_from_slice(&ftyp);
        file_bytes.extend_from_slice(&moov);

        let path = std::env::temp_dir().join(format!(
            "aria-mp4-dur-test-{}.m4a",
            std::process::id()
        ));
        std::fs::write(&path, &file_bytes).expect("write synthetic m4a");

        // Should prefer mdhd (245_500 ms) over mvhd (10_000 ms)
        let probed = super::probe_mp4_container_duration_ms(&path);
        assert_eq!(probed, Some(245_500));

        // Now test mvhd-only fallback
        let moov_mvhd_only = box_bytes(b"moov", &mvhd);
        let mut file_bytes_2 = Vec::new();
        file_bytes_2.extend_from_slice(&ftyp);
        file_bytes_2.extend_from_slice(&moov_mvhd_only);
        std::fs::write(&path, &file_bytes_2).expect("write mvhd-only m4a");
        assert_eq!(super::probe_mp4_container_duration_ms(&path), Some(10_000));

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn content_hashed_art_deduplicates_across_album_tracks_and_skips_unchanged_rewrites() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let temp_root = std::env::temp_dir().join(format!("aria-content-hash-art-{unique}"));
        let cache_root = temp_root.join("cache");
        std::fs::create_dir_all(&temp_root).unwrap();

        let shared_art = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x42, 0x43, 0xFF, 0xD9];
        let mut paths = Vec::new();
        for idx in 1..=4 {
            let p = temp_root.join(format!("{idx:02}-movement.flac"));
            write_minimal_flac(
                &p,
                &[
                    ("ALBUM", "Bruckner: Symphonies"),
                    ("TITLE", &format!("Movement {idx}")),
                    ("COMPOSER", "Anton Bruckner"),
                ],
                Some(
                    Picture::unchecked(shared_art.clone())
                        .pic_type(PictureType::CoverFront)
                        .mime_type(MimeType::Jpeg)
                        .build(),
                ),
            );
            paths.push(p);
        }

        let mappings = aria_domain::default_field_mappings();
        let catalog_rules = compile_catalog_rules(&default_catalog_rules());
        let initial_tracks: Vec<ScannedTrack> = paths
            .iter()
            .map(|p| scan_single_track(p, &mappings, &catalog_rules, &cache_root).unwrap())
            .collect();

        // All 4 tracks must share the exact same content-hashed cover file
        let first_art = initial_tracks[0]
            .album_art_path
            .clone()
            .expect("expected embedded art");
        assert!(
            Path::new(&first_art)
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("cover-") && n.ends_with(".jpg")),
            "expected content-hashed cover-*.jpg filename, got {first_art}"
        );
        for track in &initial_tracks[1..] {
            assert_eq!(track.album_art_path.as_deref(), Some(first_art.as_str()));
        }

        let cached_files_count = std::fs::read_dir(&cache_root)
            .unwrap()
            .filter_map(Result::ok)
            .count();
        assert_eq!(cached_files_count, 1, "album cover should be written only once");

        let service = LibraryService::with_snapshot(LibrarySnapshot {
            field_mappings: mappings,
            catalog_rules: default_catalog_rules(),
            tracks: initial_tracks,
            ..Default::default()
        });

        // Update only tags (same cover bytes) and rescan all 4 tracks in parallel
        for (idx, p) in paths.iter().enumerate() {
            write_minimal_flac(
                p,
                &[
                    ("ALBUM", "Bruckner: Symphonies Nos. 1 - 9"),
                    ("TITLE", &format!("Movement {} (Revised)", idx + 1)),
                    ("COMPOSER", "Anton Bruckner"),
                ],
                Some(
                    Picture::unchecked(shared_art.clone())
                        .pic_type(PictureType::CoverFront)
                        .mime_type(MimeType::Jpeg)
                        .build(),
                ),
            );
        }

        let delta = service
            .rescan_tracks_with_cache_root(
                paths
                    .iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect(),
                cache_root.clone(),
            )
            .await
            .expect("parallel rescan should succeed");

        assert_eq!(delta.tracks.len(), 4);
        for (idx, track) in delta.tracks.iter().enumerate() {
            assert_eq!(track.path, paths[idx].to_string_lossy());
            assert_eq!(
                track.mapped_fields.get("album"),
                Some(&vec!["Bruckner: Symphonies Nos. 1 - 9".to_string()])
            );
            assert_eq!(track.album_art_path.as_deref(), Some(first_art.as_str()));
        }

        let _ = std::fs::remove_dir_all(&temp_root);
    }
}
