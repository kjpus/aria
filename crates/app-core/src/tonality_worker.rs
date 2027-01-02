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
#[cfg(not(target_os = "android"))]
use aria_playback::{
    score_align::parse_romantext,
    tonality::{align_cached_features_to_score, parse_metadata_priors},
    tonality_features::decode_audio_with_ml_features,
};
use aria_playback::tonality::{
    analyze_audio_file_with_score_provider_and_features, initial_snapshot,
    reanalyze_cached_features, CachedTonalityFeatures,
};
#[cfg(not(target_os = "android"))]
use deunicode::deunicode;
use tokio::sync::broadcast;

const TONALITY_CACHE_CAPACITY: usize = 24;

struct ActiveTonalityJob {
    track_id: String,
    expanded: bool,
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
    /// Cache keyed by `(track_id, is_expanded_tier)`.
    /// An expanded entry (`true`) holds the final upgraded analysis (TCN, CQT, or Detailed score)
    /// and is also preferred on the player strip even after collapsing.
    cache: Mutex<VecDeque<((String, bool), TonalitySnapshot)>>,
    active_job: Mutex<Option<ActiveTonalityJob>>,
    manual_home_keys: Mutex<HashMap<String, TonalityKey>>,
    baroque_pitch_overrides: Mutex<HashMap<String, u8>>,
    last_features: Mutex<Option<CachedTrackFeatures>>,
    expanded: AtomicBool,
}

/// Detect whether a track belongs to an orchestral symphony or concerto where the 6-octave CQT
/// model should be used when no human-annotated score is available.
#[cfg(any(not(target_os = "android"), test))]
pub(crate) fn is_symphony_or_concerto(hint: &TonalityMetadataHint) -> bool {
    let raw = format!(
        "{} {} {}",
        hint.work.as_deref().unwrap_or_default(),
        hint.title.as_deref().unwrap_or_default(),
        hint.genre.as_deref().unwrap_or_default(),
    );
    #[cfg(not(target_os = "android"))]
    let folded = deunicode(&raw).to_lowercase();
    #[cfg(target_os = "android")]
    let folded = raw.to_lowercase();

    // Avoid matching solo piano "Symphonic Etudes" as an orchestral symphony
    if folded.contains("symphonic etude") || folded.contains("symphonische etude") {
        return false;
    }

    const KEYWORDS: &[&str] = &[
        "symphony",
        "symphonie",
        "sinfonie",
        "sinfonia",
        "symph.",
        "concerto",
        "konzert",
        "concertino",
        "konzertstuck",
    ];
    KEYWORDS.iter().any(|kw| folded.contains(kw))
}

impl TonalityCoordinator {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn is_expanded(&self) -> bool {
        #[cfg(target_os = "android")]
        {
            false
        }
        #[cfg(not(target_os = "android"))]
        {
            self.expanded.load(Ordering::Relaxed)
        }
    }

    /// Update whether the desktop tonality panel is currently expanded.
    /// Returns `true` when transitioning from collapsed -> expanded on desktop so the caller can
    /// immediately upgrade the active track through the TCN -> manual score / CQT pipeline.
    pub(crate) fn set_expanded(&self, expanded: bool) -> bool {
        #[cfg(target_os = "android")]
        {
            let _ = expanded;
            false
        }
        #[cfg(not(target_os = "android"))]
        {
            let prev = self.expanded.swap(expanded, Ordering::Relaxed);
            !prev && expanded
        }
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
        let want_expanded = self.is_expanded();
        let is_current_ready = self
            .current
            .read()
            .ok()
            .and_then(|g| {
                g.as_ref().map(|c| {
                    if c.track_id != track_id || c.status != TonalityAnalysisStatus::Ready {
                        return false;
                    }
                    if want_expanded {
                        matches!(
                            c.effective_tier,
                            TonalityEffectiveTier::NeuralTcn
                                | TonalityEffectiveTier::NeuralCqt
                                | TonalityEffectiveTier::Detailed
                        )
                    } else {
                        c.effective_tier != TonalityEffectiveTier::None
                    }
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
                g.as_ref().map(|job| {
                    job.track_id == track_id
                        && job.has_audio_path
                        && (!want_expanded || job.expanded)
                })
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

    fn store_cache_entry(&self, track_id: &str, expanded: bool, snapshot: TonalitySnapshot) {
        if let Ok(mut cache) = self.cache.lock() {
            cache.retain(|((id, exp), _)| !(id == track_id && *exp == expanded));
            if cache.len() >= TONALITY_CACHE_CAPACITY {
                cache.pop_front();
            }
            cache.push_back(((track_id.to_string(), expanded), snapshot));
        }
    }

    fn publish_snapshot(&self, snapshot: TonalitySnapshot, events: &broadcast::Sender<AppEvent>) {
        if let Ok(mut cur) = self.current.write() {
            *cur = Some(snapshot.clone());
        }
        let _ = events.send(AppEvent::Playback(PlaybackEvent::TonalityChanged(snapshot)));
    }

    /// Set (or clear when `None`) a manual home key override for a track and instantly recompute
    /// analysis when decoded features are available in memory.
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

        // Invalidate cached snapshots for this track so future lookups reflect the manual home key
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
                    if let Ok(bp) = self.baroque_pitch_overrides.lock() {
                        hint.manual_baroque_pitch_semitones = bp.get(track_id).copied();
                    }
                    let snap = reanalyze_cached_features(
                        track_id,
                        c.requested_mode,
                        c.effective_tier,
                        c.stub_notice.clone(),
                        &hint,
                        &c.features,
                    );
                    let is_expanded_tier = c.effective_tier != TonalityEffectiveTier::Simple;
                    (is_expanded_tier, snap)
                })
        } else {
            None
        };

        if let Some((is_expanded_tier, snapshot)) = recomputed {
            self.store_cache_entry(track_id, is_expanded_tier, snapshot.clone());
            self.publish_snapshot(snapshot.clone(), events);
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

    /// Set (or clear when `None`) the Baroque historical pitch override for a track
    /// (`0` = A=440 Hz, `1` = A≈415 Hz, `2` = A≈392 Hz) and instantly recompute analysis.
    pub(crate) fn set_baroque_pitch(
        &self,
        track_id: &str,
        semitones: Option<u8>,
        events: &broadcast::Sender<AppEvent>,
    ) -> Option<TonalitySnapshot> {
        let clamped = semitones.map(|s| s.min(2));
        if let Ok(mut overrides) = self.baroque_pitch_overrides.lock() {
            match clamped {
                Some(st) => {
                    overrides.insert(track_id.to_string(), st);
                }
                None => {
                    overrides.remove(track_id);
                }
            }
        }

        if let Ok(mut cache) = self.cache.lock() {
            cache.retain(|((id, _), _)| id != track_id);
        }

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
                    hint.manual_baroque_pitch_semitones = clamped;
                    if let Ok(hk) = self.manual_home_keys.lock() {
                        hint.manual_home_key = hk.get(track_id).cloned();
                    }
                    let snap = reanalyze_cached_features(
                        track_id,
                        c.requested_mode,
                        c.effective_tier,
                        c.stub_notice.clone(),
                        &hint,
                        &c.features,
                    );
                    let is_expanded_tier = c.effective_tier != TonalityEffectiveTier::Simple;
                    (is_expanded_tier, snap)
                })
        } else {
            None
        };

        if let Some((is_expanded_tier, snapshot)) = recomputed {
            self.store_cache_entry(track_id, is_expanded_tier, snapshot.clone());
            self.publish_snapshot(snapshot.clone(), events);
            return Some(snapshot);
        }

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

        let want_expanded = self.is_expanded();
        let base_hint = hint.clone();
        if let Ok(overrides) = self.manual_home_keys.lock() {
            if let Some(manual_key) = overrides.get(&track_id) {
                hint.manual_home_key = Some(manual_key.clone());
            }
        }
        if let Ok(overrides) = self.baroque_pitch_overrides.lock() {
            if let Some(&st) = overrides.get(&track_id) {
                hint.manual_baroque_pitch_semitones = Some(st);
            }
        }

        let resolved_path = audio_path.filter(|p| p.exists());
        let has_audio_path = resolved_path.is_some();

        // Check in-memory cache first:
        // - If expanded, require an upgraded (`true`) entry.
        // - If collapsed, prefer an already-upgraded (`true`) entry so the player strip keeps
        //   using the upgraded tonality; otherwise use a cached Simple (`false`) entry.
        let cached_hit = if let Ok(cache) = self.cache.lock() {
            cache
                .iter()
                .find(|((id, exp), _)| id == &track_id && *exp)
                .or_else(|| {
                    if !want_expanded {
                        cache.iter().find(|((id, exp), _)| id == &track_id && !*exp)
                    } else {
                        None
                    }
                })
                .map(|(_, snap)| snap.clone())
        } else {
            None
        };

        if let Some(cached_snap) = cached_hit {
            let already_current = self
                .current
                .read()
                .ok()
                .and_then(|g| {
                    g.as_ref().map(|c| {
                        c.track_id == track_id
                            && c.effective_tier == cached_snap.effective_tier
                            && c.status == TonalityAnalysisStatus::Ready
                    })
                })
                .unwrap_or(false);
            if already_current {
                return;
            }
            if let Ok(mut active) = self.active_job.lock() {
                if let Some(prev) = active.take() {
                    prev.cancel.store(true, Ordering::Relaxed);
                }
            }
            self.publish_snapshot(cached_snap, &events);
            return;
        }

        // Skip duplicate spawn if already running an equal-or-higher tier job for this track
        if let Ok(mut active) = self.active_job.lock() {
            if let Some(ref job) = *active {
                if job.track_id == track_id
                    && (job.expanded || !want_expanded)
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
                expanded: want_expanded,
                has_audio_path,
                cancel: cancel.clone(),
            });

            // Only publish a fresh "Analyzing" skeleton when we don't already have a ready snapshot
            // for this track (prevents flickering the player strip when upgrading Simple -> TCN).
            let already_has_ready_for_track = self
                .current
                .read()
                .ok()
                .and_then(|g| {
                    g.as_ref().map(|c| {
                        c.track_id == track_id && c.status == TonalityAnalysisStatus::Ready
                    })
                })
                .unwrap_or(false);

            if !already_has_ready_for_track {
                let init_mode = if want_expanded {
                    TonalityAnalysisMode::NeuralTcn
                } else {
                    TonalityAnalysisMode::Simple
                };
                let mut initial = initial_snapshot(&track_id, duration_ms, init_mode, &hint);
                if !has_audio_path {
                    initial.status = TonalityAnalysisStatus::Idle;
                }
                self.publish_snapshot(initial, &events);
            }

            let Some(path) = resolved_path else {
                return;
            };

            let coordinator = Arc::clone(self);
            let _ = std::thread::Builder::new()
                .name("aria-tonality-dsp".into())
                .stack_size(4 * 1024 * 1024)
                .spawn(move || {
                    #[cfg(not(target_os = "android"))]
                    if want_expanded {
                        run_desktop_expanded_pipeline(
                            coordinator,
                            track_id,
                            path,
                            duration_ms,
                            hint,
                            base_hint,
                            cancel,
                            events,
                        );
                        return;
                    }

                    run_simple_pipeline(
                        coordinator,
                        track_id,
                        path,
                        duration_ms,
                        hint,
                        base_hint,
                        cancel,
                        events,
                    );
                });
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_simple_pipeline(
    coordinator: Arc<TonalityCoordinator>,
    track_id: String,
    path: PathBuf,
    duration_ms: u64,
    hint: TonalityMetadataHint,
    base_hint: TonalityMetadataHint,
    cancel: Arc<AtomicBool>,
    events: broadcast::Sender<AppEvent>,
) {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let cancel_ref = cancel.as_ref();
        let events_prog = events.clone();
        let coord_prog = Arc::clone(&coordinator);
        analyze_audio_file_with_score_provider_and_features(
            &track_id,
            &path,
            duration_ms,
            TonalityAnalysisMode::Simple,
            &hint,
            || None,
            cancel_ref,
            |partial| {
                if cancel_ref.load(Ordering::Relaxed) {
                    return;
                }
                coord_prog.publish_snapshot(partial, &events_prog);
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
                "tonality simple analysis worker panicked unexpectedly"
            );
            (
                TonalitySnapshot {
                    track_id: track_id.clone(),
                    requested_mode: TonalityAnalysisMode::Simple,
                    effective_tier: TonalityEffectiveTier::Simple,
                    status: TonalityAnalysisStatus::Error,
                    duration_ms,
                    error: Some("Tonality analysis encountered an unexpected error.".into()),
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
                requested_mode: TonalityAnalysisMode::Simple,
                effective_tier: final_snapshot.effective_tier,
                stub_notice: final_snapshot.stub_notice.clone(),
                base_hint,
                features,
            });
        }
    }

    if final_snapshot.status == TonalityAnalysisStatus::Ready {
        coordinator.store_cache_entry(&track_id, false, final_snapshot.clone());
    }
    coordinator.publish_snapshot(final_snapshot, &events);
}

/// Desktop expanded tonality pipeline:
/// 1. Run Neural TCN unconditionally and publish immediately (updating card & player strip).
/// 2. Check manual/human score (local `.rntxt` sidecar or When-in-Rome) in parallel; if aligned,
///    upgrade to Detailed (Score-aligned).
/// 3. If no manual/human score is available and the piece is a symphony or concerto, run Neural CQT
///    on the already-decoded features and upgrade to Neural CQT.
#[cfg(not(target_os = "android"))]
#[allow(clippy::too_many_arguments)]
fn run_desktop_expanded_pipeline(
    coordinator: Arc<TonalityCoordinator>,
    track_id: String,
    path: PathBuf,
    duration_ms: u64,
    hint: TonalityMetadataHint,
    base_hint: TonalityMetadataHint,
    cancel: Arc<AtomicBool>,
    events: broadcast::Sender<AppEvent>,
) {
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let cancel_ref = cancel.as_ref();

        // Launch manual/human score lookup concurrently so decoding & TCN never wait on I/O
        let path_c = path.clone();
        let hint_c = hint.clone();
        let cancel_c = Arc::clone(&cancel);
        let score_handle = std::thread::Builder::new()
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
            .ok();

        let (cached, raw_ml) = match decode_audio_with_ml_features(&path, duration_ms, cancel_ref) {
            Ok(pair) => pair,
            Err(err) => {
                if cancel_ref.load(Ordering::Relaxed) {
                    return;
                }
                let priors = parse_metadata_priors(&hint);
                coordinator.publish_snapshot(
                    TonalitySnapshot {
                        track_id: track_id.clone(),
                        requested_mode: TonalityAnalysisMode::NeuralTcn,
                        effective_tier: TonalityEffectiveTier::NeuralTcn,
                        status: TonalityAnalysisStatus::Error,
                        duration_ms,
                        home_key: priors.home_key,
                        home_key_source: priors.home_key_source,
                        era_profile: Some(priors.era.label().into()),
                        tuning_hz: 440.0,
                        error: Some(format!("Could not decode audio for tonality analysis: {err}")),
                        ..Default::default()
                    },
                    &events,
                );
                return;
            }
        };

        if cancel_ref.load(Ordering::Relaxed) {
            return;
        }

        let cached_with_ml = cached.with_raw_ml(raw_ml);

        // Stage 1: Run Neural TCN unconditionally and immediately publish to card + player strip
        let tcn_snap = reanalyze_cached_features(
            &track_id,
            TonalityAnalysisMode::NeuralTcn,
            TonalityEffectiveTier::NeuralTcn,
            None,
            &hint,
            &cached_with_ml,
        );

        if cancel_ref.load(Ordering::Relaxed) {
            return;
        }

        if let Ok(mut last) = coordinator.last_features.lock() {
            *last = Some(CachedTrackFeatures {
                track_id: track_id.clone(),
                requested_mode: TonalityAnalysisMode::NeuralTcn,
                effective_tier: tcn_snap.effective_tier,
                stub_notice: tcn_snap.stub_notice.clone(),
                base_hint: base_hint.clone(),
                features: cached_with_ml.clone(),
            });
        }
        coordinator.publish_snapshot(tcn_snap.clone(), &events);

        // Stage 2: Check manual/human score (local .rntxt sidecar or When-in-Rome)
        let score_input = score_handle.and_then(|h| h.join().ok().flatten());
        if cancel_ref.load(Ordering::Relaxed) {
            return;
        }

        if let Some(src) = score_input {
            if let Some(parsed) = parse_romantext(&src.romantext) {
                if let Some(aligned) = align_cached_features_to_score(&hint, &cached_with_ml, &parsed) {
                    if cancel_ref.load(Ordering::Relaxed) {
                        return;
                    }
                    let priors = parse_metadata_priors(&hint);
                    let final_dur = cached_with_ml.duration_ms();
                    let detailed_snap = TonalitySnapshot {
                        track_id: track_id.clone(),
                        requested_mode: TonalityAnalysisMode::Detailed,
                        effective_tier: TonalityEffectiveTier::Detailed,
                        status: TonalityAnalysisStatus::Ready,
                        analyzed_ms: final_dur,
                        duration_ms: final_dur,
                        home_key: Some(aligned.home_key),
                        home_key_source: Some(format!("Score ({})", src.source_label)),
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
                        score_source: Some(src.source_label),
                        segments: aligned.segments,
                        chord_events: aligned.chord_events,
                        stub_notice: None,
                        error: None,
                    };
                    coordinator.store_cache_entry(&track_id, true, detailed_snap.clone());
                    coordinator.publish_snapshot(detailed_snap, &events);
                    return;
                }
            }
        }

        // Stage 3: No manual score available -> run Neural CQT for symphony / concerto only
        if is_symphony_or_concerto(&hint) {
            let cqt_snap = reanalyze_cached_features(
                &track_id,
                TonalityAnalysisMode::NeuralCqt,
                TonalityEffectiveTier::NeuralCqt,
                None,
                &hint,
                &cached_with_ml,
            );
            if cancel_ref.load(Ordering::Relaxed) {
                return;
            }
            if cqt_snap.effective_tier == TonalityEffectiveTier::NeuralCqt {
                if let Ok(mut last) = coordinator.last_features.lock() {
                    *last = Some(CachedTrackFeatures {
                        track_id: track_id.clone(),
                        requested_mode: TonalityAnalysisMode::NeuralCqt,
                        effective_tier: TonalityEffectiveTier::NeuralCqt,
                        stub_notice: cqt_snap.stub_notice.clone(),
                        base_hint,
                        features: cached_with_ml,
                    });
                }
                coordinator.store_cache_entry(&track_id, true, cqt_snap.clone());
                coordinator.publish_snapshot(cqt_snap, &events);
                return;
            }
        }

        // Otherwise keep the TCN snapshot as the final upgraded result for this track
        if tcn_snap.status == TonalityAnalysisStatus::Ready {
            coordinator.store_cache_entry(&track_id, true, tcn_snap);
        }
    }));

    if outcome.is_err() && !cancel.load(Ordering::Relaxed) {
        tracing::error!(
            track_id = %track_id,
            "tonality expanded analysis worker panicked unexpectedly"
        );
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
        manual_baroque_pitch_semitones: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_symphony_and_concerto_correctly() {
        let sym = TonalityMetadataHint {
            work: Some("Symphony No. 5 in C minor, Op. 67".into()),
            ..Default::default()
        };
        assert!(is_symphony_or_concerto(&sym));

        let conc = TonalityMetadataHint {
            title: Some("Violin Concerto in D major, Op. 61: I. Allegro ma non troppo".into()),
            ..Default::default()
        };
        assert!(is_symphony_or_concerto(&conc));

        let german = TonalityMetadataHint {
            work: Some("Klavierkonzert Nr. 5 Es-Dur, Op. 73".into()),
            ..Default::default()
        };
        assert!(is_symphony_or_concerto(&german));

        let sonata = TonalityMetadataHint {
            work: Some("Piano Sonata No. 14 in C-sharp minor, Op. 27 No. 2".into()),
            ..Default::default()
        };
        assert!(!is_symphony_or_concerto(&sonata));

        let quartet = TonalityMetadataHint {
            work: Some("String Quartet No. 1 in F major, Op. 18 No. 1".into()),
            ..Default::default()
        };
        assert!(!is_symphony_or_concerto(&quartet));

        let sym_etudes = TonalityMetadataHint {
            work: Some("Symphonic Etudes, Op. 13".into()),
            ..Default::default()
        };
        assert!(!is_symphony_or_concerto(&sym_etudes));
    }
}
