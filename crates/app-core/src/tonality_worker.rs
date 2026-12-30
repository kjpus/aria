use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, RwLock,
    },
};

use aria_domain::{
    AppEvent, PlaybackEvent, ScannedTrack, TonalityAnalysisMode, TonalityAnalysisStatus,
    TonalityEffectiveTier, TonalityKey, TonalityMetadataHint, TonalitySnapshot,
};
use aria_playback::tonality::{
    analyze_audio_file_with_score_provider_and_features, initial_snapshot,
    reanalyze_cached_features, CachedTonalityFeatures,
};
use tokio::sync::broadcast;

const TONALITY_CACHE_CAPACITY: usize = 16;

struct ActiveTonalityJob {
    track_id: String,
    mode: TonalityAnalysisMode,
    has_audio_path: bool,
    cancel: Arc<AtomicBool>,
}

struct CachedTrackFeatures {
    track_id: String,
    requested_mode: TonalityAnalysisMode,
    effective_tier: TonalityEffectiveTier,
    stub_notice: Option<String>,
    base_hint: TonalityMetadataHint,
    features: CachedTonalityFeatures,
}

#[derive(Default)]
pub(crate) struct TonalityCoordinator {
    current: RwLock<Option<TonalitySnapshot>>,
    cache: Mutex<VecDeque<((String, TonalityAnalysisMode), TonalitySnapshot)>>,
    active_job: Mutex<Option<ActiveTonalityJob>>,
    manual_home_keys: Mutex<HashMap<String, TonalityKey>>,
    last_features: Mutex<Option<CachedTrackFeatures>>,
}

impl TonalityCoordinator {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn current_snapshot(&self) -> Option<TonalitySnapshot> {
        self.current.read().ok().and_then(|guard| guard.clone())
    }

    pub(crate) fn is_ready_or_active_for(
        &self,
        track_id: &str,
        mode: TonalityAnalysisMode,
    ) -> bool {
        if mode == TonalityAnalysisMode::None {
            return true;
        }
        let is_current_ready = self
            .current
            .read()
            .ok()
            .and_then(|g| {
                g.as_ref().map(|c| {
                    c.track_id == track_id
                        && c.requested_mode == mode
                        && c.status == TonalityAnalysisStatus::Ready
                })
            })
            .unwrap_or(false);
        if is_current_ready {
            return true;
        }
        self.active_job
            .lock()
            .ok()
            .and_then(|g| {
                g.as_ref()
                    .map(|job| job.track_id == track_id && job.mode == mode && job.has_audio_path)
            })
            .unwrap_or(false)
    }

    pub(crate) fn cancel_and_clear(&self, events: &broadcast::Sender<AppEvent>) {
        if let Ok(mut guard) = self.active_job.lock() {
            if let Some(job) = guard.take() {
                job.cancel.store(true, Ordering::Relaxed);
            }
        }
        let empty = TonalitySnapshot {
            track_id: String::new(),
            requested_mode: TonalityAnalysisMode::None,
            effective_tier: TonalityEffectiveTier::None,
            status: TonalityAnalysisStatus::Idle,
            ..Default::default()
        };
        if let Ok(mut guard) = self.current.write() {
            *guard = None;
        }
        let _ = events.send(AppEvent::Playback(PlaybackEvent::TonalityChanged(empty)));
    }

    /// Set (or clear when `None`) a manual home key override for a track and instantly recompute
    /// Simple analysis when decoded chroma features are available in memory.
    /// Returns `Some(snapshot)` if recomputed immediately, or `None` if a background re-analysis
    /// should be triggered by the caller.
    pub(crate) fn set_manual_home_key(
        &self,
        track_id: &str,
        key: Option<TonalityKey>,
        events: &broadcast::Sender<AppEvent>,
    ) -> Option<TonalitySnapshot> {
        if let Ok(mut overrides) = self.manual_home_keys.lock() {
            match key.clone() {
                Some(k) => {
                    overrides.insert(track_id.to_string(), k);
                }
                None => {
                    overrides.remove(track_id);
                }
            }
        }

        // Invalidate cached snapshots for this track so switching modes/tracks uses the new home key
        if let Ok(mut cache) = self.cache.lock() {
            cache.retain(|((id, _), _)| id != track_id);
        }

        // Fast path (~2-40ms): recompute directly from cached audio features without re-decoding
        let recomputed = if let Ok(guard) = self.last_features.lock() {
            guard
                .as_ref()
                .filter(|c| {
                    c.track_id == track_id
                        && matches!(
                            c.effective_tier,
                            TonalityEffectiveTier::Simple
                                | TonalityEffectiveTier::NeuralTcn
                                | TonalityEffectiveTier::NeuralCqt
                        )
                })
                .map(|c| {
                    let mut hint = c.base_hint.clone();
                    hint.manual_home_key = key.clone();
                    let snap = reanalyze_cached_features(
                        track_id,
                        c.requested_mode,
                        c.effective_tier,
                        c.stub_notice.clone(),
                        &hint,
                        &c.features,
                    );
                    (c.requested_mode, snap)
                })
        } else {
            None
        };

        if let Some((mode, snapshot)) = recomputed {
            if let Ok(mut cache) = self.cache.lock() {
                if cache.len() >= TONALITY_CACHE_CAPACITY {
                    cache.pop_front();
                }
                cache.push_back(((track_id.to_string(), mode), snapshot.clone()));
            }
            if let Ok(mut cur) = self.current.write() {
                *cur = Some(snapshot.clone());
            }
            let _ = events.send(AppEvent::Playback(PlaybackEvent::TonalityChanged(
                snapshot.clone(),
            )));
            return Some(snapshot);
        }

        // Clear active job marker for this track so a fresh background re-analysis is not deduped away
        if let Ok(mut active) = self.active_job.lock() {
            if active.as_ref().is_some_and(|j| j.track_id == track_id) {
                if let Some(prev) = active.take() {
                    prev.cancel.store(true, Ordering::Relaxed);
                }
            }
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn ensure_track_analysis(
        self: &Arc<Self>,
        track_id: String,
        audio_path: Option<PathBuf>,
        duration_ms: u64,
        mode: TonalityAnalysisMode,
        mut hint: TonalityMetadataHint,
        events: broadcast::Sender<AppEvent>,
    ) {
        if mode == TonalityAnalysisMode::None {
            self.cancel_and_clear(&events);
            return;
        }

        let base_hint = hint.clone();
        if let Ok(overrides) = self.manual_home_keys.lock() {
            if let Some(manual_key) = overrides.get(&track_id) {
                hint.manual_home_key = Some(manual_key.clone());
            }
        }

        let resolved_path = audio_path.filter(|p| p.exists());
        let has_audio_path = resolved_path.is_some();

        // Check in-memory cache first
        if let Ok(cache) = self.cache.lock() {
            if let Some((_, cached)) = cache
                .iter()
                .find(|((id, m), _)| id == &track_id && *m == mode)
            {
                let already_current = self
                    .current
                    .read()
                    .ok()
                    .and_then(|g| g.as_ref().map(|c| c.track_id == track_id && c.requested_mode == mode && c.status == TonalityAnalysisStatus::Ready))
                    .unwrap_or(false);
                if already_current {
                    return;
                }
                if let Ok(mut active) = self.active_job.lock() {
                    if let Some(prev) = active.take() {
                        prev.cancel.store(true, Ordering::Relaxed);
                    }
                }
                let cached_clone = cached.clone();
                if let Ok(mut cur) = self.current.write() {
                    *cur = Some(cached_clone.clone());
                }
                let _ = events.send(AppEvent::Playback(PlaybackEvent::TonalityChanged(
                    cached_clone,
                )));
                return;
            }
        }

        // Skip duplicate spawn if already analyzing (or already holding metadata-only waiting for path)
        if let Ok(mut active) = self.active_job.lock() {
            if let Some(ref job) = *active {
                if job.track_id == track_id
                    && job.mode == mode
                    && (job.has_audio_path || !has_audio_path)
                {
                    return;
                }
            }
            if let Some(prev) = active.take() {
                prev.cancel.store(true, Ordering::Relaxed);
            }
            let cancel = Arc::new(AtomicBool::new(false));
            *active = Some(ActiveTonalityJob {
                track_id: track_id.clone(),
                mode,
                has_audio_path,
                cancel: cancel.clone(),
            });

            // Immediately publish initial snapshot (with parsed metadata priors)
            let mut initial = initial_snapshot(&track_id, duration_ms, mode, &hint);
            if !has_audio_path {
                // Do not stay stuck in "Analyzing 0:00" while waiting for a remote track to cache
                initial.status = TonalityAnalysisStatus::Idle;
            }
            if let Ok(mut cur) = self.current.write() {
                *cur = Some(initial.clone());
            }
            let _ = events.send(AppEvent::Playback(PlaybackEvent::TonalityChanged(initial)));

            let Some(path) = resolved_path else {
                return;
            };

            let coordinator = Arc::clone(self);
            let _ = std::thread::Builder::new()
                .name("aria-tonality-dsp".into())
                .stack_size(4 * 1024 * 1024)
                .spawn(move || {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let cancel_ref = cancel.as_ref();

                        // Launch Detailed score resolution concurrently so audio decoding & live
                        // Simple progress stream immediately without blocking at 0:00.
                        let score_handle = if mode == TonalityAnalysisMode::Detailed {
                            let path_c = path.clone();
                            let hint_c = hint.clone();
                            let cancel_c = Arc::clone(&cancel);
                            std::thread::Builder::new()
                                .name("aria-tonality-score".into())
                                .stack_size(2 * 1024 * 1024)
                                .spawn(move || {
                                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                        crate::score_source::resolve_score_source_blocking(
                                            &path_c,
                                            &hint_c,
                                            cancel_c.as_ref(),
                                        )
                                    }))
                                    .ok()
                                    .flatten()
                                })
                                .ok()
                        } else {
                            None
                        };

                        let events_prog = events.clone();
                        let coord_prog = Arc::clone(&coordinator);
                        analyze_audio_file_with_score_provider_and_features(
                            &track_id,
                            &path,
                            duration_ms,
                            mode,
                            &hint,
                            move || score_handle.and_then(|h| h.join().ok().flatten()),
                            cancel_ref,
                            |partial| {
                                if cancel_ref.load(Ordering::Relaxed) {
                                    return;
                                }
                                if let Ok(mut cur) = coord_prog.current.write() {
                                    *cur = Some(partial.clone());
                                }
                                let _ = events_prog.send(AppEvent::Playback(
                                    PlaybackEvent::TonalityChanged(partial),
                                ));
                            },
                        )
                    }));

                    if cancel.load(Ordering::Relaxed) {
                        return;
                    }

                    let (final_snapshot, decoded_features) = match result {
                        Ok(pair) => pair,
                        Err(_) => {
                            tracing::error!(
                                track_id = %track_id,
                                "tonality analysis worker panicked unexpectedly"
                            );
                            (
                                TonalitySnapshot {
                                    track_id: track_id.clone(),
                                    requested_mode: mode,
                                    effective_tier: TonalityEffectiveTier::Simple,
                                    status: TonalityAnalysisStatus::Error,
                                    duration_ms,
                                    error: Some(
                                        "Tonality analysis encountered an unexpected error.".into(),
                                    ),
                                    ..Default::default()
                                },
                                None,
                            )
                        }
                    };

                    if let Some(features) = decoded_features {
                        if let Ok(mut last) = coordinator.last_features.lock() {
                            *last = Some(CachedTrackFeatures {
                                track_id: track_id.clone(),
                                requested_mode: mode,
                                effective_tier: final_snapshot.effective_tier,
                                stub_notice: final_snapshot.stub_notice.clone(),
                                base_hint,
                                features,
                            });
                        }
                    }

                    if final_snapshot.status == TonalityAnalysisStatus::Ready {
                        if let Ok(mut cache) = coordinator.cache.lock() {
                            cache.retain(|((id, m), _)| !(id == &track_id && *m == mode));
                            if cache.len() >= TONALITY_CACHE_CAPACITY {
                                cache.pop_front();
                            }
                            cache.push_back(((track_id.clone(), mode), final_snapshot.clone()));
                        }
                    }

                    if let Ok(mut cur) = coordinator.current.write() {
                        *cur = Some(final_snapshot.clone());
                    }
                    let _ = events.send(AppEvent::Playback(PlaybackEvent::TonalityChanged(
                        final_snapshot,
                    )));
                });
        }
    }
}

pub fn build_metadata_hint_from_track(track: &ScannedTrack) -> TonalityMetadataHint {
    let first_field = |key: &str| -> Option<String> {
        track
            .mapped_fields
            .get(key)
            .and_then(|vals| vals.iter().find(|v| !v.trim().is_empty()))
            .map(|v| v.trim().to_string())
    };

    let key_tag = track.raw_tags.iter().find_map(|(k, vals)| {
        let upper = k.to_ascii_uppercase();
        if upper == "INITIALKEY"
            || upper == "KEY"
            || upper == "TKEY"
            || upper.ends_with(":INITIALKEY")
            || upper.ends_with(":KEY")
        {
            vals.iter()
                .find(|v| !v.trim().is_empty())
                .map(|v| v.trim().to_string())
        } else {
            None
        }
    });

    TonalityMetadataHint {
        title: first_field("title"),
        work: first_field("work"),
        movement: first_field("movement"),
        composer: first_field("composer"),
        genre: first_field("genre"),
        year: first_field("year"),
        catalog: first_field("catalog"),
        key_tag,
        manual_home_key: None,
    }
}
