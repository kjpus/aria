import { normalizeSearchText } from '../../lib/search-query';
import type {
  ScannedTrack,
  TrackSortDirection,
  TrackTableSettings,
} from '../../types/aria';
import {
  albumTitleForTrack,
  compareTracksWithinAlbum,
  firstField,
  formatDuration,
  joinField,
  trackTitleForTrack,
} from '../library/view-models';

export type PlaylistColumnKey =
  | 'playlist_order'
  | 'album'
  | 'title'
  | 'composer'
  | 'artists'
  | 'duration';

export type PlaylistColumn = {
  key: PlaylistColumnKey;
  label: string;
};

export type PlaylistTrackRow = {
  track: ScannedTrack;
  order: number;
};

export type PlaylistSortState = {
  sortKey: PlaylistColumnKey;
  sortDirection: TrackSortDirection;
};

export const PLAYLIST_COLUMNS: readonly PlaylistColumn[] = [
  { key: 'playlist_order', label: '#' },
  { key: 'album', label: 'Album' },
  { key: 'title', label: 'Title' },
  { key: 'composer', label: 'Composer' },
  { key: 'artists', label: 'Artists' },
  { key: 'duration', label: 'Duration' },
];

export function isPlaylistColumnKey(
  value: string | undefined,
): value is PlaylistColumnKey {
  return (
    value === 'playlist_order' ||
    value === 'album' ||
    value === 'title' ||
    value === 'composer' ||
    value === 'artists' ||
    value === 'duration'
  );
}

export function normalizePlaylistSort(
  settings: Pick<TrackTableSettings, 'sortKey' | 'sortDirection'>,
): PlaylistSortState {
  if (!isPlaylistColumnKey(settings.sortKey)) {
    return {
      sortKey: 'playlist_order',
      sortDirection: 'asc',
    };
  }

  return {
    sortKey: settings.sortKey,
    sortDirection: settings.sortDirection === 'desc' ? 'desc' : 'asc',
  };
}

export function nextPlaylistSortState(
  current: PlaylistSortState,
  clickedKey: PlaylistColumnKey,
): PlaylistSortState {
  if (current.sortKey !== clickedKey) {
    return {
      sortKey: clickedKey,
      sortDirection: 'asc',
    };
  }

  if (clickedKey === 'playlist_order') {
    return {
      sortKey: 'playlist_order',
      sortDirection: current.sortDirection === 'asc' ? 'desc' : 'asc',
    };
  }

  if (current.sortDirection === 'asc') {
    return {
      sortKey: clickedKey,
      sortDirection: 'desc',
    };
  }

  return {
    sortKey: 'playlist_order',
    sortDirection: 'asc',
  };
}

export function buildPlaylistArtists(track: ScannedTrack): string {
  const parts = [
    firstField(track, 'conductor'),
    firstField(track, 'ensemble'),
    firstField(track, 'performer') || firstField(track, 'soloist'),
  ].filter(Boolean);

  return parts.join(' / ');
}

export function getPlaylistColumnValue(
  track: ScannedTrack,
  key: PlaylistColumnKey,
  order: number,
): string {
  switch (key) {
    case 'playlist_order':
      return String(order);
    case 'album':
      return albumTitleForTrack(track);
    case 'title':
      return trackTitleForTrack(track);
    case 'composer':
      return joinField(track, 'composer');
    case 'artists':
      return buildPlaylistArtists(track);
    case 'duration':
      return formatDuration(track.audio.durationMs);
    default:
      return '';
  }
}

export function buildPlaylistTrackSearchFields(track: ScannedTrack): string[] {
  const fields = new Set<string>();

  function add(value: string) {
    const trimmed = value.trim();
    if (trimmed) {
      fields.add(normalizeSearchText(trimmed));
    }
  }

  add(track.fileName);
  add(track.audio.format);
  add(albumTitleForTrack(track));
  add(trackTitleForTrack(track));
  add(buildPlaylistArtists(track));

  for (const [key, values] of Object.entries(track.mappedFields)) {
    if (key === 'album_path') {
      continue;
    }
    for (const value of values) {
      add(value);
    }
  }

  return Array.from(fields);
}

function compareTextEmptyLast(
  left: string,
  right: string,
  directionMultiplier: 1 | -1,
): number {
  const leftTrimmed = left.trim();
  const rightTrimmed = right.trim();

  if (!leftTrimmed && !rightTrimmed) {
    return 0;
  }
  if (!leftTrimmed) {
    return 1;
  }
  if (!rightTrimmed) {
    return -1;
  }

  return (
    leftTrimmed.localeCompare(rightTrimmed, undefined, {
      numeric: true,
      sensitivity: 'base',
    }) * directionMultiplier
  );
}

export function comparePlaylistRows(
  left: PlaylistTrackRow,
  right: PlaylistTrackRow,
  sortKey: PlaylistColumnKey,
  sortDirection: TrackSortDirection,
): number {
  const dir: 1 | -1 = sortDirection === 'desc' ? -1 : 1;

  switch (sortKey) {
    case 'playlist_order':
      return (left.order - right.order) * dir;

    case 'duration': {
      const durationDiff =
        left.track.audio.durationMs - right.track.audio.durationMs;
      if (durationDiff !== 0) {
        return durationDiff * dir;
      }
      return left.order - right.order;
    }

    case 'album': {
      const albumCmp = compareTextEmptyLast(
        albumTitleForTrack(left.track),
        albumTitleForTrack(right.track),
        dir,
      );
      if (albumCmp !== 0) {
        return albumCmp;
      }
      const withinAlbumCmp = compareTracksWithinAlbum(left.track, right.track);
      if (withinAlbumCmp !== 0) {
        return withinAlbumCmp;
      }
      return left.order - right.order;
    }

    case 'title': {
      const titleCmp = compareTextEmptyLast(
        trackTitleForTrack(left.track),
        trackTitleForTrack(right.track),
        dir,
      );
      if (titleCmp !== 0) {
        return titleCmp;
      }
      return left.order - right.order;
    }

    case 'composer': {
      const composerCmp = compareTextEmptyLast(
        joinField(left.track, 'composer'),
        joinField(right.track, 'composer'),
        dir,
      );
      if (composerCmp !== 0) {
        return composerCmp;
      }
      const albumCmp = compareTextEmptyLast(
        albumTitleForTrack(left.track),
        albumTitleForTrack(right.track),
        1,
      );
      if (albumCmp !== 0) {
        return albumCmp;
      }
      const withinAlbumCmp = compareTracksWithinAlbum(left.track, right.track);
      if (withinAlbumCmp !== 0) {
        return withinAlbumCmp;
      }
      return left.order - right.order;
    }

    case 'artists': {
      const artistsCmp = compareTextEmptyLast(
        buildPlaylistArtists(left.track),
        buildPlaylistArtists(right.track),
        dir,
      );
      if (artistsCmp !== 0) {
        return artistsCmp;
      }
      const albumCmp = compareTextEmptyLast(
        albumTitleForTrack(left.track),
        albumTitleForTrack(right.track),
        1,
      );
      if (albumCmp !== 0) {
        return albumCmp;
      }
      const withinAlbumCmp = compareTracksWithinAlbum(left.track, right.track);
      if (withinAlbumCmp !== 0) {
        return withinAlbumCmp;
      }
      return left.order - right.order;
    }
  }
}

export function sortPlaylistRows(
  rows: readonly PlaylistTrackRow[],
  sortKey: PlaylistColumnKey,
  sortDirection: TrackSortDirection,
): PlaylistTrackRow[] {
  if (sortKey === 'playlist_order' && sortDirection === 'asc') {
    return [...rows];
  }

  return [...rows].sort((left, right) =>
    comparePlaylistRows(left, right, sortKey, sortDirection),
  );
}

export function shuffleItems<T>(items: readonly T[]): T[] {
  const copy = [...items];
  for (let index = copy.length - 1; index > 0; index -= 1) {
    const swapIndex = Math.floor(Math.random() * (index + 1));
    const current = copy[index];
    copy[index] = copy[swapIndex];
    copy[swapIndex] = current;
  }
  return copy;
}
