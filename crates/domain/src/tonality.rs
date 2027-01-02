use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum TonalityAnalysisMode {
    None,
    #[default]
    Simple,
    NeuralTcn,
    NeuralCqt,
    Detailed,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TonalityEffectiveTier {
    #[default]
    None,
    Simple,
    NeuralTcn,
    NeuralCqt,
    DetailedStub,
    Detailed,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TonalityAnalysisStatus {
    #[default]
    Idle,
    Analyzing,
    Ready,
    Error,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum TonalityMode {
    Major,
    Minor,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TonalityCategory {
    #[default]
    Home,
    Dominant,
    Subdominant,
    Mediant,
    Distant,
    Ambiguous,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TonalityKey {
    /// Pitch class 0..=11 (0 = C, 1 = C♯/D♭, ..., 11 = B).
    pub pitch_class: u8,
    pub mode: TonalityMode,
    /// Position 0..=11 clockwise on the Circle of Fifths (0 = C/a, 1 = G/e, ..., 9 = E♭/c, 11 = F/d).
    pub circle_index: u8,
    /// Full classical label with Unicode accidentals (e.g., "C minor", "E♭ major").
    pub label: String,
    /// Compact label for pills/ribbons (e.g., "C min", "E♭ maj").
    pub short_label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TonalitySegment {
    pub start_ms: u64,
    pub end_ms: u64,
    #[serde(default)]
    pub key: Option<TonalityKey>,
    pub roman_numeral: String,
    pub relation_label: String,
    pub category: TonalityCategory,
    /// Confidence in 0.0..=1.0.
    pub confidence: f32,
    /// Reserved for Tier 3 score-aligned measure labels (e.g., "m. 59").
    #[serde(default)]
    pub measure: Option<String>,
    /// Reserved for Tier 3 score-aligned formal section labels.
    #[serde(default)]
    pub section: Option<String>,
    /// Reserved for Tier 3 score-aligned chord / Roman numeral progression.
    #[serde(default)]
    pub chord: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TonalityChordEvent {
    pub start_ms: u64,
    pub end_ms: u64,
    pub measure: String,
    pub chord: String,
    #[serde(default)]
    pub key_label: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TonalitySnapshot {
    pub track_id: String,
    #[serde(default)]
    pub requested_mode: TonalityAnalysisMode,
    #[serde(default)]
    pub effective_tier: TonalityEffectiveTier,
    #[serde(default)]
    pub status: TonalityAnalysisStatus,
    pub analyzed_ms: u64,
    pub duration_ms: u64,
    #[serde(default)]
    pub home_key: Option<TonalityKey>,
    #[serde(default)]
    pub home_key_source: Option<String>,
    #[serde(default)]
    pub era_profile: Option<String>,
    #[serde(default)]
    pub tuning_cents: f32,
    #[serde(default = "default_tuning_hz")]
    pub tuning_hz: f32,
    #[serde(default)]
    pub tuning_label: Option<String>,
    #[serde(default)]
    pub is_baroque_repertoire: bool,
    #[serde(default)]
    pub baroque_pitch_semitones: u8,
    #[serde(default)]
    pub score_source: Option<String>,
    #[serde(default)]
    pub segments: Vec<TonalitySegment>,
    #[serde(default)]
    pub chord_events: Vec<TonalityChordEvent>,
    #[serde(default)]
    pub stub_notice: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
}

fn default_tuning_hz() -> f32 {
    440.0
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TonalityMetadataHint {
    pub title: Option<String>,
    pub work: Option<String>,
    pub movement: Option<String>,
    pub composer: Option<String>,
    #[serde(default)]
    pub catalog: Option<String>,
    pub genre: Option<String>,
    pub year: Option<String>,
    pub key_tag: Option<String>,
    #[serde(default)]
    pub manual_home_key: Option<TonalityKey>,
    #[serde(default)]
    pub manual_baroque_pitch_semitones: Option<u8>,
}
