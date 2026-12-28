use aria_domain::{
    AiCacheStats, AiLibraryRequest, AiLibraryResponse, AiModelOption, AiNotesSettings,
    AiNotesSettingsUpdate, ContextLookupRequest, ContextNotesResponse, SettingsSnapshot,
};
use tauri::State;

use crate::{error::CommandError, AppState};

#[tauri::command]
pub async fn run_ai_library_task(
    state: State<'_, AppState>,
    request: AiLibraryRequest,
) -> Result<AiLibraryResponse, CommandError> {
    Ok(state.core.run_ai_library_task(request).await?)
}

#[tauri::command]
pub async fn fetch_context_notes(
    state: State<'_, AppState>,
    request: ContextLookupRequest,
) -> Result<ContextNotesResponse, CommandError> {
    Ok(state.core.fetch_context_notes(request).await?)
}

#[tauri::command]
pub fn cancel_context_notes(state: State<'_, AppState>, slot: Option<String>) {
    state.core.cancel_context_notes(slot.as_deref());
}

#[tauri::command]
pub async fn update_ai_notes_settings(
    state: State<'_, AppState>,
    update: AiNotesSettingsUpdate,
) -> Result<SettingsSnapshot, CommandError> {
    Ok(state.core.update_ai_notes_settings(update).await?)
}

#[tauri::command]
pub async fn list_ai_models(
    state: State<'_, AppState>,
    settings: AiNotesSettings,
    api_key: Option<String>,
) -> Result<Vec<AiModelOption>, CommandError> {
    Ok(state.core.list_ai_models(settings, api_key).await?)
}

#[tauri::command]
pub async fn test_ai_connection(
    state: State<'_, AppState>,
    settings: AiNotesSettings,
    api_key: Option<String>,
) -> Result<String, CommandError> {
    Ok(state.core.test_ai_connection(settings, api_key).await?)
}

#[tauri::command]
pub fn get_ai_cache_stats(state: State<'_, AppState>) -> Result<AiCacheStats, CommandError> {
    Ok(state.core.get_ai_cache_stats()?)
}

#[tauri::command]
pub fn clear_ai_cache(state: State<'_, AppState>) -> Result<AiCacheStats, CommandError> {
    Ok(state.core.clear_ai_cache()?)
}
