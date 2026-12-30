use serde::{Deserialize, Serialize};

/// Number of log-pitch semitone bins emitted per live visualizer frame (6 octaves, C2..B7).
pub const VISUALIZER_PITCH_BINS: usize = 72;

/// Number of pitch classes in Circle-of-Fifths order (C, G, D, A, E, B, F♯, D♭, A♭, E♭, B♭, F).
pub const VISUALIZER_CHROMA_BINS: usize = 12;

/// Number of stereo `(x, y)` goniometer points emitted per frame (serialized as `2 * N` `i8` values).
pub const VISUALIZER_SOUNDSTAGE_POINTS: usize = 128;

/// Default number of macro dynamics buckets computed per track for the desktop PlayerBar waveform.
pub const TRACK_WAVEFORM_BUCKETS: usize = 160;

/// Compact live audio analysis frame streamed on a dedicated channel (`aria://visualizer-frame`)
/// at ~30 Hz while the desktop visualizer is visible and playing.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VisualizerFrame {
    /// 72 log-spaced musical pitch bins (C2..B7), quantized to `0..=255` over `-66..-4 dBFS`.
    pub bins: Vec<u8>,
    /// 12 pitch-class energies in Circle-of-Fifths order (`C, G, D, A, E, B, F♯, D♭, A♭, E♭, B♭, F`),
    /// quantized to `0..=255` for the Fifths Chromagram Halo.
    #[serde(default)]
    pub chroma_fifths: Vec<u8>,
    /// Interleaved `(x, y)` goniometer points (`-127..=127`), where `x = (R - L) / sqrt(2)`
    /// (left negative, right positive) and `y = (L + R) / sqrt(2)` (center vertical).
    #[serde(default)]
    pub soundstage_points: Vec<i8>,
    /// Pre-volume smoothed mono RMS level in dBFS (e.g. `-66.0..=0.0`).
    pub rms_db: f32,
    /// Pre-volume peak level in dBFS.
    pub peak_db: f32,
    /// Pre-volume left channel RMS level in dBFS.
    #[serde(default = "default_silent_db")]
    pub left_rms_db: f32,
    /// Pre-volume right channel RMS level in dBFS.
    #[serde(default = "default_silent_db")]
    pub right_rms_db: f32,
    /// Stereo phase correlation in `-1.0..=1.0` (`+1` = mono/in-phase, `0` = uncorrelated, `-1` = out-of-phase).
    #[serde(default)]
    pub phase_correlation: f32,
    /// Stereo width ratio in `0.0..=1.0` (`0` = mono center, higher = wider orchestral spread).
    #[serde(default)]
    pub stereo_width: f32,
    /// Native audio stream sample rate in Hz.
    pub sample_rate: u32,
    /// Monotonic frame sequence number.
    pub sequence: u64,
    /// `true` while audio is actively playing; `false` triggers smooth decay to silence.
    pub active: bool,
}

fn default_silent_db() -> f32 {
    -96.0
}

impl VisualizerFrame {
    pub fn silent(sequence: u64, sample_rate: u32) -> Self {
        Self {
            bins: vec![0; VISUALIZER_PITCH_BINS],
            chroma_fifths: vec![0; VISUALIZER_CHROMA_BINS],
            soundstage_points: Vec::new(),
            rms_db: -96.0,
            peak_db: -96.0,
            left_rms_db: -96.0,
            right_rms_db: -96.0,
            phase_correlation: 0.0,
            stereo_width: 0.0,
            sample_rate,
            sequence,
            active: false,
        }
    }
}

/// Static track-wide macro dynamics envelope rendered behind the desktop PlayerBar seekbar.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TrackWaveformSnapshot {
    pub track_id: String,
    pub duration_ms: u64,
    /// Normalized RMS dynamics silhouette buckets (`0..=255`), ordered chronologically.
    #[serde(default)]
    pub peaks: Vec<u8>,
}
