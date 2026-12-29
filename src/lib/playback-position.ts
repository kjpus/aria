import { useSyncExternalStore } from 'react';

let currentPositionMs = 0;
const listeners = new Set<() => void>();

export function setPlaybackPositionMs(positionMs: number): void {
  const next = Number.isFinite(positionMs) && positionMs > 0 ? positionMs : 0;
  if (next === currentPositionMs) {
    return;
  }
  currentPositionMs = next;
  for (const listener of listeners) {
    listener();
  }
}

export function getPlaybackPositionMs(): number {
  return currentPositionMs;
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function usePlaybackPositionMs(): number {
  return useSyncExternalStore(
    subscribe,
    getPlaybackPositionMs,
    getPlaybackPositionMs,
  );
}
