//! Read-only Model Context Protocol (MCP) stdio server for Aria's classical
//! music library.
//!
//! # Security Invariants
//! - Opens `aria.sqlite3` strictly read-only (`SQLITE_OPEN_READ_ONLY`) with
//!   `PRAGMA query_only = ON`.
//! - Queries only `scanned_tracks`, `library_state`, and the `playlists` entry
//!   in `app_settings`.
//! - Never reads `remote_targets`, `ai_notes_api_key`, or any user secrets.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use aria_domain::{AudioPropertiesSnapshot, Playlist, PlaylistSnapshot, ScannedTrack};
use aria_library::{
    build_catalog_projection_with_scope, fold_search_text, format_duration_hms,
    format_duration_mmss, render_catalog_markdown, render_playlists_markdown, CatalogAlbum,
    CatalogProjection, CatalogSourceScope, CatalogTrack,
};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};

const SERVER_NAME: &str = "aria-mcp";
const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");
const DEFAULT_PROTOCOL_VERSION: &str = "2024-11-05";

/// Returns Aria's default desktop SQLite database path (`<data_local_dir>/Aria/aria.sqlite3`).
pub fn default_aria_db_path() -> PathBuf {
    let base_dir = dirs::data_local_dir()
        .or_else(|| std::env::current_dir().ok().map(|d| d.join(".cache")))
        .unwrap_or_else(std::env::temp_dir);
    base_dir.join("Aria").join("aria.sqlite3")
}

#[derive(Debug, Clone)]
pub struct LoadedLibraryData {
    pub last_scan_at: Option<String>,
    pub tracks: Vec<ScannedTrack>,
    pub playlists: Vec<Playlist>,
}

/// Strictly read-only loader for Aria's SQLite catalog tables.
pub fn load_library_readonly(db_path: &Path) -> Result<LoadedLibraryData, String> {
    if !db_path.is_file() {
        return Err(format!(
            "Aria SQLite database not found at '{}'. Launch Aria and scan a library first, or pass --db <path>.",
            db_path.display()
        ));
    }

    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(db_path, flags)
        .map_err(|err| format!("Failed to open '{}' read-only: {err}", db_path.display()))?;
    let _ = conn.execute_batch("PRAGMA query_only = ON; PRAGMA busy_timeout = 3000;");

    let last_scan_at: Option<String> = conn
        .query_row(
            "SELECT last_scan_at FROM library_state WHERE snapshot_id = 1",
            [],
            |row| row.get(0),
        )
        .ok()
        .flatten();

    let mut tracks = Vec::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT id, path, file_name, album_art_path, audio_json, raw_tags_json, mapped_fields_json
                 FROM scanned_tracks
                 ORDER BY path ASC",
            )
            .map_err(|err| format!("Failed preparing scanned_tracks query: {err}"))?;

        let rows = stmt
            .query_map([], |row| {
                let id: String = row.get(0)?;
                let path: String = row.get(1)?;
                let file_name: String = row.get(2)?;
                let album_art_path: Option<String> = row.get(3)?;
                let audio_json: String = row.get(4)?;
                let raw_tags_json: String = row.get(5)?;
                let mapped_fields_json: String = row.get(6)?;
                Ok((
                    id,
                    path,
                    file_name,
                    album_art_path,
                    audio_json,
                    raw_tags_json,
                    mapped_fields_json,
                ))
            })
            .map_err(|err| format!("Failed querying scanned_tracks: {err}"))?;

        for row_res in rows {
            let (id, path, file_name, album_art_path, audio_json, raw_tags_json, mapped_fields_json) =
                row_res.map_err(|err| format!("Failed reading track row: {err}"))?;
            let audio: AudioPropertiesSnapshot =
                serde_json::from_str(&audio_json).unwrap_or_default();
            let raw_tags: BTreeMap<String, Vec<String>> =
                serde_json::from_str(&raw_tags_json).unwrap_or_default();
            let mapped_fields: BTreeMap<String, Vec<String>> =
                serde_json::from_str(&mapped_fields_json).unwrap_or_default();

            tracks.push(ScannedTrack {
                id,
                path,
                file_name,
                album_art_path,
                file_size_bytes: None,
                modified_unix_secs: None,
                audio,
                raw_tags,
                mapped_fields,
            });
        }
    }

    // Only read the non-secret 'playlists' key from app_settings.
    let playlists = conn
        .query_row(
            "SELECT value_json FROM app_settings WHERE setting_key = 'playlists'",
            [],
            |row| row.get::<_, String>(0),
        )
        .ok()
        .and_then(|json_str| serde_json::from_str::<PlaylistSnapshot>(&json_str).ok())
        .map(|snap| snap.playlists)
        .unwrap_or_default();

    Ok(LoadedLibraryData {
        last_scan_at,
        tracks,
        playlists,
    })
}

pub struct AriaMcpServer {
    db_path: PathBuf,
}

impl AriaMcpServer {
    pub fn new(db_path: PathBuf) -> Self {
        Self { db_path }
    }

    /// Handles a single JSON-RPC 2.0 request line.
    /// Returns `Ok(Some(response))` for requests with an `id`, or `Ok(None)` for notifications.
    pub fn handle_message(&self, raw_line: &str) -> Option<Value> {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            return None;
        }

        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(err) => {
                return Some(json_rpc_error(
                    Value::Null,
                    -32700,
                    format!("Parse error: {err}"),
                ));
            }
        };

        let id = req.get("id").cloned();
        let method = req.get("method").and_then(Value::as_str).unwrap_or_default();
        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

        // Notifications have no `id` and expect no response.
        if id.is_none() || method.starts_with("notifications/") {
            return None;
        }
        let req_id = id.unwrap_or(Value::Null);

        match method {
            "initialize" => {
                let client_ver = params
                    .get("protocolVersion")
                    .and_then(Value::as_str)
                    .unwrap_or(DEFAULT_PROTOCOL_VERSION);
                Some(json_rpc_result(
                    req_id,
                    json!({
                        "protocolVersion": client_ver,
                        "capabilities": {
                            "tools": { "listChanged": false },
                            "resources": { "subscribe": false, "listChanged": false }
                        },
                        "serverInfo": {
                            "name": SERVER_NAME,
                            "version": SERVER_VERSION
                        }
                    }),
                ))
            }
            "ping" => Some(json_rpc_result(req_id, json!({}))),
            "tools/list" => Some(json_rpc_result(req_id, json!({ "tools": tool_definitions() }))),
            "tools/call" => {
                let tool_name = params.get("name").and_then(Value::as_str).unwrap_or_default();
                let args = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                match self.call_tool(tool_name, &args) {
                    Ok(content_text) => Some(json_rpc_result(
                        req_id,
                        json!({
                            "content": [
                                { "type": "text", "text": content_text }
                            ],
                            "isError": false
                        }),
                    )),
                    Err(err_msg) => Some(json_rpc_result(
                        req_id,
                        json!({
                            "content": [
                                { "type": "text", "text": err_msg }
                            ],
                            "isError": true
                        }),
                    )),
                }
            }
            "resources/list" => Some(json_rpc_result(
                req_id,
                json!({
                    "resources": [
                        {
                            "uri": "aria://library/catalog.md",
                            "name": "Aria Classical Library Catalog (Markdown)",
                            "description": "Metadata-only Markdown overview of all albums, works, performers, and audio formats.",
                            "mimeType": "text/markdown"
                        },
                        {
                            "uri": "aria://library/playlists.md",
                            "name": "Aria Playlists (Markdown)",
                            "description": "Metadata-only Markdown listing of all Aria playlists.",
                            "mimeType": "text/markdown"
                        }
                    ]
                }),
            )),
            "resources/read" => {
                let uri = params.get("uri").and_then(Value::as_str).unwrap_or_default();
                match self.read_resource(uri) {
                    Ok((mime_type, text)) => Some(json_rpc_result(
                        req_id,
                        json!({
                            "contents": [
                                {
                                    "uri": uri,
                                    "mimeType": mime_type,
                                    "text": text
                                }
                            ]
                        }),
                    )),
                    Err(err) => Some(json_rpc_error(req_id, -32602, err)),
                }
            }
            other => Some(json_rpc_error(
                req_id,
                -32601,
                format!("Method not found: {other}"),
            )),
        }
    }

    fn load_projection(
        &self,
        scope: CatalogSourceScope,
    ) -> Result<(CatalogProjection, Option<String>), String> {
        let data = load_library_readonly(&self.db_path)?;
        let projection = build_catalog_projection_with_scope(&data.tracks, &data.playlists, scope);
        Ok((projection, data.last_scan_at))
    }

    fn read_resource(&self, uri: &str) -> Result<(&'static str, String), String> {
        let (projection, _) = self.load_projection(CatalogSourceScope::AllDeduplicated)?;
        match uri {
            "aria://library/catalog.md" => Ok(("text/markdown", render_catalog_markdown(&projection))),
            "aria://library/playlists.md" => Ok(("text/markdown", render_playlists_markdown(&projection))),
            _ => Err(format!("Unknown resource URI: {uri}")),
        }
    }

    fn call_tool(&self, name: &str, args: &Value) -> Result<String, String> {
        match name {
            "library_stats" => {
                let scope = arg_source_scope(args);
                let (proj, last_scan_at) = self.load_projection(scope)?;
                let payload = json!({
                    "lastScanAt": last_scan_at,
                    "albumCount": proj.stats.album_count,
                    "trackCount": proj.stats.track_count,
                    "playlistCount": proj.stats.playlist_count,
                    "totalDuration": format_duration_hms(proj.stats.total_duration_ms),
                    "totalDurationMs": proj.stats.total_duration_ms,
                    "uniqueComposers": proj.stats.unique_composers,
                    "localTrackCount": proj.stats.local_track_count,
                    "remoteTrackCount": proj.stats.remote_track_count,
                    "syncedRemoteAlbumCount": proj.stats.synced_remote_album_count,
                    "formats": proj.stats.formats,
                    "topComposers": proj.stats.top_composers,
                });
                serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())
            }
            "search_albums" => {
                let scope = arg_source_scope(args);
                let limit = arg_usize(args, "limit", 25, 1, 100);
                let (proj, _) = self.load_projection(scope)?;
                let results = filter_albums(&proj.albums, args, limit);
                let payload = json!({
                    "totalAlbumsInLibrary": proj.stats.album_count,
                    "returned": results.len(),
                    "albums": results.into_iter().map(album_summary_json).collect::<Vec<_>>(),
                });
                serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())
            }
            "search_tracks" => {
                let scope = arg_source_scope(args);
                let limit = arg_usize(args, "limit", 40, 1, 200);
                let (proj, _) = self.load_projection(scope)?;
                let results = filter_tracks(&proj.albums, args, limit);
                let payload = json!({
                    "totalTracksInLibrary": proj.stats.track_count,
                    "returned": results.len(),
                    "tracks": results,
                });
                serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())
            }
            "get_album_details" => {
                let (proj, _) = self.load_projection(arg_source_scope(args))?;
                let id_or_short = arg_str(args, "album_id")
                    .or_else(|| arg_str(args, "short_id"))
                    .unwrap_or_default();
                let title_query = arg_str(args, "title").unwrap_or_default();

                let found = if !id_or_short.is_empty() {
                    let upper = id_or_short.to_ascii_uppercase();
                    proj.albums.iter().find(|a| {
                        a.album_id == id_or_short
                            || a.short_id.eq_ignore_ascii_case(&upper)
                    })
                } else if !title_query.is_empty() {
                    let needle = fold_search_text(title_query);
                    proj.albums
                        .iter()
                        .find(|a| fold_search_text(&a.title).contains(&needle))
                } else {
                    return Err("Provide either `album_id`, `short_id` (e.g. A1), or `title`.".into());
                };

                let Some(album) = found else {
                    return Err("No matching album found.".into());
                };
                serde_json::to_string_pretty(album).map_err(|e| e.to_string())
            }
            "list_composers" => {
                let filter = arg_str(args, "filter").map(fold_search_text);
                let limit = arg_usize(args, "limit", 50, 1, 500);
                let (proj, _) = self.load_projection(arg_source_scope(args))?;

                let mut map: HashMap<String, (String, u64, u64)> = HashMap::new();
                for album in &proj.albums {
                    let mut seen_in_album = std::collections::HashSet::new();
                    for trk in &album.tracks {
                        for comp in &trk.composers {
                            let key = fold_search_text(comp);
                            if let Some(ref f) = filter {
                                if !key.contains(f) {
                                    continue;
                                }
                            }
                            let entry = map
                                .entry(key.clone())
                                .or_insert_with(|| (comp.clone(), 0, 0));
                            entry.2 += 1;
                            if seen_in_album.insert(key) {
                                entry.1 += 1;
                            }
                        }
                    }
                }

                let mut list: Vec<Value> = map
                    .into_values()
                    .map(|(composer, album_count, track_count)| {
                        json!({
                            "composer": composer,
                            "albumCount": album_count,
                            "trackCount": track_count,
                        })
                    })
                    .collect();
                list.sort_by(|a, b| {
                    let tb = b["trackCount"].as_u64().unwrap_or(0);
                    let ta = a["trackCount"].as_u64().unwrap_or(0);
                    tb.cmp(&ta).then_with(|| {
                        a["composer"]
                            .as_str()
                            .unwrap_or("")
                            .to_lowercase()
                            .cmp(&b["composer"].as_str().unwrap_or("").to_lowercase())
                    })
                });
                let total = list.len();
                list.truncate(limit);

                serde_json::to_string_pretty(&json!({
                    "totalMatchingComposers": total,
                    "composers": list,
                }))
                .map_err(|e| e.to_string())
            }
            "list_playlists" => {
                let (proj, _) = self.load_projection(CatalogSourceScope::AllDeduplicated)?;
                let summaries: Vec<Value> = proj
                    .playlists
                    .iter()
                    .map(|p| {
                        json!({
                            "id": p.id,
                            "name": p.name,
                            "trackCount": p.track_count,
                            "totalDuration": format_duration_hms(p.total_duration_ms),
                            "totalDurationMs": p.total_duration_ms,
                        })
                    })
                    .collect();
                serde_json::to_string_pretty(&json!({
                    "playlistCount": summaries.len(),
                    "playlists": summaries,
                }))
                .map_err(|e| e.to_string())
            }
            "get_playlist_tracks" => {
                let (proj, _) = self.load_projection(CatalogSourceScope::AllDeduplicated)?;
                let id_arg = arg_str(args, "playlist_id").unwrap_or_default();
                let name_arg = arg_str(args, "name").unwrap_or_default();

                let found = if !id_arg.is_empty() {
                    proj.playlists
                        .iter()
                        .find(|p| p.id.eq_ignore_ascii_case(id_arg))
                } else if !name_arg.is_empty() {
                    let needle = fold_search_text(name_arg);
                    proj.playlists
                        .iter()
                        .find(|p| fold_search_text(&p.name).contains(&needle))
                } else {
                    return Err("Provide either `playlist_id` or `name`.".into());
                };

                let Some(playlist) = found else {
                    return Err("No matching playlist found.".into());
                };
                serde_json::to_string_pretty(playlist).map_err(|e| e.to_string())
            }
            "generate_playlist_m3u8" => {
                let data = load_library_readonly(&self.db_path)?;
                let proj = build_catalog_projection_with_scope(
                    &data.tracks,
                    &data.playlists,
                    arg_source_scope(args),
                );
                let track_by_id: HashMap<&str, &ScannedTrack> =
                    data.tracks.iter().map(|t| (t.id.as_str(), t)).collect();

                let raw_ids = args
                    .get("track_ids")
                    .and_then(Value::as_array)
                    .ok_or_else(|| "Missing required array parameter `track_ids`.".to_string())?;

                let mut lines = vec!["#EXTM3U".to_string()];
                let mut resolved = Vec::new();
                let mut missing = Vec::new();

                for val in raw_ids {
                    let Some(raw) = val.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                        continue;
                    };
                    let real_id = proj
                        .track_id_by_short
                        .get(raw)
                        .or_else(|| proj.track_id_by_short.get(&raw.to_ascii_uppercase()))
                        .map(String::as_str)
                        .unwrap_or(raw);

                    if let Some(track) = track_by_id.get(real_id) {
                        let secs = track.audio.duration_ms / 1000;
                        let title = track
                            .mapped_fields
                            .get("title")
                            .and_then(|v| v.first())
                            .map(String::as_str)
                            .unwrap_or(&track.file_name);
                        let composer = track
                            .mapped_fields
                            .get("composer")
                            .and_then(|v| v.first())
                            .map(String::as_str)
                            .unwrap_or("");
                        let display = if composer.is_empty() {
                            title.to_string()
                        } else {
                            format!("{composer} - {title}")
                        };
                        lines.push(format!("#EXTINF:{secs},{display}"));
                        lines.push(track.path.clone());
                        resolved.push(json!({
                            "trackId": track.id,
                            "title": title,
                            "composer": composer,
                            "duration": format_duration_mmss(track.audio.duration_ms),
                        }));
                    } else {
                        missing.push(raw.to_string());
                    }
                }

                let m3u8 = lines.join("\n");
                serde_json::to_string_pretty(&json!({
                    "resolvedCount": resolved.len(),
                    "missingIds": missing,
                    "m3u8": m3u8,
                    "tracks": resolved,
                }))
                .map_err(|e| e.to_string())
            }
            unknown => Err(format!("Unknown tool: {unknown}")),
        }
    }
}

fn json_rpc_result(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    })
}

fn json_rpc_error(id: Value, code: i32, message: String) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message
        }
    })
}

fn arg_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn arg_bool(args: &Value, key: &str, default: bool) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(default)
}

fn arg_source_scope(args: &Value) -> CatalogSourceScope {
    if let Some(src) = arg_str(args, "source") {
        return match src.to_ascii_lowercase().as_str() {
            "local" | "local_only" => CatalogSourceScope::LocalOnly,
            "remote" | "remote_only" => CatalogSourceScope::RemoteOnly,
            _ => CatalogSourceScope::AllDeduplicated,
        };
    }
    if !arg_bool(args, "include_remote", true) {
        CatalogSourceScope::LocalOnly
    } else {
        CatalogSourceScope::AllDeduplicated
    }
}

fn arg_usize(args: &Value, key: &str, default: usize, min: usize, max: usize) -> usize {
    args.get(key)
        .and_then(Value::as_u64)
        .map(|v| (v as usize).clamp(min, max))
        .unwrap_or(default)
}

fn arg_u64(args: &Value, key: &str) -> Option<u64> {
    args.get(key).and_then(Value::as_u64)
}

fn matches_folded(haystack: &str, needle: Option<&str>) -> bool {
    match needle {
        None => true,
        Some(n) => fold_search_text(haystack).contains(&fold_search_text(n)),
    }
}

fn album_summary_json(album: &CatalogAlbum) -> Value {
    json!({
        "shortId": album.short_id,
        "albumId": album.album_id,
        "title": album.title,
        "composers": album.composers,
        "conductors": album.conductors,
        "ensembles": album.ensembles,
        "soloists": album.soloists,
        "catalogNumbers": album.catalog_numbers,
        "year": album.year,
        "formats": album.formats,
        "trackCount": album.track_count,
        "totalDuration": format_duration_hms(album.total_duration_ms),
        "isRemote": album.is_remote,
        "syncedRemote": album.synced_remote,
    })
}

fn filter_albums<'a>(
    albums: &'a [CatalogAlbum],
    args: &Value,
    limit: usize,
) -> Vec<&'a CatalogAlbum> {
    let query = arg_str(args, "query").map(fold_search_text);
    let composer = arg_str(args, "composer");
    let conductor = arg_str(args, "conductor");
    let ensemble = arg_str(args, "ensemble");
    let soloist = arg_str(args, "soloist");
    let catalog = arg_str(args, "catalog");
    let year = arg_str(args, "year");
    let format = arg_str(args, "format");

    let mut out = Vec::new();
    for album in albums {
        if !matches_folded(&album.composers.join(" "), composer) {
            continue;
        }
        if !matches_folded(&album.conductors.join(" "), conductor) {
            continue;
        }
        if !matches_folded(&album.ensembles.join(" "), ensemble) {
            continue;
        }
        if !matches_folded(&album.soloists.join(" "), soloist) {
            continue;
        }
        if !matches_folded(&album.catalog_numbers.join(" "), catalog) {
            continue;
        }
        if !matches_folded(album.year.as_deref().unwrap_or(""), year) {
            continue;
        }
        if !matches_folded(&album.formats.join(" "), format) {
            continue;
        }
        if let Some(ref q) = query {
            let combined = fold_search_text(&format!(
                "{} {} {} {} {} {} {}",
                album.title,
                album.composers.join(" "),
                album.conductors.join(" "),
                album.ensembles.join(" "),
                album.soloists.join(" "),
                album.catalog_numbers.join(" "),
                album.tracks.iter().map(|t| t.title.as_str()).collect::<Vec<_>>().join(" ")
            ));
            if !q.split_whitespace().all(|tok| combined.contains(tok)) {
                continue;
            }
        }
        out.push(album);
        if out.len() >= limit {
            break;
        }
    }
    out
}

fn track_result_json(album: &CatalogAlbum, trk: &CatalogTrack) -> Value {
    json!({
        "shortId": trk.short_id,
        "trackId": trk.track_id,
        "albumShortId": album.short_id,
        "albumId": album.album_id,
        "album": album.title,
        "title": trk.title,
        "work": trk.work,
        "composers": trk.composers,
        "conductors": trk.conductors,
        "ensembles": trk.ensembles,
        "soloists": trk.soloists,
        "catalogNumbers": trk.catalog_numbers,
        "year": trk.year,
        "duration": format_duration_mmss(trk.duration_ms),
        "durationMs": trk.duration_ms,
        "format": trk.format,
        "sampleRate": trk.sample_rate,
        "bitDepth": trk.bit_depth,
        "isRemote": trk.is_remote,
    })
}

fn filter_tracks(albums: &[CatalogAlbum], args: &Value, limit: usize) -> Vec<Value> {
    let query = arg_str(args, "query").map(fold_search_text);
    let composer = arg_str(args, "composer");
    let title = arg_str(args, "title");
    let album_filter = arg_str(args, "album");
    let conductor = arg_str(args, "conductor");
    let ensemble = arg_str(args, "ensemble");
    let soloist = arg_str(args, "soloist");
    let catalog = arg_str(args, "catalog");
    let format = arg_str(args, "format");
    let min_secs = arg_u64(args, "min_duration_secs");
    let max_secs = arg_u64(args, "max_duration_secs");

    let mut out = Vec::new();
    for album in albums {
        if !matches_folded(&album.title, album_filter) {
            continue;
        }
        for trk in &album.tracks {
            if !matches_folded(&trk.composers.join(" "), composer) {
                continue;
            }
            if !matches_folded(
                &format!("{} {}", trk.title, trk.work.as_deref().unwrap_or("")),
                title,
            ) {
                continue;
            }
            if !matches_folded(&trk.conductors.join(" "), conductor) {
                continue;
            }
            if !matches_folded(&trk.ensembles.join(" "), ensemble) {
                continue;
            }
            if !matches_folded(&trk.soloists.join(" "), soloist) {
                continue;
            }
            if !matches_folded(&trk.catalog_numbers.join(" "), catalog) {
                continue;
            }
            if !matches_folded(&trk.format, format) {
                continue;
            }
            let secs = trk.duration_ms / 1000;
            if let Some(min_s) = min_secs {
                if secs < min_s {
                    continue;
                }
            }
            if let Some(max_s) = max_secs {
                if secs > max_s {
                    continue;
                }
            }
            if let Some(ref q) = query {
                let combined = fold_search_text(&format!(
                    "{} {} {} {} {} {} {} {}",
                    album.title,
                    trk.title,
                    trk.work.as_deref().unwrap_or(""),
                    trk.composers.join(" "),
                    trk.conductors.join(" "),
                    trk.ensembles.join(" "),
                    trk.soloists.join(" "),
                    trk.catalog_numbers.join(" "),
                ));
                if !q.split_whitespace().all(|tok| combined.contains(tok)) {
                    continue;
                }
            }

            out.push(track_result_json(album, trk));
            if out.len() >= limit {
                return out;
            }
        }
    }
    out
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "library_stats",
            "description": "Return summary statistics for the Aria classical music library (album/track/playlist counts, total duration, formats, top composers, and last scan time).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "source": { "type": "string", "enum": ["all", "local", "remote"], "description": "Catalog source scope: 'all' (default, deduplicates remote mirrors of local albums), 'local', or 'remote'." },
                    "include_remote": { "type": "boolean", "description": "Legacy boolean alias; set false for local-only." }
                }
            }
        },
        {
            "name": "search_albums",
            "description": "Search albums in Aria's classical music library by free-text query and/or structured fields (composer, conductor, ensemble, soloist, catalog number, year, audio format).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Free-text search across album, tracks, composers, performers, and catalog numbers." },
                    "composer": { "type": "string" },
                    "conductor": { "type": "string" },
                    "ensemble": { "type": "string" },
                    "soloist": { "type": "string" },
                    "catalog": { "type": "string", "description": "Catalog or opus hint (e.g. BWV 1007, Op. 67, K. 466)." },
                    "year": { "type": "string" },
                    "format": { "type": "string", "description": "Audio format filter (e.g. FLAC, 24b/96k)." },
                    "source": { "type": "string", "enum": ["all", "local", "remote"], "description": "Catalog source scope: 'all' (default, deduplicates remote mirrors of local albums), 'local', or 'remote'." },
                    "include_remote": { "type": "boolean" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100 }
                }
            }
        },
        {
            "name": "search_tracks",
            "description": "Search individual tracks/movements in Aria's library by query, composer, work/title, catalog number, performers, album, format, or duration range.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "composer": { "type": "string" },
                    "title": { "type": "string" },
                    "album": { "type": "string" },
                    "conductor": { "type": "string" },
                    "ensemble": { "type": "string" },
                    "soloist": { "type": "string" },
                    "catalog": { "type": "string" },
                    "format": { "type": "string" },
                    "min_duration_secs": { "type": "integer", "minimum": 0 },
                    "max_duration_secs": { "type": "integer", "minimum": 1 },
                    "source": { "type": "string", "enum": ["all", "local", "remote"], "description": "Catalog source scope: 'all' (default, deduplicates remote mirrors of local albums), 'local', or 'remote'." },
                    "include_remote": { "type": "boolean" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200 }
                }
            }
        },
        {
            "name": "get_album_details",
            "description": "Return full classical metadata and ordered tracklist for a specific album by album_id, short_id (e.g. A1), or title substring.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "album_id": { "type": "string" },
                    "short_id": { "type": "string" },
                    "title": { "type": "string" }
                }
            }
        },
        {
            "name": "list_composers",
            "description": "List composers in Aria's library sorted by track count, with optional substring filter.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "filter": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 500 }
                }
            }
        },
        {
            "name": "list_playlists",
            "description": "List all saved Aria playlists with track counts and total durations.",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        },
        {
            "name": "get_playlist_tracks",
            "description": "Get the ordered tracklist of an Aria playlist by playlist_id or name.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "playlist_id": { "type": "string" },
                    "name": { "type": "string" }
                }
            }
        },
        {
            "name": "generate_playlist_m3u8",
            "description": "Build a read-only #EXTM3U playlist string from validated Aria track IDs (or T# short IDs) so the user can import it into Aria.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "track_ids": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Ordered list of trackId values or T# short IDs from search_tracks/get_album_details."
                    }
                },
                "required": ["track_ids"]
            }
        }
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use aria_domain::{LibrarySnapshot, PlaylistSnapshot};
    use aria_storage::AppDatabase;
    use std::time::UNIX_EPOCH;

    fn create_temp_db_with_sample_library() -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "aria-mcp-test-{}-{}.sqlite3",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let db = AppDatabase::at(&path).expect("init test db");

        // Store a dummy secret to prove aria-mcp never leaks or exposes it
        db.save_ai_notes_api_key(Some("SUPER_SECRET_KEY_12345"))
            .expect("save secret");

        let mut mapped1 = BTreeMap::new();
        mapped1.insert("album".into(), vec!["Beethoven: Symphonies 5 & 7".into()]);
        mapped1.insert("composer".into(), vec!["Ludwig van Beethoven".into()]);
        mapped1.insert("conductor".into(), vec!["Carlos Kleiber".into()]);
        mapped1.insert("ensemble".into(), vec!["Vienna Philharmonic".into()]);
        mapped1.insert("catalog".into(), vec!["Op. 67".into()]);
        mapped1.insert("title".into(), vec!["Symphony No. 5: I. Allegro con brio".into()]);
        mapped1.insert("track_number".into(), vec!["1".into()]);
        mapped1.insert("year".into(), vec!["1975".into()]);

        let mut mapped2 = BTreeMap::new();
        mapped2.insert("album".into(), vec!["Bach: Cello Suites".into()]);
        mapped2.insert("composer".into(), vec!["Johann Sebastian Bach".into()]);
        mapped2.insert("soloist".into(), vec!["Mstislav Rostropovich".into()]);
        mapped2.insert("catalog".into(), vec!["BWV 1007".into()]);
        mapped2.insert("title".into(), vec!["Suite No. 1 in G major: Prelude".into()]);
        mapped2.insert("track_number".into(), vec!["1".into()]);

        let tracks = vec![
            ScannedTrack {
                id: "/music/beethoven/01.flac".into(),
                path: "/music/beethoven/01.flac".into(),
                file_name: "01.flac".into(),
                album_art_path: None,
                file_size_bytes: Some(1024),
                modified_unix_secs: None,
                audio: AudioPropertiesSnapshot {
                    format: "FLAC".into(),
                    duration_ms: 442_000,
                    sample_rate: Some(96000),
                    bit_depth: Some(24),
                    channels: Some(2),
                },
                raw_tags: BTreeMap::new(),
                mapped_fields: mapped1,
            },
            ScannedTrack {
                id: "/music/bach/01.flac".into(),
                path: "/music/bach/01.flac".into(),
                file_name: "01.flac".into(),
                album_art_path: None,
                file_size_bytes: Some(1024),
                modified_unix_secs: None,
                audio: AudioPropertiesSnapshot {
                    format: "FLAC".into(),
                    duration_ms: 155_000,
                    sample_rate: Some(44100),
                    bit_depth: Some(16),
                    channels: Some(2),
                },
                raw_tags: BTreeMap::new(),
                mapped_fields: mapped2,
            },
        ];

        let snapshot = LibrarySnapshot {
            indexed_files: 2,
            last_scan_at: Some("2026-12-26T00:00:00Z".into()),
            tracks,
            ..Default::default()
        };
        db.save_library_snapshot(&snapshot).expect("save library");

        let playlists = PlaylistSnapshot {
            playlists: vec![Playlist {
                id: "favorites".into(),
                name: "Favorites".into(),
                collage_seed: 0,
                track_ids: vec!["/music/beethoven/01.flac".into()],
                created_at: None,
            }],
        };
        db.save_playlist_snapshot(&playlists)
            .expect("save playlists");

        path
    }

    #[test]
    fn mcp_handshake_tools_and_resources_work_readonly() {
        let db_path = create_temp_db_with_sample_library();
        let server = AriaMcpServer::new(db_path.clone());

        // 1. Initialize
        let init_resp = server
            .handle_message(
                r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}"#,
            )
            .expect("init response");
        assert_eq!(init_resp["result"]["serverInfo"]["name"], "aria-mcp");

        // 2. Notification produces no output
        assert!(server
            .handle_message(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
            .is_none());

        // 3. List tools
        let tools_resp = server
            .handle_message(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#)
            .expect("tools list");
        let tools = tools_resp["result"]["tools"].as_array().expect("tools array");
        assert_eq!(tools.len(), 8);

        // 4. library_stats
        let stats_resp = server
            .handle_message(
                r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"library_stats","arguments":{}}}"#,
            )
            .expect("stats");
        let stats_text = stats_resp["result"]["content"][0]["text"]
            .as_str()
            .expect("stats text");
        assert!(stats_text.contains("\"albumCount\": 2"));
        assert!(!stats_text.contains("SUPER_SECRET_KEY_12345"));

        // 5. search_albums by conductor
        let search_resp = server
            .handle_message(
                r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"search_albums","arguments":{"conductor":"Kleiber"}}}"#,
            )
            .expect("search albums");
        let search_text = search_resp["result"]["content"][0]["text"]
            .as_str()
            .expect("search text");
        assert!(search_text.contains("Beethoven: Symphonies 5 & 7"));
        assert!(!search_text.contains("Cello Suites"));

        // 6. generate_playlist_m3u8 using surrogate short ID
        let m3u_resp = server
            .handle_message(
                r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"generate_playlist_m3u8","arguments":{"track_ids":["T1","T999"]}}}"#,
            )
            .expect("m3u8");
        let m3u_text = m3u_resp["result"]["content"][0]["text"]
            .as_str()
            .expect("m3u text");
        assert!(m3u_text.contains("#EXTM3U"));
        assert!(m3u_text.contains("\"resolvedCount\": 1"));
        assert!(m3u_text.contains("T999"));

        // 7. resources/read
        let res_resp = server
            .handle_message(
                r#"{"jsonrpc":"2.0","id":6,"method":"resources/read","params":{"uri":"aria://library/catalog.md"}}"#,
            )
            .expect("resource read");
        let md = res_resp["result"]["contents"][0]["text"]
            .as_str()
            .expect("md text");
        assert!(md.contains("Carlos Kleiber"));
        assert!(!md.contains("SUPER_SECRET_KEY_12345"));

        let _ = std::fs::remove_file(&db_path);
        let _ = std::fs::remove_file(db_path.with_extension("sqlite3-wal"));
        let _ = std::fs::remove_file(db_path.with_extension("sqlite3-shm"));
    }
}
