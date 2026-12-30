use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, File},
    io::{BufReader, BufWriter, Cursor, Write},
    path::{Component, Path, PathBuf},
    time::UNIX_EPOCH,
};

use aria_domain::{
    AppEvent, CatalogRule, LibraryEvent, LibraryFieldMapping, Playlist, PortableIndexProbe,
    PortableLibraryIndex, PortablePlaylistEntry, PortablePlaylistTrackEntry,
    PortablePlaylistsIndex, PortableTrackEntry, ScanProgress, ScannedTrack, PORTABLE_INDEX_ART_DIR,
    PORTABLE_INDEX_DIR, PORTABLE_INDEX_FILE_GZ, PORTABLE_INDEX_FILE_JSON, PORTABLE_INDEX_VERSION,
    PORTABLE_PLAYLISTS_FILE_GZ, PORTABLE_PLAYLISTS_FILE_JSON,
};
use chrono::Utc;
use flate2::{read::GzDecoder, write::GzEncoder, Compression};
use sha2::{Digest, Sha256};
use tokio::sync::broadcast;

use crate::{
    service::{canonical_path_dedupe_key, compile_catalog_rules, map_fields, CompiledCatalogRule},
    LibraryError,
};

#[derive(Debug, Clone)]
pub struct PortableIndexExportResult {
    pub generated_at: String,
    pub track_count: u64,
    pub unique_art_count: u64,
}

#[derive(Debug, Clone)]
pub struct PortableIndexImportResult {
    pub generated_at: String,
    pub tracks: Vec<ScannedTrack>,
}

pub fn portable_index_dir(root_path: &Path) -> PathBuf {
    root_path.join(PORTABLE_INDEX_DIR)
}

pub fn portable_index_gz_path(root_path: &Path) -> PathBuf {
    portable_index_dir(root_path).join(PORTABLE_INDEX_FILE_GZ)
}

pub fn portable_index_json_path(root_path: &Path) -> PathBuf {
    portable_index_dir(root_path).join(PORTABLE_INDEX_FILE_JSON)
}

pub fn portable_playlists_gz_path(root_path: &Path) -> PathBuf {
    portable_index_dir(root_path).join(PORTABLE_PLAYLISTS_FILE_GZ)
}

pub fn portable_playlists_json_path(root_path: &Path) -> PathBuf {
    portable_index_dir(root_path).join(PORTABLE_PLAYLISTS_FILE_JSON)
}

pub fn portable_index_art_dir(root_path: &Path) -> PathBuf {
    portable_index_dir(root_path).join(PORTABLE_INDEX_ART_DIR)
}

/// Checks whether a track path lies strictly inside `root_path` on a path-segment boundary,
/// returning its POSIX-style (`/`) relative path if it matches.
pub fn track_relative_to_root(root_path: &str, track_path: &str) -> Option<String> {
    if track_path.starts_with("remote://") {
        return None;
    }

    let root_segments = normalized_path_segments(root_path);
    let track_segments = normalized_path_segments(track_path);
    if root_segments.is_empty() || track_segments.len() <= root_segments.len() {
        return None;
    }

    let prefix_matches = root_segments
        .iter()
        .zip(track_segments.iter())
        .all(|(root_seg, track_seg)| segment_eq(root_seg, track_seg));

    if !prefix_matches {
        return None;
    }

    let relative = track_segments[root_segments.len()..].join("/");
    if relative.is_empty() {
        None
    } else {
        Some(relative)
    }
}

pub fn path_belongs_to_root(root_path: &str, track_path: &str) -> bool {
    track_relative_to_root(root_path, track_path).is_some()
}

/// Probes a directory for `_aria_index/index.json.gz` or `_aria_index/index.json`.
pub fn probe_portable_index(root_path: &Path) -> Result<PortableIndexProbe, LibraryError> {
    let gz_path = portable_index_gz_path(root_path);
    let json_path = portable_index_json_path(root_path);

    let (index_path, file_label) = if gz_path.is_file() {
        (gz_path, PORTABLE_INDEX_FILE_GZ.to_string())
    } else if json_path.is_file() {
        (json_path, PORTABLE_INDEX_FILE_JSON.to_string())
    } else {
        return Ok(PortableIndexProbe::default());
    };

    let index = read_portable_index_file(root_path, &index_path)?;
    Ok(PortableIndexProbe {
        found: true,
        version: Some(index.version),
        generated_at: Some(index.generated_at),
        track_count: index.tracks.len() as u64,
        index_file: Some(file_label),
    })
}

/// Exports tracks belonging to `root_path` into `<root>/_aria_index/index.json.gz`
/// and deduplicated artwork files into `<root>/_aria_index/art/`.
pub fn export_portable_index(
    root_path: &Path,
    tracks: &[ScannedTrack],
) -> Result<PortableIndexExportResult, LibraryError> {
    let root_str = root_path.to_string_lossy().to_string();
    let index_dir = portable_index_dir(root_path);
    let art_dir = portable_index_art_dir(root_path);

    fs::create_dir_all(&art_dir).map_err(|err| LibraryError::PortableIndexWriteFailure {
        path: root_str.clone(),
        message: format!("failed to create {}: {err}", art_dir.display()),
    })?;

    let mut existing_art_files = list_existing_art_files(&art_dir);
    let mut source_art_map: HashMap<String, Option<String>> = HashMap::new();
    let mut referenced_art_files: HashSet<String> = HashSet::new();
    let mut entries: Vec<PortableTrackEntry> = Vec::new();

    for track in tracks {
        let Some(relative_path) = track_relative_to_root(&root_str, &track.path) else {
            continue;
        };

        let art_file = if let Some(ref art_path) = track.album_art_path {
            if let Some(cached) = source_art_map.get(art_path) {
                cached.clone()
            } else {
                let exported =
                    export_art_file(Path::new(art_path), &art_dir, &mut existing_art_files);
                if let Some(ref name) = exported {
                    referenced_art_files.insert(name.clone());
                }
                source_art_map.insert(art_path.clone(), exported.clone());
                exported
            }
        } else {
            None
        };

        let (file_size_bytes, modified_unix_secs) =
            if track.file_size_bytes.is_some() && track.modified_unix_secs.is_some() {
                (track.file_size_bytes, track.modified_unix_secs)
            } else {
                let (disk_size, disk_modified) = read_file_stat(Path::new(&track.path));
                (
                    track.file_size_bytes.or(disk_size),
                    track.modified_unix_secs.or(disk_modified),
                )
            };

        entries.push(PortableTrackEntry {
            relative_path,
            file_name: track.file_name.clone(),
            file_size_bytes,
            modified_unix_secs,
            art_file,
            audio: track.audio.clone(),
            raw_tags: track.raw_tags.clone(),
        });
    }

    entries.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));

    let generated_at = Utc::now().to_rfc3339();
    let track_count = entries.len() as u64;
    let payload = PortableLibraryIndex {
        version: PORTABLE_INDEX_VERSION,
        generated_at: generated_at.clone(),
        tracks: entries,
    };

    let target_gz = portable_index_gz_path(root_path);
    write_gzip_json_atomic(&target_gz, &payload).map_err(|err| {
        LibraryError::PortableIndexWriteFailure {
            path: root_str.clone(),
            message: err,
        }
    })?;

    // Best-effort cleanup of stale unreferenced artwork in _aria_index/art/
    prune_stale_art_files(&art_dir, &existing_art_files, &referenced_art_files);

    // Ensure _aria_index directory stays clean if an older plain index.json is left over
    let legacy_plain = index_dir.join(PORTABLE_INDEX_FILE_JSON);
    if legacy_plain.is_file() {
        let _ = fs::remove_file(&legacy_plain);
    }

    Ok(PortableIndexExportResult {
        generated_at,
        track_count,
        unique_art_count: referenced_art_files.len() as u64,
    })
}

/// Imports a portable index from `<root>/_aria_index/index.json.gz` (or `index.json`),
/// rebasing relative paths onto `root_path`, caching referenced artwork locally, and
/// applying the local machine's `field_mappings` and `catalog_rules`.
pub fn import_portable_index(
    root_path: &Path,
    mappings: &[LibraryFieldMapping],
    catalog_rules: &[aria_domain::CatalogRule],
    cache_root: &Path,
    events: Option<&broadcast::Sender<AppEvent>>,
) -> Result<PortableIndexImportResult, LibraryError> {
    let compiled_rules = compile_catalog_rules(catalog_rules);
    import_portable_index_with_compiled_rules(
        root_path,
        mappings,
        &compiled_rules,
        cache_root,
        events,
    )
}

pub(crate) fn import_portable_index_with_compiled_rules(
    root_path: &Path,
    mappings: &[LibraryFieldMapping],
    compiled_catalog_rules: &[CompiledCatalogRule],
    cache_root: &Path,
    events: Option<&broadcast::Sender<AppEvent>>,
) -> Result<PortableIndexImportResult, LibraryError> {
    let index = read_portable_index(root_path)?;
    let total_entries = index.tracks.len() as u64;

    if let Some(tx) = events {
        let _ = tx.send(AppEvent::Library(LibraryEvent::ScanProgress(ScanProgress {
            phase: "importing-index".into(),
            processed_files: 0,
            discovered_files: total_entries,
            failed_files: 0,
        })));
    }

    let source_art_dir = portable_index_art_dir(root_path);
    let local_art_cache_dir = cache_root.join("portable");
    let _ = fs::create_dir_all(&local_art_cache_dir);

    // Pre-cache unique artwork files locally once per unique hash
    let mut cached_art_map: HashMap<String, Option<String>> = HashMap::new();
    for entry in &index.tracks {
        if let Some(ref art_file) = entry.art_file {
            if cached_art_map.contains_key(art_file) {
                continue;
            }
            let local_path = if validate_art_file_name(art_file) {
                mirror_art_to_local_cache(&source_art_dir, &local_art_cache_dir, art_file)
                    .map(|path| path.to_string_lossy().into_owned())
            } else {
                None
            };
            cached_art_map.insert(art_file.clone(), local_path);
        }
    }

    let mut tracks = Vec::with_capacity(index.tracks.len());
    let mut failed_files = 0_u64;

    for (idx, entry) in index.tracks.into_iter().enumerate() {
        match rebase_relative_path(root_path, &entry.relative_path) {
            Ok(full_path) => {
                let full_path_str = full_path.to_string_lossy().into_owned();
                let mapped_fields = map_fields(
                    &entry.raw_tags,
                    mappings,
                    &entry.audio.format,
                    compiled_catalog_rules,
                );
                let album_art_path = entry
                    .art_file
                    .as_deref()
                    .and_then(|name| cached_art_map.get(name))
                    .cloned()
                    .flatten();
                let file_name = if entry.file_name.trim().is_empty() {
                    full_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or_default()
                        .to_string()
                } else {
                    entry.file_name
                };

                tracks.push(ScannedTrack {
                    id: full_path_str.clone(),
                    path: full_path_str,
                    file_name,
                    album_art_path,
                    file_size_bytes: entry.file_size_bytes,
                    modified_unix_secs: entry.modified_unix_secs,
                    audio: entry.audio,
                    raw_tags: entry.raw_tags,
                    mapped_fields,
                });
            }
            Err(_) => {
                failed_files += 1;
            }
        }

        let processed_files = (idx + 1) as u64;
        if let Some(tx) = events {
            if processed_files == total_entries || processed_files.is_multiple_of(200) {
                let _ = tx.send(AppEvent::Library(LibraryEvent::ScanProgress(ScanProgress {
                    phase: "importing-index".into(),
                    processed_files,
                    discovered_files: total_entries,
                    failed_files,
                })));
            }
        }
    }

    tracks.sort_by(|left, right| left.path.cmp(&right.path));

    Ok(PortableIndexImportResult {
        generated_at: index.generated_at,
        tracks,
    })
}

/// Exports playlists whose tracks reside in `root_path` into
/// `<root>/_aria_index/playlists.json.gz` using portable POSIX relative paths.
pub fn export_portable_playlists(
    root_path: &Path,
    tracks: &[ScannedTrack],
    playlists: &[Playlist],
) -> Result<usize, LibraryError> {
    let root_str = root_path.to_string_lossy().to_string();
    let index_dir = portable_index_dir(root_path);
    fs::create_dir_all(&index_dir).map_err(|err| LibraryError::PortableIndexWriteFailure {
        path: root_str.clone(),
        message: format!("failed to create {}: {err}", index_dir.display()),
    })?;

    let track_by_id: HashMap<&str, &ScannedTrack> =
        tracks.iter().map(|t| (t.id.as_str(), t)).collect();
    let now = Utc::now().to_rfc3339();

    let mut entries: Vec<PortablePlaylistEntry> = Vec::new();
    for playlist in playlists {
        let mut pl_tracks: Vec<PortablePlaylistTrackEntry> = Vec::new();
        for track_id in &playlist.track_ids {
            let Some(track) = track_by_id.get(track_id.as_str()) else {
                continue;
            };
            let Some(relative_path) = track_relative_to_root(&root_str, &track.path) else {
                continue;
            };

            let title = track
                .mapped_fields
                .get("title")
                .and_then(|v| v.first())
                .cloned()
                .unwrap_or_else(|| track.file_name.clone());
            let composer = track
                .mapped_fields
                .get("composer")
                .and_then(|v| v.first())
                .cloned();
            let album = track
                .mapped_fields
                .get("album")
                .and_then(|v| v.first())
                .cloned();

            pl_tracks.push(PortablePlaylistTrackEntry {
                relative_path,
                title,
                composer,
                album,
                duration_ms: track.audio.duration_ms,
            });
        }

        if pl_tracks.is_empty() {
            continue;
        }

        entries.push(PortablePlaylistEntry {
            id: playlist.id.clone(),
            name: playlist.name.clone(),
            collage_seed: playlist.collage_seed,
            created_at: playlist.created_at.clone(),
            updated_at: now.clone(),
            tracks: pl_tracks,
        });
    }

    let exported_count = entries.len();
    let payload = PortablePlaylistsIndex {
        version: PORTABLE_INDEX_VERSION,
        generated_at: now,
        playlists: entries,
    };

    let target_gz = portable_playlists_gz_path(root_path);
    write_gzip_atomic(&target_gz, PORTABLE_PLAYLISTS_FILE_GZ, |w| {
        serde_json::to_writer(w, &payload)
    })
    .map_err(|err| LibraryError::PortableIndexWriteFailure {
        path: root_str,
        message: err,
    })?;

    let legacy_plain = portable_playlists_json_path(root_path);
    if legacy_plain.is_file() {
        let _ = fs::remove_file(&legacy_plain);
    }

    Ok(exported_count)
}

/// Parses a portable playlists index from raw bytes (gzip-compressed or plain UTF-8 JSON).
pub fn parse_portable_playlists_bytes(
    bytes: &[u8],
    is_gzip: bool,
    source_label: &str,
) -> Result<PortablePlaylistsIndex, LibraryError> {
    let index: PortablePlaylistsIndex = if is_gzip {
        let decoder = GzDecoder::new(BufReader::new(Cursor::new(bytes)));
        serde_json::from_reader(BufReader::new(decoder)).map_err(|err| {
            LibraryError::PortableIndexInvalid {
                path: source_label.to_string(),
                message: format!("failed to parse gzipped playlists index: {err}"),
            }
        })?
    } else {
        serde_json::from_slice(bytes).map_err(|err| LibraryError::PortableIndexInvalid {
            path: source_label.to_string(),
            message: format!("failed to parse JSON playlists index: {err}"),
        })?
    };

    if index.version == 0 || index.version > PORTABLE_INDEX_VERSION {
        return Err(LibraryError::PortableIndexInvalid {
            path: source_label.to_string(),
            message: format!(
                "unsupported portable playlists version {} (expected <= {})",
                index.version, PORTABLE_INDEX_VERSION
            ),
        });
    }

    Ok(index)
}

/// Reads `<root>/_aria_index/playlists.json.gz` (or plain `playlists.json` fallback) if present.
pub fn read_portable_playlists(
    root_path: &Path,
) -> Result<Option<PortablePlaylistsIndex>, LibraryError> {
    let gz_path = portable_playlists_gz_path(root_path);
    if gz_path.is_file() {
        let bytes = fs::read(&gz_path).map_err(|err| LibraryError::PortableIndexInvalid {
            path: root_path.to_string_lossy().into_owned(),
            message: format!("failed to read {}: {err}", gz_path.display()),
        })?;
        return parse_portable_playlists_bytes(&bytes, true, &gz_path.to_string_lossy()).map(Some);
    }

    let json_path = portable_playlists_json_path(root_path);
    if json_path.is_file() {
        let bytes = fs::read(&json_path).map_err(|err| LibraryError::PortableIndexInvalid {
            path: root_path.to_string_lossy().into_owned(),
            message: format!("failed to read {}: {err}", json_path.display()),
        })?;
        return parse_portable_playlists_bytes(&bytes, false, &json_path.to_string_lossy())
            .map(Some);
    }

    Ok(None)
}

/// Resolves portable playlist entries against tracks in `library_tracks` by rebasing each
/// relative track path onto `root_path` (works across drive letters and operating systems).
pub fn resolve_portable_playlists_for_root(
    root_path: &Path,
    index: &PortablePlaylistsIndex,
    library_tracks: &[ScannedTrack],
) -> Vec<Playlist> {
    let canonical_key = |p: &Path| -> String {
        let raw = p.to_string_lossy();
        #[cfg(target_os = "windows")]
        {
            raw.replace('/', "\\").to_lowercase()
        }
        #[cfg(not(target_os = "windows"))]
        {
            raw.into_owned()
        }
    };

    let track_by_path: HashMap<String, &ScannedTrack> = library_tracks
        .iter()
        .filter(|t| !t.path.starts_with("remote://"))
        .map(|t| (canonical_key(Path::new(&t.path)), t))
        .collect();

    let mut resolved_playlists = Vec::new();
    for entry in &index.playlists {
        let mut resolved_ids: Vec<String> = Vec::new();
        for trk in &entry.tracks {
            if let Ok(rebased) = rebase_relative_path(root_path, &trk.relative_path) {
                if let Some(found) = track_by_path.get(&canonical_key(&rebased)) {
                    if !resolved_ids.contains(&found.id) {
                        resolved_ids.push(found.id.clone());
                    }
                    continue;
                }
            }

            // Fallback: match by title + album in case file was relocated within the root
            if let Some(found) = library_tracks.iter().find(|t| {
                let title_ok = t
                    .mapped_fields
                    .get("title")
                    .and_then(|v| v.first())
                    .map(|s| s.as_str())
                    .unwrap_or(&t.file_name)
                    .eq_ignore_ascii_case(&trk.title);
                let album_ok = match trk.album.as_deref() {
                    Some(alb) => t
                        .mapped_fields
                        .get("album")
                        .and_then(|v| v.first())
                        .map(|s| s.as_str())
                        .unwrap_or("")
                        .eq_ignore_ascii_case(alb),
                    None => true,
                };
                title_ok && album_ok
            }) {
                if !resolved_ids.contains(&found.id) {
                    resolved_ids.push(found.id.clone());
                }
            }
        }

        if !resolved_ids.is_empty() {
            resolved_playlists.push(Playlist {
                id: entry.id.clone(),
                name: entry.name.clone(),
                collage_seed: entry.collage_seed,
                track_ids: resolved_ids,
                created_at: entry.created_at.clone(),
            });
        }
    }

    resolved_playlists
}

/// Parses a portable index from raw bytes (either gzip-compressed or plain UTF-8 JSON)
/// and validates its schema version.
pub fn parse_portable_index_bytes(
    bytes: &[u8],
    is_gzip: bool,
    source_label: &str,
) -> Result<PortableLibraryIndex, LibraryError> {
    let index: PortableLibraryIndex = if is_gzip {
        let decoder = GzDecoder::new(BufReader::new(Cursor::new(bytes)));
        serde_json::from_reader(BufReader::new(decoder)).map_err(|err| {
            LibraryError::PortableIndexInvalid {
                path: source_label.to_string(),
                message: format!("failed to parse gzipped index: {err}"),
            }
        })?
    } else {
        serde_json::from_slice(bytes).map_err(|err| LibraryError::PortableIndexInvalid {
            path: source_label.to_string(),
            message: format!("failed to parse JSON index: {err}"),
        })?
    };

    if index.version == 0 || index.version > PORTABLE_INDEX_VERSION {
        return Err(LibraryError::PortableIndexInvalid {
            path: source_label.to_string(),
            message: format!(
                "unsupported portable index version {} (expected <= {})",
                index.version, PORTABLE_INDEX_VERSION
            ),
        });
    }

    Ok(index)
}

/// Validates a POSIX relative path from a portable index (rejecting traversal, drive letters,
/// absolute paths, and backslashes) and returns the validated relative string.
pub fn validate_portable_relative_path(relative_path: &str) -> Result<String, LibraryError> {
    let rebased = rebase_relative_path(Path::new(""), relative_path)?;
    let normalized = rebased
        .components()
        .filter_map(|c| match c {
            Component::Normal(os) => os.to_str(),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/");
    if normalized.is_empty() {
        return Err(LibraryError::PortableIndexInvalid {
            path: relative_path.to_string(),
            message: "empty relative track path".into(),
        });
    }
    Ok(normalized)
}

/// Validates an artwork filename inside `_aria_index/art/` (single safe filename, no traversal).
pub fn is_valid_portable_art_file_name(name: &str) -> bool {
    validate_art_file_name(name)
}

/// Applies field mappings and catalog rules to a portable track's raw tags.
pub fn map_portable_track_fields(
    raw_tags: &BTreeMap<String, Vec<String>>,
    format: &str,
    mappings: &[LibraryFieldMapping],
    catalog_rules: &[CatalogRule],
) -> BTreeMap<String, Vec<String>> {
    let compiled = compile_catalog_rules(catalog_rules);
    map_fields(raw_tags, mappings, format, &compiled)
}

fn read_portable_index(root_path: &Path) -> Result<PortableLibraryIndex, LibraryError> {
    let gz_path = portable_index_gz_path(root_path);
    if gz_path.is_file() {
        return read_portable_index_file(root_path, &gz_path);
    }

    let json_path = portable_index_json_path(root_path);
    if json_path.is_file() {
        return read_portable_index_file(root_path, &json_path);
    }

    Err(LibraryError::PortableIndexNotFound {
        path: root_path.to_string_lossy().into_owned(),
    })
}

fn read_portable_index_file(
    root_path: &Path,
    index_path: &Path,
) -> Result<PortableLibraryIndex, LibraryError> {
    let root_display = root_path.to_string_lossy().into_owned();
    let file = File::open(index_path).map_err(|err| LibraryError::PortableIndexInvalid {
        path: root_display.clone(),
        message: format!("failed to open {}: {err}", index_path.display()),
    })?;

    let is_gzip = index_path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("gz"));

    let index: PortableLibraryIndex = if is_gzip {
        let decoder = GzDecoder::new(BufReader::new(file));
        serde_json::from_reader(BufReader::new(decoder)).map_err(|err| {
            LibraryError::PortableIndexInvalid {
                path: root_display.clone(),
                message: format!("failed to parse gzipped index: {err}"),
            }
        })?
    } else {
        serde_json::from_reader(BufReader::new(file)).map_err(|err| {
            LibraryError::PortableIndexInvalid {
                path: root_display.clone(),
                message: format!("failed to parse JSON index: {err}"),
            }
        })?
    };

    if index.version == 0 || index.version > PORTABLE_INDEX_VERSION {
        return Err(LibraryError::PortableIndexInvalid {
            path: root_display,
            message: format!(
                "unsupported portable index version {} (expected <= {})",
                index.version, PORTABLE_INDEX_VERSION
            ),
        });
    }

    Ok(index)
}

fn write_gzip_json_atomic(target: &Path, payload: &PortableLibraryIndex) -> Result<(), String> {
    write_gzip_atomic(target, PORTABLE_INDEX_FILE_GZ, |w| {
        serde_json::to_writer(w, payload)
    })
}

fn write_gzip_atomic<F>(target: &Path, file_label: &str, write_json: F) -> Result<(), String>
where
    F: FnOnce(&mut GzEncoder<BufWriter<File>>) -> Result<(), serde_json::Error>,
{
    let parent = target
        .parent()
        .ok_or_else(|| "portable index target has no parent directory".to_string())?;
    let pid = std::process::id();
    let nonce = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_path = parent.join(format!("{file_label}.tmp.{pid}.{nonce}"));

    let write_res = (|| -> Result<(), String> {
        let file = File::create(&tmp_path).map_err(|e| format!("create temp file: {e}"))?;
        let buf_writer = BufWriter::new(file);
        let mut encoder = GzEncoder::new(buf_writer, Compression::default());
        write_json(&mut encoder).map_err(|e| format!("serialize index JSON: {e}"))?;
        let mut buf_writer = encoder
            .finish()
            .map_err(|e| format!("finalize gzip stream: {e}"))?;
        buf_writer
            .flush()
            .map_err(|e| format!("flush gzip buffer: {e}"))?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    // Retry rename briefly on Windows in case a cloud sync client momentarily holds the target.
    let mut last_err = None;
    for attempt in 0..3 {
        match fs::rename(&tmp_path, target) {
            Ok(()) => return Ok(()),
            Err(err) => {
                last_err = Some(err);
                if attempt < 2 {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            }
        }
    }

    let _ = fs::remove_file(&tmp_path);
    Err(format!(
        "rename temp index into place: {}",
        last_err
            .map(|e| e.to_string())
            .unwrap_or_else(|| "unknown error".into())
    ))
}

fn list_existing_art_files(art_dir: &Path) -> HashSet<String> {
    let mut existing = HashSet::new();
    let Ok(read_dir) = fs::read_dir(art_dir) else {
        return existing;
    };
    for entry in read_dir.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() || meta.len() == 0 {
            continue;
        }
        if let Some(name) = entry.file_name().to_str() {
            existing.insert(name.to_string());
        }
    }
    existing
}

/// Recognizes content-hashed embedded artwork files created by `LibraryService`
/// (`cover-<16-hex-sha256-prefix>.<ext>`) and returns the corresponding portable
/// index filename (`<16-hex-sha256-prefix>.<ext>`).
fn parse_content_hashed_art_file_name(source_art_path: &Path) -> Option<String> {
    let file_name = source_art_path.file_name()?.to_str()?;
    let remainder = file_name.strip_prefix("cover-")?;
    let (hex, ext) = remainder.split_once('.')?;
    if hex.len() != 16 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let ext_lower = ext.to_ascii_lowercase();
    if !matches!(
        ext_lower.as_str(),
        "jpg" | "png" | "webp" | "gif" | "bmp" | "tif"
    ) {
        return None;
    }
    Some(format!("{}.{ext_lower}", hex.to_ascii_lowercase()))
}

fn export_art_file(
    source_art_path: &Path,
    art_dir: &Path,
    existing_art_files: &mut HashSet<String>,
) -> Option<String> {
    // Fast path: if the cached artwork filename already encodes its SHA-256 prefix
    // and `_aria_index/art/<hash>.<ext>` already exists, skip reading and hashing.
    if let Some(target_name) = parse_content_hashed_art_file_name(source_art_path) {
        if existing_art_files.contains(&target_name)
            && fs::metadata(source_art_path)
                .ok()
                .is_some_and(|meta| meta.is_file() && meta.len() > 0)
        {
            return Some(target_name);
        }
    }

    let bytes = fs::read(source_art_path).ok()?;
    if bytes.is_empty() {
        return None;
    }

    let ext = detect_image_extension(&bytes, source_art_path)?;
    let hash = Sha256::digest(&bytes);
    let hash_prefix = hex_prefix(&hash, 8); // 16 hex chars
    let file_name = format!("{hash_prefix}.{ext}");

    if existing_art_files.contains(&file_name) {
        return Some(file_name);
    }

    let dest_path = art_dir.join(&file_name);
    let tmp_path = art_dir.join(format!("{file_name}.tmp.{}", std::process::id()));
    if fs::write(&tmp_path, &bytes).is_ok() {
        if fs::rename(&tmp_path, &dest_path).is_ok() {
            existing_art_files.insert(file_name.clone());
            return Some(file_name);
        }
        let _ = fs::remove_file(&tmp_path);
    }

    // Fallback direct write if rename raced with another process
    if fs::write(&dest_path, &bytes).is_ok() {
        existing_art_files.insert(file_name.clone());
        return Some(file_name);
    }

    None
}

fn mirror_art_to_local_cache(
    source_art_dir: &Path,
    local_art_cache_dir: &Path,
    art_file: &str,
) -> Option<PathBuf> {
    let dest_path = local_art_cache_dir.join(art_file);
    if fs::metadata(&dest_path)
        .ok()
        .is_some_and(|meta| meta.is_file() && meta.len() > 0)
    {
        return Some(dest_path);
    }

    let src_path = source_art_dir.join(art_file);
    let bytes = fs::read(&src_path).ok()?;
    if bytes.is_empty() {
        return None;
    }

    let tmp_path = local_art_cache_dir.join(format!("{art_file}.tmp.{}", std::process::id()));
    if fs::write(&tmp_path, &bytes).is_ok() {
        if fs::rename(&tmp_path, &dest_path).is_ok() {
            return Some(dest_path);
        }
        let _ = fs::remove_file(&tmp_path);
    }

    if fs::write(&dest_path, &bytes).is_ok() {
        return Some(dest_path);
    }

    None
}

fn prune_stale_art_files(
    art_dir: &Path,
    existing: &HashSet<String>,
    referenced: &HashSet<String>,
) {
    for name in existing {
        if !referenced.contains(name) {
            let _ = fs::remove_file(art_dir.join(name));
        }
    }
}

fn detect_image_extension(bytes: &[u8], source_path: &Path) -> Option<&'static str> {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("jpg");
    }
    if bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Some("png");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("webp");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("gif");
    }
    if bytes.starts_with(b"BM") {
        return Some("bmp");
    }

    match source_path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
        .as_deref()
    {
        Some("jpg") | Some("jpeg") => Some("jpg"),
        Some("png") => Some("png"),
        Some("webp") => Some("webp"),
        Some("gif") => Some("gif"),
        Some("bmp") => Some("bmp"),
        _ => None,
    }
}

fn hex_prefix(bytes: &[u8], byte_count: usize) -> String {
    let mut out = String::with_capacity(byte_count * 2);
    for b in bytes.iter().take(byte_count) {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

pub(crate) fn load_portable_index_stats(
    root_path: &Path,
) -> HashMap<String, (Option<u64>, Option<i64>)> {
    let Ok(index) = read_portable_index(root_path) else {
        return HashMap::new();
    };
    let mut stats = HashMap::with_capacity(index.tracks.len());
    for entry in index.tracks {
        if entry.file_size_bytes.is_none() || entry.modified_unix_secs.is_none() {
            continue;
        }
        if let Ok(full_path) = rebase_relative_path(root_path, &entry.relative_path) {
            stats.insert(
                canonical_path_dedupe_key(&full_path),
                (entry.file_size_bytes, entry.modified_unix_secs),
            );
        }
    }
    stats
}

pub(crate) fn read_file_stat(path: &Path) -> (Option<u64>, Option<i64>) {
    let Ok(meta) = fs::metadata(path) else {
        return (None, None);
    };
    let size = Some(meta.len());
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .and_then(|d| i64::try_from(d.as_secs()).ok());
    (size, modified)
}

pub(crate) fn validate_art_file_name(name: &str) -> bool {
    if name.is_empty()
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
        || name.contains("..")
        || name.contains(':')
    {
        return false;
    }

    let mut comps = Path::new(name).components();
    matches!(comps.next(), Some(Component::Normal(_))) && comps.next().is_none()
}

pub(crate) fn rebase_relative_path(
    root_path: &Path,
    relative_path: &str,
) -> Result<PathBuf, LibraryError> {
    if relative_path.is_empty()
        || relative_path.contains('\0')
        || relative_path.starts_with('/')
        || relative_path.starts_with('\\')
        || relative_path.contains('\\')
    {
        return Err(LibraryError::PortableIndexInvalid {
            path: root_path.to_string_lossy().into_owned(),
            message: format!("invalid relative track path: {relative_path}"),
        });
    }

    let mut full = root_path.to_path_buf();
    let mut segment_count = 0usize;

    for segment in relative_path.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." || is_windows_drive_segment(segment) {
            return Err(LibraryError::PortableIndexInvalid {
                path: root_path.to_string_lossy().into_owned(),
                message: format!("unsafe relative path segment in '{relative_path}'"),
            });
        }

        let mut comps = Path::new(segment).components();
        let is_single_normal =
            matches!(comps.next(), Some(Component::Normal(_))) && comps.next().is_none();
        if !is_single_normal {
            return Err(LibraryError::PortableIndexInvalid {
                path: root_path.to_string_lossy().into_owned(),
                message: format!("unsafe relative path segment in '{relative_path}'"),
            });
        }

        full.push(segment);
        segment_count += 1;
    }

    if segment_count == 0 {
        return Err(LibraryError::PortableIndexInvalid {
            path: root_path.to_string_lossy().into_owned(),
            message: "empty relative track path".into(),
        });
    }

    Ok(full)
}

fn is_windows_drive_segment(segment: &str) -> bool {
    let bytes = segment.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn normalized_path_segments(path: &str) -> Vec<String> {
    let unified = path.trim().replace('\\', "/");
    // Preserve UNC prefix distinction if present (//server/share)
    let is_unc = unified.starts_with("//");
    let mut segments: Vec<String> = unified
        .split('/')
        .filter(|seg| !seg.is_empty())
        .map(|seg| seg.to_string())
        .collect();
    if is_unc && !segments.is_empty() {
        segments.insert(0, "//".to_string());
    }
    segments
}

fn segment_eq(left: &str, right: &str) -> bool {
    #[cfg(target_os = "windows")]
    {
        left.eq_ignore_ascii_case(right)
    }
    #[cfg(not(target_os = "windows"))]
    {
        left == right
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::BTreeMap,
        fs,
        path::{Path, PathBuf},
        time::{SystemTime, UNIX_EPOCH},
    };

    use aria_domain::{
        default_catalog_rules, default_field_mappings, AudioPropertiesSnapshot, Playlist,
        PortableLibraryIndex, PortablePlaylistEntry, PortablePlaylistTrackEntry,
        PortablePlaylistsIndex, PortableTrackEntry, ScannedTrack, PORTABLE_INDEX_VERSION,
    };

    use super::{
        export_portable_index, export_portable_playlists, import_portable_index,
        portable_index_art_dir, portable_index_gz_path, portable_index_json_path,
        portable_playlists_gz_path, portable_playlists_json_path, probe_portable_index,
        read_portable_playlists, rebase_relative_path, resolve_portable_playlists_for_root,
        track_relative_to_root, validate_art_file_name,
    };

    fn unique_temp_dir(prefix: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("{prefix}_{}_{nanos}", std::process::id()));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn make_scanned_track(
        full_path: &Path,
        title: &str,
        composer: &str,
        art_path: Option<&Path>,
    ) -> ScannedTrack {
        ScannedTrack {
            id: full_path.to_string_lossy().into_owned(),
            path: full_path.to_string_lossy().into_owned(),
            file_name: full_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_string(),
            album_art_path: art_path.map(|p| p.to_string_lossy().into_owned()),
            file_size_bytes: None,
            modified_unix_secs: None,
            audio: AudioPropertiesSnapshot {
                format: "FLAC".into(),
                duration_ms: 215_000,
                sample_rate: Some(96_000),
                bit_depth: Some(24),
                channels: Some(2),
            },
            raw_tags: BTreeMap::from([
                ("ALBUM".into(), vec!["Goldberg Variations".into()]),
                ("TITLE".into(), vec![title.into()]),
                ("COMPOSER".into(), vec![composer.into()]),
            ]),
            mapped_fields: BTreeMap::new(),
        }
    }

    #[test]
    fn track_relative_to_root_respects_segment_boundaries() {
        assert_eq!(
            track_relative_to_root(r"D:\Music", r"D:\Music\Bach\01.flac"),
            Some("Bach/01.flac".to_string())
        );
        assert_eq!(
            track_relative_to_root(r"D:\Music", r"D:\Music2\Bach\01.flac"),
            None
        );
        assert_eq!(
            track_relative_to_root(r"G:\", r"G:\Mozart\K551\01.flac"),
            Some("Mozart/K551/01.flac".to_string())
        );
        assert_eq!(
            track_relative_to_root(r"D:\Music", "remote://target1/Bach/01.flac"),
            None
        );
    }

    #[test]
    fn rebase_relative_path_rejects_traversal_and_absolute_paths() {
        let root = PathBuf::from("test_root");
        assert!(rebase_relative_path(&root, "Bach/BWV 988/01.flac").is_ok());
        assert!(rebase_relative_path(&root, "../secret.flac").is_err());
        assert!(rebase_relative_path(&root, "Bach/../../secret.flac").is_err());
        assert!(rebase_relative_path(&root, "/etc/passwd").is_err());
        assert!(rebase_relative_path(&root, "C:/Windows/win.ini").is_err());
        assert!(rebase_relative_path(&root, r"Bach\01.flac").is_err());
        assert!(!validate_art_file_name("../evil.jpg"));
        assert!(!validate_art_file_name("sub/evil.jpg"));
        assert!(validate_art_file_name("a1b2c3d4e5f60708.jpg"));
    }

    #[test]
    fn export_probe_and_import_round_trip_rebases_paths_and_deduplicates_art() {
        let src_root = unique_temp_dir("aria_portable_src");
        let dst_root = unique_temp_dir("aria_portable_dst");
        let import_cache = unique_temp_dir("aria_portable_cache");

        // Create two tracks sharing identical cover bytes in two separate files
        let album_dir = src_root.join("Bach").join("Goldberg");
        fs::create_dir_all(&album_dir).unwrap();
        let art_a = album_dir.join("cover_a.jpg");
        let art_b = album_dir.join("cover_b.jpg");
        let jpeg_bytes = [0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F'];
        fs::write(&art_a, jpeg_bytes).unwrap();
        fs::write(&art_b, jpeg_bytes).unwrap();

        let track1_path = album_dir.join("01 Aria.flac");
        let track2_path = album_dir.join("02 Var 1.flac");
        fs::write(&track1_path, b"dummy").unwrap();
        fs::write(&track2_path, b"dummy").unwrap();

        let tracks = vec![
            make_scanned_track(
                &track1_path,
                "Aria, BWV 988",
                "Johann Sebastian Bach",
                Some(art_a.as_path()),
            ),
            make_scanned_track(
                &track2_path,
                "Variation 1",
                "Johann Sebastian Bach",
                Some(art_b.as_path()),
            ),
        ];

        let exported = export_portable_index(&src_root, &tracks).expect("export should succeed");
        assert_eq!(exported.track_count, 2);
        assert_eq!(exported.unique_art_count, 1, "identical cover art must deduplicate to 1 file");
        assert!(portable_index_gz_path(&src_root).is_file());

        // Add a stale file into _aria_index/art and verify re-export prunes it
        let stale_art = portable_index_art_dir(&src_root).join("deadbeefdeadbeef.jpg");
        fs::write(&stale_art, jpeg_bytes).unwrap();
        let _ = export_portable_index(&src_root, &tracks).expect("second export");
        assert!(!stale_art.exists(), "stale unreferenced art should be pruned");

        // Copy ONLY _aria_index/ to dst_root (no audio files at all!) to simulate cloud mount import
        let dst_index_dir = super::portable_index_dir(&dst_root);
        let dst_art_dir = portable_index_art_dir(&dst_root);
        fs::create_dir_all(&dst_art_dir).unwrap();
        fs::copy(
            portable_index_gz_path(&src_root),
            portable_index_gz_path(&dst_root),
        )
        .unwrap();
        for entry in fs::read_dir(portable_index_art_dir(&src_root)).unwrap().flatten() {
            fs::copy(entry.path(), dst_art_dir.join(entry.file_name())).unwrap();
        }
        assert!(dst_index_dir.is_dir());

        let probe = probe_portable_index(&dst_root).expect("probe should succeed");
        assert!(probe.found);
        assert_eq!(probe.track_count, 2);
        assert_eq!(probe.version, Some(PORTABLE_INDEX_VERSION));
        assert_eq!(probe.index_file.as_deref(), Some("index.json.gz"));

        let imported = import_portable_index(
            &dst_root,
            &default_field_mappings(),
            &default_catalog_rules(),
            &import_cache,
            None,
        )
        .expect("import should succeed without reading audio files");

        assert_eq!(imported.tracks.len(), 2);
        let expected_path = dst_root.join("Bach").join("Goldberg").join("01 Aria.flac");
        assert_eq!(imported.tracks[0].path, expected_path.to_string_lossy());
        assert_eq!(
            imported.tracks[0].mapped_fields.get("composer"),
            Some(&vec!["Johann Sebastian Bach".to_string()])
        );
        assert_eq!(
            imported.tracks[0].mapped_fields.get("catalog"),
            Some(&vec!["BWV 988".to_string()])
        );

        // Verify artwork was mirrored into local import_cache
        let cached_art = imported.tracks[0]
            .album_art_path
            .as_deref()
            .expect("cached art path");
        assert!(PathBuf::from(cached_art).starts_with(&import_cache));
        assert!(PathBuf::from(cached_art).is_file());
        assert_eq!(imported.tracks[0].album_art_path, imported.tracks[1].album_art_path);

        let _ = fs::remove_dir_all(&src_root);
        let _ = fs::remove_dir_all(&dst_root);
        let _ = fs::remove_dir_all(&import_cache);
    }

    #[test]
    fn import_supports_plain_json_fallback() {
        let root = unique_temp_dir("aria_portable_plain_json");
        let cache = unique_temp_dir("aria_portable_plain_cache");
        fs::create_dir_all(super::portable_index_dir(&root)).unwrap();

        let index = PortableLibraryIndex {
            version: PORTABLE_INDEX_VERSION,
            generated_at: "2026-12-13T12:00:00Z".into(),
            tracks: vec![PortableTrackEntry {
                relative_path: "Mozart/01.flac".into(),
                file_name: "01.flac".into(),
                file_size_bytes: Some(1024),
                modified_unix_secs: Some(1_700_000_000),
                art_file: None,
                audio: AudioPropertiesSnapshot {
                    format: "FLAC".into(),
                    duration_ms: 180_000,
                    sample_rate: Some(44_100),
                    bit_depth: Some(16),
                    channels: Some(2),
                },
                raw_tags: BTreeMap::from([("TITLE".into(), vec!["Allegro".into()])]),
            }],
        };
        let json_path = portable_index_json_path(&root);
        fs::write(&json_path, serde_json::to_vec(&index).unwrap()).unwrap();

        let probe = probe_portable_index(&root).expect("probe plain json");
        assert!(probe.found);
        assert_eq!(probe.index_file.as_deref(), Some("index.json"));

        let imported = import_portable_index(
            &root,
            &default_field_mappings(),
            &default_catalog_rules(),
            &cache,
            None,
        )
        .expect("import plain json");
        assert_eq!(imported.tracks.len(), 1);
        assert_eq!(
            imported.tracks[0].mapped_fields.get("title"),
            Some(&vec!["Allegro".to_string()])
        );

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&cache);
    }

    #[test]
    fn export_read_and_resolve_portable_playlists_across_mount_points() {
        let src_root = unique_temp_dir("aria_portable_pl_src");
        let other_root = unique_temp_dir("aria_portable_pl_other");
        let dst_root = unique_temp_dir("aria_portable_pl_dst");
        let import_cache = unique_temp_dir("aria_portable_pl_cache");

        let album_dir = src_root.join("Bach").join("Goldberg");
        fs::create_dir_all(&album_dir).unwrap();
        let t1_path = album_dir.join("01 Aria.flac");
        let t2_path = album_dir.join("02 Var 1.flac");
        let other_path = other_root.join("Chopin").join("01 Ballade.flac");
        fs::create_dir_all(other_path.parent().unwrap()).unwrap();
        fs::write(&t1_path, b"dummy1").unwrap();
        fs::write(&t2_path, b"dummy2").unwrap();
        fs::write(&other_path, b"dummy3").unwrap();

        let mut t1 = make_scanned_track(&t1_path, "Aria, BWV 988", "Johann Sebastian Bach", None);
        t1.mapped_fields.insert("title".into(), vec!["Aria, BWV 988".into()]);
        t1.mapped_fields.insert("album".into(), vec!["Goldberg Variations".into()]);
        t1.mapped_fields.insert("composer".into(), vec!["Johann Sebastian Bach".into()]);

        let mut t2 = make_scanned_track(&t2_path, "Variation 1", "Johann Sebastian Bach", None);
        t2.mapped_fields.insert("title".into(), vec!["Variation 1".into()]);
        t2.mapped_fields.insert("album".into(), vec!["Goldberg Variations".into()]);
        t2.mapped_fields.insert("composer".into(), vec!["Johann Sebastian Bach".into()]);

        let other_track = make_scanned_track(&other_path, "Ballade No. 1", "Frederic Chopin", None);
        let all_tracks = vec![t1.clone(), t2.clone(), other_track.clone()];

        let playlists = vec![
            Playlist {
                id: "pl_favs".into(),
                name: "Favorites".into(),
                collage_seed: 7,
                track_ids: vec![t1.id.clone(), other_track.id.clone(), t2.id.clone()],
                created_at: Some("2026-12-14T10:00:00Z".into()),
            },
            Playlist {
                id: "pl_other_only".into(),
                name: "Other Root Only".into(),
                collage_seed: 9,
                track_ids: vec![other_track.id.clone()],
                created_at: None,
            },
        ];

        // Plant a legacy plain playlists.json to verify gzip export removes it
        fs::create_dir_all(super::portable_index_dir(&src_root)).unwrap();
        let legacy_plain = portable_playlists_json_path(&src_root);
        fs::write(&legacy_plain, b"{}").unwrap();

        export_portable_index(&src_root, &[t1.clone(), t2.clone()]).expect("export index");
        let exported_count =
            export_portable_playlists(&src_root, &all_tracks, &playlists).expect("export playlists");
        assert_eq!(exported_count, 1, "only playlists with tracks in src_root should be exported");
        assert!(portable_playlists_gz_path(&src_root).is_file());
        assert!(!legacy_plain.exists(), "legacy plain playlists.json should be removed");

        // Verify stored paths are POSIX relative paths
        let parsed = read_portable_playlists(&src_root)
            .expect("read playlists")
            .expect("playlists index exists");
        assert_eq!(parsed.playlists.len(), 1);
        assert_eq!(parsed.playlists[0].id, "pl_favs");
        assert_eq!(parsed.playlists[0].tracks.len(), 2);
        assert_eq!(parsed.playlists[0].tracks[0].relative_path, "Bach/Goldberg/01 Aria.flac");
        assert_eq!(parsed.playlists[0].tracks[1].relative_path, "Bach/Goldberg/02 Var 1.flac");

        // Copy ONLY _aria_index/ to a different mount point (dst_root) and import + resolve
        let dst_index_dir = super::portable_index_dir(&dst_root);
        fs::create_dir_all(&dst_index_dir).unwrap();
        fs::copy(
            portable_index_gz_path(&src_root),
            portable_index_gz_path(&dst_root),
        )
        .unwrap();
        fs::copy(
            portable_playlists_gz_path(&src_root),
            portable_playlists_gz_path(&dst_root),
        )
        .unwrap();

        let imported = import_portable_index(
            &dst_root,
            &default_field_mappings(),
            &default_catalog_rules(),
            &import_cache,
            None,
        )
        .expect("import tracks at new mount point");

        let dst_playlists_index = read_portable_playlists(&dst_root)
            .expect("read playlists at new mount point")
            .expect("playlists exist at new mount point");
        let resolved =
            resolve_portable_playlists_for_root(&dst_root, &dst_playlists_index, &imported.tracks);
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].id, "pl_favs");
        assert_eq!(resolved[0].name, "Favorites");
        assert_eq!(resolved[0].collage_seed, 7);
        assert_eq!(
            resolved[0].track_ids,
            vec![
                dst_root
                    .join("Bach")
                    .join("Goldberg")
                    .join("01 Aria.flac")
                    .to_string_lossy()
                    .into_owned(),
                dst_root
                    .join("Bach")
                    .join("Goldberg")
                    .join("02 Var 1.flac")
                    .to_string_lossy()
                    .into_owned(),
            ]
        );

        let _ = fs::remove_dir_all(&src_root);
        let _ = fs::remove_dir_all(&other_root);
        let _ = fs::remove_dir_all(&dst_root);
        let _ = fs::remove_dir_all(&import_cache);
    }

    #[test]
    fn portable_playlists_supports_plain_json_fallback_and_ignores_unsafe_paths() {
        let root = unique_temp_dir("aria_portable_pl_plain");
        fs::create_dir_all(super::portable_index_dir(&root)).unwrap();

        let valid_path = root.join("Mozart").join("01.flac");
        let mut valid_track =
            make_scanned_track(&valid_path, "Allegro", "Wolfgang Amadeus Mozart", None);
        valid_track.mapped_fields.insert("title".into(), vec!["Allegro".into()]);
        valid_track.mapped_fields.insert("album".into(), vec!["Symphony 41".into()]);

        let payload = PortablePlaylistsIndex {
            version: PORTABLE_INDEX_VERSION,
            generated_at: "2026-12-14T12:00:00Z".into(),
            playlists: vec![PortablePlaylistEntry {
                id: "pl_plain".into(),
                name: "Mozart Plain".into(),
                collage_seed: 1,
                created_at: None,
                updated_at: "2026-12-14T12:00:00Z".into(),
                tracks: vec![
                    PortablePlaylistTrackEntry {
                        relative_path: "../outside.flac".into(),
                        title: "Unmatched Secret".into(),
                        composer: None,
                        album: Some("Other Album".into()),
                        duration_ms: 1000,
                    },
                    PortablePlaylistTrackEntry {
                        relative_path: "Mozart/01.flac".into(),
                        title: "Allegro".into(),
                        composer: Some("Wolfgang Amadeus Mozart".into()),
                        album: Some("Symphony 41".into()),
                        duration_ms: 215_000,
                    },
                ],
            }],
        };

        fs::write(
            portable_playlists_json_path(&root),
            serde_json::to_vec(&payload).unwrap(),
        )
        .unwrap();

        let read_back = read_portable_playlists(&root)
            .expect("read plain playlists.json")
            .expect("plain playlists.json exists");
        let resolved = resolve_portable_playlists_for_root(&root, &read_back, &[valid_track.clone()]);
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].track_ids, vec![valid_track.id]);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn export_portable_index_preserves_cached_stats_and_fast_paths_content_hashed_art() {
        let src_root = unique_temp_dir("aria_portable_fastpath_src");
        let cache_dir = unique_temp_dir("aria_portable_fastpath_cache");

        // Pre-populate a content-hashed cached cover (`cover-<16hex>.jpg`) and matching art_dir entry
        let art_hash_name = "0123456789abcdef.jpg";
        let cached_cover = cache_dir.join(format!("cover-{art_hash_name}"));
        fs::write(&cached_cover, [0xFF, 0xD8, 0xFF, 0xD9]).unwrap();
        let art_dir = portable_index_art_dir(&src_root);
        fs::create_dir_all(&art_dir).unwrap();
        fs::write(art_dir.join(art_hash_name), [0xFF, 0xD8, 0xFF, 0xD9]).unwrap();

        // Track does not even exist on disk, proving cached file_size_bytes/modified_unix_secs are reused
        let virtual_track_path = src_root.join("Bruckner").join("01.flac");
        let mut track = make_scanned_track(
            &virtual_track_path,
            "Symphony No. 1",
            "Anton Bruckner",
            Some(&cached_cover),
        );
        track.file_size_bytes = Some(42_000_000);
        track.modified_unix_secs = Some(1_750_000_000);

        let exported =
            export_portable_index(&src_root, &[track]).expect("export with cached stats");
        assert_eq!(exported.track_count, 1);
        assert_eq!(exported.unique_art_count, 1);

        let parsed = super::read_portable_index(&src_root).expect("read exported index");
        assert_eq!(parsed.tracks.len(), 1);
        assert_eq!(parsed.tracks[0].file_size_bytes, Some(42_000_000));
        assert_eq!(parsed.tracks[0].modified_unix_secs, Some(1_750_000_000));
        assert_eq!(parsed.tracks[0].art_file.as_deref(), Some(art_hash_name));

        let _ = fs::remove_dir_all(&src_root);
        let _ = fs::remove_dir_all(&cache_dir);
    }
}
