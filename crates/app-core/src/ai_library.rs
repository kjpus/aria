//! AI-powered classical library query & playlist generation over Aria's
//! configured AI transport (Antigravity CLI, Gemini CLI, or Gemini HTTP API).
//!
//! Uses compact album-grouped catalog projections with short surrogate IDs
//! (`A1`, `T1`, ...) so large classical libraries stay token-efficient and
//! every returned track/album ID is strictly validated against the live
//! library before reaching the UI.

use std::collections::HashSet;

use aria_domain::{
    log_diagnostic, AiLibraryRequest, AiLibraryResponse, AiLibraryTaskMode, AiLibraryTrackPick,
    AiNotesSettings, AiNotesTransport, DiagnosticLogLevel, DiagnosticSubsystem, Playlist,
    ScannedTrack,
};
use aria_library::{
    build_catalog_projection_with_scope, render_compact_ai_catalog, CatalogProjection,
    CatalogSourceScope,
};
use aria_storage::AppDatabase;
use reqwest::Client;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::ai_cli::{self, extract_outermost_json_object};
use crate::ai_context;

const AI_LIBRARY_CLI_TIMEOUT_SECS: u64 = 150;
const AI_LIBRARY_API_VISIBLE_TOKENS: u32 = 3072;
const MAX_PROMPT_CHARS: usize = 1500;

const PLAYLIST_SYSTEM_PROMPT: &str = "\
You are a knowledgeable classical music curator building a playlist exclusively from the user's \
library catalog provided in the prompt. \
Rules:\n\
1. ONLY select track IDs (like T1, T2) that explicitly appear in the provided catalog. Never invent IDs or tracks.\n\
2. Respect classical musicality: keep related movements in logical order when appropriate, honor requested moods, composers, performers, eras, track counts, or total duration caps.\n\
3. Output strictly valid JSON matching the required schema (no markdown fences, no extra text).\n\
4. Provide a concise, evocative playlistName, a 1-2 sentence playlistDescription, a brief answer explaining your curation choices, and the ordered tracks array with short per-track reasons.";

const QUERY_SYSTEM_PROMPT: &str = "\
You are a knowledgeable classical music librarian answering questions strictly about the user's \
library catalog provided in the prompt. \
Rules:\n\
1. Base your answer ONLY on the provided catalog. Never fabricate recordings, performers, or IDs.\n\
2. Reference matching recordings clearly in plain prose inside `answer`, and list every relevant album ID (A#) in `matchedAlbumIds` and relevant track ID (T#) in `tracks`.\n\
3. Output strictly valid JSON matching the required schema (no markdown fences, no extra text).";

fn build_cli_library_schema(mode: AiLibraryTaskMode) -> Value {
    match mode {
        AiLibraryTaskMode::GeneratePlaylist => json!({
            "type": "object",
            "properties": {
                "playlistName": { "type": "string" },
                "playlistDescription": { "type": "string" },
                "answer": { "type": "string" },
                "tracks": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "id": { "type": "string" },
                            "reason": { "type": "string" }
                        },
                        "required": ["id"]
                    }
                },
                "matchedAlbumIds": {
                    "type": "array",
                    "items": { "type": "string" }
                }
            },
            "required": ["playlistName", "answer", "tracks"]
        }),
        AiLibraryTaskMode::Query => json!({
            "type": "object",
            "properties": {
                "answer": { "type": "string" },
                "tracks": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "id": { "type": "string" },
                            "reason": { "type": "string" }
                        },
                        "required": ["id"]
                    }
                },
                "matchedAlbumIds": {
                    "type": "array",
                    "items": { "type": "string" }
                }
            },
            "required": ["answer", "tracks", "matchedAlbumIds"]
        }),
    }
}

fn build_gemini_api_library_schema(mode: AiLibraryTaskMode) -> Value {
    match mode {
        AiLibraryTaskMode::GeneratePlaylist => json!({
            "type": "OBJECT",
            "properties": {
                "playlistName": { "type": "STRING" },
                "playlistDescription": { "type": "STRING" },
                "answer": { "type": "STRING" },
                "tracks": {
                    "type": "ARRAY",
                    "items": {
                        "type": "OBJECT",
                        "properties": {
                            "id": { "type": "STRING" },
                            "reason": { "type": "STRING" }
                        },
                        "required": ["id"]
                    }
                },
                "matchedAlbumIds": {
                    "type": "ARRAY",
                    "items": { "type": "STRING" }
                }
            },
            "required": ["playlistName", "answer", "tracks"]
        }),
        AiLibraryTaskMode::Query => json!({
            "type": "OBJECT",
            "properties": {
                "answer": { "type": "STRING" },
                "tracks": {
                    "type": "ARRAY",
                    "items": {
                        "type": "OBJECT",
                        "properties": {
                            "id": { "type": "STRING" },
                            "reason": { "type": "STRING" }
                        },
                        "required": ["id"]
                    }
                },
                "matchedAlbumIds": {
                    "type": "ARRAY",
                    "items": { "type": "STRING" }
                }
            },
            "required": ["answer", "tracks", "matchedAlbumIds"]
        }),
    }
}

fn build_library_user_prompt(
    request: &AiLibraryRequest,
    compact_catalog: &str,
    existing_playlists: &[Playlist],
) -> String {
    let mut lines = Vec::new();
    let trimmed_prompt: String = request.prompt.trim().chars().take(MAX_PROMPT_CHARS).collect();
    match request.mode {
        AiLibraryTaskMode::GeneratePlaylist => {
            lines.push(format!("USER PLAYLIST REQUEST: {trimmed_prompt}"));
            let mut constraints = Vec::new();
            if let Some(count) = request.target_track_count.filter(|&c| c > 0) {
                constraints.push(format!("Target approximately {count} tracks."));
            }
            if let Some(mins) = request.max_duration_minutes.filter(|&m| m > 0) {
                constraints.push(format!("Keep total playlist duration at or under {mins} minutes."));
            }
            if !constraints.is_empty() {
                lines.push(format!("CONSTRAINTS: {}", constraints.join(" ")));
            }
        }
        AiLibraryTaskMode::Query => {
            lines.push(format!("USER LIBRARY QUESTION: {trimmed_prompt}"));
        }
    }

    if !existing_playlists.is_empty() {
        let names: Vec<&str> = existing_playlists
            .iter()
            .take(25)
            .map(|p| p.name.as_str())
            .collect();
        lines.push(format!("EXISTING PLAYLISTS: {}", names.join(", ")));
    }

    lines.push(String::new());
    lines.push(compact_catalog.to_string());
    lines.join("\n")
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawLibraryPick {
    #[serde(alias = "trackId", alias = "track_id")]
    id: String,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawAiLibraryPayload {
    #[serde(default)]
    answer: Option<String>,
    #[serde(default)]
    playlist_name: Option<String>,
    #[serde(default)]
    playlist_description: Option<String>,
    #[serde(default)]
    tracks: Vec<RawLibraryPick>,
    #[serde(default)]
    track_ids: Vec<String>,
    #[serde(default)]
    matched_track_ids: Vec<String>,
    #[serde(default)]
    matched_album_ids: Vec<String>,
}

fn format_source_label(settings: &AiNotesSettings, reported_model: Option<&str>) -> String {
    match settings.transport {
        AiNotesTransport::Api => {
            let model = reported_model
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&settings.model);
            format!("Gemini API ({model})")
        }
        AiNotesTransport::Cli => {
            let cli_name = ai_cli::cli_provider_display_name(settings.cli_provider);
            let model = reported_model
                .or(Some(settings.cli_model.as_str()))
                .map(str::trim)
                .filter(|s| !s.is_empty());
            match model {
                Some(m) => format!("{cli_name} ({m})"),
                None => cli_name.to_string(),
            }
        }
    }
}

fn resolve_track_id(raw: &str, projection: &CatalogProjection) -> Option<String> {
    let cleaned = raw.trim().trim_matches(['[', ']', '`', '"', '\'']);
    if cleaned.is_empty() {
        return None;
    }
    if let Some(real_id) = projection.track_id_by_short.get(cleaned) {
        return Some(real_id.clone());
    }
    let upper = cleaned.to_ascii_uppercase();
    if let Some(real_id) = projection.track_id_by_short.get(&upper) {
        return Some(real_id.clone());
    }
    if projection.short_by_track_id.contains_key(cleaned) {
        return Some(cleaned.to_string());
    }
    None
}

fn resolve_album_id(raw: &str, projection: &CatalogProjection) -> Option<String> {
    let cleaned = raw.trim().trim_matches(['[', ']', '`', '"', '\'']);
    if cleaned.is_empty() {
        return None;
    }
    if let Some(real_id) = projection.album_id_by_short.get(cleaned) {
        return Some(real_id.clone());
    }
    let upper = cleaned.to_ascii_uppercase();
    if let Some(real_id) = projection.album_id_by_short.get(&upper) {
        return Some(real_id.clone());
    }
    projection
        .albums
        .iter()
        .find(|a| a.album_id == cleaned)
        .map(|a| a.album_id.clone())
}

#[allow(clippy::too_many_arguments)]
fn parse_and_validate_library_response(
    raw_text: &str,
    mode: AiLibraryTaskMode,
    projection: &CatalogProjection,
    source_label: String,
    model_id: Option<String>,
    total_catalog_tracks: u64,
    sent_catalog_tracks: u64,
    was_prefiltered: bool,
) -> Result<AiLibraryResponse, String> {
    let json_slice = extract_outermost_json_object(raw_text).unwrap_or(raw_text.trim());
    let payload: RawAiLibraryPayload = serde_json::from_str(json_slice).map_err(|err| {
        format!(
            "AI returned unreadable JSON for library request: {err}"
        )
    })?;

    let mut seen_tracks = HashSet::new();
    let mut picks = Vec::new();
    let mut dropped_invalid_ids = 0u32;

    for raw_pick in payload.tracks {
        match resolve_track_id(&raw_pick.id, projection) {
            Some(real_id) => {
                if seen_tracks.insert(real_id.clone()) {
                    let reason = raw_pick
                        .reason
                        .map(|r| r.trim().to_string())
                        .filter(|r| !r.is_empty());
                    picks.push(AiLibraryTrackPick {
                        track_id: real_id,
                        reason,
                    });
                }
            }
            None => {
                dropped_invalid_ids = dropped_invalid_ids.saturating_add(1);
            }
        }
    }

    for extra_id in payload
        .track_ids
        .into_iter()
        .chain(payload.matched_track_ids)
    {
        match resolve_track_id(&extra_id, projection) {
            Some(real_id) => {
                if seen_tracks.insert(real_id.clone()) {
                    picks.push(AiLibraryTrackPick {
                        track_id: real_id,
                        reason: None,
                    });
                }
            }
            None => {
                dropped_invalid_ids = dropped_invalid_ids.saturating_add(1);
            }
        }
    }

    let mut seen_albums = HashSet::new();
    let mut matched_album_ids = Vec::new();
    for raw_alb in payload.matched_album_ids {
        if let Some(real_album_id) = resolve_album_id(&raw_alb, projection) {
            if seen_albums.insert(real_album_id.clone()) {
                matched_album_ids.push(real_album_id);
            }
        }
    }

    let playlist_name = payload
        .playlist_name
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let playlist_description = payload
        .playlist_description
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let answer = payload
        .answer
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| playlist_description.clone())
        .unwrap_or_else(|| {
            if picks.is_empty() {
                "No matching tracks were found in your library.".to_string()
            } else {
                format!("Selected {} tracks from your library.", picks.len())
            }
        });

    Ok(AiLibraryResponse {
        mode,
        answer,
        playlist_name,
        playlist_description,
        picks,
        matched_album_ids,
        source_label,
        model_id,
        total_catalog_tracks,
        sent_catalog_tracks,
        was_prefiltered,
        dropped_invalid_ids,
    })
}

pub async fn run_ai_library_task(
    client: &Client,
    database: &AppDatabase,
    ai_settings: &AiNotesSettings,
    tracks: &[ScannedTrack],
    playlists: &[Playlist],
    request: &AiLibraryRequest,
    remote_storage_only: bool,
) -> Result<AiLibraryResponse, String> {
    let prompt = request.prompt.trim();
    if prompt.is_empty() {
        return Err("Please enter a library question or playlist prompt.".to_string());
    }

    if tracks.is_empty() {
        return Err(
            "Your Aria library is currently empty. Add and scan a music folder first.".to_string(),
        );
    }

    let mut effective = ai_settings.clone();
    ai_context::sanitize_ai_notes_settings(&mut effective);

    let scope = if remote_storage_only {
        CatalogSourceScope::RemoteOnly
    } else if request.include_remote_tracks {
        CatalogSourceScope::AllDeduplicated
    } else {
        CatalogSourceScope::LocalOnly
    };
    let projection = build_catalog_projection_with_scope(tracks, playlists, scope);
    if projection.stats.track_count == 0 {
        return Err(
            "No eligible tracks matched the current scope (try enabling remote tracks).".to_string(),
        );
    }

    let (max_chars, max_tracks) = ai_cli::recommended_catalog_prompt_budget(&effective);
    let compact = render_compact_ai_catalog(&projection, prompt, max_chars, max_tracks);

    let system_prompt = match request.mode {
        AiLibraryTaskMode::GeneratePlaylist => PLAYLIST_SYSTEM_PROMPT,
        AiLibraryTaskMode::Query => QUERY_SYSTEM_PROMPT,
    };
    let user_prompt = build_library_user_prompt(request, &compact.text, playlists);

    log_diagnostic(
        DiagnosticSubsystem::General,
        DiagnosticLogLevel::Info,
        format!(
            "Running AI library task ({:?}, transport={:?}, sent_tracks={}/{}, prefiltered={})",
            request.mode,
            effective.transport,
            compact.sent_tracks,
            compact.total_tracks,
            compact.was_prefiltered
        ),
        None,
    );

    let (raw_text, resolved_model) = match effective.transport {
        AiNotesTransport::Cli => {
            let cli_schema = build_cli_library_schema(request.mode);
            let resp = ai_cli::generate_via_cli_with_schema(
                &effective,
                system_prompt,
                &user_prompt,
                Some(cli_schema),
                AI_LIBRARY_CLI_TIMEOUT_SECS,
            )
            .await?;
            let model_id = resp.reported_model.or_else(|| {
                let m = effective.cli_model.trim();
                if m.is_empty() {
                    None
                } else {
                    Some(m.to_string())
                }
            });
            (resp.text, model_id)
        }
        AiNotesTransport::Api => {
            let api_schema = build_gemini_api_library_schema(request.mode);
            let (text, model) = ai_context::generate_gemini_structured_json(
                client,
                database,
                &effective,
                system_prompt,
                &user_prompt,
                api_schema,
                AI_LIBRARY_API_VISIBLE_TOKENS,
            )
            .await?;
            (text, Some(model))
        }
    };

    let source_label = format_source_label(&effective, resolved_model.as_deref());
    parse_and_validate_library_response(
        &raw_text,
        request.mode,
        &projection,
        source_label,
        resolved_model,
        compact.total_tracks,
        compact.sent_tracks,
        compact.was_prefiltered,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use aria_domain::AudioPropertiesSnapshot;
    use std::collections::BTreeMap;

    fn make_track(id: &str, album: &str, composer: &str, title: &str) -> ScannedTrack {
        let mut mapped = BTreeMap::new();
        mapped.insert("album".into(), vec![album.into()]);
        mapped.insert("composer".into(), vec![composer.into()]);
        mapped.insert("title".into(), vec![title.into()]);
        ScannedTrack {
            id: id.into(),
            path: id.into(),
            file_name: "01.flac".into(),
            album_art_path: None,
            file_size_bytes: None,
            modified_unix_secs: None,
            audio: AudioPropertiesSnapshot {
                format: "FLAC".into(),
                duration_ms: 240_000,
                sample_rate: Some(44100),
                bit_depth: Some(16),
                channels: Some(2),
            },
            raw_tags: BTreeMap::new(),
            mapped_fields: mapped,
        }
    }

    #[test]
    fn validates_surrogate_ids_dedupes_and_drops_hallucinations() {
        let tracks = vec![
            make_track("/m/bach/01.flac", "Cello Suites", "J.S. Bach", "Prelude"),
            make_track("/m/chopin/01.flac", "Nocturnes", "Frédéric Chopin", "Op. 9 No. 2"),
        ];
        let proj = build_catalog_projection_with_scope(
            &tracks,
            &[],
            CatalogSourceScope::AllDeduplicated,
        );

        let raw = json!({
            "playlistName": "Evening Solitude",
            "playlistDescription": "Intimate solo works.",
            "answer": "Selected two contemplative works.",
            "tracks": [
                { "id": "T1", "reason": "Warm solo cello opening" },
                { "id": "T999", "reason": "Hallucinated track" },
                { "id": "t1", "reason": "Duplicate case-insensitive" },
                { "id": "[T2]", "reason": "Lyrical piano nocturne" }
            ],
            "matchedAlbumIds": ["A1", "A99"]
        })
        .to_string();

        let parsed = parse_and_validate_library_response(
            &raw,
            AiLibraryTaskMode::GeneratePlaylist,
            &proj,
            "Gemini CLI (gemini-2.5-flash)".into(),
            Some("gemini-2.5-flash".into()),
            2,
            2,
            false,
        )
        .expect("should parse");

        assert_eq!(parsed.playlist_name.as_deref(), Some("Evening Solitude"));
        assert_eq!(parsed.picks.len(), 2);
        // Albums sort alphabetically by composer surname: "bach" (T1) before "chopin" (T2)
        assert_eq!(parsed.picks[0].track_id, "/m/bach/01.flac");
        assert_eq!(parsed.picks[1].track_id, "/m/chopin/01.flac");
        assert_eq!(parsed.dropped_invalid_ids, 1);
        assert_eq!(parsed.matched_album_ids.len(), 1);
    }
}
