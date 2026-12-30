//! Long-lived audio playback engine, persistent queue management, `rubato`
//! resampling, Windows WASAPI exclusive output, and Android bit-perfect output.
//!
//! # Real-Time Audio Invariants
//! - Audio render threads never perform SQLite queries, artwork decoding, or
//!   unaligned PCM slice casts.
//! - `PlaybackService::shutdown` is idempotent and safe to invoke both inside
//!   and outside a Tokio runtime context.

#[cfg_attr(
    not(any(target_os = "windows", target_os = "android")),
    allow(dead_code)
)]
pub(crate) mod resample;
pub mod score_align;
mod service;
pub mod tonality;
pub mod tonality_cqt;
pub mod tonality_features;
pub mod tonality_tcn;
pub mod visualizer;

pub use service::{
    PlaybackError, PlaybackPollResult, PlaybackPreferencesUpdate, PlaybackService,
};
#[cfg(target_os = "android")]
pub use service::{refresh_playback_service, register_android_context};
pub use visualizer::VisualizerTap;











