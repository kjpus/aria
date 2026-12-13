//! Local library scanning, raw-tag extraction, per-format database field
//! mapping, composer-aware catalog parsing, in-place tag editing, artwork
//! caching, and portable remote manifest builders.

mod error;
pub mod manifest;
pub mod portable_index;
mod service;

pub use error::LibraryError;
pub use portable_index::{
    export_portable_index, probe_portable_index, PortableIndexExportResult,
};
pub use service::{album_art_cache_root, LibraryService};
