import {
  useDeferredValue,
  useEffect,
  useMemo,
  useRef,
  useState,
  type MouseEvent as ReactMouseEvent,
  type PointerEvent as ReactPointerEvent,
} from 'react';
import { ClearableInput } from '../../components/ClearableInput';
import { ContextMenu } from '../../components/ContextMenu';
import {
  GridLargeIcon,
  GridMediumIcon,
  GridSmallIcon,
  GripVerticalIcon,
} from '../../components/Icons';
import { stringListsEqual } from '../library/track-table-utils';
import { SectionCard } from '../../components/SectionCard';
import { toLocalImageSrc } from '../../lib/runtime';
import {
  compileSearchQuery,
  normalizeSearchText,
  SEARCH_SYNTAX_HINT,
} from '../../lib/search-query';
import type { AlbumGridSize } from '../../lib/ui-preferences';
import type {
  Playlist,
  ScannedTrack,
  TrackSortDirection,
  TrackTableSettings,
} from '../../types/aria';
import {
  albumIdForTrack,
  tracksForPlaylist,
  trackTitleForTrack,
} from '../library/view-models';
import { HoverScrollText } from '../albums/HoverScrollText';
import {
  PLAYLIST_COLUMNS,
  buildPlaylistTrackSearchFields,
  getPlaylistColumnValue,
  nextPlaylistSortState,
  normalizePlaylistSort,
  shuffleItems,
  sortPlaylistRows,
  type PlaylistColumn,
  type PlaylistColumnKey,
} from './playlist-table-utils';

type PlaylistPaneProps = {
  playlists: Playlist[];
  tracks: ScannedTrack[];
  settings: TrackTableSettings;
  selectedPlaylistId: string | null;
  gridSize?: AlbumGridSize;
  onGridSizeChange?: (size: AlbumGridSize) => void;
  onSelectPlaylist: (playlistId: string) => void;
  onTrackTableChange: (settings: TrackTableSettings) => void;
  onRenamePlaylist: (playlistId: string, name: string) => void | Promise<void>;
  onDeletePlaylist: (playlistId: string) => void | Promise<void>;
  onRegeneratePlaylistIcon: (playlistId: string) => void | Promise<void>;
  onExportPlaylist: (playlistId: string) => void | Promise<void>;
  onAddPlaylistToQueue: (playlistId: string) => void | Promise<void>;
  onAddTracksToQueue?: (tracks: ScannedTrack[]) => void | Promise<void>;
  onPlayPlaylist: (playlistId: string) => void | Promise<void>;
  onShufflePlayPlaylist: (playlistId: string) => void | Promise<void>;
  onPlayTracks: (tracks: ScannedTrack[]) => void | Promise<void>;
  onReplaceQueueAndPlayTracks?: (tracks: ScannedTrack[]) => void | Promise<void>;
  onRemoveTracks: (playlistId: string, trackIds: string[]) => void | Promise<void>;
  onReorderTracks: (playlistId: string, trackIds: string[]) => void | Promise<void>;
  onReorderPlaylists?: (playlistIds: string[]) => void | Promise<void>;
  onOpenAlbum: (albumId: string) => void;
  onImportPlaylist: () => void | Promise<void>;
  onOpenAiAssistant?: () => void;
  onUploadPlaylist?: (playlist: Playlist) => void;
};

type PlaylistContextMenuState = {
  playlistId: string;
  x: number;
  y: number;
};

type PlaylistTrackContextMenuState = {
  x: number;
  y: number;
  trackIds: string[];
  primaryTrackId: string;
};

type ResizeState = {
  key: PlaylistColumnKey;
  partnerKey: PlaylistColumnKey;
  startX: number;
  startWidth: number;
  startPartnerWidth: number;
};

export function PlaylistPane({
  playlists,
  tracks,
  settings,
  selectedPlaylistId,
  gridSize = 'medium',
  onGridSizeChange,
  onSelectPlaylist,
  onTrackTableChange,
  onRenamePlaylist,
  onDeletePlaylist,
  onRegeneratePlaylistIcon,
  onExportPlaylist,
  onAddPlaylistToQueue,
  onAddTracksToQueue,
  onPlayPlaylist,
  onShufflePlayPlaylist,
  onPlayTracks,
  onReplaceQueueAndPlayTracks,
  onRemoveTracks,
  onReorderTracks,
  onReorderPlaylists,
  onImportPlaylist,
  onOpenAiAssistant,
  onUploadPlaylist,
}: PlaylistPaneProps) {
  const resizeStateRef = useRef<ResizeState | null>(null);
  const [contextMenu, setContextMenu] = useState<PlaylistContextMenuState | null>(null);
  const [trackContextMenu, setTrackContextMenu] =
    useState<PlaylistTrackContextMenuState | null>(null);
  const [renamePlaylistId, setRenamePlaylistId] = useState<string | null>(null);
  const [renameValue, setRenameValue] = useState('');
  const [confirmDeletePlaylist, setConfirmDeletePlaylist] = useState<Playlist | null>(null);
  const [selectedTrackIds, setSelectedTrackIds] = useState<string[]>([]);
  const [selectionAnchorId, setSelectionAnchorId] = useState<string | null>(null);
  const pointerDragRef = useRef<{
    type: 'track';
    trackId: string;
    idsToDrag: string[];
    previewTitle: string;
    startX: number;
    startY: number;
    isDragging: boolean;
    targetTrackId: string | null;
    targetPosition: 'before' | 'after' | null;
  } | {
    type: 'playlist';
    playlistId: string;
    previewTitle: string;
    startX: number;
    startY: number;
    isDragging: boolean;
    targetPlaylistId: string | null;
    targetPosition: 'before' | 'after' | null;
  } | null>(null);
  const justFinishedDragRef = useRef(false);
  const [activeDrag, setActiveDrag] = useState<{
    type: 'track';
    draggedIds: string[];
    previewTitle: string;
    x: number;
    y: number;
    targetId: string | null;
    position: 'before' | 'after' | null;
  } | {
    type: 'playlist';
    playlistId: string;
    previewTitle: string;
    x: number;
    y: number;
    targetId: string | null;
    position: 'before' | 'after' | null;
  } | null>(null);
  const [columnWidths, setColumnWidths] = useState<Record<string, number>>({});
  const [resizingColumn, setResizingColumn] = useState<string | null>(null);
  const [hasHydrated, setHasHydrated] = useState(false);
  const [playlistFilter, setPlaylistFilter] = useState('');
  const deferredPlaylistFilter = useDeferredValue(playlistFilter);
  const [trackFilter, setTrackFilter] = useState('');
  const deferredTrackFilter = useDeferredValue(trackFilter);
  const [sortKey, setSortKey] = useState<PlaylistColumnKey>('playlist_order');
  const [sortDirection, setSortDirection] = useState<TrackSortDirection>('asc');
  const [isSavingOrder, setIsSavingOrder] = useState(false);

  const columns = PLAYLIST_COLUMNS;
  const visibleColumns = useMemo<PlaylistColumnKey[]>(
    () => columns.map((column) => column.key),
    [columns],
  );
  const normalizedColumnWidths = useMemo(
    () => normalizeColumnWidths(settings, columns),
    [columns, settings],
  );
  const normalizedSort = useMemo(
    () => normalizePlaylistSort(settings),
    [settings.sortDirection, settings.sortKey],
  );
  const columnLookup = useMemo(
    () => new Map(columns.map((column) => [column.key, column])),
    [columns],
  );
  const compiledPlaylistQuery = useMemo(
    () => compileSearchQuery(deferredPlaylistFilter),
    [deferredPlaylistFilter],
  );
  const isPlaylistFiltered = !compiledPlaylistQuery.isEmpty;
  const filteredPlaylists = useMemo(() => {
    if (compiledPlaylistQuery.isEmpty) {
      return playlists;
    }
    return playlists.filter((playlist) =>
      compiledPlaylistQuery.matchesLowercasedFields([
        normalizeSearchText(playlist.name),
      ]),
    );
  }, [compiledPlaylistQuery, playlists]);
  const selectedPlaylist =
    playlists.find((playlist) => playlist.id === selectedPlaylistId) ??
    filteredPlaylists[0] ??
    playlists[0] ??
    null;
  const playlistTracks = useMemo(
    () => (selectedPlaylist ? tracksForPlaylist(tracks, selectedPlaylist) : []),
    [tracks, selectedPlaylist],
  );
  const playlistRows = useMemo(
    () => playlistTracks.map((track, index) => ({ track, order: index + 1 })),
    [playlistTracks],
  );
  const trackSearchFieldsLookup = useMemo(
    () =>
      new Map(
        playlistTracks.map((track) => [
          track.id,
          buildPlaylistTrackSearchFields(track),
        ]),
      ),
    [playlistTracks],
  );
  const compiledTrackQuery = useMemo(
    () => compileSearchQuery(deferredTrackFilter),
    [deferredTrackFilter],
  );
  const isTrackFiltered = !compiledTrackQuery.isEmpty;
  const isCustomSorted =
    sortKey !== 'playlist_order' || sortDirection !== 'asc';
  const canManualReorder = !isCustomSorted && !isTrackFiltered;
  const sortedAllRows = useMemo(
    () => sortPlaylistRows(playlistRows, sortKey, sortDirection),
    [playlistRows, sortDirection, sortKey],
  );
  const displayedRows = useMemo(() => {
    if (compiledTrackQuery.isEmpty) {
      return sortedAllRows;
    }
    return sortedAllRows.filter(({ track }) =>
      compiledTrackQuery.matchesLowercasedFields(
        trackSearchFieldsLookup.get(track.id) ?? [],
      ),
    );
  }, [compiledTrackQuery, sortedAllRows, trackSearchFieldsLookup]);
  const displayedTracks = useMemo(
    () => displayedRows.map((row) => row.track),
    [displayedRows],
  );
  const displayedTrackIdsKey = useMemo(
    () => displayedTracks.map((track) => track.id).join('\u0001'),
    [displayedTracks],
  );
  const selectedTrackSet = useMemo(
    () => new Set(selectedTrackIds),
    [selectedTrackIds],
  );
  const renameTarget =
    playlists.find((playlist) => playlist.id === renamePlaylistId) ?? null;

  useEffect(() => {
    setColumnWidths(normalizedColumnWidths);
    setSortKey(normalizedSort.sortKey);
    setSortDirection(normalizedSort.sortDirection);
    setHasHydrated(true);
  }, [normalizedColumnWidths, normalizedSort.sortDirection, normalizedSort.sortKey]);

  useEffect(() => {
    if (!resizingColumn) {
      return undefined;
    }

    const handlePointerMove = (event: PointerEvent) => {
      const resizeState = resizeStateRef.current;
      if (!resizeState) {
        return;
      }

      const nextWidths = resizeAdjacentColumns(
        resizeState.key,
        resizeState.partnerKey,
        resizeState.startWidth,
        resizeState.startPartnerWidth,
        event.clientX - resizeState.startX,
      );

      setColumnWidths((current) => ({
        ...current,
        ...nextWidths,
      }));
    };

    const handlePointerUp = () => {
      resizeStateRef.current = null;
      setResizingColumn(null);
    };

    window.addEventListener('pointermove', handlePointerMove);
    window.addEventListener('pointerup', handlePointerUp);
    document.body.style.cursor = 'col-resize';
    document.body.style.userSelect = 'none';

    return () => {
      window.removeEventListener('pointermove', handlePointerMove);
      window.removeEventListener('pointerup', handlePointerUp);
      document.body.style.cursor = '';
      document.body.style.userSelect = '';
    };
  }, [resizingColumn]);

  const onTrackTableChangeRef = useRef(onTrackTableChange);
  onTrackTableChangeRef.current = onTrackTableChange;

  useEffect(() => {
    if (!hasHydrated) {
      return undefined;
    }

    if (
      columnWidthsEqual(columnWidths, normalizedColumnWidths) &&
      stringListsEqual(settings.visibleColumns, visibleColumns) &&
      sortKey === normalizedSort.sortKey &&
      sortDirection === normalizedSort.sortDirection
    ) {
      return undefined;
    }

    const timeout = window.setTimeout(() => {
      onTrackTableChangeRef.current({
        ...settings,
        visibleColumns,
        columnWidths,
        sortKey,
        sortDirection,
      });
    }, 200);

    return () => window.clearTimeout(timeout);
  }, [
    columnWidths,
    hasHydrated,
    normalizedColumnWidths,
    normalizedSort.sortDirection,
    normalizedSort.sortKey,
    settings,
    sortDirection,
    sortKey,
    visibleColumns,
  ]);

  useEffect(() => {
    if (!renameTarget) {
      return undefined;
    }

    const closeOnEscape = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        setRenamePlaylistId(null);
      }
    };

    window.addEventListener('keydown', closeOnEscape);
    return () => window.removeEventListener('keydown', closeOnEscape);
  }, [renameTarget]);

  useEffect(() => {
    setTrackFilter('');
  }, [selectedPlaylist?.id]);

  useEffect(() => {
    setSelectedTrackIds((current) => {
      const available = new Set(displayedTracks.map((track) => track.id));
      const next = current.filter((trackId) => available.has(trackId));
      return stringListsEqual(current, next) ? current : next;
    });
    setSelectionAnchorId((current) =>
      current && displayedTracks.some((track) => track.id === current) ? current : null,
    );
    setTrackContextMenu(null);
  }, [selectedPlaylist?.id, displayedTrackIdsKey]);

  function openContextMenu(
    event: ReactMouseEvent<HTMLButtonElement>,
    playlistId: string,
  ) {
    event.preventDefault();
    onSelectPlaylist(playlistId);
    setTrackContextMenu(null);
    setContextMenu({
      playlistId,
      x: event.clientX,
      y: event.clientY,
    });
  }

  async function runPlaylistAction(
    action: (playlistId: string) => void | Promise<void>,
  ) {
    if (!contextMenu) {
      return;
    }

    const { playlistId } = contextMenu;
    setContextMenu(null);
    await action(playlistId);
  }

  function openRenameDialog() {
    if (!contextMenu) {
      return;
    }

    const playlist = playlists.find((item) => item.id === contextMenu.playlistId);
    if (!playlist) {
      return;
    }

    setRenamePlaylistId(playlist.id);
    setRenameValue(playlist.name);
    setContextMenu(null);
  }

  async function handleDeletePlaylist() {
    if (!contextMenu) {
      return;
    }

    const playlist = playlists.find((item) => item.id === contextMenu.playlistId);
    if (!playlist) {
      return;
    }

    setContextMenu(null);
    setConfirmDeletePlaylist(playlist);
  }

  async function handleConfirmDeletePlaylist() {
    if (!confirmDeletePlaylist) {
      return;
    }
    const targetId = confirmDeletePlaylist.id;
    setConfirmDeletePlaylist(null);
    await onDeletePlaylist(targetId);
  }

  function handleColumnSortClick(key: PlaylistColumnKey) {
    const next = nextPlaylistSortState({ sortKey, sortDirection }, key);
    setSortKey(next.sortKey);
    setSortDirection(next.sortDirection);
  }

  function handleResetSort() {
    setSortKey('playlist_order');
    setSortDirection('asc');
  }

  async function handleSaveSortedOrder() {
    if (!selectedPlaylist || !isCustomSorted || isSavingOrder || sortedAllRows.length < 2) {
      return;
    }

    setIsSavingOrder(true);
    try {
      const nextTrackIds = sortedAllRows.map((row) => row.track.id);
      await onReorderTracks(selectedPlaylist.id, nextTrackIds);
      setSortKey('playlist_order');
      setSortDirection('asc');
    } finally {
      setIsSavingOrder(false);
    }
  }

  async function handlePlayDisplayed() {
    if (!selectedPlaylist || displayedTracks.length === 0) {
      return;
    }
    if ((isTrackFiltered || isCustomSorted) && onReplaceQueueAndPlayTracks) {
      await onReplaceQueueAndPlayTracks(displayedTracks);
      return;
    }
    await onPlayPlaylist(selectedPlaylist.id);
  }

  async function handleShufflePlayDisplayed() {
    if (!selectedPlaylist || displayedTracks.length === 0) {
      return;
    }
    if (isTrackFiltered && onReplaceQueueAndPlayTracks) {
      await onReplaceQueueAndPlayTracks(shuffleItems(displayedTracks));
      return;
    }
    await onShufflePlayPlaylist(selectedPlaylist.id);
  }

  async function handleAddDisplayedToQueue() {
    if (!selectedPlaylist || displayedTracks.length === 0) {
      return;
    }
    if ((isTrackFiltered || isCustomSorted) && onAddTracksToQueue) {
      await onAddTracksToQueue(displayedTracks);
      return;
    }
    await onAddPlaylistToQueue(selectedPlaylist.id);
  }

  function handleTrackClick(
    event: ReactMouseEvent<HTMLTableRowElement>,
    trackId: string,
  ) {
    if (justFinishedDragRef.current) {
      return;
    }

    const orderedIds = displayedTracks.map((track) => track.id);

    if (event.shiftKey && selectionAnchorId) {
      const anchorIndex = orderedIds.indexOf(selectionAnchorId);
      const targetIndex = orderedIds.indexOf(trackId);

      if (anchorIndex !== -1 && targetIndex !== -1) {
        const [start, end] =
          anchorIndex < targetIndex
            ? [anchorIndex, targetIndex]
            : [targetIndex, anchorIndex];
        setSelectedTrackIds(orderedIds.slice(start, end + 1));
        return;
      }
    }

    if (event.ctrlKey || event.metaKey) {
      setSelectedTrackIds((current) =>
        current.includes(trackId)
          ? current.filter((id) => id !== trackId)
          : [...current, trackId],
      );
      setSelectionAnchorId(trackId);
      return;
    }

    setSelectedTrackIds((current) =>
      current.length > 1 && current.includes(trackId) ? current : [trackId],
    );
    setSelectionAnchorId(trackId);
  }

  function handleTrackContextMenu(
    event: ReactMouseEvent<HTMLTableRowElement>,
    track: ScannedTrack,
  ) {
    event.preventDefault();
    event.stopPropagation();

    const nextSelectedTrackIds = selectedTrackSet.has(track.id)
      ? selectTrackIdsInOrder(displayedTracks, selectedTrackIds)
      : [track.id];

    if (!selectedTrackSet.has(track.id)) {
      setSelectedTrackIds(nextSelectedTrackIds);
      setSelectionAnchorId(track.id);
    }

    setContextMenu(null);
    setTrackContextMenu({
      x: event.clientX,
      y: event.clientY,
      trackIds: nextSelectedTrackIds,
      primaryTrackId: track.id,
    });
  }

  function handleResizeStart(
    event: ReactPointerEvent<HTMLDivElement>,
    key: PlaylistColumnKey,
    partnerKey: PlaylistColumnKey | null,
  ) {
    event.preventDefault();
    event.stopPropagation();

    if (!partnerKey) {
      return;
    }

    resizeStateRef.current = {
      key,
      partnerKey,
      startX: event.clientX,
      startWidth: columnWidths[key] ?? getDefaultColumnWidth(key),
      startPartnerWidth:
        columnWidths[partnerKey] ?? getDefaultColumnWidth(partnerKey),
    };
    setResizingColumn(key);
  }

  async function runTrackContextAction(
    action: (playlistId: string, trackIds: string[]) => void | Promise<void>,
  ) {
    if (!trackContextMenu || !selectedPlaylist) {
      return;
    }

    const nextTrackIds = selectTrackIdsInOrder(displayedTracks, trackContextMenu.trackIds);
    if (nextTrackIds.length === 0) {
      setTrackContextMenu(null);
      return;
    }

    await action(selectedPlaylist.id, nextTrackIds);
    setTrackContextMenu(null);
  }

  async function submitRenamePlaylist() {
    if (!renameTarget || !renameValue.trim()) {
      return;
    }

    await onRenamePlaylist(renameTarget.id, renameValue);
    setRenamePlaylistId(null);
  }

  useEffect(() => {
    if (!selectedPlaylist || selectedTrackIds.length === 0 || !canManualReorder) {
      return undefined;
    }

    const handleKeyDown = (event: KeyboardEvent) => {
      if (
        event.altKey &&
        (event.key === 'ArrowUp' || event.key === 'ArrowDown')
      ) {
        event.preventDefault();
        const direction = event.key === 'ArrowUp' ? 'up' : 'down';
        const nextTrackIds = moveTrackIds(
          selectedPlaylist.trackIds,
          selectedTrackIds,
          direction,
        );
        if (nextTrackIds) {
          void onReorderTracks(selectedPlaylist.id, nextTrackIds);
        }
      }
    };

    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, [canManualReorder, onReorderTracks, selectedPlaylist, selectedTrackIds]);

  const isSelectionAtTop = useMemo(() => {
    if (!selectedPlaylist || !trackContextMenu) return true;
    const indices = trackContextMenu.trackIds.map((id) =>
      selectedPlaylist.trackIds.indexOf(id),
    );
    return indices.includes(0);
  }, [selectedPlaylist, trackContextMenu]);

  const isSelectionAtBottom = useMemo(() => {
    if (!selectedPlaylist || !trackContextMenu) return true;
    const maxIdx = selectedPlaylist.trackIds.length - 1;
    const indices = trackContextMenu.trackIds.map((id) =>
      selectedPlaylist.trackIds.indexOf(id),
    );
    return indices.includes(maxIdx);
  }, [selectedPlaylist, trackContextMenu]);

  const handleGlobalPointerMove = (event: PointerEvent) => {
    const drag = pointerDragRef.current;
    if (!drag) return;

    const dx = event.clientX - drag.startX;
    const dy = event.clientY - drag.startY;
    const distance = Math.hypot(dx, dy);

    if (!drag.isDragging) {
      if (distance < 5) return;
      drag.isDragging = true;
      document.body.style.cursor = 'grabbing';
      document.body.style.userSelect = 'none';
    }

    if (drag.type === 'track') {
      const element = document.elementFromPoint(event.clientX, event.clientY);
      const targetRow = element?.closest<HTMLTableRowElement>('tr[data-track-id]');

      let targetTrackId: string | null = null;
      let targetPosition: 'before' | 'after' | null = null;

      if (targetRow) {
        const candidateId = targetRow.getAttribute('data-track-id');
        if (candidateId && !drag.idsToDrag.includes(candidateId)) {
          targetTrackId = candidateId;
          const rect = targetRow.getBoundingClientRect();
          targetPosition = event.clientY > rect.top + rect.height / 2 ? 'after' : 'before';
        }
      } else {
        const tbody = element?.closest<HTMLTableSectionElement>('tbody');
        if (tbody && playlistRows.length > 0) {
          const lastTrack = playlistRows[playlistRows.length - 1]?.track;
          if (lastTrack && !drag.idsToDrag.includes(lastTrack.id)) {
            targetTrackId = lastTrack.id;
            targetPosition = 'after';
          }
        }
      }

      drag.targetTrackId = targetTrackId;
      drag.targetPosition = targetPosition;

      setActiveDrag({
        type: 'track',
        draggedIds: drag.idsToDrag,
        previewTitle: drag.previewTitle,
        x: event.clientX,
        y: event.clientY,
        targetId: targetTrackId,
        position: targetPosition,
      });
    } else if (drag.type === 'playlist') {
      const element = document.elementFromPoint(event.clientX, event.clientY);
      const targetCard = element?.closest<HTMLElement>('[data-playlist-id]');

      let targetPlaylistId: string | null = null;
      let targetPosition: 'before' | 'after' | null = null;

      if (targetCard) {
        const candidateId = targetCard.getAttribute('data-playlist-id');
        if (candidateId && candidateId !== drag.playlistId) {
          targetPlaylistId = candidateId;
          const rect = targetCard.getBoundingClientRect();
          targetPosition = event.clientX > rect.left + rect.width / 2 ? 'after' : 'before';
        }
      }

      drag.targetPlaylistId = targetPlaylistId;
      drag.targetPosition = targetPosition;

      setActiveDrag({
        type: 'playlist',
        playlistId: drag.playlistId,
        previewTitle: drag.previewTitle,
        x: event.clientX,
        y: event.clientY,
        targetId: targetPlaylistId,
        position: targetPosition,
      });
    }
  };

  const handleGlobalPointerUp = () => {
    detachGlobalPointerListeners();
    document.body.style.cursor = '';
    document.body.style.userSelect = '';

    const drag = pointerDragRef.current;
    pointerDragRef.current = null;
    setActiveDrag(null);

    if (!drag || !drag.isDragging) {
      return;
    }

    justFinishedDragRef.current = true;
    window.setTimeout(() => {
      justFinishedDragRef.current = false;
    }, 100);

    if (drag.type === 'track') {
      if (drag.targetTrackId && drag.targetPosition && selectedPlaylist) {
        const nextTrackIds = reorderTrackIdsOnDrop(
          selectedPlaylist.trackIds,
          drag.idsToDrag,
          drag.targetTrackId,
          drag.targetPosition,
        );
        if (nextTrackIds) {
          void onReorderTracks(selectedPlaylist.id, nextTrackIds);
        }
      }
    } else if (drag.type === 'playlist') {
      if (drag.targetPlaylistId && drag.targetPosition && onReorderPlaylists) {
        const allPlaylistIds = playlists.map((p) => p.id);
        const nextIds = reorderPlaylistIdsOnDrop(
          allPlaylistIds,
          drag.playlistId,
          drag.targetPlaylistId,
          drag.targetPosition,
        );
        if (nextIds) {
          void onReorderPlaylists(nextIds);
        }
      }
    }
  };

  const handleGlobalPointerCancel = () => {
    detachGlobalPointerListeners();
    document.body.style.cursor = '';
    document.body.style.userSelect = '';
    pointerDragRef.current = null;
    setActiveDrag(null);
  };

  const pointerHandlersRef = useRef({
    move: handleGlobalPointerMove,
    up: handleGlobalPointerUp,
    cancel: handleGlobalPointerCancel,
  });
  pointerHandlersRef.current = {
    move: handleGlobalPointerMove,
    up: handleGlobalPointerUp,
    cancel: handleGlobalPointerCancel,
  };

  const stablePointerListenersRef = useRef<{
    move: (event: PointerEvent) => void;
    up: () => void;
    cancel: () => void;
  } | null>(null);
  if (!stablePointerListenersRef.current) {
    stablePointerListenersRef.current = {
      move: (event: PointerEvent) => pointerHandlersRef.current.move(event),
      up: () => pointerHandlersRef.current.up(),
      cancel: () => pointerHandlersRef.current.cancel(),
    };
  }

  function attachGlobalPointerListeners() {
    const listeners = stablePointerListenersRef.current;
    if (!listeners) return;
    window.addEventListener('pointermove', listeners.move);
    window.addEventListener('pointerup', listeners.up);
    window.addEventListener('pointercancel', listeners.cancel);
  }

  function detachGlobalPointerListeners() {
    const listeners = stablePointerListenersRef.current;
    if (!listeners) return;
    window.removeEventListener('pointermove', listeners.move);
    window.removeEventListener('pointerup', listeners.up);
    window.removeEventListener('pointercancel', listeners.cancel);
  }

  function handlePlaylistPointerDown(
    event: React.PointerEvent<HTMLElement>,
    playlist: Playlist,
  ) {
    if (event.button !== 0) return;
    if (!onReorderPlaylists || isPlaylistFiltered) return;
    if ((event.target as HTMLElement).closest('button:not(.playlist-card), input, select, textarea, a')) {
      return;
    }

    pointerDragRef.current = {
      type: 'playlist',
      playlistId: playlist.id,
      previewTitle: playlist.name,
      startX: event.clientX,
      startY: event.clientY,
      isDragging: false,
      targetPlaylistId: null,
      targetPosition: null,
    };

    attachGlobalPointerListeners();
  }

  function handleTrackPointerDown(
    event: React.PointerEvent<HTMLTableRowElement>,
    track: ScannedTrack,
  ) {
    if (event.button !== 0) return;
    if (resizingColumn || !canManualReorder) return;
    if ((event.target as HTMLElement).closest('button, input, select, textarea, a, .track-table__resize-handle')) {
      return;
    }

    const idsToDrag = selectedTrackSet.has(track.id)
      ? selectTrackIdsInOrder(displayedTracks, selectedTrackIds)
      : [track.id];

    const title = trackTitleForTrack(track);
    const previewTitle = idsToDrag.length > 1
      ? `${title} (+${idsToDrag.length - 1} more)`
      : title;

    pointerDragRef.current = {
      type: 'track',
      trackId: track.id,
      idsToDrag,
      previewTitle,
      startX: event.clientX,
      startY: event.clientY,
      isDragging: false,
      targetTrackId: null,
      targetPosition: null,
    };

    attachGlobalPointerListeners();
  }

  useEffect(() => {
    const handleEscape = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && pointerDragRef.current?.isDragging) {
        event.preventDefault();
        pointerHandlersRef.current.cancel();
      }
    };
    window.addEventListener('keydown', handleEscape);
    return () => {
      window.removeEventListener('keydown', handleEscape);
      detachGlobalPointerListeners();
      document.body.style.cursor = '';
      document.body.style.userSelect = '';
    };
  }, []);

  const playlistCardData = useMemo(() => {
    const trackById = new Map(tracks.map((track) => [track.id, track]));
    const lookup = new Map<string, { tracks: ScannedTrack[]; collageArts: string[] }>();
    for (const playlist of playlists) {
      const resolvedTracks: ScannedTrack[] = [];
      for (const trackId of playlist.trackIds) {
        const track = trackById.get(trackId);
        if (track) {
          resolvedTracks.push(track);
        }
      }
      lookup.set(playlist.id, {
        tracks: resolvedTracks,
        collageArts: buildPlaylistCollage(playlist, resolvedTracks),
      });
    }
    return lookup;
  }, [playlists, tracks]);

  return (
    <div className="pane-stack">
      <SectionCard hideHeader>
        {playlists.length === 0 ? (
          <div className="placeholder-pane">
            <strong>No playlists yet</strong>
            <p>Add albums or tracks to a playlist from Library, Album, or Tracks.</p>
            <div className="inline-actions" style={{ marginTop: '1.25rem' }}>
              {onOpenAiAssistant ? (
                <button
                  onClick={onOpenAiAssistant}
                  type="button"
                >
                  AI Assistant
                </button>
              ) : null}
              <button
                className="ghost-button"
                onClick={() => void onImportPlaylist()}
                type="button"
              >
                Import Playlist
              </button>
            </div>
          </div>
        ) : (
          <>
            <div className="library-toolbar" style={{ marginBottom: '1rem' }}>
              <div className="library-toolbar__search">
                <ClearableInput
                  aria-label="Filter playlists"
                  className="library-toolbar__input"
                  id="playlist-filter"
                  onChange={(event) => setPlaylistFilter(event.target.value)}
                  onClear={() => setPlaylistFilter('')}
                  placeholder="Filter playlists..."
                  title={SEARCH_SYNTAX_HINT}
                  value={playlistFilter}
                />
              </div>

              <div className="library-toolbar__controls">
                {onOpenAiAssistant ? (
                  <button
                    className="library-toolbar__button"
                    onClick={onOpenAiAssistant}
                    title="Query your library or generate a playlist using your configured AI CLI or API"
                    type="button"
                  >
                    AI Assistant
                  </button>
                ) : null}
                <button
                  className="ghost-button library-toolbar__button"
                  onClick={() => void onImportPlaylist()}
                  type="button"
                >
                  Import Playlist
                </button>

                {onGridSizeChange ? (
                  <div aria-label="Playlist cover size" className="segmented-control segmented-control--compact">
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

                <span className="pane-chip">
                  {isPlaylistFiltered
                    ? `${filteredPlaylists.length} / ${playlists.length} playlists`
                    : `${playlists.length} playlists`}
                </span>
              </div>
            </div>

            {filteredPlaylists.length === 0 ? (
              <div className="empty-state-card">
                <p className="empty-state">No playlists match the current filter.</p>
              </div>
            ) : (
              <div className={`playlist-grid playlist-grid--${gridSize} playlist-carousel`}>
                {filteredPlaylists.map((playlist) => {
                const cardData = playlistCardData.get(playlist.id);
                const playlistTracks = cardData?.tracks ?? [];
                const collageArts = cardData?.collageArts ?? [];
                const selected = selectedPlaylist?.id === playlist.id;
                const isPlaylistBeingDragged =
                  activeDrag?.type === 'playlist' && activeDrag.playlistId === playlist.id;
                const isCardDropBefore =
                  activeDrag?.type === 'playlist' &&
                  activeDrag.targetId === playlist.id &&
                  activeDrag.position === 'before';
                const isCardDropAfter =
                  activeDrag?.type === 'playlist' &&
                  activeDrag.targetId === playlist.id &&
                  activeDrag.position === 'after';

                return (
                  <button
                    className={[
                      'playlist-card',
                      selected ? 'playlist-card--selected' : '',
                      isPlaylistBeingDragged ? 'playlist-card--dragging' : '',
                      isCardDropBefore ? 'playlist-card--drop-before' : '',
                      isCardDropAfter ? 'playlist-card--drop-after' : '',
                    ]
                      .filter(Boolean)
                      .join(' ')}
                    data-playlist-id={playlist.id}
                    key={playlist.id}
                    onClick={() => {
                      if (justFinishedDragRef.current) return;
                      onSelectPlaylist(playlist.id);
                    }}
                    onContextMenu={(event) => openContextMenu(event, playlist.id)}
                    onDoubleClick={() => void onPlayPlaylist(playlist.id)}
                    onPointerDown={(event) => handlePlaylistPointerDown(event, playlist)}
                    type="button"
                  >
                    <div className="playlist-card__collage">
                      {collageArts.map((artPath, index) => {
                        const src = toLocalImageSrc(artPath);
                        return src ? (
                          <img
                            alt=""
                            className="playlist-card__tile"
                            decoding="async"
                            draggable={false}
                            key={`${playlist.id}-art-${index}`}
                            loading="lazy"
                            src={src}
                          />
                        ) : (
                          <div
                            className="playlist-card__tile playlist-card__tile--empty"
                            key={`${playlist.id}-art-${index}`}
                          >
                            Aria
                          </div>
                        );
                      })}
                    </div>
                    <div className="playlist-card__meta">
                      <HoverScrollText
                        className="playlist-card__title"
                        speed={42}
                        text={playlist.name}
                      />
                      <span>{playlistTracks.length} tracks</span>
                    </div>
                  </button>
                );
              })}
              </div>
            )}

            {selectedPlaylist ? (
              <div className="pane-stack">
                <div className="playlist-detail__header">
                  <div>
                    <h2>{selectedPlaylist.name}</h2>
                  </div>
                  <div className="inline-actions">
                    <span className="pane-chip">
                      {isTrackFiltered
                        ? `${displayedRows.length} / ${playlistTracks.length} tracks`
                        : `${playlistTracks.length} tracks`}
                    </span>
                    {onUploadPlaylist && selectedPlaylist ? (
                      <button
                        className="ghost-button"
                        onClick={() => onUploadPlaylist(selectedPlaylist)}
                        type="button"
                      >
                        Upload to remote...
                      </button>
                    ) : null}
                    <button
                      className="ghost-button"
                      disabled={displayedTracks.length === 0}
                      onClick={() => void handleAddDisplayedToQueue()}
                      type="button"
                    >
                      Add to queue
                    </button>
                    <button
                      className="ghost-button"
                      disabled={displayedTracks.length === 0}
                      onClick={() => void handleShufflePlayDisplayed()}
                      type="button"
                    >
                      Shuffle play
                    </button>
                    <button
                      disabled={displayedTracks.length === 0}
                      onClick={() => void handlePlayDisplayed()}
                      type="button"
                    >
                      Play
                    </button>
                  </div>
                </div>

                <div className="playlist-detail__toolbar">
                  <div className="playlist-detail__search">
                    <ClearableInput
                      aria-label={`Filter tracks in ${selectedPlaylist.name}`}
                      className="playlist-detail__search-input"
                      onChange={(event) => setTrackFilter(event.target.value)}
                      onClear={() => setTrackFilter('')}
                      placeholder='Filter tracks in playlist (e.g. beethoven karajan, "no. 9", NOT live, *?...)'
                      title={SEARCH_SYNTAX_HINT}
                      value={trackFilter}
                    />
                  </div>
                  {isCustomSorted ? (
                    <div className="playlist-detail__sort-actions">
                      <span className="playlist-detail__sort-status">
                        Sorted by {columnLookup.get(sortKey)?.label ?? sortKey} (
                        {sortDirection === 'asc' ? 'ascending' : 'descending'})
                      </span>
                      <button
                        className="ghost-button playlist-detail__toolbar-button"
                        disabled={isSavingOrder || sortedAllRows.length < 2}
                        onClick={() => void handleSaveSortedOrder()}
                        title="Save this sorted order as the playlist's permanent track order"
                        type="button"
                      >
                        {isSavingOrder ? 'Saving…' : 'Save order'}
                      </button>
                      <button
                        className="ghost-button playlist-detail__toolbar-button"
                        onClick={handleResetSort}
                        title="Return to saved playlist order (#)"
                        type="button"
                      >
                        Reset order
                      </button>
                    </div>
                  ) : null}
                </div>

                <div className="track-table-shell track-table-shell--clamped">
                  <table className="track-table track-table--playlist">
                    <colgroup>
                      {visibleColumns.map((key) => (
                        <col
                          key={key}
                          style={{
                            width: `${buildColumnWeight(key, columnWidths, visibleColumns)}%`,
                          }}
                        />
                      ))}
                    </colgroup>
                    <thead>
                      <tr>
                        {visibleColumns.map((key, index) => {
                          const partnerKey = visibleColumns[index + 1] ?? null;
                          const label = columnLookup.get(key)?.label ?? key;
                          const isSorted = sortKey === key;
                          const ariaSort = isSorted
                            ? sortDirection === 'asc'
                              ? 'ascending'
                              : 'descending'
                            : 'none';
                          const sortTitle = isSorted
                            ? key === 'playlist_order'
                              ? `Sorted by playlist order (${sortDirection === 'asc' ? 'ascending' : 'descending'}). Click to reverse.`
                              : sortDirection === 'asc'
                                ? `Sorted by ${label} (ascending). Click for descending.`
                                : `Sorted by ${label} (descending). Click to return to playlist order.`
                            : `Click to sort by ${label}`;

                          return (
                            <th
                              aria-sort={ariaSort}
                              className={[
                                'track-table__header',
                                'track-table__header--sortable',
                                isSorted ? 'track-table__header--sorted' : '',
                                key === 'duration' ? 'track-table__header--duration' : '',
                              ]
                                .filter(Boolean)
                                .join(' ')}
                              key={key}
                            >
                              <div className="track-table__header-inner">
                                <button
                                  aria-label={sortTitle}
                                  className="track-table__sort-button"
                                  onClick={() => handleColumnSortClick(key)}
                                  title={sortTitle}
                                  type="button"
                                >
                                  <span className="track-table__sort-label">{label}</span>
                                  <span
                                    aria-hidden="true"
                                    className="track-table__sort-indicator"
                                  >
                                    {isSorted
                                      ? sortDirection === 'asc'
                                        ? '▲'
                                        : '▼'
                                      : '⇅'}
                                  </span>
                                </button>
                                {partnerKey ? (
                                  <div
                                    className="track-table__resize-handle"
                                    onClick={(event) => event.stopPropagation()}
                                    onPointerDown={(event) =>
                                      handleResizeStart(event, key, partnerKey)
                                    }
                                    role="presentation"
                                  />
                                ) : null}
                              </div>
                            </th>
                          );
                        })}
                      </tr>
                    </thead>
                    <tbody>
                      {displayedRows.length === 0 ? (
                        <tr>
                          <td className="empty-state" colSpan={Math.max(visibleColumns.length, 1)}>
                            {playlistRows.length === 0
                              ? 'This playlist does not have any available tracks in the current library.'
                              : 'No tracks match the current search.'}
                          </td>
                        </tr>
                      ) : (
                        displayedRows.map(({ track, order }) => {
                          const isTrackBeingDragged =
                            activeDrag?.type === 'track' && activeDrag.draggedIds.includes(track.id);
                          const isDropTargetBefore =
                            activeDrag?.type === 'track' &&
                            activeDrag.targetId === track.id &&
                            activeDrag.position === 'before';
                          const isDropTargetAfter =
                            activeDrag?.type === 'track' &&
                            activeDrag.targetId === track.id &&
                            activeDrag.position === 'after';

                          return (
                            <tr
                              className={[
                                'track-table__row--playable',
                                selectedTrackSet.has(track.id)
                                  ? 'track-table__row--selected'
                                  : '',
                                isTrackBeingDragged
                                  ? 'track-table__row--dragging'
                                  : '',
                                isDropTargetBefore
                                  ? 'track-table__row--drop-before'
                                  : '',
                                isDropTargetAfter
                                  ? 'track-table__row--drop-after'
                                  : '',
                              ]
                                .filter(Boolean)
                                .join(' ')}
                              data-track-id={track.id}
                              key={track.id}
                              onClick={(event) => handleTrackClick(event, track.id)}
                              onContextMenu={(event) => handleTrackContextMenu(event, track)}
                              onDoubleClick={() => void onPlayTracks([track])}
                              onPointerDown={(event) => handleTrackPointerDown(event, track)}
                            >
                            {visibleColumns.map((key) => (
                              <td
                                className={[
                                  'track-table__cell',
                                  key === 'playlist_order'
                                    ? 'track-table__cell--playlist-order'
                                    : '',
                                  key === 'duration'
                                    ? 'track-table__cell--duration'
                                    : '',
                                ]
                                  .filter(Boolean)
                                  .join(' ')}
                                key={`${track.id}-${key}`}
                              >
                                {key === 'playlist_order' ? (
                                  <div
                                    className={[
                                      'track-table__drag-handle',
                                      !canManualReorder ? 'track-table__drag-handle--disabled' : '',
                                    ]
                                      .filter(Boolean)
                                      .join(' ')}
                                    title={
                                      canManualReorder
                                        ? 'Drag to reorder'
                                        : 'Clear search and return to default # order to drag tracks'
                                    }
                                  >
                                    <GripVerticalIcon
                                      className="track-table__grip-icon"
                                      size={13}
                                    />
                                    <span className="track-table__order-num">
                                      {order}
                                    </span>
                                  </div>
                                ) : key === 'duration' ? (
                                  <span className="track-table__cell-text track-table__cell-text--static">
                                    {getPlaylistColumnValue(track, key, order)}
                                  </span>
                                ) : (
                                  <HoverScrollText
                                    className="track-table__cell-text"
                                    speed={36}
                                    text={getPlaylistColumnValue(track, key, order) || '-'}
                                  />
                                )}
                              </td>
                            ))}
                          </tr>
                        );
                      })
                      )}
                    </tbody>
                  </table>
                </div>
              </div>
            ) : null}

            {contextMenu ? (
              <ContextMenu
                anchorX={contextMenu.x}
                anchorY={contextMenu.y}
                onClose={() => setContextMenu(null)}
              >
                {contextMenu.playlistId !== 'favorites' && (
                  <>
                    <button onClick={openRenameDialog} type="button">
                      Rename
                    </button>
                    <button onClick={() => void handleDeletePlaylist()} type="button">
                      Delete
                    </button>
                  </>
                )}
                <button onClick={() => void runPlaylistAction(onRegeneratePlaylistIcon)} type="button">
                  Re-generate icon
                </button>
                <button onClick={() => void runPlaylistAction(onExportPlaylist)} type="button">
                  Export to M3U
                </button>
                {onUploadPlaylist ? (
                  <button
                    onClick={() => {
                      const playlist = playlists.find((item) => item.id === contextMenu.playlistId);
                      setContextMenu(null);
                      if (playlist) {
                        onUploadPlaylist(playlist);
                      }
                    }}
                    type="button"
                  >
                    Upload to remote...
                  </button>
                ) : null}
              </ContextMenu>
            ) : null}

            {trackContextMenu ? (
              <ContextMenu
                anchorX={trackContextMenu.x}
                anchorY={trackContextMenu.y}
                onClose={() => setTrackContextMenu(null)}
              >
                <button
                  disabled={!canManualReorder || isSelectionAtTop}
                  onClick={() => {
                    if (!selectedPlaylist || !canManualReorder) return;
                    const next = moveTrackIds(
                      selectedPlaylist.trackIds,
                      trackContextMenu.trackIds,
                      'up',
                    );
                    setTrackContextMenu(null);
                    if (next) void onReorderTracks(selectedPlaylist.id, next);
                  }}
                  title={
                    canManualReorder
                      ? undefined
                      : 'Clear search and return to default # order to move tracks'
                  }
                  type="button"
                >
                  Move up
                </button>
                <button
                  disabled={!canManualReorder || isSelectionAtBottom}
                  onClick={() => {
                    if (!selectedPlaylist || !canManualReorder) return;
                    const next = moveTrackIds(
                      selectedPlaylist.trackIds,
                      trackContextMenu.trackIds,
                      'down',
                    );
                    setTrackContextMenu(null);
                    if (next) void onReorderTracks(selectedPlaylist.id, next);
                  }}
                  title={
                    canManualReorder
                      ? undefined
                      : 'Clear search and return to default # order to move tracks'
                  }
                  type="button"
                >
                  Move down
                </button>
                <button
                  onClick={() => void runTrackContextAction(onRemoveTracks)}
                  type="button"
                >
                  Remove
                </button>
              </ContextMenu>
            ) : null}
          </>
        )}
      </SectionCard>

      {renameTarget ? (
        <div className="dialog-backdrop" onClick={() => setRenamePlaylistId(null)} role="presentation">
          <div
            aria-labelledby="playlist-rename-title"
            aria-modal="true"
            className="dialog-card playlist-rename-dialog"
            onClick={(event) => event.stopPropagation()}
            role="dialog"
          >
            <div className="dialog-card__header">
              <div>
                <p className="section-card__eyebrow">Playlist</p>
                <h3 id="playlist-rename-title">Rename Playlist</h3>
              </div>
              <button
                className="ghost-button"
                onClick={() => setRenamePlaylistId(null)}
                type="button"
              >
                Close
              </button>
            </div>
            <label className="field-label">
              Playlist name
              <input
                autoFocus
                onChange={(event) => setRenameValue(event.target.value)}
                onKeyDown={(event) => {
                  if (event.key === 'Enter' && renameValue.trim()) {
                    event.preventDefault();
                    void submitRenamePlaylist();
                  }
                }}
                value={renameValue}
              />
            </label>
            <div className="inline-actions">
              <button
                className="ghost-button"
                onClick={() => setRenamePlaylistId(null)}
                type="button"
              >
                Cancel
              </button>
              <button
                disabled={!renameValue.trim()}
                onClick={() => void submitRenamePlaylist()}
                type="button"
              >
                Save
              </button>
            </div>
          </div>
        </div>
      ) : null}

      {activeDrag && (
        <div
          className="drag-floating-badge"
          style={{
            left: `${activeDrag.x + 14}px`,
            top: `${activeDrag.y + 14}px`,
          }}
        >
          <GripVerticalIcon size={13} />
          <span>{activeDrag.previewTitle}</span>
        </div>
      )}

      {confirmDeletePlaylist ? (
        <div
          className="dialog-backdrop"
          onClick={() => setConfirmDeletePlaylist(null)}
          role="presentation"
        >
          <div
            aria-labelledby="delete-playlist-dialog-title"
            aria-modal="true"
            className="dialog-card"
            onClick={(event) => event.stopPropagation()}
            role="dialog"
            style={{ maxWidth: '420px' }}
          >
            <div className="dialog-card__header">
              <div>
                <p className="section-card__eyebrow">Playlists</p>
                <h3 id="delete-playlist-dialog-title">Delete Playlist</h3>
              </div>
              <button
                className="ghost-button"
                onClick={() => setConfirmDeletePlaylist(null)}
                type="button"
              >
                Close
              </button>
            </div>
            <p className="panel-copy">
              Delete playlist <strong>{confirmDeletePlaylist.name}</strong>?
            </p>
            <div style={{ display: 'flex', justifyContent: 'flex-end', gap: '0.6rem', marginTop: '1.2rem' }}>
              <button
                className="ghost-button"
                onClick={() => setConfirmDeletePlaylist(null)}
                type="button"
              >
                Cancel
              </button>
              <button
                className="ghost-button"
                onClick={() => void handleConfirmDeletePlaylist()}
                style={{
                  background: 'rgba(239, 83, 80, 0.2)',
                  color: '#ef5350',
                  borderColor: '#ef5350',
                }}
                type="button"
              >
                Delete
              </button>
            </div>
          </div>
        </div>
      ) : null}
    </div>
  );
}

function buildPlaylistCollage(playlist: Playlist, tracks: ScannedTrack[]) {
  const albumArts: string[] = [];
  const seenAlbums = new Set<string>();

  for (const track of tracks) {
    const artPath = track.albumArtPath;
    if (!artPath) {
      continue;
    }

    const albumId = albumIdForTrack(track);
    if (!seenAlbums.has(albumId)) {
      seenAlbums.add(albumId);
      albumArts.push(artPath);
    }
  }

  const collage: string[] = [];
  if (albumArts.length > 0) {
    const offset = playlist.collageSeed % albumArts.length;
    for (let index = 0; index < 4; index += 1) {
      collage.push(albumArts[(offset + index) % albumArts.length]);
    }
  }

  while (collage.length < 4) {
    collage.push('');
  }

  return collage;
}

function selectTrackIdsInOrder(
  orderedTracks: ScannedTrack[],
  selectedIds: string[],
): string[] {
  const selectedTrackSet = new Set(selectedIds);
  return orderedTracks
    .filter((track) => selectedTrackSet.has(track.id))
    .map((track) => track.id);
}

function moveTrackIds(
  allIds: string[],
  targetIds: string[],
  direction: 'up' | 'down',
): string[] | null {
  const targetSet = new Set(targetIds);
  if (targetSet.size === 0) return null;

  const indices = allIds
    .map((id, index) => (targetSet.has(id) ? index : -1))
    .filter((index) => index !== -1);

  if (indices.length === 0) return null;

  if (direction === 'up') {
    if (indices[0] === 0) return null;
    const next = [...allIds];
    for (const idx of indices) {
      const prev = idx - 1;
      const temp = next[prev];
      next[prev] = next[idx];
      next[idx] = temp;
    }
    return next;
  }

  if (indices[indices.length - 1] === allIds.length - 1) return null;
  const next = [...allIds];
  for (let i = indices.length - 1; i >= 0; i -= 1) {
    const idx = indices[i];
    const after = idx + 1;
    const temp = next[after];
    next[after] = next[idx];
    next[idx] = temp;
  }
  return next;
}

function reorderTrackIdsOnDrop(
  allIds: string[],
  draggedIds: string[],
  targetId: string,
  position: 'before' | 'after',
): string[] | null {
  const draggedSet = new Set(draggedIds);
  if (draggedSet.has(targetId)) return null;

  const remaining = allIds.filter((id) => !draggedSet.has(id));
  const targetIndex = remaining.indexOf(targetId);
  if (targetIndex === -1) return null;

  const insertIndex = position === 'after' ? targetIndex + 1 : targetIndex;
  const orderedDragged = allIds.filter((id) => draggedSet.has(id));
  const result = [
    ...remaining.slice(0, insertIndex),
    ...orderedDragged,
    ...remaining.slice(insertIndex),
  ];

  const unchanged =
    result.length === allIds.length && result.every((id, idx) => id === allIds[idx]);
  return unchanged ? null : result;
}

function reorderPlaylistIdsOnDrop(
  allIds: string[],
  draggedId: string,
  targetId: string,
  position: 'before' | 'after',
): string[] | null {
  if (draggedId === targetId) return null;

  const remaining = allIds.filter((id) => id !== draggedId);
  const targetIndex = remaining.indexOf(targetId);
  if (targetIndex === -1) return null;

  const insertIndex = position === 'after' ? targetIndex + 1 : targetIndex;
  const result = [
    ...remaining.slice(0, insertIndex),
    draggedId,
    ...remaining.slice(insertIndex),
  ];

  const unchanged =
    result.length === allIds.length && result.every((id, idx) => id === allIds[idx]);
  return unchanged ? null : result;
}

function buildColumnWeight(
  key: PlaylistColumnKey,
  columnWidths: Record<string, number>,
  visibleColumns: PlaylistColumnKey[],
): number {
  const total = visibleColumns.reduce(
    (sum, columnKey) => sum + (columnWidths[columnKey] ?? getDefaultColumnWidth(columnKey)),
    0,
  );

  if (total <= 0) {
    return 100 / Math.max(visibleColumns.length, 1);
  }

  return ((columnWidths[key] ?? getDefaultColumnWidth(key)) / total) * 100;
}

function normalizeColumnWidths(
  settings: TrackTableSettings,
  columns: readonly PlaylistColumn[],
): Record<string, number> {
  const nextWidths: Record<string, number> = {};

  for (const column of columns) {
    nextWidths[column.key] = clampColumnWidth(
      column.key,
      settings.columnWidths[column.key] ?? getDefaultColumnWidth(column.key),
    );
  }

  return nextWidths;
}

function columnWidthsEqual(
  left: Record<string, number>,
  right: Record<string, number>,
): boolean {
  const leftKeys = Object.keys(left).sort();
  const rightKeys = Object.keys(right).sort();

  if (leftKeys.length !== rightKeys.length) {
    return false;
  }

  for (let index = 0; index < leftKeys.length; index += 1) {
    const key = leftKeys[index];
    if (key !== rightKeys[index]) {
      return false;
    }
    if (left[key] !== right[key]) {
      return false;
    }
  }

  return true;
}

function clampColumnWidth(key: PlaylistColumnKey, width: number): number {
  const { min, max } = getColumnWidthBounds(key);
  return Math.max(min, Math.min(max, Math.round(width)));
}

function getColumnWidthBounds(
  key: PlaylistColumnKey,
): { min: number; max: number } {
  const min =
    key === 'playlist_order'
      ? 72
      : key === 'duration'
        ? 88
        : key === 'album'
          ? 180
          : key === 'title'
            ? 220
            : key === 'composer'
              ? 180
              : 200;

  const max =
    key === 'playlist_order'
      ? 160
      : key === 'duration'
        ? 180
        : key === 'title'
          ? 1500
          : key === 'album'
            ? 1300
            : key === 'composer'
              ? 760
              : key === 'artists'
                ? 1000
                : 720;

  return {
    min,
    max,
  };
}

function resizeAdjacentColumns(
  key: PlaylistColumnKey,
  partnerKey: PlaylistColumnKey,
  startWidth: number,
  startPartnerWidth: number,
  delta: number,
): Record<string, number> {
  const primaryBounds = getColumnWidthBounds(key);
  const partnerBounds = getColumnWidthBounds(partnerKey);
  const minimumDelta = Math.max(
    primaryBounds.min - startWidth,
    startPartnerWidth - partnerBounds.max,
  );
  const maximumDelta = Math.min(
    primaryBounds.max - startWidth,
    startPartnerWidth - partnerBounds.min,
  );
  const boundedDelta =
    maximumDelta < minimumDelta
      ? 0
      : Math.max(minimumDelta, Math.min(maximumDelta, delta));

  return {
    [key]: clampColumnWidth(key, startWidth + boundedDelta),
    [partnerKey]: clampColumnWidth(
      partnerKey,
      startPartnerWidth - boundedDelta,
    ),
  };
}

function getDefaultColumnWidth(key: PlaylistColumnKey): number {
  switch (key) {
    case 'playlist_order':
      return 84;
    case 'duration':
      return 110;
    case 'album':
      return 240;
    case 'title':
      return 280;
    case 'composer':
      return 220;
    case 'artists':
      return 240;
    default:
      return 180;
  }
}
