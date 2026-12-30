//! Shared domain DTOs, default per-format field-mapping profiles, classical
//! catalog rules, and structured diagnostic logging primitives shared across
//! Aria's Rust crates and serialized to the TypeScript frontend.

pub mod ai_library;
pub mod android_paths;
pub mod context;
pub mod events;
pub mod library;
pub mod logging;
pub mod playback;
pub mod playlist;
pub mod remote;
pub mod settings;
pub mod tonality;
pub mod visualizer;

pub use ai_library::{
    AiLibraryRequest, AiLibraryResponse, AiLibraryTaskMode, AiLibraryTrackPick,
};
pub use android_paths::{android_cache_dir, android_files_dir, set_android_app_dirs};
pub use context::{
    ContextArticleSection, ContextEntityKind, ContextExternalLink, ContextFact,
    ContextLookupRequest, ContextNotesResponse, ContextSourceMode,
};
pub use events::{
    AppEvent, CachePrefetchEvent, GoogleAuthCompletedEvent, LibraryEvent, PlaybackEvent,
    PlaybackPositionUpdate, PlaylistEvent, RemoteEvent, RemoteSyncCompletedEvent,
    RemoteSyncProgressEvent, UploadCompletedEvent, UploadFailedItem, UploadProgressEvent,
};
pub use logging::{
    init_diagnostic_logger, log_diagnostic, DiagnosticLogEntry, DiagnosticLogLevel,
    DiagnosticLogger, DiagnosticSubsystem, LoggingSettings,
};
pub use remote::{
    AlbumManifest, ManifestTrack, MasterAlbumSummary, MasterLibraryIndex, MasterPlaylistIndex,
    RemoteBackendType, RemotePlaylistManifest, RemotePlaylistSummary, RemotePlaylistTrack,
    RemoteSourceLocation, RemoteSyncedItem, RemoteTarget, CURRENT_MANIFEST_VERSION,
};
pub use library::{
    canonical_field_mapping_format, default_catalog_rules, default_field_mappings,
    AudioPropertiesSnapshot, CatalogRule, FieldExportRequest, FolderImportResult,
    LibraryFieldMapping, LibraryRoot, LibraryRootMode, LibraryRootUpdate, LibrarySnapshot,
    LibraryTracksDelta, PortableIndexProbe, PortableLibraryIndex, PortablePlaylistEntry,
    PortablePlaylistTrackEntry, PortablePlaylistsIndex, PortableTrackEntry, ScanProgress,
    ScannedTrack, TagInventoryEntry, TrackTagEditRequest, TrackTagEditUpdate,
    PORTABLE_INDEX_ART_DIR, PORTABLE_INDEX_DIR, PORTABLE_INDEX_FILE_GZ, PORTABLE_INDEX_FILE_JSON,
    PORTABLE_INDEX_VERSION, PORTABLE_PLAYLISTS_FILE_GZ, PORTABLE_PLAYLISTS_FILE_JSON,
};
pub use playback::{
    OutputDeviceSnapshot, PlayTrackRequest, PlaybackSessionSnapshot, PlaybackSnapshot,
    PlaybackStatus, QueueItem,
};
pub use playlist::{Playlist, PlaylistImportPreview, PlaylistSnapshot, PreviewTrack};
pub use settings::{
    default_album_track_table_settings, default_playlist_track_table_settings,
    default_track_table_settings, AiAnalysisDepth, AiCacheStats, AiCliProvider, AiModelOption,
    AiNotesMode, AiNotesProvider, AiNotesSettings, AiNotesSettingsUpdate, AiNotesTransport,
    AiNotesTrigger, CatalogExportResult, CatalogExportSettings, PlaybackPreferences,
    SettingsSnapshot, ThemePreference, TrackSortCriterion, TrackSortDirection, TrackTableSettings,
};
pub use tonality::{
    TonalityAnalysisMode, TonalityAnalysisStatus, TonalityCategory, TonalityChordEvent,
    TonalityEffectiveTier, TonalityKey, TonalityMetadataHint, TonalityMode, TonalitySegment,
    TonalitySnapshot,
};
pub use visualizer::{
    TrackWaveformSnapshot, VisualizerFrame, TRACK_WAVEFORM_BUCKETS, VISUALIZER_CHROMA_BINS,
    VISUALIZER_PITCH_BINS, VISUALIZER_SOUNDSTAGE_POINTS,
};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppBootstrap {
    pub library: LibrarySnapshot,
    pub playback: PlaybackSnapshot,
    pub playlists: PlaylistSnapshot,
    pub settings: SettingsSnapshot,
    #[serde(default)]
    pub remote_targets: Vec<RemoteTarget>,
}
