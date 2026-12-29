import { memo, useEffect, useMemo, useRef, useState } from 'react';
import { RefreshIcon } from '../../components/RefreshIcon';
import { SectionCard } from '../../components/SectionCard';
import { TrackRawTagsDialog } from '../../components/TrackRawTagsDialog';
import {
  TonalityAnalysisCard,
  findActiveTonalitySegment,
  tonalityCategoryClass,
} from './TonalityAnalysisCard';
import { WikipediaArticleSections } from './WikipediaArticleSections';
import {
  AI_DEPTH_OPTIONS,
  AI_MAX_CUSTOM_PROMPT_CHARS,
  AI_PROMPT_PRESETS,
  getAiDepthOption,
  togglePromptPreset,
} from '../../lib/aiAnalysis';
import { cancelContextNotes, fetchContextNotes, openUrl, readTrackRawTags } from '../../lib/aria';
import { toLocalImageSrc } from '../../lib/runtime';
import type {
  AiAnalysisDepth,
  AiNotesSettings,
  ContextEntityKind,
  ContextNotesResponse,
  LibraryFieldMapping,
  PlaybackSnapshot,
  ScannedTrack,
  TonalityAnalysisMode,
  TonalitySnapshot,
  TrackRawTags,
} from '../../types/aria';
import {
  albumIdForTrack,
  albumTitleForTrack,
  firstField,
  joinField,
  trackTitleForTrack,
} from '../library/view-models';
import {
  AlbumIcon,
  ArrowLeftIcon,
  EmptyArtPlaceholder,
} from '../../components/Icons';

type PlayerPaneProps = {
  playback: PlaybackSnapshot;
  currentTrack: ScannedTrack | null;
  mappings: LibraryFieldMapping[];
  aiNotesSettings?: AiNotesSettings;
  tonalityMode?: TonalityAnalysisMode;
  tonality?: TonalitySnapshot | null;
  tonalityExpandNonce?: number;
  isMobile?: boolean;
  onClose: () => void;
  onOpenAlbum?: (albumId: string) => void;
  onPlay?: () => void;
  onStop?: () => void;
  onPrevious?: () => void;
  onNext?: () => void;
  onSeek?: (positionMs: number) => void;
};

function PlayerPaneImpl({
  playback,
  currentTrack,
  mappings: _mappings,
  aiNotesSettings,
  tonalityMode = 'simple',
  tonality = null,
  tonalityExpandNonce = 0,
  isMobile: isMobileProp,
  onClose,
  onOpenAlbum,
  onSeek,
}: PlayerPaneProps) {
  const isMobile =
    isMobileProp ??
    (typeof window !== 'undefined' &&
      (Boolean((window as any).AriaAndroid) ||
        /Android|iPhone|iPad|iPod|Mobile/i.test(navigator.userAgent)));

  const [isBackgroundCollapsed, setIsBackgroundCollapsed] = useState(true);
  const [isTonalityCollapsed, setIsTonalityCollapsed] = useState(true);
  const lastExpandNonceRef = useRef(tonalityExpandNonce);

  useEffect(() => {
    if (tonalityExpandNonce > lastExpandNonceRef.current) {
      lastExpandNonceRef.current = tonalityExpandNonce;
      setIsTonalityCollapsed(false);
    }
  }, [tonalityExpandNonce]);

  const [rawTags, setRawTags] = useState<TrackRawTags | null>(null);
  const [rawTagsError, setRawTagsError] = useState<string | null>(null);
  const [isRawTagsOpen, setIsRawTagsOpen] = useState(false);
  const [isLoadingTags, setIsLoadingTags] = useState(false);
  const rawTagsRequestIdRef = useRef(0);

  const [compositionNotes, setCompositionNotes] = useState<ContextNotesResponse | null>(null);
  const [compositionLoading, setCompositionLoading] = useState(false);
  const [compositionError, setCompositionError] = useState<string | null>(null);
  const [compositionSource, setCompositionSource] = useState<'wiki' | 'ai'>('wiki');
  const [aiAutoPending, setAiAutoPending] = useState(false);
  const [isAiControlsOpen, setIsAiControlsOpen] = useState(false);
  const [selectedAiDepth, setSelectedAiDepth] = useState<AiAnalysisDepth>(
    aiNotesSettings?.detailLevel ?? 'concise',
  );
  const [customPromptDraft, setCustomPromptDraft] = useState<string>(
    aiNotesSettings?.customPrompt ?? '',
  );
  const [hasCustomPromptOverride, setHasCustomPromptOverride] = useState(false);
  const [loadingAiDepth, setLoadingAiDepth] = useState<AiAnalysisDepth>(
    aiNotesSettings?.detailLevel ?? 'concise',
  );
  const compositionRequestIdRef = useRef(0);
  const aiAutoTimerRef = useRef<number | null>(null);
  const lastCompositionWorkKeyRef = useRef<string>('');
  const compositionSourceRef = useRef<'wiki' | 'ai'>('wiki');
  compositionSourceRef.current = compositionSource;

  const [selectedArtistKey, setSelectedArtistKey] = useState<string>('');
  const [artistNotes, setArtistNotes] = useState<ContextNotesResponse | null>(null);
  const [artistLoading, setArtistLoading] = useState(false);
  const [artistError, setArtistError] = useState<string | null>(null);
  const [artistThumbFailed, setArtistThumbFailed] = useState(false);
  const artistRequestIdRef = useRef(0);

  const art = toLocalImageSrc(currentTrack?.albumArtPath ?? null);

  const work = currentTrack ? joinField(currentTrack, 'work') : '';
  const movement = currentTrack ? joinField(currentTrack, 'movement') : '';
  const titleValues = currentTrack
    ? (currentTrack.mappedFields['title'] ?? [])
        .map((value) => value.trim())
        .filter(Boolean)
    : [];
  const title = currentTrack
    ? trackTitleForTrack(currentTrack)
    : playback.currentTrack?.title ?? 'No Track Loaded';
  const composer = currentTrack ? joinField(currentTrack, 'composer') : '';
  const conductor = currentTrack ? joinField(currentTrack, 'conductor') : '';
  const rawEnsemble = currentTrack ? joinField(currentTrack, 'ensemble') : '';
  const soloist = currentTrack ? joinField(currentTrack, 'soloist') : '';
  const rawArtist = currentTrack
    ? joinField(currentTrack, 'artist') ||
      (currentTrack.rawTags ? (currentTrack.rawTags['ARTIST'] ?? currentTrack.rawTags['ALBUMARTIST'] ?? []).join(' / ') : '')
    : '';

  const soloistNames = soloist
    ? soloist.split(' / ').map((s) => s.trim().toLowerCase()).filter(Boolean)
    : [];
  const conductorNames = conductor
    ? conductor.split(' / ').map((s) => s.trim().toLowerCase()).filter(Boolean)
    : [];
  const composerNames = composer
    ? composer.split(' / ').map((s) => s.trim().toLowerCase()).filter(Boolean)
    : [];

  const ensemble = rawEnsemble
    ? rawEnsemble
        .split(' / ')
        .map((s) => s.trim())
        .filter((part) => {
          const lower = part.toLowerCase();
          return (
            !soloistNames.includes(lower) &&
            !conductorNames.includes(lower) &&
            !composerNames.includes(lower)
          );
        })
        .join(' / ')
    : '';

  const ensembleNames = ensemble
    ? ensemble.split(' / ').map((s) => s.trim().toLowerCase()).filter(Boolean)
    : [];

  const artist = rawArtist
    ? rawArtist
        .split(' / ')
        .map((s) => s.trim())
        .filter((part) => {
          const lower = part.toLowerCase();
          return (
            !soloistNames.includes(lower) &&
            !conductorNames.includes(lower) &&
            !composerNames.includes(lower) &&
            !ensembleNames.includes(lower)
          );
        })
        .join(' / ')
    : '';

  const showArtist = Boolean(artist);

  const albumTitle = currentTrack ? albumTitleForTrack(currentTrack) : '';
  const albumId = currentTrack ? albumIdForTrack(currentTrack) : null;
  const year = currentTrack ? firstField(currentTrack, 'year') || firstField(currentTrack, 'date') : '';
  const catalog = currentTrack ? firstField(currentTrack, 'catalog') || firstField(currentTrack, 'opus') : '';
  const genre = currentTrack ? joinField(currentTrack, 'genre') : '';
  const rawTrack = currentTrack ? firstField(currentTrack, 'track_number') : '';
  const rawDisk = currentTrack
    ? firstField(currentTrack, 'disk_number') || firstField(currentTrack, 'disc_number')
    : '';

  let trackDiskDisplay = '';
  if (rawTrack || rawDisk) {
    const cleanNumber = (val: string) => {
      const part = val.split('/')[0].trim();
      const parsed = parseInt(part, 10);
      return isNaN(parsed) ? part : String(parsed);
    };
    const trackNum = rawTrack ? cleanNumber(rawTrack) : '1';
    const diskNum = rawDisk ? cleanNumber(rawDisk) : '1';
    trackDiskDisplay = `${trackNum}/${diskNum}`;
  }

  const audio = currentTrack?.audio;
  const audioParts: string[] = [];
  if (audio) {
    let spec = audio.format.toUpperCase();
    if (audio.bitDepth && audio.sampleRate) {
      spec += ` ${audio.bitDepth}-bit / ${(audio.sampleRate / 1000).toFixed(1)} kHz`;
    } else if (audio.sampleRate) {
      spec += ` ${(audio.sampleRate / 1000).toFixed(1)} kHz`;
    } else if (audio.bitDepth) {
      spec += ` ${audio.bitDepth}-bit`;
    }
    audioParts.push(spec);
    if (audio.channels) {
      audioParts.push(audio.channels === 1 ? 'Mono' : audio.channels === 2 ? 'Stereo' : `${audio.channels} ch`);
    }
  }
  const audioSummary = audioParts.join(' • ');

  const deviceName = playback.outputDevice?.name;
  const deviceBackend = playback.outputDevice?.backend;
  const deviceSummary = deviceName
    ? `${deviceName}${deviceBackend ? ` (${deviceBackend})` : ''}`
    : null;

  const playbackSummary = [audioSummary, deviceSummary].filter(Boolean).join(' — ') || null;

  const primaryTitle = titleValues[0] ?? '';
  const secondaryTitle = titleValues.slice(1).join(' / ');
  const compositionQueryTitle =
    work || (currentTrack ? primaryTitle || title : playback.currentTrack?.title ?? '');
  const compositionMovement = movement || secondaryTitle || title || null;
  const musicbrainzWorkId =
    currentTrack?.rawTags?.['MUSICBRAINZ_WORKID']?.[0] ??
    currentTrack?.rawTags?.['MUSICBRAINZ WORK ID']?.[0] ??
    null;
  const musicbrainzArtistId =
    currentTrack?.rawTags?.['MUSICBRAINZ_ARTISTID']?.[0] ??
    currentTrack?.rawTags?.['MUSICBRAINZ ARTIST ID']?.[0] ??
    null;

  const artistEntities = useMemo(() => {
    const entries: Array<{
      key: string;
      name: string;
      kind: ContextEntityKind;
      roleLabel: string;
      musicbrainzId?: string | null;
    }> = [];
    const seen = new Set<string>();

    const addGroup = (
      raw: string,
      kind: ContextEntityKind,
      roleLabel: string,
      mbid?: string | null,
    ) => {
      if (!raw) return;
      const parts = raw
        .split(' / ')
        .map((s) => s.trim())
        .filter(Boolean);
      parts.forEach((name, idx) => {
        const lower = name.toLowerCase();
        if (seen.has(lower)) return;
        seen.add(lower);
        entries.push({
          key: `${kind}:${lower}`,
          name,
          kind,
          roleLabel,
          musicbrainzId: parts.length === 1 && idx === 0 ? mbid : null,
        });
      });
    };

    addGroup(composer, 'composer', 'Composer');
    addGroup(conductor, 'conductor', 'Conductor');
    addGroup(ensemble, 'ensemble', 'Ensemble');
    addGroup(soloist, 'soloist', 'Soloist');
    addGroup(artist, 'artist', 'Artist', musicbrainzArtistId);
    return entries;
  }, [composer, conductor, ensemble, soloist, artist, musicbrainzArtistId]);

  const activeArtistEntity = useMemo(() => {
    if (artistEntities.length === 0) return null;
    return (
      artistEntities.find((entity) => entity.key === selectedArtistKey) ??
      artistEntities[0]
    );
  }, [artistEntities, selectedArtistKey]);

  useEffect(() => {
    setSelectedArtistKey(artistEntities[0]?.key ?? '');
  }, [currentTrack?.id, artistEntities]);

  function formatContextError(err: unknown): string {
    if (err instanceof Error && err.message) {
      return err.message;
    }
    if (typeof err === 'string') {
      return err;
    }
    if (err && typeof err === 'object' && 'message' in err && typeof (err as { message?: unknown }).message === 'string') {
      return (err as { message: string }).message;
    }
    try {
      return JSON.stringify(err);
    } catch {
      return String(err);
    }
  }

  const aiEnabled = Boolean(aiNotesSettings && aiNotesSettings.mode !== 'off');
  const isCliTransport = Boolean(
    aiNotesSettings?.transport === 'cli' && aiNotesSettings?.cliSupported,
  );
  const aiConfigured = isCliTransport
    ? Boolean(aiNotesSettings?.cliAvailable)
    : Boolean(aiNotesSettings?.hasEnvApiKey || aiNotesSettings?.hasStoredApiKey);
  const aiMode = aiNotesSettings?.mode ?? 'off';
  const aiTrigger = aiNotesSettings?.trigger ?? 'on_demand';
  const aiModel = aiNotesSettings?.model ?? 'gemini-2.5-flash';
  const aiCliModel = aiNotesSettings?.cliModel?.trim() ?? '';
  const aiTargetLabel = isCliTransport
    ? aiCliModel
      ? `Antigravity CLI (${aiCliModel})`
      : 'Antigravity CLI'
    : aiModel;
  const defaultAiDepth: AiAnalysisDepth = aiNotesSettings?.detailLevel ?? 'concise';
  const defaultAiCustomPrompt = aiNotesSettings?.customPrompt ?? '';

  const selectedAiDepthOption = getAiDepthOption(selectedAiDepth);
  const activePromptText = hasCustomPromptOverride ? customPromptDraft : defaultAiCustomPrompt;
  const hasActiveCustomPrompt = activePromptText.trim().length > 0;
  const hasPerWorkOverride =
    selectedAiDepth !== defaultAiDepth ||
    (hasCustomPromptOverride && customPromptDraft.trim() !== defaultAiCustomPrompt.trim());

  useEffect(() => {
    setSelectedAiDepth(defaultAiDepth);
    setCustomPromptDraft(defaultAiCustomPrompt);
    setHasCustomPromptOverride(false);
  }, [
    compositionQueryTitle,
    compositionMovement,
    composer,
    catalog,
    defaultAiDepth,
    defaultAiCustomPrompt,
  ]);

  function clearAiAutoTimer() {
    if (aiAutoTimerRef.current !== null) {
      window.clearTimeout(aiAutoTimerRef.current);
      aiAutoTimerRef.current = null;
    }
    setAiAutoPending(false);
  }

  useEffect(() => {
    return () => {
      if (aiAutoTimerRef.current !== null) {
        window.clearTimeout(aiAutoTimerRef.current);
      }
      void cancelContextNotes('all');
    };
  }, []);

  function scheduleAiAutoGeneration(requestId: number) {
    clearAiAutoTimer();
    setAiAutoPending(true);
    aiAutoTimerRef.current = window.setTimeout(() => {
      aiAutoTimerRef.current = null;
      setAiAutoPending(false);
      if (compositionRequestIdRef.current !== requestId) {
        return;
      }
      setCompositionSource('ai');
      void loadCompositionNotes('ai', { forceRefresh: false, cacheOnly: false });
    }, 3000);
  }

  async function loadCompositionNotes(
    source: 'wiki' | 'ai',
    options: {
      forceRefresh?: boolean;
      cacheOnly?: boolean;
      aiDepth?: AiAnalysisDepth;
      aiCustomPrompt?: string | null;
    } = {},
  ) {
    clearAiAutoTimer();
    if (!compositionQueryTitle) {
      compositionRequestIdRef.current += 1;
      void cancelContextNotes('composition');
      setCompositionNotes(null);
      setCompositionError(null);
      setCompositionLoading(false);
      return;
    }
    const forceRefresh = Boolean(options.forceRefresh);
    const cacheOnly = Boolean(options.cacheOnly);
    const requestedDepth = options.aiDepth ?? defaultAiDepth;
    const requestedCustomPrompt =
      options.aiCustomPrompt !== undefined ? options.aiCustomPrompt : null;
    if (source === 'ai') {
      setLoadingAiDepth(requestedDepth);
    }
    const requestId = ++compositionRequestIdRef.current;
    if (!forceRefresh) {
      setCompositionNotes(null);
    }
    setCompositionLoading(true);
    setCompositionError(null);
    try {
      const response = await fetchContextNotes({
        kind: 'composition',
        title: compositionQueryTitle,
        composer: composer || null,
        catalog: catalog || null,
        movement: compositionMovement,
        album: albumTitle || null,
        musicbrainzId: musicbrainzWorkId,
        forceRefresh,
        sourceMode: source,
        cacheOnly,
        aiDepth: source === 'ai' ? requestedDepth : null,
        aiCustomPrompt: source === 'ai' ? requestedCustomPrompt : null,
      });
      if (compositionRequestIdRef.current !== requestId) return;

      if (source === 'wiki' && !response.found && aiEnabled && aiMode === 'fallback' && !forceRefresh) {
        const cachedAi = await fetchContextNotes({
          kind: 'composition',
          title: compositionQueryTitle,
          composer: composer || null,
          catalog: catalog || null,
          movement: compositionMovement,
          album: albumTitle || null,
          forceRefresh: false,
          sourceMode: 'ai',
          cacheOnly: true,
          aiDepth: defaultAiDepth,
          aiCustomPrompt: null,
        });
        if (compositionRequestIdRef.current !== requestId) return;
        if (cachedAi.found) {
          setCompositionSource('ai');
          setCompositionNotes(cachedAi);
          return;
        }
        setCompositionNotes(response);
        if (aiTrigger === 'auto' && aiConfigured) {
          scheduleAiAutoGeneration(requestId);
        }
        return;
      }

      setCompositionNotes(response);

      if (source === 'ai' && cacheOnly && !response.found && aiTrigger === 'auto' && aiConfigured) {
        scheduleAiAutoGeneration(requestId);
      }
    } catch (err) {
      if (compositionRequestIdRef.current !== requestId) return;
      if (source === 'wiki' && aiEnabled && aiMode === 'fallback') {
        try {
          const cachedAi = await fetchContextNotes({
            kind: 'composition',
            title: compositionQueryTitle,
            composer: composer || null,
            catalog: catalog || null,
            movement: compositionMovement,
            album: albumTitle || null,
            forceRefresh: false,
            sourceMode: 'ai',
            cacheOnly: true,
            aiDepth: defaultAiDepth,
            aiCustomPrompt: null,
          });
          if (compositionRequestIdRef.current !== requestId) return;
          if (cachedAi.found) {
            setCompositionSource('ai');
            setCompositionNotes(cachedAi);
            setCompositionError(null);
            return;
          }
        } catch {
          // Fall through to showing the wiki error with Generate AI Notes option
        }
        if (aiTrigger === 'auto' && aiConfigured) {
          scheduleAiAutoGeneration(requestId);
        }
      }
      const formatted = formatContextError(err);
      if (formatted === 'Context lookup cancelled.') {
        return;
      }
      setCompositionError(formatted);
    } finally {
      if (compositionRequestIdRef.current === requestId) {
        setCompositionLoading(false);
      }
    }
  }

  async function loadArtistNotes(
    entity: {
      name: string;
      kind: ContextEntityKind;
      musicbrainzId?: string | null;
    } | null,
    forceRefresh: boolean,
  ) {
    if (!entity) {
      artistRequestIdRef.current += 1;
      void cancelContextNotes('artist');
      setArtistNotes(null);
      setArtistError(null);
      setArtistLoading(false);
      return;
    }
    const requestId = ++artistRequestIdRef.current;
    if (!forceRefresh) {
      setArtistNotes(null);
    }
    setArtistLoading(true);
    setArtistError(null);
    try {
      const response = await fetchContextNotes({
        kind: entity.kind,
        title: entity.name,
        musicbrainzId: entity.musicbrainzId ?? null,
        forceRefresh,
      });
      if (artistRequestIdRef.current !== requestId) return;
      setArtistNotes(response);
    } catch (err) {
      if (artistRequestIdRef.current !== requestId) return;
      const formatted = formatContextError(err);
      if (formatted === 'Context lookup cancelled.') {
        return;
      }
      setArtistError(formatted);
    } finally {
      if (artistRequestIdRef.current === requestId) {
        setArtistLoading(false);
      }
    }
  }

  useEffect(() => {
    const workIdentity = [
      compositionQueryTitle,
      composer,
      catalog,
      musicbrainzWorkId ?? '',
      String(aiEnabled),
      aiMode,
      aiTrigger,
      String(aiConfigured),
      aiTargetLabel,
      defaultAiDepth,
      defaultAiCustomPrompt,
    ].join('\u0000');
    const isSameWorkAndConfig = lastCompositionWorkKeyRef.current === workIdentity;
    lastCompositionWorkKeyRef.current = workIdentity;

    const initialSource: 'wiki' | 'ai' = aiEnabled && aiMode === 'prefer_ai' ? 'ai' : 'wiki';

    // Wikipedia notes are work-level: when only the movement changes within the same work
    // while viewing Wiki, keep the current article loaded without reloading or flickering.
    if (isSameWorkAndConfig && initialSource === 'wiki' && compositionSourceRef.current === 'wiki') {
      return;
    }

    // If the user switched to AI for this work and advanced to the next movement,
    // stay on AI and check the cache for the new movement.
    const nextSource: 'wiki' | 'ai' =
      isSameWorkAndConfig && compositionSourceRef.current === 'ai' ? 'ai' : initialSource;

    setCompositionSource(nextSource);
    void loadCompositionNotes(nextSource, {
      forceRefresh: false,
      cacheOnly: nextSource === 'ai',
      aiDepth: defaultAiDepth,
      aiCustomPrompt: null,
    });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [
    compositionQueryTitle,
    compositionMovement,
    composer,
    catalog,
    musicbrainzWorkId,
    aiEnabled,
    aiMode,
    aiTrigger,
    aiConfigured,
    aiTargetLabel,
    defaultAiDepth,
    defaultAiCustomPrompt,
  ]);

  useEffect(() => {
    setArtistThumbFailed(false);
  }, [artistNotes?.thumbnailUrl]);

  useEffect(() => {
    void loadArtistNotes(activeArtistEntity, false);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [activeArtistEntity?.key, activeArtistEntity?.musicbrainzId]);

  useEffect(() => {
    rawTagsRequestIdRef.current += 1;
    setRawTags(null);
    setRawTagsError(null);
    setIsLoadingTags(false);
    setIsRawTagsOpen(false);
  }, [currentTrack?.id]);

  useEffect(() => {
    if (!isRawTagsOpen) {
      return undefined;
    }
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault();
        setIsRawTagsOpen(false);
      }
    };
    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, [isRawTagsOpen]);

  async function handleOpenRawTags() {
    if (!currentTrack) return;
    setIsRawTagsOpen(true);
    if (rawTags && !rawTagsError) {
      return;
    }
    const requestId = ++rawTagsRequestIdRef.current;
    setRawTagsError(null);
    setIsLoadingTags(true);
    try {
      const tags = await readTrackRawTags(currentTrack.path, currentTrack.rawTags);
      if (rawTagsRequestIdRef.current !== requestId) {
        return;
      }
      setRawTags(tags);
    } catch (err) {
      if (rawTagsRequestIdRef.current !== requestId) {
        return;
      }
      setRawTagsError(String(err));
    } finally {
      if (rawTagsRequestIdRef.current === requestId) {
        setIsLoadingTags(false);
      }
    }
  }

  if (!currentTrack && !playback.currentTrack) {
    return (
      <div className="pane-stack player-pane">
        <SectionCard hideHeader>
          <div className="album-detail__toolbar">
            <button
              className="ghost-button album-detail__back-button"
              onClick={onClose}
              type="button"
            >
              <ArrowLeftIcon size={14} />
              <span>Back</span>
            </button>
            <p className="section-card__eyebrow">Now Playing</p>
          </div>
          <div className="placeholder-pane">
            <div className="placeholder-pane__art" style={{ width: '120px', height: '120px', margin: '0 auto 1.5rem' }}>
              <EmptyArtPlaceholder />
            </div>
            <strong>No track is currently playing</strong>
            <p>Select a track or album from your library to begin listening.</p>
            <button
              className="ghost-button"
              onClick={onClose}
              style={{ marginTop: '1rem', display: 'inline-flex', alignItems: 'center', gap: '0.45rem' }}
              type="button"
            >
              <ArrowLeftIcon size={14} />
              <span>Go to Library</span>
            </button>
          </div>
        </SectionCard>
      </div>
    );
  }

  return (
    <div className="pane-stack player-pane">
      <SectionCard hideHeader>
        <div className="player-pane__toolbar">
          <button
            className="ghost-button album-detail__back-button"
            onClick={onClose}
            title="Back to previous view"
            type="button"
          >
            <ArrowLeftIcon size={14} />
            <span>Back</span>
          </button>
          <div className="player-pane__toolbar-meta">
            <p className="section-card__eyebrow">Now Playing</p>
            {playback.queueDepth > 0 && playback.currentQueueIndex !== null && (
              <span className="player-pane__queue-badge">
                Track {playback.currentQueueIndex + 1} of {playback.queueDepth}
              </span>
            )}
          </div>
          {albumId && onOpenAlbum && (
            <button
              className="ghost-button player-pane__album-button"
              onClick={() => onOpenAlbum(albumId)}
              title="View full album details"
              type="button"
            >
              <AlbumIcon size={14} />
              <span>View Album</span>
            </button>
          )}
        </div>

        <div className="player-pane__hero">
          <div className="player-pane__art-col">
            <div className="player-pane__art-wrapper">
              {art ? (
                <img
                  alt={`${title} artwork`}
                  className="player-pane__art"
                  decoding="async"
                  key={art}
                  src={art}
                />
              ) : (
                <div className="player-pane__art player-pane__art--empty">
                  <EmptyArtPlaceholder />
                </div>
              )}
            </div>
          </div>

          <div className="player-pane__meta-col">
            {work && <h2 className="player-pane__work">{work}</h2>}
            <h1 className="player-pane__title">{movement || title}</h1>

            <div className="player-pane__info-list">
              {composer && (
                <div className="player-pane__info-row">
                  <span className="player-pane__info-label">Composer</span>
                  <span className="player-pane__info-value player-pane__info-value--highlight">
                    {composer}
                  </span>
                </div>
              )}
              {conductor && (
                <div className="player-pane__info-row">
                  <span className="player-pane__info-label">Conductor</span>
                  <span className="player-pane__info-value">{conductor}</span>
                </div>
              )}
              {ensemble && (
                <div className="player-pane__info-row">
                  <span className="player-pane__info-label">Ensemble</span>
                  <span className="player-pane__info-value">{ensemble}</span>
                </div>
              )}
              {soloist && (
                <div className="player-pane__info-row">
                  <span className="player-pane__info-label">Soloist</span>
                  <span className="player-pane__info-value">{soloist}</span>
                </div>
              )}
              {showArtist && (
                <div className="player-pane__info-row">
                  <span className="player-pane__info-label">Artist</span>
                  <span className="player-pane__info-value">{artist}</span>
                </div>
              )}
              {albumTitle && (
                <div className="player-pane__info-row">
                  <span className="player-pane__info-label">Album</span>
                  <span className="player-pane__info-value">{albumTitle}</span>
                </div>
              )}
              {year && (
                <div className="player-pane__info-row">
                  <span className="player-pane__info-label">Year / Date</span>
                  <span className="player-pane__info-value">{year}</span>
                </div>
              )}
              {catalog && (
                <div className="player-pane__info-row">
                  <span className="player-pane__info-label">Catalog / Op.</span>
                  <span className="player-pane__info-value">{catalog}</span>
                </div>
              )}
              {movement && title && title !== movement && (
                <div className="player-pane__info-row">
                  <span className="player-pane__info-label">Title</span>
                  <span className="player-pane__info-value">{title}</span>
                </div>
              )}
              {genre && (
                <div className="player-pane__info-row">
                  <span className="player-pane__info-label">Genre</span>
                  <span className="player-pane__info-value">{genre}</span>
                </div>
              )}
              {trackDiskDisplay && (
                <div className="player-pane__info-row">
                  <span className="player-pane__info-label">Track/Disk</span>
                  <span className="player-pane__info-value">{trackDiskDisplay}</span>
                </div>
              )}
              {tonalityMode !== 'none' &&
                (() => {
                  const activeTrackId = currentTrack?.id ?? playback.currentTrack?.id ?? null;
                  const trackTonality =
                    tonality && activeTrackId && tonality.trackId === activeTrackId ? tonality : null;
                  const activeSeg = findActiveTonalitySegment(
                    trackTonality,
                    playback.positionMs,
                  )?.segment;
                  if (!trackTonality?.homeKey && !activeSeg && trackTonality?.status !== 'analyzing') {
                    return null;
                  }
                  return (
                    <div className="player-pane__info-row">
                      <span className="player-pane__info-label">Key / Tonality</span>
                      <span className="player-pane__info-value player-pane__tonality-inline">
                        {trackTonality?.homeKey ? (
                          <span>{trackTonality.homeKey.label}</span>
                        ) : null}
                        {activeSeg ? (
                          <button
                            className={`tonality-pill tonality-pill--button ${tonalityCategoryClass(activeSeg.category)}`}
                            onClick={() => setIsTonalityCollapsed(false)}
                            title="Expand Tonality Analysis"
                            type="button"
                          >
                            <span className="tonality-pill__dot" />
                            <span>
                              Now: {activeSeg.key?.shortLabel ?? 'Chromatic'}
                              {activeSeg.romanNumeral !== '—' ? ` (${activeSeg.romanNumeral})` : ''}
                            </span>
                          </button>
                        ) : trackTonality?.status === 'analyzing' ? (
                          <span className="tonality-card__status-text">Analyzing…</span>
                        ) : null}
                        {trackTonality?.tuningLabel ? (
                          <span className="tonality-meta-chip tonality-meta-chip--accent">
                            {trackTonality.tuningLabel}
                          </span>
                        ) : null}
                      </span>
                    </div>
                  );
                })()}
              {playbackSummary && (
                <div className="player-pane__info-row">
                  <span className="player-pane__info-label">Playback</span>
                  <span
                    className="player-pane__info-value"
                    title="Audio format, sample rate, and output device"
                  >
                    {playbackSummary}
                  </span>
                </div>
              )}
              {!isMobile && currentTrack?.path && (
                <div className="player-pane__info-row">
                  <span className="player-pane__info-label">File</span>
                  <span className="player-pane__info-value player-pane__info-path">
                    {currentTrack.path}
                  </span>
                </div>
              )}
              {!isMobile && currentTrack && (
                <div className="player-pane__info-row">
                  <span className="player-pane__info-label">Raw Tags</span>
                  <span className="player-pane__info-value">
                    <button
                      className="ghost-button player-pane__raw-tags-link"
                      disabled={isLoadingTags}
                      onClick={() => void handleOpenRawTags()}
                      type="button"
                    >
                      <span>{isLoadingTags ? 'Loading Tags...' : 'Inspect Raw File Tags'}</span>
                    </button>
                  </span>
                </div>
              )}
            </div>
          </div>
        </div>
      </SectionCard>

      <SectionCard
        collapsed={isBackgroundCollapsed}
        collapsible
        eyebrow="Notes & Context"
        onCollapsedChange={setIsBackgroundCollapsed}
        title="Background Information"
      >
        <div className="player-pane__notes-grid">
          <div className="player-pane__note-card">
            <div className="player-pane__note-header">
              <div className="player-pane__note-header-row">
                <div className="player-pane__note-header-text">
                  <span className="player-pane__note-eyebrow">Composition</span>
                  <h3 className="player-pane__note-title">
                    {compositionNotes?.found ? compositionNotes.title : compositionQueryTitle || title}
                  </h3>
                  {compositionNotes?.found && compositionNotes.subtitle && (
                    <p className="player-pane__note-subtitle">{compositionNotes.subtitle}</p>
                  )}
                </div>
                {compositionQueryTitle && (
                  <div className="player-pane__note-header-actions">
                    <button
                      className="ghost-button player-pane__note-ai-button"
                      disabled={compositionLoading && compositionSource === 'ai'}
                      onClick={() => {
                        const isViewingAi =
                          compositionSource === 'ai' && Boolean(compositionNotes?.found);
                        setCompositionSource('ai');
                        void loadCompositionNotes('ai', {
                          forceRefresh: isViewingAi,
                          cacheOnly: false,
                          aiDepth: selectedAiDepth,
                          aiCustomPrompt: hasCustomPromptOverride ? customPromptDraft.trim() : null,
                        });
                      }}
                      title={
                        compositionSource === 'ai' && compositionNotes?.found
                          ? `Regenerate ${selectedAiDepthOption.shortLabel.toLowerCase()} AI composition analysis with ${aiTargetLabel}`
                          : `Generate ${selectedAiDepthOption.shortLabel.toLowerCase()} AI composition analysis with ${aiTargetLabel}`
                      }
                      type="button"
                    >
                      <span>
                        {compositionLoading && compositionSource === 'ai'
                          ? 'Generating…'
                          : compositionSource === 'ai' && compositionNotes?.found
                            ? 'Regenerate AI'
                            : 'AI Analysis'}
                      </span>
                    </button>
                    <button
                      aria-expanded={isAiControlsOpen}
                      className={`ghost-button player-pane__note-ai-options-btn${isAiControlsOpen || hasPerWorkOverride ? ' player-pane__note-ai-options-btn--active' : ''}`}
                      onClick={() => setIsAiControlsOpen((open) => !open)}
                      title="Choose AI analysis depth (Concise, Detailed, In-Depth) or add a custom prompt"
                      type="button"
                    >
                      <span>
                        {selectedAiDepthOption.shortLabel}
                        {hasActiveCustomPrompt ? ' • Custom' : ''}
                      </span>
                    </button>
                    {compositionSource === 'ai' && (
                      <button
                        className="ghost-button player-pane__note-refresh"
                        onClick={() => {
                          setCompositionSource('wiki');
                          void loadCompositionNotes('wiki', {
                            forceRefresh: false,
                            cacheOnly: false,
                          });
                        }}
                        title="Switch back to Wikipedia & MusicBrainz"
                        type="button"
                      >
                        <span>Wiki</span>
                      </button>
                    )}
                    {compositionSource === 'wiki' && (
                      <button
                        className="ghost-button player-pane__note-refresh"
                        disabled={compositionLoading}
                        onClick={() =>
                          void loadCompositionNotes('wiki', {
                            forceRefresh: true,
                            cacheOnly: false,
                          })
                        }
                        title="Refresh composition notes from Wikipedia & MusicBrainz"
                        type="button"
                      >
                        <RefreshIcon
                          className={compositionLoading ? 'player-pane__note-refresh-icon--spinning' : undefined}
                          size={13}
                        />
                        <span>{compositionLoading ? 'Loading' : 'Refresh'}</span>
                      </button>
                    )}
                  </div>
                )}
              </div>
              {compositionQueryTitle && isAiControlsOpen && (
                <div className="player-pane__ai-controls">
                  <div className="player-pane__ai-controls-row">
                    <span className="player-pane__ai-controls-label">Depth</span>
                    <div
                      className="player-pane__ai-depth-group"
                      role="group"
                      aria-label="AI analysis depth"
                    >
                      {AI_DEPTH_OPTIONS.map((option) => {
                        const isActive = selectedAiDepth === option.value;
                        return (
                          <button
                            aria-pressed={isActive}
                            className={`player-pane__ai-depth-pill${isActive ? ' player-pane__ai-depth-pill--active' : ''}`}
                            key={option.value}
                            onClick={() => setSelectedAiDepth(option.value)}
                            title={option.description}
                            type="button"
                          >
                            {option.shortLabel}
                          </button>
                        );
                      })}
                    </div>
                  </div>
                  <p className="player-pane__ai-controls-hint">
                    {selectedAiDepthOption.description}
                  </p>
                  <div className="ai-prompt-chips" role="group" aria-label="Quick focus presets">
                    {AI_PROMPT_PRESETS.map((preset) => {
                      const isActive = customPromptDraft.includes(preset.guidance);
                      return (
                        <button
                          aria-pressed={isActive}
                          className={`ai-prompt-chip${isActive ? ' ai-prompt-chip--active' : ''}`}
                          key={preset.id}
                          onClick={() => {
                            setHasCustomPromptOverride(true);
                            setCustomPromptDraft((prev) =>
                              togglePromptPreset(prev, preset.guidance),
                            );
                          }}
                          title={preset.guidance}
                          type="button"
                        >
                          {preset.label}
                        </button>
                      );
                    })}
                  </div>
                  <textarea
                    aria-label="Custom AI analysis prompt"
                    className="player-pane__ai-prompt-input"
                    maxLength={AI_MAX_CUSTOM_PROMPT_CHARS}
                    onChange={(event) => {
                      setHasCustomPromptOverride(true);
                      setCustomPromptDraft(event.target.value);
                    }}
                    placeholder="Optional prompt for this composition (e.g. compare the 1877 and 1891 versions, focus on the fugato in the finale, or emphasize orchestration)…"
                    rows={2}
                    value={customPromptDraft}
                  />
                  <div className="player-pane__ai-controls-footer">
                    <div className="player-pane__ai-controls-secondary">
                      {customPromptDraft.trim().length > 0 && (
                        <button
                          className="ghost-button player-pane__ai-controls-link"
                          onClick={() => {
                            setHasCustomPromptOverride(true);
                            setCustomPromptDraft('');
                          }}
                          type="button"
                        >
                          Clear prompt
                        </button>
                      )}
                      {hasPerWorkOverride && (
                        <button
                          className="ghost-button player-pane__ai-controls-link"
                          onClick={() => {
                            setSelectedAiDepth(defaultAiDepth);
                            setCustomPromptDraft(defaultAiCustomPrompt);
                            setHasCustomPromptOverride(false);
                          }}
                          type="button"
                        >
                          Reset to default
                        </button>
                      )}
                    </div>
                    <div className="player-pane__ai-controls-actions">
                      {compositionSource === 'ai' && compositionNotes?.found && (
                        <button
                          className="ghost-button player-pane__note-refresh"
                          disabled={compositionLoading}
                          onClick={() => {
                            setCompositionSource('ai');
                            void loadCompositionNotes('ai', {
                              forceRefresh: true,
                              cacheOnly: false,
                              aiDepth: selectedAiDepth,
                              aiCustomPrompt: hasCustomPromptOverride
                                ? customPromptDraft.trim()
                                : null,
                            });
                          }}
                          title="Force a fresh regeneration bypassing cached notes"
                          type="button"
                        >
                          Regenerate
                        </button>
                      )}
                      <button
                        className="ghost-button player-pane__note-ai-button"
                        disabled={compositionLoading && compositionSource === 'ai'}
                        onClick={() => {
                          setCompositionSource('ai');
                          setIsAiControlsOpen(false);
                          void loadCompositionNotes('ai', {
                            forceRefresh: false,
                            cacheOnly: false,
                            aiDepth: selectedAiDepth,
                            aiCustomPrompt: hasCustomPromptOverride
                              ? customPromptDraft.trim()
                              : null,
                          });
                        }}
                        type="button"
                      >
                        {compositionLoading && compositionSource === 'ai'
                          ? 'Generating…'
                          : `Analyze (${selectedAiDepthOption.shortLabel})`}
                      </button>
                    </div>
                  </div>
                </div>
              )}
            </div>
            <div className="player-pane__note-body">
              <div className="player-pane__note-content">
                {!compositionQueryTitle && (
                  <p className="player-pane__note-placeholder">
                    No composition metadata is available for this track.
                  </p>
                )}
                {compositionQueryTitle && compositionLoading && !compositionNotes?.found && (
                  <p className="player-pane__note-placeholder">
                    {compositionSource === 'ai'
                      ? `Generating ${getAiDepthOption(loadingAiDepth).shortLabel.toLowerCase()} composition analysis with ${aiTargetLabel}…`
                      : 'Looking up composition details on MusicBrainz and Wikipedia...'}
                  </p>
                )}
                {compositionError && (
                  <div className="player-pane__note-empty-actions">
                    <p className="player-pane__note-error">{compositionError}</p>
                    {aiEnabled && aiConfigured && !compositionLoading && (
                      <button
                        className="ghost-button player-pane__note-generate-btn"
                        onClick={() => {
                          setCompositionSource('ai');
                          void loadCompositionNotes('ai', {
                            forceRefresh: Boolean(compositionNotes?.found),
                            cacheOnly: false,
                            aiDepth: selectedAiDepth,
                            aiCustomPrompt: hasCustomPromptOverride
                              ? customPromptDraft.trim()
                              : null,
                          });
                        }}
                        type="button"
                      >
                        {compositionSource === 'ai'
                          ? 'Retry AI Generation'
                          : aiAutoPending
                            ? 'Generate AI Notes Now'
                            : 'Generate AI Notes Instead'}
                      </button>
                    )}
                    {!aiEnabled && aiConfigured && !compositionLoading && (
                      <p className="player-pane__note-placeholder">
                        {isCliTransport
                          ? 'Antigravity CLI detected, but AI Composition Mode is set to Off in Settings. You can tap AI Analysis above or switch to Fallback / Prefer AI in Settings.'
                          : 'Gemini API key detected, but AI Composition Mode is set to Off in Settings. You can tap AI Analysis above or switch to Fallback / Prefer AI in Settings.'}
                      </p>
                    )}
                  </div>
                )}
                {!compositionLoading && !compositionError && compositionNotes && !compositionNotes.found && (
                  <div className="player-pane__note-empty-actions">
                    <p className="player-pane__note-placeholder">
                      {compositionSource === 'ai'
                        ? aiAutoPending
                          ? `Preparing AI composition notes with ${aiTargetLabel}…`
                          : !aiConfigured
                            ? isCliTransport
                              ? 'Antigravity CLI (agy) was not found. Install it or set a custom executable path in Settings → AI Composition Notes.'
                              : 'No Gemini API key detected. Set GEMINI_API_KEY (or ARIA_GEMINI_API_KEY) in your environment or save a key in Settings → AI Composition Notes.'
                            : 'AI program notes have not been generated for this composition yet.'
                        : aiAutoPending
                          ? `No Wikipedia/MusicBrainz match found. Generating AI notes with ${aiTargetLabel} shortly…`
                          : compositionNotes.links.length > 0
                            ? 'No Wikipedia article was found for this work. Reference links are available below.'
                            : 'No matching Wikipedia or MusicBrainz entry was found for this work.'}
                    </p>
                    {(aiEnabled || compositionSource === 'ai') && aiConfigured && (
                      <button
                        className="ghost-button player-pane__note-generate-btn"
                        onClick={() => {
                          setCompositionSource('ai');
                          void loadCompositionNotes('ai', {
                            forceRefresh: false,
                            cacheOnly: false,
                            aiDepth: selectedAiDepth,
                            aiCustomPrompt: hasCustomPromptOverride
                              ? customPromptDraft.trim()
                              : null,
                          });
                        }}
                        type="button"
                      >
                        {aiAutoPending ? 'Generate Now' : 'Generate AI Notes'}
                      </button>
                    )}
                  </div>
                )}
                {compositionNotes?.found && (
                  <>
                    {compositionNotes.facts.length > 0 && (
                      <div className="player-pane__note-facts">
                        {compositionNotes.facts.map((fact) => (
                          <span
                            className="player-pane__note-fact"
                            key={`${fact.label}:${fact.value}`}
                          >
                            <span className="player-pane__note-fact-label">{fact.label}</span>
                            <span className="player-pane__note-fact-value">{fact.value}</span>
                          </span>
                        ))}
                      </div>
                    )}
                    {compositionNotes.summary && (
                      <div className="player-pane__note-paragraphs">
                        {compositionNotes.summary
                          .split(/\n+/)
                          .map((p) => p.trim())
                          .filter(Boolean)
                          .map((paragraph, index) => {
                            const sectionMatch = paragraph.match(
                              /^(Form & Tonality|Themes|Historical Background):\s*(.+)$/i,
                            );
                            if (sectionMatch) {
                              return (
                                <p className="player-pane__note-text" key={index}>
                                  <span className="player-pane__note-section-label">
                                    {sectionMatch[1]}
                                  </span>
                                  {sectionMatch[2]}
                                </p>
                              );
                            }
                            return (
                              <p className="player-pane__note-text" key={index}>
                                {paragraph}
                              </p>
                            );
                          })}
                      </div>
                    )}
                    {compositionNotes.sections && compositionNotes.sections.length > 0 && (
                      <WikipediaArticleSections
                        defaultExpanded={Boolean(compositionNotes.isAiGenerated)}
                        headingLabel={
                          compositionNotes.isAiGenerated ? 'Analysis Sections' : 'Article Sections'
                        }
                        key={`${compositionNotes.cacheKey}:${compositionNotes.fetchedAt}`}
                        sections={compositionNotes.sections}
                      />
                    )}
                  </>
                )}
              </div>
              <div className="player-pane__note-footer">
                <span className="player-pane__note-hint">
                  {compositionNotes
                    ? `Source: ${compositionNotes.sourceLabel}${compositionNotes.fromCache ? ' (cached)' : ''}`
                    : 'Wikipedia & MusicBrainz'}
                </span>
                {compositionNotes && compositionNotes.links.length > 0 && (
                  <div className="player-pane__note-links">
                    {compositionNotes.links.map((link) => (
                      <button
                        className="player-pane__note-link"
                        key={link.url}
                        onClick={() => void openUrl(link.url)}
                        type="button"
                      >
                        {link.label}
                      </button>
                    ))}
                  </div>
                )}
              </div>
            </div>
          </div>

          <div className="player-pane__note-card">
            <div className="player-pane__note-header">
              <div className="player-pane__note-header-row">
                <div className="player-pane__note-header-text">
                  <span className="player-pane__note-eyebrow">
                    {activeArtistEntity ? activeArtistEntity.roleLabel : 'Artist & Composer'}
                  </span>
                  <h3 className="player-pane__note-title">
                    {artistNotes?.found
                      ? artistNotes.title
                      : activeArtistEntity?.name || composer || conductor || 'Artist'}
                  </h3>
                  {artistNotes?.found && artistNotes.subtitle && (
                    <p className="player-pane__note-subtitle">{artistNotes.subtitle}</p>
                  )}
                </div>
                {activeArtistEntity && (
                  <button
                    className="ghost-button player-pane__note-refresh"
                    disabled={artistLoading}
                    onClick={() => void loadArtistNotes(activeArtistEntity, true)}
                    title="Refresh biographical notes from Wikipedia & MusicBrainz"
                    type="button"
                  >
                    <RefreshIcon
                      className={artistLoading ? 'player-pane__note-refresh-icon--spinning' : undefined}
                      size={13}
                    />
                    <span>{artistLoading ? 'Loading' : 'Refresh'}</span>
                  </button>
                )}
              </div>
              {artistEntities.length > 1 && (
                <div className="player-pane__note-tabs" role="tablist" aria-label="Track credits">
                  {artistEntities.map((entity) => {
                    const isActive = activeArtistEntity?.key === entity.key;
                    return (
                      <button
                        aria-selected={isActive}
                        className={`player-pane__note-tab${isActive ? ' player-pane__note-tab--active' : ''}`}
                        key={entity.key}
                        onClick={() => setSelectedArtistKey(entity.key)}
                        role="tab"
                        type="button"
                      >
                        <span className="player-pane__note-tab-role">{entity.roleLabel}</span>
                        <span>{entity.name}</span>
                      </button>
                    );
                  })}
                </div>
              )}
            </div>
            <div className="player-pane__note-body">
              <div className="player-pane__note-content">
                {!activeArtistEntity && (
                  <p className="player-pane__note-placeholder">
                    No composer, conductor, ensemble, or soloist metadata is available for this track.
                  </p>
                )}
                {activeArtistEntity && artistLoading && !artistNotes?.found && (
                  <p className="player-pane__note-placeholder">
                    Looking up biographical details on MusicBrainz and Wikipedia...
                  </p>
                )}
                {artistError && (
                  <p className="player-pane__note-error">{artistError}</p>
                )}
                {!artistLoading && !artistError && artistNotes && !artistNotes.found && (
                  <p className="player-pane__note-placeholder">
                    {artistNotes.links.length > 0
                      ? `No Wikipedia article was found for ${activeArtistEntity?.name}. Reference links are available below.`
                      : `No matching Wikipedia or MusicBrainz profile was found for ${activeArtistEntity?.name}.`}
                  </p>
                )}
                {artistNotes?.found && (
                  <>
                    {artistNotes.facts.length > 0 && (
                      <div className="player-pane__note-facts">
                        {artistNotes.facts.map((fact) => (
                          <span
                            className="player-pane__note-fact"
                            key={`${fact.label}:${fact.value}`}
                          >
                            <span className="player-pane__note-fact-label">{fact.label}</span>
                            <span className="player-pane__note-fact-value">{fact.value}</span>
                          </span>
                        ))}
                      </div>
                    )}
                    {artistNotes.summary && (
                      <div className="player-pane__note-summary-wrap">
                        {artistNotes.thumbnailUrl && !artistThumbFailed && (
                          <img
                            alt={artistNotes.title}
                            className="player-pane__note-thumb"
                            decoding="async"
                            loading="lazy"
                            onError={() => setArtistThumbFailed(true)}
                            src={artistNotes.thumbnailUrl}
                          />
                        )}
                        <div className="player-pane__note-paragraphs">
                          {artistNotes.summary
                            .split(/\n+/)
                            .map((p) => p.trim())
                            .filter(Boolean)
                            .map((paragraph, index) => (
                              <p className="player-pane__note-text" key={index}>
                                {paragraph}
                              </p>
                            ))}
                        </div>
                      </div>
                    )}
                    {artistNotes.sections && artistNotes.sections.length > 0 && (
                      <WikipediaArticleSections
                        key={`${artistNotes.cacheKey}:${artistNotes.fetchedAt}`}
                        sections={artistNotes.sections}
                      />
                    )}
                  </>
                )}
              </div>
              <div className="player-pane__note-footer">
                <span className="player-pane__note-hint">
                  {artistNotes
                    ? `Source: ${artistNotes.sourceLabel}${artistNotes.fromCache ? ' (cached)' : ''}`
                    : 'Wikipedia & MusicBrainz'}
                </span>
                {artistNotes && artistNotes.links.length > 0 && (
                  <div className="player-pane__note-links">
                    {artistNotes.links.map((link) => (
                      <button
                        className="player-pane__note-link"
                        key={link.url}
                        onClick={() => void openUrl(link.url)}
                        type="button"
                      >
                        {link.label}
                      </button>
                    ))}
                  </div>
                )}
              </div>
            </div>
          </div>
        </div>
      </SectionCard>

      {tonalityMode !== 'none' ? (
        <TonalityAnalysisCard
          collapsed={isTonalityCollapsed}
          durationMs={
            (playback.currentTrack?.durationMs ?? 0) > 0
              ? playback.currentTrack!.durationMs
              : (currentTrack?.audio.durationMs ?? 0)
          }
          mode={tonalityMode}
          onCollapsedChange={setIsTonalityCollapsed}
          onSeek={(ms) => onSeek?.(ms)}
          positionMs={playback.positionMs}
          tonality={
            tonality &&
            tonality.trackId === (currentTrack?.id ?? playback.currentTrack?.id ?? '')
              ? tonality
              : null
          }
        />
      ) : null}

      <TrackRawTagsDialog
        error={rawTagsError}
        isLoading={isLoadingTags}
        isOpen={isRawTagsOpen}
        onClose={() => setIsRawTagsOpen(false)}
        tags={rawTags ?? {}}
        track={currentTrack}
      />
    </div>
  );
}

function arePlayerPanePropsEqual(
  prev: PlayerPaneProps,
  next: PlayerPaneProps,
): boolean {
  const mode = next.tonalityMode ?? 'simple';
  if (
    prev.tonalityMode !== next.tonalityMode ||
    prev.tonality !== next.tonality ||
    prev.tonalityExpandNonce !== next.tonalityExpandNonce
  ) {
    return false;
  }
  if (
    mode !== 'none' &&
    Math.floor(prev.playback.positionMs / 1000) !== Math.floor(next.playback.positionMs / 1000)
  ) {
    return false;
  }
  return (
    prev.currentTrack === next.currentTrack &&
    prev.mappings === next.mappings &&
    prev.aiNotesSettings === next.aiNotesSettings &&
    prev.isMobile === next.isMobile &&
    prev.onClose === next.onClose &&
    prev.playback.status === next.playback.status &&
    prev.playback.currentTrack?.id === next.playback.currentTrack?.id &&
    prev.playback.currentTrack?.title === next.playback.currentTrack?.title &&
    prev.playback.currentQueueIndex === next.playback.currentQueueIndex &&
    prev.playback.queueDepth === next.playback.queueDepth &&
    prev.playback.outputDevice?.id === next.playback.outputDevice?.id &&
    prev.playback.outputDevice?.name === next.playback.outputDevice?.name &&
    prev.playback.outputDevice?.backend === next.playback.outputDevice?.backend
  );
}

export const PlayerPane = memo(PlayerPaneImpl, arePlayerPanePropsEqual);
