import { useEffect, useMemo, useState } from 'react';
import { runAiLibraryTask } from '../../lib/aria';
import type {
  AiLibraryResponse,
  AiLibraryTaskMode,
  AiNotesSettings,
  ScannedTrack,
} from '../../types/aria';
import {
  albumTitleForTrack,
  formatDuration,
  joinField,
  trackTitleForTrack,
} from '../library/view-models';

type AiPlaylistDialogProps = {
  aiNotes?: AiNotesSettings;
  tracks: ScannedTrack[];
  onClose: () => void;
  onCreatePlaylist: (name: string, trackIds: string[]) => Promise<void>;
  onPlayTracks: (tracks: ScannedTrack[]) => void | Promise<void>;
  onAddTracksToQueue: (tracks: ScannedTrack[]) => void | Promise<void>;
  onOpenAlbum?: (albumId: string) => void;
};

const PLAYLIST_STARTERS = [
  'Contemplative late-night solo piano and cello works under 45 minutes',
  'Energetic Baroque concertos and orchestral suites for morning focus',
  'Dramatic Romantic symphonic movements with strong brass and strings',
  'Intimate chamber music trios and quartets for an afternoon recital',
];

const QUERY_STARTERS = [
  'Which recordings of Beethoven symphonies do I have, and who conducts them?',
  'Summarize my top composers and highlight any hi-res 24-bit recordings',
  'List all solo cello and violin works with catalog numbers',
  'Compare my recordings of the same work across different conductors',
];

export function AiPlaylistDialog({
  aiNotes,
  tracks,
  onClose,
  onCreatePlaylist,
  onPlayTracks,
  onAddTracksToQueue,
  onOpenAlbum,
}: AiPlaylistDialogProps) {
  const [mode, setMode] = useState<AiLibraryTaskMode>('generate_playlist');
  const [prompt, setPrompt] = useState('');
  const [targetTrackCount, setTargetTrackCount] = useState<string>('12');
  const [maxDurationMinutes, setMaxDurationMinutes] = useState<string>('');
  const [includeRemoteTracks, setIncludeRemoteTracks] = useState(true);
  const [isRunning, setIsRunning] = useState(false);
  const [isSaving, setIsSaving] = useState(false);
  const [errorMessage, setErrorMessage] = useState<string | null>(null);
  const [savedNotice, setSavedNotice] = useState<string | null>(null);
  const [result, setResult] = useState<AiLibraryResponse | null>(null);
  const [playlistNameDraft, setPlaylistNameDraft] = useState('');
  const [selectedIds, setSelectedIds] = useState<Set<string>>(new Set());

  const trackLookup = useMemo(
    () => new Map(tracks.map((track) => [track.id, track])),
    [tracks],
  );

  useEffect(() => {
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && !isRunning) {
        onClose();
      }
    };
    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, [isRunning, onClose]);

  const activeProviderLabel = useMemo(() => {
    if (!aiNotes) {
      return 'Gemini API (configure in Settings → AI)';
    }
    if (aiNotes.transport === 'cli') {
      const cliName = aiNotes.cliProvider === 'gemini' ? 'Gemini CLI' : 'Antigravity CLI';
      const model = aiNotes.cliModel.trim();
      return model ? `${cliName} (${model})` : cliName;
    }
    return `Gemini API (${aiNotes.model || 'gemini-2.5-flash'})`;
  }, [aiNotes]);

  const resolvedPicks = useMemo(() => {
    if (!result) {
      return [];
    }
    return result.picks
      .map((pick) => {
        const track = trackLookup.get(pick.trackId);
        return track ? { pick, track } : null;
      })
      .filter((entry): entry is { pick: AiLibraryResponse['picks'][number]; track: ScannedTrack } => entry !== null);
  }, [result, trackLookup]);

  const selectedTracks = useMemo(
    () =>
      resolvedPicks
        .filter(({ track }) => selectedIds.has(track.id))
        .map(({ track }) => track),
    [resolvedPicks, selectedIds],
  );

  const selectedDurationMs = useMemo(
    () => selectedTracks.reduce((sum, trk) => sum + trk.audio.durationMs, 0),
    [selectedTracks],
  );

  async function handleRun() {
    const trimmed = prompt.trim();
    if (!trimmed) {
      setErrorMessage('Enter a prompt describing the playlist or question.');
      return;
    }

    setIsRunning(true);
    setErrorMessage(null);
    setSavedNotice(null);
    try {
      const parsedCount =
        mode === 'generate_playlist' && targetTrackCount.trim()
          ? Math.max(1, Math.min(100, parseInt(targetTrackCount, 10) || 0))
          : null;
      const parsedDuration =
        mode === 'generate_playlist' && maxDurationMinutes.trim()
          ? Math.max(5, Math.min(600, parseInt(maxDurationMinutes, 10) || 0))
          : null;

      const response = await runAiLibraryTask({
        mode,
        prompt: trimmed,
        targetTrackCount: parsedCount,
        maxDurationMinutes: parsedDuration,
        includeRemoteTracks,
      });

      setResult(response);
      setPlaylistNameDraft(
        response.playlistName?.trim() ||
          (mode === 'generate_playlist' ? 'AI Classical Playlist' : 'AI Library Selection'),
      );
      setSelectedIds(new Set(response.picks.map((p) => p.trackId)));
    } catch (err) {
      setErrorMessage(String(err));
    } finally {
      setIsRunning(false);
    }
  }

  function toggleTrackSelection(trackId: string) {
    setSelectedIds((prev) => {
      const next = new Set(prev);
      if (next.has(trackId)) {
        next.delete(trackId);
      } else {
        next.add(trackId);
      }
      return next;
    });
  }

  async function handleSavePlaylist() {
    const cleanName = playlistNameDraft.trim();
    if (!cleanName) {
      setErrorMessage('Enter a name for the new playlist.');
      return;
    }
    if (selectedTracks.length === 0) {
      setErrorMessage('Select at least one track to save.');
      return;
    }

    setIsSaving(true);
    setErrorMessage(null);
    try {
      await onCreatePlaylist(
        cleanName,
        selectedTracks.map((t) => t.id),
      );
      setSavedNotice(`Saved playlist "${cleanName}" (${selectedTracks.length} tracks).`);
    } catch (err) {
      setErrorMessage(String(err));
    } finally {
      setIsSaving(false);
    }
  }

  const starters = mode === 'generate_playlist' ? PLAYLIST_STARTERS : QUERY_STARTERS;

  return (
    <div
      className="dialog-backdrop"
      onClick={() => {
        if (!isRunning) {
          onClose();
        }
      }}
      role="presentation"
    >
      <div
        aria-labelledby="ai-library-dialog-title"
        aria-modal="true"
        className="dialog-card dialog-card--wide ai-library-dialog"
        onClick={(event) => event.stopPropagation()}
        role="dialog"
      >
        <div className="dialog-card__header">
          <div>
            <p className="section-card__eyebrow">AI Library Assistant</p>
            <h3 id="ai-library-dialog-title">
              {mode === 'generate_playlist' ? 'Generate Playlist with AI' : 'Query Your Library'}
            </h3>
          </div>
          <div className="inline-actions">
            <span className="pane-chip" title="Change provider in Settings → AI Composition Notes">
              {activeProviderLabel}
            </span>
            <button
              className="ghost-button"
              disabled={isRunning}
              onClick={onClose}
              type="button"
            >
              Close
            </button>
          </div>
        </div>

        <div className="ai-library-dialog__toolbar">
          <div aria-label="AI task mode" className="segmented-control">
            <button
              aria-pressed={mode === 'generate_playlist'}
              className={mode === 'generate_playlist' ? 'segmented-control__active' : ''}
              disabled={isRunning}
              onClick={() => {
                setMode('generate_playlist');
                setErrorMessage(null);
              }}
              type="button"
            >
              Generate Playlist
            </button>
            <button
              aria-pressed={mode === 'query'}
              className={mode === 'query' ? 'segmented-control__active' : ''}
              disabled={isRunning}
              onClick={() => {
                setMode('query');
                setErrorMessage(null);
              }}
              type="button"
            >
              Query Library
            </button>
          </div>

          <span className="ai-settings__hint">
            {tracks.length.toLocaleString()} indexed tracks available • Strict ID validation prevents
            hallucinated tracks
          </span>
        </div>

        <div className="ai-prompt-chips" role="group" aria-label="Example prompts">
          {starters.map((example) => (
            <button
              className="ai-prompt-chip"
              disabled={isRunning}
              key={example}
              onClick={() => setPrompt(example)}
              type="button"
            >
              {example}
            </button>
          ))}
        </div>

        <div className="field-stack">
          <label className="field-label" htmlFor="ai-library-prompt">
            {mode === 'generate_playlist'
              ? 'Describe the mood, repertoire, composer, or performers you want'
              : 'Ask a question about your classical catalog'}
          </label>
          <textarea
            disabled={isRunning}
            id="ai-library-prompt"
            onChange={(event) => setPrompt(event.target.value)}
            onKeyDown={(event) => {
              if ((event.ctrlKey || event.metaKey) && event.key === 'Enter' && !isRunning) {
                event.preventDefault();
                void handleRun();
              }
            }}
            placeholder={
              mode === 'generate_playlist'
                ? 'e.g. Build a 50-minute late-Romantic nocturnal program featuring Chopin, Brahms, and Rachmaninoff…'
                : 'e.g. Which Mahler symphonies do I own, and which recordings are 24-bit hi-res?'
            }
            rows={3}
            value={prompt}
          />
        </div>

        <div className="ai-library-dialog__options">
          {mode === 'generate_playlist' ? (
            <>
              <div className="field-stack ai-library-dialog__compact-field">
                <label className="field-label" htmlFor="ai-library-count">
                  Target tracks
                </label>
                <input
                  disabled={isRunning}
                  id="ai-library-count"
                  max={100}
                  min={1}
                  onChange={(event) => setTargetTrackCount(event.target.value)}
                  placeholder="Any"
                  type="number"
                  value={targetTrackCount}
                />
              </div>
              <div className="field-stack ai-library-dialog__compact-field">
                <label className="field-label" htmlFor="ai-library-duration">
                  Max minutes
                </label>
                <input
                  disabled={isRunning}
                  id="ai-library-duration"
                  max={600}
                  min={5}
                  onChange={(event) => setMaxDurationMinutes(event.target.value)}
                  placeholder="Optional"
                  type="number"
                  value={maxDurationMinutes}
                />
              </div>
            </>
          ) : null}

          <label className="checkbox-row ai-library-dialog__checkbox">
            <input
              checked={includeRemoteTracks}
              disabled={isRunning}
              onChange={(event) => setIncludeRemoteTracks(event.target.checked)}
              type="checkbox"
            />
            <span>Include remote library tracks</span>
          </label>

          <div className="ai-library-dialog__submit">
            <button
              disabled={isRunning || prompt.trim().length === 0 || tracks.length === 0}
              onClick={() => void handleRun()}
              type="button"
            >
              {isRunning
                ? mode === 'generate_playlist'
                  ? 'Curating Playlist…'
                  : 'Querying Library…'
                : mode === 'generate_playlist'
                  ? 'Generate Playlist'
                  : 'Run Query'}
            </button>
          </div>
        </div>

        {errorMessage ? <p className="ai-settings__error">{errorMessage}</p> : null}
        {savedNotice ? <p className="ai-settings__status">{savedNotice}</p> : null}

        {result ? (
          <div className="ai-library-dialog__results">
            <div className="ai-library-dialog__answer-card">
              <div className="ai-library-dialog__answer-meta">
                <strong>{result.sourceLabel}</strong>
                <span className="ai-settings__hint">
                  {result.wasPrefiltered
                    ? `Pre-filtered ${result.sentCatalogTracks.toLocaleString()} of ${result.totalCatalogTracks.toLocaleString()} tracks`
                    : `Searched all ${result.totalCatalogTracks.toLocaleString()} tracks`}
                  {result.droppedInvalidIds > 0
                    ? ` • Filtered ${result.droppedInvalidIds} invalid ID(s)`
                    : ''}
                </span>
              </div>
              <p className="ai-library-dialog__answer-text">{result.answer}</p>
            </div>

            {resolvedPicks.length > 0 ? (
              <>
                <div className="ai-library-dialog__save-bar">
                  <input
                    aria-label="New playlist name"
                    onChange={(event) => setPlaylistNameDraft(event.target.value)}
                    placeholder="Playlist name…"
                    type="text"
                    value={playlistNameDraft}
                  />
                  <span className="pane-chip">
                    {selectedTracks.length} / {resolvedPicks.length} selected •{' '}
                    {formatDuration(selectedDurationMs)}
                  </span>
                  <button
                    className="ghost-button"
                    disabled={selectedTracks.length === 0}
                    onClick={() => void onPlayTracks(selectedTracks)}
                    type="button"
                  >
                    Play
                  </button>
                  <button
                    className="ghost-button"
                    disabled={selectedTracks.length === 0}
                    onClick={() => void onAddTracksToQueue(selectedTracks)}
                    type="button"
                  >
                    Queue
                  </button>
                  <button
                    disabled={isSaving || selectedTracks.length === 0}
                    onClick={() => void handleSavePlaylist()}
                    type="button"
                  >
                    {isSaving ? 'Saving…' : 'Save Playlist'}
                  </button>
                </div>

                <div className="ai-library-dialog__track-list">
                  {resolvedPicks.map(({ pick, track }, idx) => {
                    const checked = selectedIds.has(track.id);
                    const composer = joinField(track, 'composer');
                    const album = albumTitleForTrack(track);
                    return (
                      <div
                        className={`ai-library-dialog__track-row${checked ? '' : ' ai-library-dialog__track-row--excluded'}`}
                        key={track.id}
                      >
                        <input
                          aria-label={`Include ${trackTitleForTrack(track)}`}
                          checked={checked}
                          onChange={() => toggleTrackSelection(track.id)}
                          type="checkbox"
                        />
                        <span className="ai-library-dialog__track-index">{idx + 1}</span>
                        <div className="ai-library-dialog__track-main">
                          <div className="ai-library-dialog__track-title">
                            {trackTitleForTrack(track)}
                          </div>
                          <div className="ai-library-dialog__track-meta">
                            {[composer, album].filter(Boolean).join(' • ')}
                          </div>
                          {pick.reason ? (
                            <div className="ai-library-dialog__track-reason">{pick.reason}</div>
                          ) : null}
                        </div>
                        <span className="ai-library-dialog__track-dur">
                          {formatDuration(track.audio.durationMs)}
                        </span>
                      </div>
                    );
                  })}
                </div>
              </>
            ) : result.matchedAlbumIds.length > 0 && onOpenAlbum ? (
              <div className="inline-actions">
                <button
                  className="ghost-button"
                  onClick={() => {
                    onOpenAlbum(result.matchedAlbumIds[0]);
                    onClose();
                  }}
                  type="button"
                >
                  Open First Matched Album
                </button>
              </div>
            ) : null}
          </div>
        ) : null}
      </div>
    </div>
  );
}
