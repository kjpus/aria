import { memo, useDeferredValue, useEffect, useMemo, useRef, useState } from 'react';
import type { MouseEvent as ReactMouseEvent } from 'react';
import { ClearableInput } from '../../components/ClearableInput';
import { ContextMenu } from '../../components/ContextMenu';
import { RefreshIcon } from '../../components/RefreshIcon';
import { SectionCard } from '../../components/SectionCard';
import {
  EmptyArtPlaceholder,
  GridLargeIcon,
  GridMediumIcon,
  GridSmallIcon,
  PlaylistIcon,
  PlaySimpleIcon,
  QueueIcon,
  ShuffleIcon,
  SortIcon,
} from '../../components/Icons';
import { toLocalImageSrc } from '../../lib/runtime';
import {
  compileSearchQuery,
  normalizeSearchText,
  SEARCH_SYNTAX_HINT,
} from '../../lib/search-query';
import type { ScannedTrack } from '../../types/aria';
import type { AlbumGridSize } from '../../lib/ui-preferences';
import { HoverScrollText } from '../albums/HoverScrollText';
import {
  albumIdForTrack,
  buildAlbumCards,
  compareTracksWithinAlbum,
  RANDOM_QUEUE_TRACK_LIMIT,
  type AlbumCardModel,
} from './view-models';

const ALBUM_GRID_VIRTUALIZE_THRESHOLD = 48;
const ALBUM_GRID_OVERSCAN_ROWS = 2;
const ALBUM_GRID_GEOMETRY: Record<AlbumGridSize, { minCardWidth: number; gap: number }> = {
  small: { minCardWidth: 155, gap: 12 },
  medium: { minCardWidth: 210, gap: 16 },
  large: { minCardWidth: 270, gap: 20 },
};

type LibraryPaneProps = {
  tracks: ScannedTrack[];
  selectedAlbumId: string | null;
  filter: string;
  onFilterChange: (value: string) => void;
  sortBy: AlbumSortOption;
  onSortByChange: (value: AlbumSortOption) => void;
  onOpenAlbum: (albumId: string) => void;
  onAddToPlaylist: (albumIds: string[]) => void | Promise<void>;
  onAddToQueue: (albumIds: string[]) => void | Promise<void>;
  onReplaceQueue: (albumIds: string[]) => void | Promise<void>;
  onPlayAlbum: (albumIds: string[]) => void | Promise<void>;
  onPlayTracks?: (tracks: ScannedTrack[]) => void | Promise<void>;
  onAddTracksToQueue?: (tracks: ScannedTrack[]) => void | Promise<void>;
  onAddTracksToPlaylist?: (
    tracks: ScannedTrack[],
    suggestedName?: string,
  ) => void | Promise<void>;
  onRandomPlayTracks?: (tracks: ScannedTrack[]) => void | Promise<void>;
  onGoToDirectory: (albumIds: string[]) => void | Promise<void>;
  onRescanAlbums?: (albumIds: string[]) => void | Promise<void>;
  isRescanningAlbums?: boolean;
  artRefreshVersion?: number;
  onUploadAlbum?: (albumTitle: string, albumId?: string) => void;
  onRefreshRemote?: () => void;
  isSyncingRemote?: boolean;
  remoteStorageOnly?: boolean;
  gridSize?: AlbumGridSize;
  onGridSizeChange?: (size: AlbumGridSize) => void;
};

type AlbumContextMenuState = {
  albumIds: string[];
  anchorX: number;
  anchorY: number;
};

export type AlbumSortOption = 'composer' | 'title' | 'year_desc' | 'year_asc' | 'tracks';

function LibraryPaneImpl({
  tracks,
  selectedAlbumId,
  filter,
  onFilterChange,
  sortBy,
  onSortByChange,
  onOpenAlbum,
  onAddToPlaylist,
  onAddToQueue,
  onReplaceQueue,
  onPlayAlbum,
  onPlayTracks,
  onAddTracksToQueue,
  onAddTracksToPlaylist,
  onRandomPlayTracks,
  onGoToDirectory,
  onRescanAlbums,
  isRescanningAlbums = false,
  artRefreshVersion = 0,
  onUploadAlbum,
  onRefreshRemote,
  isSyncingRemote,
  remoteStorageOnly = false,
  gridSize = 'medium',
  onGridSizeChange,
}: LibraryPaneProps) {
  const deferredFilter = useDeferredValue(filter);
  const [contextMenu, setContextMenu] = useState<AlbumContextMenuState | null>(null);
  const [selectedAlbumIds, setSelectedAlbumIds] = useState<string[]>(
    selectedAlbumId ? [selectedAlbumId] : [],
  );
  const [selectionAnchorId, setSelectionAnchorId] = useState<string | null>(
    selectedAlbumId,
  );
  const [isPlayAllPending, setIsPlayAllPending] = useState(false);
  const [isRandomPlayPending, setIsRandomPlayPending] = useState(false);
  const [isAddToQueuePending, setIsAddToQueuePending] = useState(false);
  const albumGridRef = useRef<HTMLDivElement>(null);
  const firstAlbumCardRef = useRef<HTMLDivElement>(null);
  const [gridViewport, setGridViewport] = useState({
    gridWidth: 0,
    scrollTop: 0,
    viewportHeight: 800,
    gridOffsetTop: 0,
  });
  const [measuredCardHeight, setMeasuredCardHeight] = useState<number | null>(null);

  const albums = useMemo(() => buildAlbumCards(tracks), [tracks]);

  const albumLookup = useMemo(
    () => new Map(albums.map((album) => [album.id, album])),
    [albums],
  );

  const tracksByAlbumId = useMemo(() => {
    const grouped = new Map<string, ScannedTrack[]>();
    for (const track of tracks) {
      const albumId = albumIdForTrack(track);
      const list = grouped.get(albumId);
      if (list) {
        list.push(track);
      } else {
        grouped.set(albumId, [track]);
      }
    }
    for (const albumTracks of grouped.values()) {
      albumTracks.sort(compareTracksWithinAlbum);
    }
    return grouped;
  }, [tracks]);

  const trackSearchFieldsLookup = useMemo(() => {
    const lookup = new Map<string, string[]>();

    for (const track of tracks) {
      const fields = new Set<string>();
      const addField = (value: string) => {
        const trimmed = value.trim();
        if (trimmed) {
          fields.add(normalizeSearchText(trimmed));
        }
      };

      for (const [key, values] of Object.entries(track.mappedFields)) {
        if (key === 'album_path') {
          continue;
        }
        for (const value of values) {
          addField(value);
        }
      }

      const album = albumLookup.get(albumIdForTrack(track));
      if (album) {
        addField(album.title);
        if ((track.mappedFields.year?.length ?? 0) === 0) {
          addField(album.year);
        }
      }

      lookup.set(track.id, Array.from(fields));
    }

    return lookup;
  }, [albumLookup, tracks]);

  const albumSearchFieldsLookup = useMemo(() => {
    const fieldSets = new Map<string, Set<string>>();

    function addField(albumId: string, value: string) {
      const trimmed = value.trim();
      if (!trimmed) {
        return;
      }
      let set = fieldSets.get(albumId);
      if (!set) {
        set = new Set<string>();
        fieldSets.set(albumId, set);
      }
      set.add(normalizeSearchText(trimmed));
    }

    for (const album of albums) {
      addField(album.id, album.title);
      addField(album.id, album.composer);
      addField(album.id, album.credit);
      addField(album.id, album.year);
    }

    for (const track of tracks) {
      const albumId = albumIdForTrack(track);
      for (const [key, values] of Object.entries(track.mappedFields)) {
        if (key === 'album_path') {
          continue;
        }
        for (const value of values) {
          addField(albumId, value);
        }
      }
    }

    const lookup = new Map<string, string[]>();
    for (const [albumId, set] of fieldSets.entries()) {
      lookup.set(albumId, Array.from(set));
    }
    return lookup;
  }, [albums, tracks]);

  const compiledQuery = useMemo(
    () => compileSearchQuery(deferredFilter),
    [deferredFilter],
  );

  const { filteredAlbums, filteredTracks } = useMemo(() => {
    if (compiledQuery.isEmpty) {
      return {
        filteredAlbums: sortAlbumCards(albums, sortBy),
        filteredTracks: tracks,
      };
    }

    const matchedAlbums: AlbumCardModel[] = [];
    const matchedTracksByAlbum = new Map<string, ScannedTrack[]>();

    for (const album of albums) {
      const albumTracks = tracksByAlbumId.get(album.id) ?? [];
      const matchingAlbumTracks = albumTracks.filter((track) =>
        compiledQuery.matchesLowercasedFields(
          trackSearchFieldsLookup.get(track.id) ?? [],
        ),
      );

      if (matchingAlbumTracks.length > 0) {
        matchedAlbums.push(album);
        matchedTracksByAlbum.set(album.id, matchingAlbumTracks);
      } else if (
        compiledQuery.matchesLowercasedFields(
          albumSearchFieldsLookup.get(album.id) ?? [],
        )
      ) {
        // Multi-term query matched across different tracks of the same album.
        matchedAlbums.push(album);
        matchedTracksByAlbum.set(album.id, albumTracks);
      }
    }

    const sortedAlbums = sortAlbumCards(matchedAlbums, sortBy);
    const orderedMatchedTracks: ScannedTrack[] = [];
    for (const album of sortedAlbums) {
      const albumMatches = matchedTracksByAlbum.get(album.id);
      if (albumMatches) {
        orderedMatchedTracks.push(...albumMatches);
      }
    }

    return {
      filteredAlbums: sortedAlbums,
      filteredTracks: orderedMatchedTracks,
    };
  }, [
    albums,
    albumSearchFieldsLookup,
    compiledQuery,
    sortBy,
    tracks,
    tracksByAlbumId,
    trackSearchFieldsLookup,
  ]);

  const selectedAlbumSet = useMemo(
    () => new Set(selectedAlbumIds),
    [selectedAlbumIds],
  );

  const showSearchActionBar = !compiledQuery.isEmpty && filteredTracks.length > 0;
  const randomPlayCount = Math.min(filteredTracks.length, RANDOM_QUEUE_TRACK_LIMIT);

  async function handlePlayAllMatching() {
    if (!onPlayTracks || filteredTracks.length === 0 || isPlayAllPending) {
      return;
    }

    setIsPlayAllPending(true);
    try {
      await onPlayTracks(filteredTracks);
    } finally {
      setIsPlayAllPending(false);
    }
  }

  async function handleRandomPlay() {
    if (!onRandomPlayTracks || filteredTracks.length === 0 || isRandomPlayPending) {
      return;
    }

    setIsRandomPlayPending(true);
    try {
      await onRandomPlayTracks(filteredTracks);
    } finally {
      setIsRandomPlayPending(false);
    }
  }

  async function handleAddAllMatchingToQueue() {
    if (!onAddTracksToQueue || filteredTracks.length === 0 || isAddToQueuePending) {
      return;
    }

    setIsAddToQueuePending(true);
    try {
      await onAddTracksToQueue(filteredTracks);
    } finally {
      setIsAddToQueuePending(false);
    }
  }

  function handleAddAllMatchingToPlaylist() {
    if (!onAddTracksToPlaylist || filteredTracks.length === 0) {
      return;
    }

    void onAddTracksToPlaylist(filteredTracks, filter.trim());
  }

  useEffect(() => {
    if (!selectedAlbumId) {
      return;
    }

    setSelectedAlbumIds((current) =>
      current.includes(selectedAlbumId) ? current : [selectedAlbumId],
    );
    setSelectionAnchorId((current) => current ?? selectedAlbumId);
  }, [selectedAlbumId]);

  useEffect(() => {
    const availableIds = new Set(filteredAlbums.map((album) => album.id));

    setSelectedAlbumIds((current) => {
      const next = current.filter((albumId) => availableIds.has(albumId));
      return stringListsEqual(current, next) ? current : next;
    });

    setSelectionAnchorId((current) =>
      current && availableIds.has(current) ? current : null,
    );
  }, [filteredAlbums]);

  function handleAlbumClick(
    event: ReactMouseEvent<HTMLElement>,
    albumId: string,
  ) {
    const orderedIds = filteredAlbums.map((album) => album.id);

    if (event.shiftKey && selectionAnchorId) {
      const anchorIndex = orderedIds.indexOf(selectionAnchorId);
      const targetIndex = orderedIds.indexOf(albumId);

      if (anchorIndex !== -1 && targetIndex !== -1) {
        const [start, end] =
          anchorIndex < targetIndex
            ? [anchorIndex, targetIndex]
            : [targetIndex, anchorIndex];
        setSelectedAlbumIds(orderedIds.slice(start, end + 1));
        return;
      }
    }

    if (event.ctrlKey || event.metaKey) {
      setSelectedAlbumIds((current) =>
        current.includes(albumId)
          ? current.filter((id) => id !== albumId)
          : [...current, albumId],
      );
      setSelectionAnchorId(albumId);
      return;
    }

    setSelectedAlbumIds([albumId]);
    setSelectionAnchorId(albumId);
    onOpenAlbum(albumId);
  }

  const rescanLocalAlbumCount = useMemo(() => {
    if (!contextMenu) {
      return 0;
    }

    let count = 0;
    for (const albumId of contextMenu.albumIds) {
      const albumTracks = tracksByAlbumId.get(albumId) ?? [];
      if (albumTracks.some((track) => !track.path.startsWith('remote://'))) {
        count += 1;
      }
    }
    return count;
  }, [contextMenu, tracksByAlbumId]);

  function openContextMenu(
    event: ReactMouseEvent<HTMLElement>,
    albumId: string,
  ) {
    event.preventDefault();
    const albumIds = selectedAlbumSet.has(albumId) ? selectedAlbumIds : [albumId];
    if (!selectedAlbumSet.has(albumId)) {
      setSelectedAlbumIds([albumId]);
      setSelectionAnchorId(albumId);
    }
    setContextMenu({
      albumIds,
      anchorX: event.clientX,
      anchorY: event.clientY,
    });
  }

  async function runContextAction(
    action: (albumIds: string[]) => void | Promise<void>,
  ) {
    if (!contextMenu) {
      return;
    }

    const { albumIds } = contextMenu;
    setContextMenu(null);
    await action(albumIds);
  }

  const shouldVirtualize = filteredAlbums.length > ALBUM_GRID_VIRTUALIZE_THRESHOLD;

  useEffect(() => {
    setMeasuredCardHeight(null);
  }, [gridSize]);

  useEffect(() => {
    const gridEl = albumGridRef.current;
    if (!gridEl) {
      return undefined;
    }

    const scrollEl =
      (gridEl.closest('.workspace__content') as HTMLElement | null) ??
      document.documentElement;
    const isDocumentScroll =
      scrollEl === document.documentElement || scrollEl === document.body;

    let rafId: number | null = null;

    const measure = () => {
      rafId = null;
      const gridRect = gridEl.getBoundingClientRect();
      const scrollTop = isDocumentScroll ? window.scrollY : scrollEl.scrollTop;
      const viewportHeight = isDocumentScroll
        ? window.innerHeight
        : scrollEl.clientHeight;
      const scrollTopEdge = isDocumentScroll
        ? 0
        : scrollEl.getBoundingClientRect().top;
      const gridOffsetTop = Math.max(
        0,
        Math.round(gridRect.top - scrollTopEdge + scrollTop),
      );
      const gridWidth = Math.round(gridRect.width);

      setGridViewport((prev) =>
        prev.gridWidth === gridWidth &&
        Math.abs(prev.scrollTop - scrollTop) < 1 &&
        prev.viewportHeight === viewportHeight &&
        Math.abs(prev.gridOffsetTop - gridOffsetTop) < 1
          ? prev
          : { gridWidth, scrollTop, viewportHeight, gridOffsetTop },
      );
    };

    const scheduleMeasure = () => {
      if (rafId !== null) {
        return;
      }
      rafId = window.requestAnimationFrame(measure);
    };

    measure();

    const scrollTarget: EventTarget = isDocumentScroll ? window : scrollEl;
    scrollTarget.addEventListener('scroll', scheduleMeasure, { passive: true });
    window.addEventListener('resize', scheduleMeasure);

    const resizeObserver =
      typeof ResizeObserver !== 'undefined'
        ? new ResizeObserver(scheduleMeasure)
        : null;
    resizeObserver?.observe(gridEl);
    if (!isDocumentScroll) {
      resizeObserver?.observe(scrollEl);
    }

    return () => {
      if (rafId !== null) {
        window.cancelAnimationFrame(rafId);
      }
      scrollTarget.removeEventListener('scroll', scheduleMeasure);
      window.removeEventListener('resize', scheduleMeasure);
      resizeObserver?.disconnect();
    };
  }, [shouldVirtualize, showSearchActionBar]);

  const {
    isVirtualized,
    gridColumns,
    visibleAlbums,
    topSpacerPx,
    bottomSpacerPx,
  } = useMemo(() => {
    if (!shouldVirtualize) {
      return {
        isVirtualized: false,
        gridColumns: 0,
        visibleAlbums: filteredAlbums,
        topSpacerPx: 0,
        bottomSpacerPx: 0,
      };
    }

    const { minCardWidth, gap } = ALBUM_GRID_GEOMETRY[gridSize];
    if (gridViewport.gridWidth <= 0) {
      return {
        isVirtualized: false,
        gridColumns: 0,
        visibleAlbums: filteredAlbums.slice(0, 36),
        topSpacerPx: 0,
        bottomSpacerPx: 0,
      };
    }

    const columns = Math.max(
      1,
      Math.floor((gridViewport.gridWidth + gap) / (minCardWidth + gap)),
    );
    const cardWidth =
      (gridViewport.gridWidth - gap * Math.max(0, columns - 1)) / columns;
    const cardHeight = measuredCardHeight ?? Math.round(cardWidth + 106);
    const rowStride = cardHeight + gap;
    const totalRows = Math.ceil(filteredAlbums.length / columns);
    const maxScroll = Math.max(0, totalRows * rowStride - gridViewport.viewportHeight);
    const relativeScrollTop = Math.min(
      maxScroll,
      Math.max(0, gridViewport.scrollTop - gridViewport.gridOffsetTop),
    );
    const startRow = Math.max(
      0,
      Math.floor(relativeScrollTop / rowStride) - ALBUM_GRID_OVERSCAN_ROWS,
    );
    const endRow = Math.min(
      totalRows,
      Math.ceil((relativeScrollTop + gridViewport.viewportHeight) / rowStride) +
        ALBUM_GRID_OVERSCAN_ROWS,
    );
    const startIndex = startRow * columns;
    const endIndex = Math.min(filteredAlbums.length, endRow * columns);

    return {
      isVirtualized: true,
      gridColumns: columns,
      visibleAlbums: filteredAlbums.slice(startIndex, endIndex),
      topSpacerPx: startRow * rowStride,
      bottomSpacerPx: Math.max(0, totalRows - endRow) * rowStride,
    };
  }, [
    filteredAlbums,
    gridSize,
    gridViewport.gridOffsetTop,
    gridViewport.gridWidth,
    gridViewport.scrollTop,
    gridViewport.viewportHeight,
    measuredCardHeight,
    shouldVirtualize,
  ]);

  useEffect(() => {
    if (!shouldVirtualize) {
      return;
    }
    const cardEl = firstAlbumCardRef.current;
    if (!cardEl) {
      return;
    }
    const nextHeight = Math.round(cardEl.getBoundingClientRect().height);
    if (nextHeight > 40) {
      setMeasuredCardHeight((prev) =>
        prev !== null && Math.abs(prev - nextHeight) <= 1 ? prev : nextHeight,
      );
    }
  }, [shouldVirtualize, gridSize, gridViewport.gridWidth, visibleAlbums.length]);

  return (
    <div className="pane-stack">
      <SectionCard hideHeader>
        <div
          className={`library-toolbar${showSearchActionBar ? ' library-toolbar--with-search-bar' : ''}`}
        >
          <div className="library-toolbar__search">
            <ClearableInput
              className="library-toolbar__input"
              id="album-filter"
              onChange={(e) => onFilterChange(e.target.value)}
              onClear={() => onFilterChange('')}
              placeholder='Filter albums (e.g. beethoven karajan, "no. 9", NOT live, *?...)'
              title={SEARCH_SYNTAX_HINT}
              value={filter}
            />
          </div>

          <div className="library-toolbar__controls">
            <div className="library-toolbar__sort">
              <SortIcon className="library-toolbar__sort-icon" size={14} />
              <select
                aria-label="Sort albums"
                className="library-toolbar__select"
                onChange={(e) => onSortByChange(e.target.value as AlbumSortOption)}
                value={sortBy}
              >
                <option value="composer">Composer (A–Z)</option>
                <option value="title">Album Title (A–Z)</option>
                <option value="year_desc">Year (Newest first)</option>
                <option value="year_asc">Year (Oldest first)</option>
                <option value="tracks">Track Count</option>
              </select>
            </div>

            {onGridSizeChange ? (
              <div aria-label="Album cover size" className="segmented-control segmented-control--compact">
                <button
                  aria-label="Small covers"
                  aria-pressed={gridSize === 'small'}
                  className={gridSize === 'small' ? 'segmented-control__active' : ''}
                  onClick={() => onGridSizeChange('small')}
                  title="Compact covers"
                  type="button"
                >
                  <GridSmallIcon size={14} />
                </button>
                <button
                  aria-label="Medium covers"
                  aria-pressed={gridSize === 'medium'}
                  className={gridSize === 'medium' ? 'segmented-control__active' : ''}
                  onClick={() => onGridSizeChange('medium')}
                  title="Medium covers"
                  type="button"
                >
                  <GridMediumIcon size={14} />
                </button>
                <button
                  aria-label="Large covers"
                  aria-pressed={gridSize === 'large'}
                  className={gridSize === 'large' ? 'segmented-control__active' : ''}
                  onClick={() => onGridSizeChange('large')}
                  title="Large covers"
                  type="button"
                >
                  <GridLargeIcon size={14} />
                </button>
              </div>
            ) : null}

            {onRandomPlayTracks && !showSearchActionBar ? (
              <button
                className="ghost-button library-toolbar__button"
                disabled={filteredTracks.length === 0 || isRandomPlayPending}
                onClick={() => void handleRandomPlay()}
                title={`Replace queue with up to ${RANDOM_QUEUE_TRACK_LIMIT} random tracks from library and start playback`}
                type="button"
              >
                <ShuffleIcon size={14} />
                <span>{isRandomPlayPending ? 'Starting…' : `Random ${RANDOM_QUEUE_TRACK_LIMIT}`}</span>
              </button>
            ) : null}

            {onRefreshRemote ? (
              <button
                className="ghost-button library-toolbar__button"
                disabled={isSyncingRemote}
                onClick={onRefreshRemote}
                title={
                  remoteStorageOnly
                    ? 'Refresh and download library metadata and tracks from remote storage'
                    : 'Sync and upload local library to remote storage'
                }
                type="button"
              >
                <RefreshIcon className={isSyncingRemote ? 'aria-spinning' : ''} />
                <span>
                  {isSyncingRemote
                    ? (remoteStorageOnly ? 'Refreshing...' : 'Syncing...')
                    : (remoteStorageOnly ? 'Refresh' : 'Sync to remote')}
                </span>
              </button>
            ) : null}

            <span className="pane-chip">{filteredAlbums.length} albums</span>
          </div>
        </div>

        {showSearchActionBar ? (
          <div
            aria-label="Search results"
            className="library-search-bar"
            role="region"
          >
            <span className="library-search-bar__summary">
              <strong>{filteredAlbums.length}</strong>{' '}
              {filteredAlbums.length === 1 ? 'album' : 'albums'} ·{' '}
              <strong>{filteredTracks.length}</strong> matching{' '}
              {filteredTracks.length === 1 ? 'track' : 'tracks'}
            </span>
            <div className="library-search-bar__actions">
              {onPlayTracks ? (
                <button
                  className="button--primary library-search-bar__button"
                  disabled={isPlayAllPending}
                  onClick={() => void handlePlayAllMatching()}
                  title={`Replace queue with all ${filteredTracks.length} matching ${filteredTracks.length === 1 ? 'track' : 'tracks'} and start playback`}
                  type="button"
                >
                  <PlaySimpleIcon size={13} />
                  <span>{isPlayAllPending ? 'Starting…' : 'Play all'}</span>
                </button>
              ) : null}

              {onRandomPlayTracks ? (
                <button
                  className="ghost-button library-search-bar__button"
                  disabled={isRandomPlayPending}
                  onClick={() => void handleRandomPlay()}
                  title={`Replace queue with ${randomPlayCount} random matching ${randomPlayCount === 1 ? 'track' : 'tracks'} and start playback`}
                  type="button"
                >
                  <ShuffleIcon size={13} />
                  <span>
                    {isRandomPlayPending ? 'Starting…' : `Random ${randomPlayCount}`}
                  </span>
                </button>
              ) : null}

              {onAddTracksToQueue ? (
                <button
                  className="ghost-button library-search-bar__button"
                  disabled={isAddToQueuePending}
                  onClick={() => void handleAddAllMatchingToQueue()}
                  title={`Append all ${filteredTracks.length} matching ${filteredTracks.length === 1 ? 'track' : 'tracks'} to the queue`}
                  type="button"
                >
                  <QueueIcon size={13} />
                  <span>{isAddToQueuePending ? 'Adding…' : 'Add to queue'}</span>
                </button>
              ) : null}

              {onAddTracksToPlaylist ? (
                <button
                  className="ghost-button library-search-bar__button"
                  onClick={handleAddAllMatchingToPlaylist}
                  title={`Add all ${filteredTracks.length} matching ${filteredTracks.length === 1 ? 'track' : 'tracks'} to a playlist`}
                  type="button"
                >
                  <PlaylistIcon size={13} />
                  <span>Add to playlist…</span>
                </button>
              ) : null}
            </div>
          </div>
        ) : null}

        <div
          className={`album-grid album-grid--${gridSize}`}
          ref={albumGridRef}
          style={
            isVirtualized
              ? {
                  gridTemplateColumns: `repeat(${gridColumns}, minmax(0, 1fr))`,
                  paddingTop: `${topSpacerPx}px`,
                  paddingBottom: `${bottomSpacerPx}px`,
                }
              : undefined
          }
        >
          {filteredAlbums.length === 0 ? (
            <div className="empty-state-card">
              <p className="empty-state">
                {albums.length === 0
                  ? remoteStorageOnly
                    ? 'No remote music found. Click Refresh or configure a remote target in Settings.'
                    : 'No music scanned yet. Go to Settings to add your music folders.'
                  : 'No albums match the current filter.'}
              </p>
            </div>
          ) : (
            visibleAlbums.map((album, visibleIndex) => {
              const baseArt = toLocalImageSrc(album.artPath);
              const art =
                baseArt && artRefreshVersion > 0
                  ? `${baseArt}?v=${artRefreshVersion}`
                  : baseArt;
              const selected = selectedAlbumSet.has(album.id);

              return (
                <div
                  className={`album-card album-card--button${selected ? ' album-card--selected' : ''}`}
                  key={album.id}
                  onClick={(event) => handleAlbumClick(event, album.id)}
                  onContextMenu={(event) => openContextMenu(event, album.id)}
                  onKeyDown={(event) => {
                    if (event.target !== event.currentTarget) return;
                    if (event.key === 'Enter' || event.key === ' ') {
                      event.preventDefault();
                      onOpenAlbum(album.id);
                    }
                  }}
                  ref={visibleIndex === 0 ? firstAlbumCardRef : undefined}
                  role="button"
                  tabIndex={0}
                >
                  <div className="album-card__cover-wrapper">
                    {art ? (
                      <img
                        alt=""
                        className="album-card__art"
                        decoding="async"
                        loading="lazy"
                        src={art}
                      />
                    ) : (
                      <EmptyArtPlaceholder className="album-card__art" />
                    )}
                    <button
                      aria-label={`Play ${album.title}`}
                      className="album-card__quick-play"
                      onClick={(e) => {
                        e.stopPropagation();
                        void onPlayAlbum([album.id]);
                      }}
                      title={`Play ${album.title}`}
                      type="button"
                    >
                      <PlaySimpleIcon size={14} />
                    </button>
                  </div>

                  <div className="album-card__meta">
                    {album.composer ? (
                      <HoverScrollText
                        className="album-card__composer"
                        text={album.composer}
                      />
                    ) : null}
                    <HoverScrollText
                      className="album-card__title"
                      speed={52}
                      text={album.title}
                    />
                    {album.credit ? (
                      <HoverScrollText
                        className="album-card__detail"
                        text={album.credit}
                      />
                    ) : null}
                  </div>
                  <div className="album-card__footer">
                    <span>{album.trackCount} {album.trackCount === 1 ? 'track' : 'tracks'}</span>
                    <span>{album.year || '—'}</span>
                  </div>
                </div>
              );
            })
          )}
        </div>

        {contextMenu ? (
          <ContextMenu
            anchorX={contextMenu.anchorX}
            anchorY={contextMenu.anchorY}
            onClose={() => setContextMenu(null)}
          >
            <button
              onClick={() => void runContextAction(onPlayAlbum)}
              type="button"
            >
              Play album
            </button>
            <button onClick={() => void runContextAction(onAddToQueue)} type="button">
              Add to queue
            </button>
            <button
              onClick={() => void runContextAction(onReplaceQueue)}
              type="button"
            >
              Replace queue
            </button>
            <button
              onClick={() => void runContextAction(onAddToPlaylist)}
              type="button"
            >
              Add to playlist...
            </button>
            {onRescanAlbums && rescanLocalAlbumCount > 0 ? (
              <button
                disabled={isRescanningAlbums}
                onClick={() => void runContextAction(onRescanAlbums)}
                type="button"
              >
                {isRescanningAlbums
                  ? 'Rescanning tags...'
                  : rescanLocalAlbumCount > 1
                    ? `Rescan / import tags (${rescanLocalAlbumCount} albums)`
                    : 'Rescan / import tags'}
              </button>
            ) : null}
            <button
              onClick={() => void runContextAction(onGoToDirectory)}
              type="button"
            >
              Go to directory
            </button>
            {onUploadAlbum && contextMenu.albumIds.length === 1 ? (
              <button
                onClick={() => {
                  const album = albums.find((a) => a.id === contextMenu.albumIds[0]);
                  setContextMenu(null);
                  if (album) {
                    onUploadAlbum(album.title, album.id);
                  }
                }}
                type="button"
              >
                Upload to remote...
              </button>
            ) : null}
          </ContextMenu>
        ) : null}
      </SectionCard>
    </div>
  );
}

export const LibraryPane = memo(LibraryPaneImpl);

function sortAlbumCards(
  albums: readonly AlbumCardModel[],
  sortBy: AlbumSortOption,
): AlbumCardModel[] {
  const list = [...albums];

  switch (sortBy) {
    case 'composer':
      return list.sort((a, b) => {
        const compA = (a.composer || 'ZZZ').toLowerCase();
        const compB = (b.composer || 'ZZZ').toLowerCase();
        if (compA !== compB) return compA.localeCompare(compB);
        return a.title.localeCompare(b.title);
      });
    case 'title':
      return list.sort((a, b) => a.title.localeCompare(b.title));
    case 'year_desc':
      return list.sort((a, b) => {
        const yrA = parseInt(a.year, 10) || 0;
        const yrB = parseInt(b.year, 10) || 0;
        return yrB - yrA;
      });
    case 'year_asc':
      return list.sort((a, b) => {
        const yrA = parseInt(a.year, 10) || 9999;
        const yrB = parseInt(b.year, 10) || 9999;
        return yrA - yrB;
      });
    case 'tracks':
      return list.sort((a, b) => b.trackCount - a.trackCount);
    default:
      return list;
  }
}

function stringListsEqual(left: string[], right: string[]): boolean {
  if (left.length !== right.length) {
    return false;
  }

  for (let index = 0; index < left.length; index += 1) {
    if (left[index] !== right[index]) {
      return false;
    }
  }

  return true;
}
