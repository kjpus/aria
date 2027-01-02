use aria_domain::{
    PlayTrackRequest, PlaybackSnapshot, TonalityMode, TonalitySnapshot, TrackWaveformSnapshot,
};
use tauri::State;

use crate::{error::CommandError, AppState};

#[tauri::command]
pub async fn get_playback_snapshot(
    state: State<'_, AppState>,
) -> Result<PlaybackSnapshot, CommandError> {
    Ok(state.core.playback_snapshot().await)
}

#[tauri::command]
pub fn get_tonality_snapshot(
    state: State<'_, AppState>,
) -> Result<Option<TonalitySnapshot>, CommandError> {
    Ok(state.core.tonality_snapshot())
}

#[tauri::command]
pub fn get_track_waveform(
    state: State<'_, AppState>,
) -> Result<Option<TrackWaveformSnapshot>, CommandError> {
    Ok(state.core.track_waveform_snapshot())
}

#[tauri::command]
pub fn set_visualizer_active(
    state: State<'_, AppState>,
    active: bool,
) -> Result<(), CommandError> {
    state.core.set_visualizer_active(active);
    Ok(())
}

#[tauri::command]
pub async fn set_tonality_home_key(
    state: State<'_, AppState>,
    track_id: String,
    pitch_class: Option<u8>,
    mode: Option<TonalityMode>,
) -> Result<Option<TonalitySnapshot>, CommandError> {
    Ok(state
        .core
        .set_tonality_home_key(track_id, pitch_class, mode)
        .await)
}

#[tauri::command]
pub async fn set_tonality_baroque_pitch(
    state: State<'_, AppState>,
    track_id: String,
    semitones: Option<u8>,
) -> Result<Option<TonalitySnapshot>, CommandError> {
    Ok(state
        .core
        .set_tonality_baroque_pitch(track_id, semitones)
        .await)
}

#[tauri::command]
pub async fn set_tonality_expanded(
    state: State<'_, AppState>,
    expanded: bool,
) -> Result<Option<TonalitySnapshot>, CommandError> {
    Ok(state.core.set_tonality_expanded(expanded).await)
}

#[tauri::command]
pub async fn play(state: State<'_, AppState>) -> Result<PlaybackSnapshot, CommandError> {
    Ok(state.core.play().await?)
}

#[tauri::command]
pub async fn play_track(
    state: State<'_, AppState>,
    request: PlayTrackRequest,
) -> Result<PlaybackSnapshot, CommandError> {
    Ok(state.core.play_track(request).await?)
}

#[tauri::command]
pub async fn add_to_queue(
    state: State<'_, AppState>,
    requests: Vec<PlayTrackRequest>,
) -> Result<PlaybackSnapshot, CommandError> {
    Ok(state.core.add_to_queue(requests).await)
}

#[tauri::command]
pub async fn replace_queue(
    state: State<'_, AppState>,
    requests: Vec<PlayTrackRequest>,
    start_playing: bool,
) -> Result<PlaybackSnapshot, CommandError> {
    Ok(state.core.replace_queue(requests, start_playing).await?)
}

#[tauri::command]
pub async fn previous_track(state: State<'_, AppState>) -> Result<PlaybackSnapshot, CommandError> {
    Ok(state.core.previous_track().await?)
}

#[tauri::command]
pub async fn next_track(state: State<'_, AppState>) -> Result<PlaybackSnapshot, CommandError> {
    Ok(state.core.next_track().await?)
}

#[tauri::command]
pub async fn play_queue_index(
    state: State<'_, AppState>,
    index: usize,
) -> Result<PlaybackSnapshot, CommandError> {
    Ok(state.core.play_queue_index(index).await?)
}

#[tauri::command]
pub async fn shuffle_queue(state: State<'_, AppState>) -> Result<PlaybackSnapshot, CommandError> {
    Ok(state.core.shuffle_queue().await)
}

#[tauri::command]
pub async fn restore_queue_order(
    state: State<'_, AppState>,
) -> Result<PlaybackSnapshot, CommandError> {
    Ok(state.core.restore_queue_order().await)
}

#[tauri::command]
pub async fn pause(state: State<'_, AppState>) -> Result<PlaybackSnapshot, CommandError> {
    Ok(state.core.pause().await)
}

#[tauri::command]
pub async fn stop(state: State<'_, AppState>) -> Result<PlaybackSnapshot, CommandError> {
    Ok(state.core.stop().await)
}

#[tauri::command]
pub async fn seek(
    state: State<'_, AppState>,
    position_ms: u64,
) -> Result<PlaybackSnapshot, CommandError> {
    Ok(state.core.seek(position_ms).await?)
}
