//! Local library scanning, raw-tag extraction, per-format database field
//! mapping, composer-aware catalog parsing, in-place tag editing, artwork
//! caching, and portable remote manifest builders.

mod error;
pub mod manifest;
pub mod portable_index;
mod service;

pub use error::LibraryError;
pub use portable_index::{
    export_portable_index, export_portable_playlists, is_valid_portable_art_file_name,
    map_portable_track_fields, parse_portable_index_bytes, parse_portable_playlists_bytes,
    probe_portable_index, read_portable_playlists, resolve_portable_playlists_for_root,
    validate_portable_relative_path, PortableIndexExportResult,
};
pub use service::{album_art_cache_root, LibraryService};
