use serde::{Deserialize, Serialize};

fn default_include_remote_tracks() -> bool {
    true
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AiLibraryTaskMode {
    #[default]
    GeneratePlaylist,
    Query,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AiLibraryRequest {
    #[serde(default)]
    pub mode: AiLibraryTaskMode,
    pub prompt: String,
    #[serde(default)]
    pub target_track_count: Option<u32>,
    #[serde(default)]
    pub max_duration_minutes: Option<u32>,
    #[serde(default = "default_include_remote_tracks")]
    pub include_remote_tracks: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AiLibraryTrackPick {
    pub track_id: String,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AiLibraryResponse {
    pub mode: AiLibraryTaskMode,
    pub answer: String,
    #[serde(default)]
    pub playlist_name: Option<String>,
    #[serde(default)]
    pub playlist_description: Option<String>,
    #[serde(default)]
    pub picks: Vec<AiLibraryTrackPick>,
    #[serde(default)]
    pub matched_album_ids: Vec<String>,
    pub source_label: String,
    #[serde(default)]
    pub model_id: Option<String>,
    pub total_catalog_tracks: u64,
    pub sent_catalog_tracks: u64,
    pub was_prefiltered: bool,
    pub dropped_invalid_ids: u32,
}
