import { useEffect, useMemo, useRef, useState } from 'react';
import { HoverScrollText } from '../albums/HoverScrollText';
import { usePlaybackPositionMs } from '../../lib/playback-position';
import { toLocalImageSrc } from '../../lib/runtime';
import type {
  PlaybackSnapshot,
  ScannedTrack,
  TonalityAnalysisMode,
  TonalitySnapshot,
  TrackWaveformSnapshot,
} from '../../types/aria';
import { buildPlayerSubtitle, formatDuration, joinField } from '../library/view-models';
import { ChevronDownIcon, PlayerToggleIcon } from '../../components/Icons';
import {
  findActiveChordEvent,
  findActiveTonalitySegment,
  tonalityCategoryClass,
} from '../now-playing/TonalityAnalysisCard';

const SLEEP_TIMER_PRESETS_MINUTES = [15, 30, 45, 60, 90] as const;

type PlayerBarProps = {
  playback: PlaybackSnapshot;
  currentTrack: ScannedTrack | null;
  volume: number;
  isFavorited: boolean;
  isPlayerPaneActive?: boolean;
  isVisualizerOpen?: boolean;
  tonalityMode?: TonalityAnalysisMode;
  tonality?: TonalitySnapshot | null;
  waveform?: TrackWaveformSnapshot | null;
  onPrevious: () => void;
  onPlay: () => void;
  onStop: () => void;
  onNext: () => void;
  onSeek: (positionMs: number) => void | Promise<void>;
  onVolumeChange: (volume: number) => void | Promise<void>;
  onFavorite: () => void;
  onUnfavorite: () => void;
  onTogglePlayerPane?: () => void;
  onOpenTonality?: () => void;
  onOpenVisualizer?: () => void;
};

export function PlayerBar({
  playback,
  currentTrack,
  volume,
  isFavorited,
  isPlayerPaneActive = false,
  isVisualizerOpen = false,
  tonalityMode = 'simple',
  tonality = null,
  waveform = null,
  onPrevious,
  onPlay,
  onStop,
  onNext,
  onSeek,
  onVolumeChange,
  onFavorite,
  onUnfavorite,
  onTogglePlayerPane,
  onOpenTonality,
  onOpenVisualizer,
}: PlayerBarProps) {
  const progressRef = useRef<HTMLDivElement>(null);
  const sleepMenuRef = useRef<HTMLDivElement>(null);
  const onStopRef = useRef(onStop);
  onStopRef.current = onStop;

  const [scrubPositionMs, setScrubPositionMs] = useState<number | null>(null);
  const [isScrubbing, setIsScrubbing] = useState(false);
  const [previewPositionMs, setPreviewPositionMs] = useState<number | null>(null);
  const [sleepTimerEndsAt, setSleepTimerEndsAt] = useState<number | null>(null);
  const [sleepMenuOpen, setSleepMenuOpen] = useState(false);
  const [sleepRemainingMs, setSleepRemainingMs] = useState<number | null>(null);
  const [showArtPopup, setShowArtPopup] = useState(false);
  const normalizedVolume = clampUnitVolume(volume);
  const [draftVolumePercent, setDraftVolumePercent] = useState(() =>
    Math.round(normalizedVolume * 100),
  );
  const [isMobileOrTablet, setIsMobileOrTablet] = useState(() => {
    if (typeof window === 'undefined') return false;
    return (
      Boolean((window as any).AriaAndroid) ||
      /Android|iPhone|iPad|iPod|Tablet|Mobile/i.test(navigator.userAgent) ||
      (typeof window.matchMedia === 'function' &&
        window.matchMedia('(pointer: coarse), (max-width: 1024px)').matches)
    );
  });

  useEffect(() => {
    if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return;
    const media = window.matchMedia('(pointer: coarse), (max-width: 1024px)');
    const update = () => {
      setIsMobileOrTablet(
        Boolean((window as any).AriaAndroid) ||
          /Android|iPhone|iPad|iPod|Tablet|Mobile/i.test(navigator.userAgent) ||
          media.matches,
      );
    };
    media.addEventListener('change', update);
    return () => media.removeEventListener('change', update);
  }, []);

  const livePositionMs = usePlaybackPositionMs();
  const duration =
    (playback.currentTrack?.durationMs ?? 0) > 0
      ? playback.currentTrack!.durationMs
      : (currentTrack?.audio.durationMs ?? 0);
  const displayPositionMs =
    isScrubbing && scrubPositionMs !== null ? scrubPositionMs : livePositionMs;
  const progress = duration > 0 ? Math.min(100, (displayPositionMs / duration) * 100) : 0;
  const previewMs =
    isScrubbing && scrubPositionMs !== null ? scrubPositionMs : previewPositionMs;
  const previewProgress =
    duration > 0 && previewMs !== null ? Math.min(100, (previewMs / duration) * 100) : 0;
  const art = toLocalImageSrc(currentTrack?.albumArtPath ?? null);
  const formatDetails = buildFormatDetails(currentTrack);
  const title = buildPlayerTitle(playback, currentTrack);
  const subtitle = buildPlayerCredits(playback, currentTrack);
  const isPlaying = playback.status === 'playing';
  const hasPrevious = (playback.currentQueueIndex ?? 0) > 0 || livePositionMs > 0;
  const hasNext =
    playback.currentQueueIndex !== null &&
    playback.currentQueueIndex + 1 < playback.queue.length;
  const outputDeviceName = formatOutputDeviceName(playback.outputDevice.name);
  const outputMode = formatOutputMode(playback.outputDevice.backend);

  const activeTrackId = currentTrack?.id ?? playback.currentTrack?.id ?? null;
  const trackWaveformPeaks =
    waveform && activeTrackId && waveform.trackId === activeTrackId && waveform.peaks.length > 0
      ? waveform.peaks
      : null;
  const trackTonality =
    tonalityMode !== 'none' && tonality && activeTrackId && tonality.trackId === activeTrackId
      ? tonality
      : null;
  const activeTonalitySeg = useMemo(
    () => findActiveTonalitySegment(trackTonality, displayPositionMs)?.segment ?? null,
    [trackTonality, displayPositionMs],
  );
  const activeChordEvent = useMemo(
    () => findActiveChordEvent(trackTonality, displayPositionMs),
    [trackTonality, displayPositionMs],
  );
  const tonalityDurationMs = Math.max(
    duration,
    trackTonality?.durationMs ?? 0,
    trackTonality?.analyzedMs ?? 0,
  );
  const tonalityPillTooltip = useMemo(() => {
    if (!trackTonality) return undefined;
    const tierDesc =
      trackTonality.effectiveTier === 'detailed' && trackTonality.status === 'ready'
        ? 'Detailed · Score-aligned'
        : trackTonality.requestedMode === 'detailed' && trackTonality.status === 'analyzing'
          ? 'Detailed · Matching score…'
          : trackTonality.effectiveTier === 'neural_cqt'
            ? 'Neural CQT · ONNX'
            : trackTonality.effectiveTier === 'neural_tcn'
              ? 'Neural TCN'
              : 'Simple · Live analysis';
    const lines = [`Tonality (${tierDesc})`];
    if (trackTonality.scoreSource) {
      lines.push(`Score: ${trackTonality.scoreSource}`);
    }
    if (trackTonality.homeKey) {
      lines.push(`Home key: ${trackTonality.homeKey.label}`);
    }
    if (activeTonalitySeg) {
      const localText = activeTonalitySeg.key
        ? `${activeTonalitySeg.key.label} (${activeTonalitySeg.romanNumeral} · ${activeTonalitySeg.relationLabel})`
        : activeTonalitySeg.relationLabel;
      lines.push(`Current: ${localText}`);
    } else if (trackTonality.status === 'analyzing') {
      lines.push('Analyzing audio…');
    }
    if (activeChordEvent) {
      lines.push(`Chord: m. ${activeChordEvent.measure} · ${activeChordEvent.chord}`);
    }
    if (trackTonality.tuningLabel) {
      lines.push(`Pitch: ${trackTonality.tuningLabel}`);
    }
    lines.push('Click to open Tonality Analysis');
    return lines.join('\n');
  }, [trackTonality, activeTonalitySeg, activeChordEvent]);

  useEffect(() => {
    setScrubPositionMs(null);
    setIsScrubbing(false);
    setPreviewPositionMs(null);
    setShowArtPopup(false);
  }, [playback.currentTrack?.id]);

  const scrubPositionRef = useRef<number | null>(null);
  const isScrubbingRef = useRef(false);
  scrubPositionRef.current = scrubPositionMs;

  useEffect(() => {
    isScrubbingRef.current = isScrubbing;
    if (!isScrubbing) {
      setScrubPositionMs(null);
      return undefined;
    }
    const handleGlobalPointerEnd = () => {
      if (!isScrubbingRef.current) return;
      commitScrub(scrubPositionRef.current ?? undefined);
    };
    const handleGlobalPointerCancel = () => {
      if (!isScrubbingRef.current) return;
      isScrubbingRef.current = false;
      setIsScrubbing(false);
      setScrubPositionMs(null);
      setPreviewPositionMs(null);
    };
    window.addEventListener('pointerup', handleGlobalPointerEnd);
    window.addEventListener('pointercancel', handleGlobalPointerCancel);
    return () => {
      window.removeEventListener('pointerup', handleGlobalPointerEnd);
      window.removeEventListener('pointercancel', handleGlobalPointerCancel);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [isScrubbing]);

  useEffect(() => {
    setDraftVolumePercent(Math.round(normalizedVolume * 100));
  }, [normalizedVolume]);

  useEffect(() => {
    if (sleepTimerEndsAt === null) {
      setSleepRemainingMs(null);
      return;
    }
    setSleepRemainingMs(Math.max(0, sleepTimerEndsAt - Date.now()));
    const id = setInterval(() => {
      const remaining = sleepTimerEndsAt - Date.now();
      if (remaining <= 0) {
        setSleepTimerEndsAt(null);
        setSleepRemainingMs(null);
        onStopRef.current();
      } else {
        setSleepRemainingMs(remaining);
      }
    }, 1000);
    return () => clearInterval(id);
  }, [sleepTimerEndsAt]);

  useEffect(() => {
    if (!sleepMenuOpen) return;
    function handleClickOutside(event: MouseEvent) {
      if (sleepMenuRef.current && !sleepMenuRef.current.contains(event.target as Node)) {
        setSleepMenuOpen(false);
      }
    }
    document.addEventListener('mousedown', handleClickOutside);
    return () => document.removeEventListener('mousedown', handleClickOutside);
  }, [sleepMenuOpen]);

  function beginScrub() {
    if (duration <= 0) {
      return;
    }

    setIsScrubbing(true);
    setScrubPositionMs(displayPositionMs);
  }

  function updateScrub(nextPositionMs: number) {
    const clampedPosition = clampPosition(nextPositionMs, duration);
    setScrubPositionMs(clampedPosition);
    setPreviewPositionMs(clampedPosition);
  }

  function commitScrub(nextPositionMs?: number) {
    isScrubbingRef.current = false;
    if (duration <= 0) {
      setIsScrubbing(false);
      setScrubPositionMs(null);
      return;
    }

    const resolvedPosition = clampPosition(
      nextPositionMs ?? scrubPositionMs ?? livePositionMs,
      duration,
    );

    setIsScrubbing(false);
    setScrubPositionMs(null);

    if (Math.abs(resolvedPosition - livePositionMs) >= 250) {
      void onSeek(resolvedPosition);
    }
  }

  function handlePreviewMove(clientX: number) {
    if (duration <= 0 || !progressRef.current) {
      return;
    }

    const bounds = progressRef.current.getBoundingClientRect();
    if (bounds.width <= 0) {
      return;
    }

    const ratio = Math.min(Math.max(0, (clientX - bounds.left) / bounds.width), 1);
    setPreviewPositionMs(Math.round(duration * ratio));
  }

  function handlePreviewLeave() {
    if (!isScrubbing) {
      setPreviewPositionMs(null);
    }
  }

  return (
    <section className="player-bar">
      <div className="player-bar__identity">
        <div
          className="player-bar__identity-trigger"
          onClick={() => onTogglePlayerPane?.()}
          onKeyDown={(event) => {
            if (!onTogglePlayerPane) return;
            if (event.key === 'Enter' || event.key === ' ') {
              event.preventDefault();
              onTogglePlayerPane();
            }
          }}
          role={onTogglePlayerPane ? 'button' : undefined}
          style={{
            display: 'contents',
            cursor: onTogglePlayerPane ? 'pointer' : 'default',
          }}
          tabIndex={onTogglePlayerPane ? 0 : undefined}
          title={onTogglePlayerPane ? (isPlayerPaneActive ? 'Close player view' : 'Open player view') : undefined}
        >
          {art ? (
            <img
              alt=""
              className="player-bar__art player-bar__art-image"
              loading="lazy"
              decoding="async"
              onMouseEnter={() => setShowArtPopup(true)}
              onMouseLeave={() => setShowArtPopup(false)}
              src={art}
            />
          ) : (
            <div className="player-bar__art player-bar__art--empty">
              <svg
                aria-hidden="true"
                fill="none"
                height="20"
                stroke="currentColor"
                strokeLinecap="round"
                strokeLinejoin="round"
                strokeWidth="1.75"
                viewBox="0 0 24 24"
                width="20"
              >
                <circle cx="12" cy="12" r="10" />
                <circle cx="12" cy="12" r="4" />
                <circle cx="12" cy="12" fill="currentColor" r="1.5" />
              </svg>
            </div>
          )}
          <div className="player-bar__meta">
            <div className="player-bar__title-row">
              <HoverScrollText className="player-bar__title" speed={42} text={title} />
              {playback.status === 'buffering' ? (
                <span className="player-bar__buffering-badge">
                  Buffering
                </span>
              ) : null}
            </div>
            <HoverScrollText className="player-bar__subtitle" speed={34} text={subtitle} />
          </div>
        </div>
        {currentTrack && (
          <div className="player-bar__rating">
            <button
              aria-label="Favorite track"
              className={`ghost-button player-bar__rating-button player-bar__rating-button--up${
                isFavorited ? ' player-bar__rating-button--active' : ''
              }`}
              onClick={onFavorite}
              type="button"
            >
              <ThumbUpIcon active={isFavorited} />
            </button>
            <button
              aria-label="Remove favorite"
              className="ghost-button player-bar__rating-button player-bar__rating-button--down"
              disabled={!isFavorited}
              onClick={onUnfavorite}
              type="button"
            >
              <ThumbDownIcon />
            </button>
          </div>
        )}
      </div>

      <div className="player-bar__transport">
        <div className="player-bar__controls">
          <button
            aria-label="Previous track"
            className="ghost-button player-bar__control-button"
            disabled={!hasPrevious}
            onClick={onPrevious}
            type="button"
          >
            <PreviousIcon />
          </button>
          {playback.status === 'buffering' ? (
            <button
              aria-label="Buffering"
              className="player-bar__control-button player-bar__control-button--primary"
              onClick={onStop}
              style={{ opacity: 0.9 }}
              title="Buffering remote track... Click to cancel"
              type="button"
            >
              <span
                style={{
                  display: 'inline-block',
                  width: '14px',
                  height: '14px',
                  border: '2px solid currentColor',
                  borderRightColor: 'transparent',
                  borderRadius: '50%',
                  animation: 'spin 0.8s linear infinite',
                }}
              />
            </button>
          ) : isPlaying ? (
            <button
              aria-label="Stop"
              className="player-bar__control-button player-bar__control-button--primary"
              onClick={onStop}
              type="button"
            >
              <StopIcon />
            </button>
          ) : (
            <button
              aria-label="Play"
              className="player-bar__control-button player-bar__control-button--primary"
              onClick={onPlay}
              type="button"
            >
              <PlayIcon />
            </button>
          )}
          <button
            aria-label="Next track"
            className="ghost-button player-bar__control-button"
            disabled={!hasNext}
            onClick={onNext}
            type="button"
          >
            <NextIcon />
          </button>
        </div>

        <div className="player-bar__timeline">
          <span>{formatDuration(displayPositionMs)}</span>
          <div className="player-progress-stack">
            <div
              className={`player-progress${!isMobileOrTablet && trackWaveformPeaks ? ' player-progress--waveform' : ''}`}
              onPointerLeave={handlePreviewLeave}
              onPointerMove={(event) => handlePreviewMove(event.clientX)}
              ref={progressRef}
            >
              {!isMobileOrTablet && trackWaveformPeaks ? (
                <>
                  <PlayerBarWaveformSvg
                    peaks={trackWaveformPeaks}
                    progress={progress}
                  />
                  <div
                    aria-hidden="true"
                    className="player-progress__playhead"
                    style={{ left: `${progress}%` }}
                  />
                </>
              ) : (
                <div className="player-progress__fill" style={{ width: `${progress}%` }} />
              )}
              {previewMs !== null ? (
                <div
                  className="player-progress__preview"
                  style={{ left: `${previewProgress}%` }}
                >
                  {formatDuration(previewMs)}
                </div>
              ) : null}
              <input
                aria-label="Seek playback position"
                className="player-progress__range"
                disabled={duration <= 0}
                max={duration || 1}
                min={0}
                onBlur={(event) => {
                  if (isScrubbing) {
                    commitScrub(Number(event.currentTarget.value));
                  }
                }}
                onChange={(event) => {
                  updateScrub(Number(event.currentTarget.value));
                }}
                onKeyDown={() => beginScrub()}
                onKeyUp={(event) => {
                  updateScrub(Number(event.currentTarget.value));
                  commitScrub(Number(event.currentTarget.value));
                }}
                onPointerDown={(event) => {
                  beginScrub();
                  handlePreviewMove(event.clientX);
                }}
                onPointerCancel={() => {
                  setIsScrubbing(false);
                  setScrubPositionMs(null);
                  setPreviewPositionMs(null);
                }}
                onPointerUp={(event) => {
                  updateScrub(Number(event.currentTarget.value));
                  handlePreviewMove(event.clientX);
                  commitScrub(Number(event.currentTarget.value));
                }}
                step={Math.max(100, Math.round(duration / 1000))}
                type="range"
                value={duration > 0 ? displayPositionMs : 0}
              />
            </div>
            {trackTonality && trackTonality.segments.length > 0 && tonalityDurationMs > 0 ? (
              <div aria-hidden="true" className="player-bar__tonality-ribbon">
                {trackTonality.segments.map((seg, idx) => (
                  <span
                    className={`player-bar__tonality-seg ${tonalityCategoryClass(seg.category, seg.key?.mode)}`}
                    key={`${seg.startMs}-${idx}`}
                    style={{
                      width: `${Math.max(0.5, ((seg.endMs - seg.startMs) / tonalityDurationMs) * 100)}%`,
                    }}
                  />
                ))}
              </div>
            ) : null}
          </div>
          <span>{formatDuration(duration)}</span>
        </div>
      </div>

      <div className="player-bar__facts">
        {tonalityMode !== 'none' && trackTonality && (activeTonalitySeg || trackTonality.homeKey || trackTonality.status === 'analyzing') ? (
          <button
            className={`tonality-pill tonality-pill--button player-bar__tonality-pill ${
              activeTonalitySeg
                ? tonalityCategoryClass(activeTonalitySeg.category, activeTonalitySeg.key?.mode)
                : tonalityCategoryClass('home', trackTonality.homeKey?.mode)
            }`}
            onClick={() => onOpenTonality?.()}
            title={tonalityPillTooltip}
            type="button"
          >
            <span className="tonality-pill__dot" />
            <span>
              {activeTonalitySeg
                ? (activeTonalitySeg.key?.shortLabel ?? 'Chrom.')
                : (trackTonality.homeKey?.shortLabel ?? 'Key…')}
            </span>
            {activeTonalitySeg && activeTonalitySeg.romanNumeral !== '—' ? (
              <span className="tonality-pill__rel">· {activeTonalitySeg.romanNumeral}</span>
            ) : null}
          </button>
        ) : null}

        {!isMobileOrTablet && onOpenVisualizer ? (
          <button
            aria-label="Open desktop visualizer"
            className={`ghost-button player-bar__visualizer-button${isVisualizerOpen ? ' player-bar__visualizer-button--active' : ''}`}
            onClick={(e) => {
              e.stopPropagation();
              onOpenVisualizer();
            }}
            title="Open Visualizer in Player view"
            type="button"
          >
            <VisualizerWaveIcon />
          </button>
        ) : null}

        {!isMobileOrTablet ? (
          <label
            className="player-bar__volume"
            htmlFor="player-volume-range"
            title={`In-app volume for ${outputDeviceName} (remembered per output device)`}
          >
            <VolumeIcon muted={draftVolumePercent === 0} />
            <input
              aria-label="Playback volume"
              className="player-bar__volume-range"
              id="player-volume-range"
              max={100}
              min={0}
              onChange={(event) => {
                const nextVolumePercent = Number(event.target.value);
                setDraftVolumePercent(nextVolumePercent);
                void onVolumeChange(nextVolumePercent / 100);
              }}
              step={1}
              type="range"
              value={draftVolumePercent}
            />
            <span>{draftVolumePercent}%</span>
          </label>
        ) : null}

        <div className="player-bar__device player-bar__device--source">
          <span>Source</span>
          <strong>{formatDetails}</strong>
        </div>

        <div className="player-bar__device player-bar__device--output">
          <span>Output</span>
          <strong title={playback.outputDevice.name}>{outputDeviceName}</strong>
          <small>{outputMode}</small>
        </div>

        <div className="player-bar__sleep-timer" ref={sleepMenuRef}>
          <button
            aria-expanded={sleepMenuOpen}
            aria-haspopup="true"
            aria-label={sleepTimerEndsAt !== null ? `Sleep timer active: ${formatSleepRemaining(sleepRemainingMs)} remaining` : 'Set sleep timer'}
            className={`ghost-button player-bar__sleep-button${sleepTimerEndsAt !== null ? ' player-bar__sleep-button--active' : ''}`}
            onClick={() => setSleepMenuOpen((prev) => !prev)}
            type="button"
          >
            <MoonIcon />
            {sleepRemainingMs !== null && (
              <span className="player-bar__sleep-remaining">{formatSleepRemaining(sleepRemainingMs)}</span>
            )}
          </button>
          {sleepMenuOpen && (
            <div className="player-bar__sleep-menu" role="menu">
              {SLEEP_TIMER_PRESETS_MINUTES.map((minutes) => (
                <button
                  className="player-bar__sleep-menu-item"
                  key={minutes}
                  onClick={() => {
                    setSleepTimerEndsAt(Date.now() + minutes * 60 * 1000);
                    setSleepMenuOpen(false);
                  }}
                  role="menuitem"
                  type="button"
                >
                  {minutes} min
                </button>
              ))}
              {sleepTimerEndsAt !== null && (
                <button
                  className="player-bar__sleep-menu-item player-bar__sleep-menu-item--cancel"
                  onClick={() => {
                    setSleepTimerEndsAt(null);
                    setSleepMenuOpen(false);
                  }}
                  role="menuitem"
                  type="button"
                >
                  Cancel timer
                </button>
              )}
            </div>
          )}
        </div>

        {onTogglePlayerPane ? (
          <button
            aria-label={isPlayerPaneActive ? 'Close player view' : 'Open player view'}
            className={`ghost-button player-bar__player-toggle-button${isPlayerPaneActive ? ' player-bar__player-toggle-button--active' : ''}`}
            onClick={(e) => {
              e.stopPropagation();
              onTogglePlayerPane();
            }}
            title={isPlayerPaneActive ? 'Close player view (Esc)' : 'Open player view'}
            type="button"
          >
            {isPlayerPaneActive ? <ChevronDownIcon size={15} /> : <PlayerToggleIcon size={15} />}
            <span className="player-bar__player-toggle-label">{isPlayerPaneActive ? 'Close' : 'Player'}</span>
          </button>
        ) : null}
      </div>

      {art && (
        <div
          className={`player-bar__art-popup${
            showArtPopup ? ' player-bar__art-popup--visible' : ''
          }`}
        >
          <img
            alt="Album art original size"
            className="player-bar__art-popup-image"
            src={art}
          />
        </div>
      )}
    </section>
  );
}

function buildFormatDetails(track: ScannedTrack | null): string {
  if (!track) {
    return '—';
  }

  const parts: string[] = [];

  if (track.audio.bitDepth) {
    parts.push(`${track.audio.bitDepth}b`);
  }

  if (track.audio.sampleRate) {
    parts.push(formatSampleRate(track.audio.sampleRate));
  }

  return parts.join('-') || '—';
}

function formatSampleRate(sampleRate: number): string {
  if (sampleRate >= 1000) {
    const kilohertz = sampleRate / 1000;
    return `${Number.isInteger(kilohertz) ? kilohertz : kilohertz.toFixed(1)}kHz`;
  }

  return `${sampleRate}Hz`;
}

function buildPlayerTitle(
  playback: PlaybackSnapshot,
  track: ScannedTrack | null,
): string {
  const trackTitle =
    (track ? joinField(track, 'title') : '') ||
    playback.currentTrack?.title ||
    'Nothing queued';
  const albumTitle = firstMappedValue(track, 'album');

  if (!albumTitle || sameDisplayValue(albumTitle, trackTitle)) {
    return trackTitle;
  }

  return `${albumTitle} - ${trackTitle}`;
}

function buildPlayerCredits(
  playback: PlaybackSnapshot,
  track: ScannedTrack | null,
): string {
  const credits = dedupeDisplayValues([
    ...mappedValues(track, 'conductor'),
    ...mappedValues(track, 'ensemble'),
    ...mappedValues(track, 'soloist'),
    ...mappedValues(track, 'composer'),
  ]);

  if (credits.length > 0) {
    return credits.join(' • ');
  }

  return buildPlayerSubtitle(playback);
}

function firstMappedValue(track: ScannedTrack | null, key: string): string | null {
  const value = track?.mappedFields[key]?.find((entry) => entry.trim().length > 0) ?? null;
  return value?.trim() ?? null;
}

function mappedValues(track: ScannedTrack | null, key: string): string[] {
  return (track?.mappedFields[key] ?? [])
    .map((value) => value.trim())
    .filter(Boolean);
}

function dedupeDisplayValues(values: string[]): string[] {
  const deduped: string[] = [];

  for (const value of values) {
    if (!deduped.some((entry) => sameDisplayValue(entry, value))) {
      deduped.push(value);
    }
  }

  return deduped;
}

function sameDisplayValue(left: string, right: string): boolean {
  return left.localeCompare(right, undefined, { sensitivity: 'accent' }) === 0;
}

function formatOutputDeviceName(name: string): string {
  const parentheticalSuffix = name.match(/^[^(]+?\((.+)\)\s*$/);
  if (parentheticalSuffix) {
    return parentheticalSuffix[1].trim();
  }

  return name;
}

function formatOutputMode(backend: string): string {
  return backend.replace(/^rodio\s*\/\s*/i, '').trim() || 'Output unavailable';
}

function clampPosition(positionMs: number, durationMs: number): number {
  return Math.min(Math.max(0, Math.round(positionMs)), durationMs);
}

function clampUnitVolume(volume: number): number {
  if (!Number.isFinite(volume)) {
    return 1;
  }

  return Math.min(Math.max(volume, 0), 1);
}

function formatSleepRemaining(ms: number | null): string {
  if (ms === null) return '';
  const totalSeconds = Math.ceil(ms / 1000);
  const hours = Math.floor(totalSeconds / 3600);
  const minutes = Math.floor((totalSeconds % 3600) / 60);
  const seconds = totalSeconds % 60;
  if (hours > 0) {
    return `${hours}:${String(minutes).padStart(2, '0')}:${String(seconds).padStart(2, '0')}`;
  }
  return `${String(minutes).padStart(2, '0')}:${String(seconds).padStart(2, '0')}`;
}

function PlayIcon() {
  return (
    <svg
      aria-hidden="true"
      className="player-bar__control-icon player-bar__control-icon--play"
      viewBox="0 0 24 24"
    >
      <path d="M7.25 5.6c0-1.03 1.12-1.67 2.01-1.14l9.13 5.52a1.32 1.32 0 0 1 0 2.24l-9.13 5.52a1.32 1.32 0 0 1-2.01-1.14V5.6Z" />
    </svg>
  );
}

function StopIcon() {
  return (
    <svg
      aria-hidden="true"
      className="player-bar__control-icon player-bar__control-icon--stop"
      viewBox="0 0 24 24"
    >
      <rect height="11" rx="1.2" width="11" x="6.5" y="6.5" />
    </svg>
  );
}

function PreviousIcon() {
  return (
    <svg
      aria-hidden="true"
      className="player-bar__control-icon player-bar__control-icon--previous"
      viewBox="0 0 24 24"
    >
      <rect height="13" rx="1.1" width="2.8" x="4.75" y="5.5" />
      <path d="M17.95 6.08c.82-.54 1.93.05 1.93 1.04v9.76c0 .99-1.11 1.58-1.93 1.04l-6.93-4.88a1.25 1.25 0 0 1 0-2.08l6.93-4.88Z" />
    </svg>
  );
}

function NextIcon() {
  return (
    <svg
      aria-hidden="true"
      className="player-bar__control-icon player-bar__control-icon--next"
      viewBox="0 0 24 24"
    >
      <path d="M6.05 6.08c-.82-.54-1.93.05-1.93 1.04v9.76c0 .99 1.11 1.58 1.93 1.04l6.93-4.88a1.25 1.25 0 0 0 0-2.08L6.05 6.08Z" />
      <rect height="13" rx="1.1" width="2.8" x="16.45" y="5.5" />
    </svg>
  );
}

function VolumeIcon({ muted }: { muted: boolean }) {
  return (
    <svg
      aria-hidden="true"
      className="player-bar__volume-icon"
      viewBox="0 0 24 24"
    >
      <path d="M4.8 9.15a1 1 0 0 1 1-1h3.1l4.03-3.42a1 1 0 0 1 1.65.76v13.02a1 1 0 0 1-1.65.76L8.9 15.85H5.8a1 1 0 0 1-1-1V9.15Z" />
      {muted ? (
        <path d="M17.1 8.1a1 1 0 0 1 1.41 0L20 9.6l1.49-1.5a1 1 0 1 1 1.41 1.42L21.42 11l1.48 1.49a1 1 0 0 1-1.41 1.41L20 12.42l-1.49 1.48a1 1 0 0 1-1.41-1.41L18.58 11 17.1 9.51a1 1 0 0 1 0-1.41Z" />
      ) : (
        <path d="M17.42 8.05a1 1 0 0 1 1.4.12 5.38 5.38 0 0 1 0 7.66 1 1 0 1 1-1.52-1.3 3.38 3.38 0 0 0 0-5.06 1 1 0 0 1 .12-1.42Zm2.9-2.63a1 1 0 0 1 1.4.12 9.83 9.83 0 0 1 0 13.92 1 1 0 0 1-1.53-1.29 7.83 7.83 0 0 0 0-11.34 1 1 0 0 1 .13-1.41Z" />
      )}
    </svg>
  );
}

function MoonIcon() {
  return (
    <svg
      aria-hidden="true"
      className="player-bar__sleep-icon"
      viewBox="0 0 24 24"
    >
      <path d="M12.1 3a9 9 0 1 0 9 9 7 7 0 0 1-9-9Z" />
    </svg>
  );
}

function ThumbUpIcon({ active }: { active: boolean }) {
  return (
    <svg
      aria-hidden="true"
      className="player-bar__rating-icon"
      viewBox="0 0 24 24"
      fill={active ? 'currentColor' : 'none'}
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
    >
      <path d="M14 9V5a3 3 0 0 0-3-3l-4 9v11h11.28a2 2 0 0 0 2-1.7l1.38-9a2 2 0 0 0-2-2.3zM7 22H4a2 2 0 0 1-2-2v-7a2 2 0 0 1 2-2h3" />
    </svg>
  );
}

function ThumbDownIcon() {
  return (
    <svg
      aria-hidden="true"
      className="player-bar__rating-icon"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
    >
      <path d="M10 15v4a3 3 0 0 0 3 3l4-9V2H5.72a2 2 0 0 0-2 1.7l-1.38 9a2 2 0 0 0 2 2.3zm7-13h3a2 2 0 0 1 2 2v7a2 2 0 0 1-2 2h-3" />
    </svg>
  );
}

function PlayerBarWaveformSvg({
  peaks,
  progress,
}: {
  peaks: number[];
  progress: number;
}) {
  const pathData = useMemo(() => {
    const count = peaks.length;
    if (count === 0) return '';
    const height = 16;
    const step = 1000 / count;
    const barW = Math.max(2.2, step * 0.68);
    const parts: string[] = new Array(count);
    for (let i = 0; i < count; i += 1) {
      const amp = Math.max(0.1, (peaks[i] ?? 0) / 255);
      const h = Math.max(1.6, amp * (height - 1.5));
      const x = (i * step + (step - barW) * 0.5).toFixed(1);
      const y = (height - h).toFixed(1);
      parts[i] = `M${x} ${height}V${y}h${barW.toFixed(1)}V${height}Z`;
    }
    return parts.join('');
  }, [peaks]);

  const clampedProgress = Math.max(0, Math.min(100, progress));

  return (
    <div aria-hidden="true" className="player-progress__waveform">
      <svg
        className="player-progress__waveform-svg player-progress__waveform-svg--base"
        preserveAspectRatio="none"
        viewBox="0 0 1000 16"
      >
        <path d={pathData} />
      </svg>
      <svg
        className="player-progress__waveform-svg player-progress__waveform-svg--played"
        preserveAspectRatio="none"
        style={{ clipPath: `inset(0 ${(100 - clampedProgress).toFixed(3)}% 0 0)` }}
        viewBox="0 0 1000 16"
      >
        <path d={pathData} />
      </svg>
    </div>
  );
}

function VisualizerWaveIcon() {
  return (
    <svg
      aria-hidden="true"
      className="player-bar__visualizer-icon"
      fill="none"
      height="15"
      viewBox="0 0 16 16"
      width="15"
    >
      <path
        d="M2 10.5V5.5M5 12.5V3.5M8 14V2M11 11.5V4.5M14 9.5V6.5"
        stroke="currentColor"
        strokeLinecap="round"
        strokeWidth="1.6"
      />
    </svg>
  );
}
