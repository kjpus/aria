import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { defaultFieldMappings } from './field-mapping-presets';
import { isTauriRuntime } from './runtime';
import type {
  AiCacheStats,
  AiLibraryRequest,
  AiLibraryResponse,
  AiModelOption,
  AiNotesSettings,
  AiNotesSettingsUpdate,
  AppBootstrap,
  AppEvent,
  CatalogExportResult,
  CatalogExportSettings,
  CatalogRule,
  ContextLookupRequest,
  ContextNotesResponse,
  FieldExportRequest,
  FolderImportResult,
  LibraryFieldMapping,
  LibraryRootMode,
  LibraryRootUpdate,
  LibrarySnapshot,
  LibraryTracksDelta,
  OutputDeviceSnapshot,
  PlaybackPreferences,
  PlayTrackRequest,
  Playlist,
  PlaylistSnapshot,
  PlaylistImportPreview,
  PlaybackSnapshot,
  PortableIndexProbe,
  RemoteCacheStatus,
  RemoteSyncCompletedEvent,
  RemoteSyncedItem,
  RemoteTarget,
  SettingsSnapshot,
  StorageStatus,
  ThemePreference,
  TrackTagEditRequest,
  TrackRawTags,
  TrackTableSettings,
  DiagnosticLogEntry,
  DiagnosticLogLevel,
  LoggingSettings,
} from '../types/aria';

export const APP_EVENT_NAME = 'aria://app-event';

let previewBootstrap: AppBootstrap = {
  library: {
    roots: [
      {
        path: 'C:\\Music\\Classical\\Great 50',
        label: 'Great 50',
        mode: 'localScan',
        exportIndex: true,
        indexUpdatedAt: null,
      },
    ],
    isScanning: false,
    indexedFiles: 603,
    lastScanAt: 'Preview mode',
    fieldMappings: defaultFieldMappings(),
    catalogRules: [
      {
        label: 'BWV',
        composers: ['Johann Sebastian Bach', 'Bach'],
        enabled: true,
      },
      {
        label: 'WAB',
        composers: ['Anton Bruckner', 'Bruckner'],
        enabled: true,
      },
      {
        label: 'K',
        composers: ['Wolfgang Amadeus Mozart', 'Mozart'],
        enabled: true,
      },
      {
        label: 'D',
        composers: ['Franz Schubert', 'Schubert'],
        enabled: true,
      },
      {
        label: 'WoO',
        composers: [],
        enabled: true,
      },
      {
        label: 'Op',
        composers: [],
        enabled: true,
      },
    ],
    tagInventory: [
      { tag: 'TITLE', occurrences: 603, exampleValues: ['Symphony No. 2 in G major'] },
      { tag: 'ALBUM', occurrences: 603, exampleValues: ['Vaughan Williams Symphony No. 2'] },
      { tag: 'COMPOSER', occurrences: 603, exampleValues: ['Ralph Vaughan Williams'] },
      { tag: 'PERFORMER', occurrences: 420, exampleValues: ['Jascha Heifetz', 'Arthur Rubinstein'] },
      { tag: 'CONDUCTOR', occurrences: 278, exampleValues: ['Bernard Haitink'] },
    ],
    tracks: [
      {
        id: 'preview-1',
        path: 'C:\\Music\\Classical\\Great 50\\Bernard Haitink - Vaughan Williams Symphony No. 2\\01 - Symphony No. 2.flac',
        fileName: '01 - Symphony No. 2.flac',
        albumArtPath: null,
        audio: {
          format: 'FLAC',
          durationMs: 941000,
          sampleRate: 44100,
          bitDepth: 16,
          channels: 2,
        },
        rawTags: {
          ALBUM: ['Vaughan Williams Symphony No. 2 A London Symphony'],
          TITLE: ['Symphony No. 2 in G major "A London Symphony": I. Lento - Allegro risoluto'],
          COMPOSER: ['Ralph Vaughan Williams'],
          CONDUCTOR: ['Bernard Haitink'],
          GENRE: ['Classical'],
          DATE: ['1988'],
          TRACKNUMBER: ['1'],
        },
        mappedFields: {
          album: ['Vaughan Williams Symphony No. 2 A London Symphony'],
          title: ['Symphony No. 2 in G major "A London Symphony": I. Lento - Allegro risoluto'],
          catalog: [],
          composer: ['Ralph Vaughan Williams'],
          genre: ['Classical'],
          conductor: ['Bernard Haitink'],
          ensemble: [],
          soloist: [],
          year: ['1988'],
          disk_number: [],
          track_number: ['1'],
        },
      },
    ],
  },
  playback: {
    status: 'paused',
    currentTrack: {
      id: 'preview-now-playing',
      title: 'Vaughan Williams — Symphony No. 2 in G major',
      subtitle: 'Bernard Haitink • London Philharmonic Orchestra',
      durationMs: 941000,
    },
    queue: [
      {
        id: 'preview-now-playing',
        title: 'Vaughan Williams — Symphony No. 2 in G major',
        subtitle: 'Bernard Haitink • London Philharmonic Orchestra',
        durationMs: 941000,
      },
    ],
    currentQueueIndex: 0,
    queueDepth: 1,
    positionMs: 223000,
    outputDevice: {
      id: 'system-default',
      name: 'System Default',
      backend: 'preview',
      exclusiveCapable: false,
      isDefault: true,
    },
  },
  playlists: {
    playlists: [
      {
        id: 'preview-playlist-1',
        name: 'Keyboard Essentials',
        collageSeed: 0,
        trackIds: ['preview-1'],
        createdAt: '2026-04-12T10:00:00Z',
      },
    ],
  },
  settings: {
    theme: 'dark',
    accentColor: '#d6b16a',
    trackTable: {
      visibleColumns: [
        'track_number',
        'title',
        'composer',
        'conductor',
        'album',
        'year',
        'format',
      ],
      columnWidths: {
        track_number: 96,
        disk_number: 96,
        year: 110,
        format: 110,
        duration: 110,
        file_name: 220,
        path: 360,
        title: 280,
        album: 260,
        composer: 220,
        conductor: 220,
        ensemble: 220,
        soloist: 220,
      },
      sortKey: 'album',
      sortDirection: 'asc',
      secondarySort: [
        { key: 'track_number', direction: 'asc' },
        { key: 'title', direction: 'asc' },
      ],
    },
    albumTrackTable: {
      visibleColumns: [
        'track_number',
        'title',
        'composer',
        'conductor',
        'ensemble',
        'format',
        'duration',
      ],
      columnWidths: {
        track_number: 96,
        disk_number: 96,
        year: 110,
        format: 110,
        duration: 110,
        file_name: 220,
        path: 360,
        title: 280,
        album: 260,
        composer: 220,
        conductor: 220,
        ensemble: 220,
        soloist: 220,
      },
      sortKey: 'track_number',
      sortDirection: 'asc',
      secondarySort: [{ key: 'title', direction: 'asc' }],
    },
    playlistTrackTable: {
      visibleColumns: [
        'track_number',
        'title',
        'composer',
        'conductor',
        'format',
        'duration',
      ],
      columnWidths: {
        track_number: 96,
        disk_number: 96,
        year: 110,
        format: 110,
        duration: 110,
        file_name: 220,
        path: 360,
        title: 280,
        album: 260,
        composer: 220,
        conductor: 220,
        ensemble: 220,
        soloist: 220,
      },
      sortKey: 'track_number',
      sortDirection: 'asc',
      secondarySort: [{ key: 'title', direction: 'asc' }],
    },
    playback: {
      outputDeviceId: null,
      exclusiveMode: false,
      volume: 1,
      deviceVolumes: {
        'system-default': 1,
      },
    },
    autoSyncOnStartup: false,
    remoteStorageOnly: false,
    androidAutoTitleScroll: true,
  },
};

const previewOutputDevices: OutputDeviceSnapshot[] = [
  {
    id: 'system-default',
    name: 'System Default',
    backend: 'preview',
    exclusiveCapable: false,
    isDefault: true,
  },
  {
    id: 'preview-dac',
    name: 'USB DAC',
    backend: 'preview',
    exclusiveCapable: false,
    isDefault: false,
  },
];

export async function bootstrapApp(): Promise<AppBootstrap> {
  if (!isTauriRuntime) {
    return previewBootstrap;
  }
  return invoke<AppBootstrap>('bootstrap');
}

export async function inspectLibraryRootIndex(path: string): Promise<PortableIndexProbe> {
  if (!isTauriRuntime) {
    return {
      found: false,
      version: null,
      generatedAt: null,
      trackCount: 0,
      indexFile: null,
    };
  }
  return invoke<PortableIndexProbe>('inspect_library_root_index', { path });
}

export async function addLibraryRoot(
  path: string,
  options?: { mode?: LibraryRootMode; exportIndex?: boolean },
): Promise<LibrarySnapshot> {
  const mode = options?.mode ?? 'localScan';
  const exportIndex = options?.exportIndex ?? mode === 'localScan';
  if (!isTauriRuntime) {
    previewBootstrap = {
      ...previewBootstrap,
      library: {
        ...previewBootstrap.library,
        roots: [
          ...previewBootstrap.library.roots,
          {
            path,
            label: path.split(/[\\/]/).filter(Boolean).pop() ?? path,
            mode,
            exportIndex,
            indexUpdatedAt: null,
          },
        ],
      },
    };
    return previewBootstrap.library;
  }
  return invoke<LibrarySnapshot>('add_library_root', {
    path,
    mode,
    exportIndex,
  });
}

export async function updateLibraryRoot(update: LibraryRootUpdate): Promise<LibrarySnapshot> {
  if (!isTauriRuntime) {
    previewBootstrap = {
      ...previewBootstrap,
      library: {
        ...previewBootstrap.library,
        roots: previewBootstrap.library.roots.map((root) => {
          if (root.path !== update.path) {
            return root;
          }
          const nextMode = update.mode ?? root.mode;
          const nextExport =
            nextMode === 'portableIndex'
              ? false
              : update.exportIndex ?? root.exportIndex;
          return {
            ...root,
            mode: nextMode,
            exportIndex: nextExport,
          };
        }),
      },
    };
    return previewBootstrap.library;
  }
  return invoke<LibrarySnapshot>('update_library_root', { update });
}

export async function clearLibrary(): Promise<LibrarySnapshot> {
  if (!isTauriRuntime) {
    previewBootstrap = {
      ...previewBootstrap,
      library: {
        ...previewBootstrap.library,
        roots: [],
        indexedFiles: 0,
        lastScanAt: null,
        tagInventory: [],
        tracks: [],
      },
      playlists: {
        playlists: [],
      },
    };
    return previewBootstrap.library;
  }
  return invoke<LibrarySnapshot>('clear_library');
}

export async function removeLibraryRoot(path: string): Promise<LibrarySnapshot> {
  if (!isTauriRuntime) {
    previewBootstrap = {
      ...previewBootstrap,
      library: {
        ...previewBootstrap.library,
        roots: previewBootstrap.library.roots.filter((root) => root.path !== path),
      },
    };
    return previewBootstrap.library;
  }
  return invoke<LibrarySnapshot>('remove_library_root', { path });
}

export async function startLibraryScan(options?: { forceFull?: boolean }): Promise<void> {
  if (!isTauriRuntime) {
    return;
  }
  return invoke<void>('start_library_scan', {
    forceFull: options?.forceFull ?? false,
  });
}

export async function refreshLibraryRoot(
  path: string,
  options?: { forceFull?: boolean },
): Promise<void> {
  if (!isTauriRuntime) {
    return;
  }
  return invoke<void>('refresh_library_root', {
    path,
    forceFull: options?.forceFull ?? false,
  });
}

export async function importLibraryFolder(path: string): Promise<FolderImportResult> {
  if (!isTauriRuntime) {
    return {
      snapshot: previewBootstrap.library,
      folderPath: path,
      importedTracks: 0,
      updatedTracks: 0,
      unchangedTracks: 0,
      removedTracks: 0,
      failedFiles: 0,
    };
  }
  return invoke<FolderImportResult>('import_library_folder', { path });
}

export async function exportLibraryRootIndex(path: string): Promise<LibrarySnapshot> {
  if (!isTauriRuntime) {
    previewBootstrap = {
      ...previewBootstrap,
      library: {
        ...previewBootstrap.library,
        roots: previewBootstrap.library.roots.map((root) =>
          root.path === path
            ? { ...root, indexUpdatedAt: new Date().toISOString() }
            : root,
        ),
      },
    };
    return previewBootstrap.library;
  }
  return invoke<LibrarySnapshot>('export_library_root_index', { path });
}

export async function createPlaylist(
  name: string,
  trackIds: string[],
): Promise<PlaylistSnapshot> {
  if (!isTauriRuntime) {
    const trimmed = name.trim();
    if (!trimmed) {
      throw new Error('Playlist name cannot be empty');
    }

    previewBootstrap = {
      ...previewBootstrap,
      playlists: {
        playlists: [
          ...previewBootstrap.playlists.playlists,
          {
            id: `preview-playlist-${Date.now()}`,
            name: trimmed,
            collageSeed: 0,
            trackIds: Array.from(new Set(trackIds)),
            createdAt: new Date().toISOString(),
          },
        ],
      },
    };
    return previewBootstrap.playlists;
  }
  return invoke<PlaylistSnapshot>('create_playlist', { name, trackIds });
}

export async function addTracksToPlaylist(
  playlistId: string,
  trackIds: string[],
): Promise<PlaylistSnapshot> {
  if (!isTauriRuntime) {
    previewBootstrap = {
      ...previewBootstrap,
      playlists: {
        playlists: previewBootstrap.playlists.playlists.map((playlist) =>
          playlist.id === playlistId
            ? {
                ...playlist,
                trackIds: Array.from(new Set([...playlist.trackIds, ...trackIds])),
              }
            : playlist,
        ),
      },
    };
    return previewBootstrap.playlists;
  }
  return invoke<PlaylistSnapshot>('add_tracks_to_playlist', {
    playlistId,
    trackIds,
  });
}

export async function renamePlaylist(
  playlistId: string,
  name: string,
): Promise<PlaylistSnapshot> {
  if (!isTauriRuntime) {
    const trimmed = name.trim();
    if (!trimmed) {
      throw new Error('Playlist name cannot be empty');
    }

    previewBootstrap = {
      ...previewBootstrap,
      playlists: {
        playlists: previewBootstrap.playlists.playlists.map((playlist) =>
          playlist.id === playlistId ? { ...playlist, name: trimmed } : playlist,
        ),
      },
    };
    return previewBootstrap.playlists;
  }
  return invoke<PlaylistSnapshot>('rename_playlist', { playlistId, name });
}

export async function deletePlaylist(playlistId: string): Promise<PlaylistSnapshot> {
  if (!isTauriRuntime) {
    previewBootstrap = {
      ...previewBootstrap,
      playlists: {
        playlists: previewBootstrap.playlists.playlists.filter(
          (playlist) => playlist.id !== playlistId,
        ),
      },
    };
    return previewBootstrap.playlists;
  }
  return invoke<PlaylistSnapshot>('delete_playlist', { playlistId });
}

export async function regeneratePlaylistIcon(
  playlistId: string,
): Promise<PlaylistSnapshot> {
  if (!isTauriRuntime) {
    previewBootstrap = {
      ...previewBootstrap,
      playlists: {
        playlists: previewBootstrap.playlists.playlists.map((playlist) =>
          playlist.id === playlistId
            ? { ...playlist, collageSeed: playlist.collageSeed + 1 }
            : playlist,
        ),
      },
    };
    return previewBootstrap.playlists;
  }
  return invoke<PlaylistSnapshot>('regenerate_playlist_icon', { playlistId });
}

export async function exportPlaylistM3u(
  playlistId: string,
): Promise<string | null> {
  if (!isTauriRuntime) {
    const playlist = previewBootstrap.playlists.playlists.find(
      (item) => item.id === playlistId,
    );
    return playlist ? `${playlist.name}.m3u` : null;
  }
  return invoke<string | null>('export_playlist_m3u', { playlistId });
}

export async function pickPlaylistFile(): Promise<string | null> {
  if (!isTauriRuntime) {
    return 'G:\\test.m3u';
  }
  return invoke<string | null>('pick_playlist_file');
}

export async function getPlaylistImportPreview(
  filePath: string,
  codepage?: number,
): Promise<PlaylistImportPreview> {
  if (!isTauriRuntime) {
    return {
      filePath,
      name: filePath.split(/[/\\]/).pop()?.replace(/\.[^/.]+$/, '') ?? 'Imported Playlist',
      codepage: codepage ?? 1252,
      systemDefaultCodepage: 1252,
      tracks: [
        {
          title: 'Symphony No. 2 in G major "A London Symphony": I. Lento - Allegro risoluto',
          path: 'C:\\Music\\Classical\\Great 50\\Bernard Haitink - Vaughan Williams Symphony No. 2\\01 - Symphony No. 2.flac',
          trackId: 'preview-1',
        },
        {
          title: 'Víkingur Ólafsson - Non-existent track example',
          path: 'C:\\Music\\Classical\\Great 50\\Vikingur Olafsson\\02 - Nonexistent.flac',
          trackId: null,
        },
      ],
    };
  }
  return invoke<PlaylistImportPreview>('get_playlist_import_preview', { filePath, codepage });
}

export async function commitPlaylistImport(
  filePath: string,
  name: string,
  codepage: number,
): Promise<PlaylistSnapshot> {
  if (!isTauriRuntime) {
    const mockId = `preview-playlist-${Date.now()}`;
    previewBootstrap = {
      ...previewBootstrap,
      playlists: {
        playlists: [
          ...previewBootstrap.playlists.playlists,
          {
            id: mockId,
            name: name,
            collageSeed: 0,
            trackIds: ['preview-1'],
            createdAt: new Date().toISOString(),
          },
        ],
      },
    };
    return previewBootstrap.playlists;
  }
  return invoke<PlaylistSnapshot>('commit_playlist_import', { filePath, name, codepage });
}

export async function removeTracksFromPlaylist(
  playlistId: string,
  trackIds: string[],
): Promise<PlaylistSnapshot> {
  if (!isTauriRuntime) {
    previewBootstrap = {
      ...previewBootstrap,
      playlists: {
        playlists: previewBootstrap.playlists.playlists.map((playlist) =>
          playlist.id === playlistId
            ? {
                ...playlist,
                trackIds: playlist.trackIds.filter((trackId) => !trackIds.includes(trackId)),
              }
            : playlist,
        ),
      },
    };
    return previewBootstrap.playlists;
  }
  return invoke<PlaylistSnapshot>('remove_tracks_from_playlist', { playlistId, trackIds });
}

export async function reorderPlaylistTracks(
  playlistId: string,
  trackIds: string[],
): Promise<PlaylistSnapshot> {
  if (!isTauriRuntime) {
    previewBootstrap = {
      ...previewBootstrap,
      playlists: {
        playlists: previewBootstrap.playlists.playlists.map((playlist) =>
          playlist.id === playlistId
            ? {
                ...playlist,
                trackIds,
              }
            : playlist,
        ),
      },
    };
    return previewBootstrap.playlists;
  }
  return invoke<PlaylistSnapshot>('reorder_playlist_tracks', { playlistId, trackIds });
}

export async function reorderPlaylists(
  playlistIds: string[],
): Promise<PlaylistSnapshot> {
  if (!isTauriRuntime) {
    const map = new Map(previewBootstrap.playlists.playlists.map((p) => [p.id, p]));
    const reordered: Playlist[] = [];
    for (const id of playlistIds) {
      const pl = map.get(id);
      if (pl) {
        reordered.push(pl);
        map.delete(id);
      }
    }
    for (const pl of map.values()) {
      reordered.push(pl);
    }
    previewBootstrap = {
      ...previewBootstrap,
      playlists: { playlists: reordered },
    };
    return previewBootstrap.playlists;
  }
  return invoke<PlaylistSnapshot>('reorder_playlists', { playlistIds });
}

export async function pickDirectory(): Promise<string | null> {
  if (!isTauriRuntime) {
    return null;
  }
  return invoke<string | null>('pick_directory');
}

export async function setFieldMappings(
  mappings: LibraryFieldMapping[],
): Promise<LibrarySnapshot> {
  if (!isTauriRuntime) {
    previewBootstrap = {
      ...previewBootstrap,
      library: {
        ...previewBootstrap.library,
        fieldMappings: mappings,
      },
    };
    return previewBootstrap.library;
  }
  return invoke<LibrarySnapshot>('set_field_mappings', { mappings });
}

export async function setCatalogRules(
  rules: CatalogRule[],
): Promise<LibrarySnapshot> {
  if (!isTauriRuntime) {
    previewBootstrap = {
      ...previewBootstrap,
      library: {
        ...previewBootstrap.library,
        catalogRules: rules,
      },
    };
    return previewBootstrap.library;
  }
  return invoke<LibrarySnapshot>('set_catalog_rules', { rules });
}

export async function getPlaybackSnapshot(): Promise<PlaybackSnapshot> {
  if (!isTauriRuntime) {
    return previewBootstrap.playback;
  }
  return invoke<PlaybackSnapshot>('get_playback_snapshot');
}

export async function play(): Promise<PlaybackSnapshot> {
  if (!isTauriRuntime) {
    return previewBootstrap.playback;
  }
  return invoke<PlaybackSnapshot>('play');
}

export async function playTrack(
  request: PlayTrackRequest,
): Promise<PlaybackSnapshot> {
  if (!isTauriRuntime) {
    previewBootstrap = {
      ...previewBootstrap,
      playback: {
        ...previewBootstrap.playback,
        status: 'playing',
        currentTrack: request.queueItem,
        queue: [request.queueItem],
        currentQueueIndex: 0,
        queueDepth: 1,
        positionMs: 0,
      },
    };
    return previewBootstrap.playback;
  }
  return invoke<PlaybackSnapshot>('play_track', { request });
}

export async function addToQueue(
  requests: PlayTrackRequest[],
): Promise<PlaybackSnapshot> {
  if (!isTauriRuntime) {
    const queue = [...previewBootstrap.playback.queue, ...requests.map((request) => request.queueItem)];
    previewBootstrap = {
      ...previewBootstrap,
      playback: {
        ...previewBootstrap.playback,
        currentTrack: previewBootstrap.playback.currentTrack ?? queue[0] ?? null,
        queue,
        currentQueueIndex:
          previewBootstrap.playback.currentQueueIndex ?? (queue.length > 0 ? 0 : null),
        queueDepth: queue.length,
      },
    };
    return previewBootstrap.playback;
  }
  return invoke<PlaybackSnapshot>('add_to_queue', { requests });
}

export async function replaceQueue(
  requests: PlayTrackRequest[],
  startPlaying: boolean,
): Promise<PlaybackSnapshot> {
  if (!isTauriRuntime) {
    const queue = requests.map((request) => request.queueItem);
    previewBootstrap = {
      ...previewBootstrap,
      playback: {
        ...previewBootstrap.playback,
        status: startPlaying && queue.length > 0 ? 'playing' : 'stopped',
        currentTrack: queue[0] ?? null,
        queue,
        currentQueueIndex: queue.length > 0 ? 0 : null,
        queueDepth: queue.length,
        positionMs: 0,
      },
    };
    return previewBootstrap.playback;
  }
  return invoke<PlaybackSnapshot>('replace_queue', { requests, startPlaying });
}

export async function pause(): Promise<PlaybackSnapshot> {
  if (!isTauriRuntime) {
    return previewBootstrap.playback;
  }
  return invoke<PlaybackSnapshot>('pause');
}

export async function stop(): Promise<PlaybackSnapshot> {
  if (!isTauriRuntime) {
    previewBootstrap = {
      ...previewBootstrap,
      playback: {
        ...previewBootstrap.playback,
        status: 'stopped',
        positionMs: 0,
      },
    };
    return previewBootstrap.playback;
  }
  return invoke<PlaybackSnapshot>('stop');
}

export async function previousTrack(): Promise<PlaybackSnapshot> {
  if (!isTauriRuntime) {
    const currentIndex = previewBootstrap.playback.currentQueueIndex ?? 0;
    const nextIndex = Math.max(0, currentIndex - 1);
    previewBootstrap = {
      ...previewBootstrap,
      playback: {
        ...previewBootstrap.playback,
        status: previewBootstrap.playback.queue[nextIndex] ? 'playing' : 'stopped',
        currentTrack: previewBootstrap.playback.queue[nextIndex] ?? null,
        currentQueueIndex: previewBootstrap.playback.queue[nextIndex] ? nextIndex : null,
        positionMs: 0,
      },
    };
    return previewBootstrap.playback;
  }
  return invoke<PlaybackSnapshot>('previous_track');
}

export async function nextTrack(): Promise<PlaybackSnapshot> {
  if (!isTauriRuntime) {
    const currentIndex = previewBootstrap.playback.currentQueueIndex ?? -1;
    const nextIndex = currentIndex + 1;
    previewBootstrap = {
      ...previewBootstrap,
      playback: {
        ...previewBootstrap.playback,
        status: previewBootstrap.playback.queue[nextIndex] ? 'playing' : 'stopped',
        currentTrack: previewBootstrap.playback.queue[nextIndex] ?? null,
        currentQueueIndex: previewBootstrap.playback.queue[nextIndex] ? nextIndex : null,
        positionMs: 0,
      },
    };
    return previewBootstrap.playback;
  }
  return invoke<PlaybackSnapshot>('next_track');
}

export async function playQueueIndex(index: number): Promise<PlaybackSnapshot> {
  if (!isTauriRuntime) {
    const track = previewBootstrap.playback.queue[index];
    previewBootstrap = {
      ...previewBootstrap,
      playback: {
        ...previewBootstrap.playback,
        status: track ? 'playing' : 'stopped',
        currentTrack: track ?? null,
        currentQueueIndex: track ? index : null,
        positionMs: 0,
      },
    };
    return previewBootstrap.playback;
  }
  return invoke<PlaybackSnapshot>('play_queue_index', { index });
}

export async function shuffleQueue(): Promise<PlaybackSnapshot> {
  if (!isTauriRuntime) {
    const currentIndex = previewBootstrap.playback.currentQueueIndex ?? -1;
    const played = previewBootstrap.playback.queue.slice(0, currentIndex + 1);
    const unplayed = [...previewBootstrap.playback.queue.slice(currentIndex + 1)].sort(() => Math.random() - 0.5);
    previewBootstrap = {
      ...previewBootstrap,
      playback: {
        ...previewBootstrap.playback,
        queue: [...played, ...unplayed],
      },
    };
    return previewBootstrap.playback;
  }
  return invoke<PlaybackSnapshot>('shuffle_queue');
}

export async function restoreQueueOrder(): Promise<PlaybackSnapshot> {
  if (!isTauriRuntime) {
    return previewBootstrap.playback;
  }
  return invoke<PlaybackSnapshot>('restore_queue_order');
}

export async function seek(positionMs: number): Promise<PlaybackSnapshot> {
  if (!isTauriRuntime) {
    const duration = previewBootstrap.playback.currentTrack?.durationMs ?? 0;
    previewBootstrap = {
      ...previewBootstrap,
      playback: {
        ...previewBootstrap.playback,
        positionMs: Math.min(Math.max(0, positionMs), duration),
      },
    };
    return previewBootstrap.playback;
  }
  return invoke<PlaybackSnapshot>('seek', { positionMs });
}

export async function openDirectory(path: string): Promise<void> {
  if (!isTauriRuntime) {
    return;
  }
  return invoke<void>('open_directory', { path });
}

export async function showInExplorer(path: string): Promise<void> {
  if (!isTauriRuntime) {
    return;
  }
  return invoke<void>('show_in_explorer', { path });
}

export async function readTrackRawTags(
  path: string,
  fallbackRawTags?: TrackRawTags,
): Promise<TrackRawTags> {
  if (!isTauriRuntime) {
    return fallbackRawTags ?? {};
  }
  return invoke<TrackRawTags>('read_track_raw_tags', { path });
}

export async function fetchContextNotes(
  request: ContextLookupRequest,
): Promise<ContextNotesResponse> {
  if (!isTauriRuntime) {
    const cleanTitle = request.title.trim();
    const isAi = request.kind === 'composition' && request.sourceMode === 'ai';
    if (isAi && request.cacheOnly) {
      return {
        cacheKey: `ai:preview:${cleanTitle.toLowerCase()}`,
        kind: request.kind,
        found: false,
        title: cleanTitle,
        subtitle: null,
        summary: null,
        thumbnailUrl: null,
        facts: [],
        sourceLabel: 'Gemini (Preview)',
        links: [],
        fetchedAt: new Date().toISOString(),
        fromCache: false,
        isAiGenerated: true,
        modelId: previewBootstrap.settings.aiNotes?.model ?? 'gemini-2.5-flash',
      };
    }
    const aiDepth =
      request.aiDepth ?? previewBootstrap.settings.aiNotes?.detailLevel ?? 'concise';
    const aiPrompt =
      request.aiCustomPrompt !== undefined && request.aiCustomPrompt !== null
        ? request.aiCustomPrompt.trim()
        : (previewBootstrap.settings.aiNotes?.customPrompt ?? '').trim();
    const depthLabel =
      aiDepth === 'in_depth' ? 'In-Depth' : aiDepth === 'detailed' ? 'Detailed' : 'Concise';
    const aiSourceParts = ['Gemini (Preview)'];
    if (aiDepth !== 'concise') {
      aiSourceParts.push(depthLabel);
    }
    if (aiPrompt) {
      aiSourceParts.push('Custom prompt');
    }
    return {
      cacheKey: `${isAi ? `ai:${aiDepth}:` : ''}preview:${request.kind}:${cleanTitle.toLowerCase()}`,
      kind: request.kind,
      found: true,
      title: cleanTitle,
      subtitle: isAi
        ? `Preview mode (${depthLabel}) — live Gemini program notes run in the desktop app`
        : request.kind === 'composition'
          ? 'Preview mode — live Wikipedia & MusicBrainz lookup runs in the desktop/mobile app'
          : 'Preview mode biographical profile',
      summary: isAi
        ? `Form & Tonality: In the desktop app, Aria generates ${depthLabel.toLowerCase()} Gemini program notes for "${cleanTitle}" using your configured model and caches them per composition and depth in SQLite.\n\nThemes: Detailed and In-Depth modes expand thematic, harmonic, and structural analysis alongside dedicated sections below.${aiPrompt ? `\n\nHistorical Background: Active prompt guidance — "${aiPrompt}".` : ''}`
        : request.kind === 'composition'
          ? `In the desktop and mobile app, Aria resolves "${cleanTitle}" via MusicBrainz and Wikidata to fetch program context, key/form facts, and the full English Wikipedia article, cached locally in SQLite.`
          : `In the desktop and mobile app, Aria resolves "${cleanTitle}" via MusicBrainz and Wikipedia to display biographical context, dates, origin, and the full expandable Wikipedia article.`,
      sections: isAi
        ? aiDepth === 'concise'
          ? []
          : [
              {
                title: 'Structural Walkthrough',
                level: 2,
                content:
                  'Preview section — in Detailed and In-Depth modes, AI walks through the currently playing movement section by section from opening to coda.',
                subsections: [],
              },
              {
                title:
                  aiDepth === 'in_depth'
                    ? 'Harmonic Language & Tonal Architecture'
                    : 'Orchestration & Texture',
                level: 2,
                content:
                  'Preview section — explores key relationships, harmonic color, instrumentation, and contrapuntal writing in the current movement.',
                subsections: [],
              },
            ]
        : request.kind === 'composition'
          ? [
              {
                title: 'History',
                level: 2,
                content:
                  'Preview section — in the desktop and mobile app, full Wikipedia sections such as History, Instrumentation, Form, and Reception appear here in an expandable format.',
                subsections: [
                  {
                    title: 'Premiere & Reception',
                    level: 3,
                    content:
                      'Subsections from the Wikipedia article nest cleanly inside their parent section so you can explore specific movements or historical details on demand.',
                    subsections: [],
                  },
                ],
              },
              {
                title: 'Structure',
                level: 2,
                content:
                  'Each detailed section stays collapsed by default to keep the player view uncluttered while keeping the complete article one click away.',
                subsections: [],
              },
            ]
          : [
              {
                title: 'Biography',
                level: 2,
                content:
                  'Preview section — in the desktop and mobile app, complete biographical sections from Wikipedia expand here on demand.',
                subsections: [],
              },
              {
                title: 'Style & Legacy',
                level: 2,
                content:
                  'Additional sections and subsections from the full Wikipedia article are organized here while keeping the intro summary immediately readable above.',
                subsections: [],
              },
            ],
      thumbnailUrl: null,
      facts:
        request.kind === 'composition'
          ? [
              { label: 'Source', value: isAi ? 'Gemini Preview' : 'Preview Mode' },
              ...(isAi ? [{ label: 'Depth', value: depthLabel }] : []),
            ]
          : [{ label: 'Role', value: request.kind }],
      sourceLabel: isAi ? aiSourceParts.join(' • ') : 'Wikipedia + MusicBrainz (Preview)',
      links: isAi
        ? []
        : [
            {
              label: 'Wikipedia',
              url: `https://en.wikipedia.org/wiki/Special:Search?search=${encodeURIComponent(cleanTitle)}`,
            },
          ],
      fetchedAt: new Date().toISOString(),
      fromCache: false,
      isAiGenerated: isAi,
      modelId: isAi ? previewBootstrap.settings.aiNotes?.model ?? 'gemini-2.5-flash' : null,
    };
  }

  return invoke<ContextNotesResponse>('fetch_context_notes', { request });
}

export async function updateAiNotesSettings(
  update: AiNotesSettingsUpdate,
): Promise<SettingsSnapshot> {
  if (!isTauriRuntime) {
    const hasStored = update.clearApiKey
      ? false
      : Boolean(update.apiKey?.trim()) || previewBootstrap.settings.aiNotes?.hasStoredApiKey || false;
    previewBootstrap = {
      ...previewBootstrap,
      settings: {
        ...previewBootstrap.settings,
        aiNotes: {
          ...update.settings,
          hasStoredApiKey: hasStored,
        },
      },
    };
    return previewBootstrap.settings;
  }

  return invoke<SettingsSnapshot>('update_ai_notes_settings', { update });
}

export async function listAiModels(
  settings: AiNotesSettings,
  apiKey?: string | null,
): Promise<AiModelOption[]> {
  if (!isTauriRuntime) {
    if (settings.transport === 'cli') {
      if (settings.cliProvider === 'gemini') {
        return [
          { id: 'gemini-2.5-flash', displayName: 'Gemini 2.5 Flash (Recommended)' },
          { id: 'gemini-2.5-pro', displayName: 'Gemini 2.5 Pro' },
          { id: 'gemini-2.5-flash-lite', displayName: 'Gemini 2.5 Flash-Lite' },
          { id: 'gemini-3-flash', displayName: 'Gemini 3 Flash' },
          { id: 'gemini-3-pro', displayName: 'Gemini 3 Pro' },
        ];
      }
      return [
        { id: 'gemini-4-hydrogen-low', displayName: 'Gemini Hydrogen (Low) — Fast' },
        { id: 'gemini-4-hydrogen-medium', displayName: 'Gemini Hydrogen (Medium)' },
        { id: 'gemini-4-neon-medium', displayName: 'Gemini Neon (Medium)' },
        { id: 'gemini-4-neon-high', displayName: 'Gemini Neon (High)' },
        { id: 'gemini-4-carbon-medium', displayName: 'Gemini Carbon (Medium)' },
      ];
    }
    return [
      { id: 'gemini-2.5-flash', displayName: 'Gemini 2.5 Flash', description: 'Fast, cost-efficient default' },
      { id: 'gemini-2.5-flash-lite', displayName: 'Gemini 2.5 Flash-Lite', description: 'Ultra-lightweight model' },
      { id: 'gemini-2.5-pro', displayName: 'Gemini 2.5 Pro', description: 'Higher-depth reasoning' },
      { id: 'gemini-3-flash', displayName: 'Gemini 3 Flash', description: 'Next-gen Flash model' },
    ];
  }

  return invoke<AiModelOption[]>('list_ai_models', {
    settings,
    apiKey: apiKey ?? null,
  });
}

export async function testAiConnection(
  settings: AiNotesSettings,
  apiKey?: string | null,
): Promise<string> {
  if (!isTauriRuntime) {
    if (settings.transport === 'cli') {
      const target = settings.cliModel.trim() || 'CLI default';
      const cliLabel = settings.cliProvider === 'gemini' ? 'Gemini CLI' : 'Antigravity CLI';
      return `Preview mode: would test ${cliLabel} (${target}).`;
    }
    return `Preview mode: would test ${settings.model}.`;
  }

  return invoke<string>('test_ai_connection', {
    settings,
    apiKey: apiKey ?? null,
  });
}

export async function runAiLibraryTask(
  request: AiLibraryRequest,
): Promise<AiLibraryResponse> {
  if (!isTauriRuntime) {
    const sampleTracks = previewBootstrap.library.tracks.slice(
      0,
      Math.max(1, Math.min(request.targetTrackCount ?? 4, previewBootstrap.library.tracks.length)),
    );
    return {
      mode: request.mode,
      answer:
        request.mode === 'generate_playlist'
          ? `Preview mode: generated a sample classical playlist for "${request.prompt}". In the desktop app, Aria queries your live library via ${previewBootstrap.settings.aiNotes?.transport === 'cli' ? 'your configured AI CLI' : 'Gemini API'}.`
          : `Preview mode: found ${sampleTracks.length} sample tracks matching "${request.prompt}".`,
      playlistName: request.mode === 'generate_playlist' ? 'AI Classical Selection (Preview)' : null,
      playlistDescription:
        request.mode === 'generate_playlist'
          ? 'Curated preview selection from your Aria library.'
          : null,
      picks: sampleTracks.map((t) => ({
        trackId: t.id,
        reason: 'Selected in preview mode.',
      })),
      matchedAlbumIds: [],
      sourceLabel: 'Preview Mode',
      modelId: null,
      totalCatalogTracks: previewBootstrap.library.tracks.length,
      sentCatalogTracks: previewBootstrap.library.tracks.length,
      wasPrefiltered: false,
      droppedInvalidIds: 0,
    };
  }

  return invoke<AiLibraryResponse>('run_ai_library_task', { request });
}

export async function getDefaultCatalogExportDir(): Promise<string> {
  if (!isTauriRuntime) {
    return '~/.local/share/Aria/catalog-export';
  }
  return invoke<string>('get_default_catalog_export_dir');
}

export async function updateCatalogExportSettings(
  settings: CatalogExportSettings,
): Promise<SettingsSnapshot> {
  if (!isTauriRuntime) {
    previewBootstrap = {
      ...previewBootstrap,
      settings: {
        ...previewBootstrap.settings,
        catalogExport: settings,
      },
    };
    return previewBootstrap.settings;
  }
  return invoke<SettingsSnapshot>('update_catalog_export_settings', { settings });
}

export async function exportCatalogNow(
  overrideDir?: string | null,
): Promise<CatalogExportResult> {
  if (!isTauriRuntime) {
    const now = new Date().toISOString();
    const dir = overrideDir?.trim() || previewBootstrap.settings.catalogExport?.exportDir || '~/.local/share/Aria/catalog-export';
    return {
      exportDir: dir,
      generatedAt: now,
      albumCount: 1,
      trackCount: previewBootstrap.library.tracks.length,
      playlistCount: previewBootstrap.playlists.playlists.length,
      filesWritten: ['aria-catalog.md', 'aria-catalog.json', 'aria-playlists.md', 'README.txt'],
    };
  }
  return invoke<CatalogExportResult>('export_catalog_now', {
    overrideDir: overrideDir ?? null,
  });
}

export async function getAiCacheStats(): Promise<AiCacheStats> {
  if (!isTauriRuntime) {
    return { entryCount: 0 };
  }
  return invoke<AiCacheStats>('get_ai_cache_stats');
}

export async function cancelContextNotes(
  slot: 'composition' | 'artist' | 'all' = 'all',
): Promise<void> {
  if (!isTauriRuntime) {
    return;
  }
  await invoke<void>('cancel_context_notes', { slot });
}

export async function clearAiCache(): Promise<AiCacheStats> {
  if (!isTauriRuntime) {
    return { entryCount: 0 };
  }
  return invoke<AiCacheStats>('clear_ai_cache');
}

export async function exportFieldToTag(
  request: FieldExportRequest,
): Promise<LibrarySnapshot> {
  if (!isTauriRuntime) {
    const requestedPaths = new Set(request.trackPaths);
    const nextTracks = previewBootstrap.library.tracks.map((track) => {
      if (!requestedPaths.has(track.path)) {
        return track;
      }

      const values = [...(track.mappedFields[request.fieldKey] ?? [])];
      const nextRawTags = { ...track.rawTags };

      if (values.length > 0) {
        nextRawTags[request.tagName] = values;
      } else {
        delete nextRawTags[request.tagName];
      }

      return {
        ...track,
        rawTags: nextRawTags,
      };
    });

    previewBootstrap = {
      ...previewBootstrap,
      library: {
        ...previewBootstrap.library,
        tracks: nextTracks,
        tagInventory: rebuildPreviewTagInventory(nextTracks),
      },
    };

    return previewBootstrap.library;
  }

  return invoke<LibrarySnapshot>('export_field_to_tag', { request });
}

export async function editTrackTags(
  request: TrackTagEditRequest,
): Promise<LibrarySnapshot> {
  if (!isTauriRuntime) {
    const requestedPaths = new Set(request.trackPaths);
    const nextTracks = previewBootstrap.library.tracks.map((track) => {
      if (!requestedPaths.has(track.path)) {
        return track;
      }

      const nextRawTags = { ...track.rawTags };
      for (const update of request.updates) {
        if (update.values.length > 0) {
          nextRawTags[update.tagName] = [...update.values];
        } else {
          delete nextRawTags[update.tagName];
        }
      }

      return {
        ...track,
        rawTags: nextRawTags,
      };
    });

    previewBootstrap = {
      ...previewBootstrap,
      library: {
        ...previewBootstrap.library,
        tracks: nextTracks,
        tagInventory: rebuildPreviewTagInventory(nextTracks),
      },
    };

    return previewBootstrap.library;
  }

  return invoke<LibrarySnapshot>('edit_track_tags', { request });
}

export async function rescanTracks(
  trackPaths: string[],
): Promise<LibraryTracksDelta> {
  if (!isTauriRuntime) {
    const requested = new Set(trackPaths);
    return {
      tracks: previewBootstrap.library.tracks.filter((track) =>
        requested.has(track.path),
      ),
      tagInventory: previewBootstrap.library.tagInventory,
    };
  }

  return invoke<LibraryTracksDelta>('rescan_tracks', { trackPaths });
}

export async function updateTheme(
  theme: ThemePreference,
): Promise<SettingsSnapshot> {
  if (!isTauriRuntime) {
    previewBootstrap = {
      ...previewBootstrap,
      settings: {
        ...previewBootstrap.settings,
        theme,
      },
    };
    return previewBootstrap.settings;
  }
  return invoke<SettingsSnapshot>('update_theme', { theme });
}

export async function updateTrackTableSettings(
  trackTable: TrackTableSettings,
): Promise<SettingsSnapshot> {
  const normalizedTrackTable = normalizeTrackTableSettingsPayload(trackTable);

  if (!isTauriRuntime) {
    previewBootstrap = {
      ...previewBootstrap,
      settings: {
        ...previewBootstrap.settings,
        trackTable: normalizedTrackTable,
      },
    };
    return previewBootstrap.settings;
  }
  return invoke<SettingsSnapshot>('update_track_table_settings', {
    trackTable: normalizedTrackTable,
  });
}

export async function updateAlbumTrackTableSettings(
  albumTrackTable: TrackTableSettings,
): Promise<SettingsSnapshot> {
  const normalizedTrackTable =
    normalizeTrackTableSettingsPayload(albumTrackTable);

  if (!isTauriRuntime) {
    previewBootstrap = {
      ...previewBootstrap,
      settings: {
        ...previewBootstrap.settings,
        albumTrackTable: normalizedTrackTable,
      },
    };
    return previewBootstrap.settings;
  }
  return invoke<SettingsSnapshot>('update_album_track_table_settings', {
    albumTrackTable: normalizedTrackTable,
  });
}

export async function updatePlaylistTrackTableSettings(
  playlistTrackTable: TrackTableSettings,
): Promise<SettingsSnapshot> {
  const normalizedTrackTable =
    normalizeTrackTableSettingsPayload(playlistTrackTable);

  if (!isTauriRuntime) {
    previewBootstrap = {
      ...previewBootstrap,
      settings: {
        ...previewBootstrap.settings,
        playlistTrackTable: normalizedTrackTable,
      },
    };
    return previewBootstrap.settings;
  }
  return invoke<SettingsSnapshot>('update_playlist_track_table_settings', {
    playlistTrackTable: normalizedTrackTable,
  });
}

export async function reportDebugMessage(
  context: string,
  error: unknown,
): Promise<void> {
  if (!import.meta.env.DEV) {
    return;
  }

  const message = `[${context}] ${stringifyDebugError(error)}`;
  console.error(message, error);

  if (!isTauriRuntime) {
    return;
  }

  try {
    await invoke<void>('debug_log', { message });
  } catch (invokeError) {
    console.error('[debug_log]', invokeError);
  }
}

export async function listOutputDevices(): Promise<OutputDeviceSnapshot[]> {
  if (!isTauriRuntime) {
    return previewOutputDevices;
  }
  return invoke<OutputDeviceSnapshot[]>('list_output_devices');
}

export async function refreshOutputDevices(): Promise<OutputDeviceSnapshot[]> {
  if (!isTauriRuntime) {
    return previewOutputDevices;
  }
  return invoke<OutputDeviceSnapshot[]>('refresh_output_devices');
}

export async function updatePlaybackPreferences(
  playback: PlaybackPreferences,
): Promise<SettingsSnapshot> {
  const normalizedPlayback = normalizePlaybackPreferencesPayload(playback);

  if (!isTauriRuntime) {
    const previousDeviceId = previewBootstrap.playback.outputDevice.id;
    const previousPlayback = previewBootstrap.settings.playback;
    const nextOutputDevice =
      previewOutputDevices.find((device) => device.id === normalizedPlayback.outputDeviceId) ??
      previewOutputDevices[0];
    const nextDeviceVolumes: Record<string, number> = {
      ...normalizedPlayback.deviceVolumes,
      ...previousPlayback.deviceVolumes,
    };
    let nextVolume = normalizedPlayback.volume;

    if (previousDeviceId !== nextOutputDevice.id) {
      nextDeviceVolumes[previousDeviceId] = clampPlaybackVolume(previousPlayback.volume);
      if (typeof nextDeviceVolumes[nextOutputDevice.id] === 'number') {
        nextVolume = clampPlaybackVolume(nextDeviceVolumes[nextOutputDevice.id]);
      } else {
        nextVolume = clampPlaybackVolume(previousPlayback.volume);
        nextDeviceVolumes[nextOutputDevice.id] = nextVolume;
      }
    } else {
      nextDeviceVolumes[nextOutputDevice.id] = nextVolume;
    }

    previewBootstrap = {
      ...previewBootstrap,
      settings: {
        ...previewBootstrap.settings,
        playback: {
          ...normalizedPlayback,
          volume: nextVolume,
          deviceVolumes: nextDeviceVolumes,
        },
      },
      playback: {
        ...previewBootstrap.playback,
        outputDevice: nextOutputDevice,
      },
    };
    return previewBootstrap.settings;
  }
  return invoke<SettingsSnapshot>('update_playback_preferences', {
    playback: normalizedPlayback,
  });
}

export async function updateAutoSyncOnStartup(
  enabled: boolean,
): Promise<SettingsSnapshot> {
  if (!isTauriRuntime) {
    previewBootstrap = {
      ...previewBootstrap,
      settings: {
        ...previewBootstrap.settings,
        autoSyncOnStartup: enabled,
      },
    };
    return previewBootstrap.settings;
  }
  return invoke<SettingsSnapshot>('update_auto_sync_on_startup', { enabled });
}

export async function updateRemoteStorageOnly(
  enabled: boolean,
): Promise<SettingsSnapshot> {
  if (!isTauriRuntime) {
    previewBootstrap = {
      ...previewBootstrap,
      settings: {
        ...previewBootstrap.settings,
        remoteStorageOnly: enabled,
      },
    };
    return previewBootstrap.settings;
  }
  return invoke<SettingsSnapshot>('update_remote_storage_only', { enabled });
}

export async function updateTonalityAnalysisMode(
  mode: import('../types/aria').TonalityAnalysisMode,
): Promise<SettingsSnapshot> {
  if (!isTauriRuntime) {
    previewBootstrap = {
      ...previewBootstrap,
      settings: {
        ...previewBootstrap.settings,
        tonalityAnalysis: mode,
      },
    };
    return previewBootstrap.settings;
  }
  return invoke<SettingsSnapshot>('update_tonality_analysis_mode', { mode });
}

export async function getTonalitySnapshot(): Promise<import('../types/aria').TonalitySnapshot | null> {
  if (!isTauriRuntime) {
    return null;
  }
  return invoke<import('../types/aria').TonalitySnapshot | null>('get_tonality_snapshot');
}

export async function setTonalityHomeKey(
  trackId: string,
  pitchClass: number | null,
  mode: import('../types/aria').TonalityMode | null,
): Promise<import('../types/aria').TonalitySnapshot | null> {
  if (!isTauriRuntime) {
    return null;
  }
  return invoke<import('../types/aria').TonalitySnapshot | null>('set_tonality_home_key', {
    trackId,
    pitchClass,
    mode,
  });
}

export async function setTonalityBaroquePitch(
  trackId: string,
  semitones: number | null,
): Promise<import('../types/aria').TonalitySnapshot | null> {
  if (!isTauriRuntime) {
    return null;
  }
  return invoke<import('../types/aria').TonalitySnapshot | null>('set_tonality_baroque_pitch', {
    trackId,
    semitones,
  });
}

export async function setTonalityExpanded(
  expanded: boolean,
): Promise<import('../types/aria').TonalitySnapshot | null> {
  if (!isTauriRuntime) {
    return null;
  }
  return invoke<import('../types/aria').TonalitySnapshot | null>('set_tonality_expanded', {
    expanded,
  });
}

export const VISUALIZER_EVENT_NAME = 'aria://visualizer-frame';

export async function getTrackWaveform(): Promise<
  import('../types/aria').TrackWaveformSnapshot | null
> {
  if (!isTauriRuntime) {
    const current = previewBootstrap.playback.currentTrack;
    if (!current) {
      return null;
    }
    const peaks: number[] = [];
    const buckets = 160;
    for (let i = 0; i < buckets; i += 1) {
      const u = i / (buckets - 1);
      const env =
        0.16 +
        0.2 * Math.sin(u * Math.PI) +
        0.54 * Math.exp(-Math.pow((u - 0.62) / 0.14, 2)) +
        0.18 * Math.exp(-Math.pow((u - 0.27) / 0.1, 2));
      peaks.push(Math.max(12, Math.min(255, Math.round(env * 255))));
    }
    return {
      trackId: current.id,
      durationMs: current.durationMs,
      peaks,
    };
  }
  return invoke<import('../types/aria').TrackWaveformSnapshot | null>('get_track_waveform');
}

export async function setVisualizerActive(active: boolean): Promise<void> {
  if (!isTauriRuntime) {
    return;
  }
  await invoke<void>('set_visualizer_active', { active });
}

export async function listenToVisualizerFrames(
  handler: (frame: import('../types/aria').VisualizerFrame) => void,
): Promise<() => void> {
  if (!isTauriRuntime) {
    return () => {
      void handler;
    };
  }
  return listen<import('../types/aria').VisualizerFrame>(VISUALIZER_EVENT_NAME, (event) => {
    handler(event.payload);
  });
}

export async function updateAndroidAutoTitleScroll(
  enabled: boolean,
): Promise<SettingsSnapshot> {
  if (!isTauriRuntime) {
    previewBootstrap = {
      ...previewBootstrap,
      settings: {
        ...previewBootstrap.settings,
        androidAutoTitleScroll: enabled,
      },
    };
    return previewBootstrap.settings;
  }
  return invoke<SettingsSnapshot>('update_android_auto_title_scroll', { enabled });
}

export async function updateLoggingSettings(
  settings: LoggingSettings,
): Promise<SettingsSnapshot> {
  if (!isTauriRuntime) {
    previewBootstrap = {
      ...previewBootstrap,
      settings: {
        ...previewBootstrap.settings,
        logging: settings,
      },
    };
    return previewBootstrap.settings;
  }
  return invoke<SettingsSnapshot>('update_logging_settings', { settings });
}

export async function getDiagnosticLogs(
  subsystem?: string,
  minLevel?: DiagnosticLogLevel,
  limit?: number,
): Promise<DiagnosticLogEntry[]> {
  if (!isTauriRuntime) {
    return [];
  }
  return invoke<DiagnosticLogEntry[]>('get_diagnostic_logs', {
    subsystem: subsystem ?? null,
    minLevel: minLevel ?? null,
    limit: limit ?? null,
  });
}

export async function clearDiagnosticLogs(): Promise<void> {
  if (!isTauriRuntime) {
    return;
  }
  return invoke<void>('clear_diagnostic_logs');
}

export async function exportDiagnosticLogsText(): Promise<string> {
  if (!isTauriRuntime) {
    return '';
  }
  return invoke<string>('export_diagnostic_logs_text');
}

export async function getDiagnosticLogPath(): Promise<string | null> {
  if (!isTauriRuntime) {
    return null;
  }
  return invoke<string | null>('get_diagnostic_log_path');
}

export async function listenToAppEvents(
  handler: (event: AppEvent) => void,
): Promise<() => void> {
  if (!isTauriRuntime) {
    return () => {
      void handler;
    };
  }
  return listen<AppEvent>(APP_EVENT_NAME, (event) => {
    handler(event.payload);
  });
}

export async function getRemoteTargets(): Promise<RemoteTarget[]> {
  if (!isTauriRuntime) {
    return previewBootstrap.remoteTargets ?? [];
  }
  return invoke<RemoteTarget[]>('get_remote_targets');
}

export async function saveRemoteTarget(target: RemoteTarget): Promise<RemoteTarget[]> {
  if (!isTauriRuntime) {
    const existing = previewBootstrap.remoteTargets ?? [];
    const index = existing.findIndex((t) => t.id === target.id);
    const updated = index >= 0
      ? existing.map((t) => (t.id === target.id ? target : t))
      : [...existing, target];
    previewBootstrap = { ...previewBootstrap, remoteTargets: updated };
    return updated;
  }
  return invoke<RemoteTarget[]>('save_remote_target', { target });
}

export async function deleteRemoteTarget(targetId: string): Promise<RemoteTarget[]> {
  if (!isTauriRuntime) {
    const existing = previewBootstrap.remoteTargets ?? [];
    const updated = existing.filter((t) => t.id !== targetId);
    previewBootstrap = { ...previewBootstrap, remoteTargets: updated };
    return updated;
  }
  return invoke<RemoteTarget[]>('delete_remote_target', { targetId });
}

export async function clearRemoteTarget(targetId: string): Promise<StorageStatus> {
  if (!isTauriRuntime) {
    return {
      isConnected: true,
      message: 'Preview mode: cleared remote storage',
      storageUsage: {
        usedBytes: 0,
        totalBytes: 1024 * 1024 * 1024 * 15,
        freeBytes: 1024 * 1024 * 1024 * 15,
      },
    };
  }
  return invoke<StorageStatus>('clear_remote_target', { targetId });
}

export async function testRemoteTarget(targetId: string): Promise<StorageStatus> {
  if (!isTauriRuntime) {
    return {
      isConnected: true,
      message: 'Preview mode connection OK',
      storageUsage: {
        usedBytes: 1024 * 1024 * 500,
        totalBytes: 1024 * 1024 * 1024 * 15,
        freeBytes: 1024 * 1024 * 1024 * 14.5,
      },
    };
  }
  return invoke<StorageStatus>('test_remote_target', { targetId });
}

export type GoogleDriveScope = 'driveFile' | 'driveReadonly';

export async function startGdriveAuthFlow(
  clientId: string,
  clientSecret?: string,
  targetName?: string,
  rootFolderName?: string,
  storageLimitBytes?: number,
  rootFolderId?: string,
  scope?: GoogleDriveScope,
): Promise<string> {
  if (!isTauriRuntime) {
    return 'https://accounts.google.com/o/oauth2/v2/auth?mock=preview';
  }
  return invoke<string>('start_gdrive_auth_flow', {
    clientId,
    clientSecret: clientSecret || null,
    targetName: targetName || null,
    rootFolderName: rootFolderName || null,
    rootFolderId: rootFolderId?.trim() || null,
    scope: scope || null,
    storageLimitBytes: storageLimitBytes ?? null,
  });
}

export async function completeGdriveAuthFlow(
  targetName: string,
  rootFolderName?: string,
  storageLimitBytes?: number,
  rootFolderId?: string,
  scope?: GoogleDriveScope,
): Promise<RemoteTarget> {
  if (!isTauriRuntime) {
    const mockTarget: RemoteTarget = {
      id: `gdrive-${Date.now()}`,
      name: targetName,
      backendType: 'google_drive',
      storageLimitBytes: storageLimitBytes ?? null,
      isEnabled: true,
      configJson: JSON.stringify({
        clientId: 'preview',
        rootFolderName: rootFolderName?.trim() || 'Aria',
        ...(rootFolderId?.trim() ? { rootFolderId: rootFolderId.trim() } : {}),
        scope: scope ?? 'driveFile',
      }),
    };
    previewBootstrap = {
      ...previewBootstrap,
      remoteTargets: [...(previewBootstrap.remoteTargets ?? []), mockTarget],
    };
    return mockTarget;
  }
  return invoke<RemoteTarget>('complete_gdrive_auth_flow', {
    targetName,
    rootFolderName: rootFolderName?.trim() || 'Aria',
    rootFolderId: rootFolderId?.trim() || null,
    scope: scope || null,
    storageLimitBytes: storageLimitBytes ?? null,
  });
}

export async function uploadAlbumToTarget(
  albumTitle: string,
  targetId: string,
  albumId?: string,
): Promise<void> {
  if (!isTauriRuntime) {
    return;
  }
  return invoke<void>('upload_album_to_target', {
    albumTitle,
    targetId,
    albumId: albumId ?? null,
  });
}

export async function uploadPlaylistToTarget(
  playlistId: string,
  targetId: string,
  uploadFullAlbums: boolean,
): Promise<void> {
  if (!isTauriRuntime) {
    return;
  }
  return invoke<void>('upload_playlist_to_target', {
    playlistId,
    targetId,
    uploadFullAlbums,
  });
}

export async function deleteAlbumFromTarget(
  albumId: string,
  targetId: string,
): Promise<void> {
  if (!isTauriRuntime) {
    return;
  }
  return invoke<void>('delete_album_from_target', { albumId, targetId });
}

export async function deletePlaylistFromTarget(
  playlistId: string,
  targetId: string,
): Promise<void> {
  if (!isTauriRuntime) {
    return;
  }
  return invoke<void>('delete_playlist_from_target', { playlistId, targetId });
}

export async function getRemoteSyncedItems(
  targetId: string,
): Promise<RemoteSyncedItem[]> {
  if (!isTauriRuntime) {
    return [];
  }
  return invoke<RemoteSyncedItem[]>('get_remote_synced_items', { targetId });
}

export async function getRemoteCacheStatus(): Promise<RemoteCacheStatus> {
  if (!isTauriRuntime) {
    return {
      cacheDir: 'C:\\Users\\preview\\AppData\\Local\\Aria\\remote_cache',
      totalCachedTracks: 0,
      totalCachedBytes: 0,
      windowSize: 3,
    };
  }
  return invoke<RemoteCacheStatus>('get_remote_cache_status');
}

export async function clearRemoteCache(): Promise<void> {
  if (!isTauriRuntime) {
    return;
  }
  return invoke<void>('clear_remote_cache');
}

export async function syncRemoteTarget(targetId: string): Promise<RemoteSyncCompletedEvent> {
  if (!isTauriRuntime) {
    return {
      targetId,
      targetName: 'Preview Target',
      newAlbumsCount: 0,
      newTracksCount: 0,
      success: true,
      errorMessage: null,
    };
  }
  return invoke<RemoteSyncCompletedEvent>('sync_remote_target', { targetId });
}

export async function syncAllRemoteTargets(): Promise<RemoteSyncCompletedEvent[]> {
  if (!isTauriRuntime) {
    return [];
  }
  return invoke<RemoteSyncCompletedEvent[]>('sync_all_remote_targets');
}

declare global {
  interface Window {
    AriaAndroid?: {
      openUrl: (url: string) => boolean;
      copyText: (text: string) => boolean;
      hasUsbAudioDevice?: () => boolean;
      hasBluetoothAudioDevice?: () => boolean;
      getBluetoothAudioInfo?: () => string;
      optimizeBluetoothAudio?: () => string;
    };
  }
}

export async function openUrl(url: string): Promise<void> {
  if (typeof window !== 'undefined' && window.AriaAndroid?.openUrl) {
    try {
      if (window.AriaAndroid.openUrl(url)) {
        return;
      }
    } catch (err) {
      console.warn('AriaAndroid.openUrl failed, trying fallback:', err);
    }
  }

  if (!isTauriRuntime) {
    window.open(url, '_blank');
    return;
  }
  return invoke<void>('open_url', { url });
}

export async function copyToClipboard(text: string): Promise<void> {
  if (typeof window !== 'undefined' && window.AriaAndroid?.copyText) {
    try {
      if (window.AriaAndroid.copyText(text)) {
        return;
      }
    } catch (err) {
      console.warn('AriaAndroid.copyText failed, trying fallback:', err);
    }
  }

  if (navigator?.clipboard?.writeText) {
    try {
      await navigator.clipboard.writeText(text);
      return;
    } catch {
      // fallback
    }
  }

  const textarea = document.createElement('textarea');
  textarea.value = text;
  textarea.setAttribute('readonly', 'true');
  textarea.style.position = 'absolute';
  textarea.style.left = '-9999px';
  document.body.appendChild(textarea);
  textarea.select();
  document.execCommand('copy');
  document.body.removeChild(textarea);
}

function stringifyDebugError(error: unknown): string {
  if (error instanceof Error) {
    return error.stack ?? error.message;
  }

  if (typeof error === 'string') {
    return error;
  }

  try {
    return JSON.stringify(error);
  } catch {
    return String(error);
  }
}

function normalizeTrackTableSettingsPayload(
  trackTable: TrackTableSettings,
): TrackTableSettings {
  return {
    ...trackTable,
    visibleColumns: [...trackTable.visibleColumns],
    columnWidths: Object.fromEntries(
      Object.entries(trackTable.columnWidths).map(([key, value]) => [
        key,
        Math.max(0, Math.round(value)),
      ]),
    ),
    secondarySort: trackTable.secondarySort.map((criterion) => ({ ...criterion })),
  };
}

function normalizePlaybackPreferencesPayload(
  playback: PlaybackPreferences,
): PlaybackPreferences {
  const normalizedDeviceVolumes: Record<string, number> = {};
  for (const [deviceId, volume] of Object.entries(playback.deviceVolumes ?? {})) {
    const trimmed = deviceId.trim();
    if (trimmed) {
      normalizedDeviceVolumes[trimmed] = clampPlaybackVolume(volume);
    }
  }

  return {
    ...playback,
    volume: clampPlaybackVolume(playback.volume),
    deviceVolumes: normalizedDeviceVolumes,
  };
}

function clampPlaybackVolume(volume: number): number {
  if (!Number.isFinite(volume)) {
    return 1;
  }

  return Math.min(Math.max(volume, 0), 1);
}

function rebuildPreviewTagInventory(tracks: LibrarySnapshot['tracks']) {
  const inventory = new Map<string, { occurrences: number; exampleValues: string[] }>();

  for (const track of tracks) {
    for (const [tag, values] of Object.entries(track.rawTags)) {
      const existing = inventory.get(tag) ?? {
        occurrences: 0,
        exampleValues: [],
      };
      existing.occurrences += 1;

      for (const value of values) {
        if (existing.exampleValues.length >= 3) {
          break;
        }
        if (!existing.exampleValues.includes(value)) {
          existing.exampleValues.push(value);
        }
      }

      inventory.set(tag, existing);
    }
  }

  return Array.from(inventory.entries())
    .map(([tag, entry]) => ({
      tag,
      occurrences: entry.occurrences,
      exampleValues: entry.exampleValues,
    }))
    .sort(
      (left, right) =>
        right.occurrences - left.occurrences || left.tag.localeCompare(right.tag),
    );
}
