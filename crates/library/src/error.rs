use thiserror::Error;

#[derive(Debug, Error)]
pub enum LibraryError {
    #[error("library root cannot be empty")]
    EmptyRoot,
    #[error("library root already exists")]
    DuplicateRoot,
    #[error("a scan is already running")]
    AlreadyScanning,
    #[error("a track could not be parsed during scanning")]
    ScanFailure,
    #[error("the requested track could not be read from disk")]
    TrackReadFailure,
    #[error("select at least one track to export")]
    EmptyFieldExportSelection,
    #[error("select at least one track to edit")]
    EmptyTrackTagEditSelection,
    #[error("select at least one local track to rescan")]
    EmptyRescanSelection,
    #[error("the selected field could not be exported")]
    InvalidFieldExportField,
    #[error("tag names cannot be empty")]
    InvalidFieldExportTag,
    #[error("one or more tag edits are invalid")]
    InvalidTrackTagEdit,
    #[error("the selected track is no longer in the library: {path}")]
    FieldExportTrackNotFound { path: String },
    #[error("could not write tags for {path}: {message}")]
    FieldExportWriteFailure { path: String, message: String },
    #[error("could not refresh track metadata after writing tags")]
    FieldExportRefreshFailure,
    #[error("could not refresh tags for {path} after writing")]
    FieldExportTrackRefreshFailure { path: String },
    #[error("could not rescan tags for {path}")]
    TrackRescanFailure { path: String },
    #[error("invalid catalog rule for {label}: {message}")]
    InvalidCatalogRule { label: String, message: String },
    #[error("library directory not found in configuration: {path}")]
    RootNotFound { path: String },
    #[error("no portable library index found in {path}")]
    PortableIndexNotFound { path: String },
    #[error("could not read portable library index in {path}: {message}")]
    PortableIndexInvalid { path: String, message: String },
    #[error("could not write portable library index in {path}: {message}")]
    PortableIndexWriteFailure { path: String, message: String },
    #[error("this directory uses a read-only portable index ({path}); edit tags on the source library and refresh the index, or switch the directory to Local Scan")]
    PortableIndexReadOnly { path: String },
    #[error("this folder is not inside any configured library directory ({path}); use 'Add directory' to add it as a new library root")]
    FolderOutsideRoots { path: String },
    #[error("the selected folder does not exist or is not a directory: {path}")]
    InvalidFolderPath { path: String },
    #[error("could not export library catalog to {path}: {message}")]
    CatalogExportWriteFailure { path: String, message: String },
}
