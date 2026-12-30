use aria_domain::{
    CatalogRule, FieldExportRequest, FolderImportResult, LibraryFieldMapping, LibraryRootMode,
    LibraryRootUpdate, LibrarySnapshot, LibraryTracksDelta, PortableIndexProbe,
    TrackTagEditRequest,
};
use std::collections::BTreeMap;
use tauri::{AppHandle, Manager, State};

use crate::{error::CommandError, AppState};

#[tauri::command]
pub async fn inspect_library_root_index(
    state: State<'_, AppState>,
    path: String,
) -> Result<PortableIndexProbe, CommandError> {
    Ok(state.core.inspect_library_root_index(path).await?)
}

#[tauri::command]
pub async fn add_library_root(
    app: AppHandle,
    state: State<'_, AppState>,
    path: String,
    mode: Option<LibraryRootMode>,
    export_index: Option<bool>,
) -> Result<LibrarySnapshot, CommandError> {
    let snapshot = state
        .core
        .add_library_root_with_options(path, mode.unwrap_or_default(), export_index)
        .await?;
    let asset_scope = app.asset_protocol_scope();
    for root in &snapshot.roots {
        let _ = asset_scope.allow_directory(&root.path, true);
    }
    Ok(snapshot)
}

#[tauri::command]
pub async fn update_library_root(
    state: State<'_, AppState>,
    update: LibraryRootUpdate,
) -> Result<LibrarySnapshot, CommandError> {
    Ok(state.core.update_library_root(update).await?)
}

#[tauri::command]
pub async fn remove_library_root(
    state: State<'_, AppState>,
    path: String,
) -> Result<LibrarySnapshot, CommandError> {
    Ok(state.core.remove_library_root(path).await?)
}

#[tauri::command]
pub async fn clear_library(state: State<'_, AppState>) -> Result<LibrarySnapshot, CommandError> {
    Ok(state.core.clear_library().await?)
}

#[tauri::command]
pub async fn start_library_scan(
    state: State<'_, AppState>,
    force_full: Option<bool>,
) -> Result<(), CommandError> {
    Ok(state
        .core
        .start_library_scan_with_options(force_full.unwrap_or(false))
        .await?)
}

#[tauri::command]
pub async fn refresh_library_root(
    state: State<'_, AppState>,
    path: String,
    force_full: Option<bool>,
) -> Result<(), CommandError> {
    Ok(state
        .core
        .refresh_library_root_with_options(path, force_full.unwrap_or(false))
        .await?)
}

#[tauri::command]
pub async fn import_library_folder(
    app: AppHandle,
    state: State<'_, AppState>,
    path: String,
) -> Result<FolderImportResult, CommandError> {
    let result = state.core.import_library_folder(path).await?;
    let asset_scope = app.asset_protocol_scope();
    let _ = asset_scope.allow_directory(&result.folder_path, true);
    Ok(result)
}

#[tauri::command]
pub async fn export_library_root_index(
    state: State<'_, AppState>,
    path: String,
) -> Result<LibrarySnapshot, CommandError> {
    Ok(state.core.export_library_root_index(path).await?)
}

#[tauri::command]
pub async fn set_field_mappings(
    state: State<'_, AppState>,
    mappings: Vec<LibraryFieldMapping>,
) -> Result<LibrarySnapshot, CommandError> {
    Ok(state.core.set_field_mappings(mappings).await)
}

#[tauri::command]
pub async fn set_catalog_rules(
    state: State<'_, AppState>,
    rules: Vec<CatalogRule>,
) -> Result<LibrarySnapshot, CommandError> {
    Ok(state.core.set_catalog_rules(rules).await?)
}

#[tauri::command]
pub async fn read_track_raw_tags(
    state: State<'_, AppState>,
    path: String,
) -> Result<BTreeMap<String, Vec<String>>, CommandError> {
    Ok(state.core.read_track_raw_tags(path).await?)
}

#[tauri::command]
pub async fn export_field_to_tag(
    state: State<'_, AppState>,
    request: FieldExportRequest,
) -> Result<LibrarySnapshot, CommandError> {
    Ok(state.core.export_field_to_tag(request).await?)
}

#[tauri::command]
pub async fn edit_track_tags(
    state: State<'_, AppState>,
    request: TrackTagEditRequest,
) -> Result<LibrarySnapshot, CommandError> {
    Ok(state.core.edit_track_tags(request).await?)
}

#[tauri::command]
pub async fn rescan_tracks(
    state: State<'_, AppState>,
    track_paths: Vec<String>,
) -> Result<LibraryTracksDelta, CommandError> {
    Ok(state.core.rescan_tracks(track_paths).await?)
}
