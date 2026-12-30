use std::{collections::HashMap, fs, path::{Path, PathBuf}};

use aria_domain::{
    canonical_field_mapping_format, default_catalog_rules, default_field_mappings,
    AudioPropertiesSnapshot, CatalogRule, ContextNotesResponse, LibraryFieldMapping, LibraryRoot,
    LibraryRootMode, LibrarySnapshot, LibraryTracksDelta, PlaybackSessionSnapshot,
    PlaylistSnapshot, RemoteBackendType, RemoteSyncedItem, RemoteTarget, ScannedTrack,
    SettingsSnapshot, TagInventoryEntry,
};
use rusqlite::{params, Connection, OpenFlags};
use serde::de::DeserializeOwned;
use thiserror::Error;

const SETTINGS_KEY: &str = "settings";
const PLAYBACK_STATE_KEY: &str = "playback_session";
const PLAYLISTS_KEY: &str = "playlists";
const AI_NOTES_API_KEY: &str = "ai_notes_api_key";
const SNAPSHOT_ID: i64 = 1;

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("failed to create Aria storage directory")]
    MissingStorageDir,
    #[error("secret encryption error: {0}")]
    Encryption(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Sql(#[from] rusqlite::Error),
    #[error(transparent)]
    Serde(#[from] serde_json::Error),
}

#[derive(Debug, Clone, Default)]
pub struct PersistedState {
    pub library: LibrarySnapshot,
    pub playback: PlaybackSessionSnapshot,
    pub playlists: PlaylistSnapshot,
    pub settings: SettingsSnapshot,
}

#[derive(Debug, Clone)]
pub struct AppDatabase {
    path: PathBuf,
}

impl AppDatabase {
    pub fn default_path() -> Result<PathBuf, StorageError> {
        #[cfg(target_os = "android")]
        let base_dir = aria_domain::android_files_dir();

        #[cfg(not(target_os = "android"))]
        let base_dir = dirs::data_local_dir()
            .or_else(|| std::env::current_dir().ok().map(|dir| dir.join(".cache")))
            .ok_or(StorageError::MissingStorageDir)?;

        Ok(base_dir.join("Aria").join("aria.sqlite3"))
    }

    pub fn new_default() -> Result<Self, StorageError> {
        Self::at(Self::default_path()?)
    }

    /// Strictly read-only loader for `scanned_tracks` (never creates/migrates/writes the database).
    pub fn load_scanned_tracks_readonly(path: &Path) -> Result<Vec<ScannedTrack>, StorageError> {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(path, flags)?;
        let _ = conn.execute_batch("pragma query_only = on; pragma busy_timeout = 3000;");
        let mut stmt = conn.prepare(
            "select id, path, file_name, album_art_path, audio_json, raw_tags_json, mapped_fields_json
             from scanned_tracks
             order by path asc",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
            ))
        })?;
        let mut tracks = Vec::new();
        for row_res in rows {
            let (id, path, file_name, album_art_path, audio_json, raw_tags_json, mapped_fields_json) =
                row_res?;
            let audio: AudioPropertiesSnapshot =
                serde_json::from_str(&audio_json).unwrap_or_default();
            let raw_tags = serde_json::from_str(&raw_tags_json).unwrap_or_default();
            let mapped_fields = serde_json::from_str(&mapped_fields_json).unwrap_or_default();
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
        Ok(tracks)
    }

    pub fn at(path: impl Into<PathBuf>) -> Result<Self, StorageError> {
        let path = path.into();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }

        let database = Self { path };
        database.migrate()?;
        Ok(database)
    }

    pub fn load_state(&self) -> Result<PersistedState, StorageError> {
        let connection = self.connect()?;
        let settings = self.load_settings(&connection)?;
        let playback = self.load_playback_session(&connection)?;
        let playlists = self.load_playlist_snapshot(&connection)?;
        let library = self.load_library_snapshot(&connection)?;
        Ok(PersistedState {
            library,
            playback,
            playlists,
            settings,
        })
    }

    pub fn save_settings_snapshot(&self, snapshot: &SettingsSnapshot) -> Result<(), StorageError> {
        let connection = self.connect()?;
        let json = serde_json::to_string(snapshot)?;
        connection.execute(
            "insert into app_settings (setting_key, value_json)
             values (?1, ?2)
             on conflict(setting_key) do update set value_json = excluded.value_json",
            params![SETTINGS_KEY, json],
        )?;
        Ok(())
    }

    pub fn save_playback_session(
        &self,
        snapshot: &PlaybackSessionSnapshot,
    ) -> Result<(), StorageError> {
        let connection = self.connect()?;
        let json = serde_json::to_string(snapshot)?;
        connection.execute(
            "insert into app_settings (setting_key, value_json)
             values (?1, ?2)
             on conflict(setting_key) do update set value_json = excluded.value_json",
            params![PLAYBACK_STATE_KEY, json],
        )?;
        Ok(())
    }

    pub fn save_playlist_snapshot(&self, snapshot: &PlaylistSnapshot) -> Result<(), StorageError> {
        let connection = self.connect()?;
        let json = serde_json::to_string(snapshot)?;
        connection.execute(
            "insert into app_settings (setting_key, value_json)
             values (?1, ?2)
             on conflict(setting_key) do update set value_json = excluded.value_json",
            params![PLAYLISTS_KEY, json],
        )?;
        Ok(())
    }

    pub fn save_library_snapshot(&self, snapshot: &LibrarySnapshot) -> Result<(), StorageError> {
        let mut connection = self.connect()?;
        let tx = connection.transaction()?;

        tx.execute(
            "insert into library_state (snapshot_id, indexed_files, last_scan_at)
             values (?1, ?2, ?3)
             on conflict(snapshot_id) do update
             set indexed_files = excluded.indexed_files,
                 last_scan_at = excluded.last_scan_at",
            params![
                SNAPSHOT_ID,
                i64::try_from(snapshot.indexed_files).unwrap_or(i64::MAX),
                snapshot.last_scan_at.as_deref()
            ],
        )?;

        tx.execute("delete from library_roots", [])?;
        {
            let mut statement = tx.prepare(
                "insert into library_roots (path, position, label, mode, export_index, index_updated_at)
                 values (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            for (index, root) in snapshot.roots.iter().enumerate() {
                statement.execute(params![
                    root.path,
                    i64::try_from(index).unwrap_or(i64::MAX),
                    root.label,
                    root.mode.as_db_str(),
                    if root.export_index { 1 } else { 0 },
                    root.index_updated_at.as_deref()
                ])?;
            }
        }

        tx.execute("delete from field_mappings", [])?;
        {
            let mut statement = tx.prepare(
                "insert into field_mappings (position, format, field_key, label, tag_priorities_json)
                 values (?1, ?2, ?3, ?4, ?5)",
            )?;
            for (index, mapping) in snapshot.field_mappings.iter().enumerate() {
                statement.execute(params![
                    i64::try_from(index).unwrap_or(i64::MAX),
                    mapping.format,
                    mapping.key,
                    mapping.label,
                    serde_json::to_string(&mapping.tag_priorities)?,
                ])?;
            }
        }

        tx.execute("delete from catalog_rules", [])?;
        {
            let mut statement = tx.prepare(
                "insert into catalog_rules (
                   position, label, pattern, composers_json, source_tags_json, enabled
                 ) values (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            for (index, rule) in snapshot.catalog_rules.iter().enumerate() {
                statement.execute(params![
                    i64::try_from(index).unwrap_or(i64::MAX),
                    rule.label,
                    legacy_catalog_pattern(&rule.label),
                    serde_json::to_string(&rule.composers)?,
                    catalog_source_tags_json(),
                    if rule.enabled { 1 } else { 0 }
                ])?;
            }
        }

        tx.execute("delete from tag_inventory", [])?;
        {
            let mut statement = tx.prepare(
                "insert into tag_inventory (tag, occurrences, example_values_json)
                 values (?1, ?2, ?3)",
            )?;
            for entry in &snapshot.tag_inventory {
                statement.execute(params![
                    entry.tag,
                    i64::try_from(entry.occurrences).unwrap_or(i64::MAX),
                    serde_json::to_string(&entry.example_values)?
                ])?;
            }
        }

        tx.execute("delete from scanned_tracks", [])?;
        {
            let mut statement = tx.prepare(
                "insert or replace into scanned_tracks (
                   id, path, file_name, album_art_path, file_size_bytes, modified_unix_secs, audio_json, raw_tags_json, mapped_fields_json
                 ) values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            )?;
            for track in &snapshot.tracks {
                statement.execute(params![
                    track.id,
                    track.path,
                    track.file_name,
                    track.album_art_path.as_deref(),
                    track
                        .file_size_bytes
                        .map(|size| i64::try_from(size).unwrap_or(i64::MAX)),
                    track.modified_unix_secs,
                    serde_json::to_string(&track.audio)?,
                    serde_json::to_string(&track.raw_tags)?,
                    serde_json::to_string(&track.mapped_fields)?
                ])?;
            }
        }

        tx.commit()?;
        Ok(())
    }

    /// Incrementally upserts only the updated tracks and refreshes `tag_inventory`
    /// inside a single transaction, avoiding a full-table delete/re-insert on
    /// targeted album rescans.
    pub fn save_library_tracks_delta(
        &self,
        delta: &LibraryTracksDelta,
    ) -> Result<(), StorageError> {
        if delta.tracks.is_empty() {
            return Ok(());
        }

        let mut connection = self.connect()?;
        let tx = connection.transaction()?;

        {
            let mut statement = tx.prepare(
                "insert or replace into scanned_tracks (
                   id, path, file_name, album_art_path, file_size_bytes, modified_unix_secs, audio_json, raw_tags_json, mapped_fields_json
                 ) values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            )?;
            for track in &delta.tracks {
                statement.execute(params![
                    track.id,
                    track.path,
                    track.file_name,
                    track.album_art_path.as_deref(),
                    track
                        .file_size_bytes
                        .map(|size| i64::try_from(size).unwrap_or(i64::MAX)),
                    track.modified_unix_secs,
                    serde_json::to_string(&track.audio)?,
                    serde_json::to_string(&track.raw_tags)?,
                    serde_json::to_string(&track.mapped_fields)?
                ])?;
            }
        }

        tx.execute("delete from tag_inventory", [])?;
        {
            let mut statement = tx.prepare(
                "insert into tag_inventory (tag, occurrences, example_values_json)
                 values (?1, ?2, ?3)",
            )?;
            for entry in &delta.tag_inventory {
                statement.execute(params![
                    entry.tag,
                    i64::try_from(entry.occurrences).unwrap_or(i64::MAX),
                    serde_json::to_string(&entry.example_values)?
                ])?;
            }
        }

        tx.commit()?;
        Ok(())
    }

    fn migrate(&self) -> Result<(), StorageError> {
        let connection = self.connect()?;
        // Enable WAL mode once at initialization so concurrent readers (e.g. context cache
        // lookups, prefetch) do not contend with background playback/library writers.
        let _ = connection.execute_batch("pragma journal_mode = wal;");
        connection.execute_batch(include_str!("../migrations/0001_initial.sql"))?;
        connection.execute_batch(include_str!("../migrations/0002_remote_storage.sql"))?;
        connection.execute_batch(include_str!("../migrations/0003_context_cache.sql"))?;
        self.ensure_field_mapping_format_column(&connection)?;
        self.ensure_library_roots_portable_index_columns(&connection)?;
        self.ensure_scanned_tracks_stat_columns(&connection)?;
        self.ensure_mp4_fourcc_rescan_scheduled(&connection)?;
        Ok(())
    }

    /// One-time migration: previous versions of Aria did not extract non-mapped MP4 FourCC
    /// text atoms (such as `©con` conductor written by Mp3tag). Invalidate cached file mtime
    /// on already-scanned local `.m4a`/`.mp4` tracks once so the next incremental scan
    /// re-reads only MP4 files without requiring a full library rescan.
    fn ensure_mp4_fourcc_rescan_scheduled(
        &self,
        connection: &Connection,
    ) -> Result<(), StorageError> {
        const MIGRATION_KEY: &str = "migration_mp4_fourcc_rescan_v1";
        let already_applied: i64 = connection.query_row(
            "select count(*) from app_settings where setting_key = ?1",
            params![MIGRATION_KEY],
            |row| row.get(0),
        )?;
        if already_applied > 0 {
            return Ok(());
        }

        connection.execute(
            "update scanned_tracks
                set file_size_bytes = coalesce(file_size_bytes, 0),
                    modified_unix_secs = 0
              where path not like 'remote://%'
                and (lower(path) like '%.m4a' or lower(path) like '%.mp4')",
            [],
        )?;
        connection.execute(
            "insert or replace into app_settings (setting_key, value_json) values (?1, 'true')",
            params![MIGRATION_KEY],
        )?;
        Ok(())
    }

    fn ensure_scanned_tracks_stat_columns(
        &self,
        connection: &Connection,
    ) -> Result<(), StorageError> {
        let has_file_size: i64 = connection.query_row(
            "select count(*) from pragma_table_info('scanned_tracks') where name = 'file_size_bytes'",
            [],
            |row| row.get(0),
        )?;
        if has_file_size == 0 {
            connection.execute(
                "alter table scanned_tracks add column file_size_bytes integer",
                [],
            )?;
        }

        let has_modified: i64 = connection.query_row(
            "select count(*) from pragma_table_info('scanned_tracks') where name = 'modified_unix_secs'",
            [],
            |row| row.get(0),
        )?;
        if has_modified == 0 {
            connection.execute(
                "alter table scanned_tracks add column modified_unix_secs integer",
                [],
            )?;
        }

        Ok(())
    }

    fn ensure_library_roots_portable_index_columns(
        &self,
        connection: &Connection,
    ) -> Result<(), StorageError> {
        let has_mode: i64 = connection.query_row(
            "select count(*) from pragma_table_info('library_roots') where name = 'mode'",
            [],
            |row| row.get(0),
        )?;
        if has_mode == 0 {
            connection.execute(
                "alter table library_roots add column mode text not null default 'localScan'",
                [],
            )?;
        }

        let has_export_index: i64 = connection.query_row(
            "select count(*) from pragma_table_info('library_roots') where name = 'export_index'",
            [],
            |row| row.get(0),
        )?;
        if has_export_index == 0 {
            connection.execute(
                "alter table library_roots add column export_index integer not null default 1",
                [],
            )?;
        }

        let has_index_updated_at: i64 = connection.query_row(
            "select count(*) from pragma_table_info('library_roots') where name = 'index_updated_at'",
            [],
            |row| row.get(0),
        )?;
        if has_index_updated_at == 0 {
            connection.execute(
                "alter table library_roots add column index_updated_at text",
                [],
            )?;
        }

        Ok(())
    }

    fn ensure_field_mapping_format_column(
        &self,
        connection: &Connection,
    ) -> Result<(), StorageError> {
        let has_format_column: i64 = connection.query_row(
            "select count(*) from pragma_table_info('field_mappings') where name = 'format'",
            [],
            |row| row.get(0),
        )?;

        if has_format_column == 0 {
            connection.execute(
                "alter table field_mappings add column format text not null default 'DEFAULT'",
                [],
            )?;
        }

        Ok(())
    }

    fn connect(&self) -> Result<Connection, StorageError> {
        let connection = Connection::open(&self.path)?;
        connection.busy_timeout(std::time::Duration::from_secs(5))?;
        connection.execute_batch("pragma foreign_keys = on; pragma synchronous = normal;")?;
        Ok(connection)
    }

    fn load_settings(&self, connection: &Connection) -> Result<SettingsSnapshot, StorageError> {
        load_setting_json(connection, SETTINGS_KEY)
    }

    fn load_playback_session(
        &self,
        connection: &Connection,
    ) -> Result<PlaybackSessionSnapshot, StorageError> {
        load_setting_json(connection, PLAYBACK_STATE_KEY)
    }

    fn load_playlist_snapshot(
        &self,
        connection: &Connection,
    ) -> Result<PlaylistSnapshot, StorageError> {
        load_setting_json(connection, PLAYLISTS_KEY)
    }

    fn load_library_snapshot(
        &self,
        connection: &Connection,
    ) -> Result<LibrarySnapshot, StorageError> {
        let mut snapshot = LibrarySnapshot::default();

        {
            let mut statement = connection.prepare(
                "select indexed_files, last_scan_at from library_state where snapshot_id = ?1",
            )?;
            let mut rows = statement.query(params![SNAPSHOT_ID])?;
            if let Some(row) = rows.next()? {
                snapshot.indexed_files = row.get::<_, i64>(0)?.max(0) as u64;
                snapshot.last_scan_at = row.get(1)?;
            }
        }

        snapshot.roots = self.load_library_roots(connection)?;
        snapshot.field_mappings = upgrade_loaded_field_mappings(self.load_field_mappings(connection)?);
        let catalog_rules = self.load_catalog_rules(connection)?;
        if !catalog_rules.is_empty() {
            snapshot.catalog_rules = catalog_rules;
        }
        snapshot.tag_inventory = self.load_tag_inventory(connection)?;
        snapshot.tracks = self.load_scanned_tracks(connection)?;
        snapshot.is_scanning = false;

        if snapshot.field_mappings.is_empty() {
            snapshot.field_mappings = default_field_mappings();
        }

        if snapshot.catalog_rules.is_empty() {
            snapshot.catalog_rules = default_catalog_rules();
        }

        Ok(snapshot)
    }

    fn load_library_roots(
        &self,
        connection: &Connection,
    ) -> Result<Vec<LibraryRoot>, StorageError> {
        let mut statement = connection.prepare(
            "select path, label, mode, export_index, index_updated_at
             from library_roots
             order by position asc, path asc",
        )?;
        let rows = statement.query_map([], |row| {
            let mode_str: String = row.get(2)?;
            let export_index: i64 = row.get(3)?;
            Ok(LibraryRoot {
                path: row.get(0)?,
                label: row.get(1)?,
                mode: LibraryRootMode::from_db_str(&mode_str),
                export_index: export_index != 0,
                index_updated_at: row.get(4)?,
            })
        })?;

        rows.collect::<Result<Vec<_>, _>>()
            .map_err(StorageError::from)
    }

    fn load_field_mappings(
        &self,
        connection: &Connection,
    ) -> Result<Vec<LibraryFieldMapping>, StorageError> {
        let mut statement = connection.prepare(
            "select format, field_key, label, tag_priorities_json
             from field_mappings
             order by position asc",
        )?;
        let rows = statement.query_map([], |row| {
            let format: String = row.get(0)?;
            let tag_priorities_json: String = row.get(3)?;
            let tag_priorities = serde_json::from_str(&tag_priorities_json).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    3,
                    rusqlite::types::Type::Text,
                    Box::new(error),
                )
            })?;

            Ok(LibraryFieldMapping {
                format: canonical_field_mapping_format(&format),
                key: row.get(1)?,
                label: row.get(2)?,
                tag_priorities,
            })
        })?;

        rows.collect::<Result<Vec<_>, _>>()
            .map_err(StorageError::from)
    }

    fn load_catalog_rules(&self, connection: &Connection) -> Result<Vec<CatalogRule>, StorageError> {
        let mut statement = connection.prepare(
            "select label, composers_json, enabled
             from catalog_rules
             order by position asc",
        )?;
        let rows = statement.query_map([], |row| {
            let composers_json: String = row.get(1)?;
            let composers = serde_json::from_str(&composers_json).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    1,
                    rusqlite::types::Type::Text,
                    Box::new(error),
                )
            })?;

            Ok(CatalogRule {
                label: row.get(0)?,
                composers,
                enabled: row.get::<_, i64>(2)? != 0,
            })
        })?;

        rows.collect::<Result<Vec<_>, _>>()
            .map_err(StorageError::from)
    }

    fn load_tag_inventory(
        &self,
        connection: &Connection,
    ) -> Result<Vec<TagInventoryEntry>, StorageError> {
        let mut statement = connection.prepare(
            "select tag, occurrences, example_values_json
             from tag_inventory
             order by occurrences desc, tag asc",
        )?;
        let rows = statement.query_map([], |row| {
            let example_values_json: String = row.get(2)?;
            let example_values = serde_json::from_str(&example_values_json).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    2,
                    rusqlite::types::Type::Text,
                    Box::new(error),
                )
            })?;

            Ok(TagInventoryEntry {
                tag: row.get(0)?,
                occurrences: row.get::<_, i64>(1)?.max(0) as u64,
                example_values,
            })
        })?;

        rows.collect::<Result<Vec<_>, _>>()
            .map_err(StorageError::from)
    }

    fn load_scanned_tracks(
        &self,
        connection: &Connection,
    ) -> Result<Vec<ScannedTrack>, StorageError> {
        let mut statement = connection.prepare(
            "select id, path, file_name, album_art_path, file_size_bytes, modified_unix_secs, audio_json, raw_tags_json, mapped_fields_json
             from scanned_tracks
             order by path asc",
        )?;
        let rows = statement.query_map([], |row| {
            let file_size_bytes: Option<i64> = row.get(4)?;
            let modified_unix_secs: Option<i64> = row.get(5)?;
            let audio_json: String = row.get(6)?;
            let raw_tags_json: String = row.get(7)?;
            let mapped_fields_json: String = row.get(8)?;

            Ok(ScannedTrack {
                id: row.get(0)?,
                path: row.get(1)?,
                file_name: row.get(2)?,
                album_art_path: row.get(3)?,
                file_size_bytes: file_size_bytes.and_then(|v| u64::try_from(v).ok()),
                modified_unix_secs,
                audio: from_json_column(6, &audio_json)?,
                raw_tags: from_json_column(7, &raw_tags_json)?,
                mapped_fields: from_json_column(8, &mapped_fields_json)?,
            })
        })?;

        rows.collect::<Result<Vec<_>, _>>()
            .map_err(StorageError::from)
    }

    pub fn save_remote_target(&self, target: &RemoteTarget) -> Result<(), StorageError> {
        let connection = self.connect()?;
        let backend_type_str = match target.backend_type {
            RemoteBackendType::GoogleDrive => "google_drive",
            RemoteBackendType::Filesystem => "filesystem",
            RemoteBackendType::WebDav => "webdav",
            RemoteBackendType::Smb => "smb",
        };
        connection.execute(
            "insert into remote_targets (id, name, backend_type, storage_limit_bytes, is_enabled, config_json)
             values (?1, ?2, ?3, ?4, ?5, ?6)
             on conflict(id) do update set
                name = excluded.name,
                backend_type = excluded.backend_type,
                storage_limit_bytes = excluded.storage_limit_bytes,
                is_enabled = excluded.is_enabled,
                config_json = excluded.config_json",
            params![
                target.id,
                target.name,
                backend_type_str,
                target.storage_limit_bytes.map(|v| v as i64),
                if target.is_enabled { 1 } else { 0 },
                target.config_json,
            ],
        )?;
        Ok(())
    }

    pub fn load_remote_targets(&self) -> Result<Vec<RemoteTarget>, StorageError> {
        let connection = self.connect()?;
        let mut statement = connection.prepare(
            "select id, name, backend_type, storage_limit_bytes, is_enabled, config_json
             from remote_targets
             order by name asc",
        )?;
        let rows = statement.query_map([], |row| {
            let backend_type_str: String = row.get(2)?;
            let backend_type = match backend_type_str.as_str() {
                "google_drive" => RemoteBackendType::GoogleDrive,
                "webdav" => RemoteBackendType::WebDav,
                "smb" => RemoteBackendType::Smb,
                _ => RemoteBackendType::Filesystem,
            };
            let storage_limit: Option<i64> = row.get(3)?;
            let is_enabled: i64 = row.get(4)?;
            let config_json: String = row.get(5)?;

            Ok(RemoteTarget {
                id: row.get(0)?,
                name: row.get(1)?,
                backend_type,
                storage_limit_bytes: storage_limit.map(|v| v as u64),
                is_enabled: is_enabled != 0,
                config_json,
            })
        })?;

        rows.collect::<Result<Vec<_>, _>>().map_err(StorageError::from)
    }

    pub fn delete_remote_target(&self, id: &str) -> Result<(), StorageError> {
        let mut connection = self.connect()?;
        let tx = connection.transaction()?;
        tx.execute("delete from remote_targets where id = ?1", params![id])?;
        tx.execute("delete from remote_synced_items where remote_target_id = ?1", params![id])?;
        let sync_key = format!("remote_target_last_sync:{id}");
        tx.execute("delete from app_settings where setting_key = ?1", params![sync_key])?;
        tx.commit()?;
        Ok(())
    }

    pub fn clear_remote_synced_items_for_target(&self, id: &str) -> Result<(), StorageError> {
        let mut connection = self.connect()?;
        let tx = connection.transaction()?;
        tx.execute("delete from remote_synced_items where remote_target_id = ?1", params![id])?;
        let sync_key = format!("remote_target_last_sync:{id}");
        tx.execute("delete from app_settings where setting_key = ?1", params![sync_key])?;
        tx.commit()?;
        Ok(())
    }

    pub fn prune_remote_synced_items_not_in_folders(
        &self,
        target_id: &str,
        valid_folders: &std::collections::HashSet<String>,
    ) -> Result<(), StorageError> {
        let mut connection = self.connect()?;
        let tx = connection.transaction()?;
        let mut stmt = tx.prepare("select item_id, remote_path, item_type from remote_synced_items where remote_target_id = ?1")?;
        let mut rows = stmt.query(params![target_id])?;
        let mut ids_to_delete = Vec::new();
        while let Some(row) = rows.next()? {
            let item_id: String = row.get(0)?;
            let remote_path: String = row.get(1)?;
            let item_type: String = row.get(2)?;
            if item_type == "playlist" || remote_path.starts_with("playlists/") {
                continue;
            }
            let folder = if item_type == "album" {
                remote_path.as_str()
            } else if let Some((f, _)) = remote_path.rsplit_once('/') {
                f
            } else {
                remote_path.as_str()
            };
            if !valid_folders.contains(folder) {
                ids_to_delete.push(item_id);
            }
        }
        drop(rows);
        drop(stmt);

        for id in ids_to_delete {
            tx.execute(
                "delete from remote_synced_items where remote_target_id = ?1 and item_id = ?2",
                params![target_id, id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn get_remote_target_last_sync(&self, target_id: &str) -> Result<Option<String>, StorageError> {
        let connection = self.connect()?;
        let sync_key = format!("remote_target_last_sync:{target_id}");
        let mut statement = connection.prepare("select value_json from app_settings where setting_key = ?1 limit 1")?;
        let mut rows = statement.query(params![sync_key])?;
        if let Some(row) = rows.next()? {
            let val: String = row.get(0)?;
            Ok(Some(val))
        } else {
            Ok(None)
        }
    }

    pub fn save_remote_target_last_sync(&self, target_id: &str, last_sync_index_time: &str) -> Result<(), StorageError> {
        let connection = self.connect()?;
        let sync_key = format!("remote_target_last_sync:{target_id}");
        connection.execute(
            "insert into app_settings (setting_key, value_json)
             values (?1, ?2)
             on conflict(setting_key) do update set value_json = excluded.value_json",
            params![sync_key, last_sync_index_time],
        )?;
        Ok(())
    }

    pub fn save_remote_synced_item(&self, item: &RemoteSyncedItem) -> Result<(), StorageError> {
        self.save_remote_synced_items_batch(std::slice::from_ref(item))
    }

    pub fn save_remote_synced_items_batch(&self, items: &[RemoteSyncedItem]) -> Result<(), StorageError> {
        if items.is_empty() {
            return Ok(());
        }

        let mut connection = self.connect()?;
        let tx = connection.transaction()?;
        {
            let mut statement = tx.prepare(
                "insert into remote_synced_items (item_id, remote_target_id, item_type, remote_path, remote_file_id, size_bytes, checksum, sync_status, last_synced_at)
                 values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 on conflict(item_id, remote_target_id) do update set
                    item_type = excluded.item_type,
                    remote_path = excluded.remote_path,
                    remote_file_id = excluded.remote_file_id,
                    size_bytes = excluded.size_bytes,
                    checksum = excluded.checksum,
                    sync_status = excluded.sync_status,
                    last_synced_at = excluded.last_synced_at",
            )?;

            for item in items {
                statement.execute(params![
                    item.item_id,
                    item.remote_target_id,
                    item.item_type,
                    item.remote_path,
                    item.remote_file_id,
                    item.size_bytes as i64,
                    item.checksum,
                    item.sync_status,
                    item.last_synced_at,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn load_synced_album_timestamps_for_target(&self, target_id: &str) -> Result<HashMap<String, String>, StorageError> {
        let connection = self.connect()?;
        let mut statement = connection.prepare(
            "select item_id, last_synced_at from remote_synced_items where remote_target_id = ?1 and item_type = 'album'",
        )?;
        let rows = statement.query_map(params![target_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;

        let mut map = HashMap::new();
        for item in rows {
            let (album_id, last_synced_at) = item?;
            map.insert(album_id, last_synced_at);
        }
        Ok(map)
    }

    pub fn load_remote_synced_items_for_target(&self, target_id: &str) -> Result<Vec<RemoteSyncedItem>, StorageError> {
        let connection = self.connect()?;
        let mut statement = connection.prepare(
            "select item_id, remote_target_id, item_type, remote_path, remote_file_id, size_bytes, checksum, sync_status, last_synced_at
             from remote_synced_items
             where remote_target_id = ?1
             order by last_synced_at desc",
        )?;
        let rows = statement.query_map(params![target_id], |row| {
            let size_bytes: i64 = row.get(5)?;
            Ok(RemoteSyncedItem {
                item_id: row.get(0)?,
                remote_target_id: row.get(1)?,
                item_type: row.get(2)?,
                remote_path: row.get(3)?,
                remote_file_id: row.get(4)?,
                size_bytes: size_bytes as u64,
                checksum: row.get(6)?,
                sync_status: row.get(7)?,
                last_synced_at: row.get(8)?,
            })
        })?;

        rows.collect::<Result<Vec<_>, _>>().map_err(StorageError::from)
    }

    pub fn find_remote_synced_item(&self, item_id: &str) -> Result<Option<RemoteSyncedItem>, StorageError> {
        let connection = self.connect()?;
        let mut statement = connection.prepare(
            "select item_id, remote_target_id, item_type, remote_path, remote_file_id, size_bytes, checksum, sync_status, last_synced_at
             from remote_synced_items
             where item_id = ?1
             limit 1",
        )?;
        let mut rows = statement.query(params![item_id])?;
        if let Some(row) = rows.next()? {
            let size_bytes: i64 = row.get(5)?;
            Ok(Some(RemoteSyncedItem {
                item_id: row.get(0)?,
                remote_target_id: row.get(1)?,
                item_type: row.get(2)?,
                remote_path: row.get(3)?,
                remote_file_id: row.get(4)?,
                size_bytes: size_bytes as u64,
                checksum: row.get(6)?,
                sync_status: row.get(7)?,
                last_synced_at: row.get(8)?,
            }))
        } else {
            Ok(None)
        }
    }

    pub fn find_remote_synced_track_by_hints(
        &self,
        target_id: &str,
        file_name: &str,
        hints: &[&str],
    ) -> Result<Option<RemoteSyncedItem>, StorageError> {
        let connection = self.connect()?;
        let escaped_file_name = escape_like_literal(file_name);
        let pattern = format!("%/{escaped_file_name}");
        let mut statement = connection.prepare(
            "select item_id, remote_target_id, item_type, remote_path, remote_file_id, size_bytes, checksum, sync_status, last_synced_at
             from remote_synced_items
             where remote_target_id = ?1 and item_type = 'track' and sync_status = 'synced' and (remote_path like ?2 escape '\\' or remote_path = ?3)",
        )?;
        let mut rows = statement.query(params![target_id, pattern, file_name])?;
        let mut matches = Vec::new();
        while let Some(row) = rows.next()? {
            let size_bytes: i64 = row.get(5)?;
            matches.push(RemoteSyncedItem {
                item_id: row.get(0)?,
                remote_target_id: row.get(1)?,
                item_type: row.get(2)?,
                remote_path: row.get(3)?,
                remote_file_id: row.get(4)?,
                size_bytes: size_bytes as u64,
                checksum: row.get(6)?,
                sync_status: row.get(7)?,
                last_synced_at: row.get(8)?,
            });
        }

        if matches.is_empty() {
            return Ok(None);
        }
        if matches.len() == 1 {
            return Ok(matches.into_iter().next());
        }

        let tokenize = |s: &str| -> Vec<String> {
            s.split(|c: char| !c.is_alphanumeric())
                .filter(|w| !w.is_empty())
                .map(|w| w.to_lowercase())
                .collect()
        };

        let best = matches
            .into_iter()
            .max_by_key(|item| {
                let path_tokens = tokenize(&item.remote_path);
                let path_collapsed = path_tokens.join(" ");
                let mut score = 0usize;

                for hint in hints {
                    let hint_tokens = tokenize(hint);
                    if hint_tokens.is_empty() {
                        continue;
                    }
                    let hint_collapsed = hint_tokens.join(" ");

                    // 1. Full phrase match (ignoring whitespace and punctuation differences)
                    if path_collapsed.contains(&hint_collapsed) {
                        score += hint_collapsed.len() * 10;
                    } else {
                        // 2. Token overlap score
                        for token in &hint_tokens {
                            if token.len() >= 2 && path_tokens.contains(token) {
                                score += token.len() * 2;
                            }
                        }
                    }
                }
                (score, item.last_synced_at.clone())
            });

        Ok(best)
    }

    pub fn update_scanned_track_path(
        &self,
        track_id: &str,
        new_path: &str,
    ) -> Result<(), StorageError> {
        let connection = self.connect()?;
        connection.execute(
            "update scanned_tracks set path = ?1 where id = ?2",
            params![new_path, track_id],
        )?;
        Ok(())
    }

    pub fn delete_remote_synced_item(&self, item_id: &str, target_id: &str) -> Result<(), StorageError> {
        let connection = self.connect()?;
        connection.execute(
            "delete from remote_synced_items where item_id = ?1 and remote_target_id = ?2",
            params![item_id, target_id],
        )?;
        Ok(())
    }

    pub fn get_total_synced_bytes_for_target(&self, target_id: &str) -> Result<u64, StorageError> {
        let connection = self.connect()?;
        let total: Option<i64> = connection.query_row(
            "select sum(size_bytes) from remote_synced_items where remote_target_id = ?1 and item_type = 'track'",
            params![target_id],
            |row| row.get(0),
        )?;
        Ok(total.unwrap_or(0).max(0) as u64)
    }

    pub fn get_cached_context_note(
        &self,
        cache_key: &str,
    ) -> Result<Option<ContextNotesResponse>, StorageError> {
        let connection = self.connect()?;
        let mut statement = connection
            .prepare("select payload_json from context_notes_cache where cache_key = ?1")?;
        let mut rows = statement.query(params![cache_key])?;
        if let Some(row) = rows.next()? {
            let json: String = row.get(0)?;
            let mut note: ContextNotesResponse = serde_json::from_str(&json)?;
            note.from_cache = true;
            return Ok(Some(note));
        }
        Ok(None)
    }

    pub fn save_cached_context_note(
        &self,
        cache_key: &str,
        note: &ContextNotesResponse,
    ) -> Result<(), StorageError> {
        let connection = self.connect()?;
        let json = serde_json::to_string(note)?;
        connection.execute(
            "insert into context_notes_cache (cache_key, payload_json, updated_at)
             values (?1, ?2, ?3)
             on conflict(cache_key) do update
             set payload_json = excluded.payload_json,
                 updated_at = excluded.updated_at",
            params![cache_key, json, note.fetched_at],
        )?;
        Ok(())
    }

    pub fn count_cached_ai_context_notes(&self) -> Result<u64, StorageError> {
        let connection = self.connect()?;
        let count: i64 = connection.query_row(
            "select count(*) from context_notes_cache where cache_key like 'ai:%'",
            [],
            |row| row.get(0),
        )?;
        Ok(count.max(0) as u64)
    }

    pub fn clear_cached_ai_context_notes(&self) -> Result<u64, StorageError> {
        let connection = self.connect()?;
        let deleted = connection.execute(
            "delete from context_notes_cache where cache_key like 'ai:%'",
            [],
        )?;
        Ok(deleted as u64)
    }

    pub fn get_ai_notes_api_key(&self) -> Result<Option<String>, StorageError> {
        let connection = self.connect()?;
        let mut statement =
            connection.prepare("select value_json from app_settings where setting_key = ?1")?;
        let mut rows = statement.query(params![AI_NOTES_API_KEY])?;
        if let Some(row) = rows.next()? {
            let stored: String = row.get(0)?;
            let trimmed = stored.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            let plaintext = crate::secret_box::decrypt_secret(&self.path, trimmed)
                .map_err(StorageError::Encryption)?;
            let plaintext_trimmed = plaintext.trim();
            if plaintext_trimmed.is_empty() {
                return Ok(None);
            }
            // Transparently upgrade any legacy plaintext row to encrypted storage.
            if !crate::secret_box::is_encrypted_envelope(trimmed) {
                let _ = self.save_ai_notes_api_key(Some(plaintext_trimmed));
            }
            return Ok(Some(plaintext_trimmed.to_string()));
        }
        Ok(None)
    }

    pub fn save_ai_notes_api_key(&self, api_key: Option<&str>) -> Result<(), StorageError> {
        let connection = self.connect()?;
        match api_key.map(str::trim).filter(|s| !s.is_empty()) {
            Some(key) => {
                let encrypted = crate::secret_box::encrypt_secret(&self.path, key)
                    .map_err(StorageError::Encryption)?;
                connection.execute(
                    "insert into app_settings (setting_key, value_json)
                     values (?1, ?2)
                     on conflict(setting_key) do update set value_json = excluded.value_json",
                    params![AI_NOTES_API_KEY, encrypted],
                )?;
            }
            None => {
                connection.execute(
                    "delete from app_settings where setting_key = ?1",
                    rusqlite::params![AI_NOTES_API_KEY],
                )?;
            }
        }
        Ok(())
    }
}

fn from_json_column<T: DeserializeOwned>(
    column_index: usize,
    json: &str,
) -> Result<T, rusqlite::Error> {
    serde_json::from_str(json).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            column_index,
            rusqlite::types::Type::Text,
            Box::new(error),
        )
    })
}

fn load_setting_json<T>(connection: &Connection, key: &str) -> Result<T, StorageError>
where
    T: DeserializeOwned + Default,
{
    let mut statement =
        connection.prepare("select value_json from app_settings where setting_key = ?1 limit 1")?;
    let mut rows = statement.query(params![key])?;
    if let Some(row) = rows.next()? {
        let json: String = row.get(0)?;
        Ok(serde_json::from_str(&json)?)
    } else {
        Ok(T::default())
    }
}

fn catalog_source_tags_json() -> &'static str {
    r#"["TITLE","WORK","ALBUM"]"#
}

fn legacy_catalog_pattern(label: &str) -> String {
    let trimmed = label.trim();
    let prefix = if trimmed.eq_ignore_ascii_case("op") || trimmed.eq_ignore_ascii_case("opus") {
        String::from(r"(?:Op\.?|Opus)")
    } else {
        format!(r"{}\.?", legacy_regex_escape(trimmed.trim_end_matches('.')))
    };

    format!(
        r"(?i)\b{prefix}\s*(?:[IVXLCM]+\s*[:.]\s*)?\d+[A-Za-z]?(?:\s*[:.]\s*[A-Za-z0-9]+)?(?:\s*No\.?\s*\d+)?\b"
    )
}

fn legacy_regex_escape(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '\\' | '.' | '+' | '*' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '^' | '$'
            | '|' => {
                escaped.push('\\');
                escaped.push(character);
            }
            _ => escaped.push(character),
        }
    }

    escaped
}

fn upgrade_loaded_field_mappings(mappings: Vec<LibraryFieldMapping>) -> Vec<LibraryFieldMapping> {
    if mappings.is_empty() {
        return default_field_mappings();
    }

    if is_legacy_default_only_mapping_set(&mappings) {
        return default_field_mappings();
    }

    let current_defaults = default_mapping_lookup(default_field_mappings());
    let legacy_defaults = default_mapping_lookup(legacy_per_format_field_mappings());

    mappings
        .into_iter()
        .map(|mapping| {
            let format = canonical_field_mapping_format(&mapping.format);
            let key = (format.clone(), mapping.key.clone());

            match current_defaults.get(&key) {
                Some(current_default)
                    if legacy_defaults
                        .get(&key)
                        .is_some_and(|legacy| mapping.label == legacy.label
                            && mapping.tag_priorities == legacy.tag_priorities)
                        || is_historical_mp4_composer_default(&format, &mapping)
                        || is_historical_mp4_genre_default(&format, &mapping)
                        || is_historical_mp4_conductor_default(&format, &mapping)
                        || is_historical_ensemble_default(&format, &mapping)
                        || is_historical_mp4_soloist_default(&format, &mapping)
                        || is_historical_mp4_disc_or_track_default(&format, &mapping) =>
                {
                    current_default.clone()
                }
                _ => LibraryFieldMapping { format, ..mapping },
            }
        })
        .collect()
}

fn is_historical_mp4_composer_default(format: &str, mapping: &LibraryFieldMapping) -> bool {
    const PRE_WRT_MP4_COMPOSER_TAGS: &[&str] = &["COMPOSER", "WORKCOMPOSER", "COMPOSERSORT"];
    const PRE_WRT_WITH_FREEFORM_MP4_COMPOSER_TAGS: &[&str] = &[
        "COMPOSER",
        "----:com.apple.iTunes:COMPOSER",
        "WORKCOMPOSER",
        "COMPOSERSORT",
    ];

    format == "MP4"
        && mapping.key == "composer"
        && mapping.label == "Composer"
        && (matches_historical_tag_priorities(&mapping.tag_priorities, PRE_WRT_MP4_COMPOSER_TAGS)
            || matches_historical_tag_priorities(
                &mapping.tag_priorities,
                PRE_WRT_WITH_FREEFORM_MP4_COMPOSER_TAGS,
            ))
}

fn is_historical_mp4_genre_default(format: &str, mapping: &LibraryFieldMapping) -> bool {
    const HISTORICAL_MP4_GENRE_PROFILES: &[&[&str]] = &[
        &["©GEN", "GNRE", "GENRE"],
        &["GENRE"],
    ];

    format == "MP4"
        && mapping.key == "genre"
        && mapping.label == "Genre"
        && HISTORICAL_MP4_GENRE_PROFILES
            .iter()
            .any(|expected| matches_historical_tag_priorities(&mapping.tag_priorities, expected))
}

fn is_historical_mp4_conductor_default(format: &str, mapping: &LibraryFieldMapping) -> bool {
    const HISTORICAL_MP4_CONDUCTOR_PROFILES: &[&[&str]] = &[
        &["----:com.apple.iTunes:CONDUCTOR", "CONDUCTOR"],
        &["CONDUCTOR"],
    ];

    format == "MP4"
        && mapping.key == "conductor"
        && mapping.label == "Conductor"
        && HISTORICAL_MP4_CONDUCTOR_PROFILES
            .iter()
            .any(|expected| matches_historical_tag_priorities(&mapping.tag_priorities, expected))
}

fn is_historical_ensemble_default(_format: &str, mapping: &LibraryFieldMapping) -> bool {
    if mapping.key != "ensemble" || mapping.label != "Ensemble" {
        return false;
    }

    const HISTORICAL_ENSEMBLE_PROFILES: &[&[&str]] = &[
        &["ENSEMBLE", "ORCHESTRA", "ALBUMARTIST"],
        &["ENSEMBLE", "ORCHESTRA", "ALBUMARTIST", "ARTIST"],
        &["BAND", "ORCHESTRA", "ENSEMBLE", "ALBUMARTIST"],
        &[
            "----:com.apple.iTunes:ENSEMBLE",
            "----:com.apple.iTunes:ORCHESTRA",
            "ENSEMBLE",
            "ORCHESTRA",
            "ALBUMARTIST",
        ],
        &[
            "AART",
            "----:com.apple.iTunes:ENSEMBLE",
            "----:com.apple.iTunes:ORCHESTRA",
            "ALBUMARTIST",
            "ENSEMBLE",
            "ORCHESTRA",
            "©ART",
            "ARTIST",
        ],
    ];

    HISTORICAL_ENSEMBLE_PROFILES
        .iter()
        .any(|expected| matches_historical_tag_priorities(&mapping.tag_priorities, expected))
}

fn is_historical_mp4_soloist_default(format: &str, mapping: &LibraryFieldMapping) -> bool {
    if format != "MP4" || mapping.key != "soloist" || mapping.label != "Soloist" {
        return false;
    }

    const HISTORICAL_MP4_SOLOIST_PROFILES: &[&[&str]] = &[
        &[
            "©ART",
            "ARTIST",
            "AART",
            "ALBUMARTIST",
            "----:com.apple.iTunes:SOLOIST",
            "----:com.apple.iTunes:PERFORMER",
            "SOLOIST",
            "PERFORMER",
        ],
        &[
            "----:com.apple.iTunes:SOLOIST",
            "----:com.apple.iTunes:PERFORMER",
            "SOLOIST",
            "PERFORMER",
            "ARTIST",
            "ALBUMARTIST",
        ],
    ];

    HISTORICAL_MP4_SOLOIST_PROFILES
        .iter()
        .any(|expected| matches_historical_tag_priorities(&mapping.tag_priorities, expected))
}

fn is_historical_mp4_disc_or_track_default(format: &str, mapping: &LibraryFieldMapping) -> bool {
    if format != "MP4" {
        return false;
    }

    const HISTORICAL_MP4_DISC_TAGS: &[&str] = &["DISCNUMBER", "DISKNUMBER", "DISC"];
    const HISTORICAL_MP4_TRACK_TAGS: &[&str] = &["TRACKNUMBER", "TRACK"];

    (mapping.key == "disk_number"
        && matches_historical_tag_priorities(&mapping.tag_priorities, HISTORICAL_MP4_DISC_TAGS))
        || (mapping.key == "track_number"
            && matches_historical_tag_priorities(
                &mapping.tag_priorities,
                HISTORICAL_MP4_TRACK_TAGS,
            ))
}

fn matches_historical_tag_priorities(
    actual: &[String],
    expected: &[&str],
) -> bool {
    actual.len() == expected.len()
        && actual
            .iter()
            .zip(expected.iter())
            .all(|(tag, expected_tag)| tag == expected_tag)
}

fn is_legacy_default_only_mapping_set(mappings: &[LibraryFieldMapping]) -> bool {
    if mappings.is_empty() {
        return false;
    }

    if mappings
        .iter()
        .any(|mapping| canonical_field_mapping_format(&mapping.format) != "DEFAULT")
    {
        return false;
    }

    let legacy_defaults = default_mapping_lookup(legacy_default_only_field_mappings());

    mappings.len() == legacy_defaults.len()
        && mappings.iter().all(|mapping| {
            let key = (
                canonical_field_mapping_format(&mapping.format),
                mapping.key.clone(),
            );

            legacy_defaults.get(&key).is_some_and(|legacy| {
                mapping.label == legacy.label && mapping.tag_priorities == legacy.tag_priorities
            })
        })
}

fn default_mapping_lookup(
    mappings: Vec<LibraryFieldMapping>,
) -> HashMap<(String, String), LibraryFieldMapping> {
    mappings
        .into_iter()
        .map(|mapping| {
            (
                (
                    canonical_field_mapping_format(&mapping.format),
                    mapping.key.clone(),
                ),
                mapping,
            )
        })
        .collect()
}

fn legacy_default_only_field_mappings() -> Vec<LibraryFieldMapping> {
    legacy_field_mappings_for_format("DEFAULT")
}

fn legacy_per_format_field_mappings() -> Vec<LibraryFieldMapping> {
    let mut mappings = Vec::new();

    for format in ["DEFAULT", "FLAC", "MP3", "MP4", "AAC", "OGG", "OPUS", "WAV", "AIFF"] {
        mappings.extend(legacy_field_mappings_for_format(format));
    }

    mappings
}

fn legacy_field_mappings_for_format(format: &str) -> Vec<LibraryFieldMapping> {
    let normalized_format = canonical_field_mapping_format(format);
    let catalog = if normalized_format == "MP4" {
        vec![
            "----:com.apple.iTunes:CATALOGNUMBER".into(),
            "----:com.apple.iTunes:CATALOG".into(),
            "CATALOGNUMBER".into(),
            "CATALOG".into(),
        ]
    } else {
        vec!["CATALOGNUMBER".into(), "CATALOG".into()]
    };

    vec![
        legacy_field_mapping(&normalized_format, "album", "Album", &["ALBUM"]),
        legacy_field_mapping(&normalized_format, "title", "Title", &["TITLE"]),
        LibraryFieldMapping {
            format: normalized_format.clone(),
            key: "catalog".into(),
            label: "Catalog".into(),
            tag_priorities: catalog,
        },
        legacy_field_mapping(&normalized_format, "composer", "Composer", &["COMPOSER"]),
        legacy_field_mapping(&normalized_format, "genre", "Genre", &["GENRE"]),
        legacy_field_mapping(&normalized_format, "conductor", "Conductor", &["CONDUCTOR"]),
        legacy_field_mapping(
            &normalized_format,
            "ensemble",
            "Ensemble",
            &["ENSEMBLE", "ORCHESTRA", "ALBUMARTIST"],
        ),
        legacy_field_mapping(
            &normalized_format,
            "soloist",
            "Soloist",
            &["PERFORMER", "ARTIST", "ALBUMARTIST"],
        ),
        legacy_field_mapping(&normalized_format, "year", "Year", &["DATE", "YEAR"]),
        legacy_field_mapping(
            &normalized_format,
            "disk_number",
            "Disk Number",
            &["DISCNUMBER"],
        ),
        legacy_field_mapping(
            &normalized_format,
            "track_number",
            "Track Number",
            &["TRACKNUMBER"],
        ),
    ]
}

fn legacy_field_mapping(
    format: &str,
    key: &str,
    label: &str,
    tag_priorities: &[&str],
) -> LibraryFieldMapping {
    LibraryFieldMapping {
        format: format.into(),
        key: key.into(),
        label: label.into(),
        tag_priorities: tag_priorities.iter().map(|tag| (*tag).into()).collect(),
    }
}

fn escape_like_literal(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::{
        collections::BTreeMap,
        fs,
        time::{SystemTime, UNIX_EPOCH},
    };

    use aria_domain::{
        default_field_mappings, CatalogRule, LibraryFieldMapping, LibraryRoot, LibraryRootMode,
        LibrarySnapshot, PlayTrackRequest, PlaybackPreferences, PlaybackSessionSnapshot, QueueItem,
        RemoteSyncedItem, SettingsSnapshot, ThemePreference, TrackTableSettings,
    };
    use rusqlite::Connection;

    use super::{
        legacy_default_only_field_mappings, legacy_field_mappings_for_format,
        upgrade_loaded_field_mappings, AppDatabase,
    };

    #[test]
    fn persists_library_and_settings_across_reloads() {
        let test_root = std::env::temp_dir().join(format!(
            "aria-storage-test-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system time should be after epoch")
                .as_nanos()
        ));

        let database =
            AppDatabase::at(test_root.join("aria.sqlite3")).expect("database should initialize");

        let mut library = LibrarySnapshot::default();
        library.roots.push(aria_domain::LibraryRoot {
            path: r"C:\Music\Test".into(),
            label: "Test".into(),
            mode: LibraryRootMode::LocalScan,
            export_index: true,
            index_updated_at: Some("2026-04-06T10:00:00Z".into()),
        });
        library.indexed_files = 1;
        library.last_scan_at = Some("2026-04-06T10:00:00Z".into());
        library.catalog_rules = vec![CatalogRule {
            label: "WAB".into(),
            composers: vec!["Anton Bruckner".into(), "Bruckner".into()],
            enabled: true,
        }];
        library.tag_inventory.push(aria_domain::TagInventoryEntry {
            tag: "COMPOSER".into(),
            occurrences: 1,
            example_values: vec!["Mozart".into()],
        });
        library.tracks.push(aria_domain::ScannedTrack {
            id: "track-1".into(),
            path: r"C:\Music\Test\disc1\track1.flac".into(),
            file_name: "track1.flac".into(),
            album_art_path: Some(r"C:\Music\Test\cover.jpg".into()),
            file_size_bytes: Some(12_345_678),
            modified_unix_secs: Some(1_744_000_000),
            audio: aria_domain::AudioPropertiesSnapshot {
                format: "FLAC".into(),
                duration_ms: 123_456,
                sample_rate: Some(96_000),
                bit_depth: Some(24),
                channels: Some(2),
            },
            raw_tags: BTreeMap::from([
                ("ALBUM".into(), vec!["Test Album".into()]),
                ("TITLE".into(), vec!["Allegro".into()]),
            ]),
            mapped_fields: BTreeMap::from([
                ("album".into(), vec!["Test Album".into()]),
                ("title".into(), vec!["Allegro".into()]),
            ]),
        });

        let settings = SettingsSnapshot {
            theme: ThemePreference::Dark,
            accent_color: "#abcdef".into(),
            track_table: TrackTableSettings::default(),
            album_track_table: aria_domain::default_album_track_table_settings(),
            playlist_track_table: aria_domain::default_playlist_track_table_settings(),
            playback: PlaybackPreferences {
                output_device_id: Some("wasapi:test-device".into()),
                exclusive_mode: false,
                volume: 0.45,
                device_volumes: BTreeMap::from([
                    ("wasapi:test-device".into(), 0.45),
                    ("wasapi:usb-dac".into(), 1.0),
                ]),
            },
            auto_sync_on_startup: false,
            remote_storage_only: false,
            android_auto_title_scroll: true,
            logging: Default::default(),
            ai_notes: Default::default(),
            catalog_export: Default::default(),
            tonality_analysis: Default::default(),
        };
        let playback = PlaybackSessionSnapshot {
            queue: vec![PlayTrackRequest {
                path: r"C:\Music\Test\disc1\track1.flac".into(),
                queue_item: QueueItem {
                    id: "track-1".into(),
                    title: "Allegro".into(),
                    subtitle: "Test Performer".into(),
                    duration_ms: 123_456,
                },
            }],
            ordered_queue: vec![PlayTrackRequest {
                path: r"C:\Music\Test\disc1\track1.flac".into(),
                queue_item: QueueItem {
                    id: "track-1".into(),
                    title: "Allegro".into(),
                    subtitle: "Test Performer".into(),
                    duration_ms: 123_456,
                },
            }],
            current_queue_index: Some(0),
        };

        database
            .save_library_snapshot(&library)
            .expect("library snapshot should save");
        database
            .save_playback_session(&playback)
            .expect("playback session should save");
        database
            .save_settings_snapshot(&settings)
            .expect("settings should save");

        let loaded = database.load_state().expect("state should load");

        assert_eq!(loaded.settings.accent_color, "#abcdef");
        assert!(matches!(loaded.settings.theme, ThemePreference::Dark));
        assert_eq!(
            loaded.settings.playback.output_device_id.as_deref(),
            Some("wasapi:test-device")
        );
        assert!((loaded.settings.playback.volume - 0.45).abs() < f32::EPSILON);
        assert_eq!(loaded.settings.playback.device_volumes.len(), 2);
        assert!(
            (loaded.settings.playback.device_volumes["wasapi:test-device"] - 0.45).abs()
                < f32::EPSILON
        );
        assert!(
            (loaded.settings.playback.device_volumes["wasapi:usb-dac"] - 1.0).abs() < f32::EPSILON
        );
        assert_eq!(loaded.library.roots.len(), 1);
        assert_eq!(loaded.library.roots[0].path, r"C:\Music\Test");
        assert_eq!(loaded.library.indexed_files, 1);
        assert_eq!(loaded.library.tag_inventory.len(), 1);
        assert_eq!(loaded.library.tag_inventory[0].tag, "COMPOSER");
        assert_eq!(loaded.library.catalog_rules.len(), 1);
        assert_eq!(loaded.library.catalog_rules[0].label, "WAB");
        assert_eq!(loaded.library.tracks.len(), 1);
        assert_eq!(
            loaded.library.tracks[0].mapped_fields["title"][0],
            "Allegro"
        );
        assert!(!loaded.library.is_scanning);
        assert_eq!(loaded.playback.queue.len(), 1);
        assert_eq!(loaded.playback.current_queue_index, Some(0));
        assert_eq!(loaded.playback.queue[0].queue_item.id, "track-1");

        fs::remove_dir_all(&test_root).ok();
    }

    #[test]
    fn upgrades_legacy_default_only_mappings_to_full_format_defaults() {
        let upgraded = upgrade_loaded_field_mappings(legacy_default_only_field_mappings());

        assert_eq!(upgraded.len(), default_field_mappings().len());
        assert!(upgraded.iter().any(|mapping| mapping.format == "FLAC"));

        let mp4_conductor = upgraded
            .iter()
            .find(|mapping| mapping.format == "MP4" && mapping.key == "conductor")
            .expect("expected MP4 conductor mapping");

        assert_eq!(
            mp4_conductor.tag_priorities[0],
            "----:com.apple.iTunes:CONDUCTOR"
        );
    }

    #[test]
    fn upgrades_legacy_per_format_defaults_without_overwriting_custom_tags() {
        let mut legacy_mp4 = legacy_field_mappings_for_format("MP4");
        let soloist = legacy_mp4
            .iter_mut()
            .find(|mapping| mapping.key == "soloist")
            .expect("expected soloist mapping");
        soloist.tag_priorities = vec!["CUSTOMSOLOIST".into(), "ARTIST".into()];

        let upgraded = upgrade_loaded_field_mappings(legacy_mp4);

        let conductor = upgraded
            .iter()
            .find(|mapping| mapping.key == "conductor")
            .expect("expected conductor mapping");
        let soloist = upgraded
            .iter()
            .find(|mapping| mapping.key == "soloist")
            .expect("expected soloist mapping");

        assert_eq!(
            conductor.tag_priorities[0],
            "----:com.apple.iTunes:CONDUCTOR"
        );
        assert_eq!(
            soloist,
            &LibraryFieldMapping {
                format: "MP4".into(),
                key: "soloist".into(),
                label: "Soloist".into(),
                tag_priorities: vec!["CUSTOMSOLOIST".into(), "ARTIST".into()],
            }
        );
    }

    #[test]
    fn upgrades_pre_wrt_mp4_composer_defaults() {
        let mut stored_defaults = default_field_mappings();
        let composer = stored_defaults
            .iter_mut()
            .find(|mapping| mapping.format == "MP4" && mapping.key == "composer")
            .expect("expected MP4 composer mapping");
        composer.tag_priorities = vec![
            "COMPOSER".into(),
            "WORKCOMPOSER".into(),
            "COMPOSERSORT".into(),
        ];

        let upgraded = upgrade_loaded_field_mappings(stored_defaults);

        let composer = upgraded
            .iter()
            .find(|mapping| mapping.format == "MP4" && mapping.key == "composer")
            .expect("expected upgraded MP4 composer mapping");

        assert_eq!(composer.tag_priorities[0], "©WRT");
        assert_eq!(
            composer.tag_priorities,
            vec![
                "©WRT".to_string(),
                "COMPOSER".to_string(),
                "----:com.apple.iTunes:COMPOSER".to_string(),
                "WORKCOMPOSER".to_string(),
                "COMPOSERSORT".to_string(),
            ]
        );
    }

    #[test]
    fn upgrades_pre_wrt_mp4_composer_defaults_with_freeform_composer() {
        let mut stored_defaults = default_field_mappings();
        let composer = stored_defaults
            .iter_mut()
            .find(|mapping| mapping.format == "MP4" && mapping.key == "composer")
            .expect("expected MP4 composer mapping");
        composer.tag_priorities = vec![
            "COMPOSER".into(),
            "----:com.apple.iTunes:COMPOSER".into(),
            "WORKCOMPOSER".into(),
            "COMPOSERSORT".into(),
        ];

        let upgraded = upgrade_loaded_field_mappings(stored_defaults);

        let composer = upgraded
            .iter()
            .find(|mapping| mapping.format == "MP4" && mapping.key == "composer")
            .expect("expected upgraded MP4 composer mapping");

        assert_eq!(composer.tag_priorities[0], "©WRT");
        assert_eq!(
            composer.tag_priorities,
            vec![
                "©WRT".to_string(),
                "COMPOSER".to_string(),
                "----:com.apple.iTunes:COMPOSER".to_string(),
                "WORKCOMPOSER".to_string(),
                "COMPOSERSORT".to_string(),
            ]
        );
    }

    #[test]
    fn upgrades_pre_art_mp4_soloist_and_disk_track_defaults() {
        let mut stored_defaults = default_field_mappings();
        for mapping in &mut stored_defaults {
            if mapping.format == "MP4" {
                match mapping.key.as_str() {
                    "soloist" => {
                        mapping.tag_priorities = vec![
                            "----:com.apple.iTunes:SOLOIST".into(),
                            "----:com.apple.iTunes:PERFORMER".into(),
                            "SOLOIST".into(),
                            "PERFORMER".into(),
                            "ARTIST".into(),
                            "ALBUMARTIST".into(),
                        ];
                    }
                    "disk_number" => {
                        mapping.tag_priorities =
                            vec!["DISCNUMBER".into(), "DISKNUMBER".into(), "DISC".into()];
                    }
                    "track_number" => {
                        mapping.tag_priorities = vec!["TRACKNUMBER".into(), "TRACK".into()];
                    }
                    _ => {}
                }
            }
        }

        let upgraded = upgrade_loaded_field_mappings(stored_defaults);
        let soloist = upgraded
            .iter()
            .find(|m| m.format == "MP4" && m.key == "soloist")
            .expect("MP4 soloist");
        let disc = upgraded
            .iter()
            .find(|m| m.format == "MP4" && m.key == "disk_number")
            .expect("MP4 disk_number");
        let track = upgraded
            .iter()
            .find(|m| m.format == "MP4" && m.key == "track_number")
            .expect("MP4 track_number");

        assert!(soloist.tag_priorities.iter().any(|t| t == "©ART"));
        assert!(soloist.tag_priorities.iter().any(|t| t == "AART"));
        assert_eq!(disc.tag_priorities[0], "DISK");
        assert_eq!(track.tag_priorities[0], "TRKN");
    }

    #[test]
    fn upgrades_legacy_ensemble_defaults_to_remove_artist_fallbacks() {
        let mut stored_defaults = default_field_mappings();
        let flac_ensemble = stored_defaults
            .iter_mut()
            .find(|m| m.format == "FLAC" && m.key == "ensemble")
            .expect("flac ensemble");
        flac_ensemble.tag_priorities = vec![
            "ENSEMBLE".into(),
            "ORCHESTRA".into(),
            "ALBUMARTIST".into(),
            "ARTIST".into(),
        ];

        let mp4_ensemble = stored_defaults
            .iter_mut()
            .find(|m| m.format == "MP4" && m.key == "ensemble")
            .expect("mp4 ensemble");
        mp4_ensemble.tag_priorities = vec![
            "AART".into(),
            "----:com.apple.iTunes:ENSEMBLE".into(),
            "----:com.apple.iTunes:ORCHESTRA".into(),
            "ALBUMARTIST".into(),
            "ENSEMBLE".into(),
            "ORCHESTRA".into(),
            "©ART".into(),
            "ARTIST".into(),
        ];

        let upgraded = upgrade_loaded_field_mappings(stored_defaults);

        let upgraded_flac = upgraded
            .iter()
            .find(|m| m.format == "FLAC" && m.key == "ensemble")
            .unwrap();
        assert_eq!(
            upgraded_flac.tag_priorities,
            vec!["ENSEMBLE", "ORCHESTRA", "BAND", "CHOIR", "CHORUS"]
        );

        let upgraded_mp4 = upgraded
            .iter()
            .find(|m| m.format == "MP4" && m.key == "ensemble")
            .unwrap();
        assert!(
            !upgraded_mp4.tag_priorities.iter().any(|t| t == "ALBUMARTIST" || t == "ARTIST" || t == "AART" || t == "©ART")
        );
    }

    #[test]
    fn upgrades_historical_mp4_genre_and_conductor_defaults_without_clobbering_custom() {
        let mut stored_defaults = default_field_mappings();
        for mapping in &mut stored_defaults {
            if mapping.format == "MP4" {
                match mapping.key.as_str() {
                    "genre" => {
                        mapping.tag_priorities =
                            vec!["©GEN".into(), "GNRE".into(), "GENRE".into()];
                    }
                    "conductor" => {
                        mapping.tag_priorities = vec![
                            "----:com.apple.iTunes:CONDUCTOR".into(),
                            "CONDUCTOR".into(),
                        ];
                    }
                    _ => {}
                }
            }
        }

        let upgraded = upgrade_loaded_field_mappings(stored_defaults);
        let genre = upgraded
            .iter()
            .find(|m| m.format == "MP4" && m.key == "genre")
            .expect("MP4 genre");
        let conductor = upgraded
            .iter()
            .find(|m| m.format == "MP4" && m.key == "conductor")
            .expect("MP4 conductor");

        assert!(genre
            .tag_priorities
            .iter()
            .any(|t| t == "----:com.apple.iTunes:GENRE"));
        assert!(conductor.tag_priorities.iter().any(|t| t == "©CON"));

        // Custom MP4 conductor priorities must not be overwritten.
        let mut custom = default_field_mappings();
        let custom_cond = custom
            .iter_mut()
            .find(|m| m.format == "MP4" && m.key == "conductor")
            .unwrap();
        custom_cond.tag_priorities = vec!["MY_CUSTOM_CONDUCTOR".into()];
        let kept = upgrade_loaded_field_mappings(custom);
        assert_eq!(
            kept.iter()
                .find(|m| m.format == "MP4" && m.key == "conductor")
                .unwrap()
                .tag_priorities,
            vec!["MY_CUSTOM_CONDUCTOR"]
        );
    }

    #[test]
    fn schedules_one_time_mp4_fourcc_rescan_only_for_local_mp4_tracks() {
        let test_root = std::env::temp_dir().join(format!(
            "aria-storage-mp4-rescan-migration-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("time")
                .as_nanos()
        ));
        std::fs::create_dir_all(&test_root).expect("create test dir");
        let db_path = test_root.join("aria.sqlite3");

        // Pre-populate a legacy DB without the migration marker.
        {
            let conn = Connection::open(&db_path).expect("open raw db");
            conn.execute_batch(include_str!("../migrations/0001_initial.sql"))
                .expect("init schema");
            conn.execute(
                "alter table scanned_tracks add column file_size_bytes integer",
                [],
            )
            .expect("add file_size_bytes");
            conn.execute(
                "alter table scanned_tracks add column modified_unix_secs integer",
                [],
            )
            .expect("add modified_unix_secs");
            conn.execute(
                "insert into scanned_tracks
                    (id, path, file_name, album_art_path, file_size_bytes, modified_unix_secs, audio_json, raw_tags_json, mapped_fields_json)
                 values
                    ('local-m4a', 'C:\\Music\\track.m4a', 'track.m4a', null, 50000, 1700000000, '{\"format\":\"M4A\",\"durationMs\":1000}', '{}', '{}'),
                    ('local-flac', 'C:\\Music\\track.flac', 'track.flac', null, 60000, 1700000000, '{\"format\":\"FLAC\",\"durationMs\":1000}', '{}', '{}'),
                    ('remote-m4a', 'remote://target1/track.m4a', 'track.m4a', null, 50000, 1700000000, '{\"format\":\"M4A\",\"durationMs\":1000}', '{}', '{}')",
                [],
            )
            .expect("insert legacy tracks");
        }

        let db = AppDatabase::at(&db_path).expect("migrate db");
        let state = db.load_state().expect("load state");
        let local_m4a = state
            .library
            .tracks
            .iter()
            .find(|t| t.id == "local-m4a")
            .expect("local m4a");
        let local_flac = state
            .library
            .tracks
            .iter()
            .find(|t| t.id == "local-flac")
            .expect("local flac");
        let remote_m4a = state
            .library
            .tracks
            .iter()
            .find(|t| t.id == "remote-m4a")
            .expect("remote m4a");

        assert_eq!(local_m4a.file_size_bytes, Some(50000));
        assert_eq!(local_m4a.modified_unix_secs, Some(0));
        assert_eq!(local_flac.modified_unix_secs, Some(1_700_000_000));
        assert_eq!(remote_m4a.modified_unix_secs, Some(1_700_000_000));

        // After updating the track's stat, re-opening the DB must NOT reset it again.
        let mut updated_lib = state.library;
        updated_lib
            .tracks
            .iter_mut()
            .find(|t| t.id == "local-m4a")
            .unwrap()
            .modified_unix_secs = Some(1_700_000_123);
        db.save_library_snapshot(&updated_lib)
            .expect("save updated library");

        let db2 = AppDatabase::at(&db_path).expect("reopen db");
        let state2 = db2.load_state().expect("reload state");
        let local_m4a_after = state2
            .library
            .tracks
            .iter()
            .find(|t| t.id == "local-m4a")
            .expect("local m4a after");
        assert_eq!(local_m4a_after.modified_unix_secs, Some(1_700_000_123));

        let _ = std::fs::remove_dir_all(&test_root);
    }

    #[test]
    fn persists_remote_targets_and_synced_items() {
        let test_root = std::env::temp_dir().join(format!(
            "aria-storage-remote-test-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("time")
                .as_nanos()
        ));

        let database = AppDatabase::at(test_root.join("aria.sqlite3")).expect("db create");

        let target = aria_domain::RemoteTarget {
            id: "target_gdrive_1".to_string(),
            name: "My Google Drive".to_string(),
            backend_type: aria_domain::RemoteBackendType::GoogleDrive,
            storage_limit_bytes: Some(15_000_000_000),
            is_enabled: true,
            config_json: "{\"rootFolderId\":\"xyz123\"}".to_string(),
        };

        database.save_remote_target(&target).expect("save target");
        let targets = database.load_remote_targets().expect("load targets");
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].id, "target_gdrive_1");
        assert_eq!(targets[0].backend_type, aria_domain::RemoteBackendType::GoogleDrive);
        assert_eq!(targets[0].storage_limit_bytes, Some(15_000_000_000));

        let synced_item = aria_domain::RemoteSyncedItem {
            item_id: "alb_123".to_string(),
            remote_target_id: "target_gdrive_1".to_string(),
            item_type: "album".to_string(),
            remote_path: "Beethoven/Sym9".to_string(),
            remote_file_id: Some("folder_abc".to_string()),
            size_bytes: 500_000_000,
            checksum: None,
            sync_status: "synced".to_string(),
            last_synced_at: "2026-09-13T20:00:00Z".to_string(),
        };

        database.save_remote_synced_item(&synced_item).expect("save synced item");
        let items = database.load_remote_synced_items_for_target("target_gdrive_1").expect("load items");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].item_id, "alb_123");

        let timestamps = database.load_synced_album_timestamps_for_target("target_gdrive_1").expect("load album timestamps");
        assert_eq!(timestamps.get("alb_123"), Some(&"2026-09-13T20:00:00Z".to_string()));

        // Test batch save
        let synced_track_item = aria_domain::RemoteSyncedItem {
            item_id: "trk_456".to_string(),
            remote_target_id: "target_gdrive_1".to_string(),
            item_type: "track".to_string(),
            remote_path: "Beethoven/Sym9/01.flac".to_string(),
            remote_file_id: None,
            size_bytes: 50_000_000,
            checksum: Some("abc".to_string()),
            sync_status: "synced".to_string(),
            last_synced_at: "2026-09-13T20:00:00Z".to_string(),
        };
        database.save_remote_synced_items_batch(&[synced_track_item]).expect("batch save");
        let items_batch = database.load_remote_synced_items_for_target("target_gdrive_1").expect("load items");
        assert_eq!(items_batch.len(), 2);

        // Test target sync timestamp
        database.save_remote_target_last_sync("target_gdrive_1", "2026-09-13T20:00:00Z").expect("save sync timestamp");
        let loaded_sync_time = database.get_remote_target_last_sync("target_gdrive_1").expect("get sync timestamp");
        assert_eq!(loaded_sync_time, Some("2026-09-13T20:00:00Z".to_string()));

        // Only track rows count toward synced bytes so album summary rows are not double-counted
        let total_bytes = database.get_total_synced_bytes_for_target("target_gdrive_1").expect("total bytes");
        assert_eq!(total_bytes, 50_000_000);

        // Test find_remote_synced_track_by_hints
        let found = database
            .find_remote_synced_track_by_hints("target_gdrive_1", "01.flac", &["Sym9"])
            .expect("find by hints");
        assert!(found.is_some());
        assert_eq!(found.unwrap().item_id, "trk_456");

        // Test prune_remote_synced_items_not_in_folders
        let mut valid_folders = std::collections::HashSet::new();
        valid_folders.insert("Other/Album".to_string());
        database
            .prune_remote_synced_items_not_in_folders("target_gdrive_1", &valid_folders)
            .expect("prune");
        let items_after_prune = database
            .load_remote_synced_items_for_target("target_gdrive_1")
            .expect("load items after prune");
        assert!(items_after_prune.is_empty());

        // Re-save item to test clear_remote_synced_items_for_target
        database.save_remote_synced_item(&synced_item).expect("re-save synced item");

        // Test clear_remote_synced_items_for_target leaves target intact but clears synced items and last sync
        database.clear_remote_synced_items_for_target("target_gdrive_1").expect("clear synced items");
        let items_cleared = database.load_remote_synced_items_for_target("target_gdrive_1").expect("load items after clear");
        assert!(items_cleared.is_empty());
        let sync_time_cleared = database.get_remote_target_last_sync("target_gdrive_1").expect("sync timestamp after clear");
        assert!(sync_time_cleared.is_none());
        let targets_still_exist = database.load_remote_targets().expect("targets still exist");
        assert_eq!(targets_still_exist.len(), 1);

        database.delete_remote_target("target_gdrive_1").expect("delete target");
        let targets_after = database.load_remote_targets().expect("load targets after delete");
        assert!(targets_after.is_empty());
        let items_after = database.load_remote_synced_items_for_target("target_gdrive_1").expect("load items after delete");
        assert!(items_after.is_empty());
        let sync_time_after = database.get_remote_target_last_sync("target_gdrive_1").expect("get sync timestamp after delete");
        assert!(sync_time_after.is_none());

        // Test disambiguation and tie-breaking by sync time
        let item_old = RemoteSyncedItem {
            item_id: "trk_old".to_string(),
            remote_target_id: "target_gdrive_2".to_string(),
            item_type: "track".to_string(),
            remote_path: "Johann Sebastian Bach/Bach_ Keyboard Concertos Nos. 1-7, BWV 1052-8 etc/02.flac".to_string(),
            remote_file_id: None,
            size_bytes: 27_000_000,
            checksum: None,
            sync_status: "synced".to_string(),
            last_synced_at: "2026-10-30T05:00:00Z".to_string(),
        };
        let item_perahia = RemoteSyncedItem {
            item_id: "trk_perahia".to_string(),
            remote_target_id: "target_gdrive_2".to_string(),
            item_type: "track".to_string(),
            remote_path: "Bach 50/Murray Perahia - Bach Keyboard Concertos, Vol. 1 (2001) [16B-44.1kHz]/02.flac".to_string(),
            remote_file_id: None,
            size_bytes: 25_000_000,
            checksum: None,
            sync_status: "synced".to_string(),
            last_synced_at: "2026-11-01T03:00:00Z".to_string(),
        };
        let item_hewitt = RemoteSyncedItem {
            item_id: "trk_hewitt".to_string(),
            remote_target_id: "target_gdrive_2".to_string(),
            item_type: "track".to_string(),
            remote_path: "Bach 50/Angela Hewitt - Bach Keyboard Concertos Nos. 1-7, BWV 1052-8 etc. (2006) [16B-44.1kHz]/02.flac".to_string(),
            remote_file_id: None,
            size_bytes: 27_000_000,
            checksum: None,
            sync_status: "synced".to_string(),
            last_synced_at: "2026-11-01T04:00:00Z".to_string(),
        };

        database.save_remote_synced_item(&item_old).expect("save old");
        database.save_remote_synced_item(&item_perahia).expect("save perahia");
        database.save_remote_synced_item(&item_hewitt).expect("save hewitt");

        let hints = ["Bach: Keyboard Concertos Nos. 1-7, BWV 1052-8 etc.", "Angela Hewitt"];
        let resolved = database
            .find_remote_synced_track_by_hints("target_gdrive_2", "02.flac", &hints)
            .expect("find by hints")
            .expect("should find matching item");

        assert_eq!(resolved.item_id, "trk_hewitt");
        assert_eq!(
            resolved.remote_path,
            "Bach 50/Angela Hewitt - Bach Keyboard Concertos Nos. 1-7, BWV 1052-8 etc. (2006) [16B-44.1kHz]/02.flac"
        );

        let _ = fs::remove_dir_all(&test_root);
    }

    #[test]
    fn find_remote_synced_track_by_hints_escapes_like_wildcards() {
        let test_root = std::env::temp_dir().join(format!(
            "aria-storage-like-escape-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&test_root);
        let db_path = test_root.join("aria.sqlite3");
        let database = AppDatabase::at(db_path).expect("open db");

        let item = RemoteSyncedItem {
            item_id: "trk_other".to_string(),
            remote_target_id: "t1".to_string(),
            item_type: "track".to_string(),
            remote_path: "Bach/01XTrack.flac".to_string(),
            remote_file_id: None,
            size_bytes: 1_000,
            checksum: None,
            sync_status: "synced".to_string(),
            last_synced_at: "2026-11-01T00:00:00Z".to_string(),
        };
        database.save_remote_synced_item(&item).expect("save item");

        // '_' must NOT act as a single-char wildcard matching 'X'
        let res = database
            .find_remote_synced_track_by_hints("t1", "01_Track.flac", &["Bach"])
            .expect("query");
        assert!(res.is_none());

        // '%' must NOT act as a multi-char wildcard
        let res_pct = database
            .find_remote_synced_track_by_hints("t1", "01%Track.flac", &["Bach"])
            .expect("query");
        assert!(res_pct.is_none());

        let _ = fs::remove_dir_all(&test_root);
    }

    #[test]
    fn context_notes_cache_round_trips_and_updates() {
        let test_root = std::env::temp_dir().join(format!(
            "aria-storage-context-cache-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&test_root);
        let db_path = test_root.join("aria.sqlite3");
        let database = AppDatabase::at(db_path).expect("open db");

        assert!(database
            .get_cached_context_note("composition:beethoven:op67:symphony5")
            .expect("query miss")
            .is_none());

        let note = aria_domain::ContextNotesResponse {
            cache_key: "composition:beethoven:op67:symphony5".to_string(),
            kind: aria_domain::ContextEntityKind::Composition,
            found: true,
            title: "Symphony No. 5 in C minor, Op. 67".to_string(),
            subtitle: Some("Symphony by Ludwig van Beethoven".to_string()),
            summary: Some("Composed between 1804 and 1808.".to_string()),
            sections: vec![aria_domain::ContextArticleSection {
                title: "History".to_string(),
                level: 2,
                content: "Premiered in Vienna in December 1808.".to_string(),
                subsections: Vec::new(),
            }],
            thumbnail_url: None,
            facts: vec![aria_domain::ContextFact {
                label: "Key".to_string(),
                value: "C minor".to_string(),
            }],
            source_label: "Wikipedia + MusicBrainz".to_string(),
            links: vec![aria_domain::ContextExternalLink {
                label: "Wikipedia".to_string(),
                url: "https://en.wikipedia.org/wiki/Symphony_No._5_(Beethoven)".to_string(),
            }],
            fetched_at: "2026-11-26T00:00:00Z".to_string(),
            from_cache: false,
            is_ai_generated: false,
            model_id: None,
            cache_version: 2,
        };

        database
            .save_cached_context_note(&note.cache_key, &note)
            .expect("save cache");

        let loaded = database
            .get_cached_context_note(&note.cache_key)
            .expect("load cache")
            .expect("should exist");
        assert!(loaded.from_cache);
        assert_eq!(loaded.title, note.title);
        assert_eq!(loaded.sections, note.sections);
        assert_eq!(loaded.cache_version, note.cache_version);
        assert_eq!(loaded.facts, note.facts);
        assert_eq!(loaded.links, note.links);

        // AI cache count & clear only affect `ai:` entries
        let ai_note = aria_domain::ContextNotesResponse {
            cache_key: "ai:composition:beethoven:op67:symphony-no-5".to_string(),
            is_ai_generated: true,
            model_id: Some("gemini-2.5-flash".to_string()),
            ..note.clone()
        };
        database
            .save_cached_context_note(&ai_note.cache_key, &ai_note)
            .expect("save ai cache");
        assert_eq!(database.count_cached_ai_context_notes().expect("count"), 1);

        let cleared = database.clear_cached_ai_context_notes().expect("clear ai");
        assert_eq!(cleared, 1);
        assert_eq!(database.count_cached_ai_context_notes().expect("count after"), 0);
        // Non-AI entry remains intact
        assert!(database
            .get_cached_context_note(&note.cache_key)
            .expect("wiki still cached")
            .is_some());

        // AI API key round-trip, encryption at rest, & deletion
        assert!(database.get_ai_notes_api_key().expect("empty key").is_none());
        database
            .save_ai_notes_api_key(Some("test-gemini-key-123"))
            .expect("save key");
        // Verify raw SQLite value is encrypted and does not contain plaintext
        let raw_stored: String = database
            .connect()
            .expect("connect")
            .query_row(
                "select value_json from app_settings where setting_key = ?1",
                rusqlite::params![super::AI_NOTES_API_KEY],
                |row| row.get(0),
            )
            .expect("raw row");
        assert!(
            crate::secret_box::is_encrypted_envelope(&raw_stored),
            "expected encrypted envelope, got: {raw_stored}"
        );
        assert!(!raw_stored.contains("test-gemini-key-123"));
        assert_eq!(
            database.get_ai_notes_api_key().expect("load key").as_deref(),
            Some("test-gemini-key-123")
        );
        database.save_ai_notes_api_key(None).expect("clear key");
        assert!(database.get_ai_notes_api_key().expect("cleared").is_none());

        let _ = fs::remove_dir_all(&test_root);
    }

    #[test]
    fn migrates_legacy_library_roots_and_persists_portable_index_columns() {
        let test_root = std::env::temp_dir().join(format!(
            "aria-storage-roots-migration-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system time")
                .as_nanos()
        ));
        fs::create_dir_all(&test_root).expect("create temp dir");
        let db_path = test_root.join("aria.sqlite3");

        // Create a legacy database containing the original 3-column library_roots table
        {
            let conn = Connection::open(&db_path).expect("open legacy sqlite");
            conn.execute_batch(include_str!("../migrations/0001_initial.sql"))
                .expect("apply initial migration");
            conn.execute(
                "insert into library_roots (path, position, label) values (?1, 0, ?2)",
                rusqlite::params![r"D:\LegacyMusic", "LegacyMusic"],
            )
            .expect("insert legacy root");
        }

        // Opening via AppDatabase::at must add mode/export_index/index_updated_at with defaults
        let database = AppDatabase::at(&db_path).expect("migrate legacy db");
        let loaded = database.load_state().expect("load migrated state");
        assert_eq!(loaded.library.roots.len(), 1);
        assert_eq!(loaded.library.roots[0].path, r"D:\LegacyMusic");
        assert_eq!(loaded.library.roots[0].mode, LibraryRootMode::LocalScan);
        assert!(loaded.library.roots[0].export_index);
        assert_eq!(loaded.library.roots[0].index_updated_at, None);

        // Save mixed roots and verify round-trip
        let mut updated = loaded.library;
        updated.roots[0].export_index = false;
        updated.roots.push(LibraryRoot {
            path: r"G:\My Drive\Classical".into(),
            label: "Classical".into(),
            mode: LibraryRootMode::PortableIndex,
            export_index: false,
            index_updated_at: Some("2026-12-13T12:30:00Z".into()),
        });
        database
            .save_library_snapshot(&updated)
            .expect("save updated roots");

        let reloaded = database.load_state().expect("reload state");
        assert_eq!(reloaded.library.roots.len(), 2);
        assert_eq!(reloaded.library.roots[0].mode, LibraryRootMode::LocalScan);
        assert!(!reloaded.library.roots[0].export_index);
        assert_eq!(
            reloaded.library.roots[1].mode,
            LibraryRootMode::PortableIndex
        );
        assert!(!reloaded.library.roots[1].export_index);
        assert_eq!(
            reloaded.library.roots[1].index_updated_at.as_deref(),
            Some("2026-12-13T12:30:00Z")
        );

        let _ = fs::remove_dir_all(&test_root);
    }

    #[test]
    fn loads_legacy_playback_preferences_without_device_volumes() {
        let test_root = std::env::temp_dir().join(format!(
            "aria-legacy-playback-volumes-test-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let db_path = test_root.join("aria.sqlite");
        let database = AppDatabase::at(db_path).expect("database should open");

        let legacy_json = r##"{
            "theme": "dark",
            "accentColor": "#d6b16a",
            "trackTable": {
                "visibleColumns": ["title"],
                "columnWidths": {},
                "sortKey": "title",
                "sortDirection": "asc",
                "secondarySort": []
            },
            "playback": {
                "outputDeviceId": null,
                "exclusiveMode": false,
                "volume": 0.35
            }
        }"##;
        let conn = database.connect().expect("connect");
        conn.execute(
            "insert into app_settings (setting_key, value_json) values (?1, ?2)
             on conflict(setting_key) do update set value_json = excluded.value_json",
            rusqlite::params![super::SETTINGS_KEY, legacy_json],
        )
        .expect("insert legacy settings");
        drop(conn);

        let loaded = database.load_state().expect("legacy state should load");
        assert!((loaded.settings.playback.volume - 0.35).abs() < f32::EPSILON);
        assert!(loaded.settings.playback.device_volumes.is_empty());

        let _ = fs::remove_dir_all(&test_root);
    }

    #[test]
    fn save_library_tracks_delta_updates_only_target_tracks_and_inventory() {
        let test_root = std::env::temp_dir().join(format!(
            "aria-tracks-delta-test-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let db_path = test_root.join("aria.sqlite");
        let database = AppDatabase::at(db_path).expect("database should open");

        let track_a = aria_domain::ScannedTrack {
            id: "A".into(),
            path: r"D:\Music\A.flac".into(),
            file_name: "A.flac".into(),
            album_art_path: None,
            file_size_bytes: Some(1000),
            modified_unix_secs: Some(100),
            audio: aria_domain::AudioPropertiesSnapshot {
                format: "FLAC".into(),
                duration_ms: 100_000,
                sample_rate: Some(44_100),
                bit_depth: Some(16),
                channels: Some(2),
            },
            raw_tags: std::collections::BTreeMap::from([("TITLE".into(), vec!["Old A".into()])]),
            mapped_fields: std::collections::BTreeMap::from([(
                "title".into(),
                vec!["Old A".into()],
            )]),
        };
        let track_b = aria_domain::ScannedTrack {
            id: "B".into(),
            path: r"D:\Music\B.flac".into(),
            file_name: "B.flac".into(),
            album_art_path: None,
            file_size_bytes: Some(2000),
            modified_unix_secs: Some(200),
            audio: aria_domain::AudioPropertiesSnapshot {
                format: "FLAC".into(),
                duration_ms: 200_000,
                sample_rate: Some(44_100),
                bit_depth: Some(16),
                channels: Some(2),
            },
            raw_tags: std::collections::BTreeMap::from([("TITLE".into(), vec!["Keep B".into()])]),
            mapped_fields: std::collections::BTreeMap::from([(
                "title".into(),
                vec!["Keep B".into()],
            )]),
        };

        let snapshot = LibrarySnapshot {
            indexed_files: 2,
            tracks: vec![track_a.clone(), track_b.clone()],
            ..Default::default()
        };
        database
            .save_library_snapshot(&snapshot)
            .expect("save initial snapshot");

        let mut updated_a = track_a;
        updated_a
            .raw_tags
            .insert("TITLE".into(), vec!["New A".into()]);
        updated_a
            .mapped_fields
            .insert("title".into(), vec!["New A".into()]);

        let delta = aria_domain::LibraryTracksDelta {
            tracks: vec![updated_a],
            tag_inventory: vec![aria_domain::TagInventoryEntry {
                tag: "TITLE".into(),
                occurrences: 2,
                example_values: vec!["New A".into(), "Keep B".into()],
            }],
        };
        database
            .save_library_tracks_delta(&delta)
            .expect("save delta");

        let reloaded = database.load_state().expect("reload state");
        assert_eq!(reloaded.library.tracks.len(), 2);
        let loaded_a = reloaded
            .library
            .tracks
            .iter()
            .find(|t| t.id == "A")
            .unwrap();
        let loaded_b = reloaded
            .library
            .tracks
            .iter()
            .find(|t| t.id == "B")
            .unwrap();
        assert_eq!(
            loaded_a.mapped_fields.get("title"),
            Some(&vec!["New A".to_string()])
        );
        assert_eq!(
            loaded_b.mapped_fields.get("title"),
            Some(&vec!["Keep B".to_string()])
        );
        assert_eq!(reloaded.library.tag_inventory.len(), 1);
        assert_eq!(reloaded.library.tag_inventory[0].occurrences, 2);

        let _ = fs::remove_dir_all(&test_root);
    }
}
