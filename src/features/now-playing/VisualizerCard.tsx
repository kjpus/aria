import { useEffect, useRef, useState } from 'react';
import { EmptyArtPlaceholder } from '../../components/Icons';
import { SectionCard } from '../../components/SectionCard';
import { usePlaybackPositionMs } from '../../lib/playback-position';
import { formatDuration } from '../library/view-models';
import {
  findActiveTonalitySegment,
  tonalityCategoryClass,
} from './TonalityAnalysisCard';
import { VisualizerCanvas, isVisualizerStubMode } from './VisualizerCanvas';
import type {
  PlaybackSnapshot,
  TonalityAnalysisMode,
  TonalitySnapshot,
  VisualizerMode,
} from '../../types/aria';

type VisualizerModeOption = {
  id: VisualizerMode;
  label: string;
  stub?: boolean;
};

const VISUALIZER_MODES: readonly VisualizerModeOption[] = [
  { id: 'spectrum', label: 'Spectrum' },
  { id: 'spectrogram', label: 'Spectrogram' },
  { id: 'soundstage', label: 'Soundstage', stub: true },
  { id: 'halo', label: 'Halo', stub: true },
];

type VisualizerCardProps = {
  mode: VisualizerMode;
  collapsed: boolean;
  isTheaterOpen: boolean;
  playback: PlaybackSnapshot;
  trackId: string | null;
  title: string;
  work: string;
  credits: string;
  artSrc: string | null;
  durationMs: number;
  tonalityMode?: TonalityAnalysisMode;
  tonality?: TonalitySnapshot | null;
  onModeChange: (mode: VisualizerMode) => void;
  onCollapsedChange: (collapsed: boolean) => void;
  onTheaterOpenChange: (open: boolean) => void;
  onPlay?: () => void;
  onStop?: () => void;
  onPrevious?: () => void;
  onNext?: () => void;
};

export function VisualizerCard({
  mode,
  collapsed,
  isTheaterOpen,
  playback,
  trackId,
  title,
  work,
  credits,
  artSrc,
  durationMs,
  tonalityMode = 'simple',
  tonality = null,
  onModeChange,
  onCollapsedChange,
  onTheaterOpenChange,
  onPlay,
  onStop,
  onPrevious,
  onNext,
}: VisualizerCardProps) {
  const [isMotionPaused, setIsMotionPaused] = useState(false);
  const dialogRef = useRef<HTMLDialogElement>(null);
  const isPlaying = playback.status === 'playing';
  const isStub = isVisualizerStubMode(mode);

  // Sync native <dialog> top-layer modal open/close cleanly (Modern Web Guidance)
  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) {
      return;
    }
    if (isTheaterOpen) {
      if (!dialog.open) {
        dialog.showModal();
      }
    } else if (dialog.open) {
      dialog.close();
    }
  }, [isTheaterOpen]);

  const modeTabs = (
    <div
      aria-label="Visualizer mode"
      className="visualizer-mode-tabs"
      role="tablist"
    >
      {VISUALIZER_MODES.map((option) => {
        const isActive = mode === option.id;
        return (
          <button
            aria-selected={isActive}
            className={`visualizer-mode-tab${isActive ? ' visualizer-mode-tab--active' : ''}${option.stub ? ' visualizer-mode-tab--stub' : ''}`}
            key={option.id}
            onClick={(event) => {
              event.stopPropagation();
              onModeChange(option.id);
              if (collapsed && !isTheaterOpen) {
                onCollapsedChange(false);
              }
            }}
            role="tab"
            title={option.stub ? `${option.label} (Coming soon)` : option.label}
            type="button"
          >
            <span>{option.label}</span>
            {option.stub ? <span className="visualizer-mode-tab__soon">Soon</span> : null}
          </button>
        );
      })}
    </div>
  );

  const cardActions = (
    <div className="visualizer-card__actions">
      {!collapsed ? modeTabs : null}
      {!collapsed && !isStub ? (
        <button
          className="ghost-button visualizer-card__action-btn"
          onClick={() => setIsMotionPaused((prev) => !prev)}
          title={isMotionPaused ? 'Resume visualizer motion' : 'Pause visualizer motion'}
          type="button"
        >
          {isMotionPaused ? 'Resume' : 'Pause'}
        </button>
      ) : null}
      <button
        className="ghost-button visualizer-card__action-btn"
        onClick={() => onTheaterOpenChange(true)}
        title="Open Concert Hall Theater Mode"
        type="button"
      >
        <TheaterExpandIcon />
        <span>Theater</span>
      </button>
    </div>
  );

  return (
    <>
      <SectionCard
        actions={cardActions}
        collapsed={collapsed}
        collapsible
        onCollapsedChange={onCollapsedChange}
        title="Visualizer"
      >
        {!collapsed && !isTheaterOpen ? (
          <VisualizerCanvas
            isMotionPaused={isMotionPaused}
            isPlaying={isPlaying}
            mode={mode}
            trackId={trackId}
            variant="card"
          />
        ) : null}
      </SectionCard>

      <dialog
        aria-labelledby="visualizer-theater-title"
        className="visualizer-theater-dialog"
        onClose={() => {
          if (dialogRef.current) {
            dialogRef.current.returnValue = '';
          }
          onTheaterOpenChange(false);
        }}
        ref={dialogRef}
      >
        {isTheaterOpen ? (
          <div className="visualizer-theater">
            <header className="visualizer-theater__header">
              <div className="visualizer-theater__track">
                {artSrc ? (
                  <img
                    alt={`${title} artwork`}
                    className="visualizer-theater__art"
                    decoding="async"
                    src={artSrc}
                  />
                ) : (
                  <div className="visualizer-theater__art visualizer-theater__art--empty">
                    <EmptyArtPlaceholder />
                  </div>
                )}
                <div className="visualizer-theater__titles">
                  {work ? <p className="visualizer-theater__work">{work}</p> : null}
                  <h1 className="visualizer-theater__title" id="visualizer-theater-title">
                    {title}
                  </h1>
                  {credits ? <p className="visualizer-theater__credits">{credits}</p> : null}
                </div>
              </div>

              <div className="visualizer-theater__controls">
                {tonalityMode !== 'none' ? (
                  <TheaterTonalityBadge
                    tonality={tonality}
                    trackId={trackId}
                  />
                ) : null}
                {modeTabs}
                {!isStub ? (
                  <button
                    className="ghost-button visualizer-card__action-btn"
                    onClick={() => setIsMotionPaused((prev) => !prev)}
                    type="button"
                  >
                    {isMotionPaused ? 'Resume' : 'Pause'}
                  </button>
                ) : null}
                <button
                  autoFocus
                  className="ghost-button visualizer-theater__close-btn"
                  onClick={() => onTheaterOpenChange(false)}
                  title="Exit Theater Mode (Esc)"
                  type="button"
                >
                  Exit Theater
                </button>
              </div>
            </header>

            <div className="visualizer-theater__body">
              <VisualizerCanvas
                isMotionPaused={isMotionPaused}
                isPlaying={isPlaying}
                mode={mode}
                trackId={trackId}
                variant="theater"
              />
            </div>

            <footer className="visualizer-theater__footer">
              <TheaterTransportBar
                durationMs={durationMs}
                isPlaying={isPlaying}
                onNext={onNext}
                onPlay={onPlay}
                onPrevious={onPrevious}
                onStop={onStop}
                playback={playback}
              />
              <span className="visualizer-theater__hint">Press Esc to exit</span>
            </footer>
          </div>
        ) : null}
      </dialog>
    </>
  );
}

function TheaterTonalityBadge({
  trackId,
  tonality,
}: {
  trackId: string | null;
  tonality: TonalitySnapshot | null;
}) {
  const livePositionMs = usePlaybackPositionMs();
  const trackTonality =
    tonality && trackId && tonality.trackId === trackId ? tonality : null;
  const activeSeg = findActiveTonalitySegment(trackTonality, livePositionMs)?.segment ?? null;

  if (!trackTonality || (!activeSeg && !trackTonality.homeKey)) {
    return null;
  }

  return (
    <span
      className={`tonality-pill ${
        activeSeg ? tonalityCategoryClass(activeSeg.category) : 'tonality-cat--home'
      }`}
    >
      <span className="tonality-pill__dot" />
      <span>
        {activeSeg
          ? (activeSeg.key?.shortLabel ?? 'Chromatic')
          : trackTonality.homeKey?.shortLabel}
      </span>
      {activeSeg && activeSeg.romanNumeral !== '—' ? (
        <span className="tonality-pill__rel">· {activeSeg.romanNumeral}</span>
      ) : null}
    </span>
  );
}

function TheaterTransportBar({
  playback,
  isPlaying,
  durationMs,
  onPrevious,
  onPlay,
  onStop,
  onNext,
}: {
  playback: PlaybackSnapshot;
  isPlaying: boolean;
  durationMs: number;
  onPrevious?: () => void;
  onPlay?: () => void;
  onStop?: () => void;
  onNext?: () => void;
}) {
  const livePositionMs = usePlaybackPositionMs();
  const hasPrevious = (playback.currentQueueIndex ?? 0) > 0 || livePositionMs > 0;
  const hasNext =
    playback.currentQueueIndex !== null &&
    playback.currentQueueIndex + 1 < playback.queue.length;

  return (
    <div className="visualizer-theater__transport">
      <div className="visualizer-theater__transport-buttons">
        <button
          aria-label="Previous track"
          className="ghost-button visualizer-card__action-btn"
          disabled={!hasPrevious || !onPrevious}
          onClick={onPrevious}
          type="button"
        >
          Prev
        </button>
        <button
          aria-label={isPlaying ? 'Stop playback' : 'Play'}
          className="ghost-button visualizer-theater__play-btn"
          onClick={isPlaying ? onStop : onPlay}
          type="button"
        >
          {isPlaying ? 'Stop' : 'Play'}
        </button>
        <button
          aria-label="Next track"
          className="ghost-button visualizer-card__action-btn"
          disabled={!hasNext || !onNext}
          onClick={onNext}
          type="button"
        >
          Next
        </button>
      </div>
      <span className="visualizer-theater__time">
        {formatDuration(livePositionMs)} / {formatDuration(durationMs)}
      </span>
    </div>
  );
}

function TheaterExpandIcon() {
  return (
    <svg aria-hidden="true" fill="none" height="13" viewBox="0 0 16 16" width="13">
      <path
        d="M2.5 6V2.5H6M10 2.5h3.5V6M13.5 10v3.5H10M6 13.5H2.5V10"
        stroke="currentColor"
        strokeLinecap="round"
        strokeLinejoin="round"
        strokeWidth="1.5"
      />
    </svg>
  );
}
