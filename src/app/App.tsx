import { Suspense, lazy, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { LibraryPane, type AlbumSortOption } from '../features/library/LibraryPane';
import {
  albumIdForTrack,
  tracksForAlbum,
  buildAlbumCards,
  buildAlbumTrackRequests,
  buildPlaylistTrackRequests,
  buildPlayTrackRequest,
  directoryForAlbum,
  pickRandomTracks,
  RANDOM_QUEUE_TRACK_LIMIT,
} from '../features/library/view-models';
import {
  DEFAULT_FIELD_MAPPING_FORMAT,
  type FieldMappingFormat,
  normalizeFieldMappingFormat,
  selectInitialFieldMappingFormat,
} from '../lib/field-mapping-presets';
import { PlayerBar } from '../features/playback/PlayerBar';
import { TrackPane } from '../features/tracks/TrackPane';

const AlbumPane = lazy(() =>
  import('../features/albums/AlbumPane').then((module) => ({ default: module.AlbumPane }))
);
const PlayerPane = lazy(() =>
  import('../features/now-playing/PlayerPane').then((module) => ({ default: module.PlayerPane }))
);
const PlaylistPane = lazy(() =>
  import('../features/playlists/PlaylistPane').then((module) => ({ default: module.PlaylistPane }))
);
const QueuePane = lazy(() =>
  import('../features/queue/QueuePane').then((module) => ({ default: module.QueuePane }))
);
const SettingsPane = lazy(() =>
  import('../features/settings/SettingsPane').then((module) => ({ default: module.SettingsPane }))
);
const AddDirectoryIndexDialog = lazy(() =>
  import('../features/library/AddDirectoryIndexDialog').then((module) => ({
    default: module.AddDirectoryIndexDialog,
  }))
);
const PlaylistPickerDialog = lazy(() =>
  import('../features/playlists/PlaylistPickerDialog').then((module) => ({
    default: module.PlaylistPickerDialog,
  }))
);
const AiPlaylistDialog = lazy(() =>
  import('../features/playlists/AiPlaylistDialog').then((module) => ({
    default: module.AiPlaylistDialog,
  }))
);
const PlaylistImportDialog = lazy(() =>
  import('../features/playlists/PlaylistImportDialog').then((module) => ({
    default: module.PlaylistImportDialog,
  }))
);
const RemoteUploadDialog = lazy(() =>
  import('../features/remote/RemoteUploadDialog').then((module) => ({
    default: module.RemoteUploadDialog,
  }))
);
const RemotePlaylistUploadDialog = lazy(() =>
  import('../features/remote/RemotePlaylistUploadDialog').then((module) => ({
    default: module.RemotePlaylistUploadDialog,
  }))
);
const RemoteUploadFailureDialog = lazy(() =>
  import('../features/remote/RemoteUploadFailureDialog').then((module) => ({
    default: module.RemoteUploadFailureDialog,
  }))
);
import {
  addLibraryRoot,
  addToQueue,
  addTracksToPlaylist,
  bootstrapApp,
  clearLibrary,
  createPlaylist,
  deletePlaylist,
  editTrackTags,
  exportFieldToTag,
  exportLibraryRootIndex,
  exportPlaylistM3u,
  getPlaybackSnapshot,
  getTonalitySnapshot,
  getTrackWaveform,
  importLibraryFolder,
  inspectLibraryRootIndex,
  listOutputDevices,
  refreshLibraryRoot,
  refreshOutputDevices,
  listenToAppEvents,
  nextTrack,
  openDirectory,
  pickDirectory,
  play,
  playQueueIndex,
  playTrack,
  previousTrack,
  regeneratePlaylistIcon,
  reportDebugMessage,
  replaceQueue,
  rescanTracks,
  renamePlaylist,
  removeLibraryRoot,
  removeTracksFromPlaylist,
  reorderPlaylistTracks,
  reorderPlaylists,
  restoreQueueOrder,
  seek,
  setCatalogRules,
  setFieldMappings,
  showInExplorer,
  startLibraryScan,
  stop,
  shuffleQueue,
  updateLibraryRoot,
  updateAlbumTrackTableSettings,
  updatePlaylistTrackTableSettings,
  updateTheme,
  updatePlaybackPreferences,
  updateAutoSyncOnStartup,
  updateRemoteStorageOnly,
  updateAndroidAutoTitleScroll,
  setTonalityExpanded,
  updateTonalityAnalysisMode,
  updateTrackTableSettings,
  pickPlaylistFile,
  syncAllRemoteTargets,
} from '../lib/aria';
import { RefreshIcon } from '../components/RefreshIcon';
import {
  AlbumIcon,
  AriaAppLogo,
  ArrowLeftIcon,
  LibraryIcon,
  NowPlayingIcon,
  PlaylistIcon,
  QueueIcon,
  SettingsIcon,
  SidebarToggleIcon,
  TracksIcon,
} from '../components/Icons';
import {
  applyUiPreferences,
  loadUiPreferences,
  saveUiPreferences,
  type UiPreferences,
} from '../lib/ui-preferences';
import { setPlaybackPositionMs } from '../lib/playback-position';
import type {
  AppBootstrap,
  AppEvent,
  CatalogRule,
  LibraryFieldMapping,
  LibraryRootMode,
  LibraryRootUpdate,
  LibrarySnapshot,
  LibraryTracksDelta,
  OutputDeviceSnapshot,
  PlaybackPreferences,
  PlaybackSnapshot,
  Playlist,
  PlaylistSnapshot,
  PortableIndexProbe,
  RemoteSyncProgressEvent,
  ScannedTrack,
  ThemePreference,
  TonalityAnalysisMode,
  TonalitySnapshot,
  TrackTagEditUpdate,
  TrackTableSettings,
  TrackWaveformSnapshot,
  UploadFailedItem,
  UploadProgressEvent,
  VisualizerMode,
} from '../types/aria';

type PaneKey = 'library' | 'album' | 'tracks' | 'playlist' | 'queue' | 'settings' | 'player';

const TOP_LEVEL_PANES: PaneKey[] = ['library', 'tracks', 'playlist', 'queue', 'settings'];

const paneMeta: Record<PaneKey, { label: string }> = {
  library: { label: 'Library' },
  album: { label: 'Album' },
  tracks: { label: 'Tracks' },
  playlist: { label: 'Playlists' },
  queue: { label: 'Queue' },
  settings: { label: 'Settings' },
  player: { label: 'Now Playing' },
};

function playbackStructurallyEqual(a: PlaybackSnapshot, b: PlaybackSnapshot): boolean {
  if (
    a.status !== b.status ||
    a.currentQueueIndex !== b.currentQueueIndex ||
    a.queueDepth !== b.queueDepth ||
    a.currentTrack?.id !== b.currentTrack?.id ||
    a.currentTrack?.title !== b.currentTrack?.title ||
    a.currentTrack?.subtitle !== b.currentTrack?.subtitle ||
    a.currentTrack?.durationMs !== b.currentTrack?.durationMs ||
    a.outputDevice.id !== b.outputDevice.id ||
    a.outputDevice.name !== b.outputDevice.name ||
    a.outputDevice.backend !== b.outputDevice.backend ||
    a.outputDevice.exclusiveCapable !== b.outputDevice.exclusiveCapable ||
    a.queue.length !== b.queue.length
  ) {
    return false;
  }
  for (let i = 0; i < a.queue.length; i += 1) {
    const qa = a.queue[i];
    const qb = b.queue[i];
    if (
      qa.id !== qb.id ||
      qa.title !== qb.title ||
      qa.subtitle !== qb.subtitle ||
      qa.durationMs !== qb.durationMs
    ) {
      return false;
    }
  }
  return true;
}

function applyLibraryTracksDelta(
  library: LibrarySnapshot,
  delta: LibraryTracksDelta,
): LibrarySnapshot {
  if (delta.tracks.length === 0) {
    return library;
  }

  const updatesByPath = new Map<string, ScannedTrack>();
  for (const track of delta.tracks) {
    updatesByPath.set(track.path, track);
  }

  let changed = false;
  const nextTracks = library.tracks.map((track) => {
    const updated = updatesByPath.get(track.path);
    if (!updated) {
      return track;
    }
    if (
      track.albumArtPath === updated.albumArtPath &&
      track.fileSizeBytes === updated.fileSizeBytes &&
      track.modifiedUnixSecs === updated.modifiedUnixSecs &&
      JSON.stringify(track.rawTags) === JSON.stringify(updated.rawTags) &&
      JSON.stringify(track.mappedFields) === JSON.stringify(updated.mappedFields) &&
      JSON.stringify(track.audio) === JSON.stringify(updated.audio)
    ) {
      return track;
    }
    changed = true;
    return updated;
  });

  if (
    !changed &&
    JSON.stringify(library.tagInventory) === JSON.stringify(delta.tagInventory)
  ) {
    return library;
  }

  return {
    ...library,
    tracks: changed ? nextTracks : library.tracks,
    tagInventory: delta.tagInventory,
  };
}

function applyEvent(current: AppBootstrap | null, event: AppEvent): AppBootstrap | null {
  if (!current) {
    return current;
  }

  switch (event.topic) {
    case 'library':
      if (event.payload.kind === 'snapshot_changed') {
        return { ...current, library: event.payload.payload };
      }
      if (event.payload.kind === 'tracks_updated') {
        const nextLibrary = applyLibraryTracksDelta(
          current.library,
          event.payload.payload,
        );
        if (nextLibrary === current.library) {
          return current;
        }
        return { ...current, library: nextLibrary };
      }
      return current;
    case 'playback':
      if (event.payload.kind === 'snapshot_changed') {
        if (playbackStructurallyEqual(current.playback, event.payload.payload)) {
          return current;
        }
        return { ...current, playback: event.payload.payload };
      }
      return current;
    case 'playlists':
      return { ...current, playlists: event.payload.payload };
    case 'remote':
      if (event.payload.kind === 'targets_changed') {
        return { ...current, remoteTargets: event.payload.payload };
      }
      return current;
    case 'settings':
      return { ...current, settings: event.payload };
    default:
      return current;
  }
}

function resolveTheme(theme: ThemePreference, prefersDark: boolean): 'light' | 'dark' {
  if (theme === 'system') {
    return prefersDark ? 'dark' : 'light';
  }

  return theme;
}

function getPaneIcon(pane: PaneKey) {
  switch (pane) {
    case 'library':
      return <LibraryIcon size={17} />;
    case 'album':
      return <AlbumIcon size={17} />;
    case 'tracks':
      return <TracksIcon size={17} />;
    case 'playlist':
      return <PlaylistIcon size={17} />;
    case 'queue':
      return <QueueIcon size={17} />;
    case 'settings':
      return <SettingsIcon size={17} />;
    case 'player':
      return <NowPlayingIcon size={17} />;
  }
}

export function App() {
  const [bootstrap, setBootstrap] = useState<AppBootstrap | null>(null);
  const [uiPrefs, setUiPrefs] = useState<UiPreferences>(() => loadUiPreferences());
  const [activePane, setActivePane] = useState<PaneKey>('library');
  const [previousPane, setPreviousPane] = useState<PaneKey>('library');
  const [selectedAlbumId, setSelectedAlbumId] = useState<string | null>(null);
  const [libraryFilter, setLibraryFilter] = useState('');
  const [librarySortBy, setLibrarySortBy] = useState<AlbumSortOption>('composer');
  const [confirmClearLibraryOpen, setConfirmClearLibraryOpen] = useState(false);

  const isAndroidPlatform = useMemo(() => {
    return (
      typeof window !== 'undefined' &&
      (Boolean((window as any).AriaAndroid) || /Android/i.test(navigator.userAgent))
    );
  }, []);

  const topLevelNavPanes = useMemo(() => {
    if (isAndroidPlatform) {
      return TOP_LEVEL_PANES.filter((p) => p !== 'tracks');
    }
    return TOP_LEVEL_PANES;
  }, [isAndroidPlatform]);

  const handleClosePlayerPane = useCallback(() => {
    setActivePane(previousPane);
  }, [previousPane]);

  function handleTogglePlayerPane() {
    if (activePane === 'player') {
      setActivePane(previousPane);
    } else {
      setPreviousPane(activePane);
      setActivePane('player');
    }
  }

  const [tonality, setTonality] = useState<TonalitySnapshot | null>(null);
  const [isTonalityCollapsed, setIsTonalityCollapsed] = useState(true);

  const handleTonalityCollapsedChange = useCallback(
    (collapsed: boolean) => {
      setIsTonalityCollapsed(collapsed);
      if (!isAndroidPlatform) {
        void setTonalityExpanded(!collapsed).catch(() => {});
      }
    },
    [isAndroidPlatform],
  );

  const handleOpenTonality = useCallback(() => {
    setActivePane((current) => {
      if (current !== 'player') {
        setPreviousPane(current);
      }
      return 'player';
    });
    handleTonalityCollapsedChange(false);
  }, [handleTonalityCollapsedChange]);

  const [waveform, setWaveform] = useState<TrackWaveformSnapshot | null>(null);
  const [isVisualizerTheaterOpen, setIsVisualizerTheaterOpen] = useState(false);

  const handleVisualizerCollapsedChange = useCallback((collapsed: boolean) => {
    setUiPrefs((prev) => {
      if (prev.visualizerCollapsed === collapsed) {
        return prev;
      }
      const next = { ...prev, visualizerCollapsed: collapsed };
      saveUiPreferences(next);
      return next;
    });
  }, []);

  const handleVisualizerModeChange = useCallback((mode: VisualizerMode) => {
    setUiPrefs((prev) => {
      if (prev.visualizerMode === mode) {
        return prev;
      }
      const next = { ...prev, visualizerMode: mode };
      saveUiPreferences(next);
      return next;
    });
  }, []);

  const handleOpenVisualizer = useCallback(() => {
    if (isAndroidPlatform) {
      return;
    }
    setActivePane((current) => {
      if (current !== 'player') {
        setPreviousPane(current);
      }
      return 'player';
    });
    handleVisualizerCollapsedChange(false);
  }, [isAndroidPlatform, handleVisualizerCollapsedChange]);

  useEffect(() => {
    if (activePane !== 'player' && isVisualizerTheaterOpen) {
      setIsVisualizerTheaterOpen(false);
    }
  }, [activePane, isVisualizerTheaterOpen]);
  const [selectedPlaylistId, setSelectedPlaylistId] = useState<string | null>(null);
  const [highlightTrackId, setHighlightTrackId] = useState<string | null>(null);
  const [sessionExportTags, setSessionExportTags] = useState<string[]>([]);
  const [draftMappings, setDraftMappings] = useState<LibraryFieldMapping[]>([]);
  const [draftCatalogRules, setDraftCatalogRules] = useState<CatalogRule[]>([]);
  const [outputDevices, setOutputDevices] = useState<OutputDeviceSnapshot[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [isErrorExpanded, setIsErrorExpanded] = useState(false);
  const [errorCopied, setErrorCopied] = useState(false);
  const playbackPreferencesRequestId = useRef(0);
  const [playlistPickerState, setPlaylistPickerState] = useState<{
    trackIds: string[];
    suggestedName: string;
  } | null>(null);
  const [playlistImportPath, setPlaylistImportPath] = useState<string | null>(null);
  const [isAiPlaylistDialogOpen, setIsAiPlaylistDialogOpen] = useState(false);
  const [uploadAlbumTitle, setUploadAlbumTitle] = useState<string | null>(null);
  const [uploadAlbumId, setUploadAlbumId] = useState<string | null>(null);
  const [uploadPlaylist, setUploadPlaylist] = useState<Playlist | null>(null);
  const [activeUploadProgress, setActiveUploadProgress] = useState<UploadProgressEvent | null>(null);
  const [uploadStatusMessage, setUploadStatusMessage] = useState<string | null>(null);
  const [uploadFailedItems, setUploadFailedItems] = useState<UploadFailedItem[] | null>(null);
  const [isSyncingRemote, setIsSyncingRemote] = useState(false);
  const [activeSyncProgress, setActiveSyncProgress] = useState<RemoteSyncProgressEvent | null>(null);
  const [syncStatusMessage, setSyncStatusMessage] = useState<string | null>(null);
  const [rescanningLabel, setRescanningLabel] = useState<string | null>(null);
  const [importingFolderLabel, setImportingFolderLabel] = useState<string | null>(null);
  const [rescanStatusMessage, setRescanStatusMessage] = useState<string | null>(null);
  const [artRefreshVersion, setArtRefreshVersion] = useState(0);
  const [exportingRootPath, setExportingRootPath] = useState<string | null>(null);
  const [pendingDirectoryIndexChoice, setPendingDirectoryIndexChoice] = useState<{
    path: string;
    probe: PortableIndexProbe;
  } | null>(null);
  const [isAddingDirectoryChoice, setIsAddingDirectoryChoice] = useState(false);
  const rescanStatusTimerRef = useRef<number | null>(null);
  const lastPlaybackEventAtRef = useRef<number>(Date.now());
  const playbackResyncInFlightRef = useRef<boolean>(false);
  const playbackSnapshotGenerationRef = useRef<number>(0);

  const commitPlaybackSnapshot = useCallback((playback: PlaybackSnapshot) => {
    playbackSnapshotGenerationRef.current += 1;
    lastPlaybackEventAtRef.current = Date.now();
    setPlaybackPositionMs(playback.positionMs);
    setBootstrap((current) => {
      if (!current) {
        return current;
      }
      if (playbackStructurallyEqual(current.playback, playback)) {
        return current;
      }
      return { ...current, playback };
    });
  }, []);

  const resyncPlaybackSnapshot = useCallback(() => {
    if (playbackResyncInFlightRef.current) {
      return;
    }
    playbackResyncInFlightRef.current = true;
    const requestGeneration = playbackSnapshotGenerationRef.current;
    void getPlaybackSnapshot()
      .then((snapshot) => {
        if (playbackSnapshotGenerationRef.current !== requestGeneration) {
          return;
        }
        playbackSnapshotGenerationRef.current += 1;
        lastPlaybackEventAtRef.current = Date.now();
        setPlaybackPositionMs(snapshot.positionMs);
        setBootstrap((current) => {
          if (!current) {
            return current;
          }
          if (playbackStructurallyEqual(current.playback, snapshot)) {
            return current;
          }
          return { ...current, playback: snapshot };
        });
      })
      .catch(() => {
        // Ignore transient resync errors; regular playback events will continue updating.
      })
      .finally(() => {
        playbackResyncInFlightRef.current = false;
      });
  }, []);

  useEffect(() => {
    return () => {
      if (rescanStatusTimerRef.current !== null) {
        window.clearTimeout(rescanStatusTimerRef.current);
      }
    };
  }, []);

  const [selectedMappingFormat, setSelectedMappingFormat] = useState<FieldMappingFormat>(
    DEFAULT_FIELD_MAPPING_FORMAT,
  );
  useEffect(() => {
    // Native webview context menus should never appear unless we add a custom handler.
    const suppressNativeContextMenu = (event: MouseEvent) => {
      event.preventDefault();
    };

    window.addEventListener('contextmenu', suppressNativeContextMenu);
    return () => window.removeEventListener('contextmenu', suppressNativeContextMenu);
  }, []);

  useEffect(() => {
    let active = true;

    void bootstrapApp()
      .then((snapshot) => {
        if (active) {
          setPlaybackPositionMs(snapshot.playback.positionMs);
          setBootstrap(snapshot);
          setDraftMappings(snapshot.library.fieldMappings);
          setDraftCatalogRules(snapshot.library.catalogRules);
          setSelectedMappingFormat(
            selectInitialFieldMappingFormat(snapshot.library.fieldMappings),
          );
        }
      })
      .catch((reason) => {
        if (active) {
          setError(String(reason));
        }
      });

    void listOutputDevices()
      .then((devices) => {
        if (active) {
          setOutputDevices(devices);
        }
      })
      .catch((reason) => {
        if (active) {
          setError(String(reason));
        }
      });

    const handleAudioDevicesChanged = () => {
      void refreshOutputDevices()
        .then((devices) => {
          if (active) {
            setOutputDevices(devices);
          }
        })
        .catch(console.error);
    };

    window.addEventListener('aria-audio-devices-changed', handleAudioDevicesChanged);

    void getTonalitySnapshot()
      .then((initialTonality) => {
        if (active && initialTonality && initialTonality.requestedMode !== 'none') {
          setTonality(initialTonality);
        }
      })
      .catch(() => {});

    if (!isAndroidPlatform) {
      void getTrackWaveform()
        .then((initialWaveform) => {
          if (active && initialWaveform && initialWaveform.peaks.length > 0) {
            setWaveform(initialWaveform);
          }
        })
        .catch(() => {});
    }

    const unlistenPromise = listenToAppEvents((event) => {
      if (
        event.topic === 'playback' &&
        event.payload.kind === 'position_changed'
      ) {
        lastPlaybackEventAtRef.current = Date.now();
        setPlaybackPositionMs(event.payload.payload.positionMs);
        return;
      }

      if (
        event.topic === 'playback' &&
        event.payload.kind === 'output_devices_changed'
      ) {
        setOutputDevices(event.payload.payload);
        return;
      }

      if (
        event.topic === 'playback' &&
        event.payload.kind === 'tonality_changed'
      ) {
        const nextTonality = event.payload.payload;
        setTonality(nextTonality.requestedMode === 'none' ? null : nextTonality);
        return;
      }

      if (
        event.topic === 'playback' &&
        event.payload.kind === 'waveform_changed'
      ) {
        if (!isAndroidPlatform) {
          const nextWaveform = event.payload.payload;
          setWaveform(
            nextWaveform.trackId && nextWaveform.peaks.length > 0 ? nextWaveform : null,
          );
        }
        return;
      }

      if (event.topic === 'remote') {
        if (event.payload.kind === 'upload_progress') {
          setActiveSyncProgress(null);
          setActiveUploadProgress(event.payload.payload);
        } else if (event.payload.kind === 'upload_completed') {
          setActiveUploadProgress(null);
          const completed = event.payload.payload;
          if (completed.failedItems && completed.failedItems.length > 0) {
            setUploadFailedItems(completed.failedItems);
            if (completed.success) {
              setUploadStatusMessage(`Uploaded "${completed.albumTitle}" with ${completed.failedItems.length} failure(s)`);
              setTimeout(() => setUploadStatusMessage(null), 5000);
            } else {
              setError(`Upload incomplete: ${completed.failedItems.length} track(s) failed`);
            }
          } else if (completed.success) {
            if (completed.newTracksCount === 0 && completed.metadataUpdated) {
              setUploadStatusMessage(`Updated metadata for "${completed.albumTitle}" on remote.`);
            } else if (completed.newTracksCount === 0 && (completed.alreadySyncedTracksCount ?? 0) > 0) {
              setUploadStatusMessage(`${completed.albumTitle} is up to date (all ${completed.alreadySyncedTracksCount} tracks already on remote).`);
            } else {
              setUploadStatusMessage(`Uploaded "${completed.albumTitle}" successfully!`);
            }
            setTimeout(() => setUploadStatusMessage(null), 5000);
          } else {
            setError(`Upload error: ${completed.errorMessage ?? 'Unknown failure'}`);
          }
        } else if (event.payload.kind === 'sync_progress') {
          if (event.payload.payload.status === 'completed') {
            setActiveSyncProgress(null);
          } else {
            setActiveSyncProgress(event.payload.payload);
          }
        } else if (event.payload.kind === 'sync_completed') {
          setActiveSyncProgress(null);
          const completed = event.payload.payload;
          if (completed.success) {
            if (completed.newAlbumsCount > 0 || completed.newTracksCount > 0) {
              setSyncStatusMessage(
                `Synced from ${completed.targetName}: ${completed.newAlbumsCount} new album(s) (${completed.newTracksCount} track(s))`
              );
            } else {
              setSyncStatusMessage(`Remote sync complete (${completed.targetName}): library is up to date.`);
            }
            setTimeout(() => setSyncStatusMessage(null), 5000);
          } else {
            setError(`Remote sync error (${completed.targetName}): ${completed.errorMessage ?? 'Unknown failure'}`);
          }
        }
      }

      if (
        event.topic === 'playback' &&
        event.payload.kind === 'snapshot_changed'
      ) {
        playbackSnapshotGenerationRef.current += 1;
        lastPlaybackEventAtRef.current = Date.now();
        setPlaybackPositionMs(event.payload.payload.positionMs);
      }

      setBootstrap((current) => applyEvent(current, event));
    });

    const handleResumeSync = () => {
      if (document.visibilityState === 'visible') {
        resyncPlaybackSnapshot();
      }
    };
    const handleWindowFocus = () => {
      resyncPlaybackSnapshot();
    };
    document.addEventListener('visibilitychange', handleResumeSync);
    window.addEventListener('focus', handleWindowFocus);

    return () => {
      active = false;
      document.removeEventListener('visibilitychange', handleResumeSync);
      window.removeEventListener('focus', handleWindowFocus);
      window.removeEventListener('aria-audio-devices-changed', handleAudioDevicesChanged);
      void unlistenPromise.then((unlisten) => unlisten());
    };
  }, [resyncPlaybackSnapshot]);

  const playbackStatus = bootstrap?.playback.status ?? 'stopped';

  useEffect(() => {
    if (activePane === 'player') {
      resyncPlaybackSnapshot();
    }
  }, [activePane, resyncPlaybackSnapshot]);

  useEffect(() => {
    if (playbackStatus !== 'playing' && playbackStatus !== 'buffering') {
      return undefined;
    }
    const timer = window.setInterval(() => {
      if (
        document.visibilityState === 'visible' &&
        Date.now() - lastPlaybackEventAtRef.current > 1500
      ) {
        resyncPlaybackSnapshot();
      }
    }, 1000);
    return () => window.clearInterval(timer);
  }, [playbackStatus, resyncPlaybackSnapshot]);

  useEffect(() => {
    if (!import.meta.env.DEV) {
      return undefined;
    }

    const handleError = (event: ErrorEvent) => {
      void reportDebugMessage(
        'window.error',
        event.error ?? event.message ?? 'Unknown window error',
      );
    };

    const handleUnhandledRejection = (event: PromiseRejectionEvent) => {
      void reportDebugMessage('window.unhandledrejection', event.reason);
    };

    window.addEventListener('error', handleError);
    window.addEventListener('unhandledrejection', handleUnhandledRejection);

    return () => {
      window.removeEventListener('error', handleError);
      window.removeEventListener('unhandledrejection', handleUnhandledRejection);
    };
  }, []);

  const remoteStorageOnly = bootstrap?.settings.remoteStorageOnly ?? false;

  const readOnlyRemotePrefixes = useMemo(() => {
    const targets = bootstrap?.remoteTargets ?? [];
    const prefixes: string[] = [];
    for (const target of targets) {
      if (target.backendType !== 'google_drive') continue;
      try {
        const cfg = JSON.parse(target.configJson || '{}');
        if (cfg.scope === 'driveReadonly') {
          prefixes.push(`remote://${target.id}/`);
        }
      } catch {
        // ignore malformed config
      }
    }
    return prefixes;
  }, [bootstrap?.remoteTargets]);

  const visibleTracks = useMemo(() => {
    const tracks = bootstrap?.library.tracks ?? [];
    if (remoteStorageOnly) {
      return tracks.filter((t) => t.path.startsWith('remote://'));
    }
    if (readOnlyRemotePrefixes.length === 0) {
      return tracks.filter((t) => !t.path.startsWith('remote://'));
    }
    return tracks.filter(
      (t) =>
        !t.path.startsWith('remote://') ||
        readOnlyRemotePrefixes.some((prefix) => t.path.startsWith(prefix)),
    );
  }, [bootstrap?.library.tracks, remoteStorageOnly, readOnlyRemotePrefixes]);

  const visibleLibrary = useMemo(
    () => (bootstrap ? { ...bootstrap.library, tracks: visibleTracks } : null),
    [bootstrap?.library, visibleTracks],
  );

  const albumCards = useMemo(
    () => buildAlbumCards(visibleTracks),
    [visibleTracks],
  );

  const currentTrackId = bootstrap?.playback.currentTrack?.id ?? null;
  const currentTrackDetails = useMemo(() => {
    const tracks = bootstrap?.library.tracks;
    if (!tracks || !currentTrackId) {
      return null;
    }

    return tracks.find((track) => track.id === currentTrackId) ?? null;
  }, [bootstrap?.library.tracks, currentTrackId]);

  useEffect(() => {
    if (!selectedAlbumId) {
      return;
    }

    if (!albumCards.some((album) => album.id === selectedAlbumId)) {
      setSelectedAlbumId(albumCards[0]?.id ?? null);
    }
  }, [albumCards, selectedAlbumId]);

  useEffect(() => {
    const playlists = bootstrap?.playlists.playlists;
    if (!playlists) {
      return;
    }

    if (
      selectedPlaylistId &&
      !playlists.some((playlist) => playlist.id === selectedPlaylistId)
    ) {
      setSelectedPlaylistId(playlists[0]?.id ?? null);
    }
  }, [bootstrap?.playlists.playlists, selectedPlaylistId]);

  useEffect(() => {
    const root = document.documentElement;
    const mediaQuery = window.matchMedia('(prefers-color-scheme: dark)');
    const themePreference = bootstrap?.settings.theme ?? 'dark';

    const applyResolvedTheme = () => {
      const resolvedTheme = resolveTheme(themePreference, mediaQuery.matches);
      root.dataset.theme = resolvedTheme;
      root.style.colorScheme = resolvedTheme;
    };

    applyResolvedTheme();

    if (themePreference !== 'system') {
      return undefined;
    }

    const handleChange = () => applyResolvedTheme();
    mediaQuery.addEventListener('change', handleChange);

    return () => mediaQuery.removeEventListener('change', handleChange);
  }, [bootstrap?.settings.theme]);

  const queueLength = bootstrap?.playback.queue.length ?? 0;
  const currentQueueIndex = bootstrap?.playback.currentQueueIndex ?? null;
  const remainingQueueCount = useMemo(() => {
    if (queueLength === 0) {
      return 0;
    }

    if (currentQueueIndex === null) {
      return queueLength;
    }

    return Math.max(queueLength - currentQueueIndex, 0);
  }, [queueLength, currentQueueIndex]);

  useEffect(() => {
    applyUiPreferences(uiPrefs);
  }, [uiPrefs]);

  function handleUiPrefsChange(nextPrefs: UiPreferences) {
    setUiPrefs(nextPrefs);
    saveUiPreferences(nextPrefs);
    applyUiPreferences(nextPrefs);
  }

  function handleToggleSidebar() {
    handleUiPrefsChange({
      ...uiPrefs,
      sidebarCollapsed: !uiPrefs.sidebarCollapsed,
    });
  }

  useEffect(() => {
    const handleKeyDown = (event: KeyboardEvent) => {
      if (
        event.target instanceof HTMLInputElement ||
        event.target instanceof HTMLTextAreaElement ||
        event.target instanceof HTMLSelectElement
      ) {
        return;
      }

      if (event.key === 'Escape') {
        if (document.querySelector('dialog[open], [role="dialog"]')) {
          return;
        }
        if (activePane === 'album') {
          event.preventDefault();
          setActivePane('library');
        } else if (activePane === 'player') {
          event.preventDefault();
          setActivePane(previousPane);
        }
      }

      if ((event.ctrlKey || event.metaKey) && !event.shiftKey && !event.altKey) {
        if (event.key === '1') {
          event.preventDefault();
          setActivePane('library');
        } else if (event.key === '2') {
          event.preventDefault();
          setActivePane('tracks');
        } else if (event.key === '3') {
          event.preventDefault();
          setActivePane('playlist');
        } else if (event.key === '4') {
          event.preventDefault();
          setActivePane('queue');
        } else if (event.key === '5') {
          event.preventDefault();
          setActivePane('settings');
        } else if (event.key === 'b' || event.key === 'B') {
          event.preventDefault();
          handleToggleSidebar();
        }
      }
    };

    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, [activePane, previousPane, uiPrefs]);

  function handleOpenAlbum(albumId: string) {
    setSelectedAlbumId(albumId);
    setActivePane('album');
  }

  function handleOpenTrack(trackId: string) {
    setHighlightTrackId(trackId);
    setActivePane('tracks');
  }

  async function commitAddDirectory(selectedPath: string, mode: LibraryRootMode) {
    const library = await addLibraryRoot(selectedPath, {
      mode,
      exportIndex: mode === 'localScan',
    });
    setBootstrap((current) =>
      current ? { ...current, library } : current,
    );
    await refreshLibraryRoot(selectedPath);
    setError(null);
  }

  async function addDirectoryWithProbe(selectedPath: string) {
    if (!bootstrap) {
      return;
    }
    if (bootstrap.library.roots.some((root) => libraryPathsEqual(root.path, selectedPath))) {
      window.alert(`This directory is already in the library:\n\n${selectedPath}`);
      return;
    }

    let probe: PortableIndexProbe | null = null;
    try {
      probe = await inspectLibraryRootIndex(selectedPath);
    } catch (probeErr) {
      setError(String(probeErr));
    }

    if (probe?.found) {
      setPendingDirectoryIndexChoice({ path: selectedPath, probe });
      return;
    }

    await commitAddDirectory(selectedPath, 'localScan');
  }

  async function handleAddDirectory() {
    if (!bootstrap || bootstrap.library.isScanning) {
      return;
    }

    try {
      const selectedPath = await pickDirectory();
      if (!selectedPath) {
        return;
      }

      await addDirectoryWithProbe(selectedPath);
    } catch (reason) {
      const message = String(reason);
      if (message.includes('already exists')) {
        window.alert('That directory is already cataloged in Aria.');
      }
      setError(message);
    }
  }

  async function handleImportFolder() {
    if (!bootstrap || bootstrap.library.isScanning || importingFolderLabel) {
      return;
    }

    try {
      const selectedPath = await pickDirectory();
      if (!selectedPath) {
        return;
      }

      const matchingLocalRoot = bootstrap.library.roots.find(
        (root) => root.mode === 'localScan' && isFolderWithinRoot(root.path, selectedPath),
      );
      if (!matchingLocalRoot) {
        const matchingIndexedRoot = bootstrap.library.roots.find(
          (root) => root.mode === 'portableIndex' && isFolderWithinRoot(root.path, selectedPath),
        );
        if (matchingIndexedRoot) {
          setError(
            `This folder is inside a read-only portable index directory (${matchingIndexedRoot.path}). Refresh the index or switch that directory to Local Scan instead.`,
          );
          return;
        }
        const shouldAddAsRoot = window.confirm(
          `This folder is outside your configured library directories:\n\n${selectedPath}\n\nAdd it as a new library directory instead?`,
        );
        if (shouldAddAsRoot) {
          await addDirectoryWithProbe(selectedPath);
        }
        return;
      }

      const folderName = selectedPath.split(/[\\/]/).filter(Boolean).pop() ?? selectedPath;
      if (rescanStatusTimerRef.current !== null) {
        window.clearTimeout(rescanStatusTimerRef.current);
        rescanStatusTimerRef.current = null;
      }
      setImportingFolderLabel(folderName);
      setRescanStatusMessage(null);
      setError(null);

      try {
        const result = await importLibraryFolder(selectedPath);
        setBootstrap((current) =>
          current ? { ...current, library: result.snapshot } : current,
        );
        setArtRefreshVersion((current) => current + 1);

        const parts: string[] = [];
        if (result.importedTracks > 0) {
          parts.push(`${result.importedTracks} new`);
        }
        if (result.updatedTracks > 0) {
          parts.push(`${result.updatedTracks} updated`);
        }
        if (result.removedTracks > 0) {
          parts.push(`${result.removedTracks} removed`);
        }
        if (result.unchangedTracks > 0) {
          parts.push(`${result.unchangedTracks} unchanged`);
        }
        if (result.failedFiles > 0) {
          parts.push(`${result.failedFiles} failed`);
        }

        if (
          result.importedTracks === 0 &&
          result.updatedTracks === 0 &&
          result.removedTracks === 0
        ) {
          setRescanStatusMessage(
            result.unchangedTracks > 0
              ? `Folder "${folderName}" is up to date (${result.unchangedTracks} unchanged).`
              : `No supported audio files found in "${folderName}".`,
          );
        } else {
          setRescanStatusMessage(`Imported "${folderName}": ${parts.join(', ')}.`);
        }

        rescanStatusTimerRef.current = window.setTimeout(() => {
          setRescanStatusMessage(null);
          rescanStatusTimerRef.current = null;
        }, 6000);
      } finally {
        setImportingFolderLabel(null);
      }
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handleConfirmAddDirectoryMode(mode: LibraryRootMode) {
    if (!pendingDirectoryIndexChoice || isAddingDirectoryChoice) {
      return;
    }
    const { path } = pendingDirectoryIndexChoice;
    setIsAddingDirectoryChoice(true);
    try {
      await commitAddDirectory(path, mode);
      setPendingDirectoryIndexChoice(null);
    } catch (reason) {
      setError(String(reason));
    } finally {
      setIsAddingDirectoryChoice(false);
    }
  }

  async function handleRemoveRoot(path: string) {
    try {
      const library = await removeLibraryRoot(path);
      setBootstrap((current) =>
        current ? { ...current, library } : current,
      );
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handleRefreshRoot(path: string, forceFull = false) {
    try {
      await refreshLibraryRoot(path, { forceFull });
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handleExportRootIndex(path: string) {
    if (exportingRootPath) {
      return;
    }
    setExportingRootPath(path);
    try {
      const library = await exportLibraryRootIndex(path);
      setBootstrap((current) =>
        current ? { ...current, library } : current,
      );
      setError(null);
    } catch (reason) {
      setError(String(reason));
    } finally {
      setExportingRootPath(null);
    }
  }

  async function handleUpdateRoot(update: LibraryRootUpdate) {
    try {
      const library = await updateLibraryRoot(update);
      setBootstrap((current) =>
        current ? { ...current, library } : current,
      );
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handleSwitchRootMode(path: string, nextMode: LibraryRootMode) {
    try {
      if (nextMode === 'portableIndex') {
        const probe = await inspectLibraryRootIndex(path);
        if (!probe.found) {
          setError(
            `No portable index found in ${path}. Export the index first before switching to Portable index mode.`,
          );
          return;
        }
      }
      const library = await updateLibraryRoot({
        path,
        mode: nextMode,
        exportIndex: nextMode === 'localScan',
      });
      setBootstrap((current) =>
        current ? { ...current, library } : current,
      );
      if (nextMode === 'portableIndex') {
        await refreshLibraryRoot(path);
      }
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handleRescanAll(forceFull = false) {
    try {
      await startLibraryScan({ forceFull });
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handleRescanAlbums(albumIds: string[]) {
    if (!bootstrap || bootstrap.library.isScanning || rescanningLabel) {
      return;
    }

    const uniqueAlbumIds = Array.from(new Set(albumIds));
    const localAlbumIds: string[] = [];
    const trackPathSet = new Set<string>();
    const trackPaths: string[] = [];
    let selectedPrimaryTrackPath: string | null = null;
    let firstPrimaryTrackPath: string | null = null;

    for (const albumId of uniqueAlbumIds) {
      const localTracks = tracksForAlbum(visibleTracks, albumId).filter(
        (track) => !track.path.startsWith('remote://'),
      );
      if (localTracks.length === 0) {
        continue;
      }

      localAlbumIds.push(albumId);
      if (firstPrimaryTrackPath === null) {
        firstPrimaryTrackPath = localTracks[0].path;
      }
      if (albumId === selectedAlbumId && selectedPrimaryTrackPath === null) {
        selectedPrimaryTrackPath = localTracks[0].path;
      }

      for (const track of localTracks) {
        if (!trackPathSet.has(track.path)) {
          trackPathSet.add(track.path);
          trackPaths.push(track.path);
        }
      }
    }

    if (trackPaths.length === 0) {
      return;
    }

    const singleAlbumTitle =
      localAlbumIds.length === 1
        ? albumCards.find((album) => album.id === localAlbumIds[0])?.title ?? 'album'
        : null;
    const label =
      singleAlbumTitle ?? `${localAlbumIds.length} albums`;

    if (rescanStatusTimerRef.current !== null) {
      window.clearTimeout(rescanStatusTimerRef.current);
      rescanStatusTimerRef.current = null;
    }

    setRescanningLabel(label);
    setRescanStatusMessage(null);
    setError(null);

    try {
      const delta = await rescanTracks(trackPaths);
      setBootstrap((current) => {
        if (!current) {
          return current;
        }
        const nextLibrary = applyLibraryTracksDelta(current.library, delta);
        if (nextLibrary === current.library) {
          return current;
        }
        return { ...current, library: nextLibrary };
      });
      setArtRefreshVersion((current) => current + 1);

      if (selectedPrimaryTrackPath && selectedAlbumId) {
        const refreshedSelectedTrack = delta.tracks.find(
          (track) => track.path === selectedPrimaryTrackPath,
        );
        if (refreshedSelectedTrack) {
          const nextAlbumId = albumIdForTrack(refreshedSelectedTrack);
          if (nextAlbumId !== selectedAlbumId) {
            setSelectedAlbumId(nextAlbumId);
          }
        }
      }

      const count = trackPaths.length;
      if (singleAlbumTitle !== null) {
        const refreshedPrimaryTrack = firstPrimaryTrackPath
          ? delta.tracks.find((track) => track.path === firstPrimaryTrackPath)
          : undefined;
        const refreshedTitle =
          refreshedPrimaryTrack?.mappedFields.album?.[0] || singleAlbumTitle;
        setRescanStatusMessage(
          `Rescanned tags for "${refreshedTitle}" (${count} ${count === 1 ? 'track' : 'tracks'}).`,
        );
      } else {
        setRescanStatusMessage(
          `Rescanned tags for ${localAlbumIds.length} albums (${count} ${count === 1 ? 'track' : 'tracks'}).`,
        );
      }

      rescanStatusTimerRef.current = window.setTimeout(() => {
        setRescanStatusMessage(null);
        rescanStatusTimerRef.current = null;
      }, 4000);
    } catch (reason) {
      setError(String(reason));
    } finally {
      setRescanningLabel(null);
    }
  }

  function handleRescanAlbum(albumId: string) {
    return handleRescanAlbums([albumId]);
  }

  async function handleRefreshFromRemote() {
    const enabledTargets = (bootstrap?.remoteTargets ?? []).filter((t) => t.isEnabled);
    if (enabledTargets.length === 0) {
      setActivePane('settings');
      setError('No enabled remote storage targets found. Please configure or enable one in Settings > Remote Storage.');
      return;
    }

    setIsSyncingRemote(true);
    setError(null);
    setSyncStatusMessage(null);
    try {
      const results = await syncAllRemoteTargets();
      const totalAlbums = results.reduce((acc, r) => acc + r.newAlbumsCount, 0);
      const totalTracks = results.reduce((acc, r) => acc + r.newTracksCount, 0);
      const failed = results.filter((r) => !r.success);
      if (failed.length > 0) {
        setError(`Sync error: ${failed.map((f) => `${f.targetName}: ${f.errorMessage ?? 'Failed'}`).join(', ')}`);
      } else if (remoteStorageOnly) {
        if (totalAlbums > 0 || totalTracks > 0) {
          setSyncStatusMessage(
            `✓ Synced from remote: ${totalAlbums} new album(s) (${totalTracks} track(s)) imported.`
          );
        } else {
          setSyncStatusMessage('✓ Synced from remote: library is up to date.');
        }
      } else {
        if (totalAlbums > 0 || totalTracks > 0) {
          setSyncStatusMessage(
            `✓ Synced to remote: ${totalAlbums} album(s) (${totalTracks} track(s)) uploaded.`
          );
        } else {
          setSyncStatusMessage('✓ Synced to remote: remote storage is up to date.');
        }
      }
      setTimeout(() => setSyncStatusMessage(null), 5000);
    } catch (err) {
      setError(`Remote refresh failed: ${String(err)}`);
    } finally {
      setIsSyncingRemote(false);
    }
  }

  function handleClearLibrary() {
    if (!bootstrap) {
      return;
    }
    setConfirmClearLibraryOpen(true);
  }

  async function handleConfirmClearLibrary() {
    if (!bootstrap) {
      return;
    }
    setConfirmClearLibraryOpen(false);
    try {
      const library = await clearLibrary();
      const playback = await replaceQueue([], false);
      setBootstrap((current) =>
        current
          ? { ...current, library, playback, playlists: { playlists: [] } }
          : current,
      );
      setSelectedAlbumId(null);
      setLibraryFilter('');
      setSelectedPlaylistId(null);
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handlePlay() {
    try {
      const playback = await play();
      commitPlaybackSnapshot(playback);
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handleStop() {
    try {
      const playback = await stop();
      commitPlaybackSnapshot(playback);
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handlePreviousTrack() {
    try {
      const playback = await previousTrack();
      commitPlaybackSnapshot(playback);
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handleNextTrack() {
    try {
      const playback = await nextTrack();
      commitPlaybackSnapshot(playback);
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handleSeek(positionMs: number) {
    try {
      const playback = await seek(positionMs);
      commitPlaybackSnapshot(playback);
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handlePlayTrack(track: ScannedTrack) {
    try {
      const playback = await playTrack(buildPlayTrackRequest(track));
      commitPlaybackSnapshot(playback);
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handlePlayTracks(tracksToPlay: ScannedTrack[]) {
    if (tracksToPlay.length === 0) {
      return;
    }

    if (tracksToPlay.length === 1) {
      await handlePlayTrack(tracksToPlay[0]);
      return;
    }

    if (!bootstrap) {
      return;
    }

    const selectedIds = new Set(tracksToPlay.map((track) => track.id));
    const trackLookup = new Map(
      bootstrap.library.tracks.map((track) => [track.id, track]),
    );
    const requests = [
      ...tracksToPlay.map(buildPlayTrackRequest),
      ...bootstrap.playback.queue
        .map((item) => trackLookup.get(item.id) ?? null)
        .filter((track): track is ScannedTrack => track !== null && !selectedIds.has(track.id))
        .map(buildPlayTrackRequest),
    ];

    try {
      const playback = await replaceQueue(requests, true);
      commitPlaybackSnapshot(playback);
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handleReplaceQueueAndPlayTracks(tracksToPlay: ScannedTrack[]) {
    if (tracksToPlay.length === 0) {
      return;
    }

    try {
      const playback = await replaceQueue(
        tracksToPlay.map(buildPlayTrackRequest),
        true,
      );
      commitPlaybackSnapshot(playback);
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handleRandomPlayTracks(sourceTracks: ScannedTrack[] = visibleTracks) {
    const picked = pickRandomTracks(sourceTracks, RANDOM_QUEUE_TRACK_LIMIT);
    if (picked.length === 0) {
      return;
    }

    await handleReplaceQueueAndPlayTracks(picked);
  }

  async function handleAddTracksToQueue(tracksToAdd: ScannedTrack[]) {
    if (tracksToAdd.length === 0) {
      return;
    }

    try {
      const playback = await addToQueue(tracksToAdd.map(buildPlayTrackRequest));
      commitPlaybackSnapshot(playback);
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handleAddAlbumToQueue(albumId: string) {
    if (!bootstrap) {
      return;
    }

    const requests = buildAlbumTrackRequests(visibleTracks, albumId);
    if (requests.length === 0) {
      return;
    }

    try {
      const playback = await addToQueue(requests);
      commitPlaybackSnapshot(playback);
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handleAddAlbumsToQueue(albumIds: string[]) {
    if (!bootstrap) {
      return;
    }

    const requests = buildAlbumRequestsForSelection(visibleTracks, albumIds);
    if (requests.length === 0) {
      return;
    }

    try {
      const playback = await addToQueue(requests);
      commitPlaybackSnapshot(playback);
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handleReplaceQueue(albumId: string, startPlaying: boolean) {
    if (!bootstrap) {
      return;
    }

    const requests = buildAlbumTrackRequests(visibleTracks, albumId);
    if (requests.length === 0) {
      return;
    }

    try {
      const playback = await replaceQueue(requests, startPlaying);
      commitPlaybackSnapshot(playback);
      if (startPlaying) {
        setSelectedAlbumId(albumId);
      }
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handleReplaceQueueForAlbums(
    albumIds: string[],
    startPlaying: boolean,
  ) {
    if (!bootstrap) {
      return;
    }

    const requests = buildAlbumRequestsForSelection(visibleTracks, albumIds);
    if (requests.length === 0) {
      return;
    }

    try {
      const playback = await replaceQueue(requests, startPlaying);
      commitPlaybackSnapshot(playback);
      if (startPlaying && albumIds.length > 0) {
        setSelectedAlbumId(albumIds[0]);
      }
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handleGoToAlbumDirectory(albumId: string) {
    if (!bootstrap) {
      return;
    }

    const path = directoryForAlbum(visibleTracks, albumId);
    if (!path) {
      return;
    }

    try {
      await openDirectory(path);
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handleGoToAlbumDirectories(albumIds: string[]) {
    if (!bootstrap) {
      return;
    }

    const paths = Array.from(
      new Set(
        albumIds
          .map((albumId) => directoryForAlbum(visibleTracks, albumId))
          .filter((path): path is string => Boolean(path)),
      ),
    );

    if (paths.length === 0) {
      return;
    }

    try {
      for (const path of paths) {
        await openDirectory(path);
      }
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handleShowTrackInExplorer(track: ScannedTrack) {
    try {
      await showInExplorer(track.path);
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handleExportField(
    tracksToExport: ScannedTrack[],
    fieldKey: string,
    tagName: string,
  ) {
    if (tracksToExport.length === 0) {
      return;
    }

    try {
      const library = await exportFieldToTag({
        trackPaths: tracksToExport.map((track) => track.path),
        fieldKey,
        tagName,
      });
      rememberSessionExportTag(tagName);
      setBootstrap((current) => (current ? { ...current, library } : current));
      setError(null);
    } catch (reason) {
      const message = String(reason);
      setError(message);
      throw reason instanceof Error ? reason : message;
    }
  }

  async function handleEditTrackTags(
    tracksToEdit: ScannedTrack[],
    updates: TrackTagEditUpdate[],
  ) {
    if (tracksToEdit.length === 0 || updates.length === 0) {
      return;
    }

    try {
      const library = await editTrackTags({
        trackPaths: tracksToEdit.map((track) => track.path),
        updates,
      });
      setBootstrap((current) => (current ? { ...current, library } : current));
      setError(null);
    } catch (reason) {
      const message = String(reason);
      setError(message);
      throw reason instanceof Error ? reason : message;
    }
  }

  function rememberSessionExportTag(tagName: string) {
    const normalized = normalizeSessionExportTag(tagName);
    if (!normalized) {
      return;
    }

    setSessionExportTags((current) =>
      current.includes(normalized) ? current : [...current, normalized],
    );
  }

  async function handleThemeChange(theme: ThemePreference) {
    try {
      const settings = await updateTheme(theme);
      setBootstrap((current) =>
        current ? { ...current, settings } : current,
      );
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  const handleAlbumTrackTableChange = useCallback(
    async (trackTable: TrackTableSettings) => {
      try {
        const settings = await updateAlbumTrackTableSettings(trackTable);
        setBootstrap((current) =>
          current ? { ...current, settings } : current,
        );
      } catch (reason) {
        void reportDebugMessage('update_album_track_table_settings', reason);
      }
    },
    [],
  );

  const handlePlaylistTrackTableChange = useCallback(
    async (trackTable: TrackTableSettings) => {
      try {
        const settings = await updatePlaylistTrackTableSettings(trackTable);
        setBootstrap((current) =>
          current ? { ...current, settings } : current,
        );
      } catch (reason) {
        void reportDebugMessage('update_playlist_track_table_settings', reason);
      }
    },
    [],
  );

  const handleTrackTableChange = useCallback(
    async (trackTable: TrackTableSettings) => {
      try {
        const settings = await updateTrackTableSettings(trackTable);
        setBootstrap((current) =>
          current ? { ...current, settings } : current,
        );
      } catch (reason) {
        void reportDebugMessage('update_track_table_settings', reason);
      }
    },
    [],
  );

  async function handlePlaybackPreferencesChange(
    playback: PlaybackPreferences,
  ) {
    const requestId = ++playbackPreferencesRequestId.current;

    try {
      const settings = await updatePlaybackPreferences(playback);
      if (playbackPreferencesRequestId.current === requestId) {
        setBootstrap((current) =>
          current ? { ...current, settings } : current,
        );
        setError(null);
      }
    } catch (reason) {
      if (playbackPreferencesRequestId.current === requestId) {
        setError(String(reason));
      }
    }
  }

  async function handleAutoSyncOnStartupChange(enabled: boolean) {
    try {
      const settings = await updateAutoSyncOnStartup(enabled);
      setBootstrap((current) => (current ? { ...current, settings } : current));
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handleRemoteStorageOnlyChange(enabled: boolean) {
    try {
      const settings = await updateRemoteStorageOnly(enabled);
      setBootstrap((current) => (current ? { ...current, settings } : current));
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handleAndroidAutoTitleScrollChange(enabled: boolean) {
    try {
      const settings = await updateAndroidAutoTitleScroll(enabled);
      setBootstrap((current) => (current ? { ...current, settings } : current));
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handleTonalityAnalysisChange(mode: TonalityAnalysisMode) {
    try {
      if (mode === 'none') {
        setTonality(null);
      }
      const settings = await updateTonalityAnalysisMode(mode);
      setBootstrap((current) => (current ? { ...current, settings } : current));
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  function handleVolumeChange(volume: number) {
    if (!bootstrap) {
      return;
    }

    void handlePlaybackPreferencesChange({
      ...bootstrap.settings.playback,
      volume,
    });
  }

  const favoritesPlaylist = bootstrap?.playlists.playlists.find((p) => p.id === 'favorites');
  const isCurrentTrackFavorited = useMemo(() => {
    if (!currentTrackDetails || !favoritesPlaylist) {
      return false;
    }
    return favoritesPlaylist.trackIds.includes(currentTrackDetails.id);
  }, [currentTrackDetails, favoritesPlaylist]);

  async function handleFavoriteCurrentTrack() {
    if (!currentTrackDetails || !favoritesPlaylist) {
      return;
    }
    try {
      const playlists = await addTracksToPlaylist(favoritesPlaylist.id, [currentTrackDetails.id]);
      setBootstrap((current) => (current ? { ...current, playlists } : current));
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handleUnfavoriteCurrentTrack() {
    if (!currentTrackDetails || !favoritesPlaylist) {
      return;
    }
    try {
      const playlists = await removeTracksFromPlaylist(favoritesPlaylist.id, [currentTrackDetails.id]);
      setBootstrap((current) => (current ? { ...current, playlists } : current));
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handleShuffleQueue() {
    try {
      const playback = await shuffleQueue();
      commitPlaybackSnapshot(playback);
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handleRestoreQueueOrder() {
    try {
      const playback = await restoreQueueOrder();
      commitPlaybackSnapshot(playback);
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handleClearQueue() {
    try {
      const playback = await replaceQueue([], false);
      commitPlaybackSnapshot(playback);
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handlePlayQueueIndex(index: number) {
    try {
      const playback = await playQueueIndex(index);
      commitPlaybackSnapshot(playback);
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handleSaveMappings() {
    try {
      const library = await setFieldMappings(draftMappings);
      setDraftMappings(library.fieldMappings);
      setBootstrap((current) =>
        current ? { ...current, library } : current,
      );
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handleSaveCatalogRules() {
    try {
      const library = await setCatalogRules(draftCatalogRules);
      setDraftCatalogRules(library.catalogRules);
      setBootstrap((current) =>
        current ? { ...current, library } : current,
      );
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  function handleAddField(format: FieldMappingFormat) {
    setDraftMappings((current) => [
      ...current,
      {
        format: normalizeFieldMappingFormat(format),
        key: '',
        label: 'New Field',
        tagPriorities: [],
      },
    ]);
  }

  function handleRemoveField(format: FieldMappingFormat, index: number) {
    setDraftMappings((current) => {
      const targetIndex = findFieldMappingIndex(current, format, index);
      if (targetIndex < 0) {
        return current;
      }

      return current.filter((_, currentIndex) => currentIndex !== targetIndex);
    });
  }

  function handleUpdateField(
    format: FieldMappingFormat,
    index: number,
    patch: Partial<LibraryFieldMapping>,
  ) {
    setDraftMappings((current) => {
      const targetIndex = findFieldMappingIndex(current, format, index);
      if (targetIndex < 0) {
        return current;
      }

      return current.map((mapping, currentIndex) =>
        currentIndex === targetIndex
          ? {
              ...mapping,
              ...patch,
              format: patch.format ? normalizeFieldMappingFormat(patch.format) : mapping.format,
            }
          : mapping,
      );
    });
  }

  function handleAddCatalogRule() {
    setDraftCatalogRules((current) => [
      ...current,
      {
        label: '',
        composers: [],
        enabled: true,
      },
    ]);
  }

  function handleRemoveCatalogRule(index: number) {
    setDraftCatalogRules((current) =>
      current.filter((_, currentIndex) => currentIndex !== index),
    );
  }

  function handleUpdateCatalogRule(index: number, patch: Partial<CatalogRule>) {
    setDraftCatalogRules((current) =>
      current.map((rule, currentIndex) =>
        currentIndex === index ? { ...rule, ...patch } : rule,
      ),
    );
  }

  function openPlaylistPicker(trackIds: string[], suggestedName: string) {
    if (trackIds.length === 0) {
      return;
    }

    setPlaylistPickerState({
      trackIds: Array.from(new Set(trackIds)),
      suggestedName,
    });
  }

  function handleAddAlbumToPlaylist(albumId: string) {
    if (!bootstrap) {
      return;
    }

    const tracksForSelection = tracksForAlbum(visibleTracks, albumId);
    if (tracksForSelection.length === 0) {
      return;
    }

    openPlaylistPicker(
      tracksForSelection.map((track) => track.id),
      tracksForSelection[0]?.mappedFields.album?.[0] ?? 'New playlist',
    );
  }

  function handleAddAlbumsToPlaylist(albumIds: string[]) {
    if (!bootstrap) {
      return;
    }

    const tracksForSelection = albumIds.flatMap((albumId) =>
      tracksForAlbum(visibleTracks, albumId),
    );

    if (tracksForSelection.length === 0) {
      return;
    }

    const suggestedName =
      albumIds.length === 1
        ? tracksForSelection[0]?.mappedFields.album?.[0] ?? 'New playlist'
        : `Playlist from ${albumIds.length} albums`;

    openPlaylistPicker(
      tracksForSelection.map((track) => track.id),
      suggestedName,
    );
  }

  function handleAddTracksToPlaylist(
    tracksToAdd: ScannedTrack[],
    suggestedName?: string,
  ) {
    if (tracksToAdd.length === 0) {
      return;
    }

    openPlaylistPicker(
      tracksToAdd.map((track) => track.id),
      suggestedName?.trim() ||
        (tracksToAdd.length === 1
          ? tracksToAdd[0].mappedFields.album?.[0] ||
              tracksToAdd[0].mappedFields.title?.[0] ||
              tracksToAdd[0].fileName
          : 'New playlist'),
    );
  }

  async function handleCreatePlaylist(name: string) {
    if (!playlistPickerState) {
      return;
    }

    try {
      const playlists = await createPlaylist(name, playlistPickerState.trackIds);
      setBootstrap((current) => (current ? { ...current, playlists } : current));
      const created = playlists.playlists[playlists.playlists.length - 1] ?? null;
      setSelectedPlaylistId(created?.id ?? null);
      setPlaylistPickerState(null);
      setActivePane('playlist');
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handleCreateAiPlaylist(name: string, trackIds: string[]) {
    const playlists = await createPlaylist(name, trackIds);
    setBootstrap((current) => (current ? { ...current, playlists } : current));
    const created = playlists.playlists[playlists.playlists.length - 1] ?? null;
    setSelectedPlaylistId(created?.id ?? null);
    setActivePane('playlist');
    setError(null);
  }

  async function handleAddTracksToExistingPlaylist(playlistId: string) {
    if (!playlistPickerState) {
      return;
    }

    try {
      const playlists = await addTracksToPlaylist(playlistId, playlistPickerState.trackIds);
      setBootstrap((current) => (current ? { ...current, playlists } : current));
      setSelectedPlaylistId(playlistId);
      setPlaylistPickerState(null);
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handleAddPlaylistToQueue(playlistId: string) {
    if (!bootstrap) {
      return;
    }

    const playlist = bootstrap.playlists.playlists.find((item) => item.id === playlistId);
    if (!playlist) {
      return;
    }

    const requests = buildPlaylistTrackRequests(bootstrap.library.tracks, playlist);
    if (requests.length === 0) {
      return;
    }

    try {
      const playback = await addToQueue(requests);
      commitPlaybackSnapshot(playback);
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handlePlayPlaylist(playlistId: string) {
    if (!bootstrap) {
      return;
    }

    const playlist = bootstrap.playlists.playlists.find((item) => item.id === playlistId);
    if (!playlist) {
      return;
    }

    const requests = buildPlaylistTrackRequests(bootstrap.library.tracks, playlist);
    if (requests.length === 0) {
      return;
    }

    try {
      const playback = await replaceQueue(requests, true);
      commitPlaybackSnapshot(playback);
      setSelectedPlaylistId(playlistId);
      setActivePane('playlist');
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handleShufflePlayPlaylist(playlistId: string) {
    if (!bootstrap) {
      return;
    }

    const playlist = bootstrap.playlists.playlists.find((item) => item.id === playlistId);
    if (!playlist) {
      return;
    }

    const requests = shuffleTrackRequests(
      buildPlaylistTrackRequests(bootstrap.library.tracks, playlist),
    );
    if (requests.length === 0) {
      return;
    }

    try {
      const playback = await replaceQueue(requests, true);
      commitPlaybackSnapshot(playback);
      setSelectedPlaylistId(playlistId);
      setActivePane('playlist');
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handleRenamePlaylist(playlistId: string, name: string) {
    try {
      const playlists = await renamePlaylist(playlistId, name);
      setBootstrap((current) => (current ? { ...current, playlists } : current));
      setSelectedPlaylistId(playlistId);
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handleDeletePlaylist(playlistId: string) {
    try {
      const playlists = await deletePlaylist(playlistId);
      setBootstrap((current) => (current ? { ...current, playlists } : current));
      if (selectedPlaylistId === playlistId) {
        setSelectedPlaylistId(playlists.playlists[0]?.id ?? null);
      }
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handleRegeneratePlaylistIcon(playlistId: string) {
    try {
      const playlists = await regeneratePlaylistIcon(playlistId);
      setBootstrap((current) => (current ? { ...current, playlists } : current));
      setSelectedPlaylistId(playlistId);
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handleExportPlaylist(playlistId: string) {
    try {
      await exportPlaylistM3u(playlistId);
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handleImportPlaylist() {
    try {
      const selectedPath = await pickPlaylistFile();
      if (selectedPath) {
        setPlaylistImportPath(selectedPath);
      }
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  function handleImportSuccess(playlistsSnapshot: PlaylistSnapshot) {
    setBootstrap((current) => (current ? { ...current, playlists: playlistsSnapshot } : current));
    const imported = playlistsSnapshot.playlists[playlistsSnapshot.playlists.length - 1];
    if (imported) {
      setSelectedPlaylistId(imported.id);
      setActivePane('playlist');
    }
    setError(null);
  }

  async function handleRemoveTracksFromPlaylist(
    playlistId: string,
    trackIds: string[],
  ) {
    try {
      const playlists = await removeTracksFromPlaylist(playlistId, trackIds);
      setBootstrap((current) => (current ? { ...current, playlists } : current));
      setSelectedPlaylistId(playlistId);
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handleReorderPlaylistTracks(
    playlistId: string,
    trackIds: string[],
  ) {
    try {
      const playlists = await reorderPlaylistTracks(playlistId, trackIds);
      setBootstrap((current) => (current ? { ...current, playlists } : current));
      setSelectedPlaylistId(playlistId);
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function handleReorderPlaylists(playlistIds: string[]) {
    try {
      const playlists = await reorderPlaylists(playlistIds);
      setBootstrap((current) => (current ? { ...current, playlists } : current));
      setError(null);
    } catch (reason) {
      setError(String(reason));
    }
  }

  if (!bootstrap) {
    return (
      <main className="app-shell app-shell--loading">
        <div className="loading-card">
          <p className="eyebrow">Aria</p>
          <h1>Bootstrapping desktop shell...</h1>
          <p>{error ?? 'Waiting for the Rust core to become ready.'}</p>
        </div>
      </main>
    );
  }

  return (
    <main className={`app-shell app-shell--${uiPrefs.navStyle}`}>
      <div className="app-shell__body">
        {uiPrefs.navStyle === 'sidebar' ? (
          <aside
            aria-label="App Navigation"
            className={`app-sidebar${uiPrefs.sidebarCollapsed ? ' app-sidebar--collapsed' : ''}`}
          >
            <div className="app-sidebar__header">
              <div
                className="app-sidebar__brand"
                onClick={() => setActivePane('library')}
                role="button"
                style={{ cursor: 'pointer' }}
                tabIndex={0}
                title="Aria — Hi-Fi Classical"
              >
                <span className="app-sidebar__logo">
                  <AriaAppLogo size={28} />
                </span>
                {!uiPrefs.sidebarCollapsed ? (
                  <div className="app-sidebar__brand-text">
                    <span className="app-sidebar__title">Aria</span>
                    <span className="app-sidebar__tagline">Hi-Fi Classical</span>
                  </div>
                ) : null}
              </div>
              <button
                aria-label={uiPrefs.sidebarCollapsed ? 'Expand sidebar' : 'Collapse sidebar'}
                className="ghost-button app-sidebar__collapse-toggle"
                onClick={handleToggleSidebar}
                title={uiPrefs.sidebarCollapsed ? 'Expand sidebar (Ctrl+B)' : 'Collapse sidebar (Ctrl+B)'}
                type="button"
              >
                <SidebarToggleIcon size={16} />
              </button>
            </div>

            <nav className="app-sidebar__nav">
              {topLevelNavPanes.map((pane) => {
                const isActive = activePane === pane || (pane === 'library' && activePane === 'album');
                const itemLabel =
                  pane === 'queue' && remainingQueueCount > 0
                    ? `${paneMeta[pane].label} (${remainingQueueCount})`
                    : paneMeta[pane].label;
                return (
                  <button
                    aria-current={isActive ? 'page' : undefined}
                    aria-label={uiPrefs.sidebarCollapsed ? itemLabel : undefined}
                    className={`app-sidebar__item${isActive ? ' app-sidebar__item--active' : ''}`}
                    key={pane}
                    onClick={() => setActivePane(pane)}
                    title={itemLabel}
                    type="button"
                  >
                    <span className="app-sidebar__item-icon">{getPaneIcon(pane)}</span>
                    {!uiPrefs.sidebarCollapsed ? (
                      <span className="app-sidebar__item-label">{paneMeta[pane].label}</span>
                    ) : null}
                    {pane === 'queue' && remainingQueueCount > 0 ? (
                      <span
                        aria-hidden={uiPrefs.sidebarCollapsed ? true : undefined}
                        className="app-sidebar__item-badge"
                      >
                        {remainingQueueCount}
                      </span>
                    ) : null}
                  </button>
                );
              })}
            </nav>

            <div className="app-sidebar__footer">
              <button
                className="ghost-button app-sidebar__sync-button"
                disabled={isSyncingRemote}
                onClick={() => void handleRefreshFromRemote()}
                title="Refresh and download library metadata and tracks from remote storage"
                type="button"
              >
                <RefreshIcon className={isSyncingRemote ? 'aria-spinning' : ''} />
                {!uiPrefs.sidebarCollapsed ? (
                  <span>{isSyncingRemote ? 'Syncing...' : 'Sync Remote'}</span>
                ) : null}
              </button>
            </div>
          </aside>
        ) : null}

        <section className="workspace">
          <div className="workspace__topbar">
            {uiPrefs.navStyle === 'topbar' ? (
              <div className="workspace__brand-and-tabs">
                <div
                  className="app-sidebar__brand"
                  onClick={() => setActivePane('library')}
                  role="button"
                  style={{ cursor: 'pointer' }}
                  tabIndex={0}
                  title="Aria — Hi-Fi Classical"
                >
                  <span className="app-sidebar__logo">
                    <AriaAppLogo size={26} />
                  </span>
                  <div className="app-sidebar__brand-text">
                    <span className="app-sidebar__title" style={{ fontSize: '0.9rem' }}>Aria</span>
                  </div>
                </div>
                {activePane === 'album' || activePane === 'player' ? (
                  <button
                    className="ghost-button album-header__back-btn"
                    onClick={() => setActivePane(activePane === 'player' ? previousPane : 'library')}
                    type="button"
                    title={activePane === 'player' ? 'Close Player' : 'Back to Library'}
                    style={{
                      display: 'inline-flex',
                      alignItems: 'center',
                      gap: '0.4rem',
                      marginRight: '0.5rem',
                      fontSize: '0.82rem',
                    }}
                  >
                    <ArrowLeftIcon size={14} />
                    <span>Back</span>
                  </button>
                ) : null}
                <nav className="pane-tabs">
                  {topLevelNavPanes.map((pane) => {
                    const isActive = activePane === pane || (pane === 'library' && activePane === 'album');
                    return (
                      <button
                        className={isActive ? 'pane-tabs__active' : 'ghost-button'}
                        key={pane}
                        onClick={() => setActivePane(pane)}
                        type="button"
                      >
                        <span className="pane-tabs__icon">{getPaneIcon(pane)}</span>
                        <span>
                          {pane === 'queue'
                            ? `${paneMeta[pane].label} (${remainingQueueCount})`
                            : paneMeta[pane].label}
                        </span>
                      </button>
                    );
                  })}
                </nav>
              </div>
            ) : (
              <div className="workspace__heading">
                {activePane === 'album' || activePane === 'player' ? (
                  <button
                    className="ghost-button album-header__back-btn"
                    onClick={() => setActivePane(activePane === 'player' ? previousPane : 'library')}
                    type="button"
                    title={activePane === 'player' ? 'Close Player' : 'Back to Library'}
                    style={{
                      display: 'inline-flex',
                      alignItems: 'center',
                      gap: '0.4rem',
                      marginRight: '0.75rem',
                      fontSize: '0.84rem',
                    }}
                  >
                    <ArrowLeftIcon size={16} />
                    <span>Back</span>
                  </button>
                ) : null}
                <h1 className="workspace__pane-title">{paneMeta[activePane].label}</h1>
              </div>
            )}

            <div className="workspace__status">
              {uiPrefs.navStyle === 'topbar' ? (
                <button
                  className="ghost-button workspace__sync-button"
                  disabled={isSyncingRemote}
                  onClick={() => void handleRefreshFromRemote()}
                  title="Refresh and download library metadata and tracks from remote storage"
                  type="button"
                >
                  <RefreshIcon className={isSyncingRemote ? 'aria-spinning' : ''} />
                  <span>{isSyncingRemote ? 'Refreshing...' : 'Refresh Remote'}</span>
                </button>
              ) : null}
              {error ? (
                <div
                  className={`device-chip workspace__status-chip workspace__status-chip--error ${
                    isErrorExpanded ? 'workspace__status-chip--expanded' : ''
                  }`}
                  onClick={() => setIsErrorExpanded((prev) => !prev)}
                  title={error}
                  role="alert"
                >
                  <span>{error}</span>
                  <button
                    aria-label="Copy error"
                    className="ghost-button workspace__status-chip-btn"
                    onClick={(e) => {
                      e.stopPropagation();
                      if (navigator.clipboard?.writeText) {
                        navigator.clipboard.writeText(error).then(() => {
                          setErrorCopied(true);
                          setTimeout(() => setErrorCopied(false), 2000);
                        });
                      }
                    }}
                    title="Copy full error message"
                    type="button"
                  >
                    {errorCopied ? 'Copied' : 'Copy'}
                  </button>
                  <button
                    aria-label="Dismiss error"
                    className="ghost-button workspace__status-chip-btn"
                    onClick={(e) => {
                      e.stopPropagation();
                      setError(null);
                      setIsErrorExpanded(false);
                      setActiveUploadProgress(null);
                    }}
                    title="Dismiss"
                    type="button"
                  >
                    ×
                  </button>
                </div>
              ) : activeUploadProgress ? (
                <div
                  className="device-chip workspace__status-chip workspace__status-chip--active"
                  title={`Uploading: ${activeUploadProgress.albumTitle} (${activeUploadProgress.currentFile})`}
                >
                  <RefreshIcon className="aria-spinning" />
                  <span>
                    {(() => {
                      const completed = Math.min(activeUploadProgress.completedFiles, activeUploadProgress.totalFiles);
                      const total = activeUploadProgress.totalFiles;
                      if (activeUploadProgress.status === 'checking_remote') {
                        return `${activeUploadProgress.albumTitle}: Checking remote...`;
                      }
                      if (activeUploadProgress.status === 'already_synced') {
                        return `${activeUploadProgress.albumTitle}: Already synced`;
                      }
                      if (activeUploadProgress.status === 'uploading_art') {
                        return `${activeUploadProgress.albumTitle}: Uploading cover art`;
                      }
                      if (activeUploadProgress.status === 'writing_manifest') {
                        return `${activeUploadProgress.albumTitle}: Writing manifest`;
                      }
                      if (activeUploadProgress.status === 'updating_master_index') {
                        return `${activeUploadProgress.albumTitle}: Updating remote index`;
                      }
                      if (
                        activeUploadProgress.status === 'uploading_playlist_manifest' ||
                        activeUploadProgress.status === 'uploading_playlist_m3u8' ||
                        activeUploadProgress.status === 'updating_playlist_index'
                      ) {
                        return `Saving remote playlist files...`;
                      }
                      if (activeUploadProgress.status === 'uploading_track') {
                        return `${activeUploadProgress.albumTitle}: Uploading (${completed}/${total})`;
                      }
                      if (activeUploadProgress.status === 'track_uploaded') {
                        return `${activeUploadProgress.albumTitle}: Uploaded ${completed}/${total}`;
                      }
                      return `${activeUploadProgress.albumTitle}: ${completed}/${total}`;
                    })()}
                  </span>
                </div>
              ) : activeSyncProgress ? (
                <div
                  className="device-chip workspace__status-chip workspace__status-chip--active"
                  title={activeSyncProgress.currentAlbum ? `Current: ${activeSyncProgress.currentAlbum}` : undefined}
                >
                  <RefreshIcon className="aria-spinning" />
                  <span>
                    {(() => {
                      const { status, completedAlbums, totalAlbums, currentAlbum } = activeSyncProgress;
                      if (status === 'checking_index') {
                        return 'Checking remote library index...';
                      }
                      if (status === 'saving_database') {
                        return currentAlbum || 'Saving to database...';
                      }
                      if (status === 'updating_library') {
                        return currentAlbum || 'Updating local library catalog...';
                      }
                      if (status === 'syncing_playlists') {
                        return currentAlbum || 'Syncing remote playlists...';
                      }
                      if (status === 'albums_fetched') {
                        return currentAlbum || 'Processing synced albums...';
                      }
                      if (totalAlbums > 0 && completedAlbums < totalAlbums) {
                        return `Syncing: ${completedAlbums}/${totalAlbums} albums`;
                      }
                      if (currentAlbum) {
                        return `Syncing: ${currentAlbum}`;
                      }
                      return totalAlbums > 0 ? `Syncing: ${totalAlbums} albums` : 'Syncing remote storage...';
                    })()}
                  </span>
                </div>
              ) : importingFolderLabel ? (
                <div
                  className="device-chip workspace__status-chip workspace__status-chip--active"
                  title={`Importing folder ${importingFolderLabel}`}
                >
                  <RefreshIcon className="aria-spinning" />
                  <span>Importing folder: {importingFolderLabel}...</span>
                </div>
              ) : rescanningLabel ? (
                <div
                  className="device-chip workspace__status-chip workspace__status-chip--active"
                  title={`Rescanning tags for ${rescanningLabel}`}
                >
                  <RefreshIcon className="aria-spinning" />
                  <span>Rescanning tags: {rescanningLabel}...</span>
                </div>
              ) : uploadStatusMessage ? (
                <div
                  className="device-chip workspace__status-chip workspace__status-chip--success"
                >
                  <span>{uploadStatusMessage}</span>
                </div>
              ) : syncStatusMessage ? (
                <div
                  className="device-chip workspace__status-chip workspace__status-chip--success"
                >
                  <span>{syncStatusMessage}</span>
                </div>
              ) : rescanStatusMessage ? (
                <div
                  className="device-chip workspace__status-chip workspace__status-chip--success"
                >
                  <span>{rescanStatusMessage}</span>
                </div>
              ) : null}
            </div>
          </div>

          <section className="workspace__content">
            <Suspense fallback={null}>
              {activePane === 'library' ? (
              <LibraryPane
                artRefreshVersion={artRefreshVersion}
                filter={libraryFilter}
                gridSize={uiPrefs.gridSize}
                isRescanningAlbums={
                  Boolean(rescanningLabel) || bootstrap.library.isScanning
                }
                isSyncingRemote={isSyncingRemote}
                onAddToPlaylist={handleAddAlbumsToPlaylist}
                onAddToQueue={handleAddAlbumsToQueue}
                onAddTracksToPlaylist={handleAddTracksToPlaylist}
                onAddTracksToQueue={handleAddTracksToQueue}
                onFilterChange={setLibraryFilter}
                onGoToDirectory={handleGoToAlbumDirectories}
                onGridSizeChange={(gridSize) => handleUiPrefsChange({ ...uiPrefs, gridSize })}
                onOpenAlbum={handleOpenAlbum}
                onPlayAlbum={(albumIds) => handleReplaceQueueForAlbums(albumIds, true)}
                onPlayTracks={handleReplaceQueueAndPlayTracks}
                onRandomPlayTracks={handleRandomPlayTracks}
                onRefreshRemote={handleRefreshFromRemote}
                onReplaceQueue={(albumIds) =>
                  handleReplaceQueueForAlbums(albumIds, false)}
                onRescanAlbums={handleRescanAlbums}
                onSortByChange={setLibrarySortBy}
                onUploadAlbum={(albumTitle, albumId) => {
                  setUploadAlbumTitle(albumTitle);
                  setUploadAlbumId(albumId ?? null);
                }}
                remoteStorageOnly={remoteStorageOnly}
                selectedAlbumId={selectedAlbumId}
                sortBy={librarySortBy}
                tracks={visibleTracks}
              />
            ) : null}

            {activePane === 'album' ? (
              <AlbumPane
                artRefreshVersion={artRefreshVersion}
                isRescanningAlbum={
                  Boolean(rescanningLabel) || bootstrap.library.isScanning
                }
                mappings={bootstrap.library.fieldMappings}
                onAddAlbumToPlaylist={handleAddAlbumToPlaylist}
                onAddTracksToPlaylist={handleAddTracksToPlaylist}
                onAddTracksToQueue={handleAddTracksToQueue}
                onAddToQueue={handleAddAlbumToQueue}
                onBackToLibrary={() => setActivePane('library')}
                onExportField={handleExportField}
                onGoToDirectory={handleGoToAlbumDirectory}
                onPlayAlbum={(albumId) => handleReplaceQueue(albumId, true)}
                onPlayTracks={handlePlayTracks}
                onRememberExportTag={rememberSessionExportTag}
                onReplaceQueue={(albumId) => handleReplaceQueue(albumId, false)}
                onRescanAlbum={handleRescanAlbum}
                onShowInExplorer={handleShowTrackInExplorer}
                onTrackTableChange={handleAlbumTrackTableChange}
                onUploadAlbum={(albumTitle, albumId) => {
                  setUploadAlbumTitle(albumTitle);
                  setUploadAlbumId(albumId ?? null);
                }}
                selectedAlbumId={selectedAlbumId}
                sessionExportTags={sessionExportTags}
                settings={bootstrap.settings.albumTrackTable}
                tracks={visibleTracks}
              />
            ) : null}

            {activePane === 'player' ? (
              <PlayerPane
                aiNotesSettings={bootstrap.settings.aiNotes}
                currentTrack={currentTrackDetails}
                isMobile={isAndroidPlatform}
                isTonalityCollapsed={isTonalityCollapsed}
                isVisualizerCollapsed={uiPrefs.visualizerCollapsed}
                isVisualizerTheaterOpen={isVisualizerTheaterOpen}
                mappings={bootstrap.library.fieldMappings}
                onClose={handleClosePlayerPane}
                onNext={handleNextTrack}
                onOpenAlbum={handleOpenAlbum}
                onPlay={handlePlay}
                onPrevious={handlePreviousTrack}
                onSeek={handleSeek}
                onStop={handleStop}
                onTonalityCollapsedChange={handleTonalityCollapsedChange}
                onVisualizerCollapsedChange={handleVisualizerCollapsedChange}
                onVisualizerModeChange={handleVisualizerModeChange}
                onVisualizerTheaterOpenChange={setIsVisualizerTheaterOpen}
                playback={bootstrap.playback}
                tonality={tonality}
                tonalityMode={bootstrap.settings.tonalityAnalysis ?? 'simple'}
                visualizerMode={uiPrefs.visualizerMode}
              />
            ) : null}

            <TrackPane
              highlightTrackId={highlightTrackId}
              isActive={activePane === 'tracks'}
              mappings={bootstrap.library.fieldMappings}
              onAddAlbumToPlaylist={handleAddAlbumToPlaylist}
              onAddAlbumToQueue={handleAddAlbumToQueue}
              onAddToPlaylist={handleAddTracksToPlaylist}
              onAddToQueue={handleAddTracksToQueue}
              onClearHighlightTrack={() => setHighlightTrackId(null)}
              onEditTrackTags={handleEditTrackTags}
              onExportField={handleExportField}
              onGoToDirectory={handleGoToAlbumDirectory}
              onOpenAlbum={handleOpenAlbum}
              onPlayAlbum={(albumId) => handleReplaceQueue(albumId, true)}
              onPlayTracks={handlePlayTracks}
              onRememberExportTag={rememberSessionExportTag}
              onReplaceQueue={(albumId) => handleReplaceQueue(albumId, false)}
              onReplaceQueueAndPlayTracks={handleReplaceQueueAndPlayTracks}
              onShowInExplorer={handleShowTrackInExplorer}
              onTrackTableChange={handleTrackTableChange}
              onUploadAlbum={(albumTitle, albumId) => {
                setUploadAlbumTitle(albumTitle);
                setUploadAlbumId(albumId ?? null);
              }}
              sessionExportTags={sessionExportTags}
              settings={bootstrap.settings.trackTable}
              tracks={visibleTracks}
            />

            {activePane === 'playlist' ? (
              <PlaylistPane
                gridSize={uiPrefs.gridSize}
                onAddPlaylistToQueue={handleAddPlaylistToQueue}
                onAddTracksToQueue={handleAddTracksToQueue}
                onDeletePlaylist={handleDeletePlaylist}
                onExportPlaylist={handleExportPlaylist}
                onGridSizeChange={(gridSize) => handleUiPrefsChange({ ...uiPrefs, gridSize })}
                onImportPlaylist={handleImportPlaylist}
                onOpenAiAssistant={() => setIsAiPlaylistDialogOpen(true)}
                onOpenAlbum={handleOpenAlbum}
                onPlayPlaylist={handlePlayPlaylist}
                onPlayTracks={handlePlayTracks}
                onRegeneratePlaylistIcon={handleRegeneratePlaylistIcon}
                onRemoveTracks={handleRemoveTracksFromPlaylist}
                onReorderTracks={handleReorderPlaylistTracks}
                onReorderPlaylists={handleReorderPlaylists}
                onRenamePlaylist={handleRenamePlaylist}
                onReplaceQueueAndPlayTracks={handleReplaceQueueAndPlayTracks}
                onSelectPlaylist={setSelectedPlaylistId}
                onShufflePlayPlaylist={handleShufflePlayPlaylist}
                onTrackTableChange={handlePlaylistTrackTableChange}
                onUploadPlaylist={(playlist) => setUploadPlaylist(playlist)}
                playlists={bootstrap.playlists.playlists}
                selectedPlaylistId={selectedPlaylistId}
                settings={bootstrap.settings.playlistTrackTable}
                tracks={bootstrap.library.tracks}
              />
            ) : null}

            {activePane === 'queue' ? (
              <QueuePane
                onClearQueue={handleClearQueue}
                onOpenAlbum={handleOpenAlbum}
                onOpenTrack={handleOpenTrack}
                onPlayQueueIndex={handlePlayQueueIndex}
                onRandomPlay={() => handleRandomPlayTracks(visibleTracks)}
                onRestoreOrder={handleRestoreQueueOrder}
                onShuffle={handleShuffleQueue}
                playback={bootstrap.playback}
                randomPlayTrackCount={visibleTracks.length}
                tracks={bootstrap.library.tracks}
              />
            ) : null}

            {activePane === 'settings' && visibleLibrary ? (
              <SettingsPane
                currentOutputDevice={bootstrap.playback.outputDevice}
                draftCatalogRules={draftCatalogRules}
                draftMappings={draftMappings}
                exportingRootPath={exportingRootPath}
                library={visibleLibrary}
                onAddCatalogRule={handleAddCatalogRule}
                onAddDirectory={handleAddDirectory}
                onImportFolder={handleImportFolder}
                onAddField={handleAddField}
                onClearLibrary={handleClearLibrary}
                onExportRootIndex={handleExportRootIndex}
                onFullRescanAll={() => void handleRescanAll(true)}
                onFullRescanRoot={(path) => void handleRefreshRoot(path, true)}
                onPlaybackPreferencesChange={handlePlaybackPreferencesChange}
                onAutoSyncOnStartupChange={handleAutoSyncOnStartupChange}
                remoteStorageOnly={remoteStorageOnly}
                onRemoteStorageOnlyChange={handleRemoteStorageOnlyChange}
                onAndroidAutoTitleScrollChange={handleAndroidAutoTitleScrollChange}
                onTonalityAnalysisChange={handleTonalityAnalysisChange}
                onRefreshRoot={(path) => void handleRefreshRoot(path, false)}
                onRemoveCatalogRule={handleRemoveCatalogRule}
                onRemoveField={handleRemoveField}
                onRemoveRoot={handleRemoveRoot}
                onRemoteTargetsChange={(targets) =>
                  setBootstrap((current) => (current ? { ...current, remoteTargets: targets } : current))}
                onRescanAll={() => void handleRescanAll(false)}
                onSaveCatalogRules={handleSaveCatalogRules}
                onSaveMappings={handleSaveMappings}
                onSelectMappingFormat={setSelectedMappingFormat}
                onSwitchRootMode={handleSwitchRootMode}
                onThemeChange={handleThemeChange}
                onUiPrefsChange={handleUiPrefsChange}
                onUpdateCatalogRule={handleUpdateCatalogRule}
                onUpdateField={handleUpdateField}
                onUpdateRoot={handleUpdateRoot}
                outputDevices={outputDevices}
                remoteTargets={bootstrap.remoteTargets ?? []}
                selectedMappingFormat={selectedMappingFormat}
                settings={bootstrap.settings}
                uiPrefs={uiPrefs}
                isAndroid={isAndroidPlatform}
                onAiNotesSettingsChange={(aiNotes) =>
                  setBootstrap((current) =>
                    current
                      ? {
                          ...current,
                          settings: { ...current.settings, aiNotes },
                        }
                      : current
                  )
                }
                onCatalogExportSettingsChange={(catalogExport) =>
                  setBootstrap((current) =>
                    current
                      ? {
                          ...current,
                          settings: { ...current.settings, catalogExport },
                        }
                      : current
                  )
                }
                onLoggingSettingsChange={(logging) =>
                  setBootstrap((current) =>
                    current
                      ? {
                          ...current,
                          settings: { ...current.settings, logging },
                        }
                      : current
                  )
                }
              />
            ) : null}
            </Suspense>
          </section>
        </section>
      </div>

      <PlayerBar
        currentTrack={currentTrackDetails}
        isFavorited={isCurrentTrackFavorited}
        isPlayerPaneActive={activePane === 'player'}
        isVisualizerOpen={
          !isAndroidPlatform &&
          activePane === 'player' &&
          (!uiPrefs.visualizerCollapsed || isVisualizerTheaterOpen)
        }
        onFavorite={handleFavoriteCurrentTrack}
        onNext={handleNextTrack}
        onOpenTonality={handleOpenTonality}
        onOpenVisualizer={isAndroidPlatform ? undefined : handleOpenVisualizer}
        onPlay={handlePlay}
        onPrevious={handlePreviousTrack}
        onSeek={handleSeek}
        onStop={handleStop}
        onTogglePlayerPane={handleTogglePlayerPane}
        onUnfavorite={handleUnfavoriteCurrentTrack}
        onVolumeChange={handleVolumeChange}
        playback={bootstrap.playback}
        tonality={tonality}
        tonalityMode={bootstrap.settings.tonalityAnalysis ?? 'simple'}
        volume={bootstrap.settings.playback.volume}
        waveform={isAndroidPlatform ? null : waveform}
      />

      <Suspense fallback={null}>
        {playlistPickerState ? (
          <PlaylistPickerDialog
            onAddToExisting={handleAddTracksToExistingPlaylist}
            onClose={() => setPlaylistPickerState(null)}
            onCreate={handleCreatePlaylist}
            playlists={bootstrap.playlists.playlists}
            suggestedName={playlistPickerState.suggestedName}
            trackCount={playlistPickerState.trackIds.length}
          />
        ) : null}

        {playlistImportPath ? (
          <PlaylistImportDialog
            filePath={playlistImportPath}
            isOpen={true}
            onClose={() => setPlaylistImportPath(null)}
            onImportSuccess={handleImportSuccess}
          />
        ) : null}

        {isAiPlaylistDialogOpen ? (
          <AiPlaylistDialog
            aiNotes={bootstrap.settings.aiNotes}
            onAddTracksToQueue={handleAddTracksToQueue}
            onClose={() => setIsAiPlaylistDialogOpen(false)}
            onCreatePlaylist={handleCreateAiPlaylist}
            onOpenAlbum={(albumId) => {
              setIsAiPlaylistDialogOpen(false);
              handleOpenAlbum(albumId);
            }}
            onPlayTracks={handleReplaceQueueAndPlayTracks}
            tracks={bootstrap.library.tracks}
          />
        ) : null}

        {uploadAlbumTitle ? (
          <RemoteUploadDialog
            albumTitle={uploadAlbumTitle}
            albumId={uploadAlbumId ?? undefined}
            targets={bootstrap.remoteTargets ?? []}
            onClose={() => {
              setUploadAlbumTitle(null);
              setUploadAlbumId(null);
            }}
            onUploadStarted={(targetName, title) => {
              setError(null);
              setActiveSyncProgress(null);
              setActiveUploadProgress(null);
              setUploadStatusMessage(`Starting upload of "${title}" to ${targetName}...`);
              setTimeout(() => setUploadStatusMessage(null), 4000);
            }}
          />
        ) : null}

        {uploadPlaylist ? (
          <RemotePlaylistUploadDialog
            onClose={() => setUploadPlaylist(null)}
            onUploadStarted={(targetName, playlistName) => {
              setError(null);
              setActiveSyncProgress(null);
              setActiveUploadProgress(null);
              setUploadStatusMessage(`Starting upload of playlist "${playlistName}" to ${targetName}...`);
              setTimeout(() => setUploadStatusMessage(null), 4000);
            }}
            playlist={uploadPlaylist}
            targets={bootstrap.remoteTargets ?? []}
            tracks={bootstrap.library.tracks}
          />
        ) : null}

        {uploadFailedItems && uploadFailedItems.length > 0 ? (
          <RemoteUploadFailureDialog
            failedItems={uploadFailedItems}
            onClose={() => setUploadFailedItems(null)}
          />
        ) : null}

        {pendingDirectoryIndexChoice ? (
          <AddDirectoryIndexDialog
            isSubmitting={isAddingDirectoryChoice}
            onCancel={() => setPendingDirectoryIndexChoice(null)}
            onChoose={(mode) => {
              void handleConfirmAddDirectoryMode(mode);
            }}
            path={pendingDirectoryIndexChoice.path}
            probe={pendingDirectoryIndexChoice.probe}
          />
        ) : null}
      </Suspense>

      {confirmClearLibraryOpen ? (
        <div
          className="dialog-backdrop"
          onClick={() => setConfirmClearLibraryOpen(false)}
          role="presentation"
        >
          <div
            aria-labelledby="clear-library-dialog-title"
            aria-modal="true"
            className="dialog-card"
            onClick={(event) => event.stopPropagation()}
            role="dialog"
            style={{ maxWidth: '440px' }}
          >
            <div className="dialog-card__header">
              <div>
                <p className="section-card__eyebrow">Library</p>
                <h3 id="clear-library-dialog-title">Clear Library</h3>
              </div>
              <button
                className="ghost-button"
                onClick={() => setConfirmClearLibraryOpen(false)}
                type="button"
              >
                Close
              </button>
            </div>
            <p className="panel-copy">
              Clear the library? This removes all indexed tracks and library directories from Aria.
            </p>
            <div style={{ display: 'flex', justifyContent: 'flex-end', gap: '0.6rem', marginTop: '1.2rem' }}>
              <button
                className="ghost-button"
                onClick={() => setConfirmClearLibraryOpen(false)}
                type="button"
              >
                Cancel
              </button>
              <button
                className="ghost-button"
                onClick={() => void handleConfirmClearLibrary()}
                style={{
                  background: 'rgba(239, 83, 80, 0.2)',
                  color: '#ef5350',
                  borderColor: '#ef5350',
                }}
                type="button"
              >
                Clear library
              </button>
            </div>
          </div>
        </div>
      ) : null}
    </main>
  );
}

function normalizeSessionExportTag(tagName: string): string {
  return tagName.trim().toUpperCase();
}

function findFieldMappingIndex(
  mappings: LibraryFieldMapping[],
  format: FieldMappingFormat,
  index: number,
): number {
  const normalizedFormat = normalizeFieldMappingFormat(format);
  let seen = 0;

  for (let currentIndex = 0; currentIndex < mappings.length; currentIndex += 1) {
    if (normalizeFieldMappingFormat(mappings[currentIndex].format) !== normalizedFormat) {
      continue;
    }

    if (seen === index) {
      return currentIndex;
    }

    seen += 1;
  }

  return -1;
}

function shuffleTrackRequests<T>(items: T[]): T[] {
  const shuffled = [...items];
  for (let index = shuffled.length - 1; index > 0; index -= 1) {
    const swapIndex = Math.floor(Math.random() * (index + 1));
    [shuffled[index], shuffled[swapIndex]] = [shuffled[swapIndex], shuffled[index]];
  }
  return shuffled;
}

function normalizeLibraryPath(path: string) {
  const trimmed = path.trim();
  if (!trimmed) {
    return '';
  }
  if (trimmed.length <= 3) {
    return trimmed.toLowerCase();
  }
  return trimmed.replace(/[\\/]+$/, '').toLowerCase();
}

function libraryPathsEqual(left: string, right: string) {
  return normalizeLibraryPath(left) === normalizeLibraryPath(right);
}

function normalizeLibraryPathSegments(path: string): string[] {
  return path
    .trim()
    .replace(/\\/g, '/')
    .replace(/\/+$/, '')
    .split('/')
    .filter(Boolean)
    .map((segment) => segment.toLowerCase());
}

function isFolderWithinRoot(rootPath: string, folderPath: string): boolean {
  const rootSegments = normalizeLibraryPathSegments(rootPath);
  const folderSegments = normalizeLibraryPathSegments(folderPath);
  if (rootSegments.length === 0 || folderSegments.length < rootSegments.length) {
    return false;
  }
  return rootSegments.every((segment, index) => folderSegments[index] === segment);
}

function buildAlbumRequestsForSelection(
  tracks: ScannedTrack[],
  albumIds: string[],
) {
  return albumIds.flatMap((albumId) => buildAlbumTrackRequests(tracks, albumId));
}
