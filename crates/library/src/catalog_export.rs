//! Metadata-only classical catalog projection, LLM-compact serialization,
//! deterministic relevance pre-filtering, and atomic directory export for
//! external AI apps (Gemini Connected Folders / Gems, ChatGPT, Claude) and
//! Aria's built-in AI CLI/API assistant & MCP server.
//!
//! Security invariant: this module only inspects `ScannedTrack` metadata and
//! `Playlist` records; it never reads or writes credentials, tokens, or
//! `app_settings`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use aria_domain::{CatalogExportResult, CatalogExportSettings, Playlist, ScannedTrack};
use chrono::Utc;
use deunicode::deunicode;
use serde::Serialize;

use crate::manifest::album_id_for_track;
use crate::LibraryError;

pub const CATALOG_EXPORT_SCHEMA_VERSION: u32 = 1;
pub const CATALOG_EXPORT_MD_FILE: &str = "aria-catalog.md";
pub const CATALOG_EXPORT_JSON_FILE: &str = "aria-catalog.json";
pub const CATALOG_EXPORT_PLAYLISTS_MD_FILE: &str = "aria-playlists.md";
pub const CATALOG_EXPORT_README_FILE: &str = "README.txt";
pub const CATALOG_EXPORT_SHARDS_DIR: &str = "shards";
/// Target maximum Markdown file size per shard (~350 KB) so cloud-drive AI
/// readers (such as Gemini Google Drive read tools, which truncate around ~1 MB)
/// can read every shard completely without truncation.
pub const DEFAULT_MARKDOWN_SHARD_MAX_BYTES: usize = 350_000;
/// Maximum size for the inline album-only index inside `aria-catalog.md` when sharded.
const MAX_INLINE_ALBUM_INDEX_BYTES: usize = 600_000;

/// Controls which track sources are included in a catalog projection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CatalogSourceScope {
    /// Local + remote-only albums, automatically deduplicating synced remote
    /// mirrors whenever the same recording already exists locally (master mode).
    #[default]
    AllDeduplicated,
    /// Only local (non-`remote://`) tracks.
    LocalOnly,
    /// Only `remote://` tracks (deduplicating identical mirrors across remote targets).
    RemoteOnly,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ComposerCount {
    pub composer: String,
    pub album_count: u64,
    pub track_count: u64,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CatalogStats {
    pub album_count: u64,
    pub track_count: u64,
    pub playlist_count: u64,
    pub total_duration_ms: u64,
    pub unique_composers: u64,
    pub local_track_count: u64,
    pub remote_track_count: u64,
    pub synced_remote_album_count: u64,
    pub formats: BTreeMap<String, u64>,
    pub top_composers: Vec<ComposerCount>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CatalogTrack {
    pub short_id: String,
    pub track_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disc_number: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track_number: Option<String>,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub composers: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conductors: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ensembles: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub soloists: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub catalog_numbers: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<String>,
    pub duration_ms: u64,
    pub format: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bit_depth: Option<u8>,
    pub is_remote: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CatalogAlbum {
    pub short_id: String,
    pub album_id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub composers: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conductors: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ensembles: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub soloists: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub catalog_numbers: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub formats: Vec<String>,
    pub total_duration_ms: u64,
    pub track_count: usize,
    pub is_remote: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub synced_remote: bool,
    pub tracks: Vec<CatalogTrack>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CatalogPlaylistTrack {
    pub short_id: String,
    pub track_id: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub composer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CatalogPlaylist {
    pub id: String,
    pub name: String,
    pub track_count: usize,
    pub total_duration_ms: u64,
    pub tracks: Vec<CatalogPlaylistTrack>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogProjection {
    pub schema_version: u32,
    pub generated_at: String,
    pub stats: CatalogStats,
    pub albums: Vec<CatalogAlbum>,
    pub playlists: Vec<CatalogPlaylist>,
    #[serde(skip)]
    pub track_id_by_short: HashMap<String, String>,
    #[serde(skip)]
    pub album_id_by_short: HashMap<String, String>,
    #[serde(skip)]
    pub short_by_track_id: HashMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct CompactAiCatalog {
    pub text: String,
    pub total_tracks: u64,
    pub sent_tracks: u64,
    pub was_prefiltered: bool,
}

/// Default directory for read-only catalog exports (separate from `aria.sqlite3`).
pub fn default_catalog_export_dir() -> PathBuf {
    #[cfg(target_os = "android")]
    let base_dir = aria_domain::android_files_dir();

    #[cfg(not(target_os = "android"))]
    let base_dir = dirs::data_local_dir()
        .or_else(|| std::env::current_dir().ok().map(|dir| dir.join(".cache")))
        .unwrap_or_else(std::env::temp_dir);

    base_dir.join("Aria").join("catalog-export")
}

fn is_generational_or_ordinal_suffix(token: &str) -> bool {
    let cleaned = fold_search_text(token);
    let trimmed = cleaned.trim_matches(|c: char| !c.is_ascii_alphanumeric());
    matches!(
        trimmed,
        "i" | "ii"
            | "iii"
            | "iv"
            | "v"
            | "vi"
            | "vii"
            | "viii"
            | "ix"
            | "x"
            | "jr"
            | "sr"
            | "junior"
            | "senior"
            | "fils"
            | "pere"
            | "elder"
            | "younger"
            | "aine"
            | "jeune"
            | "vecchio"
            | "giovane"
    )
}

fn is_multiword_name_suffix(tail_words: &[&str]) -> bool {
    if tail_words.len() != 2 {
        return false;
    }
    let a = fold_search_text(tail_words[0]);
    let b = fold_search_text(tail_words[1]);
    let a = a.trim_matches(|c: char| !c.is_ascii_alphanumeric());
    let b = b.trim_matches(|c: char| !c.is_ascii_alphanumeric());
    matches!(
        (a, b),
        ("the", "elder")
            | ("the", "younger")
            | ("le", "jeune")
            | ("le", "grand")
            | ("il", "vecchio")
            | ("il", "giovane")
            | ("der", "altere")
            | ("der", "jungere")
            | ("d", "a")
            | ("d", "j")
    )
}

fn strip_trailing_name_suffixes<'a>(tokens: &[&'a str]) -> Vec<&'a str> {
    let mut end = tokens.len();
    loop {
        if end >= 3 && is_multiword_name_suffix(&tokens[end - 2..end]) {
            end -= 2;
            continue;
        }
        if end >= 2 && is_generational_or_ordinal_suffix(tokens[end - 1]) {
            end -= 1;
            continue;
        }
        break;
    }
    tokens[..end].to_vec()
}

fn is_only_suffix_phrase(phrase: &str) -> bool {
    let words: Vec<&str> = phrase.split_whitespace().collect();
    if words.is_empty() {
        return false;
    }
    if words.len() == 1 {
        return is_generational_or_ordinal_suffix(words[0]);
    }
    if words.len() == 2 {
        return is_multiword_name_suffix(&words);
    }
    false
}

/// Extracts a composer's surname for classical A–Z sorting and sharding.
/// Handles `"Last, First"`, `"Ludwig van Beethoven"`, `"Johann Sebastian Bach"`,
/// generational/ordinal suffixes (`I`, `II`, `III`, `Jr.`, `Sr.`, `fils`, `père`,
/// `the Elder`, `the Younger`), `"Robert L. Burns, Jr."`, and trailing lifespan
/// notes like `"Ludwig van Beethoven (1770-1827)"`.
pub fn extract_composer_surname(name: &str) -> String {
    let first = name.split(['/', ';']).next().unwrap_or("").trim();
    if first.is_empty() {
        return String::new();
    }
    let without_parens = first.split('(').next().unwrap_or(first).trim();

    if let Some((before_comma, after_comma)) = without_parens.split_once(',') {
        let before = before_comma.trim();
        let after = after_comma.trim();
        if !before.is_empty() && !is_only_suffix_phrase(after) {
            let tokens: Vec<&str> = before.split_whitespace().collect();
            let stripped = strip_trailing_name_suffixes(&tokens);
            let joined = stripped.join(" ");
            let candidate = joined.trim_matches(|c: char| !c.is_alphanumeric());
            if !candidate.is_empty() {
                return candidate.to_string();
            }
        }
        // e.g. "Robert L. Burns, Jr." -> fall through using the part before the comma
        let tokens: Vec<&str> = before.split_whitespace().collect();
        let stripped = strip_trailing_name_suffixes(&tokens);
        if let Some(last) = stripped.last() {
            let candidate = last.trim_matches(|c: char| !c.is_alphanumeric());
            if !candidate.is_empty() {
                return candidate.to_string();
            }
        }
    }

    let tokens: Vec<&str> = without_parens.split_whitespace().collect();
    let stripped = strip_trailing_name_suffixes(&tokens);
    stripped
        .last()
        .map(|s| s.trim_matches(|c: char| !c.is_alphanumeric()).to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| without_parens.to_string())
}

/// Normalizes a string for accent-insensitive, case-insensitive classical search.
pub fn fold_search_text(input: &str) -> String {
    deunicode(input).to_lowercase()
}

/// Formats milliseconds as `M:SS` or `H:MM:SS`.
pub fn format_duration_mmss(ms: u64) -> String {
    let total_secs = ms / 1000;
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}")
    } else {
        format!("{mins}:{secs:02}")
    }
}

/// Formats milliseconds as human-readable `Xh Ym` or `Ym Zs`.
pub fn format_duration_hms(ms: u64) -> String {
    let total_secs = ms / 1000;
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    if hours > 0 {
        format!("{hours}h {mins:02}m")
    } else if mins > 0 {
        format!("{mins}m {secs:02}s")
    } else {
        format!("{secs}s")
    }
}

fn field_values(track: &ScannedTrack, key: &str) -> Vec<String> {
    let Some(values) = track.mapped_fields.get(key) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for raw in values {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && !out.iter().any(|existing: &String| existing.eq_ignore_ascii_case(trimmed)) {
            out.push(trimmed.to_string());
        }
    }
    out
}

fn first_field_value(track: &ScannedTrack, key: &str) -> Option<String> {
    track
        .mapped_fields
        .get(key)
        .and_then(|vals| vals.iter().find(|v| !v.trim().is_empty()))
        .map(|v| v.trim().to_string())
}

fn parse_leading_number(raw: Option<&str>) -> u32 {
    let Some(s) = raw else {
        return u32::MAX;
    };
    let digits: String = s
        .trim()
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse::<u32>().unwrap_or(u32::MAX)
}

fn push_unique_ci(target: &mut Vec<String>, values: &[String]) {
    for val in values {
        let trimmed = val.trim();
        if !trimmed.is_empty() && !target.iter().any(|existing| existing.eq_ignore_ascii_case(trimmed)) {
            target.push(trimmed.to_string());
        }
    }
}

fn format_audio_label(track: &ScannedTrack) -> String {
    let fmt = if track.audio.format.trim().is_empty() {
        "AUDIO"
    } else {
        track.audio.format.trim()
    };
    match (track.audio.bit_depth, track.audio.sample_rate) {
        (Some(bits), Some(sr)) if bits > 0 && sr > 0 => {
            if sr.is_multiple_of(1000) {
                format!("{fmt} {bits}b/{}k", sr / 1000)
            } else {
                format!("{fmt} {bits}b/{:.1}k", sr as f64 / 1000.0)
            }
        }
        (_, Some(sr)) if sr > 0 => {
            if sr.is_multiple_of(1000) {
                format!("{fmt} {}k", sr / 1000)
            } else {
                format!("{fmt} {:.1}k", sr as f64 / 1000.0)
            }
        }
        _ => fmt.to_string(),
    }
}

fn sorted_folded_unique(values: &[String]) -> Vec<String> {
    let mut out: Vec<String> = values
        .iter()
        .map(|s| fold_search_text(s.trim()))
        .filter(|s| !s.is_empty())
        .collect();
    out.sort();
    out.dedup();
    out
}

fn optional_performers_compatible(a: &[String], b: &[String]) -> bool {
    if a.is_empty() || b.is_empty() {
        return true;
    }
    a == b
}

/// Builds a deterministic, metadata-only classical catalog projection with
/// album grouping, remote-mirror deduplication, and short surrogate IDs (`A1`, `T1`, ...).
pub fn build_catalog_projection(
    tracks: &[ScannedTrack],
    playlists: &[Playlist],
    include_remote: bool,
) -> CatalogProjection {
    let scope = if include_remote {
        CatalogSourceScope::AllDeduplicated
    } else {
        CatalogSourceScope::LocalOnly
    };
    build_catalog_projection_with_scope(tracks, playlists, scope)
}

/// Builds a catalog projection under an explicit [`CatalogSourceScope`]:
/// - `AllDeduplicated`: keeps local-only albums, remote-only albums, and local
///   master albums (marking synced remote copies as `synced_remote = true` and
///   dropping duplicate remote mirror rows so counts and runtimes stay exact).
/// - `LocalOnly`: includes only local tracks.
/// - `RemoteOnly`: includes only `remote://` tracks (deduplicating mirrors across
///   multiple remote targets).
pub fn build_catalog_projection_with_scope(
    tracks: &[ScannedTrack],
    playlists: &[Playlist],
    scope: CatalogSourceScope,
) -> CatalogProjection {
    let mut grouped: BTreeMap<String, Vec<&ScannedTrack>> = BTreeMap::new();

    for track in tracks {
        let is_remote = track.path.starts_with("remote://");
        match scope {
            CatalogSourceScope::LocalOnly if is_remote => continue,
            CatalogSourceScope::RemoteOnly if !is_remote => continue,
            _ => {}
        }

        let album_id = album_id_for_track(track);
        grouped.entry(album_id).or_default().push(track);
    }

    struct RawAlbumGroup<'a> {
        album_id: String,
        title: String,
        sort_surname: String,
        sort_composer: String,
        sort_title: String,
        is_remote: bool,
        synced_remote: bool,
        total_duration_ms: u64,
        dedupe_composers: Vec<String>,
        dedupe_conductors: Vec<String>,
        dedupe_ensembles: Vec<String>,
        dedupe_soloists: Vec<String>,
        first_track_folded: String,
        last_track_folded: String,
        tracks: Vec<&'a ScannedTrack>,
    }

    let mut raw_groups: Vec<RawAlbumGroup<'_>> = grouped
        .into_iter()
        .map(|(album_id, mut group_tracks)| {
            group_tracks.sort_by(|a, b| {
                let da = parse_leading_number(first_field_value(a, "disk_number").as_deref());
                let db = parse_leading_number(first_field_value(b, "disk_number").as_deref());
                let ta = parse_leading_number(first_field_value(a, "track_number").as_deref());
                let tb = parse_leading_number(first_field_value(b, "track_number").as_deref());
                da.cmp(&db)
                    .then_with(|| ta.cmp(&tb))
                    .then_with(|| a.file_name.to_lowercase().cmp(&b.file_name.to_lowercase()))
                    .then_with(|| a.id.cmp(&b.id))
            });

            let title = group_tracks
                .iter()
                .find_map(|t| first_field_value(t, "album"))
                .unwrap_or_else(|| "Untitled Album".to_string());
            let first_composer = group_tracks
                .iter()
                .find_map(|t| first_field_value(t, "composer"))
                .unwrap_or_default();
            let surname = extract_composer_surname(&first_composer);

            let mut composers_raw = Vec::new();
            let mut conductors_raw = Vec::new();
            let mut ensembles_raw = Vec::new();
            let mut soloists_raw = Vec::new();
            let mut total_duration_ms = 0u64;
            let mut all_remote = true;

            for t in &group_tracks {
                if !t.path.starts_with("remote://") {
                    all_remote = false;
                }
                total_duration_ms = total_duration_ms.saturating_add(t.audio.duration_ms);
                push_unique_ci(&mut composers_raw, &field_values(t, "composer"));
                push_unique_ci(&mut conductors_raw, &field_values(t, "conductor"));
                push_unique_ci(&mut ensembles_raw, &field_values(t, "ensemble"));
                push_unique_ci(&mut soloists_raw, &field_values(t, "soloist"));
            }

            let first_track_folded = group_tracks
                .first()
                .map(|t| {
                    fold_search_text(
                        first_field_value(t, "title")
                            .as_deref()
                            .unwrap_or(&t.file_name),
                    )
                })
                .unwrap_or_default();
            let last_track_folded = group_tracks
                .last()
                .map(|t| {
                    fold_search_text(
                        first_field_value(t, "title")
                            .as_deref()
                            .unwrap_or(&t.file_name),
                    )
                })
                .unwrap_or_default();

            RawAlbumGroup {
                album_id,
                sort_surname: fold_search_text(&surname),
                sort_composer: fold_search_text(&first_composer),
                sort_title: fold_search_text(&title),
                title,
                is_remote: all_remote && !group_tracks.is_empty(),
                synced_remote: false,
                total_duration_ms,
                dedupe_composers: sorted_folded_unique(&composers_raw),
                dedupe_conductors: sorted_folded_unique(&conductors_raw),
                dedupe_ensembles: sorted_folded_unique(&ensembles_raw),
                dedupe_soloists: sorted_folded_unique(&soloists_raw),
                first_track_folded,
                last_track_folded,
                tracks: group_tracks,
            }
        })
        .collect();

    // Process local albums first so local copies always win as the canonical master
    // when deduplicating synced remote mirrors.
    raw_groups.sort_by(|a, b| {
        a.is_remote
            .cmp(&b.is_remote)
            .then_with(|| a.album_id.cmp(&b.album_id))
    });

    let mut deduped_groups: Vec<RawAlbumGroup<'_>> = Vec::with_capacity(raw_groups.len());
    // Maps deduplicated mirror track IDs -> canonical kept track ID so playlists stay intact.
    let mut aliased_track_ids: HashMap<String, String> = HashMap::new();

    for cand in raw_groups {
        let mut matched_master_idx: Option<usize> = None;
        if cand.is_remote {
            for (idx, existing) in deduped_groups.iter().enumerate() {
                if existing.sort_title != cand.sort_title
                    || existing.tracks.len() != cand.tracks.len()
                    || existing.dedupe_composers != cand.dedupe_composers
                    || existing.first_track_folded != cand.first_track_folded
                    || existing.last_track_folded != cand.last_track_folded
                {
                    continue;
                }
                if !optional_performers_compatible(
                    &existing.dedupe_conductors,
                    &cand.dedupe_conductors,
                ) || !optional_performers_compatible(
                    &existing.dedupe_ensembles,
                    &cand.dedupe_ensembles,
                ) || !optional_performers_compatible(
                    &existing.dedupe_soloists,
                    &cand.dedupe_soloists,
                ) {
                    continue;
                }
                if existing.total_duration_ms > 0 && cand.total_duration_ms > 0 {
                    let diff = existing.total_duration_ms.abs_diff(cand.total_duration_ms);
                    let tolerance = (existing.total_duration_ms / 100).max(3_000);
                    if diff > tolerance {
                        continue;
                    }
                }
                matched_master_idx = Some(idx);
                break;
            }
        }

        if let Some(master_idx) = matched_master_idx {
            let master = &mut deduped_groups[master_idx];
            if !master.is_remote {
                master.synced_remote = true;
            }
            for (mirror_trk, master_trk) in cand.tracks.iter().zip(master.tracks.iter()) {
                aliased_track_ids.insert(mirror_trk.id.clone(), master_trk.id.clone());
            }
        } else {
            deduped_groups.push(cand);
        }
    }

    deduped_groups.sort_by(|a, b| {
        let a_empty = a.sort_surname.is_empty();
        let b_empty = b.sort_surname.is_empty();
        a_empty
            .cmp(&b_empty)
            .then_with(|| a.sort_surname.cmp(&b.sort_surname))
            .then_with(|| a.sort_composer.cmp(&b.sort_composer))
            .then_with(|| a.sort_title.cmp(&b.sort_title))
            .then_with(|| a.album_id.cmp(&b.album_id))
    });

    let mut albums = Vec::with_capacity(deduped_groups.len());
    let mut track_id_by_short = HashMap::new();
    let mut short_by_track_id = HashMap::new();
    let mut album_id_by_short = HashMap::new();
    let mut track_meta_by_id: HashMap<&str, (&str, Option<String>, &str, u64)> = HashMap::new();
    let mut format_counts: BTreeMap<String, u64> = BTreeMap::new();
    let mut local_track_count = 0u64;
    let mut remote_track_count = 0u64;
    let mut synced_remote_album_count = 0u64;
    let mut total_duration_ms = 0u64;

    // Keyed by folded composer -> (display_name, album_count, track_count)
    let mut composer_stats: HashMap<String, (String, u64, u64)> = HashMap::new();

    let mut next_track_num = 1u64;
    for (album_idx, group) in deduped_groups.into_iter().enumerate() {
        let album_short_id = format!("A{}", album_idx + 1);
        album_id_by_short.insert(album_short_id.clone(), group.album_id.clone());

        let mut album_composers = Vec::new();
        let mut album_conductors = Vec::new();
        let mut album_ensembles = Vec::new();
        let mut album_soloists = Vec::new();
        let mut album_catalogs = Vec::new();
        let mut album_formats = Vec::new();
        let mut album_year: Option<String> = None;
        let mut album_duration_ms = 0u64;
        let mut all_remote = true;

        let mut catalog_tracks = Vec::with_capacity(group.tracks.len());
        let mut album_composer_keys_seen: HashSet<String> = HashSet::new();

        for track in group.tracks {
            let short_id = format!("T{next_track_num}");
            next_track_num += 1;

            let title = first_field_value(track, "title").unwrap_or_else(|| track.file_name.clone());
            let work = first_field_value(track, "work");
            let disc_number = first_field_value(track, "disk_number");
            let track_number = first_field_value(track, "track_number");
            let composers = field_values(track, "composer");
            let conductors = field_values(track, "conductor");
            let ensembles = field_values(track, "ensemble");
            let soloists = field_values(track, "soloist");
            let catalog_numbers = field_values(track, "catalog");
            let year = first_field_value(track, "year");
            let is_remote = track.path.starts_with("remote://");
            if is_remote {
                remote_track_count += 1;
            } else {
                local_track_count += 1;
                all_remote = false;
            }

            let fmt_key = if track.audio.format.trim().is_empty() {
                "UNKNOWN".to_string()
            } else {
                track.audio.format.trim().to_uppercase()
            };
            *format_counts.entry(fmt_key).or_insert(0) += 1;
            total_duration_ms = total_duration_ms.saturating_add(track.audio.duration_ms);

            if album_year.is_none() {
                album_year = year.clone();
            }
            push_unique_ci(&mut album_composers, &composers);
            push_unique_ci(&mut album_conductors, &conductors);
            push_unique_ci(&mut album_ensembles, &ensembles);
            push_unique_ci(&mut album_soloists, &soloists);
            push_unique_ci(&mut album_catalogs, &catalog_numbers);
            let audio_label = format_audio_label(track);
            push_unique_ci(&mut album_formats, &[audio_label]);

            for c in &composers {
                let key = fold_search_text(c);
                let entry = composer_stats
                    .entry(key.clone())
                    .or_insert_with(|| (c.clone(), 0, 0));
                entry.2 += 1;
                if album_composer_keys_seen.insert(key) {
                    entry.1 += 1;
                }
            }

            album_duration_ms = album_duration_ms.saturating_add(track.audio.duration_ms);
            track_id_by_short.insert(short_id.clone(), track.id.clone());
            short_by_track_id.insert(track.id.clone(), short_id.clone());

            catalog_tracks.push(CatalogTrack {
                short_id,
                track_id: track.id.clone(),
                disc_number,
                track_number,
                title,
                work,
                composers,
                conductors,
                ensembles,
                soloists,
                catalog_numbers,
                year,
                duration_ms: track.audio.duration_ms,
                format: track.audio.format.clone(),
                sample_rate: track.audio.sample_rate,
                bit_depth: track.audio.bit_depth,
                is_remote,
            });
        }

        let track_count = catalog_tracks.len();
        if group.synced_remote {
            synced_remote_album_count += 1;
        }
        albums.push(CatalogAlbum {
            short_id: album_short_id,
            album_id: group.album_id,
            title: group.title,
            composers: album_composers,
            conductors: album_conductors,
            ensembles: album_ensembles,
            soloists: album_soloists,
            catalog_numbers: album_catalogs,
            year: album_year,
            formats: album_formats,
            total_duration_ms: album_duration_ms,
            track_count,
            is_remote: all_remote && track_count > 0,
            synced_remote: group.synced_remote,
            tracks: catalog_tracks,
        });
    }

    // Build quick lookup from album/tracks for playlist summaries
    for album in &albums {
        for trk in &album.tracks {
            track_meta_by_id.insert(
                trk.track_id.as_str(),
                (
                    trk.title.as_str(),
                    trk.composers.first().cloned(),
                    album.title.as_str(),
                    trk.duration_ms,
                ),
            );
        }
    }

    let mut catalog_playlists = Vec::with_capacity(playlists.len());
    for pl in playlists {
        let mut pl_tracks = Vec::new();
        let mut pl_duration_ms = 0u64;
        let mut seen_resolved = HashSet::new();
        for tid in &pl.track_ids {
            let resolved_tid = aliased_track_ids
                .get(tid)
                .map(String::as_str)
                .unwrap_or(tid.as_str());
            if !seen_resolved.insert(resolved_tid.to_string()) {
                continue;
            }
            if let (Some(short_id), Some((title, composer, album, dur))) = (
                short_by_track_id.get(resolved_tid),
                track_meta_by_id.get(resolved_tid),
            ) {
                pl_duration_ms = pl_duration_ms.saturating_add(*dur);
                pl_tracks.push(CatalogPlaylistTrack {
                    short_id: short_id.clone(),
                    track_id: resolved_tid.to_string(),
                    title: (*title).to_string(),
                    composer: composer.clone(),
                    album: Some((*album).to_string()),
                    duration_ms: *dur,
                });
            }
        }
        catalog_playlists.push(CatalogPlaylist {
            id: pl.id.clone(),
            name: pl.name.clone(),
            track_count: pl_tracks.len(),
            total_duration_ms: pl_duration_ms,
            tracks: pl_tracks,
        });
    }

    let mut top_composers: Vec<ComposerCount> = composer_stats
        .into_values()
        .map(|(composer, album_count, track_count)| ComposerCount {
            composer,
            album_count,
            track_count,
        })
        .collect();
    let unique_composers = top_composers.len() as u64;
    top_composers.sort_by(|a, b| {
        b.track_count
            .cmp(&a.track_count)
            .then_with(|| b.album_count.cmp(&a.album_count))
            .then_with(|| a.composer.to_lowercase().cmp(&b.composer.to_lowercase()))
    });
    top_composers.truncate(25);

    let total_tracks = next_track_num - 1;
    let stats = CatalogStats {
        album_count: albums.len() as u64,
        track_count: total_tracks,
        playlist_count: catalog_playlists.len() as u64,
        total_duration_ms,
        unique_composers,
        local_track_count,
        remote_track_count,
        synced_remote_album_count,
        formats: format_counts,
        top_composers,
    };

    CatalogProjection {
        schema_version: CATALOG_EXPORT_SCHEMA_VERSION,
        generated_at: Utc::now().to_rfc3339(),
        stats,
        albums,
        playlists: catalog_playlists,
        track_id_by_short,
        album_id_by_short,
        short_by_track_id,
    }
}

fn render_catalog_header_markdown(projection: &CatalogProjection) -> String {
    let mut out = String::with_capacity(1024);
    out.push_str("# Aria Classical Music Library Catalog\n\n");
    out.push_str(&format!("- **Updated:** {}\n", projection.generated_at));
    out.push_str(&format!(
        "- **Totals:** {} albums, {} tracks, {} playlists ({})\n",
        projection.stats.album_count,
        projection.stats.track_count,
        projection.stats.playlist_count,
        format_duration_hms(projection.stats.total_duration_ms)
    ));
    out.push_str("- **Sorting:** Alphabetical by primary composer surname (A–Z)\n");
    if !projection.stats.formats.is_empty() {
        let fmt_summary: Vec<String> = projection
            .stats
            .formats
            .iter()
            .map(|(k, v)| format!("{k}: {v}"))
            .collect();
        out.push_str(&format!("- **Formats:** {}\n", fmt_summary.join(", ")));
    }
    if !projection.stats.top_composers.is_empty() {
        let top: Vec<String> = projection
            .stats
            .top_composers
            .iter()
            .take(15)
            .map(|c| format!("{} ({} tracks)", c.composer, c.track_count))
            .collect();
        out.push_str(&format!("- **Top Composers:** {}\n", top.join(", ")));
    }
    out
}

fn render_album_markdown_block(album: &CatalogAlbum) -> String {
    let mut out = String::with_capacity(album.tracks.len() * 80 + 160);
    let year_suffix = album
        .year
        .as_deref()
        .map(|y| format!(" ({y})"))
        .unwrap_or_default();
    out.push_str(&format!(
        "### [{}] {}{}\n",
        album.short_id, album.title, year_suffix
    ));

    let mut meta_parts = Vec::new();
    if !album.composers.is_empty() {
        meta_parts.push(format!("**Composer:** {}", album.composers.join("; ")));
    }
    if !album.conductors.is_empty() {
        meta_parts.push(format!("**Conductor:** {}", album.conductors.join("; ")));
    }
    if !album.ensembles.is_empty() {
        meta_parts.push(format!("**Ensemble:** {}", album.ensembles.join("; ")));
    }
    if !album.soloists.is_empty() {
        meta_parts.push(format!("**Soloist:** {}", album.soloists.join("; ")));
    }
    if !album.catalog_numbers.is_empty() {
        meta_parts.push(format!("**Catalog:** {}", album.catalog_numbers.join(", ")));
    }
    if !album.formats.is_empty() {
        meta_parts.push(format!("**Audio:** {}", album.formats.join(", ")));
    }
    meta_parts.push(format!(
        "**Duration:** {}",
        format_duration_hms(album.total_duration_ms)
    ));
    if album.is_remote {
        meta_parts.push("**Source:** Remote".to_string());
    } else if album.synced_remote {
        meta_parts.push("**Source:** Local + Remote".to_string());
    }

    out.push_str(&meta_parts.join(" | "));
    out.push_str("\n\n");

    for trk in &album.tracks {
        let num_prefix = match (trk.disc_number.as_deref(), trk.track_number.as_deref()) {
            (Some(d), Some(t)) if !d.is_empty() && d != "1" => format!("{d}-{t}. "),
            (_, Some(t)) if !t.is_empty() => format!("{t}. "),
            _ => String::new(),
        };

        let mut extras = Vec::new();
        if album.composers.len() > 1 && !trk.composers.is_empty() {
            extras.push(trk.composers.join("; "));
        }
        if !trk.catalog_numbers.is_empty() {
            extras.push(trk.catalog_numbers.join(", "));
        }
        if let Some(work) = trk.work.as_deref() {
            if !trk.title.to_lowercase().contains(&work.to_lowercase()) {
                extras.push(work.to_string());
            }
        }
        let extras_str = if extras.is_empty() {
            String::new()
        } else {
            format!(" — {}", extras.join(" | "))
        };

        out.push_str(&format!(
            "- `[{}]` {}{}{extras_str} ({})\n",
            trk.short_id,
            num_prefix,
            trk.title,
            format_duration_mmss(trk.duration_ms)
        ));
    }
    out.push('\n');
    out
}

/// Renders a clean, human- and LLM-readable Markdown catalog (`aria-catalog.md`).
pub fn render_catalog_markdown(projection: &CatalogProjection) -> String {
    let mut out = render_catalog_header_markdown(projection);
    out.push_str("\n---\n\n## Albums & Tracks\n\n");
    for album in &projection.albums {
        out.push_str(&render_album_markdown_block(album));
    }
    out
}

fn album_surname_label(album: &CatalogAlbum) -> String {
    album
        .composers
        .first()
        .map(|c| extract_composer_surname(c))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Various".to_string())
}

fn slugify_filename_part(label: &str) -> String {
    let ascii = deunicode(label);
    let cleaned: String = ascii
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(18)
        .collect();
    if cleaned.is_empty() {
        "Various".to_string()
    } else {
        cleaned
    }
}

struct RenderedMarkdownShard {
    file_name: String,
    range_label: String,
    first_album_short: String,
    last_album_short: String,
    album_count: usize,
    track_count: usize,
    content: String,
    album_indices: Vec<usize>,
}

fn build_markdown_shards(
    projection: &CatalogProjection,
    max_shard_bytes: usize,
) -> Vec<RenderedMarkdownShard> {
    let blocks: Vec<String> = projection
        .albums
        .iter()
        .map(render_album_markdown_block)
        .collect();

    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut current_group: Vec<usize> = Vec::new();
    let mut current_bytes = 0usize;
    let body_budget = max_shard_bytes.saturating_sub(256).max(256);

    for (idx, block) in blocks.iter().enumerate() {
        if !current_group.is_empty() && current_bytes + block.len() > body_budget {
            groups.push(std::mem::take(&mut current_group));
            current_bytes = 0;
        }
        current_bytes += block.len();
        current_group.push(idx);
    }
    if !current_group.is_empty() {
        groups.push(current_group);
    }

    let total_shards = groups.len();
    let mut shards = Vec::with_capacity(total_shards);

    for (shard_idx, indices) in groups.into_iter().enumerate() {
        let first_album = &projection.albums[*indices.first().unwrap()];
        let last_album = &projection.albums[*indices.last().unwrap()];
        let start_label = album_surname_label(first_album);
        let end_label = album_surname_label(last_album);
        let range_label = if start_label.eq_ignore_ascii_case(&end_label) {
            start_label.clone()
        } else {
            format!("{start_label} – {end_label}")
        };
        let file_slug = if start_label.eq_ignore_ascii_case(&end_label) {
            slugify_filename_part(&start_label)
        } else {
            format!(
                "{}-to-{}",
                slugify_filename_part(&start_label),
                slugify_filename_part(&end_label)
            )
        };
        let file_name = format!("catalog-{:02}-{file_slug}.md", shard_idx + 1);

        let track_count: usize = indices
            .iter()
            .map(|&i| projection.albums[i].track_count)
            .sum();

        let mut content = String::new();
        content.push_str(&format!(
            "# Aria Catalog Shard {:02}/{:02}: {}\n\n",
            shard_idx + 1,
            total_shards,
            range_label
        ));
        content.push_str(&format!(
            "- **Updated:** {}\n- **Coverage:** `[{}]`–`[{}]` ({} albums, {} tracks)\n- **Master Index:** `../{}`\n\n---\n\n",
            projection.generated_at,
            first_album.short_id,
            last_album.short_id,
            indices.len(),
            track_count,
            CATALOG_EXPORT_MD_FILE,
        ));
        for &i in &indices {
            content.push_str(&blocks[i]);
        }

        shards.push(RenderedMarkdownShard {
            file_name,
            range_label,
            first_album_short: first_album.short_id.clone(),
            last_album_short: last_album.short_id.clone(),
            album_count: indices.len(),
            track_count,
            content,
            album_indices: indices,
        });
    }

    shards
}

fn render_compact_album_index_line(album: &CatalogAlbum, shard_file: &str) -> String {
    let year_suffix = album
        .year
        .as_deref()
        .map(|y| format!(" ({y})"))
        .unwrap_or_default();
    let mut parts = Vec::new();
    if !album.composers.is_empty() {
        parts.push(album.composers.join("; "));
    }
    if !album.conductors.is_empty() {
        parts.push(format!("cond: {}", album.conductors.join("; ")));
    }
    if !album.ensembles.is_empty() {
        parts.push(album.ensembles.join("; "));
    }
    if !album.soloists.is_empty() {
        parts.push(format!("sol: {}", album.soloists.join("; ")));
    }
    if !album.catalog_numbers.is_empty() {
        parts.push(album.catalog_numbers.join(", "));
    }
    if let Some(fmt) = album.formats.first() {
        parts.push(fmt.clone());
    }
    parts.push(format!(
        "{} trk ({})",
        album.track_count,
        format_duration_hms(album.total_duration_ms)
    ));
    if album.is_remote {
        parts.push("Remote".to_string());
    } else if album.synced_remote {
        parts.push("Local + Remote".to_string());
    }
    format!(
        "- `[{}]` **{}**{} — {} → `{}/{}`\n",
        album.short_id,
        album.title,
        year_suffix,
        parts.join(" | "),
        CATALOG_EXPORT_SHARDS_DIR,
        shard_file,
    )
}

fn render_sharded_master_markdown(
    projection: &CatalogProjection,
    shards: &[RenderedMarkdownShard],
) -> String {
    let mut out = render_catalog_header_markdown(projection);
    out.push_str(&format!(
        "- **Layout:** Sharded into {} tracklist files under `{}/` (each ≤ ~350 KB so AI cloud-drive readers never truncate).\n",
        shards.len(),
        CATALOG_EXPORT_SHARDS_DIR
    ));

    out.push_str("\n---\n\n## Shard Directory (Full Tracklists)\n\n");
    out.push_str("| Shard File | Composer Surname Range | Album IDs | Albums | Tracks | Size |\n");
    out.push_str("| --- | --- | --- | ---: | ---: | ---: |\n");
    for shard in shards {
        let kb = shard.content.len().div_ceil(1024);
        out.push_str(&format!(
            "| `{}/{}` | {} | `{}`–`{}` | {} | {} | {} KB |\n",
            CATALOG_EXPORT_SHARDS_DIR,
            shard.file_name,
            shard.range_label,
            shard.first_album_short,
            shard.last_album_short,
            shard.album_count,
            shard.track_count,
            kb,
        ));
    }

    // Build composer-to-shard lookup for instant navigation
    let mut album_to_shard: Vec<&str> = vec![""; projection.albums.len()];
    let mut composer_to_shards: BTreeMap<String, (String, u64, u64, Vec<String>)> = BTreeMap::new();
    for shard in shards {
        for &idx in &shard.album_indices {
            album_to_shard[idx] = &shard.file_name;
            let album = &projection.albums[idx];
            let mut seen_in_album = HashSet::new();
            for comp in &album.composers {
                let surname = extract_composer_surname(comp);
                let sort_key = format!("{}|{}", fold_search_text(&surname), fold_search_text(comp));
                let entry = composer_to_shards
                    .entry(sort_key)
                    .or_insert_with(|| (comp.clone(), 0, 0, Vec::new()));
                if seen_in_album.insert(comp.to_lowercase()) {
                    entry.1 += 1;
                }
                if !entry.3.iter().any(|f| f == &shard.file_name) {
                    entry.3.push(shard.file_name.clone());
                }
            }
            for trk in &album.tracks {
                for comp in &trk.composers {
                    let surname = extract_composer_surname(comp);
                    let sort_key =
                        format!("{}|{}", fold_search_text(&surname), fold_search_text(comp));
                    if let Some(entry) = composer_to_shards.get_mut(&sort_key) {
                        entry.2 += 1;
                    }
                }
            }
        }
    }

    out.push_str("\n---\n\n## Composer Index (A–Z by Surname)\n\n");
    for (composer, alb_cnt, trk_cnt, shard_files) in composer_to_shards.values() {
        let refs: Vec<String> = shard_files
            .iter()
            .map(|f| format!("`{CATALOG_EXPORT_SHARDS_DIR}/{f}`"))
            .collect();
        out.push_str(&format!(
            "- **{composer}** ({alb_cnt} albums, {trk_cnt} tracks) → {}\n",
            refs.join(", ")
        ));
    }

    // Include complete album-only index inline when it fits safely under Drive read limits
    let mut album_index = String::new();
    let mut exceeds_inline_cap = false;
    for (idx, album) in projection.albums.iter().enumerate() {
        let line = render_compact_album_index_line(album, album_to_shard[idx]);
        if out.len() + album_index.len() + line.len() > MAX_INLINE_ALBUM_INDEX_BYTES {
            exceeds_inline_cap = true;
            break;
        }
        album_index.push_str(&line);
    }

    if !exceeds_inline_cap {
        out.push_str("\n---\n\n## Complete Album Index (A–Z by Composer Surname)\n\n");
        out.push_str(&album_index);
    } else {
        out.push_str("\n---\n\n_Album index omitted from master file to stay compact; use the Composer Index and Shard Directory above to open the relevant file(s) under `shards/`._\n");
    }

    out
}

/// Renders playlists as Markdown (`aria-playlists.md`).
pub fn render_playlists_markdown(projection: &CatalogProjection) -> String {
    let mut out = String::with_capacity(projection.playlists.len() * 192 + 256);
    out.push_str("# Aria Playlists\n\n");
    out.push_str(&format!("- **Updated:** {}\n", projection.generated_at));
    out.push_str(&format!(
        "- **Playlists:** {}\n\n",
        projection.playlists.len()
    ));

    if projection.playlists.is_empty() {
        out.push_str("_No playlists currently in library._\n");
        return out;
    }

    for pl in &projection.playlists {
        out.push_str(&format!(
            "## {} ({} tracks, {})\n\n",
            pl.name,
            pl.track_count,
            format_duration_hms(pl.total_duration_ms)
        ));
        if pl.tracks.is_empty() {
            out.push_str("_Empty playlist._\n\n");
            continue;
        }
        for (idx, trk) in pl.tracks.iter().enumerate() {
            let mut meta = Vec::new();
            if let Some(c) = trk.composer.as_deref() {
                meta.push(c.to_string());
            }
            if let Some(a) = trk.album.as_deref() {
                meta.push(a.to_string());
            }
            let suffix = if meta.is_empty() {
                String::new()
            } else {
                format!(" — {}", meta.join(" | "))
            };
            out.push_str(&format!(
                "{}. `[{}]` {}{suffix} ({})\n",
                idx + 1,
                trk.short_id,
                trk.title,
                format_duration_mmss(trk.duration_ms)
            ));
        }
        out.push('\n');
    }

    out
}

/// Renders structured JSON (`aria-catalog.json`).
pub fn render_catalog_json(projection: &CatalogProjection) -> Result<String, serde_json::Error> {
    serde_json::to_string_pretty(projection)
}

fn sanitize_pipe_field(value: &str) -> String {
    value
        .replace('|', "/")
        .replace(['\r', '\n', '\t'], " ")
        .trim()
        .to_string()
}

fn render_compact_album_block(album: &CatalogAlbum) -> String {
    let mut out = String::new();
    let composers = if album.composers.is_empty() {
        "-".to_string()
    } else {
        sanitize_pipe_field(&album.composers.join("; "))
    };
    let mut performers = Vec::new();
    if !album.conductors.is_empty() {
        performers.push(format!("cond:{}", album.conductors.join("; ")));
    }
    if !album.ensembles.is_empty() {
        performers.push(album.ensembles.join("; "));
    }
    if !album.soloists.is_empty() {
        performers.push(format!("sol:{}", album.soloists.join("; ")));
    }
    let perf_str = if performers.is_empty() {
        "-".to_string()
    } else {
        sanitize_pipe_field(&performers.join(" / "))
    };
    let year = album.year.as_deref().unwrap_or("-");
    let fmt = album
        .formats
        .first()
        .map(|s| sanitize_pipe_field(s))
        .unwrap_or_else(|| "-".to_string());

    out.push_str(&format!(
        "{} | {} | {} | {} | {} | {}\n",
        album.short_id,
        sanitize_pipe_field(&album.title),
        composers,
        perf_str,
        sanitize_pipe_field(year),
        fmt
    ));

    let multi_composer = album.composers.len() > 1;
    for trk in &album.tracks {
        let mut line = format!("  {} | ", trk.short_id);
        if multi_composer && !trk.composers.is_empty() {
            line.push_str(&sanitize_pipe_field(&trk.composers.join("; ")));
            line.push_str(" | ");
        }
        if !trk.catalog_numbers.is_empty() {
            line.push_str(&sanitize_pipe_field(&trk.catalog_numbers.join(", ")));
            line.push_str(" | ");
        }
        line.push_str(&sanitize_pipe_field(&trk.title));
        line.push_str(" | ");
        line.push_str(&format_duration_mmss(trk.duration_ms));
        line.push('\n');
        out.push_str(&line);
    }

    out
}

const STOP_WORDS: &[&str] = &[
    "a", "an", "and", "all", "about", "any", "are", "as", "at", "be", "build", "by", "can",
    "compare", "create", "curate", "do", "find", "for", "from", "generate", "give", "good",
    "have", "hour", "hours", "i", "in", "into", "is", "it", "library", "list", "make", "me",
    "min", "mins", "minute", "minutes", "music", "my", "new", "of", "on", "only", "or",
    "playlist", "recordings", "show", "some", "that", "the", "this", "to", "track", "tracks",
    "under", "what", "which", "with", "works",
];

fn extract_prompt_tokens(prompt: &str) -> Vec<String> {
    let folded = fold_search_text(prompt);
    let mut seen = HashSet::new();
    let mut tokens = Vec::new();
    for raw in folded.split(|c: char| !c.is_ascii_alphanumeric()) {
        if raw.len() < 2 || STOP_WORDS.contains(&raw) {
            continue;
        }
        if seen.insert(raw.to_string()) {
            tokens.push(raw.to_string());
        }
    }
    tokens
}

fn score_album_for_tokens(album: &CatalogAlbum, tokens: &[String]) -> u32 {
    if tokens.is_empty() {
        return 0;
    }
    let album_title = fold_search_text(&album.title);
    let composers = fold_search_text(&album.composers.join(" "));
    let conductors = fold_search_text(&album.conductors.join(" "));
    let ensembles = fold_search_text(&album.ensembles.join(" "));
    let soloists = fold_search_text(&album.soloists.join(" "));
    let catalogs = fold_search_text(&album.catalog_numbers.join(" "));
    let formats = fold_search_text(&album.formats.join(" "));
    let year = album
        .year
        .as_deref()
        .map(fold_search_text)
        .unwrap_or_default();

    let mut score = 0u32;
    for tok in tokens {
        let t = tok.as_str();
        if composers.contains(t) {
            score += 20;
        }
        if catalogs.contains(t) {
            score += 18;
        }
        if conductors.contains(t) || soloists.contains(t) || ensembles.contains(t) {
            score += 14;
        }
        if album_title.contains(t) {
            score += 12;
        }
        if formats.contains(t) || year.contains(t) {
            score += 8;
        }

        // Track-level matches (capped per token so large box sets don't swamp single albums)
        let mut track_hits = 0u32;
        for trk in &album.tracks {
            let trk_title = fold_search_text(&trk.title);
            let trk_work = trk
                .work
                .as_deref()
                .map(fold_search_text)
                .unwrap_or_default();
            let trk_cat = fold_search_text(&trk.catalog_numbers.join(" "));
            if trk_title.contains(t) || trk_work.contains(t) || trk_cat.contains(t) {
                track_hits += 1;
                if track_hits >= 4 {
                    break;
                }
            }
        }
        score += track_hits * 5;
    }

    score
}

/// Renders an ultra-compact grouped catalog suitable for LLM prompt context.
/// When the full library fits within `max_chars` and `max_tracks`, every track
/// is included. For larger libraries, albums are deterministically pre-filtered
/// by relevance to `prompt_hint` so context limits and CLI argv limits are
/// respected cleanly.
pub fn render_compact_ai_catalog(
    projection: &CatalogProjection,
    prompt_hint: &str,
    max_chars: usize,
    max_tracks: usize,
) -> CompactAiCatalog {
    let total_tracks = projection.stats.track_count;
    let header_legend = "CATALOG FORMAT:\nA# | Album Title | Composers | Performers | Year | Audio\n  T# | [Composer |] [Catalog |] Track Title | Duration\n\n";

    // Fast path: check if entire library fits cleanly
    if (total_tracks as usize) <= max_tracks {
        let mut full = String::with_capacity(max_chars.min(65536));
        full.push_str(header_legend);
        let mut fits = true;
        for album in &projection.albums {
            let block = render_compact_album_block(album);
            if full.len() + block.len() > max_chars {
                fits = false;
                break;
            }
            full.push_str(&block);
        }
        if fits {
            return CompactAiCatalog {
                text: full,
                total_tracks,
                sent_tracks: total_tracks,
                was_prefiltered: false,
            };
        }
    }

    // Large-library path: deterministic relevance ranking + diverse backfill
    let tokens = extract_prompt_tokens(prompt_hint);
    let mut scored: Vec<(usize, u32)> = projection
        .albums
        .iter()
        .enumerate()
        .map(|(idx, album)| (idx, score_album_for_tokens(album, &tokens)))
        .collect();

    scored.sort_by(|(idx_a, score_a), (idx_b, score_b)| {
        score_b.cmp(score_a).then_with(|| idx_a.cmp(idx_b))
    });

    let mut body = String::with_capacity(max_chars.min(65536));
    let mut sent_tracks = 0u64;
    let mut included_albums = 0usize;
    let budget = max_chars.saturating_sub(header_legend.len() + 180);

    for (idx, _score) in scored {
        let album = &projection.albums[idx];
        if (sent_tracks as usize) + album.track_count > max_tracks && included_albums > 0 {
            continue;
        }
        let block = render_compact_album_block(album);
        if body.len() + block.len() > budget {
            if included_albums == 0 {
                // Ensure at least a truncated slice of the single best album fits
                let mut partial = String::new();
                for line in block.lines() {
                    if partial.len() + line.len() + 1 > budget {
                        break;
                    }
                    if line.starts_with("  T") {
                        sent_tracks += 1;
                    }
                    partial.push_str(line);
                    partial.push('\n');
                }
                body.push_str(&partial);
                included_albums = 1;
            }
            break;
        }
        body.push_str(&block);
        sent_tracks += album.track_count as u64;
        included_albums += 1;
    }

    let summary_header = format!(
        "{header_legend}(Pre-filtered view: showing {sent_tracks} of {total_tracks} tracks across {included_albums} of {} albums matching the request.)\n\n",
        projection.albums.len()
    );

    CompactAiCatalog {
        text: format!("{summary_header}{body}"),
        total_tracks,
        sent_tracks,
        was_prefiltered: sent_tracks < total_tracks,
    }
}

fn write_text_atomic(target: &Path, content: &str) -> Result<(), String> {
    let parent = target
        .parent()
        .ok_or_else(|| "export target has no parent directory".to_string())?;
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("export");
    let pid = std::process::id();
    let nonce = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_path = parent.join(format!("{file_name}.tmp.{pid}.{nonce}"));

    let write_res = (|| -> Result<(), String> {
        let file = File::create(&tmp_path).map_err(|e| format!("create temp file: {e}"))?;
        let mut writer = BufWriter::new(file);
        writer
            .write_all(content.as_bytes())
            .map_err(|e| format!("write content: {e}"))?;
        writer.flush().map_err(|e| format!("flush file: {e}"))?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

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
        "rename temp file into place: {}",
        last_err
            .map(|e| e.to_string())
            .unwrap_or_else(|| "unknown error".into())
    ))
}

fn render_export_readme(projection: &CatalogProjection, files_written: &[String]) -> String {
    let file_list = files_written
        .iter()
        .map(|f| format!("- {f}"))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "Aria Read-Only Classical Library Catalog Export\n\
         ===============================================\n\
         Updated: {}\n\
         Albums: {} | Tracks: {} | Playlists: {}\n\n\
         Files in this folder:\n\
         {file_list}\n\n\
         These files contain library metadata only (composers, works, albums,\n\
         performers, catalog numbers, audio formats, and playlists). No API keys,\n\
         remote storage credentials, or app settings are ever exported here.\n\n\
         You can safely connect this folder to:\n\
         - Gemini Desktop App (Connected Folders in Task mode, or upload/sync to a Gem)\n\
         - ChatGPT / Claude Desktop\n\
         - Local CLI tools (Gemini CLI, Antigravity CLI)\n",
        projection.generated_at,
        projection.stats.album_count,
        projection.stats.track_count,
        projection.stats.playlist_count,
    )
}

/// Atomically exports read-only catalog files into `export_dir` according to `settings`.
/// For large libraries whose full Markdown exceeds `DEFAULT_MARKDOWN_SHARD_MAX_BYTES` (~350 KB),
/// `aria-catalog.md` becomes a compact Master Index (stats + composer directory + full A–Z album
/// index) while full tracklists are sharded into `shards/catalog-NN-<range>.md` (each ≤ ~350 KB)
/// so cloud-drive AI tools (like Gemini Google Drive read) never truncate mid-library.
pub fn export_catalog_to_dir(
    export_dir: &Path,
    tracks: &[ScannedTrack],
    playlists: &[Playlist],
    settings: &CatalogExportSettings,
) -> Result<CatalogExportResult, LibraryError> {
    export_catalog_to_dir_with_scope(
        export_dir,
        tracks,
        playlists,
        settings,
        CatalogSourceScope::AllDeduplicated,
    )
}

/// Atomically exports read-only catalog files into `export_dir` under a specific
/// [`CatalogSourceScope`] (e.g. `RemoteOnly` when `remote_storage_only` is enabled,
/// or `AllDeduplicated` in normal desktop/master mode).
pub fn export_catalog_to_dir_with_scope(
    export_dir: &Path,
    tracks: &[ScannedTrack],
    playlists: &[Playlist],
    settings: &CatalogExportSettings,
    scope: CatalogSourceScope,
) -> Result<CatalogExportResult, LibraryError> {
    export_catalog_to_dir_with_shard_limit(
        export_dir,
        tracks,
        playlists,
        settings,
        scope,
        DEFAULT_MARKDOWN_SHARD_MAX_BYTES,
    )
}

fn prune_stale_shard_files(shards_dir: &Path, keep: &HashSet<String>) {
    let Ok(entries) = fs::read_dir(shards_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            if !keep.contains(name) {
                let _ = fs::remove_file(&path);
            }
        }
    }
}

fn export_catalog_to_dir_with_shard_limit(
    export_dir: &Path,
    tracks: &[ScannedTrack],
    playlists: &[Playlist],
    settings: &CatalogExportSettings,
    scope: CatalogSourceScope,
    max_shard_bytes: usize,
) -> Result<CatalogExportResult, LibraryError> {
    let dir_display = export_dir.to_string_lossy().into_owned();
    if dir_display.trim().is_empty() {
        return Err(LibraryError::CatalogExportWriteFailure {
            path: dir_display,
            message: "export directory cannot be empty".into(),
        });
    }

    fs::create_dir_all(export_dir).map_err(|err| LibraryError::CatalogExportWriteFailure {
        path: dir_display.clone(),
        message: format!("failed to create directory: {err}"),
    })?;

    let projection = build_catalog_projection_with_scope(tracks, playlists, scope);
    let mut files_written = Vec::new();
    let shards_dir = export_dir.join(CATALOG_EXPORT_SHARDS_DIR);

    if settings.include_markdown {
        let full_md = render_catalog_markdown(&projection);
        let md_path = export_dir.join(CATALOG_EXPORT_MD_FILE);
        if full_md.len() <= max_shard_bytes || projection.albums.len() <= 1 {
            write_text_atomic(&md_path, &full_md).map_err(|message| {
                LibraryError::CatalogExportWriteFailure {
                    path: md_path.to_string_lossy().into_owned(),
                    message,
                }
            })?;
            files_written.push(CATALOG_EXPORT_MD_FILE.to_string());
            if shards_dir.is_dir() {
                let _ = fs::remove_dir_all(&shards_dir);
            }
        } else {
            fs::create_dir_all(&shards_dir).map_err(|err| {
                LibraryError::CatalogExportWriteFailure {
                    path: shards_dir.to_string_lossy().into_owned(),
                    message: format!("failed to create shards directory: {err}"),
                }
            })?;

            let shards = build_markdown_shards(&projection, max_shard_bytes);
            let mut keep_names = HashSet::with_capacity(shards.len());
            for shard in &shards {
                let shard_path = shards_dir.join(&shard.file_name);
                write_text_atomic(&shard_path, &shard.content).map_err(|message| {
                    LibraryError::CatalogExportWriteFailure {
                        path: shard_path.to_string_lossy().into_owned(),
                        message,
                    }
                })?;
                keep_names.insert(shard.file_name.clone());
            }
            prune_stale_shard_files(&shards_dir, &keep_names);

            let master_md = render_sharded_master_markdown(&projection, &shards);
            write_text_atomic(&md_path, &master_md).map_err(|message| {
                LibraryError::CatalogExportWriteFailure {
                    path: md_path.to_string_lossy().into_owned(),
                    message,
                }
            })?;
            files_written.push(CATALOG_EXPORT_MD_FILE.to_string());
            files_written.push(format!("{CATALOG_EXPORT_SHARDS_DIR}/ ({} files)", shards.len()));
        }
    }

    if settings.include_json {
        let json = render_catalog_json(&projection).map_err(|err| {
            LibraryError::CatalogExportWriteFailure {
                path: dir_display.clone(),
                message: format!("failed to serialize catalog JSON: {err}"),
            }
        })?;
        let path = export_dir.join(CATALOG_EXPORT_JSON_FILE);
        write_text_atomic(&path, &json).map_err(|message| {
            LibraryError::CatalogExportWriteFailure {
                path: path.to_string_lossy().into_owned(),
                message,
            }
        })?;
        files_written.push(CATALOG_EXPORT_JSON_FILE.to_string());
    }

    if settings.include_playlists {
        let pl_md = render_playlists_markdown(&projection);
        let path = export_dir.join(CATALOG_EXPORT_PLAYLISTS_MD_FILE);
        write_text_atomic(&path, &pl_md).map_err(|message| {
            LibraryError::CatalogExportWriteFailure {
                path: path.to_string_lossy().into_owned(),
                message,
            }
        })?;
        files_written.push(CATALOG_EXPORT_PLAYLISTS_MD_FILE.to_string());
    }

    let readme = render_export_readme(&projection, &files_written);
    let readme_path = export_dir.join(CATALOG_EXPORT_README_FILE);
    write_text_atomic(&readme_path, &readme).map_err(|message| {
        LibraryError::CatalogExportWriteFailure {
            path: readme_path.to_string_lossy().into_owned(),
            message,
        }
    })?;
    files_written.push(CATALOG_EXPORT_README_FILE.to_string());

    Ok(CatalogExportResult {
        export_dir: dir_display,
        generated_at: projection.generated_at,
        album_count: projection.stats.album_count,
        track_count: projection.stats.track_count,
        playlist_count: projection.stats.playlist_count,
        files_written,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use aria_domain::AudioPropertiesSnapshot;

    #[allow(clippy::too_many_arguments)]
    fn sample_track(
        id: &str,
        album: &str,
        composer: &str,
        conductor: &str,
        catalog: &str,
        title: &str,
        track_num: &str,
        duration_ms: u64,
    ) -> ScannedTrack {
        let mut mapped = BTreeMap::new();
        mapped.insert("album".into(), vec![album.into()]);
        mapped.insert("composer".into(), vec![composer.into()]);
        if !conductor.is_empty() {
            mapped.insert("conductor".into(), vec![conductor.into()]);
        }
        if !catalog.is_empty() {
            mapped.insert("catalog".into(), vec![catalog.into()]);
        }
        mapped.insert("title".into(), vec![title.into()]);
        mapped.insert("track_number".into(), vec![track_num.into()]);
        mapped.insert("year".into(), vec!["1975".into()]);

        ScannedTrack {
            id: id.into(),
            path: id.into(),
            file_name: format!("{track_num}.flac"),
            album_art_path: None,
            file_size_bytes: Some(1024),
            modified_unix_secs: None,
            audio: AudioPropertiesSnapshot {
                format: "FLAC".into(),
                duration_ms,
                sample_rate: Some(96000),
                bit_depth: Some(24),
                channels: Some(2),
            },
            raw_tags: BTreeMap::new(),
            mapped_fields: mapped,
        }
    }

    #[test]
    fn builds_grouped_projection_with_surrogate_ids_and_playlists() {
        let tracks = vec![
            sample_track(
                "/music/beethoven/02.flac",
                "Symphonies 5 & 7",
                "Ludwig van Beethoven",
                "Carlos Kleiber",
                "Op. 67",
                "Symphony No. 5: II. Andante con moto",
                "2",
                598_000,
            ),
            sample_track(
                "/music/beethoven/01.flac",
                "Symphonies 5 & 7",
                "Ludwig van Beethoven",
                "Carlos Kleiber",
                "Op. 67",
                "Symphony No. 5: I. Allegro con brio",
                "1",
                442_000,
            ),
            sample_track(
                "remote://gdrive/bach/01.flac",
                "Cello Suites",
                "Johann Sebastian Bach",
                "",
                "BWV 1007",
                "Suite No. 1 in G major: Prelude",
                "1",
                155_000,
            ),
        ];

        let playlists = vec![Playlist {
            id: "favorites".into(),
            name: "Favorites".into(),
            collage_seed: 0,
            track_ids: vec!["/music/beethoven/01.flac".into()],
            created_at: None,
        }];

        let proj = build_catalog_projection(&tracks, &playlists, true);
        assert_eq!(proj.stats.album_count, 2);
        assert_eq!(proj.stats.track_count, 3);
        assert_eq!(proj.stats.remote_track_count, 1);
        assert_eq!(proj.albums[0].composers, vec!["Johann Sebastian Bach"]);
        assert_eq!(proj.albums[1].tracks[0].track_number.as_deref(), Some("1"));
        assert_eq!(proj.albums[1].tracks[1].track_number.as_deref(), Some("2"));
        assert_eq!(proj.playlists[0].track_count, 1);

        let local_only = build_catalog_projection(&tracks, &playlists, false);
        assert_eq!(local_only.stats.album_count, 1);
        assert_eq!(local_only.stats.track_count, 2);
    }

    #[test]
    fn compact_catalog_prefilters_by_relevance_when_budget_exceeded() {
        let tracks = vec![
            sample_track(
                "/music/bach/01.flac",
                "Cello Suites",
                "Johann Sebastian Bach",
                "",
                "BWV 1007",
                "Suite No. 1: Prelude",
                "1",
                155_000,
            ),
            sample_track(
                "/music/mahler/01.flac",
                "Symphony No. 9",
                "Gustav Mahler",
                "Claudio Abbado",
                "",
                "I. Andante comodo",
                "1",
                1_600_000,
            ),
        ];
        let proj = build_catalog_projection(&tracks, &[], true);

        let compact = render_compact_ai_catalog(&proj, "Mahler Abbado Symphony 9", 500, 1);
        assert!(compact.was_prefiltered);
        assert_eq!(compact.sent_tracks, 1);
        assert!(compact.text.contains("Gustav Mahler"));
        assert!(!compact.text.contains("BWV 1007"));
    }

    #[test]
    fn exports_read_only_catalog_files_atomically() {
        let dir = std::env::temp_dir().join(format!(
            "aria-catalog-export-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));

        let tracks = vec![sample_track(
            "/music/beethoven/01.flac",
            "Symphony No. 5",
            "Ludwig van Beethoven",
            "Carlos Kleiber",
            "Op. 67",
            "I. Allegro con brio",
            "1",
            442_000,
        )];
        let playlists = vec![Playlist {
            id: "favorites".into(),
            name: "Favorites".into(),
            collage_seed: 0,
            track_ids: vec!["/music/beethoven/01.flac".into()],
            created_at: None,
        }];
        let settings = CatalogExportSettings {
            enabled: true,
            export_dir: dir.to_string_lossy().into_owned(),
            ..Default::default()
        };

        let result = export_catalog_to_dir(&dir, &tracks, &playlists, &settings)
            .expect("catalog export should succeed");
        assert_eq!(result.album_count, 1);
        assert_eq!(result.track_count, 1);
        assert_eq!(result.playlist_count, 1);
        assert!(dir.join(CATALOG_EXPORT_MD_FILE).is_file());
        assert!(dir.join(CATALOG_EXPORT_JSON_FILE).is_file());
        assert!(dir.join(CATALOG_EXPORT_PLAYLISTS_MD_FILE).is_file());
        assert!(dir.join(CATALOG_EXPORT_README_FILE).is_file());

        let md = fs::read_to_string(dir.join(CATALOG_EXPORT_MD_FILE)).expect("read md");
        assert!(md.contains("Ludwig van Beethoven"));
        assert!(md.contains("Carlos Kleiber"));
        assert!(md.contains("Op. 67"));

        let json_raw = fs::read_to_string(dir.join(CATALOG_EXPORT_JSON_FILE)).expect("read json");
        let parsed: serde_json::Value = serde_json::from_str(&json_raw).expect("valid json");
        assert_eq!(parsed["stats"]["albumCount"], 1);
        assert_eq!(parsed["albums"][0]["shortId"], "A1");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sorts_by_composer_surname_and_shards_large_markdown_exports() {
        assert_eq!(extract_composer_surname("Johann Sebastian Bach"), "Bach");
        assert_eq!(
            extract_composer_surname("Ludwig van Beethoven (1770-1827)"),
            "Beethoven"
        );
        assert_eq!(extract_composer_surname("Mozart, Wolfgang Amadeus"), "Mozart");
        assert_eq!(extract_composer_surname("Georg Friedrich Händel"), "Händel");
        assert_eq!(extract_composer_surname("Johann Strauss I"), "Strauss");
        assert_eq!(extract_composer_surname("Johann Strauss II"), "Strauss");
        assert_eq!(extract_composer_surname("Strauss II, Johann"), "Strauss");
        assert_eq!(extract_composer_surname("Robert Johnson II"), "Johnson");
        assert_eq!(extract_composer_surname("William Cornysh II"), "Cornysh");
        assert_eq!(extract_composer_surname("Robert L. Burns Jr."), "Burns");
        assert_eq!(extract_composer_surname("Robert L. Burns, Jr."), "Burns");
        assert_eq!(extract_composer_surname("François Couperin le Grand"), "Couperin");
        assert_eq!(extract_composer_surname("Lucas Cranach the Elder"), "Cranach");
        assert_eq!(extract_composer_surname("Johann Strauss d. J."), "Strauss");

        let dir = std::env::temp_dir().join(format!(
            "aria-catalog-shard-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));

        let tracks = vec![
            sample_track(
                "/music/mozart/01.flac",
                "Piano Concertos",
                "Wolfgang Amadeus Mozart",
                "Murray Perahia",
                "K. 466",
                "Concerto No. 20 in D minor: I. Allegro",
                "1",
                840_000,
            ),
            sample_track(
                "/music/handel/01.flac",
                "Water Music",
                "Georg Friedrich Händel",
                "Trevor Pinnock",
                "HWV 348",
                "Suite No. 1 in F major: Overture",
                "1",
                210_000,
            ),
            sample_track(
                "/music/bach/01.flac",
                "Cello Suites",
                "Johann Sebastian Bach",
                "",
                "BWV 1007",
                "Suite No. 1 in G major: Prelude",
                "1",
                155_000,
            ),
        ];

        // Verify surname ordering: Bach -> Händel -> Mozart
        let proj = build_catalog_projection(&tracks, &[], true);
        assert_eq!(proj.albums[0].composers[0], "Johann Sebastian Bach");
        assert_eq!(proj.albums[1].composers[0], "Georg Friedrich Händel");
        assert_eq!(proj.albums[2].composers[0], "Wolfgang Amadeus Mozart");

        // Force sharding with a tiny byte limit (1 KB)
        let settings = CatalogExportSettings {
            enabled: true,
            export_dir: dir.to_string_lossy().into_owned(),
            include_json: false,
            include_playlists: false,
            ..Default::default()
        };

        // Pre-create a stale shard to ensure pruning removes it
        let shards_dir = dir.join(CATALOG_EXPORT_SHARDS_DIR);
        fs::create_dir_all(&shards_dir).expect("create shards dir");
        fs::write(shards_dir.join("stale-old-shard.md"), "old").expect("write stale");

        let result = export_catalog_to_dir_with_shard_limit(
            &dir,
            &tracks,
            &[],
            &settings,
            CatalogSourceScope::AllDeduplicated,
            600,
        )
        .expect("sharded export should succeed");
        assert_eq!(result.album_count, 3);
        assert!(!shards_dir.join("stale-old-shard.md").exists());

        let master = fs::read_to_string(dir.join(CATALOG_EXPORT_MD_FILE)).expect("read master");
        assert!(master.contains("## Shard Directory"));
        assert!(master.contains("## Composer Index (A–Z by Surname)"));
        assert!(master.contains("## Complete Album Index (A–Z by Composer Surname)"));
        assert!(master.contains("Johann Sebastian Bach"));
        assert!(master.contains("Wolfgang Amadeus Mozart"));

        let shard_files: Vec<_> = fs::read_dir(&shards_dir)
            .expect("read shards")
            .flatten()
            .collect();
        assert!(shard_files.len() >= 2, "expected multiple shards, got {}", shard_files.len());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dedupes_master_remote_mirrors_while_preserving_local_only_remote_only_and_distinct_recordings() {
        let tracks = vec![
            // 1. Local master album (also uploaded to remote below)
            sample_track(
                "/music/tallis/01.flac",
                "Heavenly Harmonies",
                "Thomas Tallis",
                "",
                "",
                "Spem in alium",
                "1",
                600_000,
            ),
            // 2. Synced remote mirror of #1 (identical album/composer/track/duration)
            sample_track(
                "remote://gdrive/tallis/01.flac",
                "Heavenly Harmonies",
                "Thomas Tallis",
                "",
                "",
                "Spem in alium",
                "1",
                600_000,
            ),
            // 3. Local-only album
            sample_track(
                "/music/beethoven/01.flac",
                "Symphony No. 5",
                "Ludwig van Beethoven",
                "Carlos Kleiber",
                "Op. 67",
                "I. Allegro con brio",
                "1",
                442_000,
            ),
            // 4. Distinct remote recording of the SAME symphony (different conductor & duration)
            sample_track(
                "remote://gdrive/beethoven-karajan/01.flac",
                "Symphony No. 5",
                "Ludwig van Beethoven",
                "Herbert von Karajan",
                "Op. 67",
                "I. Allegro con brio",
                "1",
                475_000,
            ),
            // 5. Pure remote-only album
            sample_track(
                "remote://gdrive/bach/01.flac",
                "Cello Suites",
                "Johann Sebastian Bach",
                "",
                "BWV 1007",
                "Suite No. 1: Prelude",
                "1",
                155_000,
            ),
        ];

        // Playlist references the deduplicated remote mirror ID -> must still resolve to local master
        let playlists = vec![Playlist {
            id: "pl1".into(),
            name: "Choral".into(),
            collage_seed: 0,
            track_ids: vec!["remote://gdrive/tallis/01.flac".into()],
            created_at: None,
        }];

        // Master (AllDeduplicated): 4 unique albums (Tallis merged into Local+Remote, Kleiber local, Karajan remote, Bach remote)
        let master = build_catalog_projection_with_scope(
            &tracks,
            &playlists,
            CatalogSourceScope::AllDeduplicated,
        );
        assert_eq!(master.stats.album_count, 4);
        assert_eq!(master.stats.track_count, 4);
        assert_eq!(master.stats.synced_remote_album_count, 1);
        assert_eq!(master.stats.local_track_count, 2);
        assert_eq!(master.stats.remote_track_count, 2);
        let tallis = master
            .albums
            .iter()
            .find(|a| a.title == "Heavenly Harmonies")
            .expect("tallis album");
        assert!(!tallis.is_remote);
        assert!(tallis.synced_remote);
        assert_eq!(master.playlists[0].track_count, 1);
        assert_eq!(master.playlists[0].tracks[0].track_id, "/music/tallis/01.flac");

        // Local-only mode: 2 albums (Tallis local, Kleiber local)
        let local = build_catalog_projection_with_scope(
            &tracks,
            &playlists,
            CatalogSourceScope::LocalOnly,
        );
        assert_eq!(local.stats.album_count, 2);
        assert_eq!(local.stats.remote_track_count, 0);

        // Remote-only mode: 3 albums (Tallis remote, Karajan remote, Bach remote)
        let remote = build_catalog_projection_with_scope(
            &tracks,
            &playlists,
            CatalogSourceScope::RemoteOnly,
        );
        assert_eq!(remote.stats.album_count, 3);
        assert_eq!(remote.stats.local_track_count, 0);
        assert_eq!(remote.stats.remote_track_count, 3);
        assert_eq!(remote.playlists[0].track_count, 1);
    }
}
