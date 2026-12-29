use std::sync::Arc;

use aria_domain::{PlaybackPreferences, SettingsSnapshot, ThemePreference, TrackTableSettings};
use tokio::sync::RwLock;

#[derive(Clone, Default)]
pub struct SettingsStore {
    state: Arc<RwLock<SettingsSnapshot>>,
}

impl SettingsStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_snapshot(snapshot: SettingsSnapshot) -> Self {
        Self {
            state: Arc::new(RwLock::new(snapshot)),
        }
    }

    pub async fn snapshot(&self) -> SettingsSnapshot {
        self.state.read().await.clone()
    }

    pub async fn update_theme(&self, theme: ThemePreference) -> SettingsSnapshot {
        let mut state = self.state.write().await;
        state.theme = theme;
        state.clone()
    }

    pub async fn update_track_table(&self, track_table: TrackTableSettings) -> SettingsSnapshot {
        let mut state = self.state.write().await;
        state.track_table = track_table;
        state.clone()
    }

    pub async fn update_album_track_table(
        &self,
        album_track_table: TrackTableSettings,
    ) -> SettingsSnapshot {
        let mut state = self.state.write().await;
        state.album_track_table = album_track_table;
        state.clone()
    }

    pub async fn update_playlist_track_table(
        &self,
        playlist_track_table: TrackTableSettings,
    ) -> SettingsSnapshot {
        let mut state = self.state.write().await;
        state.playlist_track_table = playlist_track_table;
        state.clone()
    }

    pub async fn update_playback(&self, playback: PlaybackPreferences) -> SettingsSnapshot {
        let mut state = self.state.write().await;
        state.playback = playback;
        state.clone()
    }

    pub async fn update_auto_sync_on_startup(&self, enabled: bool) -> SettingsSnapshot {
        let mut state = self.state.write().await;
        state.auto_sync_on_startup = enabled;
        state.clone()
    }

    pub async fn update_remote_storage_only(&self, enabled: bool) -> SettingsSnapshot {
        let mut state = self.state.write().await;
        state.remote_storage_only = enabled;
        state.clone()
    }

    pub async fn update_android_auto_title_scroll(&self, enabled: bool) -> SettingsSnapshot {
        let mut state = self.state.write().await;
        state.android_auto_title_scroll = enabled;
        state.clone()
    }

    pub async fn update_logging(&self, logging: aria_domain::LoggingSettings) -> SettingsSnapshot {
        let mut state = self.state.write().await;
        state.logging = logging;
        state.clone()
    }

    pub async fn update_ai_notes(&self, ai_notes: aria_domain::AiNotesSettings) -> SettingsSnapshot {
        let mut state = self.state.write().await;
        state.ai_notes = ai_notes;
        state.clone()
    }

    pub async fn update_catalog_export(
        &self,
        catalog_export: aria_domain::CatalogExportSettings,
    ) -> SettingsSnapshot {
        let mut state = self.state.write().await;
        state.catalog_export = catalog_export;
        state.clone()
    }

    pub async fn update_tonality_analysis(
        &self,
        mode: aria_domain::TonalityAnalysisMode,
    ) -> SettingsSnapshot {
        let mut state = self.state.write().await;
        state.tonality_analysis = mode;
        state.clone()
    }
}
