export type ThemePreference = 'system' | 'light' | 'dark';
export type TrackSortDirection = 'asc' | 'desc';
export type TrackSortCriterion = {
  key: string;
  direction: TrackSortDirection;
};

export type TrackTableSettings = {
  visibleColumns: string[];
  columnWidths: Record<string, number>;
  sortKey: string;
  sortDirection: TrackSortDirection;
  secondarySort: TrackSortCriterion[];
};

export type PlaybackPreferences = {
  outputDeviceId: string | null;
  exclusiveMode: boolean;
  volume: number;
  deviceVolumes: Record<string, number>;
};

export type LibraryRootMode = 'localScan' | 'portableIndex';

export type LibraryRoot = {
  path: string;
  label: string;
  mode: LibraryRootMode;
  exportIndex: boolean;
  indexUpdatedAt: string | null;
};

export type LibraryRootUpdate = {
  path: string;
  mode?: LibraryRootMode;
  exportIndex?: boolean;
};

export type PortableIndexProbe = {
  found: boolean;
  version: number | null;
  generatedAt: string | null;
  trackCount: number;
  indexFile: string | null;
};

export type LibrarySnapshot = {
  roots: LibraryRoot[];
  isScanning: boolean;
  indexedFiles: number;
  lastScanAt: string | null;
  fieldMappings: LibraryFieldMapping[];
  catalogRules: CatalogRule[];
  tagInventory: TagInventoryEntry[];
  tracks: ScannedTrack[];
};

export type Playlist = {
  id: string;
  name: string;
  collageSeed: number;
  trackIds: string[];
  createdAt: string | null;
};

export type PlaylistSnapshot = {
  playlists: Playlist[];
};

export type PreviewTrack = {
  title: string;
  path: string;
  trackId: string | null;
};

export type PlaylistImportPreview = {
  filePath: string;
  name: string;
  codepage: number;
  systemDefaultCodepage: number;
  tracks: PreviewTrack[];
};

export type FolderImportResult = {
  snapshot: LibrarySnapshot;
  folderPath: string;
  importedTracks: number;
  updatedTracks: number;
  unchangedTracks: number;
  removedTracks: number;
  failedFiles: number;
};

export type ScanProgress = {
  phase: string;
  processedFiles: number;
  discoveredFiles: number;
  failedFiles: number;
};

export type LibraryFieldMapping = {
  format: string;
  key: string;
  label: string;
  tagPriorities: string[];
};

export type FieldExportRequest = {
  trackPaths: string[];
  fieldKey: string;
  tagName: string;
};

export type TrackTagEditUpdate = {
  tagName: string;
  values: string[];
};

export type TrackTagEditRequest = {
  trackPaths: string[];
  updates: TrackTagEditUpdate[];
};

export type CatalogRule = {
  label: string;
  composers: string[];
  enabled: boolean;
};

export type TagInventoryEntry = {
  tag: string;
  occurrences: number;
  exampleValues: string[];
};

export type AudioPropertiesSnapshot = {
  format: string;
  durationMs: number;
  sampleRate: number | null;
  bitDepth: number | null;
  channels: number | null;
};

export type ScannedTrack = {
  id: string;
  path: string;
  fileName: string;
  albumArtPath: string | null;
  fileSizeBytes?: number | null;
  modifiedUnixSecs?: number | null;
  audio: AudioPropertiesSnapshot;
  rawTags: Record<string, string[]>;
  mappedFields: Record<string, string[]>;
};

export type LibraryTracksDelta = {
  tracks: ScannedTrack[];
  tagInventory: TagInventoryEntry[];
};

export type TrackRawTags = Record<string, string[]>;

export type ContextEntityKind =
  | 'composition'
  | 'composer'
  | 'conductor'
  | 'ensemble'
  | 'soloist'
  | 'artist';

export type ContextSourceMode = 'auto' | 'wiki' | 'ai';

export type ContextLookupRequest = {
  kind: ContextEntityKind;
  title: string;
  composer?: string | null;
  catalog?: string | null;
  movement?: string | null;
  album?: string | null;
  musicbrainzId?: string | null;
  forceRefresh?: boolean;
  sourceMode?: ContextSourceMode;
  cacheOnly?: boolean;
  aiDepth?: AiAnalysisDepth | null;
  aiCustomPrompt?: string | null;
};

export type ContextFact = {
  label: string;
  value: string;
};

export type ContextExternalLink = {
  label: string;
  url: string;
};

export type ContextArticleSection = {
  title: string;
  level: number;
  content: string;
  subsections: ContextArticleSection[];
};

export type ContextNotesResponse = {
  cacheKey: string;
  kind: ContextEntityKind;
  found: boolean;
  title: string;
  subtitle?: string | null;
  summary?: string | null;
  sections?: ContextArticleSection[];
  thumbnailUrl?: string | null;
  facts: ContextFact[];
  sourceLabel: string;
  links: ContextExternalLink[];
  fetchedAt: string;
  fromCache: boolean;
  isAiGenerated?: boolean;
  modelId?: string | null;
  cacheVersion?: number;
};

export type AiNotesProvider = 'gemini';
export type AiNotesTransport = 'api' | 'cli';
export type AiCliProvider = 'antigravity' | 'gemini';
export type AiNotesMode = 'off' | 'fallback' | 'prefer_ai';
export type AiNotesTrigger = 'on_demand' | 'auto';
export type AiAnalysisDepth = 'concise' | 'detailed' | 'in_depth';

export type AiNotesSettings = {
  mode: AiNotesMode;
  trigger: AiNotesTrigger;
  transport: AiNotesTransport;
  provider: AiNotesProvider;
  model: string;
  apiBaseUrl: string;
  cliProvider: AiCliProvider;
  cliBinaryPath: string;
  cliModel: string;
  detailLevel: AiAnalysisDepth;
  maxOutputTokens: number;
  temperature: number;
  disableThinking: boolean;
  customPrompt: string;
  hasStoredApiKey: boolean;
  hasEnvApiKey: boolean;
  envVarName?: string | null;
  cliSupported: boolean;
  cliAvailable: boolean;
  cliResolvedPath?: string | null;
};

export type AiNotesSettingsUpdate = {
  settings: AiNotesSettings;
  apiKey?: string | null;
  clearApiKey?: boolean;
};

export type AiModelOption = {
  id: string;
  displayName: string;
  description?: string | null;
};

export type AiCacheStats = {
  entryCount: number;
};

export type CatalogExportSettings = {
  enabled: boolean;
  exportDir: string;
  autoExport: boolean;
  includeMarkdown: boolean;
  includeJson: boolean;
  includePlaylists: boolean;
  lastExportedAt?: string | null;
  lastExportAlbumCount: number;
  lastExportTrackCount: number;
  lastExportPlaylistCount: number;
};

export type CatalogExportResult = {
  exportDir: string;
  generatedAt: string;
  albumCount: number;
  trackCount: number;
  playlistCount: number;
  filesWritten: string[];
};

export type AiLibraryTaskMode = 'generate_playlist' | 'query';

export type AiLibraryRequest = {
  mode: AiLibraryTaskMode;
  prompt: string;
  targetTrackCount?: number | null;
  maxDurationMinutes?: number | null;
  includeRemoteTracks: boolean;
};

export type AiLibraryTrackPick = {
  trackId: string;
  reason?: string | null;
};

export type AiLibraryResponse = {
  mode: AiLibraryTaskMode;
  answer: string;
  playlistName?: string | null;
  playlistDescription?: string | null;
  picks: AiLibraryTrackPick[];
  matchedAlbumIds: string[];
  sourceLabel: string;
  modelId?: string | null;
  totalCatalogTracks: number;
  sentCatalogTracks: number;
  wasPrefiltered: boolean;
  droppedInvalidIds: number;
};

export type QueueItem = {
  id: string;
  title: string;
  subtitle: string;
  durationMs: number;
};

export type PlayTrackRequest = {
  path: string;
  queueItem: QueueItem;
};

export type OutputDeviceSnapshot = {
  id: string;
  name: string;
  backend: string;
  exclusiveCapable: boolean;
  isDefault: boolean;
  isUsb?: boolean;
  isBluetooth?: boolean;
};

export type PlaybackStatus = 'stopped' | 'paused' | 'playing' | 'buffering';

export type PlaybackSnapshot = {
  status: PlaybackStatus;
  currentTrack: QueueItem | null;
  queue: QueueItem[];
  currentQueueIndex: number | null;
  queueDepth: number;
  positionMs: number;
  outputDevice: OutputDeviceSnapshot;
};

export type TonalityAnalysisMode = 'none' | 'simple' | 'neural_tcn' | 'neural_cqt' | 'detailed';
export type TonalityEffectiveTier =
  | 'none'
  | 'simple'
  | 'neural_tcn'
  | 'neural_cqt'
  | 'detailed_stub'
  | 'detailed';
export type TonalityAnalysisStatus = 'idle' | 'analyzing' | 'ready' | 'error';
export type TonalityMode = 'major' | 'minor';
export type TonalityCategory =
  | 'home'
  | 'dominant'
  | 'subdominant'
  | 'mediant'
  | 'distant'
  | 'ambiguous';

export type TonalityKey = {
  pitchClass: number;
  mode: TonalityMode;
  circleIndex: number;
  label: string;
  shortLabel: string;
};

export type TonalitySegment = {
  startMs: number;
  endMs: number;
  key?: TonalityKey | null;
  romanNumeral: string;
  relationLabel: string;
  category: TonalityCategory;
  confidence: number;
  measure?: string | null;
  section?: string | null;
  chord?: string | null;
};

export type TonalityChordEvent = {
  startMs: number;
  endMs: number;
  measure: string;
  chord: string;
  keyLabel?: string | null;
};

export type TonalitySnapshot = {
  trackId: string;
  requestedMode: TonalityAnalysisMode;
  effectiveTier: TonalityEffectiveTier;
  status: TonalityAnalysisStatus;
  analyzedMs: number;
  durationMs: number;
  homeKey?: TonalityKey | null;
  homeKeySource?: string | null;
  eraProfile?: string | null;
  tuningCents: number;
  tuningHz: number;
  tuningLabel?: string | null;
  isBaroqueRepertoire?: boolean;
  baroquePitchSemitones?: number;
  scoreSource?: string | null;
  segments: TonalitySegment[];
  chordEvents?: TonalityChordEvent[];
  stubNotice?: string | null;
  error?: string | null;
};

export type SettingsSnapshot = {
  theme: ThemePreference;
  accentColor: string;
  trackTable: TrackTableSettings;
  albumTrackTable: TrackTableSettings;
  playlistTrackTable: TrackTableSettings;
  playback: PlaybackPreferences;
  autoSyncOnStartup?: boolean;
  remoteStorageOnly?: boolean;
  androidAutoTitleScroll?: boolean;
  logging?: LoggingSettings;
  aiNotes?: AiNotesSettings;
  catalogExport?: CatalogExportSettings;
  tonalityAnalysis?: TonalityAnalysisMode;
};

export type DiagnosticLogLevel = 'trace' | 'debug' | 'info' | 'warn' | 'error' | 'off';

export type DiagnosticSubsystem = 'download' | 'playback' | 'storage' | 'general';

export type DiagnosticLogEntry = {
  id: number;
  timestampMs: number;
  level: DiagnosticLogLevel;
  subsystem: DiagnosticSubsystem;
  message: string;
  details?: string | null;
};

export type LoggingSettings = {
  enabled: boolean;
  minLevel: DiagnosticLogLevel;
  logToFile: boolean;
  logDownloading: boolean;
  logPlayback: boolean;
  maxEntries: number;
};

export type RemoteBackendType = 'google_drive' | 'filesystem' | 'web_dav' | 'smb';

export type RemoteTarget = {
  id: string;
  name: string;
  backendType: RemoteBackendType;
  storageLimitBytes: number | null;
  isEnabled: boolean;
  configJson: string;
};

export type StorageUsage = {
  usedBytes: number;
  totalBytes: number | null;
  freeBytes: number | null;
};

export type StorageStatus = {
  isConnected: boolean;
  message: string | null;
  storageUsage: StorageUsage | null;
};

export type RemoteSyncedItem = {
  itemId: string;
  remoteTargetId: string;
  itemType: string;
  remotePath: string;
  remoteFileId: string | null;
  sizeBytes: number;
  checksum: string | null;
  syncStatus: string;
  lastSyncedAt: string;
};

export type UploadProgressEvent = {
  targetId: string;
  albumId: string;
  albumTitle: string;
  currentFile: string;
  currentFileBytes: number;
  currentFileTotalBytes: number;
  totalFiles: number;
  completedFiles: number;
  totalBytes: number;
  completedBytes: number;
  status: string;
};

export type UploadFailedItem = {
  itemId?: string | null;
  title: string;
  path: string;
  error: string;
};

export type UploadCompletedEvent = {
  targetId: string;
  albumId: string;
  albumTitle: string;
  success: boolean;
  errorMessage: string | null;
  failedItems?: UploadFailedItem[];
  newTracksCount?: number;
  alreadySyncedTracksCount?: number;
  metadataUpdated?: boolean;
};

export type RemoteCacheStatus = {
  cacheDir: string;
  totalCachedTracks: number;
  totalCachedBytes: number;
  windowSize: number;
};

export type CachePrefetchEvent = {
  trackId: string;
  title: string;
  bytesDownloaded: number;
  totalBytes: number;
  isCompleted: boolean;
  errorMessage: string | null;
};

export type GoogleAuthCompletedEvent = {
  success: boolean;
  errorMessage: string | null;
};

export type RemoteSyncProgressEvent = {
  targetId: string;
  targetName: string;
  currentAlbum: string;
  completedAlbums: number;
  totalAlbums: number;
  status: string;
};

export type RemoteSyncCompletedEvent = {
  targetId: string;
  targetName: string;
  newAlbumsCount: number;
  newTracksCount: number;
  newPlaylistsCount?: number;
  success: boolean;
  errorMessage: string | null;
};

export type RemoteEvent =
  | {
      kind: 'targets_changed';
      payload: RemoteTarget[];
    }
  | {
      kind: 'upload_progress';
      payload: UploadProgressEvent;
    }
  | {
      kind: 'upload_completed';
      payload: UploadCompletedEvent;
    }
  | {
      kind: 'cache_prefetch_progress';
      payload: CachePrefetchEvent;
    }
  | {
      kind: 'google_auth_completed';
      payload: GoogleAuthCompletedEvent;
    }
  | {
      kind: 'sync_progress';
      payload: RemoteSyncProgressEvent;
    }
  | {
      kind: 'sync_completed';
      payload: RemoteSyncCompletedEvent;
    };

export type AppBootstrap = {
  library: LibrarySnapshot;
  playback: PlaybackSnapshot;
  playlists: PlaylistSnapshot;
  settings: SettingsSnapshot;
  remoteTargets?: RemoteTarget[];
};

export type LibraryEvent =
  | {
      kind: 'snapshot_changed';
      payload: LibrarySnapshot;
    }
  | {
      kind: 'tracks_updated';
      payload: LibraryTracksDelta;
    }
  | {
      kind: 'scan_progress';
      payload: ScanProgress;
    };

export type VisualizerMode = 'spectrum' | 'spectrogram' | 'soundstage' | 'halo';

export type VisualizerFrame = {
  bins: number[];
  chromaFifths: number[];
  soundstagePoints: number[];
  rmsDb: number;
  peakDb: number;
  leftRmsDb: number;
  rightRmsDb: number;
  phaseCorrelation: number;
  stereoWidth: number;
  sampleRate: number;
  sequence: number;
  active: boolean;
};

export type TrackWaveformSnapshot = {
  trackId: string;
  durationMs: number;
  peaks: number[];
};

export type PlaybackEvent =
  | {
      kind: 'snapshot_changed';
      payload: PlaybackSnapshot;
    }
  | {
      kind: 'position_changed';
      payload: { positionMs: number };
    }
  | {
      kind: 'output_devices_changed';
      payload: OutputDeviceSnapshot[];
    }
  | {
      kind: 'tonality_changed';
      payload: TonalitySnapshot;
    }
  | {
      kind: 'waveform_changed';
      payload: TrackWaveformSnapshot;
    };

export type PlaylistEvent = {
  kind: 'snapshot_changed';
  payload: PlaylistSnapshot;
};

export type AppEvent =
  | {
      topic: 'library';
      payload: LibraryEvent;
    }
  | {
      topic: 'playback';
      payload: PlaybackEvent;
    }
  | {
      topic: 'playlists';
      payload: PlaylistEvent;
    }
  | {
      topic: 'remote';
      payload: RemoteEvent;
    }
  | {
      topic: 'settings';
      payload: SettingsSnapshot;
    };
