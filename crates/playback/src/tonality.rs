//! Real-time classical key and tonality analysis.
//!
//! - **Simple (Tier 1 + 2)**: Metadata-prior guided DSP using a Symphonia background
//!   decoder, Hann-windowed `realfft` bass-weighted chromagram, circular-mean tuning
//!   estimation (with Baroque A=415 Hz / transposition anchoring), Albrecht-Shanahan
//!   classical key profiles, and a 24-state music-theoretic Viterbi HMM.
//! - **Detailed (Tier 3)**: Stubbed score-alignment entry point that gracefully falls
//!   back to Simple (Tier 1 + 2) until score alignment packs are added.
//!
//! This module always runs on background worker threads and never touches real-time
//! audio render callbacks or SQLite.

use std::{
    f32::consts::PI,
    fs::File,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use aria_domain::{
    TonalityAnalysisMode, TonalityAnalysisStatus, TonalityCategory, TonalityEffectiveTier,
    TonalityKey, TonalityMetadataHint, TonalityMode, TonalitySegment, TonalitySnapshot,
};
use realfft::RealFftPlanner;
use symphonia::{
    core::{
        audio::SampleBuffer,
        codecs::{DecoderOptions, CODEC_TYPE_NULL},
        errors::Error as SymphoniaError,
        formats::FormatOptions,
        io::MediaSourceStream,
        meta::MetadataOptions,
        probe::Hint,
    },
    default::{get_codecs, get_probe},
};

const FFT_SIZE: usize = 4096;
const SUB_BINS_PER_SEMITONE: usize = 3;
const CHROMA_FINE_BINS: usize = 12 * SUB_BINS_PER_SEMITONE;
const FRAMES_PER_SECOND: usize = 4;
const MIN_FREQ_HZ: f32 = 65.41; // C2
const MAX_FREQ_HZ: f32 = 3520.0; // A7
const BASS_CUTOFF_HZ: f32 = 261.63; // C4
const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(300);
const MIN_SEGMENT_DURATION_MS: u64 = 5_000;
const BRIEF_RETURN_MERGE_MS: u64 = 8_500;
const CHROMA_SMOOTH_RADIUS_FRAMES: usize = 18; // 9s triangular window (~4.5s FWHM) at 4 Hz

/// Albrecht & Shanahan (2013) classical major key profile (C..B).
const MAJOR_PROFILE: [f32; 12] = [
    0.238, 0.006, 0.111, 0.006, 0.137, 0.094, 0.016, 0.214, 0.009, 0.080, 0.008, 0.081,
];

/// Albrecht & Shanahan (2013) classical minor key profile (c..b).
const MINOR_PROFILE: [f32; 12] = [
    0.220, 0.006, 0.104, 0.123, 0.019, 0.103, 0.012, 0.214, 0.062, 0.022, 0.061, 0.052,
];

const MAJOR_NAMES: [&str; 12] = [
    "C", "D♭", "D", "E♭", "E", "F", "F♯", "G", "A♭", "A", "B♭", "B",
];

const MINOR_NAMES: [&str; 12] = [
    "C", "C♯", "D", "D♯", "E", "F", "F♯", "G", "G♯", "A", "B♭", "B",
];

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EraTuningParams {
    pub close_transition_penalty: f32,
    pub distant_transition_penalty: f32,
    pub ambiguity_corr_floor: f32,
    pub ambiguity_margin_floor: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TonalityTuningParams {
    pub baroque_classical: EraTuningParams,
    pub romantic: EraTuningParams,
    pub post_tonal: EraTuningParams,
    pub standard: EraTuningParams,
    /// Triangular chroma smoothing half-window at 4 Hz (`18` => 9 s total window).
    pub chroma_smooth_radius_frames: usize,
    /// Frame aggregation stride before Viterbi (`1` = 4 Hz, `2` = 2 Hz, `4` = 1 Hz).
    pub viterbi_step_frames: usize,
    /// Fractional discount `[0.0, 0.5]` on transition penalty when returning to `home_key`.
    pub home_return_discount: f32,
    pub home_bias_manual: f32,
    pub home_bias_movement: f32,
    pub home_bias_work: f32,
    pub related_bias_manual: f32,
    pub related_bias_movement: f32,
    pub related_bias_work: f32,
    pub min_segment_duration_ms: u64,
    pub brief_return_merge_ms: u64,
    pub brief_return_margin_cap: f32,
    /// Maximum duration (ms) of a short `A -> B -> C` transitional bridge segment to absorb (`0` disables).
    pub bridge_merge_ms: u64,
    pub bridge_margin_cap: f32,
    /// Half-window (in 4 Hz frames) for local boundary refinement on lightly-smoothed chroma (`0` disables).
    pub boundary_refine_radius_frames: usize,
}

impl TonalityTuningParams {
    /// Original pre-tuning v1 baseline parameters (kept for reproducible before/after benchmarking).
    pub const fn baseline_v1() -> Self {
        Self {
            baroque_classical: EraTuningParams {
                close_transition_penalty: 2.10,
                distant_transition_penalty: 3.60,
                ambiguity_corr_floor: 0.34,
                ambiguity_margin_floor: 0.025,
            },
            romantic: EraTuningParams {
                close_transition_penalty: 1.65,
                distant_transition_penalty: 2.75,
                ambiguity_corr_floor: 0.36,
                ambiguity_margin_floor: 0.028,
            },
            post_tonal: EraTuningParams {
                close_transition_penalty: 1.75,
                distant_transition_penalty: 2.90,
                ambiguity_corr_floor: 0.52,
                ambiguity_margin_floor: 0.060,
            },
            standard: EraTuningParams {
                close_transition_penalty: 1.85,
                distant_transition_penalty: 3.20,
                ambiguity_corr_floor: 0.36,
                ambiguity_margin_floor: 0.030,
            },
            chroma_smooth_radius_frames: CHROMA_SMOOTH_RADIUS_FRAMES,
            viterbi_step_frames: 1,
            home_return_discount: 0.0,
            home_bias_manual: 0.095,
            home_bias_movement: 0.075,
            home_bias_work: 0.035,
            related_bias_manual: 0.025,
            related_bias_movement: 0.020,
            related_bias_work: 0.025,
            min_segment_duration_ms: MIN_SEGMENT_DURATION_MS,
            brief_return_merge_ms: BRIEF_RETURN_MERGE_MS,
            brief_return_margin_cap: 0.14,
            bridge_merge_ms: 0,
            bridge_margin_cap: 0.14,
            boundary_refine_radius_frames: 0,
        }
    }

    /// Cross-validated tuned defaults calibrated against human-annotated When-in-Rome scores
    /// (`examples/tonality_tune.rs`), reducing false-positive key switches by ~48% while
    /// improving MIREX weighted accuracy and exact key accuracy.
    pub const fn tuned_v2() -> Self {
        Self {
            baroque_classical: EraTuningParams {
                close_transition_penalty: 4.50,
                distant_transition_penalty: 6.75,
                ambiguity_corr_floor: 0.34,
                ambiguity_margin_floor: 0.025,
            },
            romantic: EraTuningParams {
                close_transition_penalty: 4.15,
                distant_transition_penalty: 6.85,
                ambiguity_corr_floor: 0.36,
                ambiguity_margin_floor: 0.028,
            },
            post_tonal: EraTuningParams {
                close_transition_penalty: 4.35,
                distant_transition_penalty: 7.20,
                ambiguity_corr_floor: 0.52,
                ambiguity_margin_floor: 0.060,
            },
            standard: EraTuningParams {
                close_transition_penalty: 4.30,
                distant_transition_penalty: 6.80,
                ambiguity_corr_floor: 0.36,
                ambiguity_margin_floor: 0.030,
            },
            chroma_smooth_radius_frames: CHROMA_SMOOTH_RADIUS_FRAMES,
            viterbi_step_frames: 1,
            home_return_discount: 0.24,
            home_bias_manual: 0.105,
            home_bias_movement: 0.085,
            home_bias_work: 0.035,
            related_bias_manual: 0.025,
            related_bias_movement: 0.020,
            related_bias_work: 0.025,
            min_segment_duration_ms: MIN_SEGMENT_DURATION_MS,
            brief_return_merge_ms: 26_000,
            brief_return_margin_cap: 0.26,
            bridge_merge_ms: 13_000,
            bridge_margin_cap: 0.18,
            boundary_refine_radius_frames: 0,
        }
    }

    pub fn for_era(&self, era: EraProfile) -> EraTuningParams {
        match era {
            EraProfile::BaroqueClassical => self.baroque_classical,
            EraProfile::Romantic => self.romantic,
            EraProfile::PostTonal => self.post_tonal,
            EraProfile::Standard => self.standard,
        }
    }
}

impl Default for TonalityTuningParams {
    fn default() -> Self {
        Self::tuned_v2()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EraProfile {
    BaroqueClassical,
    Romantic,
    PostTonal,
    Standard,
}

impl EraProfile {
    pub fn label(self) -> &'static str {
        match self {
            Self::BaroqueClassical => "Baroque / Classical",
            Self::Romantic => "Romantic / Impressionist",
            Self::PostTonal => "20th-c / Post-tonal",
            Self::Standard => "Standard tonal",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HomeKeyConfidence {
    /// Explicit user-selected home key override from the Circle of Fifths.
    Manual,
    /// Explicit track/movement tag or movement title key.
    MovementOrTag,
    /// Parent work title key (inner movements may be in a closely related key).
    WorkLevel,
}

#[derive(Debug, Clone)]
pub struct CachedTonalityFeatures {
    pub(crate) fine_frames: Vec<[f32; CHROMA_FINE_BINS]>,
    pub(crate) frame_energies: Vec<f32>,
    pub(crate) tuning_cos_sum: f64,
    pub(crate) tuning_sin_sum: f64,
    pub(crate) duration_ms: u64,
    pub(crate) raw_ml: Option<crate::tonality_features::RawMlFeatures>,
}

impl CachedTonalityFeatures {
    pub fn duration_ms(&self) -> u64 {
        self.duration_ms
    }

    pub fn with_raw_ml(mut self, raw_ml: crate::tonality_features::RawMlFeatures) -> Self {
        self.raw_ml = Some(raw_ml);
        self
    }
}

#[derive(Debug, Clone)]
pub struct ParsedMetadataPriors {
    pub home_key: Option<TonalityKey>,
    pub home_key_source: Option<String>,
    pub home_key_confidence: Option<HomeKeyConfidence>,
    pub era: EraProfile,
    /// True only for Baroque repertoire where A=415 Hz (-1 semitone) pitch is plausible.
    /// Prevents Classical/Beethoven inner movements in mediant keys (e.g. E major inside a
    /// C major sonata) from being falsely shifted +1 semitone onto F major.
    pub allow_baroque_pitch: bool,
    /// Optional explicit user toggle for Baroque historical pitch:
    /// `Some(0)` = modern A=440 Hz, `Some(1)` = A≈415 Hz, `Some(2)` = French Baroque A≈392 Hz,
    /// `None` = auto.
    pub manual_baroque_pitch_semitones: Option<u8>,
    /// True only for vocal / Lieder / opera / choral repertoire where singing a piece
    /// transposed by ±2..±5 semitones from the published key is standard practice.
    /// Prevents instrumental works (e.g. piano impromptus, sonatas, symphonies) from being
    /// falsely pitch-rotated when a file carries a wrong KEY tag.
    pub allow_vocal_transposition: bool,
}

/// Reserved stub structure for future Tier 3 score-aligned packs (e.g., When-in-Rome / DCML).
#[derive(Debug, Clone)]
pub struct DetailedScorePackStub {
    pub pack_id: String,
}

/// Construct a canonical `TonalityKey` with Unicode accidentals and Circle-of-Fifths index.
pub fn make_key(pitch_class: u8, mode: TonalityMode) -> TonalityKey {
    let pc = pitch_class % 12;
    let circle_index = match mode {
        TonalityMode::Major => ((pc as usize * 7) % 12) as u8,
        TonalityMode::Minor => ((((pc as usize) + 3) * 7) % 12) as u8,
    };
    let (label, short_label) = match mode {
        TonalityMode::Major => (
            format!("{} major", MAJOR_NAMES[pc as usize]),
            format!("{} maj", MAJOR_NAMES[pc as usize]),
        ),
        TonalityMode::Minor => (
            format!("{} minor", MINOR_NAMES[pc as usize]),
            format!("{} min", MINOR_NAMES[pc as usize]),
        ),
    };
    TonalityKey {
        pitch_class: pc,
        mode,
        circle_index,
        label,
        short_label,
    }
}

fn state_to_key(state: usize) -> TonalityKey {
    if state < 12 {
        make_key(state as u8, TonalityMode::Major)
    } else {
        make_key((state - 12) as u8, TonalityMode::Minor)
    }
}

fn key_to_state(key: &TonalityKey) -> usize {
    match key.mode {
        TonalityMode::Major => (key.pitch_class % 12) as usize,
        TonalityMode::Minor => 12 + (key.pitch_class % 12) as usize,
    }
}

fn signed_fifths_distance(from_idx: u8, to_idx: u8) -> i8 {
    let mut diff = ((to_idx as i16 - from_idx as i16).rem_euclid(12)) as i8;
    if diff > 6 {
        diff -= 12;
    }
    diff
}

/// Compute Roman numeral, descriptive relation, and semantic color category relative to `home`.
pub fn describe_key_relation(
    home: &TonalityKey,
    local: &TonalityKey,
) -> (String, String, TonalityCategory) {
    let semitones = (local.pitch_class + 12 - home.pitch_class) % 12;
    let fifths = signed_fifths_distance(home.circle_index, local.circle_index);

    if semitones == 0 && local.mode == home.mode {
        let roman = if home.mode == TonalityMode::Major {
            "I"
        } else {
            "i"
        };
        return (
            roman.into(),
            "Tonic (Home)".into(),
            TonalityCategory::Home,
        );
    }

    if semitones == 0 && local.mode != home.mode {
        return match local.mode {
            TonalityMode::Major => (
                "I".into(),
                "Parallel major".into(),
                TonalityCategory::Home,
            ),
            TonalityMode::Minor => (
                "i".into(),
                "Parallel minor".into(),
                TonalityCategory::Home,
            ),
        };
    }

    // Relative major / minor share circle_index
    if fifths == 0 && local.mode != home.mode {
        return match (home.mode, local.mode) {
            (TonalityMode::Minor, TonalityMode::Major) => (
                "III".into(),
                "Relative major".into(),
                TonalityCategory::Mediant,
            ),
            (TonalityMode::Major, TonalityMode::Minor) => (
                "vi".into(),
                "Relative minor".into(),
                TonalityCategory::Mediant,
            ),
            _ => unreachable!(),
        };
    }

    let roman = roman_numeral_for_interval(home.mode, semitones, local.mode);
    let relation = match (home.mode, semitones, local.mode) {
        (_, 7, TonalityMode::Major) => "Dominant",
        (_, 7, TonalityMode::Minor) => "Dominant minor",
        (_, 5, TonalityMode::Major) => "Subdominant",
        (_, 5, TonalityMode::Minor) => "Subdominant minor",
        (TonalityMode::Major, 2, TonalityMode::Minor) => "Supertonic",
        (TonalityMode::Major, 4, TonalityMode::Minor) => "Mediant",
        (TonalityMode::Minor, 8, TonalityMode::Major) => "Submediant",
        (TonalityMode::Minor, 10, TonalityMode::Major) => "Subtonic",
        (TonalityMode::Major, 8, TonalityMode::Major) => "Flat submediant",
        (TonalityMode::Major, 3, TonalityMode::Major) => "Flat mediant",
        (TonalityMode::Major, 10, TonalityMode::Major) => "Flat subtonic",
        (_, 1, TonalityMode::Major) => "Neapolitan",
        _ if fifths.abs() <= 2 => "Closely related",
        _ => "Distant key",
    };

    // Consistent cross-track harmonic role based on semitone distance from the tonic,
    // so V/v, IV/ii, and III/vi map identically in both major- and minor-key tracks.
    let category = match semitones {
        0 => TonalityCategory::Home,
        7 => TonalityCategory::Dominant,
        2 | 5 => TonalityCategory::Subdominant,
        3 | 4 | 8 | 9 => TonalityCategory::Mediant,
        _ => TonalityCategory::Distant,
    };

    (roman.into(), relation.into(), category)
}

fn roman_numeral_for_interval(
    home_mode: TonalityMode,
    semitones: u8,
    local_mode: TonalityMode,
) -> &'static str {
    let major = local_mode == TonalityMode::Major;
    match (home_mode, semitones, major) {
        (_, 0, true) => "I",
        (_, 0, false) => "i",
        (_, 1, true) => "♭II",
        (_, 1, false) => "♭ii",
        (_, 2, true) => "II",
        (_, 2, false) => "ii",
        (TonalityMode::Minor, 3, true) => "III",
        (TonalityMode::Minor, 3, false) => "iii",
        (TonalityMode::Major, 3, true) => "♭III",
        (TonalityMode::Major, 3, false) => "♭iii",
        (_, 4, true) => "III",
        (_, 4, false) => "iii",
        (_, 5, true) => "IV",
        (_, 5, false) => "iv",
        (_, 6, true) => "♯IV",
        (_, 6, false) => "♯iv",
        (_, 7, true) => "V",
        (_, 7, false) => "v",
        (TonalityMode::Minor, 8, true) => "VI",
        (TonalityMode::Minor, 8, false) => "vi",
        (TonalityMode::Major, 8, true) => "♭VI",
        (TonalityMode::Major, 8, false) => "♭vi",
        (_, 9, true) => "VI",
        (_, 9, false) => "vi",
        (TonalityMode::Minor, 10, true) => "VII",
        (TonalityMode::Minor, 10, false) => "vii",
        (TonalityMode::Major, 10, true) => "♭VII",
        (TonalityMode::Major, 10, false) => "♭vii",
        (_, 11, true) => "VII",
        (_, 11, false) => "vii",
        _ => "—",
    }
}

/// Extract Tier 1 (home key) and Tier 2 (composer / era) priors from classical track metadata.
pub fn parse_metadata_priors(hint: &TonalityMetadataHint) -> ParsedMetadataPriors {
    let era = classify_era(
        hint.composer.as_deref(),
        hint.year.as_deref(),
        hint.genre.as_deref(),
    );
    let allow_baroque_pitch = is_baroque_pitch_repertoire(
        hint.composer.as_deref(),
        hint.year.as_deref(),
        hint.genre.as_deref(),
    );
    let allow_vocal_transposition = is_vocal_or_lieder_repertoire(hint);
    let manual_baroque_pitch_semitones = hint.manual_baroque_pitch_semitones.map(|s| s.min(2));

    if let Some(ref manual_key) = hint.manual_home_key {
        return ParsedMetadataPriors {
            home_key: Some(manual_key.clone()),
            home_key_source: Some("Manual".into()),
            home_key_confidence: Some(HomeKeyConfidence::Manual),
            era,
            allow_baroque_pitch,
            manual_baroque_pitch_semitones,
            allow_vocal_transposition,
        };
    }

    if let Some(tag) = hint.key_tag.as_deref() {
        if let Some(key) = parse_key_tag(tag) {
            return ParsedMetadataPriors {
                home_key: Some(key),
                home_key_source: Some("Tag (KEY)".into()),
                home_key_confidence: Some(HomeKeyConfidence::MovementOrTag),
                era,
                allow_baroque_pitch,
                manual_baroque_pitch_semitones,
                allow_vocal_transposition,
            };
        }
    }

    if let Some(movement) = hint.movement.as_deref() {
        if let Some((after_colon, before_colon)) = split_work_and_movement_title(movement) {
            if let Some(key) = parse_key_from_classical_title(after_colon) {
                return ParsedMetadataPriors {
                    home_key: Some(key),
                    home_key_source: Some("Movement metadata".into()),
                    home_key_confidence: Some(HomeKeyConfidence::MovementOrTag),
                    era,
                    allow_baroque_pitch,
                    manual_baroque_pitch_semitones,
                    allow_vocal_transposition,
                };
            }
            if let Some(key) = parse_key_from_classical_title(before_colon) {
                return ParsedMetadataPriors {
                    home_key: Some(key),
                    home_key_source: Some("Work metadata".into()),
                    home_key_confidence: Some(HomeKeyConfidence::WorkLevel),
                    era,
                    allow_baroque_pitch,
                    manual_baroque_pitch_semitones,
                    allow_vocal_transposition,
                };
            }
        } else if let Some(key) = parse_key_from_classical_title(movement) {
            return ParsedMetadataPriors {
                home_key: Some(key),
                home_key_source: Some("Movement metadata".into()),
                home_key_confidence: Some(HomeKeyConfidence::MovementOrTag),
                era,
                allow_baroque_pitch,
                manual_baroque_pitch_semitones,
                allow_vocal_transposition,
            };
        }
    }

    if let Some(title) = hint.title.as_deref() {
        if let Some((after_colon, _before_colon)) = split_work_and_movement_title(title) {
            if let Some(key) = parse_key_from_classical_title(after_colon) {
                return ParsedMetadataPriors {
                    home_key: Some(key),
                    home_key_source: Some("Movement metadata".into()),
                    home_key_confidence: Some(HomeKeyConfidence::MovementOrTag),
                    era,
                    allow_baroque_pitch,
                    manual_baroque_pitch_semitones,
                    allow_vocal_transposition,
                };
            }
        }
    }

    if let Some(work) = hint.work.as_deref() {
        if let Some(key) = parse_key_from_classical_title(work) {
            return ParsedMetadataPriors {
                home_key: Some(key),
                home_key_source: Some("Work metadata".into()),
                home_key_confidence: Some(HomeKeyConfidence::WorkLevel),
                era,
                allow_baroque_pitch,
                manual_baroque_pitch_semitones,
                allow_vocal_transposition,
            };
        }
    }

    if let Some(title) = hint.title.as_deref() {
        if let Some(key) = parse_key_from_classical_title(title) {
            return ParsedMetadataPriors {
                home_key: Some(key),
                home_key_source: Some("Work metadata".into()),
                home_key_confidence: Some(HomeKeyConfidence::WorkLevel),
                era,
                allow_baroque_pitch,
                manual_baroque_pitch_semitones,
                allow_vocal_transposition,
            };
        }
    }

    ParsedMetadataPriors {
        home_key: None,
        home_key_source: None,
        home_key_confidence: None,
        era,
        allow_baroque_pitch,
        manual_baroque_pitch_semitones,
        allow_vocal_transposition,
    }
}

fn is_baroque_pitch_repertoire(
    composer: Option<&str>,
    year: Option<&str>,
    genre: Option<&str>,
) -> bool {
    let combined = format!(
        "{} {}",
        composer.unwrap_or_default().to_lowercase(),
        genre.unwrap_or_default().to_lowercase()
    );
    const BAROQUE_ONLY: &[&str] = &[
        "bach",
        "handel",
        "händel",
        "vivaldi",
        "scarlatti",
        "telemann",
        "purcell",
        "monteverdi",
        "corelli",
        "rameau",
        "couperin",
        "pergolesi",
        "buxtehude",
        "lully",
        "schütz",
        "schutz",
        "baroque",
    ];
    if BAROQUE_ONLY.iter().any(|kw| combined.contains(kw)) {
        return true;
    }
    if let Some(y_str) = year {
        if let Some(y) = extract_four_digit_year(y_str) {
            if (1600..=1759).contains(&y) {
                return true;
            }
        }
    }
    false
}

/// Returns `true` only when metadata indicates vocal / Lieder / solo song repertoire where
/// performing a piece transposed by ±2..±5 semitones for voice range is standard practice.
fn is_vocal_or_lieder_repertoire(hint: &TonalityMetadataHint) -> bool {
    let combined = format!(
        "{} {} {} {}",
        hint.genre.as_deref().unwrap_or_default().to_lowercase(),
        hint.work.as_deref().unwrap_or_default().to_lowercase(),
        hint.title.as_deref().unwrap_or_default().to_lowercase(),
        hint.movement.as_deref().unwrap_or_default().to_lowercase(),
    );

    // Explicit instrumental works whose titles contain vocal words ("Songs Without Words",
    // Bach's "Goldberg Variations: Aria", etc.) must never be treated as vocal transpositions.
    const INSTRUMENTAL_EXCLUSIONS: &[&str] = &[
        "lieder ohne worte",
        "lied ohne worte",
        "songs without words",
        "song without words",
        "goldberg variations",
        "goldberg-variationen",
        "goldberg variationen",
    ];
    if INSTRUMENTAL_EXCLUSIONS
        .iter()
        .any(|phrase| contains_word_phrase(&combined, phrase))
    {
        return false;
    }

    const VOCAL_PHRASES: &[&str] = &[
        // Genres, forms, and voice classifications
        "vocal",
        "lieder",
        "lied",
        "art song",
        "art songs",
        "song cycle",
        "liederzyklus",
        "liederkreis",
        "song",
        "songs",
        "chanson",
        "chansons",
        "mélodie",
        "melodie",
        "mélodies",
        "melodies",
        "gesang",
        "gesänge",
        "gesange",
        "wiegenlied",
        "aria",
        "arias",
        "arie",
        "arien",
        "opera",
        "opéra",
        "recitative",
        "recitativo",
        "rezitativ",
        "ave maria",
        "voice",
        "voices",
        "soprano",
        "sopran",
        "mezzo-soprano",
        "mezzosoprano",
        "contralto",
        "countertenor",
        "tenor",
        "baritone",
        "bariton",
        "bass-baritone",
        "gesangsstimme",
        "singstimme",
        // Canonical Lieder cycles whose movement titles often omit "Lied" / "Song"
        "winterreise",
        "schöne müllerin",
        "schone mullerin",
        "schwanengesang",
        "dichterliebe",
        "frauenliebe",
        "wesendonck",
        "kindertotenlieder",
        "rückert-lieder",
        "ruckert-lieder",
        "knaben wunderhorn",
        "vier letzte lieder",
        "an die ferne geliebte",
        "erlkönig",
        "erlkonig",
        "gretchen am spinnrade",
        "spanisches liederbuch",
        "italienisches liederbuch",
    ];

    VOCAL_PHRASES
        .iter()
        .any(|phrase| contains_word_phrase(&combined, phrase))
}

fn contains_word_phrase(haystack: &str, needle: &str) -> bool {
    let mut start = 0usize;
    while let Some(rel) = haystack[start..].find(needle) {
        let idx = start + rel;
        let end = idx + needle.len();
        let left_ok = haystack[..idx]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphabetic());
        let right_ok = haystack[end..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphabetic());
        if left_ok && right_ok {
            return true;
        }
        start = end;
    }
    false
}

/// If a classical track string combines work and movement with `:` (e.g.,
/// `"Serenade in G, K. 525: II. Romance (Andante)"`), return `(movement_part, work_part)`.
fn split_work_and_movement_title(text: &str) -> Option<(&str, &str)> {
    let idx = text.rfind(':')?;
    let before = text[..idx].trim();
    let after = text[idx + 1..].trim();
    if before.is_empty() || after.is_empty() {
        return None;
    }
    Some((after, before))
}

fn classify_era(composer: Option<&str>, year: Option<&str>, genre: Option<&str>) -> EraProfile {
    let combined = format!(
        "{} {}",
        composer.unwrap_or_default().to_lowercase(),
        genre.unwrap_or_default().to_lowercase()
    );

    const POST_TONAL: &[&str] = &[
        "schoenberg",
        "schönberg",
        "webern",
        "berg",
        "boulez",
        "stockhausen",
        "xenakis",
        "ligeti",
        "penderecki",
        "cage",
        "babbitt",
        "carter",
        "ferneyhough",
        "atonal",
        "serial",
    ];
    if POST_TONAL.iter().any(|kw| combined.contains(kw)) {
        return EraProfile::PostTonal;
    }

    const BAROQUE_CLASSICAL: &[&str] = &[
        "bach",
        "handel",
        "händel",
        "vivaldi",
        "scarlatti",
        "telemann",
        "purcell",
        "monteverdi",
        "corelli",
        "rameau",
        "couperin",
        "pergolesi",
        "haydn",
        "mozart",
        "gluck",
        "boccherini",
        "clementi",
        "beethoven",
        "baroque",
    ];
    if BAROQUE_CLASSICAL.iter().any(|kw| combined.contains(kw)) {
        return EraProfile::BaroqueClassical;
    }

    const ROMANTIC: &[&str] = &[
        "schubert",
        "schumann",
        "chopin",
        "brahms",
        "mendelssohn",
        "liszt",
        "wagner",
        "bruckner",
        "mahler",
        "tchaikovsky",
        "dvorak",
        "dvořák",
        "rachmaninoff",
        "rachmaninov",
        "sibelius",
        "elgar",
        "strauss",
        "debussy",
        "ravel",
        "scriabin",
        "faure",
        "fauré",
        "franck",
        "saint-saens",
        "saint-saëns",
        "berlioz",
        "verdi",
        "puccini",
        "grieg",
        "mussorgsky",
        "rimsky",
        "borodin",
        "bizet",
        "smetana",
        "prokofiev",
        "shostakovich",
        "bartok",
        "bartók",
        "romantic",
        "impressionist",
    ];
    if ROMANTIC.iter().any(|kw| combined.contains(kw)) {
        return EraProfile::Romantic;
    }

    if let Some(y_str) = year {
        if let Some(y) = extract_four_digit_year(y_str) {
            if (1600..=1825).contains(&y) {
                return EraProfile::BaroqueClassical;
            }
            if (1826..=1920).contains(&y) {
                return EraProfile::Romantic;
            }
        }
    }

    EraProfile::Standard
}

fn extract_four_digit_year(raw: &str) -> Option<u32> {
    let bytes = raw.as_bytes();
    for window in bytes.windows(4) {
        if window.iter().all(|b| b.is_ascii_digit()) {
            if let Ok(s) = std::str::from_utf8(window) {
                if let Ok(y) = s.parse::<u32>() {
                    if (1500..=2100).contains(&y) {
                        return Some(y);
                    }
                }
            }
        }
    }
    None
}

/// Parse standalone key tag strings such as "Cm", "C minor", "Eb", "F# min", "A♭ major".
pub fn parse_key_tag(raw: &str) -> Option<TonalityKey> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    parse_key_phrase(trimmed)
}

/// Parse classical title phrases containing "in C minor", "in E-flat major", "in F♯ minor", etc.
pub fn parse_key_from_classical_title(title: &str) -> Option<TonalityKey> {
    let lower = title.to_lowercase();
    let markers = [" in ", " en ", " in\u{a0}"];
    for marker in markers {
        let mut search_start = 0;
        while let Some(pos) = lower[search_start..].find(marker) {
            let after_idx = search_start + pos + marker.len();
            let slice = &title[after_idx..];
            if let Some(key) = parse_key_phrase_prefix(slice) {
                return Some(key);
            }
            search_start = after_idx;
        }
    }
    None
}

fn parse_key_phrase(text: &str) -> Option<TonalityKey> {
    parse_key_phrase_prefix(text)
}

fn parse_key_phrase_prefix(text: &str) -> Option<TonalityKey> {
    let trimmed = text.trim_start();
    let mut chars = trimmed.chars();
    let letter = chars.next()?;
    let base_pc: i8 = match letter {
        'C' | 'c' => 0,
        'D' | 'd' => 2,
        'E' | 'e' => 4,
        'F' | 'f' => 5,
        'G' | 'g' => 7,
        'A' | 'a' => 9,
        'B' | 'b' => 11,
        _ => return None,
    };

    let rest = chars.as_str();
    let (accidental, rest_after_acc) = parse_accidental_prefix(rest);
    let rest_trimmed = rest_after_acc.trim_start();

    // Check mode token ("major", "maj", "minor", "min", "m", "dur", "moll")
    let lower_rest = rest_trimmed.to_lowercase();
    let mode = if starts_with_word(&lower_rest, "minor")
        || starts_with_word(&lower_rest, "min")
        || starts_with_word(&lower_rest, "moll")
        || (rest_after_acc.starts_with('m')
            && rest_after_acc
                .chars()
                .nth(1)
                .is_none_or(|c| !c.is_ascii_alphabetic()))
    {
        TonalityMode::Minor
    } else if starts_with_word(&lower_rest, "major")
        || starts_with_word(&lower_rest, "maj")
        || starts_with_word(&lower_rest, "dur")
    {
        TonalityMode::Major
    } else if rest_trimmed.is_empty()
        || rest_trimmed.starts_with(',')
        || rest_trimmed.starts_with('(')
        || rest_trimmed.starts_with('[')
        || rest_trimmed.starts_with('-')
    {
        // Bare key tag like "Eb" or "c" (only accept bare key if standalone tag or uppercase)
        if letter.is_ascii_lowercase() && accidental == 0 && !rest_trimmed.is_empty() {
            return None;
        }
        if letter.is_ascii_lowercase() {
            TonalityMode::Minor
        } else {
            TonalityMode::Major
        }
    } else {
        return None;
    };

    let pc = (base_pc + accidental).rem_euclid(12) as u8;
    let mut key = make_key(pc, mode);
    // Preserve explicit enharmonic spelling from the title/tag (e.g. "in E-flat minor"
    // stays "E♭ minor" instead of the standard Circle-of-Fifths default "D♯ minor").
    if accidental != 0 {
        let letter_upper = letter.to_ascii_uppercase();
        let acc_sym = if accidental > 0 { "♯" } else { "♭" };
        let spelled = format!("{letter_upper}{acc_sym}");
        match mode {
            TonalityMode::Major => {
                key.label = format!("{spelled} major");
                key.short_label = format!("{spelled} maj");
            }
            TonalityMode::Minor => {
                key.label = format!("{spelled} minor");
                key.short_label = format!("{spelled} min");
            }
        }
    }
    Some(key)
}

fn parse_accidental_prefix(rest: &str) -> (i8, &str) {
    if let Some(after) = rest.strip_prefix('♯').or_else(|| rest.strip_prefix('#')) {
        return (1, after);
    }
    if let Some(after) = rest.strip_prefix('♭') {
        return (-1, after);
    }
    let lower = rest.to_lowercase();
    for (prefix, delta) in [
        ("-sharp", 1),
        (" sharp", 1),
        ("sharp", 1),
        ("-flat", -1),
        (" flat", -1),
        ("flat", -1),
        ("is", 1), // German Fis/Cis in tags
    ] {
        if lower.starts_with(prefix) {
            let after = &rest[prefix.len()..];
            if after.chars().next().is_none_or(|c| !c.is_ascii_alphabetic()) {
                return (delta, after);
            }
        }
    }
    // ASCII 'b' flat directly after note letter (e.g. "Eb major", "Bb min", "Ab")
    if let Some(after) = rest.strip_prefix('b') {
        if after
            .chars()
            .next()
            .is_none_or(|c| c.is_whitespace() || c == 'm' || c == ',' || c == '(' || c == '-')
        {
            return (-1, after);
        }
    }
    (0, rest)
}

fn starts_with_word(lower: &str, word: &str) -> bool {
    if !lower.starts_with(word) {
        return false;
    }
    lower[word.len()..]
        .chars()
        .next()
        .is_none_or(|c| !c.is_ascii_alphabetic())
}

/// Stubbed Tier 3 score-alignment pack resolver.
/// Returns `None` until symbolic score alignment packs (e.g., When-in-Rome / DCML) are integrated.
pub fn try_load_detailed_score_pack_stub(
    _hint: &TonalityMetadataHint,
) -> Option<DetailedScorePackStub> {
    None
}

/// Build an initial immediate snapshot before audio decoding finishes (so UI can show parsed
/// metadata home key and "Analyzing..." right away).
pub fn initial_snapshot(
    track_id: &str,
    duration_ms: u64,
    mode: TonalityAnalysisMode,
    hint: &TonalityMetadataHint,
) -> TonalitySnapshot {
    if mode == TonalityAnalysisMode::None {
        return TonalitySnapshot {
            track_id: track_id.to_string(),
            requested_mode: TonalityAnalysisMode::None,
            effective_tier: TonalityEffectiveTier::None,
            status: TonalityAnalysisStatus::Idle,
            analyzed_ms: 0,
            duration_ms,
            ..Default::default()
        };
    }

    let priors = parse_metadata_priors(hint);
    let effective_tier = match mode {
        TonalityAnalysisMode::Simple => TonalityEffectiveTier::Simple,
        TonalityAnalysisMode::NeuralTcn => TonalityEffectiveTier::NeuralTcn,
        TonalityAnalysisMode::NeuralCqt => TonalityEffectiveTier::NeuralCqt,
        TonalityAnalysisMode::Detailed => TonalityEffectiveTier::Detailed,
        TonalityAnalysisMode::None => TonalityEffectiveTier::None,
    };

    let (initial_home_key, initial_home_source) = if matches!(
        priors.home_key_confidence,
        Some(HomeKeyConfidence::Manual | HomeKeyConfidence::MovementOrTag)
    ) {
        (priors.home_key, priors.home_key_source)
    } else {
        (None, None)
    };

    TonalitySnapshot {
        track_id: track_id.to_string(),
        requested_mode: mode,
        effective_tier,
        status: TonalityAnalysisStatus::Analyzing,
        analyzed_ms: 0,
        duration_ms,
        home_key: initial_home_key,
        home_key_source: initial_home_source,
        era_profile: Some(priors.era.label().into()),
        tuning_cents: 0.0,
        tuning_hz: 440.0,
        tuning_label: None,
        is_baroque_repertoire: priors.allow_baroque_pitch,
        baroque_pitch_semitones: priors.manual_baroque_pitch_semitones.unwrap_or(0),
        score_source: None,
        segments: Vec::new(),
        chord_events: Vec::new(),
        stub_notice: None,
        error: None,
    }
}

/// Analyze an audio file in the requested mode (without a score pack), streaming progressive snapshots.
pub fn analyze_audio_file<F>(
    track_id: &str,
    path: &Path,
    duration_ms_hint: u64,
    mode: TonalityAnalysisMode,
    hint: &TonalityMetadataHint,
    cancel: &AtomicBool,
    on_progress: F,
) -> TonalitySnapshot
where
    F: FnMut(TonalitySnapshot),
{
    analyze_audio_file_with_score(
        track_id,
        path,
        duration_ms_hint,
        mode,
        hint,
        None,
        cancel,
        on_progress,
    )
}

/// Analyze an audio file in the requested mode.
/// When `mode == Detailed` and `score_input` is provided, aligns decoded audio to the symbolic
/// RomanText score via Banded DTW; if no score is available or alignment confidence is too low,
/// falls back cleanly to Simple (Tier 1+2) analysis.
#[allow(clippy::too_many_arguments)]
pub fn analyze_audio_file_with_score<F>(
    track_id: &str,
    path: &Path,
    duration_ms_hint: u64,
    mode: TonalityAnalysisMode,
    hint: &TonalityMetadataHint,
    score_input: Option<&crate::score_align::ScoreSourceInput>,
    cancel: &AtomicBool,
    on_progress: F,
) -> TonalitySnapshot
where
    F: FnMut(TonalitySnapshot),
{
    let owned = score_input.cloned();
    analyze_audio_file_with_score_provider(
        track_id,
        path,
        duration_ms_hint,
        mode,
        hint,
        move || owned,
        cancel,
        on_progress,
    )
}

/// Analyze an audio file while resolving the optional Detailed score source concurrently.
/// Audio decoding and live Simple progress start immediately at `t = 0`, and `resolve_score`
/// is invoked once frames are decoded so network lookups never freeze the UI at `0:00`.
#[allow(clippy::too_many_arguments)]
pub fn analyze_audio_file_with_score_provider<S, F>(
    track_id: &str,
    path: &Path,
    duration_ms_hint: u64,
    mode: TonalityAnalysisMode,
    hint: &TonalityMetadataHint,
    resolve_score: S,
    cancel: &AtomicBool,
    on_progress: F,
) -> TonalitySnapshot
where
    S: FnOnce() -> Option<crate::score_align::ScoreSourceInput>,
    F: FnMut(TonalitySnapshot),
{
    analyze_audio_file_with_score_provider_and_features(
        track_id,
        path,
        duration_ms_hint,
        mode,
        hint,
        resolve_score,
        cancel,
        on_progress,
    )
    .0
}

/// Same as `analyze_audio_file_with_score_provider`, also returning the decoded chroma features
/// so manual home-key overrides can recompute Simple analysis instantaneously without re-decoding.
#[allow(clippy::too_many_arguments)]
pub fn analyze_audio_file_with_score_provider_and_features<S, F>(
    track_id: &str,
    path: &Path,
    duration_ms_hint: u64,
    mode: TonalityAnalysisMode,
    hint: &TonalityMetadataHint,
    resolve_score: S,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> (TonalitySnapshot, Option<CachedTonalityFeatures>)
where
    S: FnOnce() -> Option<crate::score_align::ScoreSourceInput>,
    F: FnMut(TonalitySnapshot),
{
    if mode == TonalityAnalysisMode::None {
        return (initial_snapshot(track_id, duration_ms_hint, mode, hint), None);
    }

    let priors = parse_metadata_priors(hint);
    if matches!(
        mode,
        TonalityAnalysisMode::NeuralTcn | TonalityAnalysisMode::NeuralCqt
    ) {
        let target_tier = match mode {
            TonalityAnalysisMode::NeuralTcn => TonalityEffectiveTier::NeuralTcn,
            TonalityAnalysisMode::NeuralCqt => TonalityEffectiveTier::NeuralCqt,
            _ => unreachable!(),
        };
        return match crate::tonality_features::decode_audio_with_ml_features(
            path,
            duration_ms_hint,
            cancel,
        ) {
            Ok((mut cached, raw_ml)) => {
                if cancel.load(Ordering::Relaxed) {
                    return (
                        initial_snapshot(track_id, duration_ms_hint, TonalityAnalysisMode::None, hint),
                        None,
                    );
                }
                cached.raw_ml = Some(raw_ml);
                let snap = build_neural_snapshot_from_cached(track_id, mode, &priors, &cached);
                (snap, Some(cached))
            }
            Err(err) => {
                if cancel.load(Ordering::Relaxed) {
                    return (
                        initial_snapshot(track_id, duration_ms_hint, TonalityAnalysisMode::None, hint),
                        None,
                    );
                }
                (
                    error_snapshot(
                        track_id,
                        duration_ms_hint,
                        mode,
                        target_tier,
                        &priors,
                        None,
                        format!("Could not decode audio for neural tonality analysis: {err}"),
                    ),
                    None,
                )
            }
        };
    }

    let fallback_tier = match mode {
        TonalityAnalysisMode::Simple
        | TonalityAnalysisMode::NeuralTcn
        | TonalityAnalysisMode::NeuralCqt
        | TonalityAnalysisMode::Detailed => TonalityEffectiveTier::Simple,
        TonalityAnalysisMode::None => TonalityEffectiveTier::None,
    };
    let fallback_notice: Option<String> = None;

    let file = match File::open(path) {
        Ok(f) => f,
        Err(err) => {
            return (
                error_snapshot(
                    track_id,
                    duration_ms_hint,
                    mode,
                    fallback_tier,
                    &priors,
                    fallback_notice,
                    format!("Could not open audio file for tonality analysis: {err}"),
                ),
                None,
            );
        }
    };

    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut format_hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        if !ext.is_empty() {
            format_hint.with_extension(ext);
        }
    }

    let probed = match get_probe().format(
        &format_hint,
        mss,
        &FormatOptions::default(),
        &MetadataOptions::default(),
    ) {
        Ok(p) => p,
        Err(err) => {
            return (
                error_snapshot(
                    track_id,
                    duration_ms_hint,
                    mode,
                    fallback_tier,
                    &priors,
                    fallback_notice,
                    format!("Unsupported audio container for tonality analysis: {err}"),
                ),
                None,
            );
        }
    };

    let mut format_reader = probed.format;
    let Some(track) = format_reader
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
    else {
        return (
            error_snapshot(
                track_id,
                duration_ms_hint,
                mode,
                fallback_tier,
                &priors,
                fallback_notice,
                "No decodable audio stream found.".into(),
            ),
            None,
        );
    };

    let track_id_num = track.id;
    let source_sr = track.codec_params.sample_rate.unwrap_or(44_100).max(8_000);
    let decimation = compute_decimation(source_sr);
    let eff_sr = source_sr / decimation;
    let hop_samples = (eff_sr as usize / FRAMES_PER_SECOND).max(512);

    let probed_duration_ms = track
        .codec_params
        .n_frames
        .map(|frames| ((frames as f64 / source_sr as f64) * 1000.0).round() as u64)
        .unwrap_or(0);
    let total_duration_ms = if duration_ms_hint > 0 {
        duration_ms_hint
    } else {
        probed_duration_ms
    };

    let mut decoder = match get_codecs().make(&track.codec_params, &DecoderOptions::default()) {
        Ok(d) => d,
        Err(err) => {
            return (
                error_snapshot(
                    track_id,
                    total_duration_ms,
                    mode,
                    fallback_tier,
                    &priors,
                    fallback_notice,
                    format!("Unsupported audio codec for tonality analysis: {err}"),
                ),
                None,
            );
        }
    };

    let mut extractor = FrameExtractor::new(eff_sr);
    let mut sample_buf: Option<SampleBuffer<f32>> = None;
    let mut dec_acc = 0.0f32;
    let mut dec_count = 0usize;
    let mut mono_ring: Vec<f32> = Vec::with_capacity(FFT_SIZE * 2);
    let mut fine_frames: Vec<[f32; CHROMA_FINE_BINS]> = Vec::new();
    let mut frame_energies: Vec<f32> = Vec::new();
    let mut tuning_cos_sum = 0.0f64;
    let mut tuning_sin_sum = 0.0f64;
    let mut last_emit = Instant::now();

    loop {
        if cancel.load(Ordering::Relaxed) {
            return (
            initial_snapshot(track_id, total_duration_ms, TonalityAnalysisMode::None, hint),
            None,
        );
        }

        let packet = match format_reader.next_packet() {
            Ok(pkt) => pkt,
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(SymphoniaError::ResetRequired) => {
                decoder.reset();
                continue;
            }
            Err(_) => break,
        };

        if packet.track_id() != track_id_num {
            continue;
        }

        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(SymphoniaError::DecodeError(_)) => continue,
            Err(_) => break,
        };

        let spec = *decoded.spec();
        let channels = spec.channels.count().max(1);
        let frames = decoded.frames();
        if frames == 0 {
            continue;
        }

        let needed = frames * channels;
        let buf = sample_buf.get_or_insert_with(|| SampleBuffer::<f32>::new(decoded.capacity() as u64, spec));
        if buf.len() < needed {
            *buf = SampleBuffer::<f32>::new(decoded.capacity() as u64, spec);
        }
        buf.copy_interleaved_ref(decoded);
        let interleaved = &buf.samples()[..needed];

        for frame_slice in interleaved.chunks_exact(channels) {
            let mut mono = 0.0f32;
            for &s in frame_slice {
                mono += s;
            }
            mono /= channels as f32;

            dec_acc += mono;
            dec_count += 1;
            if dec_count == decimation as usize {
                mono_ring.push(dec_acc / decimation as f32);
                dec_acc = 0.0;
                dec_count = 0;
            }
        }

        let step_needed = hop_samples.max(FFT_SIZE);
        while mono_ring.len() >= step_needed {
            let (fine, energy, t_cos, t_sin) = extractor.process_frame(&mono_ring[..FFT_SIZE]);
            fine_frames.push(fine);
            frame_energies.push(energy);
            tuning_cos_sum += t_cos;
            tuning_sin_sum += t_sin;
            mono_ring.drain(..hop_samples);
        }

        if fine_frames.len() >= 12 && last_emit.elapsed() >= PROGRESS_EMIT_INTERVAL {
            let analyzed_ms =
                ((fine_frames.len() as u64) * 1000) / (FRAMES_PER_SECOND as u64);
            let effective_total = total_duration_ms.max(analyzed_ms);
            let default_params = TonalityTuningParams::default();
            let partial = build_snapshot_from_frames(
                track_id,
                mode,
                fallback_tier,
                TonalityAnalysisStatus::Analyzing,
                analyzed_ms,
                effective_total,
                &priors,
                fallback_notice.clone(),
                &fine_frames,
                &frame_energies,
                tuning_cos_sum,
                tuning_sin_sum,
                &default_params,
            );
            on_progress(partial);
            last_emit = Instant::now();
        }
    }

    if cancel.load(Ordering::Relaxed) {
        return (
            initial_snapshot(track_id, total_duration_ms, TonalityAnalysisMode::None, hint),
            None,
        );
    }

    let analyzed_ms = ((fine_frames.len() as u64) * 1000) / (FRAMES_PER_SECOND as u64);
    let final_duration_ms = total_duration_ms.max(analyzed_ms);

    // Attempt Tier 3 Banded DTW score alignment when Detailed mode has a resolved RomanText score
    let mut final_fallback_notice = fallback_notice;
    if mode == TonalityAnalysisMode::Detailed {
        let score_input = resolve_score();
        if cancel.load(Ordering::Relaxed) {
            return (
            initial_snapshot(track_id, total_duration_ms, TonalityAnalysisMode::None, hint),
            None,
        );
        }
        let parsed_score = score_input.and_then(|src| {
            crate::score_align::parse_romantext(&src.romantext)
                .map(|parsed| (src.source_label, parsed))
        });

        if let Some((source_label, parsed)) = parsed_score {
            let fine_cents = if tuning_cos_sum.hypot(tuning_sin_sum) > 1e-6 {
                let angle = tuning_sin_sum.atan2(tuning_cos_sum);
                ((angle / (2.0 * std::f64::consts::PI)) * 100.0) as f32
            } else {
                0.0
            };
            let chroma_frames: Vec<[f32; 12]> = fine_frames
                .iter()
                .map(|fine| fold_fine_to_chroma(fine, fine_cents))
                .collect();

            if let Some(aligned) = crate::score_align::align_audio_to_score(
                &chroma_frames,
                &frame_energies,
                final_duration_ms,
                fine_cents,
                priors.era == EraProfile::BaroqueClassical,
                priors.allow_vocal_transposition,
                &parsed,
            ) {
                let cached = CachedTonalityFeatures {
                    fine_frames,
                    frame_energies,
                    tuning_cos_sum,
                    tuning_sin_sum,
                    duration_ms: final_duration_ms,
                    raw_ml: None,
                };
                return (
                    TonalitySnapshot {
                        track_id: track_id.to_string(),
                        requested_mode: mode,
                        effective_tier: TonalityEffectiveTier::Detailed,
                        status: TonalityAnalysisStatus::Ready,
                        analyzed_ms: final_duration_ms,
                        duration_ms: final_duration_ms,
                        home_key: Some(aligned.home_key),
                        home_key_source: Some(format!("Score ({source_label})")),
                        era_profile: Some(priors.era.label().into()),
                        tuning_cents: aligned.tuning_cents,
                        tuning_hz: aligned.tuning_hz,
                        tuning_label: aligned.tuning_label,
                        is_baroque_repertoire: priors.allow_baroque_pitch,
                        baroque_pitch_semitones: if !priors.allow_baroque_pitch {
                            0
                        } else if (aligned.tuning_cents + 200.0).abs() < 45.0 {
                            2
                        } else if (aligned.tuning_cents + 100.0).abs() < 45.0 {
                            1
                        } else {
                            0
                        },
                        score_source: Some(source_label),
                        segments: aligned.segments,
                        chord_events: aligned.chord_events,
                        stub_notice: None,
                        error: None,
                    },
                    Some(cached),
                );
            }

            final_fallback_notice = Some(format!(
                "Score source ({source_label}) did not align confidently with this recording — using Simple live analysis."
            ));
        } else {
            final_fallback_notice = Some(
                "No score analysis source found for this piece — using Simple live analysis."
                    .into(),
            );
        }
    }

    let default_params = TonalityTuningParams::default();
    let snapshot = build_snapshot_from_frames(
        track_id,
        mode,
        fallback_tier,
        TonalityAnalysisStatus::Ready,
        final_duration_ms,
        final_duration_ms,
        &priors,
        final_fallback_notice,
        &fine_frames,
        &frame_energies,
        tuning_cos_sum,
        tuning_sin_sum,
        &default_params,
    );
    let cached = CachedTonalityFeatures {
        fine_frames,
        frame_energies,
        tuning_cos_sum,
        tuning_sin_sum,
        duration_ms: final_duration_ms,
        raw_ml: None,
    };
    (snapshot, Some(cached))
}

fn build_neural_snapshot_from_cached(
    track_id: &str,
    requested_mode: TonalityAnalysisMode,
    priors: &ParsedMetadataPriors,
    cached: &CachedTonalityFeatures,
) -> TonalitySnapshot {
    let default_params = TonalityTuningParams::default();
    let Some(ref raw_ml) = cached.raw_ml else {
        return build_snapshot_from_frames(
            track_id,
            requested_mode,
            TonalityEffectiveTier::Simple,
            TonalityAnalysisStatus::Ready,
            cached.duration_ms,
            cached.duration_ms,
            priors,
            Some("Cached ML features unavailable — using Simple analysis.".into()),
            &cached.fine_frames,
            &cached.frame_energies,
            cached.tuning_cos_sum,
            cached.tuning_sin_sum,
            &default_params,
        );
    };

    if cached.fine_frames.is_empty() {
        return build_snapshot_from_frames(
            track_id,
            requested_mode,
            match requested_mode {
                TonalityAnalysisMode::NeuralCqt => TonalityEffectiveTier::NeuralCqt,
                _ => TonalityEffectiveTier::NeuralTcn,
            },
            TonalityAnalysisStatus::Ready,
            cached.duration_ms,
            cached.duration_ms,
            priors,
            None,
            &cached.fine_frames,
            &cached.frame_energies,
            cached.tuning_cos_sum,
            cached.tuning_sin_sum,
            &default_params,
        );
    }

    let fine_cents = raw_ml.fine_cents;
    let mut chroma_frames: Vec<[f32; 12]> = cached
        .fine_frames
        .iter()
        .map(|fine| fold_fine_to_chroma(fine, fine_cents))
        .collect();
    let mut global_chroma = [0.0f32; 12];
    for (chroma, &rms) in chroma_frames.iter().zip(cached.frame_energies.iter()) {
        if rms > 0.002 {
            for (g, &c) in global_chroma.iter_mut().zip(chroma.iter()) {
                *g += c * rms;
            }
        }
    }
    normalize_chroma(&mut global_chroma);

    let profiles = normalized_key_profiles();
    let (semitone_correction, tuning_cents, tuning_hz, tuning_label) =
        resolve_tuning_anchor(&global_chroma, &profiles, priors, fine_cents);
    if semitone_correction != 0 {
        for chroma in &mut chroma_frames {
            rotate_chroma_in_place(chroma, semitone_correction);
        }
        rotate_chroma_in_place(&mut global_chroma, semitone_correction);
    }

    let extracted = raw_ml.fold_and_normalize(semitone_correction);
    let (effective_tier, neural_out) = match requested_mode {
        TonalityAnalysisMode::NeuralTcn => (
            TonalityEffectiveTier::NeuralTcn,
            crate::tonality_tcn::get_embedded_tcn().map(|model| {
                let input = crate::tonality_tcn::build_tcn_input(&extracted);
                let (k_lp, b_p) = model.forward(&input);
                (k_lp, b_p, model.viterbi_cfg)
            }),
        ),
        TonalityAnalysisMode::NeuralCqt => (
            TonalityEffectiveTier::NeuralCqt,
            crate::tonality_cqt::forward_cqt_onnx(&extracted.cqt_72)
                .map(|(k_lp, b_p)| (k_lp, b_p, crate::tonality_cqt::CQT_VITERBI_CONFIG)),
        ),
        _ => (
            TonalityEffectiveTier::Simple,
            Err("unsupported neural mode".into()),
        ),
    };

    match neural_out {
        Ok((key_log_probs, boundary_probs, viterbi_cfg)) => {
            let (mut resolved_home, home_source, effective_home_conf) =
                crate::tonality_tcn::resolve_neural_home_key(
                    &key_log_probs,
                    &boundary_probs,
                    &cached.frame_energies,
                    priors,
                    &viterbi_cfg,
                    cached.duration_ms,
                );
            let mut segments = crate::tonality_tcn::decode_neural_viterbi_segments(
                &key_log_probs,
                &boundary_probs,
                &resolved_home,
                effective_home_conf,
                &viterbi_cfg,
                cached.duration_ms,
            );
            apply_enharmonic_spelling_hint(&mut resolved_home, &mut segments, priors);
            TonalitySnapshot {
                track_id: track_id.to_string(),
                requested_mode,
                effective_tier,
                status: TonalityAnalysisStatus::Ready,
                analyzed_ms: cached.duration_ms,
                duration_ms: cached.duration_ms,
                home_key: Some(resolved_home),
                home_key_source: home_source,
                era_profile: Some(priors.era.label().into()),
                tuning_cents,
                tuning_hz,
                tuning_label,
                is_baroque_repertoire: priors.allow_baroque_pitch,
                baroque_pitch_semitones: if priors.allow_baroque_pitch
            && (1..=2).contains(&semitone_correction)
        {
            semitone_correction as u8
        } else {
            0
        },
                score_source: None,
                segments,
                chord_events: Vec::new(),
                stub_notice: None,
                error: None,
            }
        }
        Err(err) => build_snapshot_from_frames(
            track_id,
            requested_mode,
            TonalityEffectiveTier::Simple,
            TonalityAnalysisStatus::Ready,
            cached.duration_ms,
            cached.duration_ms,
            priors,
            Some(format!(
                "Neural tonality inference failed ({err}) — using Simple analysis."
            )),
            &cached.fine_frames,
            &cached.frame_energies,
            cached.tuning_cos_sum,
            cached.tuning_sin_sum,
            &default_params,
        ),
    }
}

/// Instantly recompute tonality analysis from cached decoded audio features using updated
/// metadata priors (e.g., when the user sets or resets the home key on the Circle of Fifths).
pub fn reanalyze_cached_features(
    track_id: &str,
    requested_mode: TonalityAnalysisMode,
    effective_tier: TonalityEffectiveTier,
    stub_notice: Option<String>,
    hint: &TonalityMetadataHint,
    cached: &CachedTonalityFeatures,
) -> TonalitySnapshot {
    if matches!(
        requested_mode,
        TonalityAnalysisMode::NeuralTcn | TonalityAnalysisMode::NeuralCqt
    ) && cached.raw_ml.is_some()
    {
        let priors = parse_metadata_priors(hint);
        return build_neural_snapshot_from_cached(track_id, requested_mode, &priors, cached);
    }

    let default_params = TonalityTuningParams::default();
    analyze_cached_features_with_params(
        track_id,
        requested_mode,
        effective_tier,
        stub_notice,
        hint,
        cached,
        &default_params,
    )
}

/// Recompute Simple tonality analysis from cached decoded audio features using explicit tuning parameters.
pub fn analyze_cached_features_with_params(
    track_id: &str,
    requested_mode: TonalityAnalysisMode,
    effective_tier: TonalityEffectiveTier,
    stub_notice: Option<String>,
    hint: &TonalityMetadataHint,
    cached: &CachedTonalityFeatures,
    params: &TonalityTuningParams,
) -> TonalitySnapshot {
    let priors = parse_metadata_priors(hint);
    build_snapshot_from_frames(
        track_id,
        requested_mode,
        effective_tier,
        TonalityAnalysisStatus::Ready,
        cached.duration_ms,
        cached.duration_ms,
        &priors,
        stub_notice,
        &cached.fine_frames,
        &cached.frame_energies,
        cached.tuning_cos_sum,
        cached.tuning_sin_sum,
        params,
    )
}

/// Decode an audio file once into `CachedTonalityFeatures` for offline benchmarking and tuning.
pub fn decode_audio_features(
    path: &Path,
    duration_ms_hint: u64,
    cancel: &AtomicBool,
) -> Result<CachedTonalityFeatures, String> {
    let file = File::open(path).map_err(|e| format!("open failed: {e}"))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut format_hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        if !ext.is_empty() {
            format_hint.with_extension(ext);
        }
    }

    let probed = get_probe()
        .format(
            &format_hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|e| format!("probe failed: {e}"))?;

    let mut format_reader = probed.format;
    let track = format_reader
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        .ok_or_else(|| "no audio stream".to_string())?;

    let track_id_num = track.id;
    let source_sr = track.codec_params.sample_rate.unwrap_or(44_100).max(8_000);
    let decimation = compute_decimation(source_sr);
    let eff_sr = source_sr / decimation;
    let hop_samples = (eff_sr as usize / FRAMES_PER_SECOND).max(512);

    let probed_duration_ms = track
        .codec_params
        .n_frames
        .map(|frames| ((frames as f64 / source_sr as f64) * 1000.0).round() as u64)
        .unwrap_or(0);
    let total_duration_ms = if duration_ms_hint > 0 {
        duration_ms_hint
    } else {
        probed_duration_ms
    };

    let mut decoder = get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .map_err(|e| format!("decoder init failed: {e}"))?;

    let mut extractor = FrameExtractor::new(eff_sr);
    let mut sample_buf: Option<SampleBuffer<f32>> = None;
    let mut dec_acc = 0.0f32;
    let mut dec_count = 0usize;
    let mut mono_ring: Vec<f32> = Vec::with_capacity(FFT_SIZE * 2);
    let mut fine_frames: Vec<[f32; CHROMA_FINE_BINS]> = Vec::new();
    let mut frame_energies: Vec<f32> = Vec::new();
    let mut tuning_cos_sum = 0.0f64;
    let mut tuning_sin_sum = 0.0f64;

    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        let packet = match format_reader.next_packet() {
            Ok(pkt) => pkt,
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(SymphoniaError::ResetRequired) => {
                decoder.reset();
                continue;
            }
            Err(_) => break,
        };
        if packet.track_id() != track_id_num {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(SymphoniaError::DecodeError(_)) => continue,
            Err(_) => break,
        };
        let spec = *decoded.spec();
        let channels = spec.channels.count().max(1);
        let frames = decoded.frames();
        if frames == 0 {
            continue;
        }
        let needed = frames * channels;
        let buf = sample_buf
            .get_or_insert_with(|| SampleBuffer::<f32>::new(decoded.capacity() as u64, spec));
        if buf.len() < needed {
            *buf = SampleBuffer::<f32>::new(decoded.capacity() as u64, spec);
        }
        buf.copy_interleaved_ref(decoded);
        let interleaved = &buf.samples()[..needed];

        for frame_slice in interleaved.chunks_exact(channels) {
            let mut mono = 0.0f32;
            for &s in frame_slice {
                mono += s;
            }
            mono /= channels as f32;

            dec_acc += mono;
            dec_count += 1;
            if dec_count == decimation as usize {
                mono_ring.push(dec_acc / decimation as f32);
                dec_acc = 0.0;
                dec_count = 0;
            }
        }

        let step_needed = hop_samples.max(FFT_SIZE);
        while mono_ring.len() >= step_needed {
            let (fine, energy, t_cos, t_sin) = extractor.process_frame(&mono_ring[..FFT_SIZE]);
            fine_frames.push(fine);
            frame_energies.push(energy);
            tuning_cos_sum += t_cos;
            tuning_sin_sum += t_sin;
            mono_ring.drain(..hop_samples);
        }
    }

    let analyzed_ms = ((fine_frames.len() as u64) * 1000) / (FRAMES_PER_SECOND as u64);
    Ok(CachedTonalityFeatures {
        fine_frames,
        frame_energies,
        tuning_cos_sum,
        tuning_sin_sum,
        duration_ms: total_duration_ms.max(analyzed_ms),
        raw_ml: None,
    })
}

/// Align pre-decoded audio features against a parsed RomanText score.
pub fn align_cached_features_to_score(
    hint: &TonalityMetadataHint,
    cached: &CachedTonalityFeatures,
    parsed: &crate::score_align::ParsedRomanTextScore,
) -> Option<crate::score_align::AlignedScoreResult> {
    let priors = parse_metadata_priors(hint);
    let fine_cents = if cached.tuning_cos_sum.hypot(cached.tuning_sin_sum) > 1e-6 {
        let angle = cached.tuning_sin_sum.atan2(cached.tuning_cos_sum);
        ((angle / (2.0 * std::f64::consts::PI)) * 100.0) as f32
    } else {
        0.0
    };
    let chroma_frames: Vec<[f32; 12]> = cached
        .fine_frames
        .iter()
        .map(|fine| fold_fine_to_chroma(fine, fine_cents))
        .collect();
    crate::score_align::align_audio_to_score(
        &chroma_frames,
        &cached.frame_energies,
        cached.duration_ms,
        fine_cents,
        priors.era == EraProfile::BaroqueClassical,
        priors.allow_vocal_transposition,
        parsed,
    )
}

fn compute_decimation(sample_rate: u32) -> u32 {
    if sample_rate > 140_000 {
        4
    } else if sample_rate > 64_000 {
        2
    } else {
        1
    }
}

fn error_snapshot(
    track_id: &str,
    duration_ms: u64,
    requested_mode: TonalityAnalysisMode,
    effective_tier: TonalityEffectiveTier,
    priors: &ParsedMetadataPriors,
    stub_notice: Option<String>,
    error: String,
) -> TonalitySnapshot {
    TonalitySnapshot {
        track_id: track_id.to_string(),
        requested_mode,
        effective_tier,
        status: TonalityAnalysisStatus::Error,
        analyzed_ms: 0,
        duration_ms,
        home_key: priors.home_key.clone(),
        home_key_source: priors.home_key_source.clone(),
        era_profile: Some(priors.era.label().into()),
        tuning_cents: 0.0,
        tuning_hz: 440.0,
        tuning_label: None,
        is_baroque_repertoire: priors.allow_baroque_pitch,
        baroque_pitch_semitones: priors.manual_baroque_pitch_semitones.unwrap_or(0),
        score_source: None,
        segments: Vec::new(),
        chord_events: Vec::new(),
        stub_notice,
        error: Some(error),
    }
}

struct FrameExtractor {
    fft: std::sync::Arc<dyn realfft::RealToComplex<f32>>,
    window: Vec<f32>,
    input: Vec<f32>,
    spectrum: Vec<realfft::num_complex::Complex<f32>>,
    scratch: Vec<realfft::num_complex::Complex<f32>>,
    /// Precomputed (fft_bin, fine_bin_f32, weight) triples for fast chroma folding.
    bin_map: Vec<(usize, usize, f32, usize, f32)>,
    sample_rate: u32,
}

impl FrameExtractor {
    fn new(sample_rate: u32) -> Self {
        let mut planner = RealFftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(FFT_SIZE);
        let input = fft.make_input_vec();
        let spectrum = fft.make_output_vec();
        let scratch = fft.make_scratch_vec();

        let window: Vec<f32> = (0..FFT_SIZE)
            .map(|i| 0.5 * (1.0 - (2.0 * PI * i as f32 / (FFT_SIZE - 1) as f32).cos()))
            .collect();

        let mut bin_map = Vec::new();
        let half = FFT_SIZE / 2;
        for bin in 1..half {
            let freq = (bin as f32) * (sample_rate as f32) / (FFT_SIZE as f32);
            if !(MIN_FREQ_HZ..=MAX_FREQ_HZ).contains(&freq) {
                continue;
            }
            // MIDI note relative to C (A4 = 440 Hz = MIDI 69)
            let midi = 69.0 + 12.0 * (freq / 440.0).log2();
            let fine_pos = (midi * SUB_BINS_PER_SEMITONE as f32).rem_euclid(CHROMA_FINE_BINS as f32);
            let idx0 = (fine_pos.floor() as usize) % CHROMA_FINE_BINS;
            let idx1 = (idx0 + 1) % CHROMA_FINE_BINS;
            let frac = fine_pos - fine_pos.floor();

            // Weight bass fundamentals higher to anchor tonic/root, taper high overtones
            let bass_boost = if freq <= BASS_CUTOFF_HZ { 1.65 } else { 1.0 };
            let high_taper = if freq > 1800.0 {
                (1.0 - ((freq - 1800.0) / (MAX_FREQ_HZ - 1800.0)) * 0.55).max(0.45)
            } else {
                1.0
            };
            let w = bass_boost * high_taper;
            bin_map.push((bin, idx0, w * (1.0 - frac), idx1, w * frac));
        }

        Self {
            fft,
            window,
            input,
            spectrum,
            scratch,
            bin_map,
            sample_rate,
        }
    }

    fn process_frame(&mut self, samples: &[f32]) -> ([f32; CHROMA_FINE_BINS], f32, f64, f64) {
        let mut energy = 0.0f32;
        for i in 0..FFT_SIZE {
            let s = samples[i];
            energy += s * s;
            self.input[i] = s * self.window[i];
        }
        let rms = (energy / FFT_SIZE as f32).sqrt();

        if self
            .fft
            .process_with_scratch(&mut self.input, &mut self.spectrum, &mut self.scratch)
            .is_err()
        {
            return ([0.0; CHROMA_FINE_BINS], rms, 0.0, 0.0);
        }

        let mut fine = [0.0f32; CHROMA_FINE_BINS];
        for &(bin, idx0, w0, idx1, w1) in &self.bin_map {
            let c = self.spectrum[bin];
            // Log-compressed magnitude reduces single-harmonic dominance
            let mag = (1.0 + (c.re * c.re + c.im * c.im).sqrt()).ln();
            fine[idx0] += mag * w0;
            fine[idx1] += mag * w1;
        }

        // Accumulate tuning offset from local spectral peaks in [110 Hz, 1760 Hz]
        let mut t_cos = 0.0f64;
        let mut t_sin = 0.0f64;
        let min_peak_bin = ((110.0 * FFT_SIZE as f32) / self.sample_rate as f32).ceil() as usize;
        let max_peak_bin = (((1760.0 * FFT_SIZE as f32) / self.sample_rate as f32).floor() as usize)
            .min(self.spectrum.len().saturating_sub(2));

        if rms > 0.002 && max_peak_bin > min_peak_bin + 1 {
            for b in (min_peak_bin.max(1))..max_peak_bin {
                let m_prev = self.spectrum[b - 1].norm_sqr();
                let m_curr = self.spectrum[b].norm_sqr();
                let m_next = self.spectrum[b + 1].norm_sqr();
                if m_curr > m_prev && m_curr > m_next && m_curr > 1e-4 {
                    // Parabolic interpolation for sub-bin peak frequency accuracy
                    let denom = m_prev - 2.0 * m_curr + m_next;
                    let delta = if denom.abs() > 1e-12 {
                        0.5 * (m_prev - m_next) / denom
                    } else {
                        0.0
                    }
                    .clamp(-0.5, 0.5);
                    let freq = ((b as f64) + delta as f64) * (self.sample_rate as f64) / (FFT_SIZE as f64);
                    let midi = 69.0 + 12.0 * (freq / 440.0).log2();
                    let frac_semitone = midi - midi.round(); // in [-0.5, 0.5]
                    let angle = frac_semitone * 2.0 * std::f64::consts::PI;
                    let weight = (m_curr as f64).sqrt();
                    t_cos += weight * angle.cos();
                    t_sin += weight * angle.sin();
                }
            }
        }

        (fine, rms, t_cos, t_sin)
    }
}

#[allow(clippy::too_many_arguments)]
fn build_snapshot_from_frames(
    track_id: &str,
    requested_mode: TonalityAnalysisMode,
    effective_tier: TonalityEffectiveTier,
    status: TonalityAnalysisStatus,
    analyzed_ms: u64,
    duration_ms: u64,
    priors: &ParsedMetadataPriors,
    stub_notice: Option<String>,
    fine_frames: &[[f32; CHROMA_FINE_BINS]],
    frame_energies: &[f32],
    tuning_cos_sum: f64,
    tuning_sin_sum: f64,
    params: &TonalityTuningParams,
) -> TonalitySnapshot {
    if fine_frames.is_empty() {
        return TonalitySnapshot {
            track_id: track_id.to_string(),
            requested_mode,
            effective_tier,
            status,
            analyzed_ms,
            duration_ms,
            home_key: priors.home_key.clone(),
            home_key_source: priors.home_key_source.clone(),
            era_profile: Some(priors.era.label().into()),
            tuning_cents: 0.0,
            tuning_hz: 440.0,
            tuning_label: None,
            is_baroque_repertoire: priors.allow_baroque_pitch,
            baroque_pitch_semitones: priors.manual_baroque_pitch_semitones.unwrap_or(0),
            score_source: None,
            segments: Vec::new(),
            chord_events: Vec::new(),
            stub_notice,
            error: None,
        };
    }

    // 1. Estimate fractional semitone tuning offset from circular mean
    let fine_cents = if tuning_cos_sum.hypot(tuning_sin_sum) > 1e-6 {
        let angle = tuning_sin_sum.atan2(tuning_cos_sum); // [-pi, pi]
        ((angle / (2.0 * std::f64::consts::PI)) * 100.0) as f32
    } else {
        0.0
    };

    // 2. Fold 36-bin fine chroma -> tuned 12-bin chroma frames
    let mut chroma_frames: Vec<[f32; 12]> = fine_frames
        .iter()
        .map(|fine| fold_fine_to_chroma(fine, fine_cents))
        .collect();

    // 3. Global energy-weighted average chroma
    let mut global_chroma = [0.0f32; 12];
    for (chroma, &rms) in chroma_frames.iter().zip(frame_energies.iter()) {
        if rms > 0.002 {
            for (g, &c) in global_chroma.iter_mut().zip(chroma.iter()) {
                *g += c * rms;
            }
        }
    }
    normalize_chroma(&mut global_chroma);

    // 4. Tier 1 tuning / Baroque pitch / transposition anchoring when home key is known
    let profiles = normalized_key_profiles();
    let (semitone_correction, tuning_cents, tuning_hz, tuning_label) = resolve_tuning_anchor(
        &global_chroma,
        &profiles,
        priors,
        fine_cents,
    );

    if semitone_correction != 0 {
        for chroma in &mut chroma_frames {
            rotate_chroma_in_place(chroma, semitone_correction);
        }
        rotate_chroma_in_place(&mut global_chroma, semitone_correction);
    }

    // 5. Resolve effective movement home key from boundary-weighted audio chroma + metadata priors.
    //    For multi-movement works (WorkLevel key), never force the parent work key onto an inner
    //    movement (e.g., Mozart K. 525 II Romance in C major inside a G major Serenade).
    let (mut resolved_home, home_source, effective_home_conf) = resolve_movement_home_key(
        &chroma_frames,
        frame_energies,
        &global_chroma,
        &profiles,
        priors,
        status == TonalityAnalysisStatus::Ready,
    );

    // 6. Smooth chroma frames with a triangular window so multi-chord phrases aggregate into
    //    stable key areas rather than flipping per chord
    let smoothed = smooth_chroma_frames(
        &chroma_frames,
        frame_energies,
        params.chroma_smooth_radius_frames,
    );

    // 7. Run 24-state music-theoretic Viterbi HMM anchored on this movement's home key
    let mut segments = infer_segments_viterbi(
        &chroma_frames,
        &smoothed,
        frame_energies,
        &profiles,
        &resolved_home,
        effective_home_conf,
        priors.era,
        analyzed_ms,
        params,
    );
    apply_enharmonic_spelling_hint(&mut resolved_home, &mut segments, priors);

    TonalitySnapshot {
        track_id: track_id.to_string(),
        requested_mode,
        effective_tier,
        status,
        analyzed_ms,
        duration_ms,
        home_key: Some(resolved_home),
        home_key_source: home_source,
        era_profile: Some(priors.era.label().into()),
        tuning_cents,
        tuning_hz,
        tuning_label,
        is_baroque_repertoire: priors.allow_baroque_pitch,
        baroque_pitch_semitones: if priors.allow_baroque_pitch
            && (1..=2).contains(&semitone_correction)
        {
            semitone_correction as u8
        } else {
            0
        },
        score_source: None,
        segments,
        chord_events: Vec::new(),
        stub_notice,
        error: None,
    }
}

fn weighted_chroma_slice(
    frames: &[[f32; 12]],
    energies: &[f32],
    start: usize,
    end: usize,
) -> Option<[f32; 12]> {
    let mut acc = [0.0f32; 12];
    let mut total_w = 0.0f32;
    for (chroma, &rms) in frames[start..end].iter().zip(energies[start..end].iter()) {
        if rms > 0.002 {
            for (g, &c) in acc.iter_mut().zip(chroma.iter()) {
                *g += c * rms;
            }
            total_w += rms;
        }
    }
    if total_w <= 1e-6 {
        return None;
    }
    normalize_chroma(&mut acc);
    Some(acc)
}

fn resolve_movement_home_key(
    chroma_frames: &[[f32; 12]],
    frame_energies: &[f32],
    global_chroma: &[f32; 12],
    profiles: &[[f32; 12]; 24],
    priors: &ParsedMetadataPriors,
    is_complete: bool,
) -> (TonalityKey, Option<String>, Option<HomeKeyConfidence>) {
    let n = chroma_frames.len();
    let boundary_len = (n / 5).clamp(16, 96).min(n); // ~20% up to 24 s
    let opening = weighted_chroma_slice(chroma_frames, frame_energies, 0, boundary_len);
    let closing = if is_complete && n >= 24 {
        weighted_chroma_slice(chroma_frames, frame_energies, n - boundary_len, n)
    } else {
        None
    };

    // Combine global + opening + closing chroma to strongly anchor the movement's actual tonic
    let mut movement_chroma = [0.0f32; 12];
    match (opening, closing) {
        (Some(open), Some(close)) => {
            for i in 0..12 {
                movement_chroma[i] = 0.50 * global_chroma[i] + 0.25 * open[i] + 0.25 * close[i];
            }
        }
        (Some(open), None) => {
            for i in 0..12 {
                movement_chroma[i] = 0.65 * global_chroma[i] + 0.35 * open[i];
            }
        }
        _ => {
            movement_chroma = *global_chroma;
        }
    }
    normalize_chroma(&mut movement_chroma);

    let (audio_best_state, audio_best_corr) = best_key_state(&movement_chroma, profiles);

    match (&priors.home_key, priors.home_key_confidence) {
        // Explicit user override from Circle of Fifths: always honor it directly.
        (Some(manual_key), Some(HomeKeyConfidence::Manual)) => (
            manual_key.clone(),
            Some("Manual".into()),
            Some(HomeKeyConfidence::Manual),
        ),

        // Explicit movement key or per-track KEY tag: trust it unless audio overwhelmingly contradicts it
        // (guards against rippers that stamp the work's key into TKEY on every movement).
        (Some(meta_key), Some(HomeKeyConfidence::MovementOrTag)) => {
            let meta_state = key_to_state(meta_key);
            let meta_corr = pearson_corr(&movement_chroma, &profiles[meta_state]);
            if audio_best_state != meta_state
                && audio_best_corr - meta_corr >= 0.20
                && meta_corr < 0.45
            {
                let audio_key = state_to_key(audio_best_state);
                (
                    audio_key,
                    Some("Audio (movement)".into()),
                    Some(HomeKeyConfidence::MovementOrTag),
                )
            } else {
                (
                    meta_key.clone(),
                    priors.home_key_source.clone(),
                    Some(HomeKeyConfidence::MovementOrTag),
                )
            }
        }

        // Work-level key (e.g. "Serenade in G, K. 525: Romance"): use the work's key family as a
        // gentle classical prior, letting the movement's own audio determine the movement home key.
        // If the movement *opens* in the work's key (typical for outer movements, including minor
        // movements whose relative major has similar global chroma), give the work key a stronger
        // tie-break bonus; if it opens in a different key (typical for inner movements like K. 525
        // Romance in C major), keep the prior light so the movement's own tonic wins cleanly.
        (Some(work_key), Some(HomeKeyConfidence::WorkLevel)) => {
            let work_state = key_to_state(work_key);
            let opening_matches_work = opening.is_some_and(|open| {
                let (_, open_best_corr) = best_key_state(&open, profiles);
                let open_work_corr = pearson_corr(&open, &profiles[work_state]);
                open_work_corr >= open_best_corr - 0.08 && open_work_corr > 0.45
            });
            let work_bonus = if opening_matches_work { 0.095 } else { 0.025 };

            let mut best_state = 0usize;
            let mut best_score = f32::NEG_INFINITY;
            for (s, prof) in profiles.iter().enumerate() {
                let mut score = pearson_corr(&movement_chroma, prof);
                if s == work_state {
                    score += work_bonus;
                } else {
                    let ks = state_to_key(s);
                    let fifths = signed_fifths_distance(work_key.circle_index, ks.circle_index).abs();
                    if fifths <= 2 || ks.pitch_class == work_key.pitch_class {
                        score += 0.020;
                    }
                }
                if score > best_score {
                    best_score = score;
                    best_state = s;
                }
            }

            let resolved = state_to_key(best_state);
            let source = if best_state == work_state {
                Some("Audio + Work metadata".into())
            } else {
                let (roman, _rel, _cat) = describe_key_relation(work_key, &resolved);
                Some(format!("Audio · {} of {}", roman, work_key.short_label))
            };
            (resolved, source, Some(HomeKeyConfidence::MovementOrTag))
        }

        _ => (
            state_to_key(audio_best_state),
            Some("Audio estimate".into()),
            Some(HomeKeyConfidence::WorkLevel),
        ),
    }
}

fn fold_fine_to_chroma(fine: &[f32; CHROMA_FINE_BINS], fine_cents: f32) -> [f32; 12] {
    let shift_bins = (fine_cents / 100.0) * (SUB_BINS_PER_SEMITONE as f32);
    let mut chroma = [0.0f32; 12];
    for (idx, &val) in fine.iter().enumerate() {
        let adjusted = (idx as f32 - shift_bins).rem_euclid(CHROMA_FINE_BINS as f32);
        let pc_f = adjusted / (SUB_BINS_PER_SEMITONE as f32);
        let pc = (pc_f.round() as usize) % 12;
        chroma[pc] += val;
    }
    normalize_chroma(&mut chroma);
    chroma
}

fn normalize_chroma(chroma: &mut [f32; 12]) {
    let norm = chroma.iter().map(|v| v * v).sum::<f32>().sqrt();
    if norm > 1e-6 {
        for v in chroma.iter_mut() {
            *v /= norm;
        }
    }
}

fn rotate_chroma_in_place(chroma: &mut [f32; 12], semitones_up: i8) {
    let shift = semitones_up.rem_euclid(12) as usize;
    if shift == 0 {
        return;
    }
    let copy = *chroma;
    for i in 0..12 {
        chroma[(i + shift) % 12] = copy[i];
    }
}

fn normalized_key_profiles() -> [[f32; 12]; 24] {
    let mut out = [[0.0f32; 12]; 24];
    for root in 0..12 {
        let mut maj = [0.0f32; 12];
        let mut min = [0.0f32; 12];
        for i in 0..12 {
            maj[(root + i) % 12] = MAJOR_PROFILE[i];
            min[(root + i) % 12] = MINOR_PROFILE[i];
        }
        out[root] = z_normalize(&maj);
        out[12 + root] = z_normalize(&min);
    }
    out
}

fn z_normalize(v: &[f32; 12]) -> [f32; 12] {
    let mean = v.iter().sum::<f32>() / 12.0;
    let mut out = [0.0f32; 12];
    let mut sq = 0.0f32;
    for i in 0..12 {
        let d = v[i] - mean;
        out[i] = d;
        sq += d * d;
    }
    let denom = sq.sqrt();
    if denom > 1e-6 {
        for x in &mut out {
            *x /= denom;
        }
    }
    out
}

fn pearson_corr(chroma: &[f32; 12], norm_profile: &[f32; 12]) -> f32 {
    let z = z_normalize(chroma);
    z.iter().zip(norm_profile.iter()).map(|(a, b)| a * b).sum()
}

fn best_key_state(chroma: &[f32; 12], profiles: &[[f32; 12]; 24]) -> (usize, f32) {
    let mut best_idx = 0usize;
    let mut best_score = f32::NEG_INFINITY;
    for (i, prof) in profiles.iter().enumerate() {
        let score = pearson_corr(chroma, prof);
        if score > best_score {
            best_score = score;
            best_idx = i;
        }
    }
    (best_idx, best_score)
}

fn best_related_key_corr(
    chroma: &[f32; 12],
    profiles: &[[f32; 12]; 24],
    work_key: &TonalityKey,
) -> f32 {
    let mut best = f32::NEG_INFINITY;
    for (s, prof) in profiles.iter().enumerate() {
        let ks = state_to_key(s);
        let fifths = signed_fifths_distance(work_key.circle_index, ks.circle_index).abs();
        if fifths <= 1 || ks.pitch_class == work_key.pitch_class {
            best = best.max(pearson_corr(chroma, prof));
        }
    }
    best
}

fn apply_enharmonic_spelling_hint(
    resolved_home: &mut TonalityKey,
    segments: &mut [TonalitySegment],
    priors: &ParsedMetadataPriors,
) {
    if matches!(
        priors.home_key_confidence,
        Some(HomeKeyConfidence::MovementOrTag | HomeKeyConfidence::WorkLevel)
    ) {
        if let Some(ref hinted) = priors.home_key {
            if hinted.pitch_class == resolved_home.pitch_class
                && hinted.mode == resolved_home.mode
            {
                resolved_home.label.clone_from(&hinted.label);
                resolved_home.short_label.clone_from(&hinted.short_label);
                for seg in segments.iter_mut() {
                    if let Some(ref mut sk) = seg.key {
                        if sk.pitch_class == hinted.pitch_class && sk.mode == hinted.mode {
                            sk.label.clone_from(&hinted.label);
                            sk.short_label.clone_from(&hinted.short_label);
                        }
                    }
                }
            }
        }
    }
}

fn resolve_tuning_anchor(
    global_chroma: &[f32; 12],
    profiles: &[[f32; 12]; 24],
    priors: &ParsedMetadataPriors,
    fine_cents: f32,
) -> (i8, f32, f32, Option<String>) {
    let base_hz = 440.0 * 2.0f32.powf(fine_cents / 1200.0);

    // Explicit user override from the Baroque pitch (A=440 / A≈415 / A≈392) toggle.
    if priors.allow_baroque_pitch {
        match priors.manual_baroque_pitch_semitones {
            Some(2) => {
                let total_cents = -200.0 + fine_cents;
                let hz = 440.0 * 2.0f32.powf(total_cents / 1200.0);
                return (
                    2,
                    total_cents,
                    hz,
                    Some(format!("A ≈ {:.0} Hz · French Baroque pitch (manual)", hz)),
                );
            }
            Some(1) => {
                let total_cents = -100.0 + fine_cents;
                let hz = 440.0 * 2.0f32.powf(total_cents / 1200.0);
                return (
                    1,
                    total_cents,
                    hz,
                    Some(format!("A ≈ {:.0} Hz · Baroque pitch (manual)", hz)),
                );
            }
            Some(0) => {
                return (
                    0,
                    fine_cents,
                    base_hz,
                    Some(format!("A ≈ {:.0} Hz · Modern pitch (manual)", base_hz)),
                );
            }
            _ => {}
        }
    }

    if let Some(ref home_key) = priors.home_key {
        let home_state = key_to_state(home_key);

        // Compare unshifted vs Baroque (+1 st, A≈415 Hz) vs French Baroque (+2 st, A≈392 Hz)
        // against the movement key (or work's closely-related key family for multi-movement works,
        // so an inner movement in IV/III at A=440 is never falsely treated as a pitch shift).
        let mut up1 = *global_chroma;
        rotate_chroma_in_place(&mut up1, 1);
        let mut up2 = *global_chroma;
        rotate_chroma_in_place(&mut up2, 2);

        let (unshifted_corr, baroque_corr, french_baroque_corr) =
            if priors.home_key_confidence == Some(HomeKeyConfidence::WorkLevel) {
                (
                    best_related_key_corr(global_chroma, profiles, home_key),
                    best_related_key_corr(&up1, profiles, home_key),
                    best_related_key_corr(&up2, profiles, home_key),
                )
            } else {
                (
                    pearson_corr(global_chroma, &profiles[home_state]),
                    pearson_corr(&up1, &profiles[home_state]),
                    pearson_corr(&up2, &profiles[home_state]),
                )
            };

        if priors.allow_baroque_pitch {
            let baroque_margin = if priors.home_key_confidence == Some(HomeKeyConfidence::WorkLevel)
            {
                0.18
            } else {
                0.12
            };

            // Check low French Baroque pitch (A≈392 Hz, -2 st) when clearly stronger than both
            // modern pitch and standard Baroque A≈415 Hz.
            if french_baroque_corr > 0.62
                && french_baroque_corr - unshifted_corr >= baroque_margin
                && french_baroque_corr > baroque_corr + 0.04
            {
                let total_cents = -200.0 + fine_cents;
                let hz = 440.0 * 2.0f32.powf(total_cents / 1200.0);
                return (
                    2,
                    total_cents,
                    hz,
                    Some(format!(
                        "A ≈ {:.0} Hz · French Baroque pitch (notated key)",
                        hz
                    )),
                );
            }

            if baroque_corr > 0.58 && baroque_corr - unshifted_corr >= baroque_margin {
                let total_cents = -100.0 + fine_cents;
                let hz = 440.0 * 2.0f32.powf(total_cents / 1200.0);
                return (
                    1,
                    total_cents,
                    hz,
                    Some(format!("A ≈ {:.0} Hz · Baroque pitch (notated key)", hz)),
                );
            }
        }

        // Check vocal/Lieder transposition (±2..±5 semitones) only for vocal/Lieder repertoire
        // when the movement/tag key is known. Instrumental works must never be transposed here so
        // a wrong KEY/TKEY tag cannot silently rotate the chromagram into the wrong key.
        if priors.allow_vocal_transposition
            && priors.home_key_confidence == Some(HomeKeyConfidence::MovementOrTag)
        {
            let mut best_shift = 0i8;
            let mut best_corr = unshifted_corr;
            for shift in [-5i8, -4, -3, -2, 2, 3, 4, 5] {
                let mut shifted = *global_chroma;
                rotate_chroma_in_place(&mut shifted, shift);
                let corr = pearson_corr(&shifted, &profiles[home_state]);
                if corr > best_corr {
                    best_corr = corr;
                    best_shift = shift;
                }
            }
            if best_shift != 0 && best_corr > 0.64 && best_corr - unshifted_corr >= 0.22 {
                // `best_shift` is how many semitones we shifted UP to reach notated key,
                // so the recording sounds `-best_shift` semitones relative to notated key.
                let sounding_delta = -best_shift;
                let sounding_pc = (home_key.pitch_class as i8 + sounding_delta).rem_euclid(12) as u8;
                let sounding_key = make_key(sounding_pc, home_key.mode);
                return (
                    best_shift,
                    fine_cents,
                    base_hz,
                    Some(format!(
                        "Transposed {:+} st · sounding {}",
                        sounding_delta, sounding_key.short_label
                    )),
                );
            }
        }
    }

    let label = if fine_cents.abs() >= 10.0 {
        Some(format!("A ≈ {:.0} Hz ({:+.0}¢)", base_hz, fine_cents))
    } else {
        None
    };
    (0, fine_cents, base_hz, label)
}

fn smooth_chroma_frames(
    frames: &[[f32; 12]],
    energies: &[f32],
    radius: usize,
) -> Vec<[f32; 12]> {
    let n = frames.len();
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let start = i.saturating_sub(radius);
        let end = (i + radius).min(n - 1);
        let mut acc = [0.0f32; 12];
        for j in start..=end {
            let dist = i.abs_diff(j) as f32;
            let tri = 1.0 - (dist / (radius as f32 + 1.0));
            let e = energies[j].min(0.25);
            let w = tri * (0.15 + e);
            for k in 0..12 {
                acc[k] += frames[j][k] * w;
            }
        }
        normalize_chroma(&mut acc);
        out.push(acc);
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn infer_segments_viterbi(
    raw_chroma: &[[f32; 12]],
    smoothed: &[[f32; 12]],
    energies: &[f32],
    profiles: &[[f32; 12]; 24],
    home_key: &TonalityKey,
    home_conf: Option<HomeKeyConfidence>,
    era: EraProfile,
    total_ms: u64,
    params: &TonalityTuningParams,
) -> Vec<TonalitySegment> {
    let n = smoothed.len();
    if n == 0 {
        return Vec::new();
    }

    let home_state = key_to_state(home_key);
    let era_params = params.for_era(era);
    let close_pen = era_params.close_transition_penalty;
    let distant_pen = era_params.distant_transition_penalty;
    let home_return_mult = (1.0 - params.home_return_discount.clamp(0.0, 0.5)).max(0.5);

    // Precompute 24x24 music-theoretic transition penalty matrix
    let mut trans = [[0.0f32; 24]; 24];
    for (prev, row) in trans.iter_mut().enumerate() {
        let k_prev = state_to_key(prev);
        for (curr, cell) in row.iter_mut().enumerate() {
            if prev == curr {
                *cell = 0.0;
            } else {
                let k_curr = state_to_key(curr);
                let fifths = signed_fifths_distance(k_prev.circle_index, k_curr.circle_index).abs();
                let is_parallel = k_prev.pitch_class == k_curr.pitch_class;
                let base_pen = if fifths <= 1 || is_parallel {
                    close_pen
                } else {
                    distant_pen
                };
                let adjusted = if curr == home_state {
                    base_pen * home_return_mult
                } else {
                    base_pen
                };
                *cell = -adjusted;
            }
        }
    }

    // Prior bias toward home key (strongest for manual user override, gentler for work-level)
    let home_bias = match home_conf {
        Some(HomeKeyConfidence::Manual) => params.home_bias_manual,
        Some(HomeKeyConfidence::MovementOrTag) => params.home_bias_movement,
        Some(HomeKeyConfidence::WorkLevel) => params.home_bias_work,
        None => 0.0,
    };
    let related_bias = match home_conf {
        Some(HomeKeyConfidence::Manual) => params.related_bias_manual,
        Some(HomeKeyConfidence::MovementOrTag) => params.related_bias_movement,
        Some(HomeKeyConfidence::WorkLevel) => params.related_bias_work,
        None => 0.0,
    };

    // Precompute per-frame emissions at native 4 Hz (used both for Viterbi and post-merge scoring)
    let mut frame_emissions = vec![[0.0f32; 24]; n];
    let mut frame_top1 = vec![0.0f32; n];
    let mut frame_margin = vec![0.0f32; n];

    for t in 0..n {
        let is_silent = energies[t] < 0.0015;
        let mut top1 = f32::NEG_INFINITY;
        let mut top2 = f32::NEG_INFINITY;

        if !is_silent {
            for s in 0..24 {
                let mut e = pearson_corr(&smoothed[t], &profiles[s]);
                if s == home_state {
                    e += home_bias;
                } else {
                    let ks = state_to_key(s);
                    let fifths = signed_fifths_distance(home_key.circle_index, ks.circle_index).abs();
                    if fifths <= 1 || ks.pitch_class == home_key.pitch_class {
                        e += related_bias;
                    }
                }
                frame_emissions[t][s] = e;
                if e > top1 {
                    top2 = top1;
                    top1 = e;
                } else if e > top2 {
                    top2 = e;
                }
            }
        }
        frame_top1[t] = if is_silent { 0.5 } else { top1 };
        frame_margin[t] = if is_silent { 0.1 } else { (top1 - top2).max(0.0) };
    }

    // Aggregate frames onto Viterbi step grid (`step = 1` => 4 Hz, `step = 4` => 1 Hz)
    let step = params.viterbi_step_frames.max(1);
    let m = n.div_ceil(step);
    let mut dp = vec![[f32::NEG_INFINITY; 24]; m];
    let mut back = vec![[0usize; 24]; m];

    for k in 0..m {
        let f_start = k * step;
        let f_end = ((k + 1) * step).min(n);
        let cnt = (f_end - f_start) as f32;
        let mut step_emissions = [0.0f32; 24];
        if step == 1 {
            step_emissions = frame_emissions[f_start];
        } else {
            for em in &frame_emissions[f_start..f_end] {
                for s in 0..24 {
                    step_emissions[s] += em[s];
                }
            }
            for val in &mut step_emissions {
                *val /= cnt;
            }
        }

        if k == 0 {
            for s in 0..24 {
                let init_bonus = if s == home_state {
                    home_bias * 1.5
                } else {
                    0.0
                };
                dp[0][s] = step_emissions[s] + init_bonus;
            }
        } else {
            for s in 0..24 {
                let mut best_prev = 0usize;
                let mut best_val = f32::NEG_INFINITY;
                for p in 0..24 {
                    let val = dp[k - 1][p] + trans[p][s];
                    if val > best_val {
                        best_val = val;
                        best_prev = p;
                    }
                }
                dp[k][s] = best_val + step_emissions[s];
                back[k][s] = best_prev;
            }
        }
    }

    // Backtrack best path on step grid, then expand back to 4 Hz frames
    let mut step_path = vec![0usize; m];
    let mut best_last = 0usize;
    let mut best_last_val = f32::NEG_INFINITY;
    for (s, &last_score) in dp[m - 1].iter().enumerate() {
        let end_bonus = if s == home_state { home_bias } else { 0.0 };
        if last_score + end_bonus > best_last_val {
            best_last_val = last_score + end_bonus;
            best_last = s;
        }
    }
    step_path[m - 1] = best_last;
    for k in (1..m).rev() {
        step_path[k - 1] = back[k][step_path[k]];
    }

    let mut path = vec![0usize; n];
    for (k, &st) in step_path.iter().enumerate() {
        let f_start = k * step;
        let f_end = ((k + 1) * step).min(n);
        for slot in &mut path[f_start..f_end] {
            *slot = st;
        }
    }

    // Tag frames as Some(state) or None (Ambiguous/chromatic/atonal)
    let corr_floor = era_params.ambiguity_corr_floor;
    let margin_floor = era_params.ambiguity_margin_floor;
    let frame_states: Vec<Option<usize>> = (0..n)
        .map(|t| {
            if frame_top1[t] < corr_floor && frame_margin[t] < margin_floor {
                None
            } else {
                Some(path[t])
            }
        })
        .collect();

    // Group contiguous runs
    let frame_ms = 1000u64 / FRAMES_PER_SECOND as u64;
    let mut raw_runs: Vec<(usize, usize, Option<usize>)> = Vec::new();
    let mut run_start = 0usize;
    for t in 1..=n {
        if t == n || frame_states[t] != frame_states[run_start] {
            raw_runs.push((run_start, t, frame_states[run_start]));
            run_start = t;
        }
    }

    // 1. Merge micro-blips shorter than `min_segment_duration_ms` into adjacent run
    let min_frames = (params.min_segment_duration_ms / frame_ms).max(1) as usize;
    let mut merged: Vec<(usize, usize, Option<usize>)> = Vec::new();
    for run in raw_runs {
        if (run.1 - run.0) < min_frames {
            if let Some(prev) = merged.last_mut() {
                prev.1 = run.1;
                continue;
            }
        }
        if let Some(prev) = merged.last_mut() {
            if prev.2 == run.2 {
                prev.1 = run.1;
                continue;
            }
        }
        merged.push(run);
    }
    // If the very first run was a short leading blip, absorb it into the second run
    if merged.len() >= 2 && (merged[0].1 - merged[0].0) < min_frames {
        let lead_start = merged[0].0;
        merged.remove(0);
        merged[0].0 = lead_start;
    }

    // 2. Absorb brief A -> B -> A oscillations (passing chords / brief tonicizations)
    //    unless B strongly beats A across its frames.
    let brief_return_frames = (params.brief_return_merge_ms / frame_ms).max(min_frames as u64) as usize;
    loop {
        let mut collapsed = false;
        let mut i = 1usize;
        while i + 1 < merged.len() {
            let (b_start, b_end, b_state) = merged[i];
            let b_len = b_end - b_start;
            if merged[i - 1].2 == merged[i + 1].2 && b_len < brief_return_frames {
                let weak_excursion = match (merged[i - 1].2, b_state) {
                    (Some(host_st), Some(alt_st)) => {
                        let avg_gain = frame_emissions[b_start..b_end]
                            .iter()
                            .map(|e| (e[alt_st] - e[host_st]).max(0.0))
                            .sum::<f32>()
                            / b_len as f32;
                        avg_gain < params.brief_return_margin_cap
                    }
                    _ => {
                        let avg_margin =
                            frame_margin[b_start..b_end].iter().sum::<f32>() / b_len as f32;
                        avg_margin < params.brief_return_margin_cap
                    }
                };
                if weak_excursion {
                    let right_end = merged[i + 1].1;
                    merged[i - 1].1 = right_end;
                    merged.drain(i..=i + 1);
                    collapsed = true;
                    continue;
                }
            }
            i += 1;
        }
        if !collapsed {
            break;
        }
    }

    // 3. Optional A -> B -> C bridge collapse: absorb short low-gain transitional segments B
    //    into the better-matching side of A and C (splitting at the optimal frame inside B).
    if params.bridge_merge_ms > 0 {
        let bridge_frames = (params.bridge_merge_ms / frame_ms).max(min_frames as u64) as usize;
        loop {
            let mut collapsed = false;
            let mut i = 1usize;
            while i + 1 < merged.len() {
                let (b_start, b_end, b_state) = merged[i];
                let b_len = b_end - b_start;
                if let (Some(left_st), Some(mid_st), Some(right_st)) =
                    (merged[i - 1].2, b_state, merged[i + 1].2)
                {
                    let left_len = merged[i - 1].1 - merged[i - 1].0;
                    let right_len = merged[i + 1].1 - merged[i + 1].0;
                    if left_st != right_st
                        && b_len < bridge_frames
                        && b_len <= left_len
                        && b_len <= right_len
                    {
                        let avg_gain = frame_emissions[b_start..b_end]
                            .iter()
                            .map(|e| (e[mid_st] - e[left_st].max(e[right_st])).max(0.0))
                            .sum::<f32>()
                            / b_len as f32;
                        if avg_gain < params.bridge_margin_cap {
                            // Pick split point k in [b_start, b_end] maximizing left + right score
                            let mut best_k = b_start;
                            let mut best_score = f32::NEG_INFINITY;
                            let mut left_acc = 0.0f32;
                            let mut right_acc: f32 = frame_emissions[b_start..b_end]
                                .iter()
                                .map(|e| e[right_st])
                                .sum();
                            if right_acc > best_score {
                                best_score = right_acc;
                                best_k = b_start;
                            }
                            for (offset, em) in frame_emissions[b_start..b_end].iter().enumerate() {
                                left_acc += em[left_st];
                                right_acc -= em[right_st];
                                let sc = left_acc + right_acc;
                                if sc > best_score {
                                    best_score = sc;
                                    best_k = b_start + offset + 1;
                                }
                            }
                            merged[i - 1].1 = best_k;
                            merged[i + 1].0 = best_k;
                            merged.remove(i);
                            collapsed = true;
                            continue;
                        }
                    }
                }
                i += 1;
            }
            if !collapsed {
                break;
            }
        }
    }

    // 4. Optional local boundary refinement using lightly-smoothed chroma (~2 s window)
    //    so stronger smoothing eliminates false modulations without smearing real boundaries.
    if params.boundary_refine_radius_frames > 0 && merged.len() >= 2 {
        let fine_smoothed = smooth_chroma_frames(raw_chroma, energies, 4);
        let refine_r = params.boundary_refine_radius_frames;
        let min_keep = (min_frames / 2).max(2);
        for i in 0..(merged.len() - 1) {
            let (Some(left_st), Some(right_st)) = (merged[i].2, merged[i + 1].2) else {
                continue;
            };
            let orig_b = merged[i].1;
            let lo = orig_b
                .saturating_sub(refine_r)
                .max(merged[i].0 + min_keep);
            let hi = (orig_b + refine_r)
                .min(merged[i + 1].1.saturating_sub(min_keep));
            if lo >= hi {
                continue;
            }
            let win_start = lo;
            let win_end = hi;
            let mut left_scores = Vec::with_capacity(win_end - win_start);
            let mut right_scores = Vec::with_capacity(win_end - win_start);
            for t in win_start..win_end {
                let is_silent = energies[t] < 0.0015;
                if is_silent {
                    left_scores.push(0.0);
                    right_scores.push(0.0);
                } else {
                    left_scores.push(pearson_corr(&fine_smoothed[t], &profiles[left_st]));
                    right_scores.push(pearson_corr(&fine_smoothed[t], &profiles[right_st]));
                }
            }
            let mut left_acc = 0.0f32;
            let mut right_acc: f32 = right_scores.iter().sum();
            let mut best_b = win_start;
            let mut best_score = right_acc;
            for offset in 0..left_scores.len() {
                left_acc += left_scores[offset];
                right_acc -= right_scores[offset];
                let sc = left_acc + right_acc;
                if sc > best_score {
                    best_score = sc;
                    best_b = win_start + offset + 1;
                }
            }
            merged[i].1 = best_b;
            merged[i + 1].0 = best_b;
        }
    }

    // Convert to TonalitySegment DTOs
    let merged_len = merged.len();
    merged
        .into_iter()
        .enumerate()
        .map(|(idx, (start_f, end_f, maybe_state))| {
            let start_ms = (start_f as u64) * frame_ms;
            let end_ms = if idx + 1 == merged_len {
                total_ms.max((end_f as u64) * frame_ms)
            } else {
                ((end_f as u64) * frame_ms).min(total_ms.max((end_f as u64) * frame_ms))
            };

            let avg_top1 = frame_top1[start_f..end_f].iter().sum::<f32>() / (end_f - start_f) as f32;
            let avg_margin =
                frame_margin[start_f..end_f].iter().sum::<f32>() / (end_f - start_f) as f32;
            let confidence = ((avg_top1.clamp(0.0, 1.0) * 0.72) + (avg_margin.min(0.28))).clamp(0.15, 0.99);

            match maybe_state {
                Some(st) => {
                    let local_key = state_to_key(st);
                    let (roman_numeral, relation_label, category) =
                        describe_key_relation(home_key, &local_key);
                    TonalitySegment {
                        start_ms,
                        end_ms,
                        key: Some(local_key),
                        roman_numeral,
                        relation_label,
                        category,
                        confidence,
                        measure: None,
                        section: None,
                        chord: None,
                    }
                }
                None => TonalitySegment {
                    start_ms,
                    end_ms,
                    key: None,
                    roman_numeral: "—".into(),
                    relation_label: "Chromatic / ambiguous".into(),
                    category: TonalityCategory::Ambiguous,
                    confidence: confidence.min(0.49),
                    measure: None,
                    section: None,
                    chord: None,
                },
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// Generate a temporary 16-bit PCM mono WAV file containing a sequence of chords
    /// at a configurable tuning reference (e.g., 440.0 Hz or Baroque 415.3 Hz).
    fn write_synth_wav(path: &Path, sample_rate: u32, sections: &[(f32, &[f32])], a4_hz: f32) {
        let mut samples: Vec<i16> = Vec::new();
        let mut sample_index: usize = 0;

        for &(secs, midi_notes) in sections {
            let count = (secs * sample_rate as f32) as usize;
            for _ in 0..count {
                let t = sample_index as f32 / sample_rate as f32;
                let mut sum = 0.0f32;
                for &midi in midi_notes {
                    let freq = a4_hz * 2.0f32.powf((midi - 69.0) / 12.0);
                    // Include fundamental + gentle 2nd & 3rd harmonics like orchestral/piano tones
                    sum += 0.65 * (2.0 * PI * freq * t).sin()
                        + 0.25 * (2.0 * PI * (2.0 * freq) * t).sin()
                        + 0.10 * (2.0 * PI * (3.0 * freq) * t).sin();
                }
                let scaled = (sum / (midi_notes.len().max(1) as f32) * 0.65).clamp(-1.0, 1.0);
                samples.push((scaled * i16::MAX as f32) as i16);
                sample_index += 1;
            }
        }

        let data_bytes = (samples.len() * 2) as u32;
        let mut f = File::create(path).expect("create temp wav");
        f.write_all(b"RIFF").unwrap();
        f.write_all(&(36 + data_bytes).to_le_bytes()).unwrap();
        f.write_all(b"WAVE").unwrap();
        f.write_all(b"fmt ").unwrap();
        f.write_all(&16u32.to_le_bytes()).unwrap(); // PCM chunk size
        f.write_all(&1u16.to_le_bytes()).unwrap(); // PCM format
        f.write_all(&1u16.to_le_bytes()).unwrap(); // mono
        f.write_all(&sample_rate.to_le_bytes()).unwrap();
        f.write_all(&(sample_rate * 2).to_le_bytes()).unwrap(); // byte rate
        f.write_all(&2u16.to_le_bytes()).unwrap(); // block align
        f.write_all(&16u16.to_le_bytes()).unwrap(); // bits per sample
        f.write_all(b"data").unwrap();
        f.write_all(&data_bytes.to_le_bytes()).unwrap();
        for s in samples {
            f.write_all(&s.to_le_bytes()).unwrap();
        }
    }

    #[test]
    fn parses_classical_keys_from_titles_and_tags() {
        let beethoven = parse_key_from_classical_title("Symphony No. 5 in C minor, Op. 67")
            .expect("C minor");
        assert_eq!(beethoven.label, "C minor");
        assert_eq!(beethoven.circle_index, 9);

        let eb = parse_key_from_classical_title("Piano Concerto No. 5 in E-flat major, Op. 73")
            .expect("E♭ major");
        assert_eq!(eb.label, "E♭ major");
        assert_eq!(eb.circle_index, 9);

        let fsharp = parse_key_tag("F# min").expect("F♯ minor");
        assert_eq!(fsharp.label, "F♯ minor");
        assert_eq!(fsharp.mode, TonalityMode::Minor);
    }

    #[test]
    fn computes_roman_numeral_relations() {
        let c_min = make_key(0, TonalityMode::Minor);
        let eb_maj = make_key(3, TonalityMode::Major);
        let c_maj = make_key(0, TonalityMode::Major);
        let g_maj = make_key(7, TonalityMode::Major);
        let g_min = make_key(7, TonalityMode::Minor);
        let d_min = make_key(2, TonalityMode::Minor);
        let f_maj = make_key(5, TonalityMode::Major);
        let a_min = make_key(9, TonalityMode::Minor);
        let db_maj = make_key(1, TonalityMode::Major);

        // Minor-key relative major (III) and parallel major (I)
        let (roman, rel, cat) = describe_key_relation(&c_min, &eb_maj);
        assert_eq!(roman, "III");
        assert_eq!(rel, "Relative major");
        assert_eq!(cat, TonalityCategory::Mediant);

        let (roman_p, rel_p, cat_p) = describe_key_relation(&c_min, &c_maj);
        assert_eq!(roman_p, "I");
        assert_eq!(rel_p, "Parallel major");
        assert_eq!(cat_p, TonalityCategory::Home);

        // Consistent cross-track dominant: V in minor AND V/v in major both map to Dominant
        assert_eq!(describe_key_relation(&c_min, &g_maj).2, TonalityCategory::Dominant);
        assert_eq!(describe_key_relation(&c_min, &g_min).2, TonalityCategory::Dominant);
        assert_eq!(describe_key_relation(&c_maj, &g_maj).2, TonalityCategory::Dominant);
        assert_eq!(describe_key_relation(&c_maj, &g_min).2, TonalityCategory::Dominant);

        // Subdominant / predominant (IV, ii) and relative minor (vi) separated cleanly
        assert_eq!(describe_key_relation(&c_maj, &f_maj).2, TonalityCategory::Subdominant);
        assert_eq!(describe_key_relation(&c_maj, &d_min).2, TonalityCategory::Subdominant);
        assert_eq!(describe_key_relation(&c_maj, &a_min).2, TonalityCategory::Mediant);
        assert_eq!(describe_key_relation(&c_maj, &db_maj).2, TonalityCategory::Distant);
        assert_eq!(describe_key_relation(&c_min, &db_maj).2, TonalityCategory::Distant);
    }

    #[test]
    fn detects_modulation_from_c_minor_to_eb_major() {
        let tmp = std::env::temp_dir().join("aria_tonality_mod_test.wav");
        // 12s C minor cadence (i -> iv -> V7 -> i) -> 12s E♭ major cadence (I -> IV -> V7 -> I)
        write_synth_wav(
            &tmp,
            44_100,
            &[
                (3.0, &[48.0, 60.0, 63.0, 67.0]), // Cm
                (3.0, &[53.0, 60.0, 65.0, 68.0]), // Fm
                (3.0, &[55.0, 59.0, 62.0, 65.0]), // G7
                (3.0, &[48.0, 60.0, 63.0, 67.0]), // Cm
                (3.0, &[51.0, 63.0, 67.0, 70.0]), // Eb
                (3.0, &[56.0, 63.0, 68.0, 72.0]), // Ab
                (3.0, &[58.0, 62.0, 65.0, 68.0]), // Bb7
                (3.0, &[51.0, 63.0, 67.0, 70.0]), // Eb
            ],
            440.0,
        );

        let hint = TonalityMetadataHint {
            work: Some("Symphony No. 5 in C minor, Op. 67".into()),
            composer: Some("Ludwig van Beethoven".into()),
            ..Default::default()
        };
        let cancel = AtomicBool::new(false);
        let snap = analyze_audio_file(
            "test-mod",
            &tmp,
            24_000,
            TonalityAnalysisMode::Simple,
            &hint,
            &cancel,
            |_| {},
        );
        let _ = std::fs::remove_file(&tmp);

        assert_eq!(snap.status, TonalityAnalysisStatus::Ready);
        assert_eq!(snap.effective_tier, TonalityEffectiveTier::Simple);
        assert_eq!(snap.home_key.as_ref().unwrap().label, "C minor");
        assert!(
            snap.segments
                .iter()
                .any(|s| s.key.as_ref().is_some_and(|k| k.label == "C minor")),
            "expected C minor segment, got {:?}",
            snap.segments
        );
        assert!(
            snap.segments
                .iter()
                .any(|s| s.key.as_ref().is_some_and(|k| k.label == "E♭ major")),
            "expected E♭ major modulation segment, got {:?}",
            snap.segments
        );
    }

    #[test]
    fn anchors_baroque_415hz_pitch_to_notated_key() {
        let tmp = std::env::temp_dir().join("aria_tonality_baroque_test.wav");
        // D minor chords played at Baroque pitch A = 415.3 Hz (~1 semitone flat)
        write_synth_wav(
            &tmp,
            44_100,
            &[
                (4.0, &[50.0, 57.0, 62.0, 65.0, 69.0]), // Dm
                (3.0, &[57.0, 61.0, 64.0, 67.0, 69.0]), // A7
                (4.0, &[50.0, 57.0, 62.0, 65.0, 69.0]), // Dm
            ],
            415.3,
        );

        let hint = TonalityMetadataHint {
            work: Some("Partita No. 2 in D minor, BWV 1004".into()),
            composer: Some("Johann Sebastian Bach".into()),
            ..Default::default()
        };
        let cancel = AtomicBool::new(false);
        let snap = analyze_audio_file(
            "test-baroque",
            &tmp,
            11_000,
            TonalityAnalysisMode::Simple,
            &hint,
            &cancel,
            |_| {},
        );
        let _ = std::fs::remove_file(&tmp);

        assert_eq!(snap.status, TonalityAnalysisStatus::Ready);
        assert!(
            snap.tuning_hz < 425.0,
            "expected Baroque tuning near 415 Hz, got {}",
            snap.tuning_hz
        );
        assert!(
            snap.tuning_label
                .as_deref()
                .is_some_and(|l| l.contains("Baroque")),
            "expected Baroque pitch label, got {:?}",
            snap.tuning_label
        );
        assert_eq!(
            snap.segments
                .first()
                .and_then(|s| s.key.as_ref())
                .map(|k| k.label.as_str()),
            Some("D minor")
        );
    }

    #[test]
    fn detailed_mode_falls_back_to_simple_when_no_score_available() {
        let tmp = std::env::temp_dir().join("aria_tonality_detailed_fallback_test.wav");
        write_synth_wav(&tmp, 44_100, &[(5.0, &[48.0, 55.0, 60.0, 64.0, 67.0])], 440.0);

        let hint = TonalityMetadataHint {
            work: Some("Sonata in C major".into()),
            ..Default::default()
        };
        let cancel = AtomicBool::new(false);
        let snap = analyze_audio_file(
            "test-detailed-fallback",
            &tmp,
            5_000,
            TonalityAnalysisMode::Detailed,
            &hint,
            &cancel,
            |_| {},
        );
        let _ = std::fs::remove_file(&tmp);

        assert_eq!(snap.status, TonalityAnalysisStatus::Ready);
        assert_eq!(snap.requested_mode, TonalityAnalysisMode::Detailed);
        assert_eq!(snap.effective_tier, TonalityEffectiveTier::Simple);
        assert!(snap.stub_notice.is_some());
    }

    #[test]
    fn detailed_mode_aligns_wav_to_romantext_score() {
        let tmp = std::env::temp_dir().join("aria_tonality_detailed_aligned_test.wav");
        write_synth_wav(
            &tmp,
            44_100,
            &[
                (3.0, &[48.0, 60.0, 64.0, 67.0]), // C: I
                (3.0, &[53.0, 60.0, 65.0, 69.0]), // C: IV
                (3.0, &[55.0, 59.0, 62.0, 65.0]), // C: V7
                (3.0, &[48.0, 60.0, 64.0, 67.0]), // C: I
                (3.0, &[55.0, 62.0, 67.0, 71.0]), // G: I
                (3.0, &[50.0, 57.0, 62.0, 66.0]), // G: V
                (3.0, &[55.0, 62.0, 67.0, 71.0]), // G: I
                (3.0, &[48.0, 60.0, 64.0, 67.0]), // C: I
            ],
            440.0,
        );

        let score = crate::score_align::ScoreSourceInput {
            source_label: "When-in-Rome · Test K545".into(),
            romantext: "\
Composer: Mozart, Wolfgang Amadeus
Title: K545-1
Time Signature: 4/4
m1 C: I
m2 IV
m3 V7
m4 I
m5 G: I
m6 V
m7 I
m8 C: I
"
            .into(),
        };

        let hint = TonalityMetadataHint {
            work: Some("Piano Sonata in C major, K. 545".into()),
            composer: Some("Wolfgang Amadeus Mozart".into()),
            catalog: Some("K. 545".into()),
            ..Default::default()
        };
        let cancel = AtomicBool::new(false);
        let snap = analyze_audio_file_with_score(
            "test-detailed-aligned",
            &tmp,
            24_000,
            TonalityAnalysisMode::Detailed,
            &hint,
            Some(&score),
            &cancel,
            |_| {},
        );
        let _ = std::fs::remove_file(&tmp);

        assert_eq!(snap.status, TonalityAnalysisStatus::Ready);
        assert_eq!(snap.effective_tier, TonalityEffectiveTier::Detailed);
        assert_eq!(snap.score_source.as_deref(), Some("When-in-Rome · Test K545"));
        assert!(snap.stub_notice.is_none());
        assert_eq!(snap.home_key.as_ref().map(|k| k.label.as_str()), Some("C major"));
        assert_eq!(snap.segments.len(), 3); // C -> G -> C
        assert_eq!(snap.segments[1].key.as_ref().map(|k| k.label.as_str()), Some("G major"));
        assert_eq!(snap.segments[1].measure.as_deref(), Some("m. 5–7"));
        assert!(!snap.chord_events.is_empty());
    }

    #[test]
    fn inner_movement_uses_movement_key_instead_of_parent_work_key() {
        let tmp = std::env::temp_dir().join("aria_tonality_inner_movement_test.wav");
        // Mozart K. 525 II Romance: work is in G major, but this movement is in C major
        // (with a brief dominant excursion to G major in the middle, returning to C major).
        write_synth_wav(
            &tmp,
            44_100,
            &[
                (3.0, &[48.0, 60.0, 64.0, 67.0]), // C
                (3.0, &[53.0, 60.0, 65.0, 69.0]), // F
                (3.0, &[55.0, 59.0, 62.0, 65.0]), // G7
                (3.0, &[48.0, 60.0, 64.0, 67.0]), // C
                (3.0, &[55.0, 62.0, 67.0, 71.0]), // G
                (3.0, &[50.0, 62.0, 66.0, 69.0]), // D
                (3.0, &[55.0, 62.0, 67.0, 71.0]), // G
                (3.0, &[48.0, 60.0, 64.0, 67.0]), // C
                (3.0, &[53.0, 60.0, 65.0, 69.0]), // F
                (3.0, &[48.0, 60.0, 64.0, 67.0]), // C
            ],
            440.0,
        );

        let hint = TonalityMetadataHint {
            title: Some("Serenade in G, A Little Night Music, K. 525: Romance (Andante)".into()),
            work: Some("Serenade in G, A Little Night Music, K. 525".into()),
            movement: Some("Romance (Andante)".into()),
            composer: Some("Wolfgang Amadeus Mozart".into()),
            ..Default::default()
        };
        let cancel = AtomicBool::new(false);
        let snap = analyze_audio_file(
            "test-k525-romanze",
            &tmp,
            30_000,
            TonalityAnalysisMode::Simple,
            &hint,
            &cancel,
            |_| {},
        );
        let _ = std::fs::remove_file(&tmp);

        assert_eq!(snap.status, TonalityAnalysisStatus::Ready);
        assert_eq!(
            snap.home_key.as_ref().map(|k| k.label.as_str()),
            Some("C major"),
            "expected movement home key C major, got {:?}",
            snap.home_key
        );
        assert_eq!(
            snap.home_key_source.as_deref(),
            Some("Audio · IV of G maj")
        );
        let first = snap.segments.first().expect("at least one segment");
        assert_eq!(first.key.as_ref().map(|k| k.label.as_str()), Some("C major"));
        assert_eq!(first.roman_numeral, "I");
        assert_eq!(first.category, TonalityCategory::Home);
    }

    #[test]
    fn simple_mode_merges_brief_chord_excursions_into_stable_phrase_segments() {
        let tmp = std::env::temp_dir().join("aria_tonality_phrase_stability_test.wav");
        // Phrase 1 (15s in D minor): i -> VI -> iiø65 -> V -> i (should stay ONE D minor segment)
        // Phrase 2 (12s in F major): V7 -> I -> IV -> V7 -> I (genuine modulation -> F major)
        // Phrase 3 (9s in D minor): V7 -> i -> i (clean return -> D minor)
        write_synth_wav(
            &tmp,
            44_100,
            &[
                (3.0, &[50.0, 57.0, 62.0, 65.0]), // Dm (i)
                (3.0, &[46.0, 58.0, 62.0, 65.0]), // Bb (VI)
                (3.0, &[52.0, 55.0, 58.0, 62.0]), // Em7b5 (iiø65)
                (3.0, &[45.0, 57.0, 61.0, 64.0]), // A (V)
                (3.0, &[50.0, 57.0, 62.0, 65.0]), // Dm (i)
                (2.5, &[48.0, 55.0, 60.0, 64.0, 67.0, 70.0]), // C7 (V7/III)
                (3.0, &[53.0, 57.0, 60.0, 65.0]), // F (I of III)
                (2.0, &[46.0, 53.0, 58.0, 62.0]), // Bb (IV of III)
                (2.0, &[48.0, 55.0, 60.0, 64.0, 70.0]), // C7
                (2.5, &[53.0, 57.0, 60.0, 65.0]), // F
                (3.0, &[45.0, 55.0, 57.0, 61.0, 64.0]), // A7 (V7)
                (6.0, &[50.0, 57.0, 62.0, 65.0]), // Dm (i)
            ],
            440.0,
        );

        let hint = TonalityMetadataHint {
            work: Some("Sonata in D minor".into()),
            composer: Some("Ludwig van Beethoven".into()),
            ..Default::default()
        };
        let cancel = AtomicBool::new(false);
        let snap = analyze_audio_file(
            "test-phrase-stability",
            &tmp,
            36_000,
            TonalityAnalysisMode::Simple,
            &hint,
            &cancel,
            |_| {},
        );
        let _ = std::fs::remove_file(&tmp);

        assert_eq!(snap.status, TonalityAnalysisStatus::Ready);
        assert_eq!(snap.home_key.as_ref().map(|k| k.label.as_str()), Some("D minor"));
        assert_eq!(
            snap.segments.len(),
            3,
            "expected clean 3-segment D minor -> F major -> D minor, got {} segments: {:?}",
            snap.segments.len(),
            snap.segments
        );
        assert_eq!(
            snap.segments[0].key.as_ref().map(|k| k.label.as_str()),
            Some("D minor")
        );
        assert_eq!(
            snap.segments[1].key.as_ref().map(|k| k.label.as_str()),
            Some("F major")
        );
        assert_eq!(
            snap.segments[2].key.as_ref().map(|k| k.label.as_str()),
            Some("D minor")
        );
    }

    #[test]
    fn manual_home_key_override_reanalyzes_cached_features_cleanly() {
        let tmp = std::env::temp_dir().join("aria_tonality_manual_home_test.wav");
        // 12s in C major (C -> F -> G7 -> C) followed by 12s in G major (G -> C -> D7 -> G)
        write_synth_wav(
            &tmp,
            44_100,
            &[
                (3.0, &[48.0, 60.0, 64.0, 67.0]), // C
                (3.0, &[53.0, 60.0, 65.0, 69.0]), // F
                (3.0, &[55.0, 59.0, 62.0, 65.0]), // G7
                (3.0, &[48.0, 60.0, 64.0, 67.0]), // C
                (3.0, &[55.0, 62.0, 67.0, 71.0]), // G
                (3.0, &[48.0, 60.0, 64.0, 67.0]), // C
                (3.0, &[50.0, 57.0, 60.0, 66.0]), // D7
                (3.0, &[55.0, 62.0, 67.0, 71.0]), // G
            ],
            440.0,
        );

        let hint = TonalityMetadataHint {
            work: Some("Study in C major".into()),
            ..Default::default()
        };
        let cancel = AtomicBool::new(false);
        let (initial_snap, features) = analyze_audio_file_with_score_provider_and_features(
            "test-manual-home",
            &tmp,
            24_000,
            TonalityAnalysisMode::Simple,
            &hint,
            || None,
            &cancel,
            |_| {},
        );
        let _ = std::fs::remove_file(&tmp);

        assert_eq!(initial_snap.home_key.as_ref().map(|k| k.label.as_str()), Some("C major"));
        let cached = features.expect("cached audio features returned");

        // User right-clicks G major on Circle of Fifths and sets it as home key
        let mut overridden_hint = hint.clone();
        overridden_hint.manual_home_key = Some(make_key(7, TonalityMode::Major));
        let reanalyzed = reanalyze_cached_features(
            "test-manual-home",
            TonalityAnalysisMode::Simple,
            TonalityEffectiveTier::Simple,
            None,
            &overridden_hint,
            &cached,
        );

        assert_eq!(reanalyzed.home_key.as_ref().map(|k| k.label.as_str()), Some("G major"));
        assert_eq!(reanalyzed.home_key_source.as_deref(), Some("Manual"));
        assert!(
            reanalyzed
                .segments
                .iter()
                .any(|s| s.key.as_ref().is_some_and(|k| k.label == "C major") && s.roman_numeral == "IV"),
            "expected C major to be re-labeled as IV of G major, got {:?}",
            reanalyzed.segments
        );
        assert!(
            reanalyzed
                .segments
                .iter()
                .any(|s| s.key.as_ref().is_some_and(|k| k.label == "G major") && s.roman_numeral == "I"),
            "expected G major to be labeled as I (Tonic), got {:?}",
            reanalyzed.segments
        );
    }

    #[test]
    fn classical_mediant_inner_movement_does_not_trigger_baroque_pitch_shift() {
        let tmp = std::env::temp_dir().join("aria_tonality_classical_mediant_test.wav");
        // Beethoven Piano Sonata in C major, Op. 2 No. 3 — Mvt. 2 is in E major (III) at A=440 Hz.
        // Shifting +1 semitone would turn E major into F major (IV of C), which must NOT trigger
        // a Baroque A=415 Hz pitch anchor for Classical-era repertoire.
        write_synth_wav(
            &tmp,
            44_100,
            &[
                (4.0, &[52.0, 59.0, 64.0, 68.0, 71.0]), // E major (I)
                (3.0, &[57.0, 61.0, 64.0, 69.0]),       // A major (IV)
                (3.0, &[47.0, 59.0, 63.0, 66.0, 69.0]), // B7 (V7)
                (4.0, &[52.0, 59.0, 64.0, 68.0, 71.0]), // E major (I)
            ],
            440.0,
        );

        let hint = TonalityMetadataHint {
            work: Some("Piano Sonata No. 3 in C major, Op. 2 No. 3".into()),
            movement: Some("II. Adagio".into()),
            composer: Some("Ludwig van Beethoven".into()),
            ..Default::default()
        };
        let priors = parse_metadata_priors(&hint);
        assert!(!priors.allow_baroque_pitch);

        let cancel = AtomicBool::new(false);
        let snap = analyze_audio_file(
            "test-classical-mediant",
            &tmp,
            14_000,
            TonalityAnalysisMode::Simple,
            &hint,
            &cancel,
            |_| {},
        );
        let _ = std::fs::remove_file(&tmp);

        assert_eq!(snap.status, TonalityAnalysisStatus::Ready);
        assert!(
            snap.tuning_label
                .as_deref()
                .is_none_or(|l| !l.contains("Baroque")),
            "Beethoven must not trigger Baroque pitch shift, got {:?}",
            snap.tuning_label
        );
        assert_eq!(
            snap.home_key.as_ref().map(|k| k.label.as_str()),
            Some("E major"),
            "expected E major home key, got {:?}",
            snap.home_key
        );
    }

    #[test]
    fn neural_tcn_and_cqt_modes_analyze_audio_and_support_manual_home_override() {
        let tmp = std::env::temp_dir().join("aria_tonality_neural_e2e_test.wav");
        // 12s C major cadence -> 12s G major cadence
        write_synth_wav(
            &tmp,
            44_100,
            &[
                (3.0, &[48.0, 60.0, 64.0, 67.0]), // C
                (3.0, &[53.0, 60.0, 65.0, 69.0]), // F
                (3.0, &[55.0, 59.0, 62.0, 65.0]), // G7
                (3.0, &[48.0, 60.0, 64.0, 67.0]), // C
                (3.0, &[55.0, 62.0, 67.0, 71.0]), // G
                (3.0, &[48.0, 60.0, 64.0, 67.0]), // C
                (3.0, &[50.0, 57.0, 60.0, 66.0]), // D7
                (3.0, &[55.0, 62.0, 67.0, 71.0]), // G
            ],
            440.0,
        );

        let hint = TonalityMetadataHint {
            work: Some("Sonata in C major".into()),
            composer: Some("Wolfgang Amadeus Mozart".into()),
            ..Default::default()
        };
        let cancel = AtomicBool::new(false);

        for (mode, expected_tier) in [
            (TonalityAnalysisMode::NeuralTcn, TonalityEffectiveTier::NeuralTcn),
            (TonalityAnalysisMode::NeuralCqt, TonalityEffectiveTier::NeuralCqt),
        ] {
            let (snap, cached) = analyze_audio_file_with_score_provider_and_features(
                "test-neural-e2e",
                &tmp,
                24_000,
                mode,
                &hint,
                || None,
                &cancel,
                |_| {},
            );
            assert_eq!(snap.status, TonalityAnalysisStatus::Ready);
            assert_eq!(snap.effective_tier, expected_tier);
            assert!(!snap.segments.is_empty(), "expected segments for {mode:?}");
            assert!(snap.stub_notice.is_none(), "unexpected fallback notice: {:?}", snap.stub_notice);

            let cached = cached.expect("cached features with raw_ml");
            let mut override_hint = hint.clone();
            override_hint.manual_home_key = Some(make_key(7, TonalityMode::Major));
            let reanalyzed = reanalyze_cached_features(
                "test-neural-e2e",
                mode,
                expected_tier,
                None,
                &override_hint,
                &cached,
            );
            assert_eq!(reanalyzed.effective_tier, expected_tier);
            assert_eq!(reanalyzed.home_key.as_ref().map(|k| k.label.as_str()), Some("G major"));
            assert_eq!(reanalyzed.home_key_source.as_deref(), Some("Manual"));
            assert!(!reanalyzed.segments.is_empty());
        }

        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn vocal_transposition_gate_matches_vocal_and_excludes_instrumental() {
        let instrumental_cases = [
            TonalityMetadataHint {
                composer: Some("Franz Schubert".into()),
                work: Some("4 Impromptus, D. 899 (Op. 90)".into()),
                title: Some("4 Impromptus, D. 899 (Op. 90): No. 3 in G-Flat Major. Andante".into()),
                genre: Some("Classical".into()),
                ..Default::default()
            },
            TonalityMetadataHint {
                composer: Some("Ludwig van Beethoven".into()),
                work: Some("Piano Sonata No. 23 in F minor, Op. 57 'Appassionata'".into()),
                ..Default::default()
            },
            TonalityMetadataHint {
                composer: Some("Wolfgang Amadeus Mozart".into()),
                work: Some("12 Variations in C major, K. 265".into()),
                ..Default::default()
            },
            TonalityMetadataHint {
                composer: Some("Ludwig van Beethoven".into()),
                work: Some("Symphony No. 9 in D minor, Op. 125 'Choral'".into()),
                ..Default::default()
            },
            TonalityMetadataHint {
                composer: Some("Ludwig van Beethoven".into()),
                work: Some("String Quartet No. 13 in B-flat major, Op. 130".into()),
                movement: Some("V. Cavatina: Adagio molto espressivo".into()),
                ..Default::default()
            },
            TonalityMetadataHint {
                composer: Some("Felix Mendelssohn".into()),
                work: Some("Songs Without Words, Op. 19".into()),
                ..Default::default()
            },
            TonalityMetadataHint {
                composer: Some("Felix Mendelssohn".into()),
                work: Some("Lieder ohne Worte, Op. 30".into()),
                ..Default::default()
            },
            TonalityMetadataHint {
                composer: Some("Johann Sebastian Bach".into()),
                work: Some("Goldberg Variations, BWV 988".into()),
                movement: Some("Aria".into()),
                ..Default::default()
            },
        ];
        for hint in &instrumental_cases {
            let priors = parse_metadata_priors(hint);
            assert!(
                !priors.allow_vocal_transposition,
                "instrumental work should NOT allow vocal transposition: {hint:?}"
            );
        }

        let vocal_cases = [
            TonalityMetadataHint {
                composer: Some("Franz Schubert".into()),
                work: Some("Winterreise, D. 911".into()),
                movement: Some("I. Gute Nacht".into()),
                ..Default::default()
            },
            TonalityMetadataHint {
                composer: Some("Robert Schumann".into()),
                work: Some("Dichterliebe, Op. 48".into()),
                movement: Some("I. Im wunderschönen Monat Mai".into()),
                ..Default::default()
            },
            TonalityMetadataHint {
                composer: Some("Johannes Brahms".into()),
                work: Some("5 Lieder, Op. 49".into()),
                movement: Some("No. 4 Wiegenlied".into()),
                ..Default::default()
            },
            TonalityMetadataHint {
                composer: Some("Gabriel Fauré".into()),
                work: Some("Trois Mélodies, Op. 7".into()),
                ..Default::default()
            },
            TonalityMetadataHint {
                composer: Some("Wolfgang Amadeus Mozart".into()),
                work: Some("Le nozze di Figaro, K. 492".into()),
                movement: Some("Aria: Voi che sapete".into()),
                ..Default::default()
            },
            TonalityMetadataHint {
                composer: Some("Franz Schubert".into()),
                title: Some("An die Musik, D. 547".into()),
                genre: Some("Lieder".into()),
                ..Default::default()
            },
        ];
        for hint in &vocal_cases {
            let priors = parse_metadata_priors(hint);
            assert!(
                priors.allow_vocal_transposition,
                "vocal/Lieder work SHOULD allow vocal transposition: {hint:?}"
            );
        }
    }

    #[test]
    fn resolve_tuning_anchor_blocks_transposition_for_instrumental_and_allows_vocal() {
        let profiles = normalized_key_profiles();

        // Schubert Impromptu D. 899 No. 3 in Gb/F# major with a bogus KEY=D tag:
        // must NOT rotate the chromagram by -4 semitones to match D major.
        let impromptu_hint = TonalityMetadataHint {
            composer: Some("Franz Schubert".into()),
            work: Some("4 Impromptus, D. 899 (Op. 90)".into()),
            title: Some("4 Impromptus, D. 899 (Op. 90): No. 3 in G-Flat Major. Andante".into()),
            key_tag: Some("D".into()),
            ..Default::default()
        };
        let impromptu_priors = parse_metadata_priors(&impromptu_hint);
        assert!(!impromptu_priors.allow_vocal_transposition);
        assert_eq!(
            impromptu_priors.home_key_confidence,
            Some(HomeKeyConfidence::MovementOrTag)
        );
        // Synthetic chroma matching F#/Gb major (state 6)
        let gb_major_chroma = profiles[6];
        let (shift, _, _, label) =
            resolve_tuning_anchor(&gb_major_chroma, &profiles, &impromptu_priors, 0.0);
        assert_eq!(
            shift, 0,
            "instrumental piece with bogus KEY=D tag must not transpose, got shift={shift}, label={label:?}"
        );
        assert!(label.is_none());

        // Schubert Winterreise notated in D minor (state 14) sung down 3 semitones in B minor (state 23):
        // SHOULD detect vocal transposition (+3 semitones back to notated D minor, sounding B min).
        let lieder_hint = TonalityMetadataHint {
            composer: Some("Franz Schubert".into()),
            work: Some("Winterreise, D. 911".into()),
            movement: Some("I. Gute Nacht".into()),
            key_tag: Some("Dm".into()),
            ..Default::default()
        };
        let lieder_priors = parse_metadata_priors(&lieder_hint);
        assert!(lieder_priors.allow_vocal_transposition);
        let b_minor_chroma = profiles[23]; // B minor (12 + 11)
        let (vocal_shift, _, _, vocal_label) =
            resolve_tuning_anchor(&b_minor_chroma, &profiles, &lieder_priors, 0.0);
        assert_eq!(vocal_shift, 3);
        let label_text = vocal_label.expect("expected transposition label for vocal piece");
        assert!(
            label_text.contains("Transposed -3 st") && label_text.contains("B min"),
            "unexpected vocal transposition label: {label_text}"
        );
    }

    #[test]
    fn circle_of_fifths_spelling_and_title_enharmonic_hint() {
        // Without a title hint, pitch class 3 minor uses standard Circle-of-Fifths spelling (D♯ minor)
        let default_key = make_key(3, TonalityMode::Minor);
        assert_eq!(default_key.label, "D♯ minor");
        assert_eq!(default_key.short_label, "D♯ min");

        // With an explicit flat spelling in the title, preserve E♭ minor on home & matching segments
        let hint = TonalityMetadataHint {
            composer: Some("Johannes Brahms".into()),
            title: Some("Intermezzo in E-flat minor, Op. 118 No. 6".into()),
            ..Default::default()
        };
        let priors = parse_metadata_priors(&hint);
        let mut resolved = make_key(3, TonalityMode::Minor);
        let mut segs = vec![TonalitySegment {
            start_ms: 0,
            end_ms: 10_000,
            key: Some(make_key(3, TonalityMode::Minor)),
            roman_numeral: "i".into(),
            relation_label: "Tonic (Home)".into(),
            category: TonalityCategory::Home,
            confidence: 0.9,
            measure: None,
            section: None,
            chord: None,
        }];
        apply_enharmonic_spelling_hint(&mut resolved, &mut segs, &priors);
        assert_eq!(resolved.label, "E♭ minor");
        assert_eq!(segs[0].key.as_ref().map(|k| k.label.as_str()), Some("E♭ minor"));

        // Manual Baroque A=415 toggle shifts an untagged Corelli piece up +1 semitone (D♯m -> Em)
        let profiles = normalized_key_profiles();
        let corelli_auto = parse_metadata_priors(&TonalityMetadataHint {
            composer: Some("Arcangelo Corelli".into()),
            title: Some("III. Sarabanda (Largo)".into()),
            ..Default::default()
        });
        assert!(corelli_auto.allow_baroque_pitch);
        let (shift_auto, _, _, _) =
            resolve_tuning_anchor(&profiles[15], &profiles, &corelli_auto, 0.0);
        assert_eq!(shift_auto, 0);

        let corelli_415 = parse_metadata_priors(&TonalityMetadataHint {
            composer: Some("Arcangelo Corelli".into()),
            title: Some("III. Sarabanda (Largo)".into()),
            manual_baroque_pitch_semitones: Some(1),
            ..Default::default()
        });
        let (shift_415, cents_415, _, label_415) =
            resolve_tuning_anchor(&profiles[15], &profiles, &corelli_415, 0.0);
        assert_eq!(shift_415, 1);
        assert!((cents_415 + 100.0).abs() < 1e-3);
        assert!(label_415.as_deref().is_some_and(|l| l.contains("Baroque pitch (manual)")));

        let corelli_392 = parse_metadata_priors(&TonalityMetadataHint {
            composer: Some("Arcangelo Corelli".into()),
            title: Some("III. Sarabanda (Largo)".into()),
            manual_baroque_pitch_semitones: Some(2),
            ..Default::default()
        });
        let (shift_392, cents_392, _, label_392) =
            resolve_tuning_anchor(&profiles[15], &profiles, &corelli_392, 0.0);
        assert_eq!(shift_392, 2);
        assert!((cents_392 + 200.0).abs() < 1e-3);
        assert!(label_392
            .as_deref()
            .is_some_and(|l| l.contains("French Baroque pitch (manual)")));

        // Bach Brandenburg Concerto No. 3 in G Major played at French Baroque A≈392 Hz (sounds F major):
        // auto-detection should shift +2 semitones back to G major!
        let brandenburg_priors = parse_metadata_priors(&TonalityMetadataHint {
            composer: Some("Johann Sebastian Bach".into()),
            work: Some("Brandenburg Concerto No. 3 in G Major, BWV 1048".into()),
            title: Some("Brandenburg Concerto No. 3 in G Major, BWV 1048: III. Allegro".into()),
            ..Default::default()
        });
        let f_major_chroma = profiles[5];
        let (brand_shift, brand_cents, _, brand_label) =
            resolve_tuning_anchor(&f_major_chroma, &profiles, &brandenburg_priors, 12.0);
        assert_eq!(brand_shift, 2);
        assert!((brand_cents + 188.0).abs() < 1e-2);
        assert!(brand_label
            .as_deref()
            .is_some_and(|l| l.contains("French Baroque pitch")));
    }
}
