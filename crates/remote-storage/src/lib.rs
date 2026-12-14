//! Remote storage backends (Google Drive, WebDAV, SMB, local filesystem),
//! album/playlist upload and delta-sync pipelines, storage quota accounting,
//! sliding-window audio cache, and playback prefetching.

pub mod backends;
pub mod cache;
pub mod error;
pub mod factory;
pub mod pipeline;
pub mod prefetcher;
pub mod quota;
pub mod traits;
pub mod types;

pub use cache::{RemoteCacheManager, RemoteCacheStatus};
pub use prefetcher::{PlaybackPrefetcher, PrefetchCandidate, PrefetchCommand, PathUpdater};

pub use factory::{
    create_backend_for_target, is_readonly_google_drive_target, FilesystemConfig,
    GoogleDriveStoredConfig,
};
pub use pipeline::{
    compute_local_album_precheck, read_remote_master_index, sync_remote_library,
    sync_remote_playlists, upload_album, upload_playlist, upsert_master_index_summaries,
    LocalAlbumPrecheck, SyncRemoteResult, UploadAlbumResult, UploadOptions,
};

pub use backends::{
    generate_pkce_challenge, generate_pkce_verifier, parse_google_drive_folder_id,
    refresh_access_token, FilesystemBackend, GoogleAuthConfig, GoogleDriveBackend,
    GoogleDriveScope, GoogleTokens, PendingAuthFlow, SmbBackend, SmbConfig, WebDavBackend,
    WebDavConfig, DEFAULT_GOOGLE_CLIENT_ID,
};
pub use error::RemoteStorageError;
pub use quota::{ensure_within_quota, evaluate_quota, QuotaCheckResult};
pub use traits::RemoteStorageBackend;
pub use types::{RemoteFileRef, StorageStatus, StorageUsage, TransferProgress};
