#[cfg(target_os = "windows")]
#[path = "exclusive_wasapi.rs"]
mod exclusive_wasapi;

#[cfg(target_os = "android")]
#[path = "exclusive_android.rs"]
mod exclusive_android;

use std::{
    fs::File,
    io::BufReader,
    str::FromStr,
    sync::{Arc, Mutex},
    time::Duration,
};

use aria_domain::{
    OutputDeviceSnapshot, PlayTrackRequest, PlaybackPreferences, PlaybackSessionSnapshot,
    PlaybackSnapshot, PlaybackStatus,
};
use rand::{seq::SliceRandom, thread_rng};
use rodio::{
    cpal::{self, traits::DeviceTrait, traits::HostTrait, DeviceDescription, DeviceId},
    Decoder, DeviceSinkBuilder, MixerDeviceSink, Player, Source,
};
use symphonia::{
    core::{
        codecs::CodecParameters,
        errors::Error as SymphoniaError,
        formats::FormatOptions,
        io::MediaSourceStream,
        meta::MetadataOptions,
        probe::Hint,
    },
    default::get_probe,
};
use thiserror::Error;
use tokio::sync::RwLock;

#[cfg(target_os = "windows")]
use self::exclusive_wasapi::{is_wasapi_device_id, ExclusivePlayer};

#[cfg(target_os = "android")]
use self::exclusive_android::ExclusivePlayer;
#[cfg(target_os = "android")]
pub use self::exclusive_android::{refresh_playback_service, register_android_context};

#[derive(Debug, Error)]
pub enum PlaybackError {
    #[error("Unable to open the default output device")]
    NoOutputDevice,
    #[error("The selected output device is no longer available: {id}")]
    UnknownOutputDevice { id: String },
    #[error("Exclusive mode is not available on this platform or for this output device")]
    ExclusiveModeUnavailable,
    #[error("Unable to open audio output: {0}")]
    Output(String),
    #[error("Unable to open track for playback: {path}")]
    OpenTrack {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("Unable to decode track for playback: {path}")]
    DecodeTrack { path: String },
}

#[derive(Clone)]
pub struct PlaybackService {
    state: Arc<RwLock<PlaybackSnapshot>>,
    backend: Arc<Mutex<PlaybackBackend>>,
    visualizer_tap: Arc<crate::visualizer::VisualizerTap>,
}

#[derive(Debug, Clone)]
pub struct OutputDeviceRefresh {
    pub playback_snapshot: PlaybackSnapshot,
    pub updated_preferences: Option<PlaybackPreferences>,
}

#[derive(Debug, Clone)]
pub struct PlaybackPreferencesUpdate {
    pub playback_snapshot: PlaybackSnapshot,
    pub preferences: PlaybackPreferences,
}

#[derive(Debug, Clone)]
pub enum PlaybackPollResult {
    Unchanged {
        status: PlaybackStatus,
        current_queue_index: Option<usize>,
        remaining_ms: u64,
    },
    PositionOnly {
        status: PlaybackStatus,
        current_queue_index: Option<usize>,
        position_ms: u64,
        remaining_ms: u64,
    },
    FullSnapshot(Box<PlaybackSnapshot>),
}

struct PlaybackBackend {
    shared_output: Option<MixerDeviceSink>,
    output_device: OutputDeviceSnapshot,
    active: Option<ActivePlayback>,
    prewarmed: Option<ActivePlayback>,
    #[cfg(target_os = "android")]
    prewarming_track_id: Option<String>,
    last_request: Option<PlayTrackRequest>,
    saved_position: Option<Duration>,
    queue: Vec<PlayTrackRequest>,
    ordered_queue: Vec<PlayTrackRequest>,
    current_queue_index: Option<usize>,
    preferences: PlaybackPreferences,
    visualizer_tap: Arc<crate::visualizer::VisualizerTap>,
}

enum ActivePlayback {
    Shared {
        player: Player,
        request: PlayTrackRequest,
    },
    #[cfg(any(target_os = "windows", target_os = "android"))]
    Exclusive {
        player: ExclusivePlayer,
        request: PlayTrackRequest,
    },
}

struct OutputTarget {
    device: cpal::Device,
    snapshot: OutputDeviceSnapshot,
}

struct ResumePlayback {
    request: PlayTrackRequest,
    position: Duration,
    paused: bool,
}

impl ActivePlayback {
    fn play(&self) {
        match self {
            Self::Shared { player, .. } => player.play(),
            #[cfg(any(target_os = "windows", target_os = "android"))]
            Self::Exclusive { player, .. } => player.play(),
        }
    }

    #[allow(dead_code)]
    fn pause(&self) {
        match self {
            Self::Shared { player, .. } => player.pause(),
            #[cfg(any(target_os = "windows", target_os = "android"))]
            Self::Exclusive { player, .. } => player.pause(),
        }
    }

    fn is_paused(&self) -> bool {
        match self {
            Self::Shared { player, .. } => player.is_paused(),
            #[cfg(any(target_os = "windows", target_os = "android"))]
            Self::Exclusive { player, .. } => player.is_paused(),
        }
    }

    fn get_pos(&self) -> Duration {
        match self {
            Self::Shared { player, .. } => player.get_pos(),
            #[cfg(any(target_os = "windows", target_os = "android"))]
            Self::Exclusive { player, .. } => player.get_pos(),
        }
    }

    fn empty(&self) -> bool {
        match self {
            Self::Shared { player, .. } => player.empty(),
            #[cfg(any(target_os = "windows", target_os = "android"))]
            Self::Exclusive { player, .. } => player.empty(),
        }
    }

    fn set_volume(&self, volume: f32) {
        match self {
            Self::Shared { player, .. } => player.set_volume(volume),
            #[cfg(any(target_os = "windows", target_os = "android"))]
            Self::Exclusive { player, .. } => player.set_volume(volume),
        }
    }

    fn request(&self) -> &PlayTrackRequest {
        match self {
            Self::Shared { request, .. } => request,
            #[cfg(any(target_os = "windows", target_os = "android"))]
            Self::Exclusive { request, .. } => request,
        }
    }

    #[allow(dead_code)]
    fn audio_spec(&self) -> Option<String> {
        match self {
            Self::Shared { .. } => None,
            #[cfg(target_os = "android")]
            Self::Exclusive { player, .. } => Some(player.audio_spec_string()),
            #[cfg(target_os = "windows")]
            Self::Exclusive { .. } => None,
        }
    }
}

impl Default for PlaybackBackend {
    fn default() -> Self {
        let preferences = PlaybackPreferences::default();
        let output_device = resolve_output_snapshot(&preferences, false)
            .unwrap_or_else(|_| OutputDeviceSnapshot::default());

        Self {
            shared_output: None,
            output_device,
            active: None,
            prewarmed: None,
            #[cfg(target_os = "android")]
            prewarming_track_id: None,
            last_request: None,
            saved_position: None,
            queue: Vec::new(),
            ordered_queue: Vec::new(),
            current_queue_index: None,
            preferences,
            visualizer_tap: Arc::new(crate::visualizer::VisualizerTap::new()),
        }
    }
}

impl Default for PlaybackService {
    fn default() -> Self {
        Self::new()
    }
}

impl PlaybackService {
    pub fn new() -> Self {
        Self::with_session(
            PlaybackPreferences::default(),
            PlaybackSessionSnapshot::default(),
        )
    }

    pub fn with_preferences(preferences: PlaybackPreferences) -> Self {
        Self::with_session(preferences, PlaybackSessionSnapshot::default())
    }

    pub fn with_session(
        preferences: PlaybackPreferences,
        session: PlaybackSessionSnapshot,
    ) -> Self {
        let mut preferences = normalize_playback_preferences(preferences);
        let output_device = resolve_output_snapshot(&preferences, false)
            .unwrap_or_else(|_| OutputDeviceSnapshot::default());
        apply_startup_device_volume(&mut preferences, &output_device);
        let normalized_session = normalize_session(session);
        let current_track = normalized_session
            .current_queue_index
            .and_then(|index| normalized_session.queue.get(index))
            .map(|request| request.queue_item.clone());
        let snapshot = PlaybackSnapshot {
            status: PlaybackStatus::Stopped,
            current_track,
            queue: normalized_session
                .queue
                .iter()
                .map(|request| request.queue_item.clone())
                .collect(),
            current_queue_index: normalized_session.current_queue_index,
            queue_depth: normalized_session.queue.len(),
            position_ms: 0,
            output_device: output_device.clone(),
        };
        let visualizer_tap = Arc::new(crate::visualizer::VisualizerTap::new());

        Self {
            state: Arc::new(RwLock::new(snapshot)),
            backend: Arc::new(Mutex::new(PlaybackBackend {
                shared_output: None,
                output_device,
                active: None,
                prewarmed: None,
                #[cfg(target_os = "android")]
                prewarming_track_id: None,
                last_request: normalized_session
                    .current_queue_index
                    .and_then(|index| normalized_session.queue.get(index))
                    .cloned()
                    .or_else(|| normalized_session.queue.first().cloned()),
                saved_position: None,
                queue: normalized_session.queue,
                ordered_queue: normalized_session.ordered_queue,
                current_queue_index: normalized_session.current_queue_index,
                preferences,
                visualizer_tap: visualizer_tap.clone(),
            })),
            visualizer_tap,
        }
    }

    pub fn visualizer_tap(&self) -> Arc<crate::visualizer::VisualizerTap> {
        self.visualizer_tap.clone()
    }

    pub fn set_visualizer_enabled(&self, enabled: bool) {
        self.visualizer_tap.set_enabled(enabled);
    }

    pub fn is_actively_playing(&self) -> bool {
        self.backend
            .try_lock()
            .map(|backend| {
                backend
                    .active
                    .as_ref()
                    .is_some_and(|active| !active.is_paused() && !active.empty())
            })
            .unwrap_or(false)
    }

    pub async fn snapshot(&self) -> PlaybackSnapshot {
        #[cfg(target_os = "android")]
        let (snapshot, track_changed) = {
            let mut state = self.state.write().await;
            let prev_id = state.current_track.as_ref().map(|t| t.id.clone());
            self.refresh_state(&mut state);
            let new_id = state.current_track.as_ref().map(|t| t.id.clone());
            (state.clone(), prev_id != new_id && new_id.is_some())
        };
        #[cfg(target_os = "android")]
        if track_changed {
            exclusive_android::refresh_playback_service();
        }
        #[cfg(target_os = "android")]
        return snapshot;

        #[cfg(not(target_os = "android"))]
        {
            let mut state = self.state.write().await;
            self.refresh_state(&mut state);
            state.clone()
        }
    }

    /// Refreshes playback state in place and only clones the full `PlaybackSnapshot`
    /// when a structural field (status, track, queue, device) changed relative to `last_emitted`.
    pub async fn poll_update(&self, last_emitted: &PlaybackSnapshot) -> PlaybackPollResult {
        #[cfg(target_os = "android")]
        let mut android_track_changed = false;

        let result = {
            let mut state = self.state.write().await;
            #[cfg(target_os = "android")]
            let prev_id = state.current_track.as_ref().map(|t| t.id.clone());

            self.refresh_state(&mut state);

            #[cfg(target_os = "android")]
            {
                let new_id = state.current_track.as_ref().map(|t| t.id.clone());
                android_track_changed = prev_id != new_id && new_id.is_some();
            }

            let structural_change = last_emitted.status != state.status
                || last_emitted.current_track != state.current_track
                || last_emitted.current_queue_index != state.current_queue_index
                || last_emitted.queue_depth != state.queue_depth
                || last_emitted.output_device != state.output_device
                || last_emitted.queue != state.queue;

            if structural_change {
                PlaybackPollResult::FullSnapshot(Box::new(state.clone()))
            } else {
                let remaining_ms = state
                    .current_track
                    .as_ref()
                    .filter(|track| track.duration_ms > 0)
                    .map(|track| track.duration_ms.saturating_sub(state.position_ms))
                    .unwrap_or(u64::MAX);

                if state.position_ms != last_emitted.position_ms {
                    PlaybackPollResult::PositionOnly {
                        status: state.status.clone(),
                        current_queue_index: state.current_queue_index,
                        position_ms: state.position_ms,
                        remaining_ms,
                    }
                } else {
                    PlaybackPollResult::Unchanged {
                        status: state.status.clone(),
                        current_queue_index: state.current_queue_index,
                        remaining_ms,
                    }
                }
            }
        };

        #[cfg(target_os = "android")]
        if android_track_changed {
            exclusive_android::refresh_playback_service();
        }

        result
    }

    pub fn current_track_request(&self) -> Option<PlayTrackRequest> {
        let backend = self.backend.lock().expect("playback backend poisoned");
        backend
            .current_queue_index
            .and_then(|idx| backend.queue.get(idx))
            .or_else(|| backend.queue.first())
            .cloned()
    }

    pub fn persisted_session(&self) -> PlaybackSessionSnapshot {
        let backend = self.backend.lock().expect("playback backend poisoned");
        PlaybackSessionSnapshot {
            queue: backend.queue.clone(),
            ordered_queue: backend.ordered_queue.clone(),
            current_queue_index: backend.current_queue_index,
        }
    }

    pub fn next_queue_remote_track_id(&self) -> Option<String> {
        let backend = self.backend.lock().expect("playback backend poisoned");
        let next_idx = backend.current_queue_index?.checked_add(1)?;
        let next_req = backend.queue.get(next_idx)?;
        next_req
            .path
            .starts_with("remote://")
            .then(|| next_req.queue_item.id.clone())
    }

    pub fn preferences(&self) -> PlaybackPreferences {
        self.backend
            .lock()
            .expect("playback backend poisoned")
            .preferences
            .clone()
    }

    pub fn list_output_devices(&self) -> Result<Vec<OutputDeviceSnapshot>, PlaybackError> {
        list_output_devices()
    }

    pub async fn handle_output_device_change(
        &self,
        devices: &[OutputDeviceSnapshot],
    ) -> Result<Option<OutputDeviceRefresh>, PlaybackError> {
        let mut updated_preferences = None;
        let mut changed = false;

        {
            let mut backend = self.backend.lock().expect("playback backend poisoned");
            let previous_preferences = backend.preferences.clone();
            let active_device_available = device_exists(devices, &backend.output_device.id);
            let selected_device_missing = backend
                .preferences
                .output_device_id
                .as_ref()
                .is_some_and(|device_id| !device_exists(devices, device_id));

            let exclusive_no_longer_supported = backend.preferences.exclusive_mode
                && !exclusive_capable_for_devices(&backend.preferences, devices);

            #[cfg(target_os = "android")]
            let usb_newly_available = backend.preferences.output_device_id.is_none()
                && devices.iter().any(|device| device.is_usb)
                && !backend.output_device.is_usb;

            #[cfg(not(target_os = "android"))]
            let usb_newly_available = false;

            #[cfg(not(target_os = "android"))]
            let system_default_changed = backend.preferences.output_device_id.is_none()
                && devices
                    .iter()
                    .find(|device| device.is_default)
                    .is_some_and(|default_dev| default_dev.id != backend.output_device.id);

            #[cfg(target_os = "android")]
            let system_default_changed = false;

            if selected_device_missing
                || (backend.active.is_some() && !active_device_available)
                || usb_newly_available
                || system_default_changed
                || exclusive_no_longer_supported
            {
                let mut fallback_preferences = backend.preferences.clone();
                if selected_device_missing {
                    fallback_preferences.output_device_id = None;
                }
                if fallback_preferences.exclusive_mode
                    && (!exclusive_capable_for_preferences(&fallback_preferences)
                        || !exclusive_capable_for_devices(&fallback_preferences, devices))
                {
                    fallback_preferences.exclusive_mode = false;
                }
                rebind_output(&mut backend, fallback_preferences, false, Some(devices))?;
                if backend.preferences != previous_preferences {
                    updated_preferences = Some(backend.preferences.clone());
                }
                changed = true;
            } else if let Some(current_snapshot) = devices
                .iter()
                .find(|device| device.id == backend.output_device.id)
                .cloned()
            {
                let merged_snapshot =
                    snapshot_with_backend_label(current_snapshot, backend_backend_label(&backend));
                if merged_snapshot != backend.output_device {
                    backend.output_device = merged_snapshot;
                    changed = true;
                }
            } else if let Some(default_snapshot) =
                devices.iter().find(|device| device.is_default).cloned()
            {
                let merged_snapshot =
                    snapshot_with_backend_label(default_snapshot, backend_backend_label(&backend));
                if merged_snapshot != backend.output_device {
                    let mut next_preferences = backend.preferences.clone();
                    apply_device_volume_transition(
                        &backend.preferences,
                        &backend.output_device,
                        &mut next_preferences,
                        &merged_snapshot,
                    );
                    backend.preferences = next_preferences;
                    backend.shared_output = None;
                    backend.output_device = merged_snapshot;
                    if backend.preferences != previous_preferences {
                        updated_preferences = Some(backend.preferences.clone());
                    }
                    changed = true;
                }
            }
        }

        if !changed {
            return Ok(None);
        }

        let mut state = self.state.write().await;
        self.refresh_state(&mut state);
        Ok(Some(OutputDeviceRefresh {
            playback_snapshot: state.clone(),
            updated_preferences,
        }))
    }

    pub async fn update_preferences(
        &self,
        preferences: PlaybackPreferences,
    ) -> Result<PlaybackPreferencesUpdate, PlaybackError> {
        let mut next = normalize_playback_preferences(preferences);

        let canonical_preferences = {
            let mut backend = self.backend.lock().expect("playback backend poisoned");
            if output_binding_changed(&backend.preferences, &next) {
                rebind_output(&mut backend, next, true, None)?;
            } else {
                let current_device = backend.output_device.clone();
                apply_device_volume_transition(
                    &backend.preferences,
                    &current_device,
                    &mut next,
                    &current_device,
                );
                backend.preferences = next;
                apply_active_volume(&backend);
            }
            backend.preferences.clone()
        };

        let mut state = self.state.write().await;
        self.refresh_state(&mut state);
        Ok(PlaybackPreferencesUpdate {
            playback_snapshot: state.clone(),
            preferences: canonical_preferences,
        })
    }

    pub async fn play(&self) -> Result<PlaybackSnapshot, PlaybackError> {
        {
            let mut backend = self.backend.lock().expect("playback backend poisoned");
            if let Some(active) = backend.active.as_ref() {
                active.play();
                #[cfg(target_os = "android")]
                exclusive_android::update_playback_service(
                    Some(&active.request().queue_item.title),
                    Some(&active.request().queue_item.subtitle),
                    active.audio_spec().as_deref(),
                    true,
                );
            } else if let Some(request) = current_queue_request(&backend)
                .cloned()
                .or_else(|| backend.last_request.clone())
            {
                let start_position = backend.saved_position.take().unwrap_or(Duration::ZERO);
                start_request(&mut backend, request, start_position, false)?;
            }
        }

        let snapshot = {
            let mut state = self.state.write().await;
            self.refresh_state(&mut state);
            state.clone()
        };
        #[cfg(target_os = "android")]
        exclusive_android::refresh_playback_service();
        Ok(snapshot)
    }

    pub async fn play_track(
        &self,
        request: PlayTrackRequest,
    ) -> Result<PlaybackSnapshot, PlaybackError> {
        {
            let mut backend = self.backend.lock().expect("playback backend poisoned");
            backend.saved_position = None;
            backend.queue = vec![request.clone()];
            backend.ordered_queue = backend.queue.clone();
            backend.current_queue_index = Some(0);
            start_request(&mut backend, request, Duration::ZERO, false)?;
        }

        let snapshot = {
            let mut state = self.state.write().await;
            self.refresh_state(&mut state);
            state.clone()
        };
        #[cfg(target_os = "android")]
        exclusive_android::refresh_playback_service();
        Ok(snapshot)
    }

    pub async fn add_to_queue(&self, requests: Vec<PlayTrackRequest>) -> PlaybackSnapshot {
        if !requests.is_empty() {
            let mut backend = self.backend.lock().expect("playback backend poisoned");
            let queue_was_empty = backend.queue.is_empty();
            backend.queue.extend(requests.clone());
            backend.ordered_queue.extend(requests);
            if backend.current_queue_index.is_none() {
                backend.current_queue_index = Some(0);
            }
            if queue_was_empty {
                backend.last_request = backend.queue.first().cloned();
            }
        }

        let mut state = self.state.write().await;
        self.refresh_state(&mut state);
        state.clone()
    }

    pub async fn replace_queue(
        &self,
        requests: Vec<PlayTrackRequest>,
        start_playing: bool,
    ) -> Result<PlaybackSnapshot, PlaybackError> {
        {
            let mut backend = self.backend.lock().expect("playback backend poisoned");
            if let Some(stale) = backend.prewarmed.take() {
                std::thread::spawn(move || drop(stale));
            }
            backend.active = None;
            backend.saved_position = None;
            backend.queue = requests;
            backend.ordered_queue = backend.queue.clone();
            backend.current_queue_index = (!backend.queue.is_empty()).then_some(0);
            backend.last_request = backend.queue.first().cloned();

            if start_playing {
                if let Some(request) = current_queue_request(&backend).cloned() {
                    start_request(&mut backend, request, Duration::ZERO, false)?;
                }
            }
        }

        let snapshot = {
            let mut state = self.state.write().await;
            self.refresh_state(&mut state);
            state.clone()
        };
        #[cfg(target_os = "android")]
        if start_playing {
            exclusive_android::refresh_playback_service();
        }
        Ok(snapshot)
    }

    pub async fn previous_track(&self) -> Result<PlaybackSnapshot, PlaybackError> {
        {
            let mut backend = self.backend.lock().expect("playback backend poisoned");
            let restart_current = backend
                .active
                .as_ref()
                .is_some_and(|active| active.get_pos() >= Duration::from_secs(3));

            if restart_current {
                if let Some(request) = current_queue_request(&backend).cloned() {
                    start_request(&mut backend, request, Duration::ZERO, false)?;
                }
            } else if let Some(current_index) = backend.current_queue_index {
                let target_index = current_index.saturating_sub(1);
                jump_to_queue_index(&mut backend, target_index, false)?;
            }
        }

        let snapshot = {
            let mut state = self.state.write().await;
            self.refresh_state(&mut state);
            state.clone()
        };
        #[cfg(target_os = "android")]
        exclusive_android::refresh_playback_service();
        Ok(snapshot)
    }

    pub async fn next_track(&self) -> Result<PlaybackSnapshot, PlaybackError> {
        {
            let mut backend = self.backend.lock().expect("playback backend poisoned");
            if let Some(current_index) = backend.current_queue_index {
                if current_index + 1 < backend.queue.len() {
                    jump_to_queue_index(&mut backend, current_index + 1, false)?;
                }
            }
        }

        let snapshot = {
            let mut state = self.state.write().await;
            self.refresh_state(&mut state);
            state.clone()
        };
        #[cfg(target_os = "android")]
        exclusive_android::refresh_playback_service();
        Ok(snapshot)
    }

    pub async fn play_queue_index(&self, index: usize) -> Result<PlaybackSnapshot, PlaybackError> {
        {
            let mut backend = self.backend.lock().expect("playback backend poisoned");
            if index < backend.queue.len() {
                jump_to_queue_index(&mut backend, index, false)?;
            }
        }

        let snapshot = {
            let mut state = self.state.write().await;
            self.refresh_state(&mut state);
            state.clone()
        };
        #[cfg(target_os = "android")]
        exclusive_android::refresh_playback_service();
        Ok(snapshot)
    }

    pub async fn shuffle_queue(&self) -> PlaybackSnapshot {
        {
            let mut backend = self.backend.lock().expect("playback backend poisoned");
            #[cfg(target_os = "android")]
            {
                backend.prewarming_track_id = None;
            }
            if let Some(stale) = backend.prewarmed.take() {
                std::thread::spawn(move || drop(stale));
            }
            let start_index = backend
                .current_queue_index
                .map_or(0, |index| index.saturating_add(1));
            if start_index < backend.queue.len() {
                shuffle_remaining_slice(&mut backend.queue[start_index..]);
            }
        }

        let snapshot = {
            let mut state = self.state.write().await;
            self.refresh_state(&mut state);
            state.clone()
        };
        #[cfg(target_os = "android")]
        exclusive_android::refresh_playback_service();
        snapshot
    }

    pub async fn restore_queue_order(&self) -> PlaybackSnapshot {
        {
            let mut backend = self.backend.lock().expect("playback backend poisoned");
            let start_index = backend
                .current_queue_index
                .map_or(0, |index| index.saturating_add(1));
            if start_index <= backend.queue.len()
                && backend.queue.len() == backend.ordered_queue.len()
            {
                // Preserve already-played + current tracks in queue[..start_index],
                // and restore the remaining tracks in their original ordered_queue order
                // without duplicating tracks that were already played in shuffled order.
                let mut prefix_counts: std::collections::HashMap<String, usize> =
                    std::collections::HashMap::new();
                for item in &backend.queue[..start_index] {
                    *prefix_counts.entry(item.queue_item.id.clone()).or_insert(0) += 1;
                }
                let mut restored_tail = Vec::with_capacity(backend.queue.len() - start_index);
                for item in &backend.ordered_queue {
                    if let Some(count) = prefix_counts.get_mut(&item.queue_item.id) {
                        if *count > 0 {
                            *count -= 1;
                            continue;
                        }
                    }
                    restored_tail.push(item.clone());
                }
                if restored_tail.len() == backend.queue.len() - start_index {
                    backend.queue[start_index..].clone_from_slice(&restored_tail);
                }
                #[cfg(target_os = "android")]
                {
                    backend.prewarming_track_id = None;
                }
                if let Some(stale) = backend.prewarmed.take() {
                    std::thread::spawn(move || drop(stale));
                }
            }
        }

        let snapshot = {
            let mut state = self.state.write().await;
            self.refresh_state(&mut state);
            state.clone()
        };
        #[cfg(target_os = "android")]
        exclusive_android::refresh_playback_service();
        snapshot
    }

    pub fn update_queue_track_path(&self, track_id: &str, new_path: String) {
        let mut backend = self.backend.lock().expect("playback backend poisoned");
        for req in backend.queue.iter_mut() {
            if req.queue_item.id == track_id {
                req.path = new_path.clone();
            }
        }
        for req in backend.ordered_queue.iter_mut() {
            if req.queue_item.id == track_id {
                req.path = new_path.clone();
            }
        }
        if let Some(ref mut req) = backend.last_request {
            if req.queue_item.id == track_id {
                req.path = new_path;
            }
        }
    }

    pub async fn pause(&self) -> PlaybackSnapshot {
        let had_active = {
            let backend = self.backend.lock().expect("playback backend poisoned");
            if let Some(active) = backend.active.as_ref() {
                active.pause();
                backend.visualizer_tap.clear();
                #[cfg(target_os = "android")]
                exclusive_android::update_playback_service(
                    Some(&active.request().queue_item.title),
                    Some(&active.request().queue_item.subtitle),
                    active.audio_spec().as_deref(),
                    false,
                );
                true
            } else {
                false
            }
        };

        let mut state = self.state.write().await;
        self.refresh_state(&mut state);
        if had_active {
            state.status = PlaybackStatus::Paused;
        }
        state.clone()
    }

    pub async fn stop(&self) -> PlaybackSnapshot {
        {
            let mut backend = self.backend.lock().expect("playback backend poisoned");
            if let Some(active) = backend.active.as_ref() {
                backend.saved_position = Some(active.get_pos());
            }
            if let Some(stale) = backend.prewarmed.take() {
                std::thread::spawn(move || drop(stale));
            }
            backend.active = None;
            backend.visualizer_tap.clear();
        }

        #[cfg(target_os = "android")]
        exclusive_android::stop_playback_service();

        let mut state = self.state.write().await;
        self.refresh_state(&mut state);
        state.status = PlaybackStatus::Stopped;
        state.clone()
    }

    pub async fn seek(&self, position_ms: u64) -> Result<PlaybackSnapshot, PlaybackError> {
        {
            let mut backend = self.backend.lock().expect("playback backend poisoned");
            let seek_active = backend.active.as_ref().map(|active| {
                let request = active.request().clone();
                let clamped_position = clamp_position_ms(position_ms, request.queue_item.duration_ms);
                let paused = active.is_paused();
                (request, clamped_position, paused)
            });

            if let Some((request, clamped_position, paused)) = seek_active {
                start_request(
                    &mut backend,
                    request,
                    Duration::from_millis(clamped_position),
                    paused,
                )?;
            } else if let Some(request) = current_queue_request(&backend)
                .cloned()
                .or_else(|| backend.last_request.clone())
            {
                let clamped_position = clamp_position_ms(position_ms, request.queue_item.duration_ms);
                backend.saved_position = Some(Duration::from_millis(clamped_position));
            }
        }

        let mut state = self.state.write().await;
        self.refresh_state(&mut state);
        Ok(state.clone())
    }

    pub fn shutdown(&self) {
        {
            let mut backend = self.backend.lock().expect("playback backend poisoned");
            if let Some(stale) = backend.prewarmed.take() {
                std::thread::spawn(move || drop(stale));
            }
            backend.active = None;
            backend.saved_position = None;
            backend.shared_output = None;
            backend.visualizer_tap.set_enabled(false);
            backend.visualizer_tap.clear();
        }

        #[cfg(target_os = "android")]
        exclusive_android::stop_playback_service();

        if let Ok(mut state) = self.state.try_write() {
            self.refresh_state(&mut state);
            state.status = PlaybackStatus::Stopped;
            state.position_ms = 0;
        } else if tokio::runtime::Handle::try_current().is_err() {
            let mut state = self.state.blocking_write();
            self.refresh_state(&mut state);
            state.status = PlaybackStatus::Stopped;
            state.position_ms = 0;
        } else {
            let service = self.clone();
            tokio::spawn(async move {
                let mut state = service.state.write().await;
                service.refresh_state(&mut state);
                state.status = PlaybackStatus::Stopped;
                state.position_ms = 0;
            });
        }
    }

    fn refresh_state(&self, state: &mut PlaybackSnapshot) {
        let mut backend = self.backend.lock().expect("playback backend poisoned");
        sync_snapshot_queue_state(state, &backend);

        if let Some((position_ms, request, status, finished)) =
            backend.active.as_ref().map(|active| {
                let position_ms = active.get_pos().as_millis() as u64;
                (
                    position_ms,
                    active.request().clone(),
                    if active.is_paused() {
                        PlaybackStatus::Paused
                    } else {
                        PlaybackStatus::Playing
                    },
                    playback_finished(active),
                )
            })
        {
            let is_playing = status == PlaybackStatus::Playing;
            state.status = status;
            state.current_track = Some(request.queue_item.clone());
            state.position_ms = clamp_position_ms(position_ms, request.queue_item.duration_ms);

            if finished {
                backend.last_request = Some(request.clone());

                if let Some(mut next_request) = advance_queue_after_finish(&mut backend) {
                    if next_request.path.starts_with("remote://") {
                        if let Some(local_path) = find_local_cached_file(&next_request.queue_item.id) {
                            next_request.path = local_path;
                        }
                    }

                    let is_local_playable = !next_request.path.starts_with("remote://")
                        && std::path::Path::new(&next_request.path).exists();

                    if is_local_playable {
                        let has_matching_prewarmed = backend
                            .prewarmed
                            .as_ref()
                            .is_some_and(|pw| pw.request().queue_item.id == next_request.queue_item.id);

                        if has_matching_prewarmed {
                            let prewarmed = backend.prewarmed.take().unwrap();
                            #[cfg(target_os = "android")]
                            let prewarmed_spec = prewarmed.audio_spec();
                            prewarmed.play();

                            backend.last_request = Some(next_request.clone());
                            let old_active = backend.active.replace(prewarmed);
                            if let Some(old) = old_active {
                                std::thread::spawn(move || {
                                    drop(old);
                                });
                            }

                            #[cfg(target_os = "android")]
                            if let Some(audio_spec) = prewarmed_spec {
                                exclusive_android::update_playback_service(
                                    Some(&next_request.queue_item.title),
                                    Some(&next_request.queue_item.subtitle),
                                    Some(&audio_spec),
                                    true,
                                );
                            }

                            sync_snapshot_queue_state(state, &backend);
                            if let Some(active) = backend.active.as_ref() {
                                state.status = PlaybackStatus::Playing;
                                state.current_track = Some(active.request().queue_item.clone());
                                state.position_ms = 0;
                                return;
                            }
                        }

                        match start_request(&mut backend, next_request, Duration::ZERO, false) {
                            Ok(()) => {
                                sync_snapshot_queue_state(state, &backend);
                                if let Some(active) = backend.active.as_ref() {
                                    state.status = if active.is_paused() {
                                        PlaybackStatus::Paused
                                    } else {
                                        PlaybackStatus::Playing
                                    };
                                    state.current_track = Some(active.request().queue_item.clone());
                                    state.position_ms = clamp_position_ms(
                                        active.get_pos().as_millis() as u64,
                                        active.request().queue_item.duration_ms,
                                    );
                                    return;
                                }
                            }
                            Err(error) => {
                                eprintln!("failed to continue queued playback: {error}");
                            }
                        }
                    } else {
                        // The next track is a remote track or still being downloaded into cache.
                        // Keep playback alive in Buffering status with the next track so AppCore
                        // can resolve, download, and seamlessly resume playback.
                        if let Some(stale) = backend.prewarmed.take() {
                            std::thread::spawn(move || drop(stale));
                        }
                        backend.active = None;
                        backend.saved_position = None;
                        sync_snapshot_queue_state(state, &backend);
                        state.status = PlaybackStatus::Buffering;
                        state.current_track = Some(next_request.queue_item.clone());
                        state.position_ms = 0;
                        return;
                    }
                }

                if let Some(stale) = backend.prewarmed.take() {
                    std::thread::spawn(move || drop(stale));
                }
                backend.active = None;
                backend.saved_position = None;
                sync_snapshot_queue_state(state, &backend);
                state.status = PlaybackStatus::Stopped;
                state.position_ms = if request.queue_item.duration_ms > 0 {
                    request.queue_item.duration_ms
                } else {
                    position_ms
                };
                #[cfg(target_os = "android")]
                exclusive_android::stop_playback_service();
            } else if is_playing {
                let duration_ms = request.queue_item.duration_ms;
                let remaining_ms = if duration_ms > 0 {
                    duration_ms.saturating_sub(position_ms)
                } else {
                    u64::MAX
                };
                if remaining_ms <= 15_000 || position_ms >= 3_000 {
                    maybe_prewarm_next_track(&mut backend, &self.backend);
                }
            }
            return;
        }

        let current_request = current_queue_request(&backend).cloned();
        if let Some(request) = current_request {
            if state.status != PlaybackStatus::Buffering {
                state.status = PlaybackStatus::Stopped;
            }
            let different_track = state
                .current_track
                .as_ref()
                .is_none_or(|item| item.id != request.queue_item.id);
            if different_track {
                backend.saved_position = None;
                state.current_track = Some(request.queue_item.clone());
                state.position_ms = 0;
            } else if let Some(saved) = backend.saved_position {
                state.position_ms =
                    clamp_position_ms(saved.as_millis() as u64, request.queue_item.duration_ms);
            }
            return;
        }

        let last_request = backend.last_request.clone();
        if let Some(request) = last_request {
            state.status = PlaybackStatus::Stopped;
            let different_track = state
                .current_track
                .as_ref()
                .is_none_or(|item| item.id != request.queue_item.id);
            if different_track {
                backend.saved_position = None;
                state.current_track = Some(request.queue_item.clone());
                state.position_ms = 0;
            } else if let Some(saved) = backend.saved_position {
                state.position_ms =
                    clamp_position_ms(saved.as_millis() as u64, request.queue_item.duration_ms);
            }
            return;
        }

        state.status = PlaybackStatus::Stopped;
        state.current_track = None;
        state.position_ms = 0;
    }
}

fn start_request(
    backend: &mut PlaybackBackend,
    mut request: PlayTrackRequest,
    start_position: Duration,
    start_paused: bool,
) -> Result<(), PlaybackError> {
    if let Some(stale) = backend.prewarmed.take() {
        std::thread::spawn(move || drop(stale));
    }
    backend.active = None;
    backend.saved_position = None;
    backend.visualizer_tap.clear();

    let should_use_exclusive = backend.preferences.exclusive_mode || {
        #[cfg(target_os = "android")]
        {
            // On Android, always prefer the direct native AudioTrack path (AriaBitPerfectPlayer)
            // for all outputs (USB DAC, Bluetooth, wired headset, speaker).
            // It routes accurately without up-sampling and natively supports foreground service playback.
            true
        }
        #[cfg(not(target_os = "android"))]
        {
            false
        }
    };

    if should_use_exclusive {
        #[cfg(target_os = "android")]
        {
            if backend.preferences.exclusive_mode
                && !exclusive_capable_for_preferences(&backend.preferences)
            {
                backend.preferences.exclusive_mode = false;
            }
            match resolve_output_snapshot(&backend.preferences, false).and_then(|snapshot| {
                ExclusivePlayer::open(
                    &snapshot.id,
                    &request.path,
                    start_position,
                    start_paused,
                    backend.preferences.volume,
                )
                .map(|player| (player, snapshot))
            }) {
                Ok((player, snapshot)) => {
                    if let Some(resolved_duration_ms) =
                        resolve_missing_duration_ms(&mut request, player.duration_ms())
                    {
                        backfill_queue_track_duration(
                            backend,
                            &request.queue_item.id,
                            resolved_duration_ms,
                        );
                    }
                    let audio_spec = player.audio_spec_string();
                    backend.shared_output = None;
                    backend.last_request = Some(request.clone());
                    backend.output_device = snapshot;
                    backend.active = Some(ActivePlayback::Exclusive {
                        player,
                        request: request.clone(),
                    });
                    exclusive_android::update_playback_service(
                        Some(&request.queue_item.title),
                        Some(&request.queue_item.subtitle),
                        Some(&audio_spec),
                        !start_paused,
                    );
                    return Ok(());
                }
                Err(error) => {
                    if backend.preferences.exclusive_mode {
                        eprintln!(
                            "exclusive playback failed for '{}' on '{}': {error}",
                            request.path,
                            backend
                                .preferences
                                .output_device_id
                                .as_deref()
                                .unwrap_or("default output")
                        );
                        return Err(error);
                    } else {
                        eprintln!("bit-accurate direct path unavailable ({error}), falling back to shared output");
                    }
                }
            }
        }

        #[cfg(target_os = "windows")]
        {
            match resolve_output_target(&backend.preferences, false).and_then(|target| {
                ExclusivePlayer::open(
                    &target.snapshot.id,
                    &request.path,
                    start_position,
                    start_paused,
                    backend.preferences.volume,
                    backend.visualizer_tap.clone(),
                )
                .map(|player| (player, target.snapshot))
            }) {
                Ok((player, snapshot)) => {
                    if let Some(resolved_duration_ms) =
                        resolve_missing_duration_ms(&mut request, player.duration_ms())
                    {
                        backfill_queue_track_duration(
                            backend,
                            &request.queue_item.id,
                            resolved_duration_ms,
                        );
                    }
                    backend.shared_output = None;
                    backend.last_request = Some(request.clone());
                    backend.output_device = snapshot;
                    backend.active = Some(ActivePlayback::Exclusive {
                        player,
                        request: request.clone(),
                    });
                    return Ok(());
                }
                Err(error) => {
                    if backend.preferences.exclusive_mode {
                        eprintln!(
                            "exclusive playback failed for '{}' on '{}': {error}",
                            request.path,
                            backend
                                .preferences
                                .output_device_id
                                .as_deref()
                                .unwrap_or("default output")
                        );
                        return Err(error);
                    } else {
                        eprintln!("bit-accurate direct path unavailable ({error}), falling back to shared output");
                    }
                }
            }
        }

        #[cfg(not(any(target_os = "windows", target_os = "android")))]
        {
            eprintln!(
                "exclusive playback requested for '{}', but this platform does not support it",
                request.path
            );
            return Err(PlaybackError::ExclusiveModeUnavailable);
        }
    }

    if backend.shared_output.is_none() {
        let (output, output_device) = open_shared_output(&backend.preferences, false)?;
        backend.shared_output = Some(output);
        backend.output_device = output_device;
    }

    let file = File::open(&request.path).map_err(|source| PlaybackError::OpenTrack {
        path: request.path.clone(),
        source,
    })?;
    let byte_len = file.metadata().ok().map(|meta| meta.len());
    let mut decoder_builder = Decoder::builder()
        .with_data(BufReader::with_capacity(1024 * 1024, file))
        .with_seekable(true);
    if let Some(len) = byte_len {
        decoder_builder = decoder_builder.with_byte_len(len);
    }
    if let Some(extension) = std::path::Path::new(&request.path)
        .extension()
        .and_then(|value| value.to_str())
    {
        if !extension.is_empty() {
            decoder_builder = decoder_builder.with_hint(extension);
        }
    }
    let decoder = decoder_builder.build().map_err(|_| PlaybackError::DecodeTrack {
        path: request.path.clone(),
    })?;
    let decoder_duration_ms = decoder
        .total_duration()
        .map(|duration| duration.as_millis() as u64)
        .filter(|&ms| ms > 0);
    if let Some(resolved_duration_ms) =
        resolve_missing_duration_ms(&mut request, decoder_duration_ms)
    {
        backfill_queue_track_duration(backend, &request.queue_item.id, resolved_duration_ms);
    }

    let player = Player::connect_new(
        backend
            .shared_output
            .as_ref()
            .expect("shared output created")
            .mixer(),
    );
    let tapped_decoder = crate::visualizer::VisualizerTapSource::new(
        decoder,
        backend.visualizer_tap.clone(),
    );
    player.append(tapped_decoder);
    player.set_volume(backend.preferences.volume);
    if start_position > Duration::ZERO {
        let _ = player.try_seek(start_position);
    }
    if start_paused {
        player.pause();
    }

    backend.last_request = Some(request.clone());
    backend.active = Some(ActivePlayback::Shared {
        player,
        request: request.clone(),
    });
    #[cfg(target_os = "android")]
    exclusive_android::update_playback_service(
        Some(&request.queue_item.title),
        Some(&request.queue_item.subtitle),
        None,
        !start_paused,
    );
    Ok(())
}

fn clamp_position_ms(position_ms: u64, duration_ms: u64) -> u64 {
    if duration_ms > 0 {
        position_ms.min(duration_ms)
    } else {
        position_ms
    }
}

fn resolve_missing_duration_ms(
    request: &mut PlayTrackRequest,
    decoder_duration_ms: Option<u64>,
) -> Option<u64> {
    if request.queue_item.duration_ms > 0 {
        return None;
    }

    let resolved = decoder_duration_ms
        .filter(|&ms| ms > 0)
        .or_else(|| probe_audio_duration_ms(&request.path));
    if let Some(duration_ms) = resolved {
        request.queue_item.duration_ms = duration_ms;
    }
    resolved
}

fn backfill_queue_track_duration(
    backend: &mut PlaybackBackend,
    track_id: &str,
    duration_ms: u64,
) {
    if duration_ms == 0 {
        return;
    }
    for req in backend.queue.iter_mut() {
        if req.queue_item.id == track_id && req.queue_item.duration_ms == 0 {
            req.queue_item.duration_ms = duration_ms;
        }
    }
    for req in backend.ordered_queue.iter_mut() {
        if req.queue_item.id == track_id && req.queue_item.duration_ms == 0 {
            req.queue_item.duration_ms = duration_ms;
        }
    }
    if let Some(ref mut req) = backend.last_request {
        if req.queue_item.id == track_id && req.queue_item.duration_ms == 0 {
            req.queue_item.duration_ms = duration_ms;
        }
    }
}

#[cfg_attr(not(any(target_os = "windows", target_os = "android")), allow(dead_code))]
pub(super) fn duration_ms_from_codec_params(codec_params: &CodecParameters) -> Option<u64> {
    let n_frames = codec_params.n_frames?;
    if n_frames == 0 {
        return None;
    }
    if let Some(time_base) = codec_params.time_base {
        let time = time_base.calc_time(n_frames);
        let ms = time
            .seconds
            .saturating_mul(1000)
            .saturating_add((time.frac * 1000.0).round() as u64);
        if ms > 0 {
            return Some(ms);
        }
    }
    let sample_rate = codec_params.sample_rate?;
    if sample_rate == 0 {
        return None;
    }
    let ms = ((n_frames as f64 / sample_rate as f64) * 1000.0).round() as u64;
    (ms > 0).then_some(ms)
}

fn probe_audio_duration_ms(path: &str) -> Option<u64> {
    let file = File::open(path).ok()?;
    let stream = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(extension) = std::path::Path::new(path)
        .extension()
        .and_then(|value| value.to_str())
    {
        if !extension.is_empty() {
            hint.with_extension(extension);
        }
    }

    let probed = get_probe()
        .format(
            &hint,
            stream,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .ok()?;
    let mut format = probed.format;
    let track = format.default_track()?.clone();

    if let Some(duration_ms) = duration_ms_from_codec_params(&track.codec_params) {
        return Some(duration_ms);
    }

    let track_id = track.id;
    let time_base = track.codec_params.time_base;
    let sample_rate = track.codec_params.sample_rate;
    let mut total_units: u64 = 0;
    let mut max_end_ts: u64 = 0;

    loop {
        match format.next_packet() {
            Ok(packet) => {
                if packet.track_id() != track_id {
                    continue;
                }
                let dur = packet.dur();
                total_units = total_units.saturating_add(dur);
                max_end_ts = max_end_ts.max(packet.ts().saturating_add(dur));
            }
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(_) => break,
        }
    }

    let effective_units = if total_units > 0 {
        total_units
    } else {
        max_end_ts
    };
    if effective_units == 0 {
        return None;
    }

    if let Some(tb) = time_base {
        let time = tb.calc_time(effective_units);
        let ms = time
            .seconds
            .saturating_mul(1000)
            .saturating_add((time.frac * 1000.0).round() as u64);
        if ms > 0 {
            return Some(ms);
        }
    }

    let sample_rate = sample_rate?;
    if sample_rate == 0 {
        return None;
    }
    let ms = ((effective_units as f64 / sample_rate as f64) * 1000.0).round() as u64;
    (ms > 0).then_some(ms)
}

fn jump_to_queue_index(
    backend: &mut PlaybackBackend,
    index: usize,
    start_paused: bool,
) -> Result<(), PlaybackError> {
    let Some(request) = backend.queue.get(index).cloned() else {
        return Ok(());
    };

    backend.current_queue_index = Some(index);

    if let Some(prewarmed) = backend.prewarmed.take() {
        if prewarmed.request().queue_item.id == request.queue_item.id {
            #[cfg(target_os = "android")]
            let prewarmed_spec = prewarmed.audio_spec();
            prewarmed.set_volume(backend.preferences.volume);
            if !start_paused {
                prewarmed.play();
            }
            backend.last_request = Some(request.clone());
            let old_active = backend.active.replace(prewarmed);
            if let Some(old) = old_active {
                std::thread::spawn(move || {
                    drop(old);
                });
            }
            #[cfg(target_os = "android")]
            if let Some(audio_spec) = prewarmed_spec {
                exclusive_android::update_playback_service(
                    Some(&request.queue_item.title),
                    Some(&request.queue_item.subtitle),
                    Some(&audio_spec),
                    !start_paused,
                );
            }
            return Ok(());
        } else {
            std::thread::spawn(move || {
                drop(prewarmed);
            });
        }
    }

    start_request(backend, request, Duration::ZERO, start_paused)
}

fn find_local_cached_file(track_id: &str) -> Option<String> {
    #[cfg(target_os = "windows")]
    let base_cache = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("Aria")
        .join("remote_cache");

    #[cfg(target_os = "android")]
    let base_cache = aria_domain::android_cache_dir()
        .join("Aria")
        .join("remote_cache");

    #[cfg(not(any(target_os = "windows", target_os = "android")))]
    let base_cache = std::env::temp_dir()
        .join("Aria")
        .join("remote_cache");

    find_cached_file_in_dir(&base_cache, track_id)
}

fn find_cached_file_in_dir(cache_dir: &std::path::Path, track_id: &str) -> Option<String> {
    if !cache_dir.exists() {
        return None;
    }

    let clean_track_id: String = track_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = clean_track_id.trim_matches('_');
    let effective = if trimmed.is_empty() { "track" } else { trimmed };

    if let Ok(entries) = std::fs::read_dir(cache_dir) {
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let name_str = file_name.to_string_lossy();
            if name_str.starts_with(".tmp") || name_str.contains(".tmp_") {
                continue;
            }
            let p = entry.path();
            if p.file_stem().and_then(|s| s.to_str()) == Some(effective) && p.is_file() {
                return Some(p.to_string_lossy().to_string());
            }
        }
    }
    None
}

#[cfg(not(target_os = "android"))]
fn maybe_prewarm_next_track(
    _backend: &mut PlaybackBackend,
    _backend_arc: &Arc<Mutex<PlaybackBackend>>,
) {
    // Pre-warming is only used for Android AudioTrack gapless handover.
}

#[cfg(target_os = "android")]
fn maybe_prewarm_next_track(
    backend: &mut PlaybackBackend,
    backend_arc: &Arc<Mutex<PlaybackBackend>>,
) {
    let next_index = match backend
        .current_queue_index
        .and_then(|idx| (idx + 1 < backend.queue.len()).then_some(idx + 1))
    {
        Some(idx) => idx,
        None => {
            backend.prewarming_track_id = None;
            if let Some(stale) = backend.prewarmed.take() {
                std::thread::spawn(move || drop(stale));
            }
            return;
        }
    };

    let next_request = match backend.queue.get(next_index).cloned() {
        Some(req) => req,
        None => return,
    };

    if let Some(prewarmed) = &backend.prewarmed {
        if prewarmed.request().queue_item.id == next_request.queue_item.id {
            return;
        }
    }
    if backend.prewarming_track_id.as_deref() == Some(next_request.queue_item.id.as_str()) {
        return;
    }

    if let Some(stale) = backend.prewarmed.take() {
        std::thread::spawn(move || drop(stale));
    }

    // Offload file lookup, Symphonia probing, and Android AudioTrack pre-buffering onto a
    // background thread so `PlaybackService::snapshot()` / `refresh_state()` never stalls
    // the playback publisher or UI while holding `backend` and `state` locks.
    let target_track_id = next_request.queue_item.id.clone();
    backend.prewarming_track_id = Some(target_track_id.clone());
    let preferences = backend.preferences.clone();
    let backend_arc = Arc::clone(backend_arc);

    let _ = std::thread::Builder::new()
        .name("aria-prewarm".into())
        .spawn(move || {
            let mut next_request = next_request;
            let is_local_playable = !next_request.path.starts_with("remote://")
                && std::path::Path::new(&next_request.path).exists();

            if !is_local_playable {
                if let Some(local_path) = find_local_cached_file(&target_track_id) {
                    if let Ok(mut guard) = backend_arc.lock() {
                        if let Some(req) = guard
                            .queue
                            .iter_mut()
                            .find(|r| r.queue_item.id == target_track_id)
                        {
                            req.path = local_path.clone();
                        }
                    }
                    next_request.path = local_path;
                } else {
                    if let Ok(mut guard) = backend_arc.lock() {
                        if guard.prewarming_track_id.as_deref() == Some(target_track_id.as_str()) {
                            guard.prewarming_track_id = None;
                        }
                    }
                    return;
                }
            }

            let prewarm_result = resolve_output_snapshot(&preferences, false).and_then(|snapshot| {
                ExclusivePlayer::open_prewarmed(
                    &snapshot.id,
                    &next_request.path,
                    preferences.volume,
                )
                .map(|player| (player, snapshot))
            });

            match prewarm_result {
                Ok((player, _snapshot)) => {
                    let resolved_duration_ms =
                        resolve_missing_duration_ms(&mut next_request, player.duration_ms());
                    let audio_spec = player.audio_spec_string();
                    let title = next_request.queue_item.title.clone();
                    let mut discarded: Option<ActivePlayback> = None;

                    if let Ok(mut guard) = backend_arc.lock() {
                        if let Some(duration_ms) = resolved_duration_ms {
                            backfill_queue_track_duration(&mut guard, &target_track_id, duration_ms);
                        }
                        if guard.prewarming_track_id.as_deref() == Some(target_track_id.as_str()) {
                            guard.prewarming_track_id = None;
                        }
                        let still_next = guard
                            .current_queue_index
                            .and_then(|idx| guard.queue.get(idx + 1))
                            .is_some_and(|req| req.queue_item.id == target_track_id);
                        if still_next {
                            aria_domain::log_diagnostic(
                                aria_domain::DiagnosticSubsystem::Playback,
                                aria_domain::DiagnosticLogLevel::Info,
                                format!(
                                    "Successfully pre-warmed next track in lookahead buffer: '{title}' ({audio_spec})"
                                ),
                                None,
                            );
                            discarded = guard.prewarmed.replace(ActivePlayback::Exclusive {
                                player,
                                request: next_request,
                            });
                        } else {
                            discarded = Some(ActivePlayback::Exclusive {
                                player,
                                request: next_request,
                            });
                        }
                    } else {
                        discarded = Some(ActivePlayback::Exclusive {
                            player,
                            request: next_request,
                        });
                    }

                    drop(discarded);
                }
                Err(error) => {
                    if let Ok(mut guard) = backend_arc.lock() {
                        if guard.prewarming_track_id.as_deref() == Some(target_track_id.as_str()) {
                            guard.prewarming_track_id = None;
                        }
                    }
                    aria_domain::log_diagnostic(
                        aria_domain::DiagnosticSubsystem::Playback,
                        aria_domain::DiagnosticLogLevel::Debug,
                        format!(
                            "Pre-warming next track '{}' deferred: {error}",
                            next_request.queue_item.title
                        ),
                        None,
                    );
                }
            }
        });
}

fn current_queue_request(backend: &PlaybackBackend) -> Option<&PlayTrackRequest> {
    backend
        .current_queue_index
        .and_then(|index| backend.queue.get(index))
}

fn normalize_session(mut session: PlaybackSessionSnapshot) -> PlaybackSessionSnapshot {
    if session.ordered_queue.len() != session.queue.len() {
        session.ordered_queue = session.queue.clone();
    }

    session.current_queue_index = session
        .current_queue_index
        .filter(|index| *index < session.queue.len())
        .or_else(|| (!session.queue.is_empty()).then_some(0));

    session
}

fn advance_queue_after_finish(backend: &mut PlaybackBackend) -> Option<PlayTrackRequest> {
    let next_index = backend
        .current_queue_index
        .and_then(|index| (index + 1 < backend.queue.len()).then_some(index + 1))?;
    backend.current_queue_index = Some(next_index);
    backend.queue.get(next_index).cloned()
}

fn shuffle_remaining_slice(slice: &mut [PlayTrackRequest]) {
    if slice.len() < 2 {
        return;
    }

    let first_id = slice[0].queue_item.id.as_str();
    let has_distinct_ids = slice
        .iter()
        .skip(1)
        .any(|item| item.queue_item.id != first_id);

    let mut rng = thread_rng();
    if !has_distinct_ids {
        slice.shuffle(&mut rng);
        return;
    }

    let original_ids: Vec<String> = slice
        .iter()
        .map(|item| item.queue_item.id.clone())
        .collect();

    for _ in 0..8 {
        slice.shuffle(&mut rng);
        if slice
            .iter()
            .zip(original_ids.iter())
            .any(|(item, original)| item.queue_item.id != *original)
        {
            return;
        }
    }

    if let Some(swap_idx) = slice
        .iter()
        .position(|item| item.queue_item.id != slice[0].queue_item.id)
    {
        slice.swap(0, swap_idx);
    }
}

fn playback_finished(active: &ActivePlayback) -> bool {
    active.empty()
}

fn sync_snapshot_queue_state(state: &mut PlaybackSnapshot, backend: &PlaybackBackend) {
    if state.output_device != backend.output_device {
        state.output_device = backend.output_device.clone();
    }
    let queue_changed = state.queue.len() != backend.queue.len()
        || state
            .queue
            .iter()
            .zip(backend.queue.iter())
            .any(|(existing, request)| existing != &request.queue_item);
    if queue_changed {
        state.queue = backend
            .queue
            .iter()
            .map(|request| request.queue_item.clone())
            .collect();
    }
    state.current_queue_index = backend.current_queue_index;
    state.queue_depth = state.queue.len();
}

fn rebind_output(
    backend: &mut PlaybackBackend,
    preferences: PlaybackPreferences,
    strict_selected: bool,
    fallback_devices: Option<&[OutputDeviceSnapshot]>,
) -> Result<(), PlaybackError> {
    let mut preferences = normalize_playback_preferences(preferences);

    if preferences.exclusive_mode && !exclusive_capable_for_preferences(&preferences) {
        return Err(PlaybackError::ExclusiveModeUnavailable);
    }

    let resume = backend.active.as_ref().map(|active| ResumePlayback {
        request: active.request().clone(),
        position: active.get_pos(),
        paused: active.is_paused(),
    });

    #[cfg(target_os = "android")]
    let was_external = backend.output_device.is_usb
        || backend.output_device.is_bluetooth
        || backend.output_device.name.to_lowercase().contains("bluetooth")
        || backend.output_device.name.to_lowercase().contains("headset")
        || backend.output_device.name.to_lowercase().contains("buds")
        || backend.output_device.name.to_lowercase().contains("headphones");

    let resolved_snapshot = match resolve_output_snapshot(&preferences, strict_selected) {
        Ok(snapshot) => snapshot,
        Err(PlaybackError::NoOutputDevice) => match fallback_devices {
            Some(devices) => {
                resolve_output_snapshot_from_devices(&preferences, strict_selected, devices)?
            }
            None => return Err(PlaybackError::NoOutputDevice),
        },
        Err(err) => return Err(err),
    };
    apply_device_volume_transition(
        &backend.preferences,
        &backend.output_device,
        &mut preferences,
        &resolved_snapshot,
    );
    #[cfg(target_os = "android")]
    let now_speaker = resolved_snapshot.is_default
        && !resolved_snapshot.is_usb
        && !resolved_snapshot.is_bluetooth;

    if let Some(stale) = backend.prewarmed.take() {
        std::thread::spawn(move || drop(stale));
    }
    backend.preferences = preferences;
    backend.shared_output = None;
    backend.output_device = resolved_snapshot;
    backend.active = None;

    if let Some(resume) = resume {
        #[cfg(target_os = "android")]
        let should_resume = if was_external && now_speaker {
            false
        } else {
            !resume.paused
        };

        #[cfg(not(target_os = "android"))]
        let should_resume = !resume.paused;

        if should_resume {
            start_request(backend, resume.request, resume.position, false)?;
        } else {
            backend.saved_position = Some(resume.position);
            backend.last_request = Some(resume.request);
        }
    }

    Ok(())
}

fn resolve_output_snapshot_from_devices(
    preferences: &PlaybackPreferences,
    strict_selected: bool,
    devices: &[OutputDeviceSnapshot],
) -> Result<OutputDeviceSnapshot, PlaybackError> {
    if let Some(requested_id) = preferences.output_device_id.as_ref() {
        if let Some(device) = devices.iter().find(|device| device.id == *requested_id) {
            return Ok(snapshot_with_backend_label(
                device.clone(),
                output_backend_label(
                    preferences.exclusive_mode,
                    device.is_usb,
                    device.is_bluetooth,
                ),
            ));
        }

        if strict_selected {
            return Err(PlaybackError::UnknownOutputDevice {
                id: requested_id.clone(),
            });
        }
    }

    let fallback = devices
        .iter()
        .find(|device| device.is_default)
        .or_else(|| devices.first())
        .cloned()
        .ok_or(PlaybackError::NoOutputDevice)?;

    Ok(snapshot_with_backend_label(
        fallback.clone(),
        output_backend_label(
            preferences.exclusive_mode,
            fallback.is_usb,
            fallback.is_bluetooth,
        ),
    ))
}

fn apply_active_volume(backend: &PlaybackBackend) {
    let volume = backend.preferences.volume;

    if let Some(active) = backend.active.as_ref() {
        active.set_volume(volume);
    }
    if let Some(prewarmed) = backend.prewarmed.as_ref() {
        prewarmed.set_volume(volume);
    }
}

fn open_shared_output(
    preferences: &PlaybackPreferences,
    strict_selected: bool,
) -> Result<(MixerDeviceSink, OutputDeviceSnapshot), PlaybackError> {
    #[cfg(target_os = "android")]
    {
        return std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            open_shared_output_inner(preferences, strict_selected)
        }))
        .unwrap_or_else(|_| {
            Err(PlaybackError::Output(
                "Android shared audio output unavailable without active Activity context".into(),
            ))
        });
    }

    #[cfg(not(target_os = "android"))]
    {
        open_shared_output_inner(preferences, strict_selected)
    }
}

fn open_shared_output_inner(
    preferences: &PlaybackPreferences,
    strict_selected: bool,
) -> Result<(MixerDeviceSink, OutputDeviceSnapshot), PlaybackError> {
    let target = resolve_output_target(&shared_mode_preferences(preferences), strict_selected)?;
    #[allow(unused_mut)]
    let mut builder = DeviceSinkBuilder::from_device(target.device)
        .map_err(|error| PlaybackError::Output(error.to_string()))?;

    #[cfg(target_os = "android")]
    {
        if target.snapshot.is_bluetooth || exclusive_android::has_bluetooth_output() {
            exclusive_android::optimize_bluetooth_audio_default();
        }
        // 50ms default is too small on Android and causes buffer underruns (xruns).
        // 4096 frames (~90-100ms) provides reliable stability for media playback.
        builder = builder.with_buffer_size(cpal::BufferSize::Fixed(4096));
    }

    let mut output = builder
        .open_sink_or_fallback()
        .map_err(|error| PlaybackError::Output(error.to_string()))?;
    output.log_on_drop(false);
    Ok((output, target.snapshot))
}

#[cfg(target_os = "android")]
fn android_device_to_snapshot(
    dev: &exclusive_android::AndroidOutputDeviceInfo,
    is_default: bool,
    exclusive_mode: bool,
) -> OutputDeviceSnapshot {
    let id = dev.id.to_string();
    OutputDeviceSnapshot {
        id,
        name: dev.name.clone(),
        backend: output_backend_label(exclusive_mode, dev.is_usb, dev.is_bluetooth),
        is_default,
        exclusive_capable: dev.is_usb || dev.is_bluetooth,
        is_usb: dev.is_usb,
        is_bluetooth: dev.is_bluetooth,
    }
}

#[cfg(target_os = "android")]
fn list_output_devices() -> Result<Vec<OutputDeviceSnapshot>, PlaybackError> {
    let raw_devices = exclusive_android::list_android_output_devices();
    if raw_devices.is_empty() {
        return Ok(vec![OutputDeviceSnapshot {
            id: "0".into(),
            name: "Android Audio Output".into(),
            backend: output_backend_label(false, false, false),
            is_default: true,
            exclusive_capable: false,
            is_usb: false,
            is_bluetooth: false,
        }]);
    }

    let default_id = raw_devices
        .iter()
        .find(|d| d.is_usb)
        .or_else(|| raw_devices.iter().find(|d| d.is_bluetooth))
        .or_else(|| raw_devices.iter().find(|d| d.device_type == 2))
        .map(|d| d.id);

    let mut devices: Vec<OutputDeviceSnapshot> = raw_devices
        .iter()
        .map(|d| android_device_to_snapshot(d, default_id == Some(d.id), false))
        .collect();

    devices.sort_by(|left, right| {
        right
            .is_default
            .cmp(&left.is_default)
            .then_with(|| left.name.cmp(&right.name))
    });
    Ok(devices)
}

#[cfg(target_os = "windows")]
fn ensure_wasapi_com_mta_initialized() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        // cpal 0.17 caches a process-global IMMDeviceEnumerator in a static OnceLock
        // initialized on whichever thread first queries WASAPI. If that thread uses
        // cpal's thread-local STA and later exits (e.g., a Tokio worker or test thread),
        // CoUninitialize() tears down the apartment and can leave the cached enumerator
        // dangling (0xc0000005 STATUS_ACCESS_VIOLATION).
        //
        // Initialize cpal's enumerator once on a parked MTA thread so the COM MTA stays
        // alive for the process lifetime and the free-threaded IMMDeviceEnumerator can
        // be queried safely from any thread.
        let (tx, rx) = std::sync::mpsc::sync_channel(0);
        if std::thread::Builder::new()
            .name("aria-wasapi-com".into())
            .spawn(move || {
                use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
                let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                let _ = std::panic::catch_unwind(|| {
                    let _ = cpal::default_host().default_output_device();
                });
                let _ = tx.send(());
                loop {
                    std::thread::park();
                }
            })
            .is_ok()
        {
            let _ = rx.recv();
        }
    });
}

#[cfg(not(target_os = "android"))]
fn list_output_devices() -> Result<Vec<OutputDeviceSnapshot>, PlaybackError> {
    #[cfg(target_os = "windows")]
    ensure_wasapi_com_mta_initialized();

    let host = cpal::default_host();
    let default_device_id = host
        .default_output_device()
        .and_then(|device| device.id().ok())
        .map(|id| id.to_string());

    let mut devices = host
        .output_devices()
        .map_err(|error| PlaybackError::Output(error.to_string()))?
        .filter(|device| {
            if let Ok(desc) = device.description() {
                let name = desc.name().to_lowercase();
                if name.contains("sco") || name.contains("handsfree") || name.contains("telephony") || name.contains("voice") {
                    return false;
                }
            }
            true
        })
        .filter_map(|device| {
            output_device_snapshot(&device, default_device_id.as_deref(), false).ok()
        })
        .collect::<Vec<_>>();

    devices.sort_by(|left, right| {
        right
            .is_default
            .cmp(&left.is_default)
            .then_with(|| left.name.cmp(&right.name))
    });
    Ok(devices)
}

#[cfg(target_os = "android")]
fn resolve_output_snapshot(
    preferences: &PlaybackPreferences,
    strict_selected: bool,
) -> Result<OutputDeviceSnapshot, PlaybackError> {
    if preferences.exclusive_mode && !exclusive_capable_for_preferences(preferences) {
        return Err(PlaybackError::ExclusiveModeUnavailable);
    }

    let raw_devices = exclusive_android::list_android_output_devices();

    if let Some(requested_id) = preferences.output_device_id.as_ref() {
        if let Some(dev) = raw_devices.iter().find(|d| d.id.to_string() == *requested_id) {
            return Ok(android_device_to_snapshot(
                dev,
                false,
                preferences.exclusive_mode,
            ));
        }

        if strict_selected {
            return Err(PlaybackError::UnknownOutputDevice {
                id: requested_id.clone(),
            });
        }
    }

    // Automatically route to an external USB DAC when present.
    if let Some(usb_dev) = raw_devices.iter().find(|d| d.is_usb) {
        return Ok(android_device_to_snapshot(
            usb_dev,
            true,
            preferences.exclusive_mode,
        ));
    }

    // For Bluetooth, do not override with a pinned hardware port ID: Android's OS AudioPolicy
    // automatically routes default output (id "0") to the active Bluetooth A2DP device.
    if let Some(bt_dev) = raw_devices.iter().find(|d| d.is_bluetooth) {
        return Ok(OutputDeviceSnapshot {
            id: "0".into(),
            name: bt_dev.name.clone(),
            backend: output_backend_label(preferences.exclusive_mode, false, true),
            is_default: true,
            exclusive_capable: true,
            is_usb: false,
            is_bluetooth: true,
        });
    }

    let fallback_name = raw_devices
        .iter()
        .find(|d| d.device_type == 2)
        .or_else(|| raw_devices.first())
        .map(|d| d.name.clone())
        .unwrap_or_else(|| "Android Audio Output".into());

    Ok(OutputDeviceSnapshot {
        id: "0".into(),
        name: fallback_name,
        backend: output_backend_label(preferences.exclusive_mode, false, false),
        is_default: true,
        exclusive_capable: false,
        is_usb: false,
        is_bluetooth: false,
    })
}

#[cfg(not(target_os = "android"))]
fn resolve_output_snapshot(
    preferences: &PlaybackPreferences,
    strict_selected: bool,
) -> Result<OutputDeviceSnapshot, PlaybackError> {
    resolve_output_target(preferences, strict_selected).map(|target| target.snapshot)
}

fn resolve_output_target(
    preferences: &PlaybackPreferences,
    strict_selected: bool,
) -> Result<OutputTarget, PlaybackError> {
    if preferences.exclusive_mode && !exclusive_capable_for_preferences(preferences) {
        return Err(PlaybackError::ExclusiveModeUnavailable);
    }

    #[cfg(target_os = "windows")]
    ensure_wasapi_com_mta_initialized();

    let host = cpal::default_host();
    let default_device_id = host
        .default_output_device()
        .and_then(|device| device.id().ok())
        .map(|id| id.to_string());

    if let Some(requested_id) = preferences.output_device_id.as_ref() {
        if let Some(device) = output_device_by_id(&host, requested_id) {
            let snapshot = output_device_snapshot(
                &device,
                default_device_id.as_deref(),
                preferences.exclusive_mode,
            )?;
            return Ok(OutputTarget { device, snapshot });
        }

        if strict_selected {
            return Err(PlaybackError::UnknownOutputDevice {
                id: requested_id.clone(),
            });
        }
    }

    // Approach 3: If no specific device is selected (or requested device is missing in non-strict mode),
    // and an external USB DAC is present, automatically route to the USB DAC.
    // For Bluetooth, do not override with a pinned hardware port ID: Android's OS AudioPolicy
    // automatically routes default_output_device() to the active Bluetooth A2DP device.
    #[cfg(target_os = "android")]
    {
        if let Some(usb_device) = find_usb_output_device(&host) {
            let snapshot = output_device_snapshot(
                &usb_device,
                default_device_id.as_deref(),
                preferences.exclusive_mode,
            )?;
            return Ok(OutputTarget {
                device: usb_device,
                snapshot,
            });
        }
    }

    let device = host
        .default_output_device()
        .ok_or(PlaybackError::NoOutputDevice)?;
    let snapshot = output_device_snapshot(
        &device,
        default_device_id.as_deref(),
        preferences.exclusive_mode,
    )?;
    Ok(OutputTarget { device, snapshot })
}

fn output_device_by_id(host: &cpal::Host, id: &str) -> Option<cpal::Device> {
    DeviceId::from_str(id)
        .ok()
        .and_then(|device_id| host.device_by_id(&device_id))
}

fn is_usb_device_description(desc: &DeviceDescription) -> bool {
    if desc.interface_type() == cpal::InterfaceType::Usb {
        return true;
    }

    let name = desc.name().to_lowercase();
    if name.contains("usb") || name.contains("dac") {
        return true;
    }

    for candidate in desc.extended() {
        let lower = candidate.to_lowercase();
        if lower.contains("usb") || lower.contains("dac") {
            return true;
        }
    }

    if let Some(driver) = desc.driver() {
        let lower = driver.to_lowercase();
        if lower.contains("usb") || lower.contains("dac") {
            return true;
        }
    }

    false
}

#[allow(dead_code)]
fn is_bluetooth_device_description(desc: &DeviceDescription) -> bool {
    let name = desc.name().to_lowercase();
    if name.contains("sco") || name.contains("handsfree") || name.contains("telephony") || name.contains("voice") || name.contains("call") {
        return false;
    }

    for candidate in desc.extended() {
        let lower = candidate.to_lowercase();
        if lower.contains("sco") || lower.contains("handsfree") || lower.contains("telephony") || lower.contains("voice") || lower.contains("call") {
            return false;
        }
    }

    if let Some(driver) = desc.driver() {
        let lower = driver.to_lowercase();
        if lower.contains("sco") || lower.contains("handsfree") || lower.contains("telephony") || lower.contains("voice") || lower.contains("call") {
            return false;
        }
    }

    if desc.interface_type() == cpal::InterfaceType::Bluetooth {
        return true;
    }

    if name.contains("bluetooth") || name.contains("a2dp") || name.contains("ble") {
        return true;
    }

    for candidate in desc.extended() {
        let lower = candidate.to_lowercase();
        if lower.contains("bluetooth") || lower.contains("a2dp") || lower.contains("ble") {
            return true;
        }
    }

    if let Some(driver) = desc.driver() {
        let lower = driver.to_lowercase();
        if lower.contains("bluetooth") || lower.contains("a2dp") || lower.contains("ble") {
            return true;
        }
    }

    false
}

#[allow(dead_code)]
fn find_usb_output_device(host: &cpal::Host) -> Option<cpal::Device> {
    let devices = host.output_devices().ok()?;
    for device in devices {
        if let Ok(desc) = device.description() {
            if is_usb_device_description(&desc) {
                return Some(device);
            }
        }
    }
    None
}

#[allow(dead_code)]
fn find_bluetooth_output_device(host: &cpal::Host) -> Option<cpal::Device> {
    let devices = host.output_devices().ok()?;
    for device in devices {
        if let Ok(desc) = device.description() {
            if is_bluetooth_device_description(&desc) {
                return Some(device);
            }
        }
        #[cfg(target_os = "android")]
        {
            if let Ok(id) = device.id() {
                if let Ok(id_int) = id.to_string().parse::<i32>() {
                    if exclusive_android::is_bluetooth_device_id(id_int) {
                        return Some(device);
                    }
                }
            }
        }
    }
    None
}

fn output_device_snapshot(
    device: &cpal::Device,
    default_device_id: Option<&str>,
    exclusive_mode: bool,
) -> Result<OutputDeviceSnapshot, PlaybackError> {
    let description = device
        .description()
        .map_err(|error| PlaybackError::Output(error.to_string()))?;
    let id = device
        .id()
        .map_err(|error| PlaybackError::Output(error.to_string()))?
        .to_string();

    let is_usb = is_usb_device_description(&description);
    #[allow(unused_mut)]
    let mut is_bluetooth = is_bluetooth_device_description(&description);

    #[cfg(target_os = "android")]
    {
        if !is_bluetooth {
            if let Ok(id_int) = id.parse::<i32>() {
                if exclusive_android::is_bluetooth_device_id(id_int) {
                    is_bluetooth = true;
                }
            }
        }
    }

    let exclusive_capable = is_exclusive_capable_device(&id, is_usb, is_bluetooth);

    Ok(OutputDeviceSnapshot {
        is_default: default_device_id == Some(id.as_str()),
        id,
        name: preferred_output_device_name(&description),
        backend: output_backend_label(exclusive_mode, is_usb, is_bluetooth),
        exclusive_capable,
        is_usb,
        is_bluetooth,
    })
}

fn preferred_output_device_name(description: &DeviceDescription) -> String {
    let primary = description.name().trim();

    for candidate in description.extended() {
        let trimmed = candidate.trim();
        if !trimmed.is_empty() && !same_label(trimmed, primary) {
            return trimmed.to_string();
        }
    }

    if let Some(driver) = description.driver() {
        let trimmed = driver.trim();
        if !trimmed.is_empty() && !same_label(trimmed, primary) {
            return format!("{primary} ({trimmed})");
        }
    }

    primary.to_string()
}

fn same_label(left: &str, right: &str) -> bool {
    left.eq_ignore_ascii_case(right)
}

fn exclusive_capable_for_devices(
    preferences: &PlaybackPreferences,
    devices: &[OutputDeviceSnapshot],
) -> bool {
    if !preferences.exclusive_mode || devices.is_empty() {
        return true;
    }

    let target = match preferences.output_device_id.as_deref() {
        Some(device_id) => devices.iter().find(|device| device.id == device_id),
        None => devices
            .iter()
            .find(|device| device.is_default)
            .or_else(|| devices.first()),
    };

    target.is_some_and(|device| device.exclusive_capable)
}

fn exclusive_capable_for_preferences(preferences: &PlaybackPreferences) -> bool {
    if !preferences.exclusive_mode {
        return true;
    }

    match preferences.output_device_id.as_deref() {
        Some(device_id) => is_exclusive_capable_device_id(device_id),
        None => {
            #[cfg(target_os = "windows")]
            {
                true
            }
            #[cfg(target_os = "android")]
            {
                exclusive_android::has_usb_output() || exclusive_android::has_bluetooth_output()
            }
            #[cfg(not(any(target_os = "windows", target_os = "android")))]
            {
                false
            }
        }
    }
}

fn is_exclusive_capable_device(device_id: &str, is_usb: bool, is_bluetooth: bool) -> bool {
    #[cfg(target_os = "windows")]
    {
        let _ = (is_usb, is_bluetooth);
        is_wasapi_device_id(device_id)
    }

    #[cfg(target_os = "android")]
    {
        let _ = device_id;
        is_usb || is_bluetooth
    }

    #[cfg(not(any(target_os = "windows", target_os = "android")))]
    {
        let _ = (device_id, is_usb, is_bluetooth);
        false
    }
}

fn is_exclusive_capable_device_id(device_id: &str) -> bool {
    #[cfg(target_os = "windows")]
    {
        is_wasapi_device_id(device_id)
    }

    #[cfg(target_os = "android")]
    {
        if exclusive_android::list_android_output_devices()
            .iter()
            .any(|dev| dev.id.to_string() == device_id && (dev.is_usb || dev.is_bluetooth))
        {
            return true;
        }
        if let Ok(id_int) = device_id.parse::<i32>() {
            if exclusive_android::is_bluetooth_device_id(id_int) {
                return true;
            }
        }
        false
    }

    #[cfg(not(any(target_os = "windows", target_os = "android")))]
    {
        let _ = device_id;
        false
    }
}

fn output_backend_label(exclusive_mode: bool, is_usb: bool, is_bluetooth: bool) -> String {
    if cfg!(target_os = "windows") {
        if exclusive_mode {
            "WASAPI exclusive".into()
        } else {
            "rodio / WASAPI shared".into()
        }
    } else if cfg!(target_os = "android") {
        if is_bluetooth {
            #[cfg(target_os = "android")]
            {
                if let Some(desc) = exclusive_android::get_active_bluetooth_description() {
                    return format!("Android Bluetooth HD ({desc})");
                }
            }
            if exclusive_mode {
                "Android Bluetooth HD direct".into()
            } else {
                "Android Bluetooth HD".into()
            }
        } else if exclusive_mode {
            "Android bit-perfect direct".into()
        } else if is_usb {
            "rodio / AAudio shared (USB)".into()
        } else {
            "rodio / AAudio shared".into()
        }
    } else {
        "rodio".into()
    }
}

fn backend_backend_label(backend: &PlaybackBackend) -> String {
    let is_usb = backend.output_device.is_usb;
    let is_bluetooth = backend.output_device.is_bluetooth;
    match backend.active {
        #[cfg(any(target_os = "windows", target_os = "android"))]
        Some(ActivePlayback::Exclusive { .. }) => output_backend_label(true, is_usb, is_bluetooth),
        Some(ActivePlayback::Shared { .. }) => output_backend_label(false, is_usb, is_bluetooth),
        None => output_backend_label(backend.preferences.exclusive_mode, is_usb, is_bluetooth),
    }
}

fn snapshot_with_backend_label(
    mut snapshot: OutputDeviceSnapshot,
    backend_label: String,
) -> OutputDeviceSnapshot {
    snapshot.backend = backend_label;
    snapshot
}

fn shared_mode_preferences(preferences: &PlaybackPreferences) -> PlaybackPreferences {
    let mut shared = preferences.clone();
    shared.exclusive_mode = false;
    shared
}

fn output_binding_changed(
    current: &PlaybackPreferences,
    next: &PlaybackPreferences,
) -> bool {
    current.output_device_id != next.output_device_id
        || current.exclusive_mode != next.exclusive_mode
}

fn volume_key_for_device(device: &OutputDeviceSnapshot) -> Option<String> {
    if device.backend == "placeholder" {
        return None;
    }

    #[cfg(target_os = "android")]
    {
        let name = device.name.trim();
        if !name.is_empty() {
            return Some(format!("android:{name}"));
        }
    }

    let id = device.id.trim();
    if id.is_empty() {
        None
    } else {
        Some(id.to_string())
    }
}

fn merge_device_volumes(
    authoritative: &std::collections::BTreeMap<String, f32>,
    incoming: &std::collections::BTreeMap<String, f32>,
) -> std::collections::BTreeMap<String, f32> {
    let mut merged = std::collections::BTreeMap::new();
    for (key, volume) in incoming {
        let trimmed = key.trim();
        if !trimmed.is_empty() {
            merged.insert(trimmed.to_string(), normalize_volume(*volume));
        }
    }
    for (key, volume) in authoritative {
        let trimmed = key.trim();
        if !trimmed.is_empty() {
            merged.insert(trimmed.to_string(), normalize_volume(*volume));
        }
    }
    merged
}

fn apply_startup_device_volume(
    preferences: &mut PlaybackPreferences,
    active_device: &OutputDeviceSnapshot,
) {
    let Some(key) = volume_key_for_device(active_device) else {
        return;
    };

    if let Some(&saved_volume) = preferences.device_volumes.get(&key) {
        preferences.volume = normalize_volume(saved_volume);
    } else {
        preferences.device_volumes.insert(key, preferences.volume);
    }
}

fn apply_device_volume_transition(
    current_preferences: &PlaybackPreferences,
    current_device: &OutputDeviceSnapshot,
    next_preferences: &mut PlaybackPreferences,
    next_device: &OutputDeviceSnapshot,
) {
    let current_volume = normalize_volume(current_preferences.volume);
    let old_key = volume_key_for_device(current_device);
    let new_key = volume_key_for_device(next_device);

    next_preferences.device_volumes = merge_device_volumes(
        &current_preferences.device_volumes,
        &next_preferences.device_volumes,
    );

    if old_key != new_key {
        if let Some(key) = old_key {
            next_preferences.device_volumes.insert(key, current_volume);
        }
        if let Some(key) = new_key {
            if let Some(&saved_volume) = next_preferences.device_volumes.get(&key) {
                next_preferences.volume = normalize_volume(saved_volume);
            } else {
                next_preferences.volume = current_volume;
                next_preferences
                    .device_volumes
                    .insert(key, next_preferences.volume);
            }
        }
    } else {
        next_preferences.volume = normalize_volume(next_preferences.volume);
        if let Some(key) = new_key {
            next_preferences
                .device_volumes
                .insert(key, next_preferences.volume);
        }
    }
}

fn normalize_playback_preferences(
    mut preferences: PlaybackPreferences,
) -> PlaybackPreferences {
    preferences.volume = normalize_volume(preferences.volume);
    preferences.device_volumes = preferences
        .device_volumes
        .into_iter()
        .filter_map(|(key, volume)| {
            let trimmed = key.trim();
            (!trimmed.is_empty()).then(|| (trimmed.to_string(), normalize_volume(volume)))
        })
        .collect();
    preferences
}

fn normalize_volume(volume: f32) -> f32 {
    if !volume.is_finite() {
        return 1.0;
    }

    volume.clamp(0.0, 1.0)
}

fn device_exists(devices: &[OutputDeviceSnapshot], device_id: &str) -> bool {
    devices.iter().any(|device| device.id == device_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aria_domain::QueueItem;

    #[tokio::test]
    async fn test_stop_resets_playback_to_stopped_and_preserves_position() {
        let queue_item = QueueItem {
            id: "track-1".into(),
            title: "Test Track".into(),
            subtitle: "Test Artist".into(),
            duration_ms: 180_000,
        };
        let request = PlayTrackRequest {
            path: "nonexistent.flac".into(),
            queue_item: queue_item.clone(),
        };

        let session = PlaybackSessionSnapshot {
            queue: vec![request.clone()],
            ordered_queue: vec![request.clone()],
            current_queue_index: Some(0),
        };

        let service = PlaybackService::with_session(PlaybackPreferences::default(), session);
        let snapshot = service.snapshot().await;
        assert_eq!(snapshot.status, PlaybackStatus::Stopped);
        assert_eq!(snapshot.current_track, Some(queue_item));

        // Simulate seek / saved position when stopped
        service.seek(45_000).await.expect("seek should succeed");
        let after_seek = service.snapshot().await;
        assert_eq!(after_seek.status, PlaybackStatus::Stopped);
        assert_eq!(after_seek.position_ms, 45_000);

        let stopped_snapshot = service.stop().await;
        assert_eq!(stopped_snapshot.status, PlaybackStatus::Stopped);
        assert_eq!(stopped_snapshot.position_ms, 45_000);
    }

    #[tokio::test]
    async fn test_play_queue_index_updates_current_index() {
        let q1 = QueueItem {
            id: "track-1".into(),
            title: "Track 1".into(),
            subtitle: "".into(),
            duration_ms: 100_000,
        };
        let q2 = QueueItem {
            id: "track-2".into(),
            title: "Track 2".into(),
            subtitle: "".into(),
            duration_ms: 200_000,
        };
        let r1 = PlayTrackRequest {
            path: "nonexistent1.flac".into(),
            queue_item: q1.clone(),
        };
        let r2 = PlayTrackRequest {
            path: "nonexistent2.flac".into(),
            queue_item: q2.clone(),
        };

        let session = PlaybackSessionSnapshot {
            queue: vec![r1.clone(), r2.clone()],
            ordered_queue: vec![r1.clone(), r2.clone()],
            current_queue_index: Some(0),
        };

        let service = PlaybackService::with_session(PlaybackPreferences::default(), session);
        let snapshot = service.snapshot().await;
        assert_eq!(snapshot.current_queue_index, Some(0));

        let res = service.play_queue_index(1).await;
        // Nonexistent file fails to open, but backend.current_queue_index is updated to 1
        assert!(res.is_err());
        let backend = service.backend.lock().unwrap();
        assert_eq!(backend.current_queue_index, Some(1));
    }

    #[test]
    fn test_is_usb_device_description_matches_usb_interface_and_name() {
        let desc = rodio::cpal::DeviceDescriptionBuilder::new("AudioQuest DragonFly")
            .interface_type(cpal::InterfaceType::Usb)
            .build();
        assert!(is_usb_device_description(&desc));

        let desc_by_name = rodio::cpal::DeviceDescriptionBuilder::new("FiiO KA3 USB DAC")
            .interface_type(cpal::InterfaceType::Unknown)
            .build();
        assert!(is_usb_device_description(&desc_by_name));

        let desc_speaker = rodio::cpal::DeviceDescriptionBuilder::new("Speaker")
            .interface_type(cpal::InterfaceType::BuiltIn)
            .build();
        assert!(!is_usb_device_description(&desc_speaker));
    }

    #[test]
    fn test_output_device_snapshot_includes_is_usb() {
        let snapshot = OutputDeviceSnapshot {
            id: "usb-1".into(),
            name: "DragonFly Red".into(),
            backend: "rodio / AAudio shared (USB)".into(),
            exclusive_capable: true,
            is_default: false,
            is_usb: true,
            is_bluetooth: false,
        };
        assert!(snapshot.is_usb);
        assert!(!snapshot.is_bluetooth);
        assert_eq!(snapshot.id, "usb-1");
        assert_eq!(snapshot.backend, "rodio / AAudio shared (USB)");
    }

    #[test]
    fn test_output_device_snapshot_includes_is_bluetooth() {
        let snapshot = OutputDeviceSnapshot {
            id: "bt-1".into(),
            name: "WH-1000XM5".into(),
            backend: "Android Bluetooth HD (LDAC 96kHz / 24-bit @ 990kbps)".into(),
            exclusive_capable: true,
            is_default: false,
            is_usb: false,
            is_bluetooth: true,
        };
        assert!(snapshot.is_bluetooth);
        assert!(!snapshot.is_usb);
        assert_eq!(snapshot.id, "bt-1");
        assert_eq!(snapshot.backend, "Android Bluetooth HD (LDAC 96kHz / 24-bit @ 990kbps)");
    }

    #[test]
    fn test_is_bluetooth_device_description_matches_interface_and_name() {
        let desc = rodio::cpal::DeviceDescriptionBuilder::new("Sony WH-1000XM4")
            .interface_type(cpal::InterfaceType::Bluetooth)
            .build();
        assert!(is_bluetooth_device_description(&desc));

        let desc_name = rodio::cpal::DeviceDescriptionBuilder::new("Bluetooth audio receiver")
            .interface_type(cpal::InterfaceType::Unknown)
            .build();
        assert!(is_bluetooth_device_description(&desc_name));

        let desc_speaker = rodio::cpal::DeviceDescriptionBuilder::new("Speaker")
            .interface_type(cpal::InterfaceType::BuiltIn)
            .build();
        assert!(!is_bluetooth_device_description(&desc_speaker));
    }

    #[test]
    fn test_is_bluetooth_device_description_rejects_sco_and_handsfree() {
        let desc_sco = rodio::cpal::DeviceDescriptionBuilder::new("BT SCO Headset")
            .interface_type(cpal::InterfaceType::Bluetooth)
            .build();
        assert!(!is_bluetooth_device_description(&desc_sco));

        let desc_hf = rodio::cpal::DeviceDescriptionBuilder::new("HandsFreeLink")
            .interface_type(cpal::InterfaceType::Bluetooth)
            .build();
        assert!(!is_bluetooth_device_description(&desc_hf));
    }

    #[tokio::test]
    async fn test_shutdown_inside_tokio_runtime_does_not_panic() {
        let service = PlaybackService::new();
        service.shutdown();
        // Calling shutdown multiple times (e.g., CloseRequested + Exit) must also remain safe.
        service.shutdown();
        let snapshot = service.snapshot().await;
        assert_eq!(snapshot.status, PlaybackStatus::Stopped);
        assert_eq!(snapshot.position_ms, 0);
    }

    #[test]
    fn test_find_cached_file_ignores_tmp_suffix_and_prefix_collisions() {
        let dir = std::env::temp_dir().join(format!(
            "aria_playback_cache_match_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        std::fs::write(dir.join("trk_1.flac.tmp_1234_1"), b"partial").unwrap();
        std::fs::write(dir.join("trk_10.flac"), b"other track").unwrap();

        assert_eq!(find_cached_file_in_dir(&dir, "trk_1"), None);

        std::fs::write(dir.join("trk_1.flac"), b"complete").unwrap();
        let matched = find_cached_file_in_dir(&dir, "trk_1").expect("should match exact stem");
        assert!(matched.ends_with("trk_1.flac"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn test_pause_when_stopped_stays_stopped() {
        let service = PlaybackService::new();
        let snapshot = service.pause().await;
        assert_eq!(snapshot.status, PlaybackStatus::Stopped);
    }

    #[tokio::test]
    async fn test_restore_queue_order_does_not_duplicate_played_tracks() {
        let service = PlaybackService::new();
        let make_req = |id: &str| PlayTrackRequest {
            path: format!("/tmp/{id}.flac"),
            queue_item: aria_domain::QueueItem {
                id: id.into(),
                title: id.into(),
                subtitle: String::new(),
                duration_ms: 1_000,
            },
        };
        let ordered = vec![make_req("t1"), make_req("t2"), make_req("t3"), make_req("t4")];
        {
            let mut backend = service.backend.lock().unwrap();
            backend.ordered_queue = ordered.clone();
            // Simulate shuffled queue where t3 was played first (index 0) and t1 is current (index 1)
            backend.queue = vec![make_req("t3"), make_req("t1"), make_req("t4"), make_req("t2")];
            backend.current_queue_index = Some(1);
        }

        let snapshot = service.restore_queue_order().await;
        let ids: Vec<&str> = snapshot.queue.iter().map(|q| q.id.as_str()).collect();
        // Prefix [t3, t1] stays intact; remaining tracks [t2, t4] restored in original order without duplicates
        assert_eq!(ids, vec!["t3", "t1", "t2", "t4"]);
    }

    #[tokio::test]
    async fn test_shuffle_queue_shuffles_only_remaining_tracks_and_changes_order() {
        let service = PlaybackService::new();
        let make_req = |id: &str| PlayTrackRequest {
            path: format!("/tmp/{id}.flac"),
            queue_item: aria_domain::QueueItem {
                id: id.into(),
                title: id.into(),
                subtitle: String::new(),
                duration_ms: 1_000,
            },
        };
        let initial = vec![
            make_req("t1"),
            make_req("t2"),
            make_req("t3"),
            make_req("t4"),
            make_req("t5"),
        ];
        {
            let mut backend = service.backend.lock().unwrap();
            backend.ordered_queue = initial.clone();
            backend.queue = initial;
            backend.current_queue_index = Some(1);
            #[cfg(target_os = "android")]
            {
                backend.prewarming_track_id = Some("t3".into());
            }
        }

        let first = service.shuffle_queue().await;
        let first_ids: Vec<&str> = first.queue.iter().map(|q| q.id.as_str()).collect();
        assert_eq!(first.current_queue_index, Some(1));
        assert_eq!(&first_ids[..2], &["t1", "t2"]);
        assert_ne!(&first_ids[2..], &["t3", "t4", "t5"]);
        let mut sorted_first_tail = first_ids[2..].to_vec();
        sorted_first_tail.sort();
        assert_eq!(sorted_first_tail, vec!["t3", "t4", "t5"]);
        #[cfg(target_os = "android")]
        assert_eq!(service.backend.lock().unwrap().prewarming_track_id, None);

        // Repeated shuffles keep shuffling remaining tracks rather than reverting
        let second = service.shuffle_queue().await;
        let second_ids: Vec<&str> = second.queue.iter().map(|q| q.id.as_str()).collect();
        assert_eq!(second.current_queue_index, Some(1));
        assert_eq!(&second_ids[..2], &["t1", "t2"]);
        assert_ne!(&second_ids[2..], &first_ids[2..]);
        let mut sorted_second_tail = second_ids[2..].to_vec();
        sorted_second_tail.sort();
        assert_eq!(sorted_second_tail, vec!["t3", "t4", "t5"]);
    }

    #[tokio::test]
    async fn test_shuffle_queue_handles_two_remaining_last_track_and_duplicates() {
        let service = PlaybackService::new();
        let make_req = |id: &str| PlayTrackRequest {
            path: format!("/tmp/{id}.flac"),
            queue_item: aria_domain::QueueItem {
                id: id.into(),
                title: id.into(),
                subtitle: String::new(),
                duration_ms: 1_000,
            },
        };

        // Two distinct remaining tracks always swap order
        {
            let mut backend = service.backend.lock().unwrap();
            backend.queue = vec![make_req("t1"), make_req("t2"), make_req("t3")];
            backend.ordered_queue = backend.queue.clone();
            backend.current_queue_index = Some(0);
        }
        let after_first = service.shuffle_queue().await;
        let ids_first: Vec<&str> = after_first.queue.iter().map(|q| q.id.as_str()).collect();
        assert_eq!(ids_first, vec!["t1", "t3", "t2"]);

        let after_second = service.shuffle_queue().await;
        let ids_second: Vec<&str> = after_second.queue.iter().map(|q| q.id.as_str()).collect();
        assert_eq!(ids_second, vec!["t1", "t2", "t3"]);

        // Playing the last track leaves queue intact
        {
            let mut backend = service.backend.lock().unwrap();
            backend.current_queue_index = Some(2);
        }
        let at_end = service.shuffle_queue().await;
        let ids_end: Vec<&str> = at_end.queue.iter().map(|q| q.id.as_str()).collect();
        assert_eq!(ids_end, vec!["t1", "t2", "t3"]);

        // Identical remaining track IDs complete without looping
        {
            let mut backend = service.backend.lock().unwrap();
            backend.queue = vec![make_req("t1"), make_req("dup"), make_req("dup")];
            backend.ordered_queue = backend.queue.clone();
            backend.current_queue_index = Some(0);
        }
        let dup_result = service.shuffle_queue().await;
        let ids_dup: Vec<&str> = dup_result.queue.iter().map(|q| q.id.as_str()).collect();
        assert_eq!(ids_dup, vec!["t1", "dup", "dup"]);
    }

    #[test]
    fn test_playback_finished_requires_empty_sink_even_if_duration_exceeded() {
        use rodio::Source;
        use std::num::NonZero;

        let channels = NonZero::new(2).unwrap();
        let sample_rate = NonZero::new(44_100).unwrap();
        let (mixer, _mixer_source) = rodio::mixer::mixer(channels, sample_rate);
        let player = Player::connect_new(&mixer);
        player.pause();
        // Append a 10-second silent source while metadata claims a shorter duration (5s).
        // playback_finished must wait for the audio sink to actually empty rather than
        // cutting off playback early based on duration_ms metadata.
        player.append(
            rodio::source::Zero::new(channels, sample_rate).take_duration(Duration::from_secs(10)),
        );

        let request = PlayTrackRequest {
            path: "test.flac".into(),
            queue_item: QueueItem {
                id: "track-short-meta".into(),
                title: "Short Meta".into(),
                subtitle: String::new(),
                duration_ms: 5_000,
            },
        };

        let active = ActivePlayback::Shared {
            player,
            request: request.clone(),
        };

        assert!(!active.empty());
        assert!(!playback_finished(&active));

        let empty_player = Player::connect_new(&mixer);
        let empty_active = ActivePlayback::Shared {
            player: empty_player,
            request,
        };
        assert!(empty_active.empty());
        assert!(playback_finished(&empty_active));
    }

    fn write_test_pcm_wav(path: &std::path::Path, sample_rate: u32, channels: u16, num_frames: u32) {
        let bits_per_sample: u16 = 16;
        let byte_rate = sample_rate * u32::from(channels) * u32::from(bits_per_sample / 8);
        let block_align = channels * (bits_per_sample / 8);
        let data_size = num_frames * u32::from(block_align);
        let riff_size = 36 + data_size;

        let mut bytes = Vec::with_capacity((44 + data_size) as usize);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&riff_size.to_le_bytes());
        bytes.extend_from_slice(b"WAVE");
        bytes.extend_from_slice(b"fmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes()); // PCM
        bytes.extend_from_slice(&channels.to_le_bytes());
        bytes.extend_from_slice(&sample_rate.to_le_bytes());
        bytes.extend_from_slice(&byte_rate.to_le_bytes());
        bytes.extend_from_slice(&block_align.to_le_bytes());
        bytes.extend_from_slice(&bits_per_sample.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_size.to_le_bytes());
        bytes.resize(44 + data_size as usize, 0u8);

        std::fs::write(path, bytes).expect("should write temporary wav fixture");
    }

    #[test]
    fn test_clamp_position_ms_does_not_zero_out_unknown_duration() {
        assert_eq!(clamp_position_ms(12_345, 0), 12_345);
        assert_eq!(clamp_position_ms(12_345, 60_000), 12_345);
        assert_eq!(clamp_position_ms(90_000, 60_000), 60_000);
    }

    #[tokio::test]
    async fn test_refresh_state_advances_position_when_duration_is_zero() {
        use std::num::NonZero;

        let channels = NonZero::new(2).unwrap();
        let sample_rate = NonZero::new(44_100).unwrap();
        let (mixer, mut mixer_source) = rodio::mixer::mixer(channels, sample_rate);
        let player = Player::connect_new(&mixer);
        player.append(
            rodio::source::Zero::new(channels, sample_rate).take_duration(Duration::from_secs(5)),
        );

        // Consume 1 second of stereo samples from the mixer so player.get_pos() advances to ~1000ms.
        for _ in 0..(44_100 * 2) {
            let _ = mixer_source.next();
        }

        let request = PlayTrackRequest {
            path: "unknown-duration.flac".into(),
            queue_item: QueueItem {
                id: "track-zero-dur".into(),
                title: "Unknown Duration Track".into(),
                subtitle: String::new(),
                duration_ms: 0,
            },
        };

        let service = PlaybackService::new();
        {
            let mut backend = service.backend.lock().unwrap();
            backend.queue = vec![request.clone()];
            backend.ordered_queue = vec![request.clone()];
            backend.current_queue_index = Some(0);
            backend.active = Some(ActivePlayback::Shared { player, request });
        }

        let snapshot = service.snapshot().await;
        assert_eq!(snapshot.status, PlaybackStatus::Playing);
        assert!(
            snapshot.position_ms >= 900,
            "expected position_ms to advance even when duration_ms == 0, got {}",
            snapshot.position_ms
        );
    }

    #[test]
    fn test_resolve_missing_duration_and_backfill_queue_from_wav_fixture() {
        let wav_path = std::env::temp_dir().join(format!(
            "aria_playback_duration_probe_{}.wav",
            std::process::id()
        ));
        write_test_pcm_wav(&wav_path, 44_100, 2, 66_150); // 1.5 seconds

        let mut request = PlayTrackRequest {
            path: wav_path.to_string_lossy().into_owned(),
            queue_item: QueueItem {
                id: "wav-zero".into(),
                title: "Fixture".into(),
                subtitle: String::new(),
                duration_ms: 0,
            },
        };

        let resolved = resolve_missing_duration_ms(&mut request, None);
        assert_eq!(resolved, Some(1_500));
        assert_eq!(request.queue_item.duration_ms, 1_500);

        let mut backend = PlaybackBackend::default();
        let zero_req = PlayTrackRequest {
            path: wav_path.to_string_lossy().into_owned(),
            queue_item: QueueItem {
                id: "wav-zero".into(),
                title: "Fixture".into(),
                subtitle: String::new(),
                duration_ms: 0,
            },
        };
        backend.queue = vec![zero_req.clone()];
        backend.ordered_queue = vec![zero_req.clone()];
        backend.last_request = Some(zero_req);

        backfill_queue_track_duration(&mut backend, "wav-zero", 1_500);
        assert_eq!(backend.queue[0].queue_item.duration_ms, 1_500);
        assert_eq!(backend.ordered_queue[0].queue_item.duration_ms, 1_500);
        assert_eq!(
            backend.last_request.as_ref().unwrap().queue_item.duration_ms,
            1_500
        );

        let _ = std::fs::remove_file(&wav_path);
    }

    fn make_output_device(id: &str, name: &str, is_default: bool) -> OutputDeviceSnapshot {
        OutputDeviceSnapshot {
            id: id.into(),
            name: name.into(),
            backend: "rodio / WASAPI shared".into(),
            exclusive_capable: true,
            is_default,
            is_usb: id.contains("dac"),
            is_bluetooth: false,
        }
    }

    #[test]
    fn test_startup_volume_seeds_legacy_preferences_and_restores_saved_device_volume() {
        let speaker = make_output_device("wasapi:speaker", "Internal Speaker", true);
        let dac = make_output_device("wasapi:usb-dac", "External USB DAC", false);

        // Legacy upgrade: no device_volumes saved yet -> seed active device from legacy volume
        let mut legacy = PlaybackPreferences {
            output_device_id: None,
            exclusive_mode: false,
            volume: 0.35,
            device_volumes: std::collections::BTreeMap::new(),
        };
        apply_startup_device_volume(&mut legacy, &speaker);
        assert!((legacy.volume - 0.35).abs() < f32::EPSILON);
        assert!(
            (legacy.device_volumes[&volume_key_for_device(&speaker).unwrap()] - 0.35).abs()
                < f32::EPSILON
        );

        // Restart when OS default switched to DAC while app was closed -> restore DAC's saved volume
        legacy
            .device_volumes
            .insert(volume_key_for_device(&dac).unwrap(), 1.0);
        apply_startup_device_volume(&mut legacy, &dac);
        assert!((legacy.volume - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn test_device_volume_transition_remembers_each_device_independently() {
        let speaker = make_output_device("wasapi:speaker", "Internal Speaker", true);
        let dac = make_output_device("wasapi:usb-dac", "External USB DAC", false);
        let hdmi = make_output_device("wasapi:hdmi", "HDMI Monitor", false);

        // Start on speaker at 30%
        let mut current_prefs = PlaybackPreferences {
            output_device_id: None,
            exclusive_mode: false,
            volume: 0.30,
            device_volumes: std::collections::BTreeMap::new(),
        };
        apply_startup_device_volume(&mut current_prefs, &speaker);

        // Switch to USB DAC (unseen): keeps 30% safely without jumping to 100%
        let mut to_dac = current_prefs.clone();
        to_dac.output_device_id = Some(dac.id.clone());
        apply_device_volume_transition(&current_prefs, &speaker, &mut to_dac, &dac);
        assert!((to_dac.volume - 0.30).abs() < f32::EPSILON);
        assert!(
            (to_dac.device_volumes[&volume_key_for_device(&speaker).unwrap()] - 0.30).abs()
                < f32::EPSILON
        );
        current_prefs = to_dac;

        // Adjust USB DAC to 100% (hardware knob controls DAC loudness)
        let mut dac_full = current_prefs.clone();
        dac_full.volume = 1.0;
        apply_device_volume_transition(&current_prefs, &dac, &mut dac_full, &dac);
        assert!((dac_full.volume - 1.0).abs() < f32::EPSILON);
        current_prefs = dac_full;

        // Switch to HDMI (unseen) and set it to 60%
        let mut to_hdmi = current_prefs.clone();
        to_hdmi.output_device_id = Some(hdmi.id.clone());
        apply_device_volume_transition(&current_prefs, &dac, &mut to_hdmi, &hdmi);
        assert!((to_hdmi.volume - 1.0).abs() < f32::EPSILON);
        current_prefs = to_hdmi;

        let mut hdmi_adjusted = current_prefs.clone();
        hdmi_adjusted.volume = 0.60;
        apply_device_volume_transition(&current_prefs, &hdmi, &mut hdmi_adjusted, &hdmi);
        current_prefs = hdmi_adjusted;

        // Switch back to Speaker -> restores 30%
        let mut back_to_speaker = current_prefs.clone();
        back_to_speaker.output_device_id = None;
        apply_device_volume_transition(&current_prefs, &hdmi, &mut back_to_speaker, &speaker);
        assert!((back_to_speaker.volume - 0.30).abs() < f32::EPSILON);
        current_prefs = back_to_speaker;

        // Explicitly select Speaker (same concrete device as system default) -> stays 30%
        let mut explicit_speaker = current_prefs.clone();
        explicit_speaker.output_device_id = Some(speaker.id.clone());
        apply_device_volume_transition(&current_prefs, &speaker, &mut explicit_speaker, &speaker);
        assert!((explicit_speaker.volume - 0.30).abs() < f32::EPSILON);
        current_prefs = explicit_speaker;

        // Switch back to USB DAC -> restores 100%
        let mut back_to_dac = current_prefs.clone();
        back_to_dac.output_device_id = Some(dac.id.clone());
        apply_device_volume_transition(&current_prefs, &speaker, &mut back_to_dac, &dac);
        assert!((back_to_dac.volume - 1.0).abs() < f32::EPSILON);
        current_prefs = back_to_dac;

        // Switch back to HDMI -> restores 60%
        let mut back_to_hdmi = current_prefs.clone();
        back_to_hdmi.output_device_id = Some(hdmi.id.clone());
        apply_device_volume_transition(&current_prefs, &dac, &mut back_to_hdmi, &hdmi);
        assert!((back_to_hdmi.volume - 0.60).abs() < f32::EPSILON);
    }

    #[test]
    fn test_device_volume_transition_preserves_authoritative_map_against_stale_frontend_payload() {
        let speaker = make_output_device("wasapi:speaker", "Internal Speaker", true);
        let dac = make_output_device("wasapi:usb-dac", "External USB DAC", false);
        let speaker_key = volume_key_for_device(&speaker).unwrap();
        let dac_key = volume_key_for_device(&dac).unwrap();

        let current_prefs = PlaybackPreferences {
            output_device_id: Some(speaker.id.clone()),
            exclusive_mode: false,
            volume: 0.40,
            device_volumes: std::collections::BTreeMap::from([
                (speaker_key.clone(), 0.40),
                (dac_key.clone(), 1.0),
            ]),
        };

        // Simulate a stale frontend update that lacks the DAC entry while adjusting speaker volume
        let mut stale_incoming = PlaybackPreferences {
            output_device_id: Some(speaker.id.clone()),
            exclusive_mode: false,
            volume: 0.55,
            device_volumes: std::collections::BTreeMap::from([(speaker_key.clone(), 0.20)]),
        };
        apply_device_volume_transition(&current_prefs, &speaker, &mut stale_incoming, &speaker);

        assert!((stale_incoming.volume - 0.55).abs() < f32::EPSILON);
        assert!((stale_incoming.device_volumes[&speaker_key] - 0.55).abs() < f32::EPSILON);
        assert!((stale_incoming.device_volumes[&dac_key] - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn test_placeholder_device_is_never_persisted_in_device_volumes() {
        let placeholder = OutputDeviceSnapshot::default();
        let speaker = make_output_device("wasapi:speaker", "Internal Speaker", true);
        let speaker_key = volume_key_for_device(&speaker).unwrap();

        assert_eq!(volume_key_for_device(&placeholder), None);

        let mut prefs = PlaybackPreferences {
            output_device_id: None,
            exclusive_mode: false,
            volume: 0.80,
            device_volumes: std::collections::BTreeMap::from([(speaker_key.clone(), 0.25)]),
        };
        apply_startup_device_volume(&mut prefs, &placeholder);
        assert_eq!(prefs.device_volumes.len(), 1);
        assert!(!prefs.device_volumes.contains_key("system-default"));

        let mut next = prefs.clone();
        apply_device_volume_transition(&prefs, &placeholder, &mut next, &speaker);
        assert!((next.volume - 0.25).abs() < f32::EPSILON);
        assert!(!next.device_volumes.contains_key("system-default"));
    }

    #[test]
    fn test_normalize_playback_preferences_clamps_device_volumes_and_drops_empty_keys() {
        let normalized = normalize_playback_preferences(PlaybackPreferences {
            output_device_id: None,
            exclusive_mode: false,
            volume: 1.5,
            device_volumes: std::collections::BTreeMap::from([
                ("".into(), 0.5),
                ("   ".into(), 0.5),
                ("wasapi:low".into(), -0.2),
                ("wasapi:high".into(), 2.5),
                ("wasapi:nan".into(), f32::NAN),
                (" wasapi:trimmed ".into(), 0.42),
            ]),
        });

        assert!((normalized.volume - 1.0).abs() < f32::EPSILON);
        assert_eq!(normalized.device_volumes.len(), 4);
        assert!((normalized.device_volumes["wasapi:low"] - 0.0).abs() < f32::EPSILON);
        assert!((normalized.device_volumes["wasapi:high"] - 1.0).abs() < f32::EPSILON);
        assert!((normalized.device_volumes["wasapi:nan"] - 1.0).abs() < f32::EPSILON);
        assert!((normalized.device_volumes["wasapi:trimmed"] - 0.42).abs() < f32::EPSILON);
    }

    #[tokio::test]
    async fn test_update_preferences_volume_records_active_device_and_returns_canonical_preferences() {
        let service = PlaybackService::new();
        let active_device = make_output_device("wasapi:test-speaker", "Test Speaker", true);
        let dac_key = "wasapi:test-dac".to_string();
        let speaker_key = volume_key_for_device(&active_device).unwrap();

        {
            let mut backend = service.backend.lock().unwrap();
            backend.output_device = active_device.clone();
            backend.preferences.output_device_id = Some(active_device.id.clone());
            backend.preferences.volume = 0.40;
            backend.preferences.device_volumes = std::collections::BTreeMap::from([
                (speaker_key.clone(), 0.40),
                (dac_key.clone(), 1.0),
            ]);
        }

        let update = service
            .update_preferences(PlaybackPreferences {
                output_device_id: Some(active_device.id.clone()),
                exclusive_mode: false,
                volume: 0.65,
                device_volumes: std::collections::BTreeMap::new(),
            })
            .await
            .expect("volume update on same device should succeed");

        assert!((update.preferences.volume - 0.65).abs() < f32::EPSILON);
        assert!((update.preferences.device_volumes[&speaker_key] - 0.65).abs() < f32::EPSILON);
        assert!((update.preferences.device_volumes[&dac_key] - 1.0).abs() < f32::EPSILON);
        assert_eq!(service.preferences(), update.preferences);
    }

    #[test]
    fn test_exclusive_capable_for_devices_rejects_non_exclusive_speaker_only_list() {
        let speaker = OutputDeviceSnapshot {
            id: "2".into(),
            name: "Built-in Speaker".into(),
            backend: "rodio / AAudio shared".into(),
            is_default: true,
            exclusive_capable: false,
            is_usb: false,
            is_bluetooth: false,
        };
        let earbuds = OutputDeviceSnapshot {
            id: "8".into(),
            name: "Bluetooth Earbuds".into(),
            backend: "Android Bluetooth HD".into(),
            is_default: true,
            exclusive_capable: true,
            is_usb: false,
            is_bluetooth: true,
        };

        let exclusive_default_prefs = PlaybackPreferences {
            output_device_id: None,
            exclusive_mode: true,
            volume: 1.0,
            device_volumes: std::collections::BTreeMap::new(),
        };

        assert!(!exclusive_capable_for_devices(
            &exclusive_default_prefs,
            std::slice::from_ref(&speaker)
        ));
        assert!(exclusive_capable_for_devices(
            &exclusive_default_prefs,
            &[earbuds, speaker]
        ));
        assert!(exclusive_capable_for_devices(&exclusive_default_prefs, &[]));
    }

    #[tokio::test]
    async fn test_handle_output_device_change_clears_stale_exclusive_mode_for_speaker_only() {
        let service = PlaybackService::new();
        let speaker = OutputDeviceSnapshot {
            id: "2".into(),
            name: "Built-in Speaker".into(),
            backend: "rodio / AAudio shared".into(),
            is_default: true,
            exclusive_capable: false,
            is_usb: false,
            is_bluetooth: false,
        };

        {
            let mut backend = service.backend.lock().unwrap();
            backend.preferences.output_device_id = None;
            backend.preferences.exclusive_mode = true;
            backend.output_device = speaker.clone();
        }

        let refresh = service
            .handle_output_device_change(std::slice::from_ref(&speaker))
            .await
            .expect("clearing stale exclusive mode should succeed")
            .expect("expected output device refresh when exclusive mode becomes unsupported");

        assert_eq!(
            refresh.updated_preferences.map(|prefs| prefs.exclusive_mode),
            Some(false)
        );
        assert!(!service.preferences().exclusive_mode);
    }

    #[test]
    fn test_resolve_output_snapshot_from_devices_handles_selected_default_and_empty_lists() {
        let speaker = make_output_device("speaker-1", "Built-in Speaker", true);
        let dac = make_output_device("dac-1", "USB DAC", false);
        let devices = [dac.clone(), speaker.clone()];

        let default_prefs = PlaybackPreferences {
            output_device_id: None,
            exclusive_mode: false,
            volume: 1.0,
            device_volumes: std::collections::BTreeMap::new(),
        };
        let resolved_default = resolve_output_snapshot_from_devices(&default_prefs, false, &devices)
            .expect("should resolve default device");
        assert_eq!(resolved_default.id, speaker.id);

        let selected_prefs = PlaybackPreferences {
            output_device_id: Some(dac.id.clone()),
            ..default_prefs.clone()
        };
        let resolved_selected =
            resolve_output_snapshot_from_devices(&selected_prefs, true, &devices)
                .expect("should resolve explicitly selected device");
        assert_eq!(resolved_selected.id, dac.id);

        let missing_prefs = PlaybackPreferences {
            output_device_id: Some("missing-id".into()),
            ..default_prefs.clone()
        };
        assert!(matches!(
            resolve_output_snapshot_from_devices(&missing_prefs, true, &devices),
            Err(PlaybackError::UnknownOutputDevice { .. })
        ));
        let non_strict = resolve_output_snapshot_from_devices(&missing_prefs, false, &devices)
            .expect("non-strict missing device should fall back to default");
        assert_eq!(non_strict.id, speaker.id);

        assert!(matches!(
            resolve_output_snapshot_from_devices(&default_prefs, false, &[]),
            Err(PlaybackError::NoOutputDevice)
        ));
    }
}
