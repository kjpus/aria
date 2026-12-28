//! Local library scanning, raw-tag extraction, per-format database field
//! mapping, composer-aware catalog parsing, in-place tag editing, artwork
//! caching, and portable remote manifest builders.

pub mod catalog_export;
mod error;
pub mod manifest;
pub mod portable_index;
mod service;

pub use catalog_export::{
    build_catalog_projection, build_catalog_projection_with_scope, default_catalog_export_dir,
    export_catalog_to_dir, export_catalog_to_dir_with_scope, extract_composer_surname,
    fold_search_text, format_duration_hms, format_duration_mmss, render_catalog_json,
    render_catalog_markdown, render_compact_ai_catalog, render_playlists_markdown, CatalogAlbum,
    CatalogPlaylist, CatalogPlaylistTrack, CatalogProjection, CatalogSourceScope, CatalogStats,
    CatalogTrack, CompactAiCatalog, ComposerCount, CATALOG_EXPORT_JSON_FILE,
    CATALOG_EXPORT_MD_FILE, CATALOG_EXPORT_PLAYLISTS_MD_FILE, CATALOG_EXPORT_README_FILE,
    CATALOG_EXPORT_SCHEMA_VERSION,
};
pub use error::LibraryError;
pub use portable_index::{
    export_portable_index, export_portable_playlists, is_valid_portable_art_file_name,
    map_portable_track_fields, parse_portable_index_bytes, parse_portable_playlists_bytes,
    probe_portable_index, read_portable_playlists, resolve_portable_playlists_for_root,
    validate_portable_relative_path, PortableIndexExportResult,
};
pub use service::{album_art_cache_root, LibraryService};
