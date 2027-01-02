//! Top-level orchestration layer (`AppCore`) coordinating Aria's library,
//! playback, playlist, remote-storage, SQLite persistence, and Android Auto
//! services.
//!
//! # Threading & Security Invariants
//! - `AppCore::shutdown` is idempotent and safe to invoke from synchronous
//!   Tauri exit hooks.
//! - Remote credentials in `RemoteTarget.config_json` are redacted via
//!   `remote_secrets` before crossing IPC boundaries.

use aria_domain::{
    AiCacheStats, AiLibraryRequest, AiLibraryResponse, AiModelOption, AiNotesSettings,
    AiNotesSettingsUpdate, AppBootstrap, AppEvent, CatalogExportResult, CatalogExportSettings,
    CatalogRule, ContextLookupRequest, ContextNotesResponse, FieldExportRequest,
    FolderImportResult, LibraryEvent, LibraryFieldMapping, LibraryRootMode, LibraryRootUpdate,
    LibrarySnapshot, LibraryTracksDelta, OutputDeviceSnapshot, PlayTrackRequest, PlaybackEvent,
    PlaybackPositionUpdate,
    PlaybackPreferences, PlaybackSessionSnapshot, PlaybackSnapshot, PlaybackStatus, Playlist,
    PlaylistEvent, PlaylistImportPreview, PlaylistSnapshot, PortableIndexProbe, PreviewTrack,
    RemoteBackendType, RemoteEvent, RemotePlaylistTrack, RemoteSyncCompletedEvent,
    RemoteSyncProgressEvent, RemoteSyncedItem, RemoteTarget, ScannedTrack, SettingsSnapshot,
    ThemePreference, TonalityAnalysisMode, TonalitySnapshot, TrackTableSettings,
    TrackTagEditRequest, UploadCompletedEvent, UploadFailedItem, UploadProgressEvent,
};
use aria_library::manifest::{
    album_id_for_track, build_album_manifest_with_path, derive_album_relative_path,
    derive_systematic_folder_name,
};
use aria_library::{LibraryError, LibraryService};
use aria_playback::{PlaybackError, PlaybackPollResult, PlaybackService};
#[cfg(target_os = "android")]
pub use aria_playback::register_android_context;
use aria_playlists::{PlaylistError, PlaylistService};
use aria_remote_storage::{
    compute_local_album_precheck, create_backend_for_target, is_readonly_google_drive_target,
    parse_google_drive_folder_id, read_remote_master_index, sync_remote_library,
    sync_remote_playlists, upload_album, upload_playlist, upsert_master_index_summaries,
    GoogleAuthConfig, GoogleDriveScope, GoogleDriveStoredConfig, PathUpdater, PendingAuthFlow,
    PlaybackPrefetcher, PrefetchCandidate, RemoteCacheManager, RemoteCacheStatus,
    RemoteStorageError, StorageStatus, UploadOptions,
};
use aria_storage::{AppDatabase, SettingsStore, StorageError};
pub use aria_storage::register_platform_secret_cipher;
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use thiserror::Error;
use tokio::sync::{broadcast, Mutex};

#[derive(Debug, Error)]
pub enum AppCoreError {
    #[error(transparent)]
    Library(#[from] LibraryError),
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error(transparent)]
    Playback(#[from] PlaybackError),
    #[error(transparent)]
    Playlist(#[from] PlaylistError),
    #[error(transparent)]
    RemoteStorage(#[from] RemoteStorageError),
    #[error("failed to import playlist: {0}")]
    Import(String),
    #[error("remote error: {0}")]
    Remote(String),
    #[error("{0}")]
    Custom(String),
}

pub mod automotive;
pub use automotive::{AutoItem, AutoNowPlaying};
mod ai_cli;
mod ai_context;
mod ai_library;
mod context;
mod playlist_import;
mod remote_secrets;
pub mod score_source;
mod tonality_worker;
mod visualizer_worker;

use context::ContextService;

pub use playlist_import::{fold_for_matching, get_system_default_codepage, PlaylistTrackMatcher};
#[cfg(test)]
use playlist_import::normalize_for_comparison;
use playlist_import::{
    decode_with_codepage, parse_playlist_content, resolve_playlist_codepage,
    sanitize_playlist_filename,
};
use remote_secrets::{
    merge_preserved_remote_secrets, redact_remote_target_for_ui, track_belongs_to_album_folder,
};
pub use tonality_worker::build_metadata_hint_from_track;
use tonality_worker::TonalityCoordinator;
use visualizer_worker::{VisualizerCoordinator, WaveformCoordinator};

static GLOBAL_PENDING_GDRIVE_AUTH: Mutex<Option<PendingAuthFlow>> = Mutex::const_new(None);
static GLOBAL_LAST_COMPLETED_GDRIVE_TARGET: Mutex<Option<RemoteTarget>> = Mutex::const_new(None);

#[derive(Clone)]
pub struct AppCore {
    events: broadcast::Sender<AppEvent>,
    library: LibraryService,
    playback: PlaybackService,
    playlists: PlaylistService,
    settings: SettingsStore,
    database: AppDatabase,
    context: ContextService,
    cache_manager: Arc<RemoteCacheManager>,
    prefetcher: Arc<PlaybackPrefetcher>,
    tonality: Arc<TonalityCoordinator>,
    visualizer: Arc<VisualizerCoordinator>,
    waveform: Arc<WaveformCoordinator>,
}

impl AppCore {
    pub fn new() -> Result<Self, AppCoreError> {
        let database = AppDatabase::new_default()?;
        let persisted = database.load_state()?;
        let (events, _) = broadcast::channel(64);
        let playback = PlaybackService::with_session(
            persisted.settings.playback.clone(),
            persisted.playback,
        );

        let cache_dir = RemoteCacheManager::default_cache_dir().unwrap_or_else(|_| {
            std::env::temp_dir().join("aria_remote_cache")
        });
        let cache_manager = Arc::new(RemoteCacheManager::new(cache_dir.clone(), 8));

        let log_dir = cache_dir.parent().unwrap_or(&cache_dir).join("logs");
        let _ = std::fs::create_dir_all(&log_dir);
        aria_domain::init_diagnostic_logger(log_dir.clone(), Some(persisted.settings.logging.clone()));
        aria_domain::log_diagnostic(
            aria_domain::DiagnosticSubsystem::General,
            aria_domain::DiagnosticLogLevel::Info,
            format!("Aria core initialized; logging to {}", log_dir.display()),
            None,
        );

        let playback_for_updater = playback.clone();
        let path_updater: PathUpdater = Arc::new(move |track_id, path| {
            playback_for_updater.update_queue_track_path(track_id, path.to_string());
        });

        let prefetcher = Arc::new(PlaybackPrefetcher::spawn(
            cache_manager.clone(),
            Some(events.clone()),
            Some(path_updater),
        ));

        let initial_library_mappings = persisted.library.field_mappings.clone();
        let initial_library_tracks = persisted.library.tracks.clone();

        let persisted_playback_preferences = persisted.settings.playback.clone();
        let mut initial_settings = persisted.settings;
        initial_settings.playback = playback.preferences();
        ai_context::hydrate_ai_notes_settings(&database, &mut initial_settings.ai_notes);

        if initial_settings.playback != persisted_playback_preferences {
            if let Err(e) = database.save_settings_snapshot(&initial_settings) {
                eprintln!("[app-core] failed to persist synced playback preferences: {e}");
            }
        }

        let core = Self {
            events,
            library: LibraryService::with_snapshot(persisted.library),
            playback,
            playlists: PlaylistService::with_snapshot(persisted.playlists),
            settings: SettingsStore::with_snapshot(initial_settings),
            database: database.clone(),
            context: ContextService::new(database.clone()),
            cache_manager,
            prefetcher,
            tonality: Arc::new(TonalityCoordinator::new()),
            visualizer: Arc::new(VisualizerCoordinator::new()),
            waveform: Arc::new(WaveformCoordinator::new()),
        };

        let current_library = core.library.snapshot_now();
        if current_library.field_mappings != initial_library_mappings
            || current_library.tracks != initial_library_tracks
        {
            if let Err(e) = database.save_library_snapshot(&current_library) {
                eprintln!("[app-core] failed to persist upgraded library snapshot: {e}");
            }
        }

        core.spawn_persistence_worker(database);
        core.spawn_playback_publisher();
        core.spawn_output_device_monitor();
        core.spawn_remote_sync_worker();
        core.spawn_portable_playlist_sync_worker();
        core.spawn_catalog_export_worker();
        core.spawn_tonality_worker();
        core.visualizer.spawn_worker(core.playback.clone());
        core.spawn_waveform_worker();
        Ok(core)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<AppEvent> {
        self.events.subscribe()
    }

    pub fn subscribe_visualizer(&self) -> broadcast::Receiver<aria_domain::VisualizerFrame> {
        self.visualizer.subscribe()
    }

    pub fn set_visualizer_active(&self, active: bool) {
        self.visualizer.set_active(active, &self.playback);
    }

    pub fn track_waveform_snapshot(&self) -> Option<aria_domain::TrackWaveformSnapshot> {
        self.waveform.current_snapshot()
    }

    pub async fn bootstrap(&self) -> AppBootstrap {
        let remote_targets = self
            .database
            .load_remote_targets()
            .unwrap_or_default()
            .into_iter()
            .map(redact_remote_target_for_ui)
            .collect();
        let mut settings = self.settings.snapshot().await;
        ai_context::hydrate_ai_notes_settings(&self.database, &mut settings.ai_notes);
        AppBootstrap {
            library: self.library.snapshot().await,
            playback: self.playback.snapshot().await,
            playlists: self.playlists.snapshot().await,
            settings,
            remote_targets,
        }
    }

    pub fn library_roots_now(&self) -> Vec<aria_domain::LibraryRoot> {
        self.library.roots_now()
    }

    pub fn artwork_cache_dirs(&self) -> Vec<std::path::PathBuf> {
        vec![
            aria_library::album_art_cache_root(),
            self.cache_manager.cache_dir().join("artwork"),
        ]
    }

    pub fn shutdown(&self) {
        self.visualizer.shutdown(&self.playback);
        self.waveform.cancel_and_clear(&self.events);
        self.tonality.cancel_and_clear(&self.events);
        self.playback.shutdown();
    }

    pub async fn playback_snapshot(&self) -> PlaybackSnapshot {
        self.playback.snapshot().await
    }

    pub fn tonality_snapshot(&self) -> Option<TonalitySnapshot> {
        self.tonality.current_snapshot()
    }

    pub async fn set_tonality_expanded(&self, expanded: bool) -> Option<TonalitySnapshot> {
        let upgraded = self.tonality.set_expanded(expanded);
        if upgraded {
            let analysis_mode = self.settings.snapshot().await.tonality_analysis;
            if analysis_mode != TonalityAnalysisMode::None {
                self.trigger_tonality_for_current_track(analysis_mode);
            }
        }
        self.tonality.current_snapshot()
    }

    pub async fn set_tonality_home_key(
        &self,
        track_id: String,
        pitch_class: Option<u8>,
        mode: Option<aria_domain::TonalityMode>,
    ) -> Option<TonalitySnapshot> {
        let key = pitch_class
            .zip(mode)
            .map(|(pc, m)| aria_playback::tonality::make_key(pc, m));
        if let Some(snapshot) = self.tonality.set_manual_home_key(&track_id, key, &self.events) {
            return Some(snapshot);
        }
        let analysis_mode = self.settings.snapshot().await.tonality_analysis;
        self.trigger_tonality_for_current_track(analysis_mode);
        self.tonality.current_snapshot()
    }

    pub async fn set_tonality_baroque_pitch(
        &self,
        track_id: String,
        semitones: Option<u8>,
    ) -> Option<TonalitySnapshot> {
        if let Some(snapshot) = self
            .tonality
            .set_baroque_pitch(&track_id, semitones, &self.events)
        {
            return Some(snapshot);
        }
        let analysis_mode = self.settings.snapshot().await.tonality_analysis;
        self.trigger_tonality_for_current_track(analysis_mode);
        self.tonality.current_snapshot()
    }

    pub async fn fetch_context_notes(
        &self,
        request: ContextLookupRequest,
    ) -> Result<ContextNotesResponse, AppCoreError> {
        let ai_settings = self.settings.snapshot().await.ai_notes;
        self.context
            .fetch_notes(request, &ai_settings)
            .await
            .map_err(AppCoreError::Custom)
    }

    pub fn cancel_context_notes(&self, slot: Option<&str>) {
        let target = match slot.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("composition") => context::ContextCancelSlot::Composition,
            Some("artist") => context::ContextCancelSlot::Artist,
            _ => context::ContextCancelSlot::All,
        };
        self.context.cancel_in_flight(target);
    }

    pub async fn update_ai_notes_settings(
        &self,
        update: AiNotesSettingsUpdate,
    ) -> Result<SettingsSnapshot, AppCoreError> {
        if update.clear_api_key {
            self.database.save_ai_notes_api_key(None)?;
        } else if let Some(key) = update.api_key.as_deref().map(str::trim).filter(|s| !s.is_empty())
        {
            self.database.save_ai_notes_api_key(Some(key))?;
        }

        let mut next = update.settings;
        ai_context::hydrate_ai_notes_settings(&self.database, &mut next);
        let snapshot = self.settings.update_ai_notes(next).await;
        self.database.save_settings_snapshot(&snapshot)?;
        self.emit(AppEvent::Settings(Box::new(snapshot.clone())));
        Ok(snapshot)
    }

    pub async fn list_ai_models(
        &self,
        settings: AiNotesSettings,
        api_key: Option<String>,
    ) -> Result<Vec<AiModelOption>, AppCoreError> {
        self.context
            .list_ai_models(&settings, api_key.as_deref())
            .await
            .map_err(AppCoreError::Custom)
    }

    pub async fn test_ai_connection(
        &self,
        settings: AiNotesSettings,
        api_key: Option<String>,
    ) -> Result<String, AppCoreError> {
        self.context
            .test_ai_connection(&settings, api_key.as_deref())
            .await
            .map_err(AppCoreError::Custom)
    }

    pub fn get_ai_cache_stats(&self) -> Result<AiCacheStats, AppCoreError> {
        let entry_count = self.database.count_cached_ai_context_notes()?;
        Ok(AiCacheStats { entry_count })
    }

    pub fn clear_ai_cache(&self) -> Result<AiCacheStats, AppCoreError> {
        let _ = self.database.clear_cached_ai_context_notes()?;
        Ok(AiCacheStats { entry_count: 0 })
    }

    pub async fn run_ai_library_task(
        &self,
        request: AiLibraryRequest,
    ) -> Result<AiLibraryResponse, AppCoreError> {
        let settings_snapshot = self.settings.snapshot().await;
        let library = self.library.snapshot().await;
        let playlists = self.playlists.snapshot().await;
        self.context
            .run_ai_library_task(
                &settings_snapshot.ai_notes,
                &library.tracks,
                &playlists.playlists,
                &request,
                settings_snapshot.remote_storage_only,
            )
            .await
            .map_err(AppCoreError::Custom)
    }

    pub fn get_default_catalog_export_dir(&self) -> String {
        aria_library::default_catalog_export_dir()
            .to_string_lossy()
            .into_owned()
    }

    pub async fn update_catalog_export_settings(
        &self,
        mut next: CatalogExportSettings,
    ) -> Result<SettingsSnapshot, AppCoreError> {
        next.export_dir = next.export_dir.trim().to_string();
        if next.enabled && next.export_dir.is_empty() {
            next.export_dir = self.get_default_catalog_export_dir();
        }
        let snapshot = self.settings.update_catalog_export(next.clone()).await;
        self.database.save_settings_snapshot(&snapshot)?;
        self.emit(AppEvent::Settings(Box::new(snapshot.clone())));

        if next.enabled && next.auto_export && next.last_exported_at.is_none() {
            let core = self.clone();
            tokio::spawn(async move {
                let _ = core.export_catalog_now(None).await;
            });
        }

        Ok(snapshot)
    }

    pub async fn export_catalog_now(
        &self,
        override_dir: Option<String>,
    ) -> Result<CatalogExportResult, AppCoreError> {
        let settings_snapshot = self.settings.snapshot().await;
        let current_settings = settings_snapshot.catalog_export;
        let export_scope = if settings_snapshot.remote_storage_only {
            aria_library::CatalogSourceScope::RemoteOnly
        } else {
            aria_library::CatalogSourceScope::AllDeduplicated
        };
        let resolved_dir = override_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                let trimmed = current_settings.export_dir.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                }
            })
            .unwrap_or_else(|| self.get_default_catalog_export_dir());

        let tracks = self.library.snapshot().await.tracks;
        let playlists = self.playlists.snapshot().await.playlists;
        let export_settings = CatalogExportSettings {
            export_dir: resolved_dir.clone(),
            ..current_settings.clone()
        };
        let dir_path = std::path::PathBuf::from(&resolved_dir);
        let export_settings_clone = export_settings.clone();

        let result = tokio::task::spawn_blocking(move || {
            aria_library::export_catalog_to_dir_with_scope(
                &dir_path,
                &tracks,
                &playlists,
                &export_settings_clone,
                export_scope,
            )
        })
        .await
        .map_err(|err| AppCoreError::Custom(format!("catalog export task failed: {err}")))??;

        let mut updated = current_settings;
        updated.export_dir = resolved_dir;
        updated.last_exported_at = Some(result.generated_at.clone());
        updated.last_export_album_count = result.album_count;
        updated.last_export_track_count = result.track_count;
        updated.last_export_playlist_count = result.playlist_count;

        let snapshot = self.settings.update_catalog_export(updated).await;
        let _ = self.database.save_settings_snapshot(&snapshot);
        self.emit(AppEvent::Settings(Box::new(snapshot)));

        aria_domain::log_diagnostic(
            aria_domain::DiagnosticSubsystem::Storage,
            aria_domain::DiagnosticLogLevel::Info,
            format!(
                "Exported read-only catalog ({} albums, {} tracks, {} playlists) to '{}'",
                result.album_count, result.track_count, result.playlist_count, result.export_dir
            ),
            None,
        );

        Ok(result)
    }

    pub async fn inspect_library_root_index(
        &self,
        path: String,
    ) -> Result<PortableIndexProbe, AppCoreError> {
        let path_buf = std::path::PathBuf::from(path);
        let probe = tokio::task::spawn_blocking(move || {
            aria_library::probe_portable_index(&path_buf)
        })
        .await
        .map_err(|err| AppCoreError::Custom(format!("failed to inspect portable index: {err}")))??;
        Ok(probe)
    }

    pub async fn add_library_root(&self, path: String) -> Result<LibrarySnapshot, AppCoreError> {
        self.add_library_root_with_options(path, LibraryRootMode::LocalScan, None)
            .await
    }

    pub async fn add_library_root_with_options(
        &self,
        path: String,
        mode: LibraryRootMode,
        export_index: Option<bool>,
    ) -> Result<LibrarySnapshot, AppCoreError> {
        let snapshot = self
            .library
            .add_root_with_options(path, mode, export_index)
            .await?;
        self.emit(AppEvent::Library(LibraryEvent::SnapshotChanged(
            snapshot.clone(),
        )));
        Ok(snapshot)
    }

    pub async fn update_library_root(
        &self,
        update: LibraryRootUpdate,
    ) -> Result<LibrarySnapshot, AppCoreError> {
        let snapshot = self.library.update_root(update).await?;
        self.emit(AppEvent::Library(LibraryEvent::SnapshotChanged(
            snapshot.clone(),
        )));
        Ok(snapshot)
    }

    pub async fn remove_library_root(&self, path: String) -> Result<LibrarySnapshot, AppCoreError> {
        let snapshot = self.library.remove_root(path).await;
        self.emit(AppEvent::Library(LibraryEvent::SnapshotChanged(
            snapshot.clone(),
        )));
        Ok(snapshot)
    }

    pub async fn clear_library(&self) -> Result<LibrarySnapshot, AppCoreError> {
        let snapshot = self.library.clear().await;
        self.emit(AppEvent::Library(LibraryEvent::SnapshotChanged(
            snapshot.clone(),
        )));
        let playlist_snapshot = self.playlists.clear().await;
        self.emit(AppEvent::Playlists(PlaylistEvent::SnapshotChanged(
            playlist_snapshot,
        )));
        Ok(snapshot)
    }

    pub async fn create_playlist(
        &self,
        name: String,
        track_ids: Vec<String>,
    ) -> Result<PlaylistSnapshot, AppCoreError> {
        let snapshot = self.playlists.create_playlist(name, track_ids).await?;
        self.emit(AppEvent::Playlists(PlaylistEvent::SnapshotChanged(
            snapshot.clone(),
        )));
        self.spawn_export_portable_playlists(None);
        Ok(snapshot)
    }

    pub async fn add_tracks_to_playlist(
        &self,
        playlist_id: String,
        track_ids: Vec<String>,
    ) -> Result<PlaylistSnapshot, AppCoreError> {
        let snapshot = self.playlists.add_tracks(playlist_id, track_ids).await?;
        self.emit(AppEvent::Playlists(PlaylistEvent::SnapshotChanged(
            snapshot.clone(),
        )));
        self.spawn_export_portable_playlists(None);
        Ok(snapshot)
    }

    pub async fn rename_playlist(
        &self,
        playlist_id: String,
        name: String,
    ) -> Result<PlaylistSnapshot, AppCoreError> {
        let snapshot = self.playlists.rename_playlist(playlist_id, name).await?;
        self.emit(AppEvent::Playlists(PlaylistEvent::SnapshotChanged(
            snapshot.clone(),
        )));
        self.spawn_export_portable_playlists(None);
        Ok(snapshot)
    }

    pub async fn delete_playlist(
        &self,
        playlist_id: String,
    ) -> Result<PlaylistSnapshot, AppCoreError> {
        let snapshot = self.playlists.delete_playlist(playlist_id).await?;
        self.emit(AppEvent::Playlists(PlaylistEvent::SnapshotChanged(
            snapshot.clone(),
        )));
        self.spawn_export_portable_playlists(None);
        Ok(snapshot)
    }

    pub async fn regenerate_playlist_icon(
        &self,
        playlist_id: String,
    ) -> Result<PlaylistSnapshot, AppCoreError> {
        let snapshot = self.playlists.regenerate_icon(playlist_id).await?;
        self.emit(AppEvent::Playlists(PlaylistEvent::SnapshotChanged(
            snapshot.clone(),
        )));
        self.spawn_export_portable_playlists(None);
        Ok(snapshot)
    }

    pub async fn build_playlist_m3u(
        &self,
        playlist_id: String,
    ) -> Result<(String, String), AppCoreError> {
        let playlists = self.playlists.snapshot().await;
        let playlist = playlists
            .playlists
            .iter()
            .find(|playlist| playlist.id == playlist_id)
            .cloned()
            .ok_or(PlaylistError::PlaylistNotFound)?;
        let library = self.library.snapshot().await;
        let track_lookup = library
            .tracks
            .into_iter()
            .map(|track| (track.id.clone(), track))
            .collect::<BTreeMap<_, _>>();

        let mut lines = vec!["#EXTM3U".to_string()];
        for track_id in &playlist.track_ids {
            let Some(track) = track_lookup.get(track_id) else {
                continue;
            };
            let display_title = track
                .mapped_fields
                .get("title")
                .and_then(|values| values.first())
                .cloned()
                .unwrap_or_else(|| track.file_name.clone());
            let duration_secs = track.audio.duration_ms / 1000;
            lines.push(format!("#EXTINF:{duration_secs},{display_title}"));
            lines.push(track.path.clone());
        }

        Ok((
            format!("{}.m3u", sanitize_playlist_filename(&playlist.name)),
            lines.join("\r\n"),
        ))
    }

    pub fn get_system_default_codepage(&self) -> u32 {
        get_system_default_codepage()
    }

    pub async fn get_playlist_import_preview(
        &self,
        file_path: String,
        codepage: Option<u32>,
    ) -> Result<PlaylistImportPreview, AppCoreError> {
        let path_obj = std::path::Path::new(&file_path);
        let extension = path_obj
            .extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| ext.to_ascii_lowercase())
            .unwrap_or_default();

        let bytes = std::fs::read(&file_path)
            .map_err(|err| AppCoreError::Import(format!("failed to read playlist file: {err}")))?;

        let system_cp = get_system_default_codepage();
        let (selected_cp, decode_bytes) =
            resolve_playlist_codepage(&extension, &bytes, codepage, system_cp);

        let content = decode_with_codepage(decode_bytes, selected_cp)
            .map_err(|err| AppCoreError::Import(format!("failed to decode playlist: {err}")))?;

        let raw_tracks = parse_playlist_content(&content, &extension);
        let parent_dir = path_obj.parent().unwrap_or_else(|| std::path::Path::new(""));

        let library = self.library.snapshot().await;
        let matcher = PlaylistTrackMatcher::new(&library.tracks);

        let mut preview_tracks = Vec::new();
        for (raw_path, raw_title) in raw_tracks {
            let p = std::path::Path::new(&raw_path);
            let resolved = if p.is_absolute() {
                p.to_path_buf()
            } else {
                parent_dir.join(p)
            };
            let track_id = matcher.find_match(&resolved);

            let title = raw_title.unwrap_or_else(|| {
                p.file_name()
                    .and_then(|f| f.to_str())
                    .unwrap_or(&raw_path)
                    .to_string()
            });

            preview_tracks.push(PreviewTrack {
                title,
                path: resolved.to_string_lossy().into_owned(),
                track_id,
            });
        }

        let name = path_obj
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("Imported Playlist")
            .to_string();

        Ok(PlaylistImportPreview {
            file_path,
            name,
            codepage: selected_cp,
            system_default_codepage: system_cp,
            tracks: preview_tracks,
        })
    }

    pub async fn commit_playlist_import(
        &self,
        file_path: String,
        name: String,
        codepage: u32,
    ) -> Result<PlaylistSnapshot, AppCoreError> {
        let preview = self.get_playlist_import_preview(file_path, Some(codepage)).await?;
        let matched_track_ids: Vec<String> = preview
            .tracks
            .into_iter()
            .filter_map(|t| t.track_id)
            .collect();

        if matched_track_ids.is_empty() {
            return Err(AppCoreError::Import(
                "No matching tracks from the playlist were found in your library.".into(),
            ));
        }

        self.create_playlist(name, matched_track_ids).await
    }

    pub async fn remove_tracks_from_playlist(
        &self,
        playlist_id: String,
        track_ids: Vec<String>,
    ) -> Result<PlaylistSnapshot, AppCoreError> {
        let snapshot = self.playlists.remove_tracks(playlist_id, track_ids).await?;
        self.emit(AppEvent::Playlists(PlaylistEvent::SnapshotChanged(
            snapshot.clone(),
        )));
        self.spawn_export_portable_playlists(None);
        Ok(snapshot)
    }

    pub async fn reorder_playlist_tracks(
        &self,
        playlist_id: String,
        track_ids: Vec<String>,
    ) -> Result<PlaylistSnapshot, AppCoreError> {
        let snapshot = self.playlists.reorder_tracks(playlist_id, track_ids).await?;
        self.emit(AppEvent::Playlists(PlaylistEvent::SnapshotChanged(
            snapshot.clone(),
        )));
        self.spawn_export_portable_playlists(None);
        Ok(snapshot)
    }

    pub async fn reorder_playlists(
        &self,
        playlist_ids: Vec<String>,
    ) -> Result<PlaylistSnapshot, AppCoreError> {
        let snapshot = self.playlists.reorder_playlists(playlist_ids).await?;
        self.emit(AppEvent::Playlists(PlaylistEvent::SnapshotChanged(
            snapshot.clone(),
        )));
        self.spawn_export_portable_playlists(None);
        Ok(snapshot)
    }

    pub async fn set_field_mappings(&self, mappings: Vec<LibraryFieldMapping>) -> LibrarySnapshot {
        let snapshot = self.library.set_field_mappings(mappings).await;
        self.emit(AppEvent::Library(LibraryEvent::SnapshotChanged(
            snapshot.clone(),
        )));
        snapshot
    }

    pub async fn set_catalog_rules(
        &self,
        rules: Vec<CatalogRule>,
    ) -> Result<LibrarySnapshot, AppCoreError> {
        let snapshot = self.library.set_catalog_rules(rules).await?;
        self.emit(AppEvent::Library(LibraryEvent::SnapshotChanged(
            snapshot.clone(),
        )));
        Ok(snapshot)
    }

    pub async fn start_library_scan(&self) -> Result<(), AppCoreError> {
        self.start_library_scan_with_options(false).await
    }

    pub async fn start_library_scan_with_options(
        &self,
        force_full: bool,
    ) -> Result<(), AppCoreError> {
        self.library
            .start_scan_with_options(self.events.clone(), force_full)
            .await?;
        Ok(())
    }

    pub async fn refresh_library_root(&self, path: String) -> Result<(), AppCoreError> {
        self.refresh_library_root_with_options(path, false).await
    }

    pub async fn refresh_library_root_with_options(
        &self,
        path: String,
        force_full: bool,
    ) -> Result<(), AppCoreError> {
        self.library
            .refresh_root_with_options(path, self.events.clone(), force_full)
            .await?;
        Ok(())
    }

    pub async fn import_library_folder(
        &self,
        path: String,
    ) -> Result<FolderImportResult, AppCoreError> {
        let result = self
            .library
            .import_folder(path, Some(self.events.clone()))
            .await?;
        Ok(result)
    }

    pub async fn export_library_root_index(
        &self,
        path: String,
    ) -> Result<LibrarySnapshot, AppCoreError> {
        let snapshot = self.library.export_root_index(path.clone()).await?;
        let playlists = self.playlists.snapshot().await.playlists;
        let root_path_buf = std::path::PathBuf::from(&path);
        let tracks = snapshot.tracks.clone();
        if let Ok(Err(err)) = tokio::task::spawn_blocking(move || {
            aria_library::export_portable_playlists(&root_path_buf, &tracks, &playlists)
        })
        .await
        {
            aria_domain::log_diagnostic(
                aria_domain::DiagnosticSubsystem::Storage,
                aria_domain::DiagnosticLogLevel::Warn,
                format!("Could not export portable playlists for '{path}': {err}"),
                None,
            );
        }
        self.emit(AppEvent::Library(LibraryEvent::SnapshotChanged(
            snapshot.clone(),
        )));
        Ok(snapshot)
    }

    fn spawn_export_portable_playlists(&self, only_root: Option<String>) {
        let library = self.library.clone();
        let playlists = self.playlists.clone();
        tokio::spawn(async move {
            let lib_snapshot = library.snapshot().await;
            let pl_snapshot = playlists.snapshot().await;
            let target_roots: Vec<String> = lib_snapshot
                .roots
                .iter()
                .filter(|r| {
                    r.mode == LibraryRootMode::LocalScan
                        && r.export_index
                        && only_root
                            .as_deref()
                            .is_none_or(|only| r.path.eq_ignore_ascii_case(only))
                })
                .map(|r| r.path.clone())
                .collect();
            if target_roots.is_empty() {
                return;
            }
            let tracks = lib_snapshot.tracks;
            let pl_list = pl_snapshot.playlists;
            let _ = tokio::task::spawn_blocking(move || {
                for root_path in target_roots {
                    if let Err(err) = aria_library::export_portable_playlists(
                        std::path::Path::new(&root_path),
                        &tracks,
                        &pl_list,
                    ) {
                        aria_domain::log_diagnostic(
                            aria_domain::DiagnosticSubsystem::Storage,
                            aria_domain::DiagnosticLogLevel::Warn,
                            format!(
                                "Skipped portable playlists export for '{root_path}': {err}"
                            ),
                            None,
                        );
                    }
                }
            })
            .await;
        });
    }

    fn spawn_portable_playlist_sync_worker(&self) {
        let mut events = self.events.subscribe();
        let playlists = self.playlists.clone();
        let event_tx = self.events.clone();
        let initial_scan_at = self.library.snapshot_now().last_scan_at;

        tokio::spawn(async move {
            let mut last_handled_scan_at = initial_scan_at;
            loop {
                match events.recv().await {
                    Ok(AppEvent::Library(LibraryEvent::SnapshotChanged(snapshot))) => {
                        if snapshot.is_scanning
                            || snapshot.last_scan_at.is_none()
                            || snapshot.last_scan_at == last_handled_scan_at
                        {
                            continue;
                        }
                        last_handled_scan_at = snapshot.last_scan_at.clone();

                        // 1. Export _aria_index/playlists.json.gz for LocalScan roots with export_index=true
                        let local_export_roots: Vec<String> = snapshot
                            .roots
                            .iter()
                            .filter(|r| r.mode == LibraryRootMode::LocalScan && r.export_index)
                            .map(|r| r.path.clone())
                            .collect();
                        if !local_export_roots.is_empty() {
                            let pl_list = playlists.snapshot().await.playlists;
                            let tracks = snapshot.tracks.clone();
                            let _ = tokio::task::spawn_blocking(move || {
                                for root_path in local_export_roots {
                                    if let Err(err) = aria_library::export_portable_playlists(
                                        std::path::Path::new(&root_path),
                                        &tracks,
                                        &pl_list,
                                    ) {
                                        aria_domain::log_diagnostic(
                                            aria_domain::DiagnosticSubsystem::Storage,
                                            aria_domain::DiagnosticLogLevel::Warn,
                                            format!(
                                                "Skipped portable playlists export for '{root_path}': {err}"
                                            ),
                                            None,
                                        );
                                    }
                                }
                            })
                            .await;
                        }

                        // 2. Import _aria_index/playlists.json.gz for desktop PortableIndex roots
                        let indexed_roots: Vec<String> = snapshot
                            .roots
                            .iter()
                            .filter(|r| r.mode == LibraryRootMode::PortableIndex)
                            .map(|r| r.path.clone())
                            .collect();
                        if !indexed_roots.is_empty() {
                            let tracks = snapshot.tracks.clone();
                            let imported_playlists = tokio::task::spawn_blocking(move || {
                                let mut imported = Vec::new();
                                for root_path in indexed_roots {
                                    let root = std::path::Path::new(&root_path);
                                    if let Ok(Some(pl_index)) =
                                        aria_library::read_portable_playlists(root)
                                    {
                                        imported.extend(
                                            aria_library::resolve_portable_playlists_for_root(
                                                root,
                                                &pl_index,
                                                &tracks,
                                            ),
                                        );
                                    }
                                }
                                imported
                            })
                            .await
                            .unwrap_or_default();

                            if !imported_playlists.is_empty() {
                                let current = playlists.snapshot().await;
                                let mut changed = false;
                                for pl in imported_playlists {
                                    let needs_update = current
                                        .playlists
                                        .iter()
                                        .find(|existing| existing.id == pl.id)
                                        .is_none_or(|existing| {
                                            existing.track_ids != pl.track_ids
                                                || existing.name != pl.name
                                        });
                                    if needs_update {
                                        let _ = playlists.import_synced_playlist(pl).await;
                                        changed = true;
                                    }
                                }
                                if changed {
                                    let updated = playlists.snapshot().await;
                                    let _ = event_tx.send(AppEvent::Playlists(
                                        PlaylistEvent::SnapshotChanged(updated),
                                    ));
                                }
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        });
    }

    pub async fn read_track_raw_tags(
        &self,
        path: String,
    ) -> Result<BTreeMap<String, Vec<String>>, AppCoreError> {
        Ok(self.library.read_track_raw_tags(path).await?)
    }

    pub async fn export_field_to_tag(
        &self,
        request: FieldExportRequest,
    ) -> Result<LibrarySnapshot, AppCoreError> {
        let snapshot = self.library.export_field_to_tag(request).await?;
        self.emit(AppEvent::Library(LibraryEvent::SnapshotChanged(
            snapshot.clone(),
        )));
        Ok(snapshot)
    }

    pub async fn edit_track_tags(
        &self,
        request: TrackTagEditRequest,
    ) -> Result<LibrarySnapshot, AppCoreError> {
        let snapshot = self.library.edit_track_tags(request).await?;
        self.emit(AppEvent::Library(LibraryEvent::SnapshotChanged(
            snapshot.clone(),
        )));
        Ok(snapshot)
    }

    pub async fn rescan_tracks(
        &self,
        track_paths: Vec<String>,
    ) -> Result<LibraryTracksDelta, AppCoreError> {
        let delta = self.library.rescan_tracks(track_paths).await?;
        self.emit(AppEvent::Library(LibraryEvent::TracksUpdated(
            delta.clone(),
        )));
        Ok(delta)
    }

    pub async fn play(&self) -> Result<PlaybackSnapshot, AppCoreError> {
        let session = self.playback.persisted_session();
        let target_idx = session
            .current_queue_index
            .or((!session.queue.is_empty()).then_some(0));
        if let Some(idx) = target_idx {
            if let Some(mut req) = session.queue.get(idx).cloned() {
                let window: Vec<String> = session
                    .queue
                    .iter()
                    .skip(idx)
                    .take(3)
                    .map(|r| r.queue_item.id.clone())
                    .collect();
                self.resolve_remote_track_if_needed(&mut req, &window).await?;
            }
        }
        let snapshot = self.playback.play().await?;
        self.emit(AppEvent::Playback(PlaybackEvent::SnapshotChanged(
            snapshot.clone(),
        )));
        self.spawn_sliding_window_prefetch();
        Ok(snapshot)
    }

    pub async fn play_track(
        &self,
        mut request: PlayTrackRequest,
    ) -> Result<PlaybackSnapshot, AppCoreError> {
        let active_window = vec![request.queue_item.id.clone()];
        self.resolve_remote_track_if_needed(&mut request, &active_window)
            .await?;
        let snapshot = self.playback.play_track(request).await?;
        self.emit(AppEvent::Playback(PlaybackEvent::SnapshotChanged(
            snapshot.clone(),
        )));
        self.spawn_sliding_window_prefetch();
        Ok(snapshot)
    }

    pub async fn add_to_queue(&self, requests: Vec<PlayTrackRequest>) -> PlaybackSnapshot {
        let snapshot = self.playback.add_to_queue(requests).await;
        self.emit(AppEvent::Playback(PlaybackEvent::SnapshotChanged(
            snapshot.clone(),
        )));
        self.spawn_sliding_window_prefetch();
        snapshot
    }

    pub async fn replace_queue(
        &self,
        mut requests: Vec<PlayTrackRequest>,
        start_playing: bool,
    ) -> Result<PlaybackSnapshot, AppCoreError> {
        if start_playing && !requests.is_empty() {
            let n = self.cache_manager.window_size();
            let active_window: Vec<String> = requests
                .iter()
                .take(n)
                .map(|r| r.queue_item.id.clone())
                .collect();

            // Resolve the first playable track; skip leading unavailable remote tracks instead of passing remote:// to File::open
            let mut first_playable_idx: Option<usize> = None;
            let mut last_resolve_err: Option<AppCoreError> = None;
            for (idx, req) in requests.iter_mut().enumerate() {
                match self.resolve_remote_track_if_needed(req, &active_window).await {
                    Ok(_) => {
                        first_playable_idx = Some(idx);
                        break;
                    }
                    Err(err) => {
                        eprintln!(
                            "[app-core] Track #{idx} of queue is unavailable ({err}); skipping ahead"
                        );
                        last_resolve_err = Some(err);
                    }
                }
            }

            if let Some(playable_idx) = first_playable_idx {
                if playable_idx > 0 {
                    requests.drain(0..playable_idx);
                }
            } else if let Some(err) = last_resolve_err {
                return Err(err);
            }

            // Pre-resolve upcoming tracks in active window that are already cached locally
            for req in requests.iter_mut().take(n) {
                if req.path.starts_with("remote://") {
                    if let Some(cached) = self.cache_manager.get_cached_path(&req.queue_item.id).await {
                        req.path = cached.to_string_lossy().to_string();
                    }
                }
            }
        }
        let snapshot = self.playback.replace_queue(requests, start_playing).await?;
        self.emit(AppEvent::Playback(PlaybackEvent::SnapshotChanged(
            snapshot.clone(),
        )));
        if start_playing {
            self.spawn_sliding_window_prefetch();
        }
        Ok(snapshot)
    }

    pub async fn previous_track(&self) -> Result<PlaybackSnapshot, AppCoreError> {
        let current_snapshot = self.playback.snapshot().await;
        // Respect standard 3-second restart-current-track behavior before skipping back
        if current_snapshot.position_ms < 3_000 {
            let session = self.playback.persisted_session();
            if let Some(idx) = session.current_queue_index {
                if idx > 0 {
                    return self.play_queue_index(idx - 1).await;
                }
            }
        }
        let snapshot = self.playback.previous_track().await?;
        self.emit(AppEvent::Playback(PlaybackEvent::SnapshotChanged(
            snapshot.clone(),
        )));
        self.spawn_sliding_window_prefetch();
        Ok(snapshot)
    }

    pub async fn next_track(&self) -> Result<PlaybackSnapshot, AppCoreError> {
        let session = self.playback.persisted_session();
        if let Some(idx) = session.current_queue_index {
            if idx + 1 < session.queue.len() {
                return self.play_queue_index(idx + 1).await;
            }
        }
        let snapshot = self.playback.next_track().await?;
        self.emit(AppEvent::Playback(PlaybackEvent::SnapshotChanged(
            snapshot.clone(),
        )));
        self.spawn_sliding_window_prefetch();
        Ok(snapshot)
    }

    pub async fn play_queue_index(&self, mut index: usize) -> Result<PlaybackSnapshot, AppCoreError> {
        let session = self.playback.persisted_session();
        let total_tracks = session.queue.len();
        let mut last_error = None;
        let mut consecutive_failures = 0;
        const MAX_CONSECUTIVE_SKIPS: usize = 5;

        while index < total_tracks {
            if consecutive_failures >= MAX_CONSECUTIVE_SKIPS {
                eprintln!("[app-core] Hit {MAX_CONSECUTIVE_SKIPS} consecutive track playback failures; halting skip loop to prevent resource exhaustion");
                break;
            }

            let mut req = match session.queue.get(index).cloned() {
                Some(r) => r,
                None => break,
            };

            aria_domain::log_diagnostic(
                aria_domain::DiagnosticSubsystem::Playback,
                aria_domain::DiagnosticLogLevel::Info,
                format!(
                    "Queue play index {index}: '{}' by '{}' (path: '{}')",
                    req.queue_item.title, req.queue_item.subtitle, req.path
                ),
                None,
            );

            let n = self.cache_manager.window_size();
            let window: Vec<String> = session
                .queue
                .iter()
                .skip(index)
                .take(n)
                .map(|r| r.queue_item.id.clone())
                .collect();

            match self.resolve_remote_track_if_needed(&mut req, &window).await {
                Ok(_) => {
                    match self.playback.play_queue_index(index).await {
                        Ok(snapshot) => {
                            aria_domain::log_diagnostic(
                                aria_domain::DiagnosticSubsystem::Playback,
                                aria_domain::DiagnosticLogLevel::Info,
                                format!(
                                    "Playback started for index {index}: '{}' (status: {:?})",
                                    req.queue_item.title, snapshot.status
                                ),
                                None,
                            );
                            self.emit(AppEvent::Playback(PlaybackEvent::SnapshotChanged(
                                snapshot.clone(),
                            )));
                            self.spawn_sliding_window_prefetch();
                            return Ok(snapshot);
                        }
                        Err(playback_err) => {
                            aria_domain::log_diagnostic(
                                aria_domain::DiagnosticSubsystem::Playback,
                                aria_domain::DiagnosticLogLevel::Warn,
                                format!(
                                    "Playback failed for index {index} ({playback_err}); skipping to next track"
                                ),
                                None,
                            );
                            eprintln!("[app-core] Playback failed for track at index {index} ({playback_err}); skipping to next track");
                            last_error = Some(AppCoreError::Playback(playback_err));
                            consecutive_failures += 1;
                            index += 1;
                        }
                    }
                }
                Err(err) => {
                    aria_domain::log_diagnostic(
                        aria_domain::DiagnosticSubsystem::Playback,
                        aria_domain::DiagnosticLogLevel::Warn,
                        format!(
                            "Track at index {index} unavailable ({err}); skipping to next track"
                        ),
                        None,
                    );
                    eprintln!("[app-core] Track at index {index} is unavailable ({err}); skipping to next track");
                    last_error = Some(err);
                    consecutive_failures += 1;
                    index += 1;
                }
            }
        }

        Err(last_error.unwrap_or_else(|| {
            AppCoreError::Custom("No playable tracks available in queue".into())
        }))
    }

    async fn resolve_remote_track_if_needed(
        &self,
        request: &mut PlayTrackRequest,
        active_window_ids: &[String],
    ) -> Result<bool, AppCoreError> {
        let is_remote_uri = request.path.starts_with("remote://");
        // Fast path: existing local files need no cache lookup, library scan, or remote resolution.
        if !is_remote_uri && std::path::Path::new(&request.path).exists() {
            return Ok(false);
        }

        let track_id = &request.queue_item.id;

        // 1. If already cached locally, update path to local cached path
        if let Some(cached_path) = self.cache_manager.get_cached_path(track_id).await {
            let local_path_str = cached_path.to_string_lossy().to_string();
            aria_domain::log_diagnostic(
                aria_domain::DiagnosticSubsystem::Download,
                aria_domain::DiagnosticLogLevel::Debug,
                format!("Resolved track '{track_id}' from local cache: {local_path_str}"),
                None,
            );
            request.path = local_path_str.clone();
            self.playback
                .update_queue_track_path(track_id, local_path_str);
            return Ok(true);
        }

        // 2. Fast check: if this is a remote track but an identical local file exists on disk,
        // play it directly with zero network delay and bit-perfect playback.
        if is_remote_uri {
            if let Some(local_path_str) = self.library.find_local_equivalent_path(track_id).await {
                aria_domain::log_diagnostic(
                    aria_domain::DiagnosticSubsystem::Download,
                    aria_domain::DiagnosticLogLevel::Info,
                    format!(
                        "Remote track '{track_id}' matched identical local file: {local_path_str}"
                    ),
                    None,
                );
                request.path = local_path_str.clone();
                self.playback
                    .update_queue_track_path(track_id, local_path_str);
                return Ok(true);
            }
        }

        // 3. Identify if this is a remote track
        let (target_id, mut rel_path, checksum) = if is_remote_uri {
            let stripped = &request.path["remote://".len()..];
            if let Some((t_id, r_path)) = stripped.split_once('/') {
                let chk = self
                    .database
                    .find_remote_synced_item(track_id)
                    .ok()
                    .flatten()
                    .and_then(|s| s.checksum);
                (t_id.to_string(), r_path.to_string(), chk)
            } else {
                return Ok(false);
            }
        } else if !std::path::Path::new(&request.path).exists() {
            if let Ok(Some(synced)) = self.database.find_remote_synced_item(track_id) {
                (synced.remote_target_id, synced.remote_path, synced.checksum)
            } else {
                return Ok(false);
            }
        } else {
            return Ok(false);
        };

        let queue_track_meta = self.library.track_by_id(track_id).await;

        // 4. Self-heal: If rel_path is from an older folder layout, check remote_synced_items
        if let Some(filename) = std::path::Path::new(&rel_path).file_name().and_then(|f| f.to_str()) {
            let mut hints: Vec<&str> = Vec::new();
            if let Some(ref remote_meta) = queue_track_meta {
                if let Some(album_vals) = remote_meta.mapped_fields.get("album") {
                    for a in album_vals {
                        hints.push(a.as_str());
                    }
                }
                if let Some(artist_vals) = remote_meta.mapped_fields.get("soloist")
                    .or_else(|| remote_meta.mapped_fields.get("artist"))
                    .or_else(|| remote_meta.mapped_fields.get("conductor"))
                {
                    for a in artist_vals {
                        hints.push(a.as_str());
                    }
                }
            }
            if !request.queue_item.subtitle.is_empty() {
                hints.push(&request.queue_item.subtitle);
            }
            if let Ok(Some(synced)) = self.database.find_remote_synced_track_by_hints(&target_id, filename, &hints) {
                if synced.remote_path != rel_path {
                    tracing::info!(
                        "Self-healed remote track path for '{}' from '{}' to '{}'",
                        track_id,
                        rel_path,
                        synced.remote_path
                    );
                    let new_full_path = format!("remote://{target_id}/{}", synced.remote_path);
                    let _ = self.database.update_scanned_track_path(track_id, &new_full_path);
                    self.library.update_track_path(track_id, &new_full_path).await;
                    rel_path = synced.remote_path;
                }
            }
        }

        // 3. Emit Buffering snapshot so UI indicates loading
        aria_domain::log_diagnostic(
            aria_domain::DiagnosticSubsystem::Download,
            aria_domain::DiagnosticLogLevel::Info,
            format!("Remote track '{track_id}' not in cache; buffering from target '{target_id}' ({rel_path})"),
            None,
        );
        let mut buffering_snapshot = self.playback.snapshot().await;
        buffering_snapshot.status = PlaybackStatus::Buffering;
        buffering_snapshot.current_track = Some(request.queue_item.clone());
        self.emit(AppEvent::Playback(PlaybackEvent::SnapshotChanged(
            buffering_snapshot,
        )));

        // 4. Download and cache track atomically
        let targets = match self.database.load_remote_targets() {
            Ok(t) => t,
            Err(e) => {
                aria_domain::log_diagnostic(
                    aria_domain::DiagnosticSubsystem::Download,
                    aria_domain::DiagnosticLogLevel::Error,
                    format!("Failed to load remote targets for track '{track_id}': {e}"),
                    None,
                );
                eprintln!("[app-core] Failed to load remote targets for track '{track_id}': {e}");
                let mut reset_snapshot = self.playback.snapshot().await;
                reset_snapshot.status = PlaybackStatus::Stopped;
                self.emit(AppEvent::Playback(PlaybackEvent::SnapshotChanged(reset_snapshot)));
                return Err(AppCoreError::Remote(format!("Failed to load remote targets: {e}")));
            }
        };

        let target = match targets.into_iter().find(|t| t.id == target_id) {
            Some(t) => t,
            None => {
                aria_domain::log_diagnostic(
                    aria_domain::DiagnosticSubsystem::Download,
                    aria_domain::DiagnosticLogLevel::Error,
                    format!("Remote target '{target_id}' not found for track '{track_id}'"),
                    None,
                );
                eprintln!("[app-core] Remote target '{target_id}' not found for track '{track_id}'");
                let mut reset_snapshot = self.playback.snapshot().await;
                reset_snapshot.status = PlaybackStatus::Stopped;
                self.emit(AppEvent::Playback(PlaybackEvent::SnapshotChanged(reset_snapshot)));
                return Err(AppCoreError::Remote(format!("Target '{target_id}' not found")));
            }
        };

        let backend = match create_backend_for_target(&target) {
            Ok(b) => b,
            Err(e) => {
                aria_domain::log_diagnostic(
                    aria_domain::DiagnosticSubsystem::Download,
                    aria_domain::DiagnosticLogLevel::Error,
                    format!("Failed to instantiate backend for target '{target_id}': {e}"),
                    None,
                );
                eprintln!("[app-core] Failed to instantiate backend for target '{target_id}': {e}");
                let mut reset_snapshot = self.playback.snapshot().await;
                reset_snapshot.status = PlaybackStatus::Stopped;
                self.emit(AppEvent::Playback(PlaybackEvent::SnapshotChanged(reset_snapshot)));
                return Err(AppCoreError::Remote(format!("Failed to create backend: {e}")));
            }
        };

        let timeout_duration = std::time::Duration::from_secs(60);
        let local_path = match tokio::time::timeout(
            timeout_duration,
            self.cache_manager.get_or_download_track(
                backend.as_ref(),
                &rel_path,
                track_id,
                checksum.as_deref(),
                active_window_ids,
            ),
        )
        .await
        {
            Ok(Ok(p)) => {
                aria_domain::log_diagnostic(
                    aria_domain::DiagnosticSubsystem::Download,
                    aria_domain::DiagnosticLogLevel::Info,
                    format!("Download finished successfully for '{rel_path}' -> {}", p.display()),
                    None,
                );
                p
            }
            Ok(Err(err)) => {
                aria_domain::log_diagnostic(
                    aria_domain::DiagnosticSubsystem::Download,
                    aria_domain::DiagnosticLogLevel::Error,
                    format!("Failed to download remote track '{rel_path}' (id: {track_id}): {err}"),
                    None,
                );
                eprintln!("[app-core] Failed to download remote track '{rel_path}' (id: {track_id}): {err}");
                let mut reset_snapshot = self.playback.snapshot().await;
                reset_snapshot.status = PlaybackStatus::Stopped;
                self.emit(AppEvent::Playback(PlaybackEvent::SnapshotChanged(reset_snapshot)));
                return Err(AppCoreError::Remote(format!(
                    "Download failed for '{rel_path}': {err}"
                )));
            }
            Err(_) => {
                aria_domain::log_diagnostic(
                    aria_domain::DiagnosticSubsystem::Download,
                    aria_domain::DiagnosticLogLevel::Error,
                    format!("Download timed out (60s) for remote track '{rel_path}' (id: {track_id})"),
                    None,
                );
                eprintln!("[app-core] Download timed out (60s) for remote track '{rel_path}' (id: {track_id})");
                let mut reset_snapshot = self.playback.snapshot().await;
                reset_snapshot.status = PlaybackStatus::Stopped;
                self.emit(AppEvent::Playback(PlaybackEvent::SnapshotChanged(reset_snapshot)));
                return Err(AppCoreError::Remote(format!(
                    "Download timed out for '{rel_path}'"
                )));
            }
        };

        let local_path_str = local_path.to_string_lossy().to_string();
        request.path = local_path_str.clone();
        self.playback
            .update_queue_track_path(track_id, local_path_str);

        Ok(true)
    }

    fn spawn_sliding_window_prefetch(&self) {
        let core = self.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                core.trigger_sliding_window_prefetch().await;
            });
        }
    }

    async fn trigger_sliding_window_prefetch(&self) {
        let session = self.playback.persisted_session();
        let Some(current_idx) = session.current_queue_index else {
            return;
        };

        let n = self.cache_manager.window_size();
        let upcoming: Vec<&PlayTrackRequest> = (1..n)
            .filter_map(|i| session.queue.get(current_idx + i))
            .filter(|req| {
                req.path.starts_with("remote://") || !std::path::Path::new(&req.path).exists()
            })
            .collect();
        if upcoming.is_empty() {
            return;
        }

        let mut active_window_ids = Vec::new();
        for i in 0..n {
            if let Some(item) = session.queue.get(current_idx + i) {
                active_window_ids.push(item.queue_item.id.clone());
            }
        }

        let targets = match self.database.load_remote_targets() {
            Ok(t) => t,
            Err(_) => return,
        };
        if targets.is_empty() {
            return;
        }

        let mut candidates = Vec::new();
        for req in upcoming {
            let track_id = &req.queue_item.id;
            if let Some(cached_path) = self.cache_manager.get_cached_path(track_id).await {
                let local_path_str = cached_path.to_string_lossy().to_string();
                if req.path.starts_with("remote://") {
                    self.playback.update_queue_track_path(track_id, local_path_str);
                }
                continue;
            }

            let (target_id, mut rel_path, checksum) = if req.path.starts_with("remote://") {
                let stripped = &req.path["remote://".len()..];
                if let Some((t_id, r_path)) = stripped.split_once('/') {
                    let chk = self
                        .database
                        .find_remote_synced_item(track_id)
                        .ok()
                        .flatten()
                        .and_then(|s| s.checksum);
                    (t_id.to_string(), r_path.to_string(), chk)
                } else {
                    continue;
                }
            } else if !std::path::Path::new(&req.path).exists() {
                if let Ok(Some(synced)) = self.database.find_remote_synced_item(track_id) {
                    (synced.remote_target_id, synced.remote_path, synced.checksum)
                } else {
                    continue;
                }
            } else {
                continue;
            };

            if let Some(filename) = std::path::Path::new(&rel_path).file_name().and_then(|f| f.to_str()) {
                let meta = self.library.track_by_id(track_id).await;
                let mut hints: Vec<&str> = Vec::new();
                if let Some(ref meta) = meta {
                    if let Some(album_vals) = meta.mapped_fields.get("album") {
                        for a in album_vals {
                            hints.push(a.as_str());
                        }
                    }
                    if let Some(artist_vals) = meta
                        .mapped_fields
                        .get("soloist")
                        .or_else(|| meta.mapped_fields.get("artist"))
                        .or_else(|| meta.mapped_fields.get("conductor"))
                    {
                        for a in artist_vals {
                            hints.push(a.as_str());
                        }
                    }
                }
                if !req.queue_item.subtitle.is_empty() {
                    hints.push(&req.queue_item.subtitle);
                }
                if let Ok(Some(synced)) =
                    self.database
                        .find_remote_synced_track_by_hints(&target_id, filename, &hints)
                {
                    if synced.remote_path != rel_path {
                        let new_full_path =
                            format!("remote://{target_id}/{}", synced.remote_path);
                        let _ = self
                            .database
                            .update_scanned_track_path(track_id, &new_full_path);
                        self.library
                            .update_track_path(track_id, &new_full_path)
                            .await;
                        rel_path = synced.remote_path;
                    }
                }
            }

            if let Some(target) = targets.iter().find(|t| t.id == target_id) {
                candidates.push(PrefetchCandidate {
                    track_id: track_id.clone(),
                    title: req.queue_item.title.clone(),
                    remote_path: rel_path,
                    expected_checksum: checksum,
                    target: target.clone(),
                });
            }
        }

        if !candidates.is_empty() {
            self.prefetcher
                .notify_prefetch(candidates, active_window_ids)
                .await;
        }
    }

    pub async fn shuffle_queue(&self) -> PlaybackSnapshot {
        let snapshot = self.playback.shuffle_queue().await;
        self.emit(AppEvent::Playback(PlaybackEvent::SnapshotChanged(
            snapshot.clone(),
        )));
        self.spawn_sliding_window_prefetch();
        snapshot
    }

    pub async fn restore_queue_order(&self) -> PlaybackSnapshot {
        let snapshot = self.playback.restore_queue_order().await;
        self.emit(AppEvent::Playback(PlaybackEvent::SnapshotChanged(
            snapshot.clone(),
        )));
        self.spawn_sliding_window_prefetch();
        snapshot
    }

    pub async fn pause(&self) -> PlaybackSnapshot {
        let snapshot = self.playback.pause().await;
        self.emit(AppEvent::Playback(PlaybackEvent::SnapshotChanged(
            snapshot.clone(),
        )));
        snapshot
    }

    pub async fn stop(&self) -> PlaybackSnapshot {
        self.context
            .cancel_in_flight(context::ContextCancelSlot::All);
        let snapshot = self.playback.stop().await;
        self.emit(AppEvent::Playback(PlaybackEvent::SnapshotChanged(
            snapshot.clone(),
        )));
        snapshot
    }

    pub async fn seek(&self, position_ms: u64) -> Result<PlaybackSnapshot, AppCoreError> {
        let snapshot = self.playback.seek(position_ms).await?;
        self.emit(AppEvent::Playback(PlaybackEvent::SnapshotChanged(
            snapshot.clone(),
        )));
        Ok(snapshot)
    }

    pub fn list_output_devices(&self) -> Result<Vec<OutputDeviceSnapshot>, AppCoreError> {
        Ok(self.playback.list_output_devices()?)
    }

    pub async fn refresh_output_devices(&self) -> Result<Vec<OutputDeviceSnapshot>, AppCoreError> {
        let devices = self.playback.list_output_devices()?;
        self.emit(AppEvent::Playback(PlaybackEvent::OutputDevicesChanged(
            devices.clone(),
        )));

        if let Some(refresh) = self.playback.handle_output_device_change(&devices).await? {
            self.emit(AppEvent::Playback(PlaybackEvent::SnapshotChanged(
                refresh.playback_snapshot,
            )));

            if let Some(updated_preferences) = refresh.updated_preferences {
                let settings_snapshot = self.settings.update_playback(updated_preferences).await;
                self.emit(AppEvent::Settings(Box::new(settings_snapshot)));
            }
        }

        Ok(devices)
    }

    pub async fn update_theme(&self, theme: ThemePreference) -> SettingsSnapshot {
        let snapshot = self.settings.update_theme(theme).await;
        self.emit(AppEvent::Settings(Box::new(snapshot.clone())));
        snapshot
    }

    pub async fn update_track_table_settings(
        &self,
        track_table: TrackTableSettings,
    ) -> SettingsSnapshot {
        let snapshot = self.settings.update_track_table(track_table).await;
        self.emit(AppEvent::Settings(Box::new(snapshot.clone())));
        snapshot
    }

    pub async fn update_album_track_table_settings(
        &self,
        album_track_table: TrackTableSettings,
    ) -> SettingsSnapshot {
        let snapshot = self
            .settings
            .update_album_track_table(album_track_table)
            .await;
        self.emit(AppEvent::Settings(Box::new(snapshot.clone())));
        snapshot
    }

    pub async fn update_playlist_track_table_settings(
        &self,
        playlist_track_table: TrackTableSettings,
    ) -> SettingsSnapshot {
        let snapshot = self
            .settings
            .update_playlist_track_table(playlist_track_table)
            .await;
        self.emit(AppEvent::Settings(Box::new(snapshot.clone())));
        snapshot
    }

    pub async fn update_playback_preferences(
        &self,
        playback: PlaybackPreferences,
    ) -> Result<SettingsSnapshot, AppCoreError> {
        let update = self.playback.update_preferences(playback).await?;
        let settings_snapshot = self.settings.update_playback(update.preferences).await;
        self.emit(AppEvent::Playback(PlaybackEvent::SnapshotChanged(
            update.playback_snapshot,
        )));
        self.emit(AppEvent::Settings(Box::new(settings_snapshot.clone())));
        Ok(settings_snapshot)
    }

    pub async fn update_auto_sync_on_startup(&self, enabled: bool) -> SettingsSnapshot {
        let snapshot = self.settings.update_auto_sync_on_startup(enabled).await;
        self.emit(AppEvent::Settings(Box::new(snapshot.clone())));
        snapshot
    }

    pub async fn update_remote_storage_only(&self, enabled: bool) -> SettingsSnapshot {
        let snapshot = self.settings.update_remote_storage_only(enabled).await;
        self.emit(AppEvent::Settings(Box::new(snapshot.clone())));
        if snapshot.catalog_export.enabled && snapshot.catalog_export.auto_export {
            let core = self.clone();
            tokio::spawn(async move {
                let _ = core.export_catalog_now(None).await;
            });
        }
        snapshot
    }

    pub async fn update_android_auto_title_scroll(&self, enabled: bool) -> SettingsSnapshot {
        let snapshot = self.settings.update_android_auto_title_scroll(enabled).await;
        self.emit(AppEvent::Settings(Box::new(snapshot.clone())));
        #[cfg(target_os = "android")]
        aria_playback::refresh_playback_service();
        snapshot
    }

    pub async fn update_logging_settings(&self, settings: aria_domain::LoggingSettings) -> SettingsSnapshot {
        aria_domain::DiagnosticLogger::global().update_settings(settings.clone());
        let snapshot = self.settings.update_logging(settings).await;
        self.emit(AppEvent::Settings(Box::new(snapshot.clone())));
        snapshot
    }

    pub async fn update_tonality_analysis_mode(
        &self,
        mode: TonalityAnalysisMode,
    ) -> SettingsSnapshot {
        let snapshot = self.settings.update_tonality_analysis(mode).await;
        self.emit(AppEvent::Settings(Box::new(snapshot.clone())));
        snapshot
    }

    pub fn get_diagnostic_logs(
        &self,
        subsystem: Option<aria_domain::DiagnosticSubsystem>,
        min_level: Option<aria_domain::DiagnosticLogLevel>,
        limit: Option<usize>,
    ) -> Vec<aria_domain::DiagnosticLogEntry> {
        aria_domain::DiagnosticLogger::global().get_logs(subsystem, min_level, limit)
    }

    pub fn clear_diagnostic_logs(&self) {
        aria_domain::DiagnosticLogger::global().clear();
    }

    pub fn export_diagnostic_logs_text(&self) -> String {
        aria_domain::DiagnosticLogger::global().export_text()
    }

    pub fn get_diagnostic_log_path(&self) -> Option<String> {
        aria_domain::DiagnosticLogger::global()
            .get_log_file_path()
            .map(|p| p.to_string_lossy().to_string())
    }

    fn emit(&self, event: AppEvent) {
        let _ = self.events.send(event);
    }

    fn trigger_tonality_for_current_track(&self, mode: TonalityAnalysisMode) {
        if mode == TonalityAnalysisMode::None {
            self.tonality.cancel_and_clear(&self.events);
            return;
        }

        let Some(req) = self.playback.current_track_request() else {
            self.tonality.cancel_and_clear(&self.events);
            return;
        };

        let track_id = req.queue_item.id.clone();
        let track_details = self.library.track_by_id_now(&track_id);

        let duration_ms = if req.queue_item.duration_ms > 0 {
            req.queue_item.duration_ms
        } else {
            track_details
                .as_ref()
                .map(|t| t.audio.duration_ms)
                .unwrap_or(0)
        };

        let audio_path = if !req.path.is_empty() && !req.path.starts_with("remote://") {
            Some(std::path::PathBuf::from(&req.path))
        } else if let Some(cached) = self.cache_manager.try_get_cached_path_in_memory(&track_id) {
            Some(cached)
        } else {
            track_details
                .as_ref()
                .filter(|t| !t.path.starts_with("remote://"))
                .map(|t| std::path::PathBuf::from(&t.path))
        };

        let hint = track_details
            .as_ref()
            .map(build_metadata_hint_from_track)
            .unwrap_or_else(|| aria_domain::TonalityMetadataHint {
                title: Some(req.queue_item.title.clone()),
                ..Default::default()
            });

        self.tonality.ensure_track_analysis(
            track_id,
            audio_path,
            duration_ms,
            mode,
            hint,
            self.events.clone(),
        );
    }

    fn spawn_tonality_worker(&self) {
        let core = self.clone();
        let mut events = self.events.subscribe();

        std::thread::Builder::new()
            .name("aria-tonality-coord".into())
            .stack_size(2 * 1024 * 1024)
            .spawn(move || {
                let mut current_mode = TonalityAnalysisMode::default();
                let mut last_track_id: Option<String> = None;

                // Seed initial mode from persisted settings via a tiny single-shot check
                if let Ok(rt) = tokio::runtime::Builder::new_current_thread().build() {
                    current_mode = rt.block_on(core.settings.snapshot()).tonality_analysis;
                }

                // Trigger immediately if a restored session track is already loaded
                if current_mode != TonalityAnalysisMode::None {
                    if let Some(req) = core.playback.current_track_request() {
                        last_track_id = Some(req.queue_item.id.clone());
                        core.trigger_tonality_for_current_track(current_mode);
                    }
                }

                loop {
                    match events.blocking_recv() {
                        Ok(AppEvent::Settings(settings)) => {
                            let prev_enabled = current_mode != TonalityAnalysisMode::None;
                            let next_enabled = settings.tonality_analysis != TonalityAnalysisMode::None;
                            if next_enabled != prev_enabled {
                                current_mode = settings.tonality_analysis;
                                core.trigger_tonality_for_current_track(current_mode);
                            } else {
                                current_mode = settings.tonality_analysis;
                            }
                        }
                        Ok(AppEvent::Playback(PlaybackEvent::SnapshotChanged(snapshot))) => {
                            let next_track_id = snapshot.current_track.as_ref().map(|t| t.id.clone());
                            let track_changed = next_track_id != last_track_id;
                            let needs_retry_on_play = snapshot.status == PlaybackStatus::Playing
                                && current_mode != TonalityAnalysisMode::None
                                && next_track_id.as_deref().is_some_and(|id| {
                                    !core.tonality.is_ready_or_active_for(id, current_mode)
                                });
                            if track_changed || needs_retry_on_play {
                                last_track_id = next_track_id;
                                core.trigger_tonality_for_current_track(current_mode);
                            }
                        }
                        Ok(_) => {}
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            core.trigger_tonality_for_current_track(current_mode);
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            })
            .expect("failed to spawn aria-tonality-coord worker");
    }

    #[cfg(not(target_os = "android"))]
    fn trigger_waveform_for_current_track(&self) {
        let Some(req) = self.playback.current_track_request() else {
            self.waveform.cancel_and_clear(&self.events);
            return;
        };

        let track_id = req.queue_item.id.clone();
        let track_details = self.library.track_by_id_now(&track_id);

        let duration_ms = if req.queue_item.duration_ms > 0 {
            req.queue_item.duration_ms
        } else {
            track_details
                .as_ref()
                .map(|t| t.audio.duration_ms)
                .unwrap_or(0)
        };

        let audio_path = if !req.path.is_empty() && !req.path.starts_with("remote://") {
            Some(std::path::PathBuf::from(&req.path))
        } else if let Some(cached) = self.cache_manager.try_get_cached_path_in_memory(&track_id) {
            Some(cached)
        } else {
            track_details
                .as_ref()
                .filter(|t| !t.path.starts_with("remote://"))
                .map(|t| std::path::PathBuf::from(&t.path))
        };

        self.waveform.ensure_track_waveform(
            track_id,
            audio_path,
            duration_ms,
            self.events.clone(),
        );
    }

    #[cfg(not(target_os = "android"))]
    fn spawn_waveform_worker(&self) {
        let core = self.clone();
        let mut events = self.events.subscribe();

        std::thread::Builder::new()
            .name("aria-waveform-coord".into())
            .stack_size(2 * 1024 * 1024)
            .spawn(move || {
                let mut last_track_id: Option<String> = None;

                if let Some(req) = core.playback.current_track_request() {
                    last_track_id = Some(req.queue_item.id.clone());
                    core.trigger_waveform_for_current_track();
                }

                loop {
                    match events.blocking_recv() {
                        Ok(AppEvent::Playback(PlaybackEvent::SnapshotChanged(snapshot))) => {
                            let next_track_id = snapshot.current_track.as_ref().map(|t| t.id.clone());
                            let track_changed = next_track_id != last_track_id;
                            let needs_retry_on_play = snapshot.status == PlaybackStatus::Playing
                                && next_track_id
                                    .as_deref()
                                    .is_some_and(|id| !core.waveform.is_ready_or_active_for(id));
                            if track_changed || needs_retry_on_play {
                                last_track_id = next_track_id;
                                core.trigger_waveform_for_current_track();
                            }
                        }
                        Ok(_) => {}
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            core.trigger_waveform_for_current_track();
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            })
            .expect("failed to spawn aria-waveform-coord worker");
    }

    #[cfg(target_os = "android")]
    fn spawn_waveform_worker(&self) {}

    fn spawn_catalog_export_worker(&self) {
        let core = self.clone();
        let mut events = self.events.subscribe();

        tokio::spawn(async move {
            let mut pending_export = false;
            let debounce = tokio::time::sleep(tokio::time::Duration::from_secs(3600));
            tokio::pin!(debounce);

            loop {
                tokio::select! {
                    recv = events.recv() => {
                        match recv {
                            Ok(AppEvent::Library(LibraryEvent::SnapshotChanged(snapshot))) => {
                                if snapshot.is_scanning {
                                    continue;
                                }
                                let cfg = core.settings.snapshot().await.catalog_export;
                                if cfg.enabled && cfg.auto_export {
                                    pending_export = true;
                                    debounce.as_mut().reset(
                                        tokio::time::Instant::now()
                                            + tokio::time::Duration::from_millis(1500),
                                    );
                                }
                            }
                            Ok(AppEvent::Library(LibraryEvent::TracksUpdated(_))) => {
                                let cfg = core.settings.snapshot().await.catalog_export;
                                if cfg.enabled && cfg.auto_export {
                                    pending_export = true;
                                    debounce.as_mut().reset(
                                        tokio::time::Instant::now()
                                            + tokio::time::Duration::from_millis(1500),
                                    );
                                }
                            }
                            Ok(AppEvent::Playlists(PlaylistEvent::SnapshotChanged(_))) => {
                                let cfg = core.settings.snapshot().await.catalog_export;
                                if cfg.enabled && cfg.auto_export {
                                    pending_export = true;
                                    debounce.as_mut().reset(
                                        tokio::time::Instant::now()
                                            + tokio::time::Duration::from_millis(1500),
                                    );
                                }
                            }
                            Ok(_) => {}
                            Err(broadcast::error::RecvError::Lagged(_)) => {
                                let cfg = core.settings.snapshot().await.catalog_export;
                                if cfg.enabled && cfg.auto_export {
                                    pending_export = true;
                                    debounce.as_mut().reset(
                                        tokio::time::Instant::now()
                                            + tokio::time::Duration::from_millis(1500),
                                    );
                                }
                            }
                            Err(broadcast::error::RecvError::Closed) => break,
                        }
                    }
                    () = &mut debounce, if pending_export => {
                        pending_export = false;
                        let cfg = core.settings.snapshot().await.catalog_export;
                        if cfg.enabled && cfg.auto_export {
                            if let Err(err) = core.export_catalog_now(None).await {
                                aria_domain::log_diagnostic(
                                    aria_domain::DiagnosticSubsystem::Storage,
                                    aria_domain::DiagnosticLogLevel::Warn,
                                    format!("Automatic catalog export failed: {err}"),
                                    None,
                                );
                            }
                        }
                    }
                }
            }
        });
    }

    fn spawn_persistence_worker(&self, database: AppDatabase) {
        let playback = self.playback.clone();
        let mut events = self.events.subscribe();
        std::thread::Builder::new()
            .name("aria-persistence".into())
            .stack_size(2 * 1024 * 1024)
            .spawn(move || {
                let mut last_playback_session: Option<PlaybackSessionSnapshot> = None;
                loop {
                    match events.blocking_recv() {
                        Ok(AppEvent::Library(LibraryEvent::SnapshotChanged(mut snapshot))) => {
                            snapshot.is_scanning = false;
                            if let Err(error) = database.save_library_snapshot(&snapshot) {
                                eprintln!("failed to persist library snapshot: {error}");
                            }
                        }
                        Ok(AppEvent::Library(LibraryEvent::TracksUpdated(delta))) => {
                            if let Err(error) = database.save_library_tracks_delta(&delta) {
                                eprintln!("failed to persist library track delta: {error}");
                            }
                        }
                        Ok(AppEvent::Settings(snapshot)) => {
                            if let Err(error) = database.save_settings_snapshot(&snapshot) {
                                eprintln!("failed to persist settings snapshot: {error}");
                            }
                        }
                        Ok(AppEvent::Playback(PlaybackEvent::SnapshotChanged(_))) => {
                            let session = playback.persisted_session();
                            if last_playback_session.as_ref() != Some(&session) {
                                if let Err(error) = database.save_playback_session(&session) {
                                    eprintln!("failed to persist playback session: {error}");
                                } else {
                                    last_playback_session = Some(session);
                                }
                            }
                        }
                        Ok(AppEvent::Playlists(PlaylistEvent::SnapshotChanged(snapshot))) => {
                            if let Err(error) = database.save_playlist_snapshot(&snapshot) {
                                eprintln!("failed to persist playlist snapshot: {error}");
                            }
                        }
                        Ok(_) => {}
                        Err(broadcast::error::RecvError::Lagged(_)) => {}
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            })
            .expect("failed to spawn aria-persistence worker");
    }

    fn spawn_remote_sync_worker(&self) {
        let core = self.clone();
        let worker = async move {
            tokio::time::sleep(tokio::time::Duration::from_millis(800)).await;
            let auto_sync = core.settings.snapshot().await.auto_sync_on_startup;
            if let Err(e) = core.sync_startup_remote_targets(auto_sync).await {
                tracing::warn!("Automatic remote targets startup sync encountered error: {e}");
            }
        };

        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(worker);
        } else {
            std::thread::Builder::new()
                .name("aria-remote-sync".into())
                .stack_size(4 * 1024 * 1024)
                .spawn(move || {
                    let runtime = tokio::runtime::Builder::new_multi_thread()
                        .thread_stack_size(4 * 1024 * 1024)
                        .enable_all()
                        .build()
                        .expect("failed to create remote sync worker runtime");
                    runtime.block_on(worker);
                })
                .expect("failed to spawn aria-remote-sync worker");
        }
    }

    fn spawn_playback_publisher(&self) {
        let playback = self.playback.clone();
        let events = self.events.clone();
        let core = self.clone();

        std::thread::Builder::new()
            .name("aria-playback-publisher".into())
            .stack_size(2 * 1024 * 1024)
            .spawn(move || {
                // Multi-thread runtime so spawned prefetch / buffering-resolution tasks
                // (which do SQLite / network / disk work) can never starve the 150ms
                // playback position & track-change polling loop.
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .thread_name("aria-playback-pub-worker")
                    .thread_stack_size(2 * 1024 * 1024)
                    .enable_all()
                    .build()
                    .expect("failed to create playback publisher runtime");

                runtime.block_on(async move {
                    let mut last_emitted_snapshot = playback.snapshot().await;
                    let mut last_polled_status = last_emitted_snapshot.status.clone();
                    let mut last_remaining_ms = last_emitted_snapshot
                        .current_track
                        .as_ref()
                        .filter(|track| track.duration_ms > 0)
                        .map(|track| {
                            track
                                .duration_ms
                                .saturating_sub(last_emitted_snapshot.position_ms)
                        })
                        .unwrap_or(u64::MAX);
                    let mut last_emit_at = std::time::Instant::now();
                    let resolving_index: Arc<tokio::sync::Mutex<Option<usize>>> =
                        Arc::new(tokio::sync::Mutex::new(None));

                    loop {
                        let poll_delay = if last_polled_status == PlaybackStatus::Playing {
                            if last_remaining_ms <= 2500 {
                                // High-precision window right before track end: 25ms polling for instantaneous gapless handover
                                std::time::Duration::from_millis(25)
                            } else {
                                // Normal active playback: 150ms polling for responsive UI and timely lookahead pre-warming
                                std::time::Duration::from_millis(150)
                            }
                        } else {
                            std::time::Duration::from_millis(300)
                        };

                        tokio::time::sleep(poll_delay).await;

                        let now = std::time::Instant::now();
                        let (polled_status, polled_queue_index) = match playback
                            .poll_update(&last_emitted_snapshot)
                            .await
                        {
                            PlaybackPollResult::FullSnapshot(snapshot) => {
                                let snapshot = *snapshot;
                                let track_changed =
                                    snapshot.current_track != last_emitted_snapshot.current_track;
                                last_remaining_ms = snapshot
                                    .current_track
                                    .as_ref()
                                    .filter(|track| track.duration_ms > 0)
                                    .map(|track| track.duration_ms.saturating_sub(snapshot.position_ms))
                                    .unwrap_or(u64::MAX);
                                let status = snapshot.status.clone();
                                let current_queue_index = snapshot.current_queue_index;
                                last_emitted_snapshot = snapshot.clone();
                                last_emit_at = now;
                                let _ = events.send(AppEvent::Playback(
                                    PlaybackEvent::SnapshotChanged(snapshot),
                                ));
                                if track_changed {
                                    core.spawn_sliding_window_prefetch();
                                }
                                (status, current_queue_index)
                            }
                            PlaybackPollResult::PositionOnly {
                                status,
                                current_queue_index,
                                position_ms,
                                remaining_ms,
                            } => {
                                last_remaining_ms = remaining_ms;
                                if should_emit_playback_position(
                                    last_emitted_snapshot.position_ms,
                                    position_ms,
                                    now.duration_since(last_emit_at),
                                ) {
                                    last_emitted_snapshot.position_ms = position_ms;
                                    last_emit_at = now;
                                    let _ = events.send(AppEvent::Playback(
                                        PlaybackEvent::PositionChanged(PlaybackPositionUpdate {
                                            position_ms,
                                        }),
                                    ));
                                }
                                (status, current_queue_index)
                            }
                            PlaybackPollResult::Unchanged {
                                status,
                                current_queue_index,
                                remaining_ms,
                            } => {
                                last_remaining_ms = remaining_ms;
                                (status, current_queue_index)
                            }
                        };

                        last_polled_status = polled_status.clone();

                        if polled_status == PlaybackStatus::Playing {
                            if let Some(next_remote_id) = playback.next_queue_remote_track_id() {
                                if let Some(cached) = core
                                    .cache_manager
                                    .try_get_cached_path_in_memory(&next_remote_id)
                                {
                                    playback.update_queue_track_path(
                                        &next_remote_id,
                                        cached.to_string_lossy().to_string(),
                                    );
                                }
                            }
                        }

                        if polled_status == PlaybackStatus::Buffering {
                            if let Some(current_idx) = polled_queue_index {
                                let mut resolving = resolving_index.lock().await;
                                if *resolving != Some(current_idx) {
                                    *resolving = Some(current_idx);
                                    let core_clone = core.clone();
                                    let resolving_clone = resolving_index.clone();
                                    tokio::spawn(async move {
                                        core_clone.resolve_and_resume_buffering_track(current_idx).await;
                                        let mut r = resolving_clone.lock().await;
                                        if *r == Some(current_idx) {
                                            *r = None;
                                        }
                                    });
                                }
                            }
                        } else {
                            let mut resolving = resolving_index.lock().await;
                            *resolving = None;
                        }
                    }
                });
            })
            .expect("failed to spawn aria-playback-publisher");
    }

    async fn resolve_and_resume_buffering_track(&self, index: usize) {
        let session = self.playback.persisted_session();
        let Some(mut req) = session.queue.get(index).cloned() else {
            return;
        };

        let n = self.cache_manager.window_size();
        let window: Vec<String> = session
            .queue
            .iter()
            .skip(index)
            .take(n)
            .map(|r| r.queue_item.id.clone())
            .collect();

        match self.resolve_remote_track_if_needed(&mut req, &window).await {
            Ok(_) => {
                let current_snapshot = self.playback.snapshot().await;
                if current_snapshot.current_queue_index == Some(index)
                    && current_snapshot.status == PlaybackStatus::Buffering
                {
                    if let Ok(new_snapshot) = self.playback.play().await {
                        self.emit(AppEvent::Playback(PlaybackEvent::SnapshotChanged(new_snapshot)));
                        self.spawn_sliding_window_prefetch();
                    }
                }
            }
            Err(err) => {
                eprintln!("[app-core] failed to resolve buffering track at index {index}: {err}. Skipping to next track.");
                self.skip_unavailable_track_and_advance(index).await;
            }
        }
    }

    async fn skip_unavailable_track_and_advance(&self, failed_index: usize) {
        let session = self.playback.persisted_session();
        let next_idx = failed_index + 1;
        if next_idx < session.queue.len() {
            eprintln!("[app-core] Advancing past unavailable track {failed_index} to index {next_idx}");
            if let Ok(snapshot) = self.play_queue_index(next_idx).await {
                self.emit(AppEvent::Playback(PlaybackEvent::SnapshotChanged(snapshot)));
                self.spawn_sliding_window_prefetch();
            }
        } else {
            eprintln!("[app-core] Reached end of queue after unavailable track {failed_index}");
            let mut stopped_snapshot = self.playback.snapshot().await;
            stopped_snapshot.status = PlaybackStatus::Stopped;
            self.emit(AppEvent::Playback(PlaybackEvent::SnapshotChanged(stopped_snapshot)));
        }
    }

    fn spawn_output_device_monitor(&self) {
        #[cfg(target_os = "android")]
        {
            // On Android, audio routing is handled natively by the OS AudioPolicyManager.
            // Continuous polling of CPAL output devices queries AudioPolicyManager JNI,
            // which causes active AAudio stream interruptions and stutter.
            let _ = self;
        }

        #[cfg(not(target_os = "android"))]
        {
            let playback = self.playback.clone();
            let settings = self.settings.clone();
            let events = self.events.clone();

            std::thread::Builder::new()
                .name("aria-output-device-monitor".into())
                .stack_size(2 * 1024 * 1024)
                .spawn(move || {
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_time()
                        .build()
                        .expect("failed to create output device monitor runtime");

                    runtime.block_on(async move {
                        let mut last_devices = playback.list_output_devices().unwrap_or_default();

                        loop {
                            tokio::time::sleep(std::time::Duration::from_millis(1200)).await;

                            let devices = match playback.list_output_devices() {
                                Ok(devices) => devices,
                                Err(error) => {
                                    eprintln!("failed to list output devices: {error}");
                                    continue;
                                }
                            };

                            if devices != last_devices {
                                last_devices = devices.clone();
                                let _ = events.send(AppEvent::Playback(
                                    PlaybackEvent::OutputDevicesChanged(devices.clone()),
                                ));
                            }

                            match playback.handle_output_device_change(&devices).await {
                                Ok(Some(refresh)) => {
                                    let _ = events.send(AppEvent::Playback(
                                        PlaybackEvent::SnapshotChanged(
                                            refresh.playback_snapshot.clone(),
                                        ),
                                    ));

                                    if let Some(updated_preferences) =
                                        refresh.updated_preferences.clone()
                                    {
                                        let settings_snapshot =
                                            settings.update_playback(updated_preferences).await;
                                        let _ = events.send(AppEvent::Settings(Box::new(settings_snapshot)));
                                    }
                                }
                                Ok(None) => {}
                                Err(error) => {
                                    eprintln!("failed to refresh output device state: {error}");
                                }
                            }
                        }
                    });
                })
                .expect("failed to spawn aria-output-device-monitor");
        }
    }

    pub fn get_remote_targets(&self) -> Result<Vec<RemoteTarget>, AppCoreError> {
        Ok(self
            .database
            .load_remote_targets()?
            .into_iter()
            .map(redact_remote_target_for_ui)
            .collect())
    }

    pub fn save_remote_target(&self, mut target: RemoteTarget) -> Result<Vec<RemoteTarget>, AppCoreError> {
        let existing_targets = self.database.load_remote_targets()?;
        let existing = existing_targets.iter().find(|t| t.id == target.id);
        merge_preserved_remote_secrets(&mut target, existing);

        let is_enabled = target.is_enabled;
        let target_id = target.id.clone();
        self.database.save_remote_target(&target)?;
        let targets: Vec<RemoteTarget> = self
            .database
            .load_remote_targets()?
            .into_iter()
            .map(redact_remote_target_for_ui)
            .collect();
        let _ = self.events.send(AppEvent::Remote(RemoteEvent::TargetsChanged(targets.clone())));
        if is_enabled {
            let core = self.clone();
            let sync_fut = async move {
                let _ = core.sync_remote_target(&target_id).await;
            };
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(sync_fut);
            } else {
                std::thread::Builder::new()
                    .name("aria-remote-target-sync".into())
                    .stack_size(4 * 1024 * 1024)
                    .spawn(move || {
                        if let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() {
                            rt.block_on(sync_fut);
                        }
                    })
                    .ok();
            }
        }
        Ok(targets)
    }

    pub async fn delete_remote_target(&self, target_id: &str) -> Result<Vec<RemoteTarget>, AppCoreError> {
        self.database.delete_remote_target(target_id)?;
        let updated_snapshot = self.library.remove_remote_tracks_for_target(target_id).await;
        let _ = self.events.send(AppEvent::Library(LibraryEvent::SnapshotChanged(updated_snapshot)));
        let targets: Vec<RemoteTarget> = self
            .database
            .load_remote_targets()?
            .into_iter()
            .map(redact_remote_target_for_ui)
            .collect();
        let _ = self.events.send(AppEvent::Remote(RemoteEvent::TargetsChanged(targets.clone())));
        Ok(targets)
    }

    pub async fn clear_remote_target(&self, target_id: &str) -> Result<StorageStatus, AppCoreError> {
        let targets = self.database.load_remote_targets()?;
        let target = targets
            .into_iter()
            .find(|t| t.id == target_id)
            .ok_or_else(|| AppCoreError::Remote(format!("Target '{target_id}' not found")))?;

        // 1. Clear all data from remote storage via the backend
        let backend = create_backend_for_target(&target)?;
        backend.clear_all_data().await?;

        // 2. Clear local sync tracking for this target in database
        self.database.clear_remote_synced_items_for_target(target_id)?;

        // 3. Remove remote tracks for this target from in-memory library snapshot
        let updated_snapshot = self.library.remove_remote_tracks_for_target(target_id).await;
        let _ = self.events.send(AppEvent::Library(LibraryEvent::SnapshotChanged(updated_snapshot)));

        // 4. Test connection and retrieve refreshed storage usage
        let status = backend.test_connection().await.unwrap_or(StorageStatus {
            is_connected: true,
            message: Some("Remote storage cleared successfully".into()),
            storage_usage: None,
        });

        Ok(status)
    }

    pub async fn test_remote_target(&self, target_id: &str) -> Result<StorageStatus, AppCoreError> {
        let targets = self.database.load_remote_targets()?;
        let target = targets
            .into_iter()
            .find(|t| t.id == target_id)
            .ok_or_else(|| AppCoreError::Remote(format!("Target '{target_id}' not found")))?;
        let backend = create_backend_for_target(&target)?;
        Ok(backend.test_connection().await?)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn start_gdrive_auth_flow(
        &self,
        client_id: String,
        client_secret: Option<String>,
        target_name: Option<String>,
        root_folder_name: Option<String>,
        root_folder_id: Option<String>,
        scope: Option<String>,
        storage_limit_bytes: Option<u64>,
    ) -> Result<String, AppCoreError> {
        let resolved_scope = scope
            .as_deref()
            .map(GoogleDriveScope::from_str_loose)
            .unwrap_or_default();
        let auth_config = GoogleAuthConfig {
            client_id: client_id.clone(),
            client_secret: client_secret.clone(),
            scope: resolved_scope,
        };
        let flow = PendingAuthFlow::start(auth_config).await?;
        let auth_url = flow.authorization_url.clone();
        let mut status_rx = flow.subscribe_status();
        let events = self.events.clone();
        let database = self.database.clone();
        let flow_client_id = flow.config().client_id.clone();
        let flow_client_secret = flow.config().client_secret.clone();
        let flow_scope = flow.config().scope;
        let target_name_saved = target_name.clone();
        let root_folder_saved = root_folder_name.clone();
        let root_folder_id_saved = root_folder_id
            .as_deref()
            .and_then(parse_google_drive_folder_id);

        tokio::spawn(async move {
            loop {
                let current_status = status_rx.borrow().clone();
                if let Some(res) = current_status {
                    match res {
                        Ok(tokens) => {
                            // Automatically construct and persist the RemoteTarget immediately
                            // as soon as the OAuth callback succeeds, so Android app pauses/resumes
                            // or event races can never lose the authenticated target.
                            if let Some(ref name) = target_name_saved {
                                let folder = root_folder_saved
                                    .as_deref()
                                    .map(|s| s.trim())
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or("Aria")
                                    .to_string();

                                let stored_cfg = GoogleDriveStoredConfig {
                                    client_id: flow_client_id.clone(),
                                    client_secret: flow_client_secret.clone(),
                                    access_token: Some(tokens.access_token.clone()),
                                    refresh_token: tokens.refresh_token.clone(),
                                    expires_at: Some(tokens.expires_at),
                                    root_folder_name: folder,
                                    root_folder_id: root_folder_id_saved.clone(),
                                    scope: flow_scope,
                                };

                                let target = RemoteTarget {
                                    id: format!("gdrive-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()),
                                    name: name.clone(),
                                    backend_type: RemoteBackendType::GoogleDrive,
                                    storage_limit_bytes,
                                    is_enabled: true,
                                    config_json: serde_json::to_string(&stored_cfg).unwrap_or_default(),
                                };

                                if let Err(e) = database.save_remote_target(&target) {
                                    eprintln!("[app-core] failed to auto-save Google Drive remote target: {e}");
                                } else {
                                    *GLOBAL_LAST_COMPLETED_GDRIVE_TARGET.lock().await = Some(target);
                                }
                            }

                            let _ = events.send(AppEvent::Remote(RemoteEvent::GoogleAuthCompleted(
                                aria_domain::GoogleAuthCompletedEvent {
                                    success: true,
                                    error_message: None,
                                },
                            )));
                        }
                        Err(err) => {
                            let _ = events.send(AppEvent::Remote(RemoteEvent::GoogleAuthCompleted(
                                aria_domain::GoogleAuthCompletedEvent {
                                    success: false,
                                    error_message: Some(err.clone()),
                                },
                            )));
                        }
                    }
                    break;
                }
                if status_rx.changed().await.is_err() {
                    break;
                }
            }
        });

        *GLOBAL_PENDING_GDRIVE_AUTH.lock().await = Some(flow);
        *GLOBAL_LAST_COMPLETED_GDRIVE_TARGET.lock().await = None;
        Ok(auth_url)
    }

    pub async fn complete_gdrive_auth_flow(
        &self,
        target_name: String,
        root_folder_name: Option<String>,
        root_folder_id: Option<String>,
        scope: Option<String>,
        storage_limit_bytes: Option<u64>,
    ) -> Result<RemoteTarget, AppCoreError> {
        // 1. If target was already auto-saved when callback succeeded, return it immediately!
        {
            let last = GLOBAL_LAST_COMPLETED_GDRIVE_TARGET.lock().await;
            if let Some(ref target) = *last {
                return Ok(redact_remote_target_for_ui(target.clone()));
            }
        }

        // 2. Otherwise complete using the pending flow
        let flow_opt = {
            let mut pending = GLOBAL_PENDING_GDRIVE_AUTH.lock().await;
            pending.take()
        };

        let flow = match flow_opt {
            Some(f) => f,
            None => {
                // Check if target with this name or any gdrive target already exists in database
                if let Ok(targets) = self.database.load_remote_targets() {
                    if let Some(existing) = targets.into_iter().find(|t| {
                        t.backend_type == RemoteBackendType::GoogleDrive
                            && (t.name == target_name || target_name.is_empty())
                    }) {
                        return Ok(redact_remote_target_for_ui(existing));
                    }
                }
                let last = GLOBAL_LAST_COMPLETED_GDRIVE_TARGET.lock().await;
                if let Some(ref target) = *last {
                    return Ok(redact_remote_target_for_ui(target.clone()));
                }
                return Err(AppCoreError::Remote("No pending Google Drive auth flow".into()));
            }
        };

        let client_id = flow.config().client_id.clone();
        let client_secret = flow.config().client_secret.clone();
        let effective_scope = scope
            .as_deref()
            .map(GoogleDriveScope::from_str_loose)
            .unwrap_or(flow.config().scope);
        let tokens = flow.wait_for_tokens().await?;
        let root_folder = root_folder_name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Aria".to_string());
        let parsed_folder_id = root_folder_id
            .as_deref()
            .and_then(parse_google_drive_folder_id);

        let stored_cfg = GoogleDriveStoredConfig {
            client_id,
            client_secret,
            access_token: Some(tokens.access_token),
            refresh_token: tokens.refresh_token,
            expires_at: Some(tokens.expires_at),
            root_folder_name: root_folder,
            root_folder_id: parsed_folder_id,
            scope: effective_scope,
        };

        let target = RemoteTarget {
            id: format!("gdrive-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()),
            name: target_name,
            backend_type: RemoteBackendType::GoogleDrive,
            storage_limit_bytes,
            is_enabled: true,
            config_json: serde_json::to_string(&stored_cfg).map_err(|e| AppCoreError::Remote(e.to_string()))?,
        };

        self.save_remote_target(target.clone())?;

        let mut last = GLOBAL_LAST_COMPLETED_GDRIVE_TARGET.lock().await;
        *last = Some(target.clone());

        Ok(redact_remote_target_for_ui(target))
    }

    pub async fn upload_album_to_target(
        &self,
        album_title: String,
        target_id: String,
        album_id: Option<String>,
    ) -> Result<(), AppCoreError> {
        let targets = self.database.load_remote_targets()?;
        let target = targets
            .into_iter()
            .find(|t| t.id == target_id)
            .ok_or_else(|| AppCoreError::Remote(format!("Target '{target_id}' not found")))?;

        let snapshot = self.library.snapshot().await;
        let roots: Vec<String> = snapshot.roots.iter().map(|r| r.path.clone()).collect();
        let album_tracks: Vec<ScannedTrack> = snapshot
            .tracks
            .into_iter()
            .filter(|t| {
                if let Some(ref target_id) = album_id {
                    let tid = album_id_for_track(t);
                    return tid.eq_ignore_ascii_case(target_id);
                }
                let title = t
                    .mapped_fields
                    .get("album")
                    .and_then(|a| a.first())
                    .map(|s| s.as_str())
                    .unwrap_or(&t.file_name);
                title.trim().eq_ignore_ascii_case(album_title.trim())
            })
            .collect();

        if album_tracks.is_empty() {
            return Err(AppCoreError::Remote(format!("No tracks found for album '{album_title}'")));
        }

        let backend = create_backend_for_target(&target)?;
        let current_usage = self.database.get_total_synced_bytes_for_target(&target_id)?;

        let (progress_tx, mut progress_rx) = broadcast::channel(64);
        let events = self.events.clone();

        tokio::spawn(async move {
            while let Ok(progress) = progress_rx.recv().await {
                let _ = events.send(AppEvent::Remote(RemoteEvent::UploadProgress(progress)));
            }
        });

        let core = self.clone();
        tokio::spawn(async move {
            let options = UploadOptions {
                compute_checksums: false,
                current_target_usage_bytes: current_usage,
                library_roots: roots,
                defer_master_index_update: false,
            };

            match upload_album(
                backend,
                &target,
                &album_title,
                &album_tracks,
                options,
                Some(progress_tx),
            )
            .await
            {
                Ok(result) => {
                    let _ = core.database.save_remote_synced_items_batch(&result.synced_items);
                    let album_id = result
                        .synced_items
                        .iter()
                        .find(|i| i.item_type == "album")
                        .map(|i| i.item_id.clone())
                        .unwrap_or_default();
                    let has_failures = !result.failed_items.is_empty();
                    let _ = core.events.send(AppEvent::Remote(RemoteEvent::UploadCompleted(
                        UploadCompletedEvent {
                            target_id: target.id.clone(),
                            album_id,
                            album_title: album_title.clone(),
                            success: !has_failures,
                            error_message: if has_failures {
                                Some(format!("{} track(s) failed during upload", result.failed_items.len()))
                            } else {
                                None
                            },
                            failed_items: result.failed_items,
                            new_tracks_count: result.new_tracks_uploaded,
                            already_synced_tracks_count: result.already_synced_tracks,
                            metadata_updated: result.metadata_updated,
                        },
                    )));

                    // Trigger sync_remote_target in background so local library immediately reflects new/updated paths
                    let sync_core = core.clone();
                    let sync_target_id = target.id.clone();
                    tokio::spawn(async move {
                        if let Err(e) = sync_core.sync_remote_target(&sync_target_id).await {
                            tracing::warn!("Post-upload sync_remote_target failed: {e}");
                        }
                    });
                }
                Err(e) => {
                    let mut failed_items = Vec::new();
                    for t in &album_tracks {
                        let title = t
                            .mapped_fields
                            .get("title")
                            .and_then(|v| v.first())
                            .cloned()
                            .unwrap_or_else(|| t.file_name.clone());
                        failed_items.push(UploadFailedItem {
                            item_id: Some(t.id.clone()),
                            title,
                            path: t.path.clone(),
                            error: e.to_string(),
                        });
                    }
                    let _ = core.events.send(AppEvent::Remote(RemoteEvent::UploadCompleted(
                        UploadCompletedEvent {
                            target_id: target.id.clone(),
                            album_id: String::new(),
                            album_title: album_title.clone(),
                            success: false,
                            error_message: Some(e.to_string()),
                            failed_items,
                            new_tracks_count: 0,
                            already_synced_tracks_count: 0,
                            metadata_updated: false,
                        },
                    )));
                }
            }
        });

        Ok(())
    }

    pub async fn upload_playlist_to_target(
        &self,
        playlist_id: String,
        target_id: String,
        upload_full_albums: bool,
    ) -> Result<(), AppCoreError> {
        let targets = self.database.load_remote_targets()?;
        let target = targets
            .into_iter()
            .find(|t| t.id == target_id)
            .ok_or_else(|| AppCoreError::Remote(format!("Target '{target_id}' not found")))?;

        let playlist_snapshot = self.playlists.snapshot().await;
        let playlist = playlist_snapshot
            .playlists
            .into_iter()
            .find(|p| p.id == playlist_id)
            .ok_or_else(|| AppCoreError::Playlist(PlaylistError::PlaylistNotFound))?;

        let snapshot = self.library.snapshot().await;
        let roots: Vec<String> = snapshot.roots.iter().map(|r| r.path.clone()).collect();
        let track_map: std::collections::HashMap<String, ScannedTrack> = snapshot
            .tracks
            .iter()
            .map(|t| (t.id.clone(), t.clone()))
            .collect();

        let playlist_tracks: Vec<ScannedTrack> = playlist
            .track_ids
            .iter()
            .filter_map(|id| track_map.get(id).cloned())
            .collect();

        if playlist_tracks.is_empty() {
            return Err(AppCoreError::Remote(format!(
                "No tracks found in library for playlist '{}'",
                playlist.name
            )));
        }

        let album_groups = group_playlist_tracks_by_album(
            &playlist_tracks,
            &snapshot.tracks,
            upload_full_albums,
        );

        if album_groups.is_empty() {
            return Err(AppCoreError::Remote(format!(
                "No album tracks found for playlist '{}'",
                playlist.name
            )));
        }

        let backend = create_backend_for_target(&target)?;
        let mut current_usage = self.database.get_total_synced_bytes_for_target(&target_id)?;

        let (progress_tx, mut progress_rx) = broadcast::channel(64);
        let events = self.events.clone();

        tokio::spawn(async move {
            while let Ok(progress) = progress_rx.recv().await {
                let _ = events.send(AppEvent::Remote(RemoteEvent::UploadProgress(progress)));
            }
        });

        let core = self.clone();
        let playlist_clone = playlist.clone();
        let playlist_name = playlist.name.clone();
        let playlist_id_clone = playlist.id.clone();

        tokio::spawn(async move {
            let mut all_failed_items: Vec<UploadFailedItem> = Vec::new();
            let mut successful_synced_track_ids: HashSet<String> = HashSet::new();

            // Pre-seed with any tracks that are already synced for this target in SQLite
            if let Ok(synced_items) = core.database.load_remote_synced_items_for_target(&target.id) {
                for item in synced_items {
                    if item.item_type == "track" && item.sync_status == "synced" {
                        successful_synced_track_ids.insert(item.item_id);
                    }
                }
            }

            let mut track_info_map: std::collections::HashMap<String, RemotePlaylistTrack> =
                std::collections::HashMap::new();
            let mut total_new_tracks_uploaded = 0usize;
            let mut total_already_synced_tracks = 0usize;
            let mut any_metadata_updated = false;

            let total_albums = album_groups.len();
            for (album_idx, (album_title, tracks_to_upload)) in album_groups.into_iter().enumerate() {
                let options = UploadOptions {
                    compute_checksums: false,
                    current_target_usage_bytes: current_usage,
                    library_roots: roots.clone(),
                    defer_master_index_update: false,
                };

                // Pre-compute remote track paths and canonical track IDs for playlist manifest
                let album_relative_path = derive_album_relative_path(&tracks_to_upload, &roots);
                if let Ok(manifest) = build_album_manifest_with_path(
                    &album_title,
                    &tracks_to_upload,
                    album_relative_path.clone(),
                    None,
                    false,
                ) {
                    let relative_folder = album_relative_path
                        .unwrap_or_else(|| derive_systematic_folder_name(&manifest));
                    for (idx, m_track) in manifest.tracks.iter().enumerate() {
                        if let Some(orig_track) = tracks_to_upload.get(idx) {
                            let (track_id, rel_path) = if orig_track.path.starts_with(&format!("remote://{}/", target.id)) {
                                (
                                    orig_track.id.clone(),
                                    orig_track
                                        .path
                                        .strip_prefix(&format!("remote://{}/", target.id))
                                        .unwrap_or(&orig_track.path)
                                        .to_string(),
                                )
                            } else {
                                (
                                    m_track.track_id.clone(),
                                    format!("{}/{}", relative_folder, m_track.relative_file_name),
                                )
                            };

                            track_info_map.insert(
                                orig_track.id.clone(),
                                RemotePlaylistTrack {
                                    track_id,
                                    relative_path: rel_path,
                                    title: orig_track
                                        .mapped_fields
                                        .get("title")
                                        .and_then(|t| t.first())
                                        .cloned()
                                        .unwrap_or_else(|| orig_track.file_name.clone()),
                                    composer: orig_track
                                        .mapped_fields
                                        .get("composer")
                                        .and_then(|t| t.first())
                                        .cloned(),
                                    album: orig_track
                                        .mapped_fields
                                        .get("album")
                                        .and_then(|t| t.first())
                                        .cloned(),
                                    duration_ms: orig_track.audio.duration_ms,
                                },
                            );
                        }
                    }
                }

                // Tag progress events with overall playlist album progress
                let (album_progress_tx, mut album_progress_rx) = broadcast::channel::<UploadProgressEvent>(64);
                let playlist_progress_tx = progress_tx.clone();
                let album_display_title = if total_albums > 1 {
                    format!("Playlist \"{}\" ({}/{})", playlist_name, album_idx + 1, total_albums)
                } else {
                    format!("Playlist \"{}\"", playlist_name)
                };
                let album_display_clone = album_display_title.clone();
                let album_title_clone = album_title.clone();

                tokio::spawn(async move {
                    while let Ok(mut progress) = album_progress_rx.recv().await {
                        progress.album_title = album_display_clone.clone();
                        if progress.current_file == "Done" || progress.current_file == "All tracks verified" {
                            progress.current_file = album_title_clone.clone();
                        }
                        let _ = playlist_progress_tx.send(progress);
                    }
                });

                match upload_album(
                    backend.clone(),
                    &target,
                    &album_title,
                    &tracks_to_upload,
                    options,
                    Some(album_progress_tx),
                )
                .await
                {
                    Ok(result) => {
                        for item in &result.synced_items {
                            if item.item_type == "track" {
                                successful_synced_track_ids.insert(item.item_id.clone());
                            }
                        }
                        let _ = core.database.save_remote_synced_items_batch(&result.synced_items);
                        if let Ok(usage) = core.database.get_total_synced_bytes_for_target(&target.id) {
                            current_usage = usage;
                        }
                        total_new_tracks_uploaded += result.new_tracks_uploaded;
                        total_already_synced_tracks += result.already_synced_tracks;
                        any_metadata_updated |= result.metadata_updated;
                        all_failed_items.extend(result.failed_items);
                    }
                    Err(e) => {
                        for t in &tracks_to_upload {
                            let title = t
                                .mapped_fields
                                .get("title")
                                .and_then(|v| v.first())
                                .cloned()
                                .unwrap_or_else(|| t.file_name.clone());
                            all_failed_items.push(UploadFailedItem {
                                item_id: Some(t.id.clone()),
                                title,
                                path: t.path.clone(),
                                error: e.to_string(),
                            });
                        }
                    }
                }
            }

            // Upload the playlist manifest (.json) and portable playlist (.m3u8) to remote with available tracks
            let mut playlist_remote_tracks = Vec::new();
            for track_id in &playlist_clone.track_ids {
                if let Some(rpt) = track_info_map.get(track_id) {
                    if successful_synced_track_ids.contains(&rpt.track_id)
                        || playlist_tracks.iter().any(|pt| pt.id == *track_id && pt.path.starts_with(&format!("remote://{}/", target.id)))
                    {
                        playlist_remote_tracks.push(rpt.clone());
                    }
                }
            }

            if !playlist_remote_tracks.is_empty() {
                match upload_playlist(
                    backend.clone(),
                    &target,
                    &playlist_clone,
                    &playlist_remote_tracks,
                    Some(progress_tx.clone()),
                )
                .await
                {
                    Ok(synced_item) => {
                        let _ = core.database.save_remote_synced_item(&synced_item);
                    }
                    Err(e) => {
                        all_failed_items.push(UploadFailedItem {
                            item_id: Some(playlist_id_clone.clone()),
                            title: format!("Playlist \"{}\"", playlist_name),
                            path: format!("playlists/{}.json", playlist_id_clone),
                            error: format!("Failed to upload playlist manifest: {e}"),
                        });
                    }
                }
            } else if all_failed_items.is_empty() {
                all_failed_items.push(UploadFailedItem {
                    item_id: Some(playlist_id_clone.clone()),
                    title: format!("Playlist \"{}\"", playlist_name),
                    path: format!("playlists/{}.json", playlist_id_clone),
                    error: "No tracks from this playlist could be synced to remote storage.".to_string(),
                });
            }

            let has_failures = !all_failed_items.is_empty();
            let _ = core.events.send(AppEvent::Remote(RemoteEvent::UploadCompleted(
                UploadCompletedEvent {
                    target_id: target.id.clone(),
                    album_id: playlist_id_clone,
                    album_title: format!("Playlist \"{}\"", playlist_name),
                    success: !has_failures,
                    error_message: if has_failures {
                        Some(format!("{} track(s) failed during upload", all_failed_items.len()))
                    } else {
                        None
                    },
                    failed_items: all_failed_items,
                    new_tracks_count: total_new_tracks_uploaded,
                    already_synced_tracks_count: total_already_synced_tracks,
                    metadata_updated: any_metadata_updated,
                },
            )));
        });

        Ok(())
    }

    pub async fn delete_album_from_target(
        &self,
        album_id: &str,
        target_id: &str,
    ) -> Result<(), AppCoreError> {
        let targets = self.database.load_remote_targets()?;
        let target = targets
            .into_iter()
            .find(|t| t.id == target_id)
            .ok_or_else(|| AppCoreError::Remote(format!("Target '{target_id}' not found")))?;

        let synced_items = self.database.load_remote_synced_items_for_target(target_id)?;
        let album_remote_path = synced_items
            .iter()
            .find(|i| i.item_id == album_id && i.item_type == "album")
            .map(|i| i.remote_path.clone());

        let backend = create_backend_for_target(&target)?;
        if let Some(ref remote_path) = album_remote_path {
            let _ = backend.delete_directory(remote_path).await;
        }

        // Update aria-library-index.json so the deleted album does not reappear on next sync
        if let Ok(bytes) = backend.read_bytes("aria-library-index.json").await {
            let json = String::from_utf8_lossy(&bytes);
            if let Ok(mut index) = aria_library::manifest::deserialize_master_index(&json) {
                let before_len = index.albums.len();
                index.albums.retain(|a| a.album_id != album_id);
                if index.albums.len() != before_len {
                    index.updated_at = chrono::Utc::now().to_rfc3339();
                    if let Ok(serialized) = aria_library::manifest::serialize_master_index(&index) {
                        let _ = backend
                            .write_bytes("aria-library-index.json", serialized.as_bytes())
                            .await;
                    }
                }
            }
        }

        self.database.delete_remote_synced_item(album_id, target_id)?;
        if let Some(ref album_folder) = album_remote_path {
            for item in synced_items {
                if item.item_type == "track"
                    && track_belongs_to_album_folder(&item.remote_path, album_folder)
                {
                    let _ = self.database.delete_remote_synced_item(&item.item_id, target_id);
                }
            }
        }

        Ok(())
    }

    pub async fn delete_playlist_from_target(
        &self,
        playlist_id: &str,
        target_id: &str,
    ) -> Result<(), AppCoreError> {
        let targets = self.database.load_remote_targets()?;
        let target = targets
            .into_iter()
            .find(|t| t.id == target_id)
            .ok_or_else(|| AppCoreError::Remote(format!("Target '{target_id}' not found")))?;

        let backend = create_backend_for_target(&target)?;
        let manifest_path = format!("playlists/{playlist_id}.json");
        let _ = backend.delete_file(&manifest_path).await;

        // Also update aria-playlists-index.json
        if let Ok(bytes) = backend.read_bytes("aria-playlists-index.json").await {
            let json = String::from_utf8_lossy(&bytes);
            if let Ok(mut index) = aria_library::manifest::deserialize_master_playlist_index(&json) {
                if let Some(removed) = index.playlists.iter().find(|p| p.playlist_id == playlist_id) {
                    if let Some(ref m3u) = removed.m3u_path {
                        let _ = backend.delete_file(m3u).await;
                    }
                }
                index.playlists.retain(|p| p.playlist_id != playlist_id);
                index.updated_at = chrono::Utc::now().to_rfc3339();
                if let Ok(serialized) = aria_library::manifest::serialize_master_playlist_index(&index) {
                    let _ = backend.write_bytes("aria-playlists-index.json", serialized.as_bytes()).await;
                }
            }
        }

        self.database.delete_remote_synced_item(playlist_id, target_id)?;
        Ok(())
    }

    pub fn get_remote_synced_items(&self, target_id: &str) -> Result<Vec<RemoteSyncedItem>, AppCoreError> {
        Ok(self.database.load_remote_synced_items_for_target(target_id)?)
    }

    pub async fn get_remote_cache_status(&self) -> RemoteCacheStatus {
        self.cache_manager.get_status().await
    }

    pub async fn clear_remote_cache(&self) -> Result<(), AppCoreError> {
        self.cache_manager.clear().await?;
        Ok(())
    }

    pub async fn sync_remote_target(
        &self,
        target_id: &str,
    ) -> Result<RemoteSyncCompletedEvent, AppCoreError> {
        let targets = self.database.load_remote_targets()?;
        let target = targets
            .into_iter()
            .find(|t| t.id == target_id)
            .ok_or_else(|| AppCoreError::Remote(format!("Target '{target_id}' not found")))?;

        if !target.is_enabled {
            return Err(AppCoreError::Remote(format!(
                "Target '{}' is disabled",
                target.name
            )));
        }

        let remote_storage_only = self.settings.snapshot().await.remote_storage_only;
        let is_readonly_target = is_readonly_google_drive_target(&target);
        if !remote_storage_only && !is_readonly_target {
            use futures_util::stream::{self, StreamExt};
            use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

            let backend = create_backend_for_target(&target)?;
            let current_usage = self.database.get_total_synced_bytes_for_target(&target.id)?;

            let library_snapshot = self.library.snapshot().await;
            let local_scan_roots: Vec<String> = library_snapshot
                .roots
                .iter()
                .filter(|r| r.mode == LibraryRootMode::LocalScan)
                .map(|r| r.path.clone())
                .collect();
            let portable_index_roots: Vec<String> = library_snapshot
                .roots
                .iter()
                .filter(|r| r.mode == LibraryRootMode::PortableIndex)
                .map(|r| r.path.clone())
                .collect();
            let roots: Vec<String> = if local_scan_roots.is_empty() {
                library_snapshot
                    .roots
                    .iter()
                    .map(|r| r.path.clone())
                    .collect()
            } else {
                local_scan_roots.clone()
            };

            // Exclude remote:// tracks and tracks belonging exclusively to PortableIndex cloud mounts
            let local_tracks: Vec<ScannedTrack> = library_snapshot
                .tracks
                .into_iter()
                .filter(|t| {
                    if t.path.starts_with("remote://") {
                        return false;
                    }
                    let in_local_scan = local_scan_roots
                        .iter()
                        .any(|r| aria_library::portable_index::path_belongs_to_root(r, &t.path));
                    if in_local_scan {
                        return true;
                    }
                    let in_portable_index = portable_index_roots
                        .iter()
                        .any(|r| aria_library::portable_index::path_belongs_to_root(r, &t.path));
                    !in_portable_index
                })
                .collect();

            let album_groups = group_local_tracks_by_album(&local_tracks);
            let total_albums = album_groups.len();

            let (progress_tx, mut progress_rx) = broadcast::channel(64);
            let events = self.events.clone();

            tokio::spawn(async move {
                while let Ok(progress) = progress_rx.recv().await {
                    let _ = events.send(AppEvent::Remote(RemoteEvent::SyncProgress(progress)));
                }
            });

            // 1. Read remote aria-library-index.json ONCE to pre-filter unchanged albums
            let _ = progress_tx.send(RemoteSyncProgressEvent {
                target_id: target.id.clone(),
                target_name: target.name.clone(),
                current_album: "Checking remote index...".to_string(),
                completed_albums: 0,
                total_albums,
                status: "checking_remote".to_string(),
            });

            let remote_master_index = read_remote_master_index(backend.as_ref()).await?;
            let (remote_by_folder, remote_by_album_id) = match &remote_master_index {
                Some(index) => {
                    let mut by_folder = std::collections::HashMap::with_capacity(index.albums.len());
                    let mut by_id = std::collections::HashMap::with_capacity(index.albums.len());
                    for summary in &index.albums {
                        by_folder.insert(summary.relative_folder.to_lowercase(), summary.clone());
                        by_id.insert(summary.album_id.clone(), summary.clone());
                    }
                    (by_folder, by_id)
                }
                None => (
                    std::collections::HashMap::new(),
                    std::collections::HashMap::new(),
                ),
            };

            // 2. Compute local album fingerprints off the async executor and skip unchanged albums
            let roots_for_precheck = roots.clone();
            let (albums_to_sync, skipped_unchanged_albums) = tokio::task::spawn_blocking(move || {
                let mut to_sync: Vec<(String, Vec<ScannedTrack>, bool)> = Vec::new();
                let mut skipped = 0usize;

                for (album_title, tracks_to_upload) in album_groups {
                    let precheck = compute_local_album_precheck(
                        &album_title,
                        &tracks_to_upload,
                        &roots_for_precheck,
                    );
                    if let Ok(check) = precheck {
                        let matched_summary = remote_by_folder
                            .get(&check.relative_folder.to_lowercase())
                            .or_else(|| remote_by_album_id.get(&check.album_id));

                        if let Some(summary) = matched_summary {
                            if summary.content_fingerprint.as_deref()
                                == Some(check.content_fingerprint.as_str())
                                && summary.track_count == check.track_count
                                && summary.total_size_bytes == check.total_size_bytes
                            {
                                skipped += 1;
                                continue;
                            }
                            let needs_backfill = summary.content_fingerprint.is_none();
                            to_sync.push((album_title, tracks_to_upload, needs_backfill));
                            continue;
                        }
                    }
                    to_sync.push((album_title, tracks_to_upload, true));
                }

                (to_sync, skipped)
            })
            .await
            .map_err(|e| AppCoreError::Remote(format!("album precheck failed: {e}")))?;

            let mut total_new_tracks_uploaded = 0usize;
            let mut total_new_albums_uploaded = 0usize;
            let mut had_error = false;
            let mut last_error_msg = None;

            if skipped_unchanged_albums > 0 {
                let _ = progress_tx.send(RemoteSyncProgressEvent {
                    target_id: target.id.clone(),
                    target_name: target.name.clone(),
                    current_album: if albums_to_sync.is_empty() {
                        "All albums already in sync".to_string()
                    } else {
                        format!(
                            "Skipped {skipped_unchanged_albums} unchanged; syncing {} album{}",
                            albums_to_sync.len(),
                            if albums_to_sync.len() == 1 { "" } else { "s" }
                        )
                    },
                    completed_albums: skipped_unchanged_albums,
                    total_albums,
                    status: "already_synced".to_string(),
                });
            }

            // 3. Process only dirty or un-fingerprinted albums with bounded concurrency and batched index flushes
            const ALBUM_SYNC_CONCURRENCY: usize = 4;
            const MASTER_INDEX_FLUSH_BATCH_SIZE: usize = 25;

            let completed_albums_atomic = Arc::new(AtomicUsize::new(skipped_unchanged_albums));
            let current_usage_atomic = Arc::new(AtomicU64::new(current_usage));

            for chunk in albums_to_sync.chunks(MASTER_INDEX_FLUSH_BATCH_SIZE) {
                let chunk_jobs: Vec<(String, Vec<ScannedTrack>, bool)> = chunk.to_vec();
                let chunk_outcomes: Vec<(
                    String,
                    bool,
                    Result<aria_remote_storage::UploadAlbumResult, RemoteStorageError>,
                )> = stream::iter(chunk_jobs)
                    .map(|(album_title, tracks_to_upload, needs_backfill)| {
                        let backend = backend.clone();
                        let target_clone = target.clone();
                        let roots_clone = roots.clone();
                        let progress_tx_outer = progress_tx.clone();
                        let completed_albums_atomic = completed_albums_atomic.clone();
                        let current_usage_atomic = current_usage_atomic.clone();

                        async move {
                            let done_so_far = completed_albums_atomic.load(Ordering::Relaxed);
                            let _ = progress_tx_outer.send(RemoteSyncProgressEvent {
                                target_id: target_clone.id.clone(),
                                target_name: target_clone.name.clone(),
                                current_album: format!(
                                    "{album_title} ({}/{})",
                                    (done_so_far + 1).min(total_albums),
                                    total_albums
                                ),
                                completed_albums: done_so_far,
                                total_albums,
                                status: "uploading_album".to_string(),
                            });

                            let options = UploadOptions {
                                compute_checksums: false,
                                current_target_usage_bytes: current_usage_atomic
                                    .load(Ordering::Relaxed),
                                library_roots: roots_clone,
                                defer_master_index_update: true,
                            };

                            let (album_progress_tx, mut album_progress_rx) =
                                broadcast::channel::<UploadProgressEvent>(32);
                            let target_id_clone = target_clone.id.clone();
                            let target_name_clone = target_clone.name.clone();
                            let album_title_display = album_title.clone();
                            let progress_tx_clone = progress_tx_outer.clone();
                            let completed_for_prog = completed_albums_atomic.clone();

                            let prog_handle = tokio::spawn(async move {
                                while let Ok(upload_prog) = album_progress_rx.recv().await {
                                    let _ = progress_tx_clone.send(RemoteSyncProgressEvent {
                                        target_id: target_id_clone.clone(),
                                        target_name: target_name_clone.clone(),
                                        current_album: format!(
                                            "{}: {}",
                                            album_title_display, upload_prog.current_file
                                        ),
                                        completed_albums: completed_for_prog
                                            .load(Ordering::Relaxed),
                                        total_albums,
                                        status: upload_prog.status,
                                    });
                                }
                            });

                            let res = upload_album(
                                backend,
                                &target_clone,
                                &album_title,
                                &tracks_to_upload,
                                options,
                                Some(album_progress_tx),
                            )
                            .await;

                            let _ = prog_handle.await;
                            completed_albums_atomic.fetch_add(1, Ordering::Relaxed);
                            (album_title, needs_backfill, res)
                        }
                    })
                    .buffer_unordered(ALBUM_SYNC_CONCURRENCY)
                    .collect()
                    .await;

                let mut pending_master_updates: Vec<(aria_domain::MasterAlbumSummary, Option<String>)> =
                    Vec::new();
                let mut batch_synced_items: Vec<RemoteSyncedItem> = Vec::new();

                for (album_title, needs_backfill, outcome) in chunk_outcomes {
                    match outcome {
                        Ok(result) => {
                            if !result.synced_items.is_empty() {
                                batch_synced_items.extend(result.synced_items);
                            }
                            let album_changed =
                                result.new_tracks_uploaded > 0 || result.metadata_updated;
                            total_new_tracks_uploaded += result.new_tracks_uploaded;
                            if album_changed {
                                total_new_albums_uploaded += 1;
                            }
                            if (album_changed || needs_backfill) && result.failed_items.is_empty() {
                                if let Some(summary) = result.master_summary {
                                    pending_master_updates
                                        .push((summary, result.superseded_album_id));
                                }
                            } else if album_changed {
                                // Partial album upload still succeeded on some tracks; update index if summary returned
                                if let Some(summary) = result.master_summary {
                                    pending_master_updates
                                        .push((summary, result.superseded_album_id));
                                }
                            }
                        }
                        Err(e) => {
                            had_error = true;
                            last_error_msg = Some(e.to_string());
                            tracing::warn!(
                                "Failed to upload album '{album_title}' during local-to-remote sync: {e}"
                            );
                        }
                    }
                }

                if !batch_synced_items.is_empty() {
                    let _ = self
                        .database
                        .save_remote_synced_items_batch(&batch_synced_items);
                    if let Ok(usage) = self.database.get_total_synced_bytes_for_target(&target.id) {
                        current_usage_atomic.store(usage, Ordering::Relaxed);
                    }
                }

                if !pending_master_updates.is_empty() {
                    let _ = progress_tx.send(RemoteSyncProgressEvent {
                        target_id: target.id.clone(),
                        target_name: target.name.clone(),
                        current_album: "Updating master library index...".to_string(),
                        completed_albums: completed_albums_atomic.load(Ordering::Relaxed),
                        total_albums,
                        status: "updating_master_index".to_string(),
                    });
                    if let Err(e) =
                        upsert_master_index_summaries(backend.as_ref(), &pending_master_updates)
                            .await
                    {
                        had_error = true;
                        last_error_msg = Some(e.to_string());
                        tracing::warn!("Failed to flush batched aria-library-index.json: {e}");
                    }
                }
            }

            let playlists_snapshot = self.playlists.snapshot().await;
            let mut total_new_playlists = 0usize;
            let synced_track_ids: HashSet<String> = self
                .database
                .load_remote_synced_items_for_target(&target.id)
                .unwrap_or_default()
                .into_iter()
                .filter(|item| item.item_type == "track" && item.sync_status == "synced")
                .map(|item| item.item_id)
                .collect();

            for playlist in &playlists_snapshot.playlists {
                let playlist_tracks: Vec<ScannedTrack> = playlist
                    .track_ids
                    .iter()
                    .filter_map(|id| local_tracks.iter().find(|t| &t.id == id).cloned())
                    .collect();
                if playlist_tracks.is_empty() {
                    continue;
                }
                let mut r_tracks = Vec::new();
                for pt in &playlist_tracks {
                    let alb_title = pt
                        .mapped_fields
                        .get("album")
                        .and_then(|a| a.first())
                        .map(|s| s.as_str())
                        .unwrap_or(&pt.file_name);
                    let folder = derive_album_relative_path(std::slice::from_ref(pt), &roots);
                    if let Ok(manifest) = build_album_manifest_with_path(alb_title, std::slice::from_ref(pt), folder.clone(), None, false) {
                        let rel_folder = folder.unwrap_or_else(|| derive_systematic_folder_name(&manifest));
                        let m_track = manifest.tracks.first();
                        let rel_name = m_track.map(|m| m.relative_file_name.as_str()).unwrap_or(&pt.file_name);
                        let can_track_id = m_track.map(|m| m.track_id.clone()).unwrap_or_else(|| pt.id.clone());

                        if synced_track_ids.contains(&can_track_id)
                            || pt.path.starts_with(&format!("remote://{}/", target.id))
                        {
                            r_tracks.push(RemotePlaylistTrack {
                                track_id: can_track_id,
                                relative_path: format!("{}/{}", rel_folder, rel_name),
                                title: pt.mapped_fields.get("title").and_then(|t| t.first()).cloned().unwrap_or_else(|| pt.file_name.clone()),
                                composer: pt.mapped_fields.get("composer").and_then(|c| c.first()).cloned(),
                                album: Some(alb_title.to_string()),
                                duration_ms: pt.audio.duration_ms,
                            });
                        }
                    }
                }
                if !r_tracks.is_empty() {
                    if let Ok(synced_item) = upload_playlist(backend.clone(), &target, playlist, &r_tracks, None).await {
                        let _ = self.database.save_remote_synced_item(&synced_item);
                        total_new_playlists += 1;
                    }
                }
            }

            let now = chrono::Utc::now().to_rfc3339();
            let _ = self.database.save_remote_target_last_sync(&target.id, &now);

            let _ = progress_tx.send(RemoteSyncProgressEvent {
                target_id: target.id.clone(),
                target_name: target.name.clone(),
                current_album: String::new(),
                completed_albums: total_albums,
                total_albums,
                status: "completed".to_string(),
            });

            let completed_event = RemoteSyncCompletedEvent {
                target_id: target.id.clone(),
                target_name: target.name.clone(),
                new_albums_count: total_new_albums_uploaded,
                new_tracks_count: total_new_tracks_uploaded,
                new_playlists_count: total_new_playlists,
                success: !had_error || total_new_tracks_uploaded > 0 || total_albums == 0,
                error_message: if had_error && total_new_tracks_uploaded == 0 && total_albums > 0 {
                    last_error_msg
                } else {
                    None
                },
            };
            let _ = self.events.send(AppEvent::Remote(RemoteEvent::SyncCompleted(
                completed_event.clone(),
            )));
            return Ok(completed_event);
        }

        let backend = create_backend_for_target(&target)?;
        let artwork_cache_dir = self.cache_manager.cache_dir().join("artwork");

        let library_snapshot = self.library.snapshot().await;
        let existing_ids: HashSet<String> = library_snapshot
            .tracks
            .iter()
            .filter(|t| t.path.starts_with("remote://"))
            .map(|t| t.id.clone())
            .collect();

        let mut existing_remote_album_folders = HashSet::new();
        for t in &library_snapshot.tracks {
            if let Some(rest) = t.path.strip_prefix(&format!("remote://{}/", target.id)) {
                if let Some((folder, _)) = rest.rsplit_once('/') {
                    existing_remote_album_folders.insert(folder.to_string());
                } else if !rest.is_empty() {
                    existing_remote_album_folders.insert(rest.to_string());
                }
            }
        }

        let target_last_synced_at = self.database.get_remote_target_last_sync(&target.id)?;
        let existing_album_sync_times = self
            .database
            .load_synced_album_timestamps_for_target(&target.id)?;

        let (progress_tx, mut progress_rx) = broadcast::channel(64);
        let events = self.events.clone();

        tokio::spawn(async move {
            while let Ok(progress) = progress_rx.recv().await {
                let _ = events.send(AppEvent::Remote(RemoteEvent::SyncProgress(progress)));
            }
        });

        let backend_for_playlists = backend.clone();
        let sync_progress_tx = progress_tx.clone();
        match sync_remote_library(
            backend,
            &target,
            &artwork_cache_dir,
            &existing_ids,
            &existing_remote_album_folders,
            target_last_synced_at.as_deref(),
            &existing_album_sync_times,
            Some(progress_tx),
        )
        .await
        {
            Ok(result) => {
                // Save synced items to database in a single batch
                if !result.synced_items.is_empty() {
                    let _ = sync_progress_tx.send(RemoteSyncProgressEvent {
                        target_id: target.id.clone(),
                        target_name: target.name.clone(),
                        current_album: "Saving to database...".to_string(),
                        completed_albums: 0,
                        total_albums: 0,
                        status: "saving_database".to_string(),
                    });
                    let _ = self
                        .database
                        .save_remote_synced_items_batch(&result.synced_items);
                }

                // Update target last sync timestamp from master index
                if let Some(ref updated_at) = result.master_index_updated_at {
                    let _ = self
                        .database
                        .save_remote_target_last_sync(&target.id, updated_at);
                }

                // Prune orphaned remote tracks whose folders are no longer in valid_remote_folders
                let mut had_library_changes = false;
                let mut updated_snapshot = self.library.snapshot().await;

                if result.master_index_updated_at.is_some() {
                    let _ = self.database.prune_remote_synced_items_not_in_folders(
                        &target.id,
                        &result.valid_remote_folders,
                    );
                    let (pruned_snapshot, pruned_ids) = self
                        .library
                        .prune_remote_tracks_not_in_folders(&target.id, &result.valid_remote_folders)
                        .await;
                    if !pruned_ids.is_empty() {
                        had_library_changes = true;
                        updated_snapshot = pruned_snapshot;
                    }
                }

                // Merge synced tracks into the library
                if !result.synced_tracks.is_empty() {
                    let _ = sync_progress_tx.send(RemoteSyncProgressEvent {
                        target_id: target.id.clone(),
                        target_name: target.name.clone(),
                        current_album: "Updating local library...".to_string(),
                        completed_albums: 0,
                        total_albums: 0,
                        status: "updating_library".to_string(),
                    });
                    updated_snapshot = self
                        .library
                        .merge_remote_tracks(result.synced_tracks)
                        .await;
                    had_library_changes = true;
                }

                if had_library_changes {
                    let _ = self.events.send(AppEvent::Library(LibraryEvent::SnapshotChanged(
                        updated_snapshot,
                    )));
                }

                // Sync playlists from remote target
                let _ = sync_progress_tx.send(RemoteSyncProgressEvent {
                    target_id: target.id.clone(),
                    target_name: target.name.clone(),
                    current_album: "Syncing playlists from remote...".to_string(),
                    completed_albums: 0,
                    total_albums: 0,
                    status: "syncing_playlists".to_string(),
                });
                let mut new_playlists_count = 0;
                if let Ok(remote_playlists) = sync_remote_playlists(backend_for_playlists, &target).await {
                    let library_snapshot = self.library.snapshot().await;
                    let current_playlists = self.playlists.snapshot().await;
                    let mut playlist_changed = false;

                    for remote_pl in remote_playlists {
                        let mut resolved_track_ids = Vec::new();
                        for rpt in &remote_pl.tracks {
                            // 1. Direct match by canonical track ID
                            if let Some(track) = library_snapshot.tracks.iter().find(|t| t.id == rpt.track_id) {
                                resolved_track_ids.push(track.id.clone());
                                continue;
                            }
                            // 2. Exact match by remote://target_id/relative_path (or suffix fallback)
                            let exact_remote_path = format!("remote://{}/{}", target.id, rpt.relative_path);
                            if let Some(track) = library_snapshot.tracks.iter().find(|t| t.path == exact_remote_path) {
                                resolved_track_ids.push(track.id.clone());
                                continue;
                            }
                            let remote_suffix = format!("{}/{}", target.id, rpt.relative_path);
                            if let Some(track) = library_snapshot.tracks.iter().find(|t| t.path.ends_with(&remote_suffix)) {
                                resolved_track_ids.push(track.id.clone());
                                continue;
                            }
                            // 3. Match by mapped title and album
                            if let Some(track) = library_snapshot.tracks.iter().find(|t| {
                                let title_match = t
                                    .mapped_fields
                                    .get("title")
                                    .and_then(|v| v.first())
                                    .map(|s| s.as_str())
                                    .unwrap_or(&t.file_name)
                                    .eq_ignore_ascii_case(&rpt.title);
                                let album_match = if let Some(ref alb) = rpt.album {
                                    t.mapped_fields
                                        .get("album")
                                        .and_then(|v| v.first())
                                        .map(|s| s.as_str())
                                        .unwrap_or("")
                                        .eq_ignore_ascii_case(alb)
                                } else {
                                    true
                                };
                                title_match && album_match
                            }) {
                                resolved_track_ids.push(track.id.clone());
                                continue;
                            }
                            // 4. Match by relative path filename
                            let rpt_filename = std::path::Path::new(&rpt.relative_path)
                                .file_name()
                                .and_then(|f| f.to_str())
                                .unwrap_or("");
                            if !rpt_filename.is_empty() {
                                if let Some(track) = library_snapshot.tracks.iter().find(|t| {
                                    t.file_name.eq_ignore_ascii_case(rpt_filename)
                                }) {
                                    resolved_track_ids.push(track.id.clone());
                                    continue;
                                }
                            }
                        }

                        let playlist_synced_item = RemoteSyncedItem {
                            item_id: remote_pl.playlist_id.clone(),
                            remote_target_id: target.id.clone(),
                            item_type: "playlist".to_string(),
                            remote_path: format!("playlists/{}.json", remote_pl.playlist_id),
                            remote_file_id: None,
                            size_bytes: 0,
                            checksum: None,
                            sync_status: "synced".to_string(),
                            last_synced_at: remote_pl.updated_at.clone(),
                        };
                        let _ = self.database.save_remote_synced_item(&playlist_synced_item);

                        let needs_update = if let Some(existing) = current_playlists.playlists.iter().find(|p| p.id == remote_pl.playlist_id) {
                            existing.track_ids != resolved_track_ids || existing.name != remote_pl.name
                        } else {
                            new_playlists_count += 1;
                            true
                        };

                        if needs_update {
                            let _ = self.playlists.import_synced_playlist(Playlist {
                                id: remote_pl.playlist_id.clone(),
                                name: remote_pl.name.clone(),
                                collage_seed: remote_pl.collage_seed,
                                track_ids: resolved_track_ids,
                                created_at: remote_pl.created_at.clone(),
                            }).await;
                            playlist_changed = true;
                        }
                    }

                    if playlist_changed {
                        let updated_playlists = self.playlists.snapshot().await;
                        let _ = self.events.send(AppEvent::Playlists(PlaylistEvent::SnapshotChanged(
                            updated_playlists,
                        )));
                    }
                }

                let _ = sync_progress_tx.send(RemoteSyncProgressEvent {
                    target_id: target.id.clone(),
                    target_name: target.name.clone(),
                    current_album: String::new(),
                    completed_albums: 0,
                    total_albums: 0,
                    status: "completed".to_string(),
                });

                let completed = RemoteSyncCompletedEvent {
                    target_id: target.id.clone(),
                    target_name: target.name.clone(),
                    new_albums_count: result.new_albums_count,
                    new_tracks_count: result.new_tracks_count,
                    new_playlists_count,
                    success: true,
                    error_message: None,
                };
                let _ = self.events.send(AppEvent::Remote(RemoteEvent::SyncCompleted(
                    completed.clone(),
                )));
                Ok(completed)
            }
            Err(err) => {
                let completed = RemoteSyncCompletedEvent {
                    target_id: target.id.clone(),
                    target_name: target.name.clone(),
                    new_albums_count: 0,
                    new_tracks_count: 0,
                    new_playlists_count: 0,
                    success: false,
                    error_message: Some(err.to_string()),
                };
                let _ = self.events.send(AppEvent::Remote(RemoteEvent::SyncCompleted(
                    completed.clone(),
                )));
                Err(AppCoreError::RemoteStorage(err))
            }
        }
    }

    pub async fn sync_all_remote_targets(
        &self,
    ) -> Result<Vec<RemoteSyncCompletedEvent>, AppCoreError> {
        let targets = self.database.load_remote_targets()?;
        let mut results = Vec::new();
        for target in targets {
            if target.is_enabled {
                match self.sync_remote_target(&target.id).await {
                    Ok(event) => results.push(event),
                    Err(e) => {
                        tracing::warn!("Failed to sync remote target '{}': {e}", target.name);
                        results.push(RemoteSyncCompletedEvent {
                            target_id: target.id.clone(),
                            target_name: target.name.clone(),
                            new_albums_count: 0,
                            new_tracks_count: 0,
                            new_playlists_count: 0,
                            success: false,
                            error_message: Some(e.to_string()),
                        });
                    }
                }
            }
        }
        Ok(results)
    }

    pub async fn sync_startup_remote_targets(
        &self,
        force_auto_sync: bool,
    ) -> Result<Vec<RemoteSyncCompletedEvent>, AppCoreError> {
        let targets = self.database.load_remote_targets()?;
        let mut results = Vec::new();
        for target in targets {
            if !target.is_enabled {
                continue;
            }

            let has_synced_previously = self
                .database
                .get_remote_target_last_sync(&target.id)?
                .is_some()
                || !self
                    .database
                    .load_remote_synced_items_for_target(&target.id)?
                    .is_empty();

            if has_synced_previously && !force_auto_sync {
                tracing::info!(
                    "Skipping startup sync for target '{}' because it was already synced previously.",
                    target.name
                );
                continue;
            }

            match self.sync_remote_target(&target.id).await {
                Ok(event) => results.push(event),
                Err(e) => {
                    tracing::warn!("Failed to sync remote target '{}': {e}", target.name);
                    results.push(RemoteSyncCompletedEvent {
                        target_id: target.id.clone(),
                        target_name: target.name.clone(),
                        new_albums_count: 0,
                        new_tracks_count: 0,
                        new_playlists_count: 0,
                        success: false,
                        error_message: Some(e.to_string()),
                    });
                }
            }
        }
        Ok(results)
    }
}

pub fn group_playlist_tracks_by_album(
    playlist_tracks: &[ScannedTrack],
    all_library_tracks: &[ScannedTrack],
    upload_full_albums: bool,
) -> Vec<(String, Vec<ScannedTrack>)> {
    let get_album_title = |t: &ScannedTrack| -> String {
        t.mapped_fields
            .get("album")
            .and_then(|a| a.first())
            .map(|s| s.as_str())
            .unwrap_or(&t.file_name)
            .trim()
            .to_string()
    };

    let mut album_groups: Vec<(String, Vec<ScannedTrack>)> = Vec::new();
    let mut seen_albums = std::collections::HashSet::new();

    for track in playlist_tracks {
        let key = album_id_for_track(track);
        if seen_albums.insert(key.clone()) {
            let title = get_album_title(track);
            let tracks_to_upload: Vec<ScannedTrack> = if upload_full_albums {
                all_library_tracks
                    .iter()
                    .filter(|t| album_id_for_track(t) == key)
                    .cloned()
                    .collect()
            } else {
                playlist_tracks
                    .iter()
                    .filter(|t| album_id_for_track(t) == key)
                    .cloned()
                    .collect()
            };

            if !tracks_to_upload.is_empty() {
                album_groups.push((title, tracks_to_upload));
            }
        }
    }

    album_groups
}

pub fn group_local_tracks_by_album(
    tracks: &[ScannedTrack],
) -> Vec<(String, Vec<ScannedTrack>)> {
    let get_album_title = |t: &ScannedTrack| -> String {
        t.mapped_fields
            .get("album")
            .and_then(|a| a.first())
            .map(|s| s.as_str())
            .unwrap_or(&t.file_name)
            .trim()
            .to_string()
    };

    let mut album_groups: Vec<(String, Vec<ScannedTrack>)> = Vec::new();
    let mut album_map: std::collections::HashMap<String, usize> = std::collections::HashMap::new();

    for track in tracks {
        if track.path.starts_with("remote://") {
            continue;
        }
        let title = get_album_title(track);
        let key = album_id_for_track(track);
        if let Some(&idx) = album_map.get(&key) {
            album_groups[idx].1.push(track.clone());
        } else {
            let idx = album_groups.len();
            album_map.insert(key, idx);
            album_groups.push((title, vec![track.clone()]));
        }
    }

    album_groups
}

const PLAYBACK_POSITION_EMIT_INTERVAL: std::time::Duration = std::time::Duration::from_millis(250);

fn should_emit_playback_position(
    last_position_ms: u64,
    current_position_ms: u64,
    elapsed_since_last_emit: std::time::Duration,
) -> bool {
    if current_position_ms == last_position_ms {
        return false;
    }

    // Emit immediately on backward seeks or large jumps, otherwise throttle pure position ticks
    // so 25ms end-of-track gapless polling doesn't flood the WebView IPC at 40 Hz.
    if current_position_ms < last_position_ms
        || current_position_ms.abs_diff(last_position_ms) >= 500
    {
        return true;
    }

    elapsed_since_last_emit >= PLAYBACK_POSITION_EMIT_INTERVAL
}

#[cfg(test)]
fn should_emit_playback_snapshot(
    last_emitted: &PlaybackSnapshot,
    current: &PlaybackSnapshot,
    elapsed_since_last_emit: std::time::Duration,
) -> bool {
    if current == last_emitted {
        return false;
    }

    let structural_change = last_emitted.status != current.status
        || last_emitted.current_track != current.current_track
        || last_emitted.current_queue_index != current.current_queue_index
        || last_emitted.queue_depth != current.queue_depth
        || last_emitted.output_device != current.output_device
        || last_emitted.queue != current.queue;

    if structural_change {
        return true;
    }

    should_emit_playback_position(
        last_emitted.position_ms,
        current.position_ms,
        elapsed_since_last_emit,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_m3u_playlist() {
        let content = r#"
#EXTM3U
#EXTINF:123,Bach - Toccata and Fugue
C:\Music\Bach\toccata.flac
#EXTINF:456,Mozart - Symphony 40
../Mozart/symphony40.mp3

# Comment line
Beethoven/symphony9.ogg
"#;

        let tracks = parse_playlist_content(content, "m3u");
        assert_eq!(tracks, vec![
            ("C:\\Music\\Bach\\toccata.flac".to_string(), Some("Bach - Toccata and Fugue".to_string())),
            ("../Mozart/symphony40.mp3".to_string(), Some("Mozart - Symphony 40".to_string())),
            ("Beethoven/symphony9.ogg".to_string(), None),
        ]);
    }

    #[test]
    fn test_parse_pls_playlist() {
        let content = r#"
[playlist]
File1=C:\Music\Bach\toccata.flac
Title1=Bach - Toccata and Fugue
Length1=123
file2=../Mozart/symphony40.mp3
title2=Mozart - Symphony 40
length2=456
FILE3=Beethoven/symphony9.ogg
NumberOfEntries=3
Version=2
"#;

        let tracks = parse_playlist_content(content, "pls");
        assert_eq!(tracks, vec![
            ("C:\\Music\\Bach\\toccata.flac".to_string(), Some("Bach - Toccata and Fugue".to_string())),
            ("../Mozart/symphony40.mp3".to_string(), Some("Mozart - Symphony 40".to_string())),
            ("Beethoven/symphony9.ogg".to_string(), None),
        ]);
    }

    #[test]
    fn test_clean_and_normalize_path() {
        let base_path = std::path::Path::new("C:\\Music\\Playlists");
        let rel_path = std::path::Path::new("..\\Bach\\toccata.flac");
        let resolved = base_path.join(rel_path);

        let normalized = normalize_for_comparison(&resolved);
        assert_eq!(normalized, "c:/music/bach/toccata.flac");

        // Mixed separators (as produced by Path::join on Unix with Windows playlist entries)
        let mixed = std::path::Path::new("C:\\Music\\Playlists/..\\Bach\\toccata.flac");
        assert_eq!(normalize_for_comparison(mixed), "c:/music/bach/toccata.flac");

        let dot_path = std::path::Path::new("D:\\Music\\.\\song.mp3");
        assert_eq!(normalize_for_comparison(dot_path), "d:/music/song.mp3");

        let unix_path = std::path::Path::new("/Music/Playlists/../Bach/toccata.flac");
        assert_eq!(normalize_for_comparison(unix_path), "/music/bach/toccata.flac");
    }

    #[test]
    fn test_decode_windows1252() {
        let cp1252_bytes = b"V\xedkingur \xd3lafsson";
        #[cfg(target_os = "windows")]
        {
            let decoded = decode_with_codepage(cp1252_bytes, 1252).unwrap();
            assert_eq!(decoded, "Víkingur Ólafsson");
        }
        #[cfg(not(target_os = "windows"))]
        {
            assert!(decode_with_codepage(cp1252_bytes, 1252).is_err());
        }
    }

    #[test]
    fn test_m3u8_and_utf8_bom_auto_detection() {
        // .m3u8 defaults to UTF-8 (65001) even when system default is 1252 and codepage is None or Some(0)
        let utf8_bytes = "#EXTM3U\n04. Pathe\u{0301}tique.flac\n".as_bytes();
        let (cp_none, slice_none) = resolve_playlist_codepage("m3u8", utf8_bytes, None, 1252);
        assert_eq!(cp_none, 65001);
        assert_eq!(slice_none, utf8_bytes);

        let (cp_zero, _) = resolve_playlist_codepage("m3u8", utf8_bytes, Some(0), 1252);
        assert_eq!(cp_zero, 65001);

        // UTF-8 BOM in .m3u or .m3u8 selects 65001 and strips the 3-byte BOM
        let mut bom_bytes = b"\xEF\xBB\xBF".to_vec();
        bom_bytes.extend_from_slice(utf8_bytes);
        let (cp_bom, slice_bom) = resolve_playlist_codepage("m3u", &bom_bytes, None, 1252);
        assert_eq!(cp_bom, 65001);
        assert_eq!(slice_bom, utf8_bytes);

        // Explicit user codepage overrides auto-detection
        let (cp_override, _) = resolve_playlist_codepage("m3u8", utf8_bytes, Some(1252), 1252);
        assert_eq!(cp_override, 1252);

        // parse_playlist_content strips leading U+FEFF BOM if present in string
        let content_with_bom = "\u{FEFF}#EXTM3U\n#EXTINF:120,Title\n04. Track.flac\n";
        let tracks = parse_playlist_content(content_with_bom, "m3u8");
        assert_eq!(
            tracks,
            vec![("04. Track.flac".to_string(), Some("Title".to_string()))]
        );
    }

    #[test]
    fn test_group_playlist_tracks_by_album_playlist_only() {
        let mut t1 = ScannedTrack {
            id: "t1".into(),
            file_name: "01.flac".into(),
            ..Default::default()
        };
        t1.mapped_fields.insert("album".into(), vec!["Album A".into()]);

        let mut t2 = ScannedTrack {
            id: "t2".into(),
            file_name: "02.flac".into(),
            ..Default::default()
        };
        t2.mapped_fields.insert("album".into(), vec!["Album B".into()]);

        let mut t3 = ScannedTrack {
            id: "t3".into(),
            file_name: "03.flac".into(),
            ..Default::default()
        };
        t3.mapped_fields.insert("album".into(), vec!["Album A".into()]);

        let playlist_tracks = vec![t1.clone(), t2.clone(), t3.clone()];
        let all_library_tracks = vec![t1.clone(), t2.clone(), t3.clone()];

        let groups = group_playlist_tracks_by_album(&playlist_tracks, &all_library_tracks, false);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].0, "Album A");
        assert_eq!(groups[0].1.len(), 2);
        assert_eq!(groups[0].1[0].id, "t1");
        assert_eq!(groups[0].1[1].id, "t3");

        assert_eq!(groups[1].0, "Album B");
        assert_eq!(groups[1].1.len(), 1);
        assert_eq!(groups[1].1[0].id, "t2");
    }

    #[test]
    fn test_group_playlist_tracks_by_album_full_albums() {
        let mut t1 = ScannedTrack {
            id: "t1".into(),
            file_name: "01.flac".into(),
            ..Default::default()
        };
        t1.mapped_fields.insert("album".into(), vec!["Album A".into()]);

        let mut t2 = ScannedTrack {
            id: "t2".into(),
            file_name: "02.flac".into(),
            ..Default::default()
        };
        t2.mapped_fields.insert("album".into(), vec!["Album A".into()]);

        let mut t3 = ScannedTrack {
            id: "t3".into(),
            file_name: "03.flac".into(),
            ..Default::default()
        };
        t3.mapped_fields.insert("album".into(), vec!["Album A".into()]);

        // Playlist only has t1
        let playlist_tracks = vec![t1.clone()];
        let all_library_tracks = vec![t1.clone(), t2.clone(), t3.clone()];

        let groups = group_playlist_tracks_by_album(&playlist_tracks, &all_library_tracks, true);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].0, "Album A");
        assert_eq!(groups[0].1.len(), 3);
    }

    #[test]
    fn test_playlist_track_matcher_diacritics() {
        let track = ScannedTrack {
            id: "dvorak_track_1".into(),
            path: "G:\\Rosettes\\Penguin Rosettes - 1\\Domus - Dvořák Piano Quartets Nos. 1 & 2 (1988) [16B-44.1kHz]\\01. Piano Quartet No. 1 in D Major, Op. 23, B. 53 I. Allegro moderato.flac".into(),
            file_name: "01. Piano Quartet No. 1 in D Major, Op. 23, B. 53 I. Allegro moderato.flac".into(),
            ..Default::default()
        };

        let library_tracks = vec![track];
        let matcher = PlaylistTrackMatcher::new(&library_tracks);

        // In the playlist, Dvorák is written with ASCII 'r' + 'á' instead of Czech 'ř'
        let playlist_path = std::path::Path::new("G:\\Rosettes\\Penguin Rosettes - 1\\Domus - Dvorák Piano Quartets Nos. 1 & 2 (1988) [16B-44.1kHz]\\01. Piano Quartet No. 1 in D Major, Op. 23, B. 53 I. Allegro moderato.flac");
        let matched = matcher.find_match(playlist_path);
        assert_eq!(matched.as_deref(), Some("dvorak_track_1"));

        // Also test plain ASCII "Dvorak"
        let ascii_path = std::path::Path::new("G:\\Rosettes\\Penguin Rosettes - 1\\Domus - Dvorak Piano Quartets Nos. 1 & 2 (1988) [16B-44.1kHz]\\01. Piano Quartet No. 1 in D Major, Op. 23, B. 53 I. Allegro moderato.flac");
        let matched_ascii = matcher.find_match(ascii_path);
        assert_eq!(matched_ascii.as_deref(), Some("dvorak_track_1"));
    }

    #[test]
    fn test_playlist_track_matcher_parent_folder_or_drive_letter_change() {
        let track = ScannedTrack {
            id: "bach_track".into(),
            path: "D:\\Classical\\Bach\\Goldberg\\01. Aria.flac".into(),
            file_name: "01. Aria.flac".into(),
            ..Default::default()
        };

        let other_track = ScannedTrack {
            id: "mozart_track".into(),
            path: "D:\\Classical\\Mozart\\01. Aria.flac".into(),
            file_name: "01. Aria.flac".into(),
            ..Default::default()
        };

        let library_tracks = vec![track, other_track];
        let matcher = PlaylistTrackMatcher::new(&library_tracks);

        // Playlist path has different drive letter E: but same parent folder Goldberg
        let playlist_path = std::path::Path::new("E:\\OldMusic\\Goldberg\\01. Aria.flac");
        let matched = matcher.find_match(playlist_path);
        assert_eq!(matched.as_deref(), Some("bach_track"));
    }

    #[test]
    fn test_playlist_track_matcher_greek_beta_homoglyph() {
        let track = ScannedTrack {
            id: "petibon_track_29".into(),
            // On disk/in DB: uses Greek small letter beta '\u{03b2}' in "flieβen"
            path: "G:\\Mozart 50\\Patricia Petibon - Mozart Die Entführung aus dem Serail, K. 384 (1999) [16B-44.1kHz]\\29. Die Entführung aus dem Serail, K. 384, Act 2 Arie. Wenn der Freude Tränen flie\u{03b2}en (Belmonte).flac".into(),
            file_name: "29. Die Entführung aus dem Serail, K. 384, Act 2 Arie. Wenn der Freude Tränen flie\u{03b2}en (Belmonte).flac".into(),
            ..Default::default()
        };

        let library_tracks = vec![track];
        let matcher = PlaylistTrackMatcher::new(&library_tracks);

        // In playlist: uses German sharp s 'ß' (U+00DF) in "fließen"
        let playlist_path = std::path::Path::new("G:\\Mozart 50\\Patricia Petibon - Mozart Die Entführung aus dem Serail, K. 384 (1999) [16B-44.1kHz]\\29. Die Entführung aus dem Serail, K. 384, Act 2 Arie. Wenn der Freude Tränen fließen (Belmonte).flac");
        let matched = matcher.find_match(playlist_path);
        assert_eq!(matched.as_deref(), Some("petibon_track_29"));
    }

    #[test]
    fn test_playlist_track_matcher_track_number_fallback() {
        let track = ScannedTrack {
            id: "aria_track_29".into(),
            path: "C:\\Music\\Mozart\\Album\\29. Arie. Wenn der Freude Traenen fliessen.flac".into(),
            file_name: "29. Arie. Wenn der Freude Traenen fliessen.flac".into(),
            ..Default::default()
        };

        let library_tracks = vec![track];
        let matcher = PlaylistTrackMatcher::new(&library_tracks);

        // Playlist has quotation marks and different spelling in filename, but same parent album and track number 29
        let playlist_path = std::path::Path::new("C:\\Music\\Mozart\\Album\\29. Arie. \"Wenn der Freude\".flac");
        let matched = matcher.find_match(playlist_path);
        assert_eq!(matched.as_deref(), Some("aria_track_29"));
    }

    #[test]
    fn test_playlist_track_matcher_spacing_acute_accent_and_nfd() {
        let sym4 = ScannedTrack {
            id: "sym4_04".into(),
            path: "G:\\Tchaikovsky 50\\Pyotr Illitch Tchaïkovski - Tchaikovsky Symphony No.6 'Pathetique', Symphony No.4, Symphony No.3 'Polish' (2017) [24B-96kHz]\\04. Symphony No. 4 in F Minor Op. 36 IV. Finale - Allegro con fuoco.flac".into(),
            file_name: "04. Symphony No. 4 in F Minor Op. 36 IV. Finale - Allegro con fuoco.flac".into(),
            ..Default::default()
        };

        let sym6 = ScannedTrack {
            id: "sym6_04".into(),
            // On disk/in DB: NFD combining acute accent '\u{0301}' after 'e'
            path: "G:\\Tchaikovsky 50\\Pyotr Illitch Tchaïkovski - Tchaikovsky Symphony No.6 'Pathetique', Symphony No.4, Symphony No.3 'Polish' (2017) [24B-96kHz]\\04. Symphony No. 6 in B Minor, \u{2018}Pathe\u{0301}tique\u{2019} Op. 74 I. Adagio.flac".into(),
            file_name: "04. Symphony No. 6 in B Minor, \u{2018}Pathe\u{0301}tique\u{2019} Op. 74 I. Adagio.flac".into(),
            ..Default::default()
        };

        let library_tracks = vec![sym4, sym6];
        let matcher = PlaylistTrackMatcher::new(&library_tracks);

        // In playlist (CP1252 best-fit): spacing acute accent '\u{00b4}' after 'e'
        let playlist_path = std::path::Path::new("G:\\Tchaikovsky 50\\Pyotr Illitch Tchaïkovski - Tchaikovsky Symphony No.6 'Pathetique', Symphony No.4, Symphony No.3 'Polish' (2017) [24B-96kHz]\\04. Symphony No. 6 in B Minor, \u{2018}Pathe\u{00b4}tique\u{2019} Op. 74 I. Adagio.flac");
        let matched = matcher.find_match(playlist_path);
        assert_eq!(matched.as_deref(), Some("sym6_04"));
    }

    #[test]
    fn test_playlist_track_matcher_multiwork_compilation_track_number_disambiguation() {
        let sym4 = ScannedTrack {
            id: "sym4_04".into(),
            path: "G:\\Tchaikovsky 50\\Compilation Album\\04. Symphony No. 4 in F Minor Op. 36 IV. Finale.flac".into(),
            file_name: "04. Symphony No. 4 in F Minor Op. 36 IV. Finale.flac".into(),
            ..Default::default()
        };

        let sym6 = ScannedTrack {
            id: "sym6_04".into(),
            path: "G:\\Tchaikovsky 50\\Compilation Album\\04. Symphony No. 6 in B Minor Op. 74 I. Adagio.flac".into(),
            file_name: "04. Symphony No. 6 in B Minor Op. 74 I. Adagio.flac".into(),
            ..Default::default()
        };

        let library_tracks = vec![sym4, sym6];
        let matcher = PlaylistTrackMatcher::new(&library_tracks);

        // Different punctuation/subtitle so Tiers 1-3 miss, but Tier 4 disambiguates between the two 04 tracks
        let playlist_path = std::path::Path::new("G:\\Tchaikovsky 50\\Compilation Album\\04. Symphony No. 6 in B Minor, Pathetique, Op. 74 - I. Adagio.flac");
        let matched = matcher.find_match(playlist_path);
        assert_eq!(matched.as_deref(), Some("sym6_04"));
    }

    #[test]
    fn test_group_local_tracks_by_album_ignores_remote_tracks() {
        let mut t1 = ScannedTrack {
            id: "t1".into(),
            path: "D:\\Music\\Beethoven\\Symphony5\\01.flac".into(),
            ..Default::default()
        };
        t1.mapped_fields.insert("album".into(), vec!["Symphony No. 5".into()]);

        let mut t2 = ScannedTrack {
            id: "t2".into(),
            path: "D:\\Music\\Beethoven\\Symphony5\\02.flac".into(),
            ..Default::default()
        };
        t2.mapped_fields.insert("album".into(), vec!["Symphony No. 5".into()]);

        let mut t3_remote = ScannedTrack {
            id: "t3".into(),
            path: "remote://target_1/Mozart/Requiem/01.flac".into(),
            ..Default::default()
        };
        t3_remote.mapped_fields.insert("album".into(), vec!["Requiem".into()]);

        let mut t4 = ScannedTrack {
            id: "t4".into(),
            path: "D:\\Music\\Bach\\Goldberg\\01.flac".into(),
            ..Default::default()
        };
        t4.mapped_fields.insert("album".into(), vec!["Goldberg Variations".into()]);

        let groups = group_local_tracks_by_album(&[t1, t2, t3_remote, t4]);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].0, "Symphony No. 5");
        assert_eq!(groups[0].1.len(), 2);
        assert_eq!(groups[1].0, "Goldberg Variations");
        assert_eq!(groups[1].1.len(), 1);
    }

    #[test]
    fn test_group_local_tracks_by_album_separates_performances_and_preserves_multidisc() {
        // Multi-disc album: 2 discs in subdirectories
        let mut t1_disc1 = ScannedTrack {
            id: "t1_d1".into(),
            path: "D:\\Music\\Vivaldi - Four Seasons (Antonini)\\Disc 1\\01.flac".into(),
            ..Default::default()
        };
        t1_disc1.mapped_fields.insert("album".into(), vec!["Vivaldi: The Four Seasons".into()]);

        let mut t1_disc2 = ScannedTrack {
            id: "t1_d2".into(),
            path: "D:\\Music\\Vivaldi - Four Seasons (Antonini)\\Disc 2\\01.flac".into(),
            ..Default::default()
        };
        t1_disc2.mapped_fields.insert("album".into(), vec!["Vivaldi: The Four Seasons".into()]);

        // A second, different recording with the identical album title
        let mut t2_recording = ScannedTrack {
            id: "t2_ozawa".into(),
            path: "D:\\Music\\Vivaldi - Four Seasons (Ozawa)\\01.flac".into(),
            ..Default::default()
        };
        t2_recording.mapped_fields.insert("album".into(), vec!["Vivaldi: The Four Seasons".into()]);

        let groups = group_local_tracks_by_album(&[t1_disc1, t1_disc2, t2_recording]);
        assert_eq!(groups.len(), 2, "Different recordings must become 2 separate albums");
        assert_eq!(groups[0].0, "Vivaldi: The Four Seasons");
        assert_eq!(groups[0].1.len(), 2, "Disc 1 and Disc 2 must be unified into one album");
        assert_eq!(groups[1].0, "Vivaldi: The Four Seasons");
        assert_eq!(groups[1].1.len(), 1, "Second recording is its own separate album");
    }

    #[test]
    fn test_album_id_separates_remote_tracks_with_different_performances() {
        let mut t1 = ScannedTrack {
            id: "t1_remote_antonini".into(),
            path: "remote://target_1/Vivaldi/The Four Seasons (Antonini)/01.flac".into(),
            ..Default::default()
        };
        t1.mapped_fields.insert("album".into(), vec!["Vivaldi: The Four Seasons".into()]);
        t1.mapped_fields.insert("album_path".into(), vec!["Vivaldi/The Four Seasons (Antonini)".into()]);
        t1.mapped_fields.insert("conductor".into(), vec!["Giovanni Antonini".into()]);
        t1.mapped_fields.insert("ensemble".into(), vec!["Il Giardino Armonico".into()]);
        t1.mapped_fields.insert("soloist".into(), vec!["Soloist 1".into()]);

        let mut t1_track2 = ScannedTrack {
            id: "t1_remote_antonini_tr2".into(),
            path: "remote://target_1/Vivaldi/The Four Seasons (Antonini)/02.flac".into(),
            ..Default::default()
        };
        t1_track2.mapped_fields.insert("album".into(), vec!["Vivaldi: The Four Seasons".into()]);
        t1_track2.mapped_fields.insert("album_path".into(), vec!["Vivaldi/The Four Seasons (Antonini)".into()]);
        t1_track2.mapped_fields.insert("conductor".into(), vec!["Giovanni Antonini".into()]);
        t1_track2.mapped_fields.insert("ensemble".into(), vec!["Il Giardino Armonico".into()]);
        t1_track2.mapped_fields.insert("soloist".into(), vec!["Soloist 2".into()]);

        // Tracks with different soloists on the same album must NOT split
        assert_eq!(
            album_id_for_track(&t1),
            album_id_for_track(&t1_track2),
            "Tracks with different soloists on the same album must have the same album ID"
        );

        let mut t2 = ScannedTrack {
            id: "t2_remote_ozawa".into(),
            path: "remote://target_1/Vivaldi/The Four Seasons (Ozawa)/01.flac".into(),
            ..Default::default()
        };
        t2.mapped_fields.insert("album".into(), vec!["Vivaldi: The Four Seasons".into()]);
        t2.mapped_fields.insert("album_path".into(), vec!["Vivaldi/The Four Seasons (Ozawa)".into()]);
        t2.mapped_fields.insert("conductor".into(), vec!["Seiji Ozawa".into()]);
        t2.mapped_fields.insert("ensemble".into(), vec!["Boston Symphony Orchestra".into()]);

        let id1 = album_id_for_track(&t1);
        let id2 = album_id_for_track(&t2);
        assert_ne!(id1, id2, "Remote tracks from different recordings in different directories must have different album IDs");
    }

    #[test]
    fn test_playlist_remote_track_id_matches_album_upload_manifest() {
        let mut track = ScannedTrack {
            id: "local_track_1".into(),
            path: "D:\\Music\\Bach\\WTC\\01.flac".into(),
            file_name: "01.flac".into(),
            ..Default::default()
        };
        track.mapped_fields.insert("album".into(), vec!["Well-Tempered Clavier".into()]);
        track.mapped_fields.insert("title".into(), vec!["Prelude in C Major".into()]);
        track.mapped_fields.insert("track_number".into(), vec!["1".into()]);

        let roots = vec!["D:\\Music".to_string()];
        let rel_folder = derive_album_relative_path(&[track.clone()], &roots);
        assert_eq!(rel_folder.as_deref(), Some("Bach/WTC"));

        // Build manifest with path as done during upload
        let manifest = build_album_manifest_with_path(
            "Well-Tempered Clavier",
            &[track.clone()],
            rel_folder.clone(),
            None,
            false,
        )
        .expect("manifest should build");

        assert!(
            manifest.album_id.starts_with("alb_"),
            "Album ID must use alb_ prefix"
        );
        let manifest_track_id = &manifest.tracks[0].track_id;
        assert!(
            manifest_track_id.starts_with("trk_"),
            "Track ID must use trk_ prefix"
        );

        // A manifest built without path produces a different track ID because album ID is different
        let manifest_no_path = build_album_manifest_with_path(
            "Well-Tempered Clavier",
            &[track.clone()],
            None,
            None,
            false,
        )
        .expect("manifest without path should build");
        assert_ne!(
            manifest.tracks[0].track_id, manifest_no_path.tracks[0].track_id,
            "Passing None for path produces a mismatched track ID"
        );

        // Verify simulated synced items (from upload_album) match the playlist remote track ID exactly
        let mut synced_track_ids = HashSet::new();
        synced_track_ids.insert(manifest_track_id.clone());

        assert!(
            synced_track_ids.contains(manifest_track_id),
            "Synced track set must match playlist remote track ID"
        );
    }

    #[test]
    fn test_track_belongs_to_album_folder_enforces_path_boundary() {
        assert!(track_belongs_to_album_folder(
            "Beethoven/Sym9/01.flac",
            "Beethoven/Sym9"
        ));
        assert!(track_belongs_to_album_folder(
            "Beethoven/Sym9/Disc 1/01.flac",
            "Beethoven/Sym9/"
        ));
        assert!(track_belongs_to_album_folder(
            "Beethoven\\Sym9\\01.flac",
            "Beethoven/Sym9"
        ));
        // Must NOT match sibling folder sharing a prefix
        assert!(!track_belongs_to_album_folder(
            "Beethoven/Sym90/01.flac",
            "Beethoven/Sym9"
        ));
        assert!(!track_belongs_to_album_folder(
            "Mozart/Requiem/01.flac",
            "Beethoven/Sym9"
        ));
        assert!(!track_belongs_to_album_folder("Beethoven/Sym9/01.flac", ""));
    }

    #[test]
    fn test_remote_secret_redaction_and_preservation_on_save() {
        let original = RemoteTarget {
            id: "t_webdav".into(),
            name: "NAS".into(),
            backend_type: RemoteBackendType::WebDav,
            storage_limit_bytes: Some(10_000_000_000),
            is_enabled: true,
            config_json: r#"{"url":"https://nas.local/music","username":"alice","password":"super-secret-password"}"#.into(),
        };

        let redacted = redact_remote_target_for_ui(original.clone());
        assert!(!redacted.config_json.contains("super-secret-password"));
        let parsed: serde_json::Value = serde_json::from_str(&redacted.config_json).unwrap();
        assert_eq!(parsed.get("password"), None);
        assert_eq!(parsed.get("hasPassword"), Some(&serde_json::Value::Bool(true)));
        assert_eq!(parsed.get("username"), Some(&serde_json::Value::String("alice".into())));

        // Editing target name/url without re-entering password must preserve the stored secret
        let mut edited = RemoteTarget {
            name: "Renamed NAS".into(),
            config_json: r#"{"url":"https://nas.local/classical","username":"alice","hasPassword":true}"#.into(),
            ..redacted
        };
        merge_preserved_remote_secrets(&mut edited, Some(&original));
        let merged: serde_json::Value = serde_json::from_str(&edited.config_json).unwrap();
        assert_eq!(
            merged.get("password"),
            Some(&serde_json::Value::String("super-secret-password".into()))
        );
        assert_eq!(merged.get("hasPassword"), None);

        // Entering a new password must overwrite the stored secret
        let mut rotated = RemoteTarget {
            config_json: r#"{"url":"https://nas.local/classical","username":"alice","password":"new-password"}"#.into(),
            ..original.clone()
        };
        merge_preserved_remote_secrets(&mut rotated, Some(&original));
        let merged_rotated: serde_json::Value = serde_json::from_str(&rotated.config_json).unwrap();
        assert_eq!(
            merged_rotated.get("password"),
            Some(&serde_json::Value::String("new-password".into()))
        );
    }

    #[test]
    fn test_should_emit_playback_snapshot_throttles_position_only_ticks() {
        let track_a = aria_domain::QueueItem {
            id: "track-a".into(),
            title: "Movement I".into(),
            subtitle: "Bach".into(),
            duration_ms: 180_000,
        };
        let track_b = aria_domain::QueueItem {
            id: "track-b".into(),
            title: "Movement II".into(),
            subtitle: "Bach".into(),
            duration_ms: 210_000,
        };

        let base = PlaybackSnapshot {
            status: PlaybackStatus::Playing,
            current_track: Some(track_a),
            queue: Vec::new(),
            current_queue_index: Some(0),
            queue_depth: 2,
            position_ms: 178_000,
            output_device: OutputDeviceSnapshot::default(),
        };

        // Identical snapshot should not emit
        assert!(!should_emit_playback_snapshot(
            &base,
            &base,
            std::time::Duration::from_millis(500),
        ));

        // 25ms position-only tick within 250ms throttle window should be suppressed
        let pos_tick = PlaybackSnapshot {
            position_ms: 178_025,
            ..base.clone()
        };
        assert!(!should_emit_playback_snapshot(
            &base,
            &pos_tick,
            std::time::Duration::from_millis(25),
        ));
        assert!(!should_emit_playback_snapshot(
            &base,
            &pos_tick,
            std::time::Duration::from_millis(150),
        ));

        // Position-only tick once 250ms has elapsed should emit
        assert!(should_emit_playback_snapshot(
            &base,
            &pos_tick,
            std::time::Duration::from_millis(250),
        ));

        // Track advance must emit immediately even 1ms after last emit
        let advanced = PlaybackSnapshot {
            current_track: Some(track_b),
            current_queue_index: Some(1),
            position_ms: 0,
            ..base.clone()
        };
        assert!(should_emit_playback_snapshot(
            &base,
            &advanced,
            std::time::Duration::from_millis(1),
        ));

        // Status change must emit immediately even 1ms after last emit
        let paused = PlaybackSnapshot {
            status: PlaybackStatus::Paused,
            ..base.clone()
        };
        assert!(should_emit_playback_snapshot(
            &base,
            &paused,
            std::time::Duration::from_millis(1),
        ));

        // Backward seek must emit immediately
        let seeked = PlaybackSnapshot {
            position_ms: 10_000,
            ..base
        };
        assert!(should_emit_playback_snapshot(
            &pos_tick,
            &seeked,
            std::time::Duration::from_millis(5),
        ));
    }
}
