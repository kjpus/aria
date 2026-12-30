//! Desktop-only real-time visualizer publisher and background macro-dynamics waveform coordinator.
//!
//! On Android (`target_os = "android"`), all methods compile to lightweight no-ops because
//! visualization is strictly desktop-only.

#[cfg(not(target_os = "android"))]
use std::collections::VecDeque;
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex, RwLock,
    },
};
#[cfg(not(target_os = "android"))]
use std::time::{Duration, Instant};

use aria_domain::{AppEvent, PlaybackEvent, TrackWaveformSnapshot, VisualizerFrame};
use aria_playback::PlaybackService;
use tokio::sync::broadcast;

#[cfg(not(target_os = "android"))]
const WAVEFORM_CACHE_CAPACITY: usize = 32;
#[cfg(not(target_os = "android"))]
const VISUALIZER_FRAME_INTERVAL: Duration = Duration::from_millis(33); // ~30 Hz

/// Coordinates the dedicated desktop ~30 Hz visualizer analyzer thread and broadcast channel.
///
/// The background thread parks on a `Condvar` whenever the desktop visualizer is collapsed/hidden,
/// consuming zero CPU until activated.
pub(crate) struct VisualizerCoordinator {
    tx: broadcast::Sender<VisualizerFrame>,
    state: Mutex<VisualizerLoopState>,
    wake: Condvar,
}

struct VisualizerLoopState {
    active: bool,
    shutdown: bool,
}

impl VisualizerCoordinator {
    pub(crate) fn new() -> Self {
        let (tx, _) = broadcast::channel(4);
        Self {
            tx,
            state: Mutex::new(VisualizerLoopState {
                active: false,
                shutdown: false,
            }),
            wake: Condvar::new(),
        }
    }

    pub(crate) fn subscribe(&self) -> broadcast::Receiver<VisualizerFrame> {
        self.tx.subscribe()
    }

    pub(crate) fn set_active(&self, active: bool, playback: &PlaybackService) {
        #[cfg(target_os = "android")]
        {
            let _ = (active, playback);
        }
        #[cfg(not(target_os = "android"))]
        {
            let mut guard = self.state.lock().expect("visualizer coordinator poisoned");
            if guard.shutdown {
                return;
            }
            if guard.active != active {
                guard.active = active;
                playback.set_visualizer_enabled(active);
                self.wake.notify_all();
            }
        }
    }

    pub(crate) fn shutdown(&self, playback: &PlaybackService) {
        let mut guard = self.state.lock().expect("visualizer coordinator poisoned");
        guard.active = false;
        guard.shutdown = true;
        playback.set_visualizer_enabled(false);
        self.wake.notify_all();
    }

    #[cfg(not(target_os = "android"))]
    pub(crate) fn spawn_worker(self: &Arc<Self>, playback: PlaybackService) {
        let coord = self.clone();
        std::thread::Builder::new()
            .name("aria-visualizer".into())
            .stack_size(2 * 1024 * 1024)
            .spawn(move || {
                let tap = playback.visualizer_tap();
                let mut analyzer = aria_playback::visualizer::VisualizerAnalyzer::new();
                let mut sent_idle_frame = false;

                loop {
                    {
                        let mut guard = coord.state.lock().expect("visualizer coordinator poisoned");
                        while !guard.active && !guard.shutdown {
                            sent_idle_frame = false;
                            guard = coord
                                .wake
                                .wait(guard)
                                .expect("visualizer coordinator condvar poisoned");
                        }
                        if guard.shutdown {
                            break;
                        }
                    }

                    let tick_start = Instant::now();
                    let is_playing = playback.is_actively_playing();
                    let frame = analyzer.analyze_tap(&tap, is_playing);

                    if frame.active {
                        sent_idle_frame = false;
                        let _ = coord.tx.send(frame);
                    } else if !sent_idle_frame {
                        sent_idle_frame = true;
                        let _ = coord.tx.send(frame);
                    }

                    let wait_for = if is_playing {
                        VISUALIZER_FRAME_INTERVAL.saturating_sub(tick_start.elapsed())
                    } else {
                        Duration::from_millis(120)
                    };

                    if !wait_for.is_zero() {
                        let guard = coord.state.lock().expect("visualizer coordinator poisoned");
                        if guard.shutdown || !guard.active {
                            continue;
                        }
                        let _ = coord.wake.wait_timeout(guard, wait_for);
                    }
                }
            })
            .expect("failed to spawn aria-visualizer worker");
    }

    #[cfg(target_os = "android")]
    pub(crate) fn spawn_worker(self: &Arc<Self>, _playback: PlaybackService) {}
}

#[cfg(not(target_os = "android"))]
struct ActiveWaveformJob {
    track_id: String,
    has_audio_path: bool,
    cancel: Arc<AtomicBool>,
}

/// Coordinates background extraction and LRU caching of per-track macro dynamics waveforms for
/// the desktop PlayerBar seekbar.
#[derive(Default)]
pub(crate) struct WaveformCoordinator {
    current: RwLock<Option<TrackWaveformSnapshot>>,
    #[cfg(not(target_os = "android"))]
    cache: Mutex<VecDeque<(String, TrackWaveformSnapshot)>>,
    #[cfg(not(target_os = "android"))]
    active_job: Mutex<Option<ActiveWaveformJob>>,
}

impl WaveformCoordinator {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn current_snapshot(&self) -> Option<TrackWaveformSnapshot> {
        self.current.read().ok().and_then(|guard| guard.clone())
    }

    pub(crate) fn is_ready_or_active_for(&self, track_id: &str) -> bool {
        #[cfg(target_os = "android")]
        {
            let _ = track_id;
            true
        }
        #[cfg(not(target_os = "android"))]
        {
            let is_current_ready = self
                .current
                .read()
                .ok()
                .and_then(|g| g.as_ref().map(|w| w.track_id == track_id && !w.peaks.is_empty()))
                .unwrap_or(false);
            if is_current_ready {
                return true;
            }
            self.active_job
                .lock()
                .ok()
                .and_then(|g| g.as_ref().map(|j| j.track_id == track_id && j.has_audio_path))
                .unwrap_or(false)
        }
    }

    pub(crate) fn cancel_and_clear(&self, events: &broadcast::Sender<AppEvent>) {
        #[cfg(not(target_os = "android"))]
        {
            if let Ok(mut guard) = self.active_job.lock() {
                if let Some(job) = guard.take() {
                    job.cancel.store(true, Ordering::Relaxed);
                }
            }
        }
        let had_any = self
            .current
            .write()
            .ok()
            .map(|mut guard| guard.take().is_some())
            .unwrap_or(false);
        if had_any {
            let _ = events.send(AppEvent::Playback(PlaybackEvent::WaveformChanged(
                TrackWaveformSnapshot::default(),
            )));
        }
    }

    pub(crate) fn ensure_track_waveform(
        self: &Arc<Self>,
        track_id: String,
        audio_path: Option<PathBuf>,
        duration_ms: u64,
        events: broadcast::Sender<AppEvent>,
    ) {
        #[cfg(target_os = "android")]
        {
            let _ = (track_id, audio_path, duration_ms, events);
        }
        #[cfg(not(target_os = "android"))]
        {
            if let Ok(mut cache) = self.cache.lock() {
                if let Some(pos) = cache.iter().position(|(id, _)| id == &track_id) {
                    let (_, cached) = cache.remove(pos).unwrap();
                    cache.push_back((track_id.clone(), cached.clone()));
                    drop(cache);
                    if let Ok(mut job_guard) = self.active_job.lock() {
                        if let Some(job) = job_guard.take() {
                            job.cancel.store(true, Ordering::Relaxed);
                        }
                    }
                    if let Ok(mut cur) = self.current.write() {
                        *cur = Some(cached.clone());
                    }
                    let _ = events.send(AppEvent::Playback(PlaybackEvent::WaveformChanged(cached)));
                    return;
                }
            }

            let has_audio_path = audio_path.as_ref().is_some_and(|p| p.exists());
            if let Ok(mut job_guard) = self.active_job.lock() {
                if let Some(existing) = job_guard.as_ref() {
                    if existing.track_id == track_id
                        && (existing.has_audio_path || !has_audio_path)
                    {
                        return;
                    }
                }
                if let Some(old) = job_guard.take() {
                    old.cancel.store(true, Ordering::Relaxed);
                }

                if !has_audio_path {
                    // Clear stale waveform from previous track while waiting for remote cache
                    let empty = TrackWaveformSnapshot {
                        track_id: track_id.clone(),
                        duration_ms,
                        peaks: Vec::new(),
                    };
                    if let Ok(mut cur) = self.current.write() {
                        *cur = Some(empty.clone());
                    }
                    let _ = events.send(AppEvent::Playback(PlaybackEvent::WaveformChanged(empty)));
                    return;
                }

                let cancel = Arc::new(AtomicBool::new(false));
                *job_guard = Some(ActiveWaveformJob {
                    track_id: track_id.clone(),
                    has_audio_path: true,
                    cancel: cancel.clone(),
                });
                drop(job_guard);

                let Some(path) = audio_path else {
                    return;
                };
                let coord = self.clone();
                let _ = std::thread::Builder::new()
                    .name("aria-waveform".into())
                    .stack_size(2 * 1024 * 1024)
                    .spawn(move || {
                        let buckets = aria_playback::visualizer::default_waveform_buckets();
                        let result = aria_playback::visualizer::extract_track_waveform(
                            &path,
                            &track_id,
                            duration_ms,
                            buckets,
                            &cancel,
                        );
                        if cancel.load(Ordering::Relaxed) {
                            return;
                        }
                        if let Ok(mut job_guard) = coord.active_job.lock() {
                            if job_guard
                                .as_ref()
                                .is_some_and(|j| Arc::ptr_eq(&j.cancel, &cancel))
                            {
                                *job_guard = None;
                            }
                        }
                        if let Ok(snapshot) = result {
                            if let Ok(mut cache) = coord.cache.lock() {
                                cache.retain(|(id, _)| id != &track_id);
                                cache.push_back((track_id.clone(), snapshot.clone()));
                                while cache.len() > WAVEFORM_CACHE_CAPACITY {
                                    cache.pop_front();
                                }
                            }
                            if let Ok(mut cur) = coord.current.write() {
                                *cur = Some(snapshot.clone());
                            }
                            let _ = events
                                .send(AppEvent::Playback(PlaybackEvent::WaveformChanged(snapshot)));
                        }
                    });
            }
        }
    }
}
