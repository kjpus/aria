use serde::{Deserialize, Serialize};

/// Number of log-pitch semitone bins emitted per live visualizer frame (6 octaves, C2..B7).
pub const VISUALIZER_PITCH_BINS: usize = 72;

/// Default number of macro dynamics buckets computed per track for the desktop PlayerBar waveform.
pub const TRACK_WAVEFORM_BUCKETS: usize = 160;

/// Compact live audio analysis frame streamed on a dedicated channel (`aria://visualizer-frame`)
/// at ~30 Hz while the desktop visualizer is visible and playing.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VisualizerFrame {
    /// 72 log-spaced musical pitch bins (C2..B7), quantized to `0..=255` over `-66..-4 dBFS`.
    pub bins: Vec<u8>,
    /// Pre-volume smoothed RMS level in dBFS (e.g. `-66.0..=0.0`).
    pub rms_db: f32,
    /// Pre-volume peak level in dBFS.
    pub peak_db: f32,
    /// Native audio stream sample rate in Hz.
    pub sample_rate: u32,
    /// Monotonic frame sequence number.
    pub sequence: u64,
    /// `true` while audio is actively playing; `false` triggers smooth decay to silence.
    pub active: bool,
}

impl VisualizerFrame {
    pub fn silent(sequence: u64, sample_rate: u32) -> Self {
        Self {
            bins: vec![0; VISUALIZER_PITCH_BINS],
            rms_db: -96.0,
            peak_db: -96.0,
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
