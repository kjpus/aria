use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemePreference {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TrackSortDirection {
    #[default]
    Asc,
    Desc,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TrackSortCriterion {
    pub key: String,
    pub direction: TrackSortDirection,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TrackTableSettings {
    pub visible_columns: Vec<String>,
    pub column_widths: BTreeMap<String, u32>,
    pub sort_key: String,
    pub sort_direction: TrackSortDirection,
    #[serde(default)]
    pub secondary_sort: Vec<TrackSortCriterion>,
}

impl Default for TrackTableSettings {
    fn default() -> Self {
        default_track_table_settings()
    }
}

pub fn default_track_table_settings() -> TrackTableSettings {
    TrackTableSettings {
        visible_columns: vec![
            "track_number".into(),
            "title".into(),
            "composer".into(),
            "conductor".into(),
            "album".into(),
            "year".into(),
            "format".into(),
        ],
        column_widths: default_track_column_widths(),
        sort_key: "album".into(),
        sort_direction: TrackSortDirection::Asc,
        secondary_sort: Vec::new(),
    }
}

pub fn default_album_track_table_settings() -> TrackTableSettings {
    TrackTableSettings {
        visible_columns: vec![
            "track_number".into(),
            "title".into(),
            "composer".into(),
            "conductor".into(),
            "ensemble".into(),
            "format".into(),
            "duration".into(),
        ],
        column_widths: default_track_column_widths(),
        sort_key: "track_number".into(),
        sort_direction: TrackSortDirection::Asc,
        secondary_sort: vec![TrackSortCriterion {
            key: "title".into(),
            direction: TrackSortDirection::Asc,
        }],
    }
}

pub fn default_playlist_track_table_settings() -> TrackTableSettings {
    TrackTableSettings {
        visible_columns: vec![
            "track_number".into(),
            "title".into(),
            "composer".into(),
            "conductor".into(),
            "format".into(),
            "duration".into(),
        ],
        column_widths: default_track_column_widths(),
        sort_key: "track_number".into(),
        sort_direction: TrackSortDirection::Asc,
        secondary_sort: vec![TrackSortCriterion {
            key: "title".into(),
            direction: TrackSortDirection::Asc,
        }],
    }
}

fn default_track_column_widths() -> BTreeMap<String, u32> {
    BTreeMap::from([
        ("track_number".into(), 96),
        ("disk_number".into(), 96),
        ("year".into(), 110),
        ("format".into(), 110),
        ("duration".into(), 110),
        ("file_name".into(), 220),
        ("path".into(), 360),
        ("title".into(), 280),
        ("album".into(), 260),
        ("composer".into(), 220),
        ("conductor".into(), 220),
        ("ensemble".into(), 220),
        ("soloist".into(), 220),
    ])
}

fn default_playback_volume() -> f32 {
    1.0
}

fn default_ai_model() -> String {
    "gemini-2.5-flash".into()
}

fn default_ai_api_base_url() -> String {
    "https://generativelanguage.googleapis.com/v1beta".into()
}

fn default_ai_max_output_tokens() -> u32 {
    500
}

fn default_ai_temperature() -> f32 {
    0.3
}

fn default_ai_disable_thinking() -> bool {
    true
}

fn default_android_auto_title_scroll() -> bool {
    true
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AiNotesProvider {
    #[default]
    Gemini,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AiNotesTransport {
    #[default]
    Api,
    Cli,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AiCliProvider {
    #[default]
    Antigravity,
    Gemini,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AiNotesMode {
    #[default]
    Off,
    Fallback,
    PreferAi,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AiNotesTrigger {
    #[default]
    OnDemand,
    Auto,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum AiAnalysisDepth {
    #[default]
    Concise,
    Detailed,
    InDepth,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AiNotesSettings {
    #[serde(default)]
    pub mode: AiNotesMode,
    #[serde(default)]
    pub trigger: AiNotesTrigger,
    #[serde(default)]
    pub transport: AiNotesTransport,
    #[serde(default)]
    pub provider: AiNotesProvider,
    #[serde(default = "default_ai_model")]
    pub model: String,
    #[serde(default = "default_ai_api_base_url")]
    pub api_base_url: String,
    #[serde(default)]
    pub cli_provider: AiCliProvider,
    #[serde(default)]
    pub cli_binary_path: String,
    #[serde(default)]
    pub cli_model: String,
    #[serde(default)]
    pub detail_level: AiAnalysisDepth,
    #[serde(default = "default_ai_max_output_tokens")]
    pub max_output_tokens: u32,
    #[serde(default = "default_ai_temperature")]
    pub temperature: f32,
    #[serde(default = "default_ai_disable_thinking")]
    pub disable_thinking: bool,
    #[serde(default)]
    pub custom_prompt: String,
    #[serde(default)]
    pub has_stored_api_key: bool,
    #[serde(default)]
    pub has_env_api_key: bool,
    #[serde(default)]
    pub env_var_name: Option<String>,
    #[serde(default)]
    pub cli_supported: bool,
    #[serde(default)]
    pub cli_available: bool,
    #[serde(default)]
    pub cli_resolved_path: Option<String>,
}

impl Default for AiNotesSettings {
    fn default() -> Self {
        Self {
            mode: AiNotesMode::Off,
            trigger: AiNotesTrigger::OnDemand,
            transport: AiNotesTransport::Api,
            provider: AiNotesProvider::Gemini,
            model: default_ai_model(),
            api_base_url: default_ai_api_base_url(),
            cli_provider: AiCliProvider::Antigravity,
            cli_binary_path: String::new(),
            cli_model: String::new(),
            detail_level: AiAnalysisDepth::Concise,
            max_output_tokens: default_ai_max_output_tokens(),
            temperature: default_ai_temperature(),
            disable_thinking: default_ai_disable_thinking(),
            custom_prompt: String::new(),
            has_stored_api_key: false,
            has_env_api_key: false,
            env_var_name: None,
            cli_supported: !cfg!(target_os = "android"),
            cli_available: false,
            cli_resolved_path: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiNotesSettingsUpdate {
    pub settings: AiNotesSettings,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub clear_api_key: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AiModelOption {
    pub id: String,
    pub display_name: String,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AiCacheStats {
    pub entry_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CatalogExportSettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub export_dir: String,
    #[serde(default = "default_true")]
    pub auto_export: bool,
    #[serde(default = "default_true")]
    pub include_markdown: bool,
    #[serde(default = "default_true")]
    pub include_json: bool,
    #[serde(default = "default_true")]
    pub include_playlists: bool,
    #[serde(default)]
    pub last_exported_at: Option<String>,
    #[serde(default)]
    pub last_export_album_count: u64,
    #[serde(default)]
    pub last_export_track_count: u64,
    #[serde(default)]
    pub last_export_playlist_count: u64,
}

impl Default for CatalogExportSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            export_dir: String::new(),
            auto_export: true,
            include_markdown: true,
            include_json: true,
            include_playlists: true,
            last_exported_at: None,
            last_export_album_count: 0,
            last_export_track_count: 0,
            last_export_playlist_count: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CatalogExportResult {
    pub export_dir: String,
    pub generated_at: String,
    pub album_count: u64,
    pub track_count: u64,
    pub playlist_count: u64,
    pub files_written: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PlaybackPreferences {
    #[serde(default)]
    pub output_device_id: Option<String>,
    #[serde(default)]
    pub exclusive_mode: bool,
    #[serde(default = "default_playback_volume")]
    pub volume: f32,
    #[serde(default)]
    pub device_volumes: BTreeMap<String, f32>,
}

impl Default for PlaybackPreferences {
    fn default() -> Self {
        Self {
            output_device_id: None,
            exclusive_mode: false,
            volume: default_playback_volume(),
            device_volumes: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsSnapshot {
    pub theme: ThemePreference,
    pub accent_color: String,
    pub track_table: TrackTableSettings,
    #[serde(default = "default_album_track_table_settings")]
    pub album_track_table: TrackTableSettings,
    #[serde(default = "default_playlist_track_table_settings")]
    pub playlist_track_table: TrackTableSettings,
    #[serde(default)]
    pub playback: PlaybackPreferences,
    #[serde(default)]
    pub auto_sync_on_startup: bool,
    #[serde(default)]
    pub remote_storage_only: bool,
    #[serde(default = "default_android_auto_title_scroll")]
    pub android_auto_title_scroll: bool,
    #[serde(default)]
    pub logging: crate::logging::LoggingSettings,
    #[serde(default)]
    pub ai_notes: AiNotesSettings,
    #[serde(default)]
    pub catalog_export: CatalogExportSettings,
    #[serde(default)]
    pub tonality_analysis: crate::TonalityAnalysisMode,
}

impl Default for SettingsSnapshot {
    fn default() -> Self {
        Self {
            theme: ThemePreference::System,
            accent_color: "#d6b16a".into(),
            track_table: default_track_table_settings(),
            album_track_table: default_album_track_table_settings(),
            playlist_track_table: default_playlist_track_table_settings(),
            playback: PlaybackPreferences::default(),
            auto_sync_on_startup: false,
            remote_storage_only: false,
            android_auto_title_scroll: default_android_auto_title_scroll(),
            logging: crate::logging::LoggingSettings::default(),
            ai_notes: AiNotesSettings::default(),
            catalog_export: CatalogExportSettings::default(),
            tonality_analysis: crate::TonalityAnalysisMode::default(),
        }
    }
}
