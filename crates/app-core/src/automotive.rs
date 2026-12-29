use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;
use deunicode::deunicode;
use rand::seq::SliceRandom;
use regex::Regex;
use serde::{Deserialize, Serialize};

use aria_domain::{PlaybackSnapshot, PlayTrackRequest, QueueItem, ScannedTrack};
use aria_library::manifest::album_id_for_track;
use aria_search::{compile_search_query, normalize_search_text};

use crate::{AppCore, AppCoreError};

pub const AUTO_RANDOM_TRACK_COUNT: usize = 100;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AutoItem {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub duration_ms: u64,
    pub is_playable: bool,
    pub is_browsable: bool,
    pub artwork_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AutoNowPlaying {
    pub title: String,
    pub artist: String,
    #[serde(default)]
    pub work_title: String,
    #[serde(default)]
    pub movement_title: String,
    #[serde(default)]
    pub row3_credits: String,
    #[serde(default)]
    pub composer: String,
    #[serde(default)]
    pub performers: String,
    pub album: String,
    pub spec: String,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub is_playing: bool,
    pub track_id: Option<String>,
    pub album_id: Option<String>,
    pub artwork_path: Option<String>,
    pub active_queue_index: Option<usize>,
    #[serde(default = "default_true")]
    pub title_scroll_enabled: bool,
}

fn default_true() -> bool {
    true
}

pub fn first_field<'a>(track: &'a ScannedTrack, key: &str) -> Option<&'a str> {
    track
        .mapped_fields
        .get(key)
        .and_then(|v| v.first())
        .map(|s| s.as_str())
}

pub fn join_field(track: &ScannedTrack, key: &str) -> String {
    track
        .mapped_fields
        .get(key)
        .map(|values| {
            values
                .iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" / ")
        })
        .unwrap_or_default()
}

pub fn first_value_field(track: &ScannedTrack, key: &str) -> String {
    track
        .mapped_fields
        .get(key)
        .and_then(|values| {
            values.iter().find_map(|raw| {
                raw.split([';', '\u{0}'])
                    .flat_map(|part| part.split(" / "))
                    .flat_map(|part| part.split(" | "))
                    .map(str::trim)
                    .find(|s| !s.is_empty())
            })
        })
        .unwrap_or_default()
        .to_string()
}

const AUTO_ROW3_FULL_MAX_CHARS: usize = 42;

fn normalize_credit_key(value: &str) -> String {
    let lowered = deunicode(value).trim().to_lowercase();
    let collapsed = lowered
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    collapsed
        .strip_prefix("the ")
        .map(str::trim_start)
        .unwrap_or(&collapsed)
        .to_string()
}

fn is_group_or_ensemble_name(name: &str) -> bool {
    let lower = deunicode(name).to_lowercase();
    const GROUP_KEYWORDS: &[&str] = &[
        "orchestra",
        "philharmonic",
        "philharmoniker",
        "symphony",
        "quartet",
        "quintet",
        "sextet",
        "septet",
        "octet",
        "trio",
        "duo",
        "ensemble",
        "choir",
        "chorus",
        "chorale",
        "consort",
        "kapelle",
        "sinfonietta",
        "camerata",
        "academy",
        "collegium",
        "players",
        "singers",
        "band",
        "solisti",
        "virtuosi",
        "musici",
        "schola",
        "voices",
        "opera",
    ];
    GROUP_KEYWORDS.iter().any(|kw| lower.contains(kw))
}

fn shorten_single_person_to_surname(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || is_group_or_ensemble_name(trimmed) {
        return trimmed.to_string();
    }
    // Strip trailing lifespan years like "(1732-1809)"
    static YEAR_PAREN_RE: OnceLock<Regex> = OnceLock::new();
    let year_re = YEAR_PAREN_RE.get_or_init(|| {
        Regex::new(r"\s*[\(\[]\s*(?:b\.|c\.|ca\.)?\s*\d{4}[^\)\]]*[\)\]]\s*$")
            .expect("valid year paren regex")
    });
    let cleaned = year_re.replace(trimmed, "").trim().to_string();

    // Handle "Last, First" (unless the right side is a generational suffix like "Jr.")
    if let Some((before_comma, after_comma)) = cleaned.split_once(',') {
        let left = before_comma.trim();
        let right = after_comma.trim();
        let right_lower = right.to_lowercase();
        let is_gen_suffix = matches!(
            right_lower.trim_end_matches('.'),
            "jr" | "sr" | "ii" | "iii" | "iv" | "v"
        );
        if is_gen_suffix {
            let base = shorten_single_person_to_surname(left);
            return format!("{base} {right}");
        }
        if !left.is_empty() && !right.is_empty() && !right.contains(',') {
            return left.to_string();
        }
    }

    let tokens: Vec<&str> = cleaned.split_whitespace().collect();
    if tokens.len() <= 1 {
        return cleaned;
    }

    // Preserve trailing generational suffix (e.g. "Johann Strauss II" -> "Strauss II")
    let last_lower = tokens[tokens.len() - 1]
        .trim_end_matches('.')
        .to_lowercase();
    if tokens.len() >= 3
        && matches!(last_lower.as_str(), "jr" | "sr" | "ii" | "iii" | "iv" | "v")
    {
        let surname = tokens[tokens.len() - 2].trim_matches(|c: char| !c.is_alphabetic() && c != '-' && c != '\'');
        if !surname.is_empty() {
            return format!("{surname} {}", tokens[tokens.len() - 1]);
        }
    }

    let surname = tokens[tokens.len() - 1]
        .trim_matches(|c: char| !c.is_alphabetic() && c != '-' && c != '\'');
    if surname.is_empty() {
        cleaned
    } else {
        surname.to_string()
    }
}

fn shorten_person_credit(raw: &str) -> String {
    raw.split(" / ")
        .map(shorten_single_person_to_surname)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" / ")
}

/// Builds Row 3 credits for Android Auto:
/// `composer / conductor / soloist / first ensemble` (first ensemble always placed last if present).
/// Missing fields are ignored, duplicate entries (diacritic- and leading-"The "-insensitive) are
/// collapsed, and when the combined string is too long, person names (composer/conductor/soloist)
/// are shortened to last names while keeping the ensemble name intact.
pub fn build_auto_row3_credits(track: &ScannedTrack) -> String {
    let composer = join_field(track, "composer");
    let conductor = join_field(track, "conductor");
    let soloist = first_value_field(track, "soloist");
    let ensemble = first_value_field(track, "ensemble");

    let ensemble_key = if ensemble.is_empty() {
        None
    } else {
        Some(normalize_credit_key(&ensemble))
    };

    let mut person_parts: Vec<String> = Vec::new();
    let mut seen_keys: Vec<String> = Vec::new();

    for part in [composer, conductor, soloist] {
        if part.is_empty() {
            continue;
        }
        let key = normalize_credit_key(&part);
        // If a soloist/credit matches the ensemble, keep it in the last (ensemble) slot instead.
        if ensemble_key.as_deref() == Some(key.as_str()) {
            continue;
        }
        if seen_keys.iter().any(|existing| existing == &key) {
            continue;
        }
        seen_keys.push(key);
        person_parts.push(part);
    }

    let mut full_parts = person_parts.clone();
    if !ensemble.is_empty() {
        full_parts.push(ensemble.clone());
    }
    let full = full_parts.join(" / ");
    if full.chars().count() <= AUTO_ROW3_FULL_MAX_CHARS || person_parts.is_empty() {
        return full;
    }

    let mut short_parts: Vec<String> = Vec::new();
    let mut short_seen: Vec<String> = Vec::new();
    for part in person_parts {
        let shortened = shorten_person_credit(&part);
        if shortened.is_empty() {
            continue;
        }
        let key = normalize_credit_key(&shortened);
        if ensemble_key.as_deref() == Some(key.as_str()) {
            continue;
        }
        if short_seen.iter().any(|existing| existing == &key) {
            continue;
        }
        short_seen.push(key);
        short_parts.push(shortened);
    }
    if !ensemble.is_empty() {
        short_parts.push(ensemble);
    }
    short_parts.join(" / ")
}

/// Splits a combined classical title into `(work, movement/part/chapter)`.
/// If no movement/part/chapter boundary is found, returns `("", trimmed_title)`.
pub fn split_work_and_movement(raw_title: &str, composer: Option<&str>) -> (String, String) {
    static EXPLICIT_SPLIT_RE: OnceLock<Regex> = OnceLock::new();
    let explicit_re = EXPLICIT_SPLIT_RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?::\s*|\s+[-–—]\s+)((?:(?:[IVX]{1,4}|[0-9]{1,2})\.\s+|(?:Movement|Mvt\.?|Part|Chapter|Ch\.?|Act|Scene|Book|No\.|Nr\.|Variation|Var\.|Section|Cantata|Chorus|Chorale|Aria|Recitativo|Recitative|Overture|Prelude|Prélude|Fugue|Fuga|Finale|Scherzo|Minuet|Menuetto|Rondo|Allegro|Allegretto|Adagio|Andante|Andantino|Largo|Larghetto|Lento|Moderato|Presto|Prestissimo|Vivace|Grave|Maestoso|Intermezzo|Prologue|Epilogue|Sarabande|Allemande|Courante|Gigue|Gavotte|Bourrée|Passacaglia|Chaconne|Cadenza)\b).*)$",
        )
        .expect("valid movement split regex")
    });

    let trimmed = raw_title.trim();
    if trimmed.is_empty() {
        return (String::new(), String::new());
    }

    let composer_full_key = composer
        .map(normalize_credit_key)
        .filter(|s| !s.is_empty());
    let composer_surname_key = composer
        .map(shorten_single_person_to_surname)
        .map(|s| normalize_credit_key(&s))
        .filter(|s| !s.is_empty());

    let is_composer_prefix = |left: &str| -> bool {
        let left_key = normalize_credit_key(left);
        if left_key.is_empty() {
            return false;
        }
        composer_full_key.as_deref() == Some(left_key.as_str())
            || composer_surname_key.as_deref() == Some(left_key.as_str())
    };

    // 1. Look for explicit movement/part/chapter/act/tempo boundary (preferring the earliest valid match
    //    so titles like "Don Giovanni, K. 527: Act 2: Aria..." split right before "Act 2").
    if let Some(m) = explicit_re.find(trimmed) {
        let work = trimmed[..m.start()].trim();
        let movement = explicit_re
            .captures(m.as_str())
            .and_then(|c| c.get(1))
            .map(|g| g.as_str().trim())
            .unwrap_or_default();
        if work.len() >= 3 && !movement.is_empty() && !is_composer_prefix(work) {
            return (work.to_string(), movement.to_string());
        }
    }

    // 2. Fall back to a general ": " split (ignoring catalog colons like "Hob. I:11" which have no space,
    //    and ignoring composer prefixes like "Beethoven: Symphony No. 5").
    if let Some((left, right)) = trimmed.split_once(": ") {
        let work = left.trim();
        let movement = right.trim();
        if work.len() >= 4 && movement.len() >= 2 && !is_composer_prefix(work) {
            return (work.to_string(), movement.to_string());
        }
    }

    (String::new(), trimmed.to_string())
}

pub fn track_work_and_movement(track: &ScannedTrack) -> (String, String) {
    let work_tag = join_field(track, "work");
    let movement_tag = join_field(track, "movement");
    let title_values: Vec<&str> = track
        .mapped_fields
        .get("title")
        .map(|values| {
            values
                .iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let title_tag = title_values.join(" / ");
    let composer = join_field(track, "composer");
    let composer_opt = (!composer.is_empty()).then_some(composer.as_str());

    if !work_tag.is_empty() && !movement_tag.is_empty() && !work_tag.eq_ignore_ascii_case(&movement_tag) {
        return (work_tag, movement_tag);
    }

    if !work_tag.is_empty() && !title_tag.is_empty() && !work_tag.eq_ignore_ascii_case(&title_tag) {
        if let Some(rest) = title_tag.strip_prefix(&work_tag) {
            let trimmed_rest = rest
                .trim_start()
                .trim_start_matches([':', '-', '–', '—', '/'])
                .trim();
            if !trimmed_rest.is_empty() {
                return (work_tag, trimmed_rest.to_string());
            }
        }
        return (work_tag, title_tag);
    }

    if work_tag.is_empty() && movement_tag.is_empty() && title_values.len() >= 2 {
        let primary = title_values[0];
        let secondary = title_values[1..].join(" / ");
        if !primary.eq_ignore_ascii_case(&secondary) {
            return (primary.to_string(), secondary);
        }
    }

    let raw = if !title_tag.is_empty() {
        title_tag.as_str()
    } else if !movement_tag.is_empty() {
        movement_tag.as_str()
    } else {
        track.file_name.as_str()
    };
    split_work_and_movement(raw, composer_opt)
}

pub fn track_performer_credits(track: &ScannedTrack) -> String {
    let conductor = join_field(track, "conductor");
    let soloist = first_value_field(track, "soloist");
    let ensemble = first_value_field(track, "ensemble");
    let ensemble_key = if ensemble.is_empty() {
        None
    } else {
        Some(normalize_credit_key(&ensemble))
    };

    let mut credits: Vec<String> = Vec::new();
    let mut seen_keys: Vec<String> = Vec::new();
    for credit in [conductor, soloist] {
        if credit.is_empty() {
            continue;
        }
        let key = normalize_credit_key(&credit);
        if ensemble_key.as_deref() == Some(key.as_str()) {
            continue;
        }
        if seen_keys.iter().any(|existing| existing == &key) {
            continue;
        }
        seen_keys.push(key);
        credits.push(credit);
    }
    if !ensemble.is_empty() {
        credits.push(ensemble);
    }
    credits.join(" / ")
}

pub fn track_display_title(track: &ScannedTrack) -> String {
    let movement = join_field(track, "movement");
    let work = join_field(track, "work");
    let title = join_field(track, "title");

    if !movement.is_empty() && !work.is_empty() && movement != work {
        return format!("{work}: {movement}");
    }
    if !movement.is_empty() {
        return movement;
    }
    if !title.is_empty() {
        return title;
    }
    track.file_name.clone()
}

pub fn track_display_subtitle(track: &ScannedTrack) -> String {
    let composer = join_field(track, "composer");
    let perf = track_performer_credits(track);

    if !composer.is_empty() && !perf.is_empty() {
        format!("{composer} • {perf}")
    } else if !composer.is_empty() {
        composer
    } else {
        perf
    }
}

pub fn parse_number(s: &str) -> u32 {
    s.split('/').next().unwrap_or("0").trim().parse::<u32>().unwrap_or(0)
}

pub fn track_sort_key(track: &ScannedTrack) -> (u32, u32, String) {
    let disc = first_field(track, "disc_number")
        .or_else(|| first_field(track, "disk_number"))
        .map(parse_number)
        .unwrap_or(1);
    let track_num = first_field(track, "track_number")
        .map(parse_number)
        .unwrap_or(0);
    (disc, track_num, track.file_name.clone())
}

pub fn create_play_request(track: &ScannedTrack) -> PlayTrackRequest {
    PlayTrackRequest {
        path: track.path.clone(),
        queue_item: QueueItem {
            id: track.id.clone(),
            title: track_display_title(track),
            subtitle: track_display_subtitle(track),
            duration_ms: track.audio.duration_ms,
        },
    }
}

pub fn filter_track_refs_for_mode(
    tracks: &[ScannedTrack],
    remote_storage_only: bool,
) -> Vec<&ScannedTrack> {
    let filtered: Vec<&ScannedTrack> = tracks
        .iter()
        .filter(|t| t.path.starts_with("remote://") == remote_storage_only)
        .collect();
    if filtered.is_empty() {
        tracks.iter().collect()
    } else {
        filtered
    }
}

pub fn select_random_tracks<'a>(
    tracks: &[&'a ScannedTrack],
    limit: usize,
) -> Vec<&'a ScannedTrack> {
    if tracks.is_empty() || limit == 0 {
        return Vec::new();
    }
    let count = limit.min(tracks.len());
    let mut indices: Vec<usize> = (0..tracks.len()).collect();
    let (chosen, _) = indices.partial_shuffle(&mut rand::thread_rng(), count);
    chosen.iter().map(|&idx| tracks[idx]).collect()
}

pub struct AlbumGroup {
    pub id: String,
    pub title: String,
    pub composer: String,
    pub credit: String,
    pub artwork_path: Option<String>,
    pub total_duration_ms: u64,
    pub tracks: Vec<ScannedTrack>,
}

pub fn album_group_search_fields(grp: &AlbumGroup) -> Vec<String> {
    let mut fields = Vec::new();
    let mut push_unique = |value: &str| {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return;
        }
        let normalized = normalize_search_text(trimmed);
        if !fields.contains(&normalized) {
            fields.push(normalized);
        }
    };

    push_unique(&grp.title);
    push_unique(&grp.composer);
    push_unique(&grp.credit);
    for track in &grp.tracks {
        for (key, values) in &track.mapped_fields {
            if key == "album_path" {
                continue;
            }
            for value in values {
                push_unique(value);
            }
        }
    }
    fields
}

pub fn track_search_fields(track: &ScannedTrack, title: &str, subtitle: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut push_unique = |value: &str| {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return;
        }
        let normalized = normalize_search_text(trimmed);
        if !fields.contains(&normalized) {
            fields.push(normalized);
        }
    };

    push_unique(title);
    push_unique(subtitle);
    for (key, values) in &track.mapped_fields {
        if key == "album_path" {
            continue;
        }
        for value in values {
            push_unique(value);
        }
    }
    fields
}

pub fn group_library_albums(tracks: &[ScannedTrack]) -> Vec<AlbumGroup> {
    let mut album_map: HashMap<String, usize> = HashMap::new();
    let mut groups: Vec<AlbumGroup> = Vec::new();

    for track in tracks {
        let alb_id = album_id_for_track(track);
        let title = first_field(track, "album")
            .filter(|s| !s.is_empty())
            .unwrap_or(&track.file_name)
            .to_string();
        let composer = join_field(track, "composer");
        let credit = track_performer_credits(track);

        if let Some(&idx) = album_map.get(&alb_id) {
            let grp = &mut groups[idx];
            grp.total_duration_ms += track.audio.duration_ms;
            if grp.artwork_path.is_none() && track.album_art_path.is_some() {
                grp.artwork_path = track.album_art_path.clone();
            }
            if grp.composer.is_empty() && !composer.is_empty() {
                grp.composer = composer;
            }
            if grp.credit.is_empty() && !credit.is_empty() {
                grp.credit = credit;
            }
            grp.tracks.push(track.clone());
        } else {
            let idx = groups.len();
            album_map.insert(alb_id.clone(), idx);
            groups.push(AlbumGroup {
                id: alb_id,
                title,
                composer,
                credit,
                artwork_path: track.album_art_path.clone(),
                total_duration_ms: track.audio.duration_ms,
                tracks: vec![track.clone()],
            });
        }
    }

    // Sort tracks within each album by disc/track number
    for grp in &mut groups {
        grp.tracks.sort_by_key(track_sort_key);
    }

    // Sort albums alphabetically by title
    groups.sort_by_key(|a| a.title.to_lowercase());
    groups
}

impl AppCore {
    /// Get the current playback queue formatted for automotive display
    pub async fn auto_get_queue(&self) -> Vec<AutoItem> {
        let snapshot = self.playback.snapshot().await;
        let library = self.library.snapshot().await;
        let track_map: HashMap<&str, &ScannedTrack> = library
            .tracks
            .iter()
            .map(|t| (t.id.as_str(), t))
            .collect();

        snapshot
            .queue
            .into_iter()
            .enumerate()
            .map(|(index, item)| {
                let track_info = track_map.get(item.id.as_str()).copied();
                let artwork_path = track_info.and_then(|t| t.album_art_path.clone());
                let subtitle = match track_info {
                    Some(track) => track_display_subtitle(track),
                    None => item.subtitle,
                };
                AutoItem {
                    id: format!("queue:{index}"),
                    title: item.title,
                    subtitle,
                    duration_ms: item.duration_ms,
                    is_playable: true,
                    is_browsable: false,
                    artwork_path,
                }
            })
            .collect()
    }

    /// Get all albums for automotive browsing
    pub async fn auto_get_albums(&self) -> Vec<AutoItem> {
        let library = self.library.snapshot().await;
        let groups = group_library_albums(&library.tracks);

        groups
            .into_iter()
            .map(|grp| {
                let mut sub = grp.composer.clone();
                if !grp.credit.is_empty() {
                    if !sub.is_empty() {
                        sub.push_str(" • ");
                    }
                    sub.push_str(&grp.credit);
                }
                if sub.is_empty() {
                    sub = format!("{} tracks", grp.tracks.len());
                }

                AutoItem {
                    id: format!("album:{}", grp.id),
                    title: grp.title,
                    subtitle: sub,
                    duration_ms: grp.total_duration_ms,
                    is_playable: false,
                    is_browsable: true,
                    artwork_path: grp.artwork_path,
                }
            })
            .collect()
    }

    /// Get all tracks for a specific album
    pub async fn auto_get_album_tracks(&self, album_id: &str) -> Vec<AutoItem> {
        let library = self.library.snapshot().await;
        let mut album_tracks: Vec<ScannedTrack> = library
            .tracks
            .into_iter()
            .filter(|t| album_id_for_track(t) == album_id)
            .collect();

        album_tracks.sort_by_key(track_sort_key);

        album_tracks
            .into_iter()
            .map(|track| AutoItem {
                id: format!("track:{}:album:{}", track.id, album_id),
                title: track_display_title(&track),
                subtitle: track_display_subtitle(&track),
                duration_ms: track.audio.duration_ms,
                is_playable: true,
                is_browsable: false,
                artwork_path: track.album_art_path,
            })
            .collect()
    }

    /// Get all user playlists for automotive browsing
    pub async fn auto_get_playlists(&self) -> Vec<AutoItem> {
        let playlists_snapshot = self.playlists.snapshot().await;
        let library = self.library.snapshot().await;
        let track_art: HashMap<&str, &str> = library
            .tracks
            .iter()
            .filter_map(|t| t.album_art_path.as_deref().map(|p| (t.id.as_str(), p)))
            .collect();

        playlists_snapshot
            .playlists
            .into_iter()
            .map(|pl| {
                let first_art = pl
                    .track_ids
                    .iter()
                    .find_map(|tid| track_art.get(tid.as_str()).map(|s| s.to_string()));
                AutoItem {
                    id: format!("playlist:{}", pl.id),
                    title: pl.name,
                    subtitle: format!("{} tracks", pl.track_ids.len()),
                    duration_ms: 0,
                    is_playable: false,
                    is_browsable: true,
                    artwork_path: first_art,
                }
            })
            .collect()
    }

    /// Get all tracks for a specific playlist
    pub async fn auto_get_playlist_tracks(&self, playlist_id: &str) -> Vec<AutoItem> {
        let playlists_snapshot = self.playlists.snapshot().await;
        let playlist = match playlists_snapshot.playlists.into_iter().find(|p| p.id == playlist_id) {
            Some(p) => p,
            None => return Vec::new(),
        };

        let library = self.library.snapshot().await;
        let track_map: HashMap<&str, &ScannedTrack> = library
            .tracks
            .iter()
            .map(|t| (t.id.as_str(), t))
            .collect();

        playlist
            .track_ids
            .into_iter()
            .filter_map(|tid| track_map.get(tid.as_str()).cloned())
            .map(|track| AutoItem {
                id: format!("track:{}:playlist:{}", track.id, playlist_id),
                title: track_display_title(track),
                subtitle: track_display_subtitle(track),
                duration_ms: track.audio.duration_ms,
                is_playable: true,
                is_browsable: false,
                artwork_path: track.album_art_path.clone(),
            })
            .collect()
    }

    /// Get all composers in the library for automotive browsing
    pub async fn auto_get_composers(&self) -> Vec<AutoItem> {
        let library = self.library.snapshot().await;
        let mut composer_map: BTreeMap<String, (usize, Option<String>)> = BTreeMap::new();

        for track in &library.tracks {
            let composer = join_field(track, "composer");
            if !composer.is_empty() {
                let entry = composer_map.entry(composer).or_insert((0, None));
                entry.0 += 1;
                if entry.1.is_none() && track.album_art_path.is_some() {
                    entry.1 = track.album_art_path.clone();
                }
            }
        }

        composer_map
            .into_iter()
            .map(|(composer, (count, art))| AutoItem {
                id: format!("composer:{}", composer),
                title: composer,
                subtitle: format!("{} tracks", count),
                duration_ms: 0,
                is_playable: false,
                is_browsable: true,
                artwork_path: art,
            })
            .collect()
    }

    /// Get albums featuring a specific composer
    pub async fn auto_get_composer_albums(&self, composer: &str) -> Vec<AutoItem> {
        let library = self.library.snapshot().await;
        let groups = group_library_albums(&library.tracks);
        let comp_lower = composer.to_lowercase();

        groups
            .into_iter()
            .filter(|grp| grp.composer.to_lowercase().contains(&comp_lower))
            .map(|grp| AutoItem {
                id: format!("album:{}", grp.id),
                title: grp.title,
                subtitle: if !grp.credit.is_empty() {
                    format!("{} • {}", grp.composer, grp.credit)
                } else {
                    grp.composer
                },
                duration_ms: grp.total_duration_ms,
                is_playable: false,
                is_browsable: true,
                artwork_path: grp.artwork_path,
            })
            .collect()
    }

    /// Play a specific index in the current queue
    pub async fn auto_play_queue_index(&self, index: usize) -> Result<PlaybackSnapshot, AppCoreError> {
        self.play_queue_index(index).await
    }

    /// Play an entire album starting from track 1
    pub async fn auto_play_album(&self, album_id: &str) -> Result<PlaybackSnapshot, AppCoreError> {
        let library = self.library.snapshot().await;
        let mut tracks: Vec<ScannedTrack> = library
            .tracks
            .into_iter()
            .filter(|t| album_id_for_track(t) == album_id)
            .collect();

        if tracks.is_empty() {
            return Err(AppCoreError::Playback(aria_playback::PlaybackError::Output(
                format!("Album not found: {album_id}"),
            )));
        }

        tracks.sort_by_key(track_sort_key);
        let requests: Vec<PlayTrackRequest> = tracks.iter().map(create_play_request).collect();

        self.replace_queue(requests, true).await
    }

    async fn build_playlist_play_requests(
        &self,
        playlist_id: &str,
    ) -> Result<Vec<PlayTrackRequest>, AppCoreError> {
        let playlists = self.playlists.snapshot().await;
        let playlist = playlists
            .playlists
            .into_iter()
            .find(|p| p.id == playlist_id)
            .ok_or_else(|| {
                AppCoreError::Playback(aria_playback::PlaybackError::Output(format!(
                    "Playlist not found: {playlist_id}"
                )))
            })?;

        let library = self.library.snapshot().await;
        let track_map: HashMap<&str, &ScannedTrack> = library
            .tracks
            .iter()
            .map(|t| (t.id.as_str(), t))
            .collect();

        let requests: Vec<PlayTrackRequest> = playlist
            .track_ids
            .into_iter()
            .filter_map(|tid| track_map.get(tid.as_str()).map(|t| create_play_request(t)))
            .collect();

        if requests.is_empty() {
            return Err(AppCoreError::Playback(aria_playback::PlaybackError::Output(
                format!("Playlist is empty: {playlist_id}"),
            )));
        }

        Ok(requests)
    }

    /// Play an entire playlist starting from track 1
    pub async fn auto_play_playlist(&self, playlist_id: &str) -> Result<PlaybackSnapshot, AppCoreError> {
        let requests = self.build_playlist_play_requests(playlist_id).await?;
        self.replace_queue(requests, true).await
    }

    /// Shuffle an entire playlist and start playing from the shuffled first track
    pub async fn auto_shuffle_playlist(&self, playlist_id: &str) -> Result<PlaybackSnapshot, AppCoreError> {
        let requests = self.build_playlist_play_requests(playlist_id).await?;
        self.replace_queue(requests, false).await?;
        self.shuffle_queue().await;
        self.play_queue_index(0).await
    }

    /// Shuffle upcoming tracks in the current queue (and start playing if stopped)
    pub async fn auto_shuffle_queue(&self) -> Result<PlaybackSnapshot, AppCoreError> {
        let before = self.playback.snapshot().await;
        let snapshot = self.shuffle_queue().await;
        if before.current_track.is_none() && !snapshot.queue.is_empty() {
            return self.play_queue_index(0).await;
        }
        Ok(snapshot)
    }

    /// Restore the current queue's original unshuffled order
    pub async fn auto_restore_queue_order(&self) -> PlaybackSnapshot {
        self.restore_queue_order().await
    }

    /// Replace the queue with up to `count` random tracks from the library and start playing
    pub async fn auto_play_random_tracks(
        &self,
        count: usize,
    ) -> Result<PlaybackSnapshot, AppCoreError> {
        let library = self.library.snapshot().await;
        let remote_storage_only = self.settings.snapshot().await.remote_storage_only;
        let candidates = filter_track_refs_for_mode(&library.tracks, remote_storage_only);
        let limit = if count == 0 {
            AUTO_RANDOM_TRACK_COUNT
        } else {
            count
        };
        let chosen = select_random_tracks(&candidates, limit);
        if chosen.is_empty() {
            return Err(AppCoreError::Playback(aria_playback::PlaybackError::Output(
                "Library has no tracks".into(),
            )));
        }
        let requests: Vec<PlayTrackRequest> = chosen.into_iter().map(create_play_request).collect();
        self.replace_queue(requests, true).await
    }

    /// Get the most recently played item for Android Auto playback resumption (`EXTRA_RECENT`).
    pub async fn auto_get_recent(&self) -> Vec<AutoItem> {
        let snapshot = self.playback.snapshot().await;
        let library = self.library.snapshot().await;
        let track_map: HashMap<&str, &ScannedTrack> = library
            .tracks
            .iter()
            .map(|t| (t.id.as_str(), t))
            .collect();

        if let Some(current) = snapshot.current_track {
            let queue_idx = snapshot
                .queue
                .iter()
                .position(|q| q.id == current.id)
                .unwrap_or(0);
            let track_info = track_map.get(current.id.as_str()).copied();
            let artwork_path = track_info.and_then(|t| t.album_art_path.clone());
            let subtitle = match track_info {
                Some(track) => track_display_subtitle(track),
                None => current.subtitle,
            };
            return vec![AutoItem {
                id: format!("queue:{queue_idx}"),
                title: current.title,
                subtitle,
                duration_ms: current.duration_ms,
                is_playable: true,
                is_browsable: false,
                artwork_path,
            }];
        }

        if let Some(first) = snapshot.queue.into_iter().next() {
            let track_info = track_map.get(first.id.as_str()).copied();
            let artwork_path = track_info.and_then(|t| t.album_art_path.clone());
            let subtitle = match track_info {
                Some(track) => track_display_subtitle(track),
                None => first.subtitle,
            };
            return vec![AutoItem {
                id: "queue:0".into(),
                title: first.title,
                subtitle,
                duration_ms: first.duration_ms,
                is_playable: true,
                is_browsable: false,
                artwork_path,
            }];
        }

        let groups = group_library_albums(&library.tracks);
        if let Some(first_album) = groups.into_iter().next() {
            if let Some(first_track) = first_album.tracks.into_iter().next() {
                return vec![AutoItem {
                    id: format!("track:{}:album:{}", first_track.id, first_album.id),
                    title: track_display_title(&first_track),
                    subtitle: track_display_subtitle(&first_track),
                    duration_ms: first_track.audio.duration_ms,
                    is_playable: true,
                    is_browsable: false,
                    artwork_path: first_track.album_art_path.or(first_album.artwork_path),
                }];
            }
        }

        Vec::new()
    }

    /// Search across composers, albums, playlists, and tracks for Android Auto `onSearch`.
    pub async fn auto_search(&self, query: &str) -> Vec<AutoItem> {
        let compiled = compile_search_query(query);
        if compiled.is_empty() {
            return Vec::new();
        }
        let library = self.library.snapshot().await;
        let playlists_snapshot = self.playlists.snapshot().await;
        let groups = group_library_albums(&library.tracks);
        let mut results: Vec<AutoItem> = Vec::new();
        const MAX_RESULTS: usize = 40;

        // 1. Matching playlists
        let track_art: HashMap<&str, &str> = library
            .tracks
            .iter()
            .filter_map(|t| t.album_art_path.as_deref().map(|p| (t.id.as_str(), p)))
            .collect();
        for pl in &playlists_snapshot.playlists {
            if results.len() >= MAX_RESULTS {
                break;
            }
            if compiled.matches_text(&pl.name) {
                let first_art = pl
                    .track_ids
                    .iter()
                    .find_map(|tid| track_art.get(tid.as_str()).map(|s| s.to_string()));
                results.push(AutoItem {
                    id: format!("playlist:{}", pl.id),
                    title: pl.name.clone(),
                    subtitle: format!("Playlist • {} tracks", pl.track_ids.len()),
                    duration_ms: 0,
                    is_playable: true,
                    is_browsable: true,
                    artwork_path: first_art,
                });
            }
        }

        // 2. Matching albums (by title, composer, credits, and album track metadata)
        for grp in &groups {
            if results.len() >= MAX_RESULTS {
                break;
            }
            let album_fields = album_group_search_fields(grp);
            if compiled.matches_lowercased_fields(&album_fields) {
                let mut sub = grp.composer.clone();
                if !grp.credit.is_empty() {
                    if !sub.is_empty() {
                        sub.push_str(" • ");
                    }
                    sub.push_str(&grp.credit);
                }
                if sub.is_empty() {
                    sub = format!("{} tracks", grp.tracks.len());
                }
                results.push(AutoItem {
                    id: format!("album:{}", grp.id),
                    title: grp.title.clone(),
                    subtitle: sub,
                    duration_ms: grp.total_duration_ms,
                    is_playable: true,
                    is_browsable: true,
                    artwork_path: grp.artwork_path.clone(),
                });
            }
        }

        // 3. Matching tracks (by title, work, movement, performer credits, and mapped metadata)
        for grp in &groups {
            if results.len() >= MAX_RESULTS {
                break;
            }
            for track in &grp.tracks {
                if results.len() >= MAX_RESULTS {
                    break;
                }
                let title = track_display_title(track);
                let subtitle = track_display_subtitle(track);
                let track_fields = track_search_fields(track, &title, &subtitle);
                if compiled.matches_lowercased_fields(&track_fields) {
                    results.push(AutoItem {
                        id: format!("track:{}:album:{}", track.id, grp.id),
                        title,
                        subtitle,
                        duration_ms: track.audio.duration_ms,
                        is_playable: true,
                        is_browsable: false,
                        artwork_path: track.album_art_path.clone().or_else(|| grp.artwork_path.clone()),
                    });
                }
            }
        }

        results
    }

    /// Play a specific track within a playlist, queuing the whole playlist and starting at that track.
    pub async fn auto_play_playlist_track(
        &self,
        playlist_id: &str,
        track_id: &str,
    ) -> Result<PlaybackSnapshot, AppCoreError> {
        let playlists = self.playlists.snapshot().await;
        let playlist = playlists
            .playlists
            .into_iter()
            .find(|p| p.id == playlist_id)
            .ok_or_else(|| {
                AppCoreError::Playback(aria_playback::PlaybackError::Output(format!(
                    "Playlist not found: {playlist_id}"
                )))
            })?;

        let library = self.library.snapshot().await;
        let track_map: HashMap<&str, &ScannedTrack> = library
            .tracks
            .iter()
            .map(|t| (t.id.as_str(), t))
            .collect();

        let tracks: Vec<&ScannedTrack> = playlist
            .track_ids
            .iter()
            .filter_map(|tid| track_map.get(tid.as_str()).copied())
            .collect();

        if tracks.is_empty() {
            return Err(AppCoreError::Playback(aria_playback::PlaybackError::Output(
                format!("Playlist is empty: {playlist_id}"),
            )));
        }

        let initial_idx = tracks
            .iter()
            .position(|t| t.id == track_id)
            .unwrap_or(0);
        let requests: Vec<PlayTrackRequest> = tracks.into_iter().map(create_play_request).collect();
        if initial_idx == 0 {
            self.replace_queue(requests, true).await
        } else {
            self.replace_queue(requests, false).await?;
            self.play_queue_index(initial_idx).await
        }
    }

    /// Play a specific track, optionally providing the album context so that the entire album is queued
    pub async fn auto_play_track(
        &self,
        track_id: &str,
        album_id: Option<&str>,
    ) -> Result<PlaybackSnapshot, AppCoreError> {
        let library = self.library.snapshot().await;

        if let Some(alb_id) = album_id {
            let mut tracks: Vec<ScannedTrack> = library
                .tracks
                .into_iter()
                .filter(|t| album_id_for_track(t) == alb_id)
                .collect();
            tracks.sort_by_key(track_sort_key);

            let initial_idx = tracks
                .iter()
                .position(|t| t.id == track_id)
                .unwrap_or(0);

            let requests: Vec<PlayTrackRequest> = tracks.iter().map(create_play_request).collect();
            if initial_idx == 0 {
                self.replace_queue(requests, true).await
            } else {
                self.replace_queue(requests, false).await?;
                self.play_queue_index(initial_idx).await
            }
        } else {
            let track = library
                .tracks
                .into_iter()
                .find(|t| t.id == track_id)
                .ok_or_else(|| {
                    AppCoreError::Playback(aria_playback::PlaybackError::Output(format!(
                        "Track not found: {track_id}"
                    )))
                })?;
            let request = create_play_request(&track);
            self.play_track(request).await
        }
    }

    /// Search the library and play the best match (voice search action)
    pub async fn auto_play_from_search(&self, query: &str) -> Result<PlaybackSnapshot, AppCoreError> {
        let compiled = compile_search_query(query);
        if compiled.is_empty() {
            return self.play().await;
        }

        let q_lower = query.trim().to_lowercase();
        let playlists = self.playlists.snapshot().await;
        // 0. Try matching playlist name
        for pl in &playlists.playlists {
            if compiled.matches_text(&pl.name) && !pl.track_ids.is_empty() {
                return self.auto_play_playlist(&pl.id).await;
            }
        }

        let library = self.library.snapshot().await;
        let groups = group_library_albums(&library.tracks);

        // 1. Try matching album metadata (title, composer, credits, and track fields)
        for grp in &groups {
            let album_fields = album_group_search_fields(grp);
            if compiled.matches_lowercased_fields(&album_fields) {
                return self.auto_play_album(&grp.id).await;
            }
        }

        // 2. Try matching track title, work, subtitle, and mapped metadata
        for grp in &groups {
            for (idx, track) in grp.tracks.iter().enumerate() {
                let title = track_display_title(track);
                let subtitle = track_display_subtitle(track);
                let track_fields = track_search_fields(track, &title, &subtitle);
                if compiled.matches_lowercased_fields(&track_fields) {
                    let requests: Vec<PlayTrackRequest> =
                        grp.tracks.iter().map(create_play_request).collect();
                    if idx == 0 {
                        return self.replace_queue(requests, true).await;
                    } else {
                        self.replace_queue(requests, false).await?;
                        return self.play_queue_index(idx).await;
                    }
                }
            }
        }

        // 4. Voice shortcut for random tracks when no specific item matched
        if q_lower.contains("random") || q_lower.contains("shuffle") {
            return self.auto_play_random_tracks(AUTO_RANDOM_TRACK_COUNT).await;
        }

        // 5. Fallback: resume playback if queue exists
        self.play().await
    }

    /// Get full now-playing information for automotive dashboard display
    pub async fn auto_get_now_playing(&self) -> Option<AutoNowPlaying> {
        let snapshot = self.playback.snapshot().await;
        let current = snapshot.current_track?;
        let is_playing = snapshot.status == aria_domain::PlaybackStatus::Playing;
        let active_queue_index = snapshot
            .current_queue_index
            .filter(|&idx| idx < snapshot.queue.len())
            .or_else(|| snapshot.queue.iter().position(|q| q.id == current.id));

        let library = self.library.snapshot().await;
        let track_info = library.tracks.iter().find(|t| t.id == current.id);

        let (work_title, movement_title, row3_credits, composer, performers, artist) = match track_info {
            Some(track) => {
                let (work, movement) = track_work_and_movement(track);
                (
                    work,
                    movement,
                    build_auto_row3_credits(track),
                    join_field(track, "composer"),
                    track_performer_credits(track),
                    track_display_subtitle(track),
                )
            }
            None => {
                let (work, movement) = split_work_and_movement(&current.title, None);
                (
                    work,
                    movement,
                    current.subtitle.clone(),
                    String::new(),
                    String::new(),
                    current.subtitle,
                )
            }
        };
        let album = track_info
            .and_then(|t| first_field(t, "album"))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_default()
            .to_string();
        let album_id = track_info.map(album_id_for_track);
        let artwork_path = track_info.and_then(|t| t.album_art_path.clone());

        let spec = track_info
            .map(|t| {
                let fmt = t.audio.format.to_uppercase();
                match (t.audio.sample_rate, t.audio.bit_depth) {
                    (Some(sr), Some(bd)) => format!("{fmt} {}kHz / {bd}-bit", sr / 1000),
                    (Some(sr), None) => format!("{fmt} {}kHz", sr / 1000),
                    _ => fmt,
                }
            })
            .unwrap_or_default();

        let title_scroll_enabled = self.settings.snapshot().await.android_auto_title_scroll;

        Some(AutoNowPlaying {
            title: current.title,
            artist,
            work_title,
            movement_title,
            row3_credits,
            composer,
            performers,
            album,
            spec,
            position_ms: snapshot.position_ms,
            duration_ms: current.duration_ms,
            is_playing,
            track_id: Some(current.id),
            album_id,
            artwork_path,
            active_queue_index,
            title_scroll_enabled,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aria_domain::AudioPropertiesSnapshot;
    use std::collections::BTreeMap;

    #[allow(clippy::too_many_arguments)]
    fn make_test_track(
        id: &str,
        path: &str,
        album: &str,
        title: &str,
        composer: &str,
        conductor: &str,
        disc: u32,
        track_num: u32,
        duration_ms: u64,
    ) -> ScannedTrack {
        let mut mapped = BTreeMap::new();
        mapped.insert("album".into(), vec![album.into()]);
        mapped.insert("title".into(), vec![title.into()]);
        mapped.insert("composer".into(), vec![composer.into()]);
        mapped.insert("conductor".into(), vec![conductor.into()]);
        mapped.insert("disc_number".into(), vec![disc.to_string()]);
        mapped.insert("track_number".into(), vec![track_num.to_string()]);

        ScannedTrack {
            id: id.into(),
            path: path.into(),
            file_name: format!("{id}.flac"),
            album_art_path: Some(format!("/art/{album}.jpg")),
            file_size_bytes: None,
            modified_unix_secs: None,
            audio: AudioPropertiesSnapshot {
                format: "flac".into(),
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
    fn test_group_library_albums_and_sort_tracks() {
        let t1 = make_test_track("t1", "C:/music/b5/01.flac", "Beethoven: Symphony No. 5", "I. Allegro", "Beethoven", "Karajan", 1, 1, 450000);
        let t2 = make_test_track("t2", "C:/music/b5/02.flac", "Beethoven: Symphony No. 5", "II. Andante", "Beethoven", "Karajan", 1, 2, 550000);
        let t3 = make_test_track("t3", "C:/music/bach/01.flac", "Bach: Goldberg Variations", "Aria", "J.S. Bach", "Gould", 1, 1, 180000);

        let groups = group_library_albums(&[t2, t3, t1]);
        assert_eq!(groups.len(), 2);

        // Sorted alphabetically: "Bach: Goldberg Variations" comes before "Beethoven: Symphony No. 5"
        assert_eq!(groups[0].title, "Bach: Goldberg Variations");
        assert_eq!(groups[1].title, "Beethoven: Symphony No. 5");

        // Within Beethoven, tracks are sorted by track_num (t1 then t2)
        assert_eq!(groups[1].tracks[0].id, "t1");
        assert_eq!(groups[1].tracks[1].id, "t2");
        assert_eq!(groups[1].total_duration_ms, 1000000);
    }

    #[test]
    fn test_track_display_title_and_subtitle() {
        let mut track = make_test_track("t1", "C:/music/b5/01.flac", "Beethoven: Symphony No. 5", "Allegro con brio", "Ludwig van Beethoven", "Herbert von Karajan", 1, 1, 450000);
        track.mapped_fields.insert("work".into(), vec!["Symphony No. 5 in C minor, Op. 67".into()]);
        track.mapped_fields.insert("movement".into(), vec!["I. Allegro con brio".into()]);
        track.mapped_fields.insert("ensemble".into(), vec!["Berliner Philharmoniker".into()]);

        let title = track_display_title(&track);
        assert_eq!(title, "Symphony No. 5 in C minor, Op. 67: I. Allegro con brio");

        let subtitle = track_display_subtitle(&track);
        assert_eq!(subtitle, "Ludwig van Beethoven • Herbert von Karajan / Berliner Philharmoniker");
    }

    #[test]
    fn test_auto_now_playing_serializes_active_queue_index() {
        let info = AutoNowPlaying {
            title: "I. Allegro".into(),
            artist: "Beethoven • Karajan".into(),
            work_title: "Symphony No. 5".into(),
            movement_title: "I. Allegro".into(),
            row3_credits: "Beethoven / Karajan".into(),
            composer: "Beethoven".into(),
            performers: "Karajan".into(),
            album: "Symphony No. 5".into(),
            spec: "FLAC 96kHz / 24-bit".into(),
            position_ms: 12000,
            duration_ms: 450000,
            is_playing: true,
            track_id: Some("t1".into()),
            album_id: Some("alb1".into()),
            artwork_path: Some("/art/b5.jpg".into()),
            active_queue_index: Some(2),
            title_scroll_enabled: true,
        };
        let json = serde_json::to_string(&info).expect("serialize AutoNowPlaying");
        assert!(json.contains("\"activeQueueIndex\":2"));
    }

    #[test]
    fn test_select_random_tracks_limits_and_deduplicates() {
        let tracks: Vec<ScannedTrack> = (0..150)
            .map(|i| {
                make_test_track(
                    &format!("t{i}"),
                    &format!("C:/music/a/{i:03}.flac"),
                    "Anthology",
                    &format!("Track {i}"),
                    "Composer",
                    "Conductor",
                    1,
                    i as u32 + 1,
                    180000,
                )
            })
            .collect();
        let refs: Vec<&ScannedTrack> = tracks.iter().collect();

        let chosen = select_random_tracks(&refs, AUTO_RANDOM_TRACK_COUNT);
        assert_eq!(chosen.len(), AUTO_RANDOM_TRACK_COUNT);

        let unique_ids: std::collections::HashSet<&str> =
            chosen.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(unique_ids.len(), AUTO_RANDOM_TRACK_COUNT);

        let smaller = select_random_tracks(&refs[..12], AUTO_RANDOM_TRACK_COUNT);
        assert_eq!(smaller.len(), 12);

        assert!(select_random_tracks(&[], AUTO_RANDOM_TRACK_COUNT).is_empty());
        assert!(select_random_tracks(&refs, 0).is_empty());
    }

    #[test]
    fn test_filter_track_refs_for_mode_respects_remote_only_with_fallback() {
        let local = make_test_track("l1", "C:/music/01.flac", "Local", "T1", "Bach", "", 1, 1, 1000);
        let remote = make_test_track(
            "r1",
            "remote://gdrive/01.flac",
            "Remote",
            "T2",
            "Mozart",
            "",
            1,
            1,
            1000,
        );

        let mixed = vec![local.clone(), remote.clone()];
        let remote_only = filter_track_refs_for_mode(&mixed, true);
        assert_eq!(remote_only.len(), 1);
        assert_eq!(remote_only[0].id, "r1");

        let local_only = filter_track_refs_for_mode(&mixed, false);
        assert_eq!(local_only.len(), 1);
        assert_eq!(local_only[0].id, "l1");

        // Fallback when only remote tracks exist and remote_storage_only is false
        let only_remote = vec![remote];
        let fallback = filter_track_refs_for_mode(&only_remote, false);
        assert_eq!(fallback.len(), 1);
        assert_eq!(fallback[0].id, "r1");
    }

    #[test]
    fn test_automotive_search_fields_boolean_quotes_wildcards() {
        let mut t1 = make_test_track(
            "t1",
            "C:/music/beethoven/01.flac",
            "Symphonies Nos. 5 & 7",
            "Symphony No. 5 in C minor, Op. 67",
            "Ludwig van Beethoven",
            "Herbert von Karajan",
            1,
            1,
            450000,
        );
        t1.mapped_fields
            .insert("ensemble".into(), vec!["Berliner Philharmoniker".into()]);
        let t2 = make_test_track(
            "t2",
            "C:/music/beethoven-abbado/01.flac",
            "Symphonies Nos. 5 & 7",
            "Symphony No. 5 in C minor, Op. 67",
            "Ludwig van Beethoven",
            "Claudio Abbado",
            1,
            1,
            440000,
        );

        let groups = group_library_albums(&[t1, t2]);
        let q = compile_search_query("beethoven karajan");
        let matching: Vec<&AlbumGroup> = groups
            .iter()
            .filter(|grp| q.matches_lowercased_fields(&album_group_search_fields(grp)))
            .collect();
        assert_eq!(matching.len(), 1);
        assert!(matching[0].credit.contains("Karajan"));

        let q_not = compile_search_query("beethoven NOT karajan");
        let not_matching: Vec<&AlbumGroup> = groups
            .iter()
            .filter(|grp| q_not.matches_lowercased_fields(&album_group_search_fields(grp)))
            .collect();
        assert_eq!(not_matching.len(), 1);
        assert!(not_matching[0].credit.contains("Abbado"));

        let q_phrase_wild = compile_search_query("'symphony no. ?' \"berliner phil*\"");
        let phrase_matching: Vec<&AlbumGroup> = groups
            .iter()
            .filter(|grp| q_phrase_wild.matches_lowercased_fields(&album_group_search_fields(grp)))
            .collect();
        assert_eq!(phrase_matching.len(), 1);
        assert!(phrase_matching[0].credit.contains("Karajan"));

        let t_faure = make_test_track(
            "t3",
            "C:/music/faure/01.flac",
            "Fauré: Requiem, Op. 48",
            "I. Introït et Kyrie",
            "Gabriel Fauré",
            "André Cluytens",
            1,
            1,
            390_000,
        );
        let faure_groups = group_library_albums(&[t_faure]);
        let q_ascii = compile_search_query("faure introit cluytens");
        assert!(
            q_ascii.matches_normalized_fields(&album_group_search_fields(&faure_groups[0])),
            "ASCII query should match accented classical metadata"
        );
    }

    #[test]
    fn test_track_display_subtitle_uses_first_ensemble_and_soloist_and_ignores_missing() {
        let mut full = make_test_track(
            "t1",
            "/music/concerto/01.flac",
            "Violin Concerto",
            "I. Allegro",
            "Ludwig van Beethoven",
            "Herbert von Karajan",
            1,
            1,
            600000,
        );
        full.mapped_fields.insert(
            "ensemble".into(),
            vec![
                "Berliner Philharmoniker".into(),
                "Wiener Philharmoniker".into(),
            ],
        );
        full.mapped_fields.insert(
            "soloist".into(),
            vec!["Anne-Sophie Mutter".into(), "Yo-Yo Ma".into()],
        );
        assert_eq!(
            track_display_subtitle(&full),
            "Ludwig van Beethoven • Herbert von Karajan / Anne-Sophie Mutter / Berliner Philharmoniker"
        );

        // Delimiter-separated multi-values in a single string also yield only the first value
        let mut delimited = make_test_track(
            "t2",
            "/music/concerto/02.flac",
            "Double Concerto",
            "I. Allegro",
            "Johannes Brahms",
            "",
            1,
            1,
            500000,
        );
        delimited.mapped_fields.insert(
            "ensemble".into(),
            vec!["  ".into(), "Concertgebouw Orchestra; Choir".into()],
        );
        delimited.mapped_fields.insert(
            "soloist".into(),
            vec!["David Oistrakh / Mstislav Rostropovich".into()],
        );
        assert_eq!(
            track_display_subtitle(&delimited),
            "Johannes Brahms • David Oistrakh / Concertgebouw Orchestra"
        );

        // Missing composer, conductor, ensemble -> soloist only
        let mut soloist_only = make_test_track(
            "t3",
            "/music/solo/01.flac",
            "Sonatas",
            "Sonata No. 1",
            "",
            "",
            1,
            1,
            240000,
        );
        soloist_only
            .mapped_fields
            .insert("soloist".into(), vec!["Glenn Gould".into()]);
        assert_eq!(track_display_subtitle(&soloist_only), "Glenn Gould");

        // All four missing -> empty string
        let empty = make_test_track(
            "t4",
            "/music/empty/01.flac",
            "Unknown",
            "Track 1",
            "",
            "",
            1,
            1,
            120000,
        );
        assert_eq!(track_display_subtitle(&empty), "");

        // Duplicate performer name across ensemble and soloist is not repeated
        let mut dup = make_test_track(
            "t5",
            "/music/symphony/01.flac",
            "Symphony",
            "I. Allegro",
            "Gustav Mahler",
            "Claudio Abbado",
            1,
            1,
            400000,
        );
        dup.mapped_fields
            .insert("ensemble".into(), vec!["The Brodsky Quartet".into()]);
        dup.mapped_fields
            .insert("soloist".into(), vec!["Brodsky Quartet".into()]);
        assert_eq!(
            track_display_subtitle(&dup),
            "Gustav Mahler • Claudio Abbado / The Brodsky Quartet"
        );

        // Album grouping also takes only the first ensemble and soloist (with ensemble last)
        let groups = group_library_albums(&[full]);
        assert_eq!(groups.len(), 1);
        assert_eq!(
            groups[0].credit,
            "Herbert von Karajan / Anne-Sophie Mutter / Berliner Philharmoniker"
        );
    }

    #[test]
    fn test_split_work_and_movement_and_row3_credits() {
        // 1. Standard work + movement with Roman numeral
        assert_eq!(
            split_work_and_movement(
                "Sonata No. 1 for Solo Violin in G Minor, BWV 1001: II. Fuga. Allegro",
                Some("Johann Sebastian Bach")
            ),
            (
                "Sonata No. 1 for Solo Violin in G Minor, BWV 1001".into(),
                "II. Fuga. Allegro".into()
            )
        );

        // 2. Catalog containing a colon (Hob. I:11) must split at the movement, not the catalog colon
        assert_eq!(
            split_work_and_movement(
                "Symphony No. 11 in E-Flat Major, Hob. I:11: IV. Finale. Presto",
                Some("Joseph Haydn")
            ),
            (
                "Symphony No. 11 in E-Flat Major, Hob. I:11".into(),
                "IV. Finale. Presto".into()
            )
        );

        // 3. Opera act/scene
        assert_eq!(
            split_work_and_movement(
                "Don Giovanni, K. 527: Act 2: \"Do not tell me, my beautiful\"",
                Some("Wolfgang Amadeus Mozart")
            ),
            (
                "Don Giovanni, K. 527".into(),
                "Act 2: \"Do not tell me, my beautiful\"".into()
            )
        );

        // 4. Standalone work with no movement stays intact on Row 1 (empty work)
        assert_eq!(
            split_work_and_movement(
                "The Woman without a Shadow, Op. 65",
                Some("Richard Strauss")
            ),
            ("".into(), "The Woman without a Shadow, Op. 65".into())
        );

        // 5. Row 3 credits: ensemble placed last, long person names shortened to surnames,
        //    diacritic duplicates collapsed
        let mut strauss = make_test_track(
            "s1",
            "/music/strauss/01.flac",
            "Die Frau ohne Schatten",
            "The Woman without a Shadow, Op. 65",
            "Richard Strauss",
            "Sir Georg Solti",
            1,
            1,
            300000,
        );
        strauss.mapped_fields.insert(
            "ensemble".into(),
            vec!["Vienna Philharmonic".into(), "Vienna State Opera Chorus".into()],
        );
        strauss
            .mapped_fields
            .insert("soloist".into(), vec!["Reinhild Runkel".into(), "Plácido Domingo".into()]);
        assert_eq!(
            build_auto_row3_credits(&strauss),
            "Strauss / Solti / Runkel / Vienna Philharmonic"
        );

        // 6. Diacritic duplicate between conductor and soloist ("Antal Dorati" vs "Antal Doráti")
        let mut haydn = make_test_track(
            "h1",
            "/music/haydn/01.flac",
            "Haydn: Complete Symphonies",
            "Symphony No. 11 in E-Flat Major, Hob. I:11: IV. Finale. Presto",
            "Joseph Haydn",
            "Antal Dorati",
            1,
            1,
            240000,
        );
        haydn
            .mapped_fields
            .insert("soloist".into(), vec!["Antal Doráti".into()]);
        haydn
            .mapped_fields
            .insert("ensemble".into(), vec!["Philharmonia Hungarica".into()]);
        assert_eq!(
            build_auto_row3_credits(&haydn),
            "Haydn / Dorati / Philharmonia Hungarica"
        );

        // 7. Short credits keep full names (and keep ensemble last without duplicating soloist)
        let mut britten = make_test_track(
            "b1",
            "/music/britten/01.flac",
            "String Quartets",
            "String Quartet No. 1 in D Major, Op. 25: II. Allegretto con slancio",
            "Benjamin Britten",
            "",
            1,
            1,
            180000,
        );
        britten
            .mapped_fields
            .insert("ensemble".into(), vec!["The Brodsky Quartet".into()]);
        britten
            .mapped_fields
            .insert("soloist".into(), vec!["Brodsky Quartet".into()]);
        assert_eq!(
            build_auto_row3_credits(&britten),
            "Benjamin Britten / The Brodsky Quartet"
        );
    }

    #[test]
    fn test_multi_value_title_preserves_all_values() {
        let mut track = make_test_track(
            "m14",
            "/music/mahler9/14. Tempo II.flac",
            "Mahler: Symphony No. 9",
            "Symphony No.9 in D",
            "Gustav Mahler",
            "Herbert von Karajan",
            1,
            14,
            900000,
        );
        track.mapped_fields.insert(
            "title".into(),
            vec!["Symphony No.9 in D".into(), "2. Satz: Tempo II".into()],
        );

        assert_eq!(
            track_display_title(&track),
            "Symphony No.9 in D / 2. Satz: Tempo II"
        );
        assert_eq!(
            track_work_and_movement(&track),
            (
                "Symphony No.9 in D".to_string(),
                "2. Satz: Tempo II".to_string()
            )
        );
    }
}
