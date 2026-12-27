use std::fs::File;
use std::io::{Read, Result as IoResult};
use std::path::Path;

use aria_domain::{
    AlbumManifest, ManifestTrack, MasterAlbumSummary, MasterLibraryIndex, MasterPlaylistIndex,
    Playlist, RemotePlaylistManifest, RemotePlaylistSummary, RemotePlaylistTrack, ScannedTrack,
    CURRENT_MANIFEST_VERSION,
};
use chrono::Utc;
use sha2::{Digest, Sha256};

/// Sanitizes a string so it is safe to use as a folder or file name across platforms
/// (Windows, Linux, macOS, Google Drive, SMB).
pub fn sanitize_path_segment(segment: &str) -> String {
    let sanitized: String = segment
        .chars()
        .map(|ch| match ch {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            '\0'..='\x1f' => '_',
            other => other,
        })
        .collect();

    let trimmed = sanitized.trim().trim_matches('.').trim();
    if trimmed.is_empty() {
        "Unknown".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Matches common disc folder patterns like "Disc 1", "Disc 02", "CD 1", "CD01", "Disk 1", "Volume 1", "Vol. 1", "Part 1".
pub fn is_disc_directory_name(name: &str) -> bool {
    use std::sync::OnceLock;
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(r"(?i)^(?:cd|disc|disk|vol|volume|part)[.\s_-]*0*[0-9]+").unwrap()
    });
    re.is_match(name.trim())
}

/// Returns the effective album directory for a track path, collapsing disc subdirectories (e.g. "Disc 1") to their parent.
pub fn effective_album_directory(path: &str) -> String {
    let last_sep = path.rfind(['/', '\\']);
    let parent = match last_sep {
        Some(idx) => &path[..idx],
        None => return String::new(),
    };

    let parent_sep = parent.rfind(['/', '\\']);
    let folder_name = match parent_sep {
        Some(idx) => &parent[idx + 1..],
        None => parent,
    };

    if is_disc_directory_name(folder_name) {
        if let Some(idx) = parent_sep {
            return parent[..idx].to_string();
        }
    }

    parent.to_string()
}

/// Derives the album's directory path relative to the library root that contains it,
/// collapsing disc subdirectories (e.g. "Disc 1", "CD 02").
pub fn derive_album_relative_path(tracks: &[ScannedTrack], roots: &[String]) -> Option<String> {
    // 1. Try to find the first non-remote track
    let track = tracks.iter().find(|t| !t.path.starts_with("remote://"))?;

    // 2. Get the effective album directory (collapses disc subdirectories like "Disc 1")
    let effective_dir = effective_album_directory(&track.path);
    if effective_dir.is_empty() {
        return None;
    }

    let dir_normalized = effective_dir.replace('\\', "/");
    let dir_trimmed = dir_normalized.trim_end_matches('/');
    let dir_segments: Vec<&str> = dir_trimmed
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();

    // 3. Find matching library root using segment-boundary comparison
    // Sort roots descending by normalized segment count (then trimmed length) to match the most specific root first
    let mut normalized_roots: Vec<Vec<String>> = roots
        .iter()
        .map(|root| {
            root.replace('\\', "/")
                .trim_end_matches('/')
                .split('/')
                .filter(|segment| !segment.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .filter(|segments| !segments.is_empty())
        .collect();
    normalized_roots.sort_by(|a, b| {
        b.len()
            .cmp(&a.len())
            .then_with(|| {
                let a_len: usize = a.iter().map(String::len).sum();
                let b_len: usize = b.iter().map(String::len).sum();
                b_len.cmp(&a_len)
            })
    });

    let mut matched_rel: Option<String> = None;
    for root_segments in &normalized_roots {
        if dir_segments.len() <= root_segments.len() {
            continue;
        }
        let prefix_matches = dir_segments
            .iter()
            .zip(root_segments.iter())
            .all(|(dir_seg, root_seg)| dir_seg.to_lowercase() == root_seg.to_lowercase());
        if prefix_matches {
            let rel = dir_segments[root_segments.len()..].join("/");
            if !rel.is_empty() {
                matched_rel = Some(rel);
                break;
            }
        }
    }

    // 4. If a matching root was found, clean and sanitize path segments
    let raw_rel = matched_rel?;
    if raw_rel.is_empty() {
        return None;
    }

    // Sanitize each path segment and ignore any disc subdirectories that might remain
    let clean_segments: Vec<String> = raw_rel
        .split('/')
        .map(|seg| seg.trim())
        .filter(|seg| !seg.is_empty() && !is_disc_directory_name(seg))
        .map(sanitize_path_segment)
        .filter(|seg| !seg.is_empty() && seg != "Unknown")
        .collect();

    if clean_segments.is_empty() {
        None
    } else {
        Some(clean_segments.join("/"))
    }
}

/// Derives a consistent album ID for a track based on its album title and directory/album path.
pub fn album_id_for_track(track: &ScannedTrack) -> String {
    let title = track
        .mapped_fields
        .get("album")
        .and_then(|a| a.first())
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| track.file_name.trim().to_lowercase());

    let dir = if let Some(album_path) = track
        .mapped_fields
        .get("album_path")
        .and_then(|v| v.first())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        // For remote tracks, preserve target prefix if in track.path: e.g. "remote://target_id/"
        if track.path.starts_with("remote://") {
            let without_remote = &track.path["remote://".len()..];
            if let Some(target_sep) = without_remote.find('/') {
                let target_id = &without_remote[..target_sep];
                format!(
                    "remote://{}/{}",
                    target_id,
                    album_path.trim_matches(['/', '\\'])
                )
                .to_lowercase()
                .replace('\\', "/")
            } else {
                album_path.to_lowercase().replace('\\', "/")
            }
        } else {
            album_path.to_lowercase().replace('\\', "/")
        }
    } else {
        effective_album_directory(&track.path)
            .trim()
            .to_lowercase()
            .replace('\\', "/")
    };

    let mut parts = Vec::new();
    if !title.is_empty() {
        parts.push(title);
    }
    if !dir.is_empty() {
        parts.push(dir);
    }

    if !parts.is_empty() {
        parts.join("::")
    } else {
        track.id.clone()
    }
}

/// Derives a deterministic canonical album ID based on album title, composers, and catalog numbers.
pub fn derive_canonical_album_id(
    title: &str,
    composers: &[String],
    catalog_numbers: &[String],
) -> String {
    derive_canonical_album_id_with_path(title, composers, catalog_numbers, None)
}

/// Derives a deterministic canonical album ID taking into account performers and recording year (kept for compatibility).
pub fn derive_canonical_album_id_full(
    title: &str,
    composers: &[String],
    _conductors: &[String],
    _ensembles: &[String],
    _soloists: &[String],
    _year: Option<&str>,
    catalog_numbers: &[String],
) -> String {
    derive_canonical_album_id_with_path(title, composers, catalog_numbers, None)
}

/// Derives a deterministic canonical album ID based on album title, composers, catalog numbers, and album path.
pub fn derive_canonical_album_id_with_path(
    title: &str,
    composers: &[String],
    catalog_numbers: &[String],
    album_path: Option<&str>,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(title.trim().to_lowercase().as_bytes());
    hasher.update(b"|");

    let mut sorted_composers = composers.to_vec();
    sorted_composers.sort();
    for c in &sorted_composers {
        hasher.update(c.trim().to_lowercase().as_bytes());
        hasher.update(b",");
    }
    hasher.update(b"|");

    let mut sorted_catalogs = catalog_numbers.to_vec();
    sorted_catalogs.sort();
    for cat in &sorted_catalogs {
        hasher.update(cat.trim().to_lowercase().as_bytes());
        hasher.update(b",");
    }

    if let Some(path) = album_path {
        hasher.update(b"|path|");
        hasher.update(path.trim().to_lowercase().replace('\\', "/").as_bytes());
    }

    let hash_bytes = hasher.finalize();
    format!("alb_{}", hex_encode(&hash_bytes[..12]))
}

/// Derives a deterministic canonical track ID based on album ID, disk number, track number, title, and file name.
pub fn derive_canonical_track_id(
    album_id: &str,
    disk_number: Option<&str>,
    track_number: Option<&str>,
    title: &str,
    file_name: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(album_id.as_bytes());
    hasher.update(b"|");
    hasher.update(disk_number.unwrap_or("").trim().as_bytes());
    hasher.update(b"|");
    hasher.update(track_number.unwrap_or("").trim().as_bytes());
    hasher.update(b"|");
    hasher.update(title.trim().to_lowercase().as_bytes());
    hasher.update(b"|");
    hasher.update(file_name.trim().to_lowercase().as_bytes());

    let hash_bytes = hasher.finalize();
    format!("trk_{}", hex_encode(&hash_bytes[..12]))
}

/// Computes SHA-256 checksum of a file.
pub fn compute_file_sha256(path: &Path) -> IoResult<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 65536];

    loop {
        let bytes_read = file.read(&mut buffer)?;
        if bytes_read == 0 {
            break;
        }
        hasher.update(&buffer[..bytes_read]);
    }

    let hash_bytes = hasher.finalize();
    Ok(hex_encode(&hash_bytes))
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        use std::fmt::Write;
        let _ = write!(s, "{:02x}", b);
    }
    s
}

/// Extracts unique strings from a mapped field across multiple tracks.
fn extract_unique_mapped_fields(tracks: &[ScannedTrack], field_key: &str) -> Vec<String> {
    let mut set = Vec::new();
    for track in tracks {
        if let Some(values) = track.mapped_fields.get(field_key) {
            for val in values {
                let trimmed = val.trim();
                if !trimmed.is_empty() && !set.iter().any(|existing: &String| existing == trimmed) {
                    set.push(trimmed.to_string());
                }
            }
        }
    }
    set
}

/// Generates an `AlbumManifest` from a set of scanned tracks representing an album.
pub fn build_album_manifest(
    album_title: &str,
    tracks: &[ScannedTrack],
    artwork_file_name: Option<String>,
    compute_checksums: bool,
) -> IoResult<AlbumManifest> {
    build_album_manifest_with_path(album_title, tracks, None, artwork_file_name, compute_checksums)
}

/// Generates an `AlbumManifest` from a set of scanned tracks and an optional relative album path.
pub fn build_album_manifest_with_path(
    album_title: &str,
    tracks: &[ScannedTrack],
    album_path: Option<String>,
    artwork_file_name: Option<String>,
    compute_checksums: bool,
) -> IoResult<AlbumManifest> {
    let composers = extract_unique_mapped_fields(tracks, "composer");
    let conductors = extract_unique_mapped_fields(tracks, "conductor");
    let ensembles = extract_unique_mapped_fields(tracks, "ensemble");
    let soloists = extract_unique_mapped_fields(tracks, "soloist");
    let catalog_numbers = extract_unique_mapped_fields(tracks, "catalog");
    let years = extract_unique_mapped_fields(tracks, "year");
    let year = years.into_iter().next();

    let album_id = derive_canonical_album_id_with_path(
        album_title,
        &composers,
        &catalog_numbers,
        album_path.as_deref(),
    );

    let mut manifest_tracks = Vec::with_capacity(tracks.len());

    for track in tracks {
        let path = Path::new(&track.path);
        let file_size_bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);

        let checksum = if compute_checksums && path.is_file() {
            compute_file_sha256(path).ok()
        } else {
            None
        };

        let title = track
            .mapped_fields
            .get("title")
            .and_then(|t| t.first())
            .map(|s| s.as_str())
            .unwrap_or(&track.file_name);

        let disk_number = track
            .mapped_fields
            .get("disk_number")
            .and_then(|d| d.first())
            .map(|s| s.as_str());

        let track_number = track
            .mapped_fields
            .get("track_number")
            .and_then(|t| t.first())
            .map(|s| s.as_str());

        let track_id = derive_canonical_track_id(
            &album_id,
            disk_number,
            track_number,
            title,
            &track.file_name,
        );

        // Derive systematic relative file name: e.g. "01 - Allegro.flac"
        let relative_file_name = derive_systematic_file_name(disk_number, track_number, title, &track.file_name);

        manifest_tracks.push(ManifestTrack {
            track_id,
            relative_file_name,
            file_name: track.file_name.clone(),
            file_size_bytes,
            audio_checksum_sha256: checksum,
            audio: track.audio.clone(),
            raw_tags: track.raw_tags.clone(),
            mapped_fields: track.mapped_fields.clone(),
        });
    }

    Ok(AlbumManifest {
        manifest_version: CURRENT_MANIFEST_VERSION,
        album_id,
        title: album_title.to_string(),
        album_path,
        composers,
        conductors,
        ensembles,
        soloists,
        catalog_numbers,
        year,
        artwork_file_name,
        artwork_checksum_sha256: None,
        updated_at: Utc::now().to_rfc3339(),
        tracks: manifest_tracks,
    })
}

/// Computes lowercase hex SHA-256 of an in-memory byte slice (e.g., album cover artwork).
pub fn compute_bytes_sha256(bytes: &[u8]) -> String {
    let hash = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in hash {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Computes a deterministic SHA-256 content fingerprint for an album manifest covering
/// album identity/metadata, cover artwork checksum, and every track's filename, size,
/// audio properties, raw tags, and mapped fields.
pub fn compute_album_content_fingerprint(manifest: &AlbumManifest) -> String {
    let mut hasher = Sha256::new();
    let feed_str = |h: &mut Sha256, s: &str| {
        h.update((s.len() as u64).to_le_bytes());
        h.update(s.as_bytes());
    };
    let feed_opt = |h: &mut Sha256, opt: Option<&str>| match opt {
        Some(v) => {
            h.update([1u8]);
            feed_str(h, v);
        }
        None => h.update([0u8]),
    };

    hasher.update(b"aria-album-fp-v1\0");
    feed_str(&mut hasher, &manifest.album_id);
    feed_str(&mut hasher, &manifest.title);
    feed_opt(&mut hasher, manifest.album_path.as_deref());
    feed_opt(&mut hasher, manifest.artwork_file_name.as_deref());
    feed_opt(&mut hasher, manifest.artwork_checksum_sha256.as_deref());

    let mut ordered_tracks: Vec<&ManifestTrack> = manifest.tracks.iter().collect();
    ordered_tracks.sort_by(|a, b| {
        a.relative_file_name
            .cmp(&b.relative_file_name)
            .then_with(|| a.track_id.cmp(&b.track_id))
    });

    hasher.update((ordered_tracks.len() as u64).to_le_bytes());
    for t in ordered_tracks {
        feed_str(&mut hasher, &t.track_id);
        feed_str(&mut hasher, &t.relative_file_name);
        hasher.update(t.file_size_bytes.to_le_bytes());
        feed_str(&mut hasher, &t.audio.format);
        hasher.update(t.audio.duration_ms.to_le_bytes());
        hasher.update(t.audio.sample_rate.unwrap_or(0).to_le_bytes());
        hasher.update([t.audio.bit_depth.unwrap_or(0), t.audio.channels.unwrap_or(0)]);

        hasher.update((t.mapped_fields.len() as u64).to_le_bytes());
        for (k, vals) in &t.mapped_fields {
            feed_str(&mut hasher, k);
            hasher.update((vals.len() as u64).to_le_bytes());
            for v in vals {
                feed_str(&mut hasher, v);
            }
        }

        hasher.update((t.raw_tags.len() as u64).to_le_bytes());
        for (k, vals) in &t.raw_tags {
            feed_str(&mut hasher, k);
            hasher.update((vals.len() as u64).to_le_bytes());
            for v in vals {
                feed_str(&mut hasher, v);
            }
        }
    }

    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{b:02x}");
    }
    hex
}

/// Builds a systematic audio file name: e.g., "1-01 - Title.flac" or "01 - Title.flac".
pub fn derive_systematic_file_name(
    disk_number: Option<&str>,
    track_number: Option<&str>,
    title: &str,
    original_file_name: &str,
) -> String {
    let ext = Path::new(original_file_name)
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("flac");

    let clean_title = sanitize_path_segment(title);

    match (disk_number, track_number) {
        (Some(d), Some(t)) if !d.trim().is_empty() && d.trim() != "1" => {
            let disk_padded = d.trim();
            let track_padded = format!("{:0>2}", t.trim());
            format!("{}-{} - {}.{}", disk_padded, track_padded, clean_title, ext)
        }
        (_, Some(t)) if !t.trim().is_empty() => {
            let track_padded = format!("{:0>2}", t.trim());
            format!("{} - {}.{}", track_padded, clean_title, ext)
        }
        _ => sanitize_path_segment(original_file_name),
    }
}

/// Derives the systematic folder path for an album: e.g., "Composer/Album".
pub fn derive_systematic_folder_name(manifest: &AlbumManifest) -> String {
    if let Some(ref path) = manifest.album_path {
        let trimmed = path.trim().trim_matches(['/', '\\']);
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }

    let composer = manifest
        .composers
        .first()
        .map(|s| sanitize_path_segment(s))
        .unwrap_or_else(|| "Various Composers".to_string());

    let album = sanitize_path_segment(&manifest.title);
    format!("{}/{}", composer, album)
}

/// Creates a `MasterAlbumSummary` from an `AlbumManifest`.
pub fn build_master_album_summary(manifest: &AlbumManifest, relative_folder: &str) -> MasterAlbumSummary {
    let total_duration_ms = manifest.tracks.iter().map(|t| t.audio.duration_ms).sum();
    let total_size_bytes = manifest.tracks.iter().map(|t| t.file_size_bytes).sum();

    MasterAlbumSummary {
        album_id: manifest.album_id.clone(),
        title: manifest.title.clone(),
        composers: manifest.composers.clone(),
        conductors: manifest.conductors.clone(),
        ensembles: manifest.ensembles.clone(),
        soloists: manifest.soloists.clone(),
        catalog_numbers: manifest.catalog_numbers.clone(),
        year: manifest.year.clone(),
        relative_folder: relative_folder.to_string(),
        artwork_file_name: manifest.artwork_file_name.clone(),
        track_count: manifest.tracks.len(),
        total_duration_ms,
        total_size_bytes,
        updated_at: Some(manifest.updated_at.clone()),
        content_fingerprint: Some(compute_album_content_fingerprint(manifest)),
    }
}

/// Builds a `MasterLibraryIndex` from a list of album summaries.
pub fn build_master_library_index(albums: Vec<MasterAlbumSummary>) -> MasterLibraryIndex {
    MasterLibraryIndex {
        manifest_version: CURRENT_MANIFEST_VERSION,
        updated_at: Utc::now().to_rfc3339(),
        albums,
    }
}

pub fn serialize_manifest(manifest: &AlbumManifest) -> Result<String, serde_json::Error> {
    serde_json::to_string_pretty(manifest)
}

pub fn deserialize_manifest(json: &str) -> Result<AlbumManifest, serde_json::Error> {
    serde_json::from_str(json)
}

pub fn serialize_master_index(index: &MasterLibraryIndex) -> Result<String, serde_json::Error> {
    serde_json::to_string_pretty(index)
}

pub fn deserialize_master_index(json: &str) -> Result<MasterLibraryIndex, serde_json::Error> {
    serde_json::from_str(json)
}

/// Creates a `RemotePlaylistManifest` from a `Playlist` and resolved `RemotePlaylistTrack`s.
pub fn build_remote_playlist_manifest(
    playlist: &Playlist,
    tracks: Vec<RemotePlaylistTrack>,
) -> RemotePlaylistManifest {
    RemotePlaylistManifest {
        manifest_version: CURRENT_MANIFEST_VERSION,
        playlist_id: playlist.id.clone(),
        name: playlist.name.clone(),
        collage_seed: playlist.collage_seed,
        created_at: playlist.created_at.clone(),
        updated_at: Utc::now().to_rfc3339(),
        tracks,
    }
}

/// Builds an M3U8 string with relative paths for a remote playlist located in `playlists/`.
pub fn build_remote_playlist_m3u8(manifest: &RemotePlaylistManifest) -> String {
    let mut lines = vec!["#EXTM3U".to_string()];
    for track in &manifest.tracks {
        let duration_secs = track.duration_ms / 1000;
        let display = match (&track.composer, &track.title) {
            (Some(c), t) if !c.trim().is_empty() => format!("{} - {}", c.trim(), t.trim()),
            _ => track.title.trim().to_string(),
        };
        lines.push(format!("#EXTINF:{duration_secs},{display}"));
        lines.push(format!("../{}", track.relative_path.trim_start_matches('/')));
    }
    lines.join("\r\n")
}

/// Builds a `MasterPlaylistIndex` from a list of playlist summaries.
pub fn build_master_playlist_index(playlists: Vec<RemotePlaylistSummary>) -> MasterPlaylistIndex {
    MasterPlaylistIndex {
        manifest_version: CURRENT_MANIFEST_VERSION,
        updated_at: Utc::now().to_rfc3339(),
        playlists,
    }
}

pub fn serialize_playlist_manifest(manifest: &RemotePlaylistManifest) -> Result<String, serde_json::Error> {
    serde_json::to_string_pretty(manifest)
}

pub fn deserialize_playlist_manifest(json: &str) -> Result<RemotePlaylistManifest, serde_json::Error> {
    serde_json::from_str(json)
}

pub fn serialize_master_playlist_index(index: &MasterPlaylistIndex) -> Result<String, serde_json::Error> {
    serde_json::to_string_pretty(index)
}

pub fn deserialize_master_playlist_index(json: &str) -> Result<MasterPlaylistIndex, serde_json::Error> {
    serde_json::from_str(json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aria_domain::AudioPropertiesSnapshot;
    use std::collections::BTreeMap;

    #[test]
    fn test_sanitize_path_segment() {
        assert_eq!(
            sanitize_path_segment("Symphony No. 9 in D minor, Op. 125: Choral"),
            "Symphony No. 9 in D minor, Op. 125_ Choral"
        );
        assert_eq!(sanitize_path_segment("  ...test/folder...  "), "test_folder");
        assert_eq!(sanitize_path_segment(""), "Unknown");
    }

    #[test]
    fn test_disc_directory_and_album_id() {
        assert!(is_disc_directory_name("Disc 1"));
        assert!(is_disc_directory_name("Disc 02"));
        assert!(is_disc_directory_name("disc 10"));
        assert!(is_disc_directory_name("CD 1"));
        assert!(is_disc_directory_name("CD2"));
        assert!(is_disc_directory_name("Disk 3"));
        assert!(is_disc_directory_name("Vol. 1"));
        assert!(is_disc_directory_name("Volume 2"));
        assert!(is_disc_directory_name("Part 1"));
        assert!(!is_disc_directory_name("Discovery"));
        assert!(!is_disc_directory_name("Discus"));
        assert!(!is_disc_directory_name("Partita No. 1"));
        assert!(!is_disc_directory_name("Volume"));

        let single_disc_path = "G:\\Music\\Vivaldi - Four Seasons (1994)\\01.flac";
        assert_eq!(
            effective_album_directory(single_disc_path),
            "G:\\Music\\Vivaldi - Four Seasons (1994)"
        );

        let multi_disc1 = "G:\\Music\\Bach - Mass\\Disc 1\\01.flac";
        let multi_disc2 = "G:\\Music\\Bach - Mass\\Disc 2\\01.flac";
        assert_eq!(
            effective_album_directory(multi_disc1),
            "G:\\Music\\Bach - Mass"
        );
        assert_eq!(
            effective_album_directory(multi_disc2),
            "G:\\Music\\Bach - Mass"
        );

        let mut t1 = ScannedTrack {
            path: multi_disc1.to_string(),
            ..Default::default()
        };
        t1.mapped_fields.insert("album".into(), vec!["Mass in B Minor".into()]);

        let mut t2 = ScannedTrack {
            path: multi_disc2.to_string(),
            ..Default::default()
        };
        t2.mapped_fields.insert("album".into(), vec!["Mass in B Minor".into()]);

        assert_eq!(album_id_for_track(&t1), album_id_for_track(&t2));
        assert_eq!(
            album_id_for_track(&t1),
            "mass in b minor::g:/music/bach - mass"
        );

        // Different recordings with same album name get different IDs
        let mut t3_other_recording = ScannedTrack {
            path: "G:\\Music\\Gardiner - Mass\\01.flac".to_string(),
            ..Default::default()
        };
        t3_other_recording.mapped_fields.insert("album".into(), vec!["Mass in B Minor".into()]);
        assert_ne!(album_id_for_track(&t1), album_id_for_track(&t3_other_recording));
    }

    #[test]
    fn test_deterministic_album_and_track_id() {
        let composers = vec!["Ludwig van Beethoven".to_string()];
        let catalogs = vec!["Op. 125".to_string()];

        let id1 = derive_canonical_album_id("Symphony No. 9", &composers, &catalogs);
        let id2 = derive_canonical_album_id("  symphony no. 9  ", &composers, &catalogs);
        assert_eq!(id1, id2);
        assert!(id1.starts_with("alb_"));

        let trk1 = derive_canonical_track_id(&id1, Some("1"), Some("1"), "Allegro", "01.flac");
        let trk2 = derive_canonical_track_id(&id1, Some("1"), Some("1"), "allegro", "01.flac");
        assert_eq!(trk1, trk2);
        assert!(trk1.starts_with("trk_"));
    }

    #[test]
    fn test_derive_systematic_file_name() {
        let name1 = derive_systematic_file_name(Some("1"), Some("4"), "Finale: Ode to Joy", "orig.flac");
        assert_eq!(name1, "04 - Finale_ Ode to Joy.flac");

        let name2 = derive_systematic_file_name(Some("2"), Some("1"), "Act II", "orig.flac");
        assert_eq!(name2, "2-01 - Act II.flac");
    }

    #[test]
    fn test_manifest_round_trip_serialization() {
        let mut mapped = BTreeMap::new();
        mapped.insert("composer".to_string(), vec!["J.S. Bach".to_string()]);
        mapped.insert("title".to_string(), vec!["Prelude in C Major".to_string()]);
        mapped.insert("track_number".to_string(), vec!["1".to_string()]);

        let track = ScannedTrack {
            id: "local_id".to_string(),
            path: "local_path.flac".to_string(),
            file_name: "prelude.flac".to_string(),
            album_art_path: None,
            file_size_bytes: None,
            modified_unix_secs: None,
            audio: AudioPropertiesSnapshot {
                format: "FLAC".to_string(),
                duration_ms: 120_000,
                sample_rate: Some(96000),
                bit_depth: Some(24),
                channels: Some(2),
            },
            raw_tags: BTreeMap::new(),
            mapped_fields: mapped,
        };

        let manifest = build_album_manifest(
            "Well-Tempered Clavier",
            &[track],
            Some("cover.jpg".to_string()),
            false,
        )
        .expect("build manifest");

        assert_eq!(manifest.composers, vec!["J.S. Bach".to_string()]);
        assert_eq!(manifest.tracks.len(), 1);
        assert_eq!(manifest.tracks[0].relative_file_name, "01 - Prelude in C Major.flac");

        let json = serialize_manifest(&manifest).expect("serialize");
        let deserialized = deserialize_manifest(&json).expect("deserialize");
        assert_eq!(manifest, deserialized);

        let folder = derive_systematic_folder_name(&manifest);
        assert_eq!(folder, "J.S. Bach/Well-Tempered Clavier");

        let summary = build_master_album_summary(&manifest, &folder);
        assert_eq!(summary.track_count, 1);
        assert_eq!(summary.total_duration_ms, 120_000);
        assert_eq!(summary.updated_at, Some(manifest.updated_at.clone()));

        let master_index = build_master_library_index(vec![summary]);
        let index_json = serialize_master_index(&master_index).expect("serialize master");
        let deserialized_index = deserialize_master_index(&index_json).expect("deserialize master");
        assert_eq!(master_index, deserialized_index);
    }

    #[test]
    fn test_remote_playlist_manifest_and_m3u8_roundtrip() {
        let playlist = Playlist {
            id: "my-favorites-123".to_string(),
            name: "Favorites".to_string(),
            collage_seed: 42,
            track_ids: vec!["trk_1".to_string()],
            created_at: Some("2026-10-21T10:00:00Z".to_string()),
        };

        let tracks = vec![RemotePlaylistTrack {
            track_id: "trk_1".to_string(),
            relative_path: "J.S. Bach/Well-Tempered Clavier/01 - Prelude.flac".to_string(),
            title: "Prelude in C Major".to_string(),
            composer: Some("J.S. Bach".to_string()),
            album: Some("Well-Tempered Clavier".to_string()),
            duration_ms: 120_000,
        }];

        let manifest = build_remote_playlist_manifest(&playlist, tracks);
        assert_eq!(manifest.playlist_id, "my-favorites-123");
        assert_eq!(manifest.name, "Favorites");
        assert_eq!(manifest.tracks.len(), 1);

        let json = serialize_playlist_manifest(&manifest).expect("serialize playlist manifest");
        let deserialized = deserialize_playlist_manifest(&json).expect("deserialize playlist manifest");
        assert_eq!(manifest, deserialized);

        let m3u8 = build_remote_playlist_m3u8(&manifest);
        assert!(m3u8.starts_with("#EXTM3U\r\n#EXTINF:120,J.S. Bach - Prelude in C Major\r\n../J.S. Bach/Well-Tempered Clavier/01 - Prelude.flac"));

        let summary = RemotePlaylistSummary {
            playlist_id: manifest.playlist_id.clone(),
            name: manifest.name.clone(),
            track_count: manifest.tracks.len(),
            updated_at: manifest.updated_at.clone(),
            relative_path: format!("playlists/{}.json", manifest.playlist_id),
            m3u_path: Some("playlists/Favorites.m3u8".to_string()),
        };

        let index = build_master_playlist_index(vec![summary]);
        let index_json = serialize_master_playlist_index(&index).expect("serialize playlist index");
        let deserialized_index = deserialize_master_playlist_index(&index_json).expect("deserialize playlist index");
        assert_eq!(index, deserialized_index);
    }

    #[test]
    fn test_album_manifest_and_folder_differentiates_performances() {
        let m1 = AlbumManifest {
            manifest_version: CURRENT_MANIFEST_VERSION,
            album_id: "alb_1".into(),
            title: "The Four Seasons".into(),
            album_path: Some("Classical/Vivaldi/The Four Seasons (Antonini)".into()),
            composers: vec!["Antonio Vivaldi".into()],
            conductors: vec!["Giovanni Antonini".into()],
            ensembles: vec!["Il Giardino Armonico".into()],
            soloists: vec![],
            catalog_numbers: vec![],
            year: Some("1993".into()),
            artwork_file_name: None,
            artwork_checksum_sha256: None,
            updated_at: "2026-10-30T00:00:00Z".into(),
            tracks: vec![],
        };

        let m2 = AlbumManifest {
            manifest_version: CURRENT_MANIFEST_VERSION,
            album_id: "alb_2".into(),
            title: "The Four Seasons".into(),
            album_path: Some("Classical/Vivaldi/The Four Seasons (Ozawa)".into()),
            composers: vec!["Antonio Vivaldi".into()],
            conductors: vec!["Seiji Ozawa".into()],
            ensembles: vec!["Boston Symphony Orchestra".into()],
            soloists: vec!["Itzhak Perlman".into()],
            catalog_numbers: vec![],
            year: Some("1981".into()),
            artwork_file_name: None,
            artwork_checksum_sha256: None,
            updated_at: "2026-10-30T00:00:00Z".into(),
            tracks: vec![],
        };

        let f1 = derive_systematic_folder_name(&m1);
        let f2 = derive_systematic_folder_name(&m2);
        assert_ne!(f1, f2);
        assert_eq!(f1, "Classical/Vivaldi/The Four Seasons (Antonini)");
        assert_eq!(f2, "Classical/Vivaldi/The Four Seasons (Ozawa)");

        let id1 = derive_canonical_album_id_with_path(
            &m1.title,
            &m1.composers,
            &m1.catalog_numbers,
            m1.album_path.as_deref(),
        );
        let id2 = derive_canonical_album_id_with_path(
            &m2.title,
            &m2.composers,
            &m2.catalog_numbers,
            m2.album_path.as_deref(),
        );
        assert_ne!(id1, id2, "Canonical album IDs must differ for different recordings");
    }

    #[test]
    fn test_derive_album_relative_path_and_multi_disc() {
        let roots = vec!["G:\\Music".to_string(), "D:/Classical".to_string()];

        let mut t1 = ScannedTrack {
            path: "G:\\Music\\Vivaldi - Four Seasons (Carmignola)\\Disc 1\\01.flac".to_string(),
            ..Default::default()
        };

        let mut t2 = ScannedTrack {
            path: "G:\\Music\\Vivaldi - Four Seasons (Carmignola)\\Disc 2\\01.flac".to_string(),
            ..Default::default()
        };

        let rel1 = derive_album_relative_path(&[t1.clone()], &roots);
        let rel2 = derive_album_relative_path(&[t2.clone()], &roots);
        assert_eq!(rel1, Some("Vivaldi - Four Seasons (Carmignola)".to_string()));
        assert_eq!(rel2, Some("Vivaldi - Four Seasons (Carmignola)".to_string()));
        assert_eq!(rel1, rel2);

        // Same album with different soloists on different tracks: album ID must be identical!
        t1.mapped_fields.insert("album".into(), vec!["Four Seasons".into()]);
        t1.mapped_fields.insert("soloist".into(), vec!["Giuliano Carmignola".into()]);

        t2.mapped_fields.insert("album".into(), vec!["Four Seasons".into()]);
        t2.mapped_fields.insert("soloist".into(), vec!["Mario Brunello".into()]);

        assert_eq!(
            album_id_for_track(&t1),
            album_id_for_track(&t2),
            "Tracks with different soloists on the same album must NOT split into different albums"
        );

        // Remote track tagging with album_path
        let mut r1 = ScannedTrack {
            path: "remote://target_1/Vivaldi - Four Seasons (Carmignola)/01.flac".to_string(),
            ..Default::default()
        };
        r1.mapped_fields.insert("album".into(), vec!["Four Seasons".into()]);
        r1.mapped_fields.insert("album_path".into(), vec!["Vivaldi - Four Seasons (Carmignola)".into()]);

        let mut r2 = ScannedTrack {
            path: "remote://target_1/Vivaldi - Four Seasons (Carmignola)/02.flac".to_string(),
            ..Default::default()
        };
        r2.mapped_fields.insert("album".into(), vec!["Four Seasons".into()]);
        r2.mapped_fields.insert("album_path".into(), vec!["Vivaldi - Four Seasons (Carmignola)".into()]);
        r2.mapped_fields.insert("soloist".into(), vec!["Guest Soloist".into()]);

        assert_eq!(
            album_id_for_track(&r1),
            album_id_for_track(&r2),
            "Remote tracks with different soloists must NOT split"
        );
        assert_eq!(
            album_id_for_track(&r1),
            "four seasons::remote://target_1/vivaldi - four seasons (carmignola)"
        );
    }

    #[test]
    fn test_derive_album_relative_path_handles_unicode_and_prefix_boundaries() {
        // Prefix boundary: G:\Music must NOT match G:\Music2\Bach
        let roots = vec!["G:\\Music".to_string()];
        let sibling_track = ScannedTrack {
            path: "G:\\Music2\\Bach\\01.flac".to_string(),
            ..Default::default()
        };
        assert_eq!(derive_album_relative_path(&[sibling_track], &roots), None);

        // Unicode lowercase byte-length expansion (Turkish İ U+0130 -> i + combining dot) must NOT panic
        let unicode_roots = vec!["G:\\İstanbul".to_string()];
        let unicode_track = ScannedTrack {
            path: "G:\\İstanbul\\Bach\\Goldberg\\01.flac".to_string(),
            ..Default::default()
        };
        assert_eq!(
            derive_album_relative_path(&[unicode_track], &unicode_roots),
            Some("Bach/Goldberg".to_string())
        );
    }
}
