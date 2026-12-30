import { listenToVisualizerFrames, setVisualizerActive } from './aria';
import { isTauriRuntime } from './runtime';
import type { VisualizerFrame } from '../types/aria';

export const VISUALIZER_BIN_COUNT = 72;

const EMPTY_FRAME: VisualizerFrame = {
  bins: new Array<number>(VISUALIZER_BIN_COUNT).fill(0),
  rmsDb: -96,
  peakDb: -96,
  sampleRate: 44100,
  sequence: 0,
  active: false,
};

let latestFrame: VisualizerFrame = EMPTY_FRAME;
let activeSubscribers = 0;
let backendEnabled = false;
let unlistenFn: (() => void) | null = null;
let listenerSetupInFlight = false;
let previewTimer: number | null = null;
let previewSeq = 0;
let previewTime = 0;
let visibilityBound = false;

export function getLatestVisualizerFrame(): VisualizerFrame {
  return latestFrame;
}

export function resetVisualizerFrame(): void {
  latestFrame = EMPTY_FRAME;
}

function isPageVisible(): boolean {
  return typeof document === 'undefined' || document.visibilityState !== 'hidden';
}

function syncBackendAndPreview(): void {
  const shouldRun = activeSubscribers > 0 && isPageVisible();

  if (isTauriRuntime) {
    if (shouldRun !== backendEnabled) {
      backendEnabled = shouldRun;
      void setVisualizerActive(shouldRun).catch(() => {});
    }

    if (shouldRun && !unlistenFn && !listenerSetupInFlight) {
      listenerSetupInFlight = true;
      void listenToVisualizerFrames((frame) => {
        latestFrame = frame;
      })
        .then((unlisten) => {
          listenerSetupInFlight = false;
          if (activeSubscribers > 0 && isPageVisible()) {
            unlistenFn = unlisten;
          } else {
            unlisten();
          }
        })
        .catch(() => {
          listenerSetupInFlight = false;
        });
    } else if (!shouldRun && unlistenFn) {
      const cleanup = unlistenFn;
      unlistenFn = null;
      cleanup();
    }
    return;
  }

  // Browser preview mode: deterministic synthetic classical string phrase at 30 Hz
  if (shouldRun && previewTimer === null && typeof window !== 'undefined') {
    previewTimer = window.setInterval(() => {
      previewTime += 0.033;
      previewSeq += 1;
      const notes = [41, 48, 53, 57, 60, 65, 69, 72, 77];
      const phrase = 0.45 + 0.35 * Math.sin(previewTime * 0.45) + 0.14 * Math.sin(previewTime * 1.15);
      const bins = new Array<number>(VISUALIZER_BIN_COUNT).fill(0);
      for (let i = 0; i < VISUALIZER_BIN_COUNT; i += 1) {
        let energy = 0.025 * Math.exp(-i / 48);
        for (let n = 0; n < notes.length; n += 1) {
          const base = notes[n] - 36;
          const voice = 0.4 + 0.6 * (0.5 + 0.5 * Math.sin(previewTime * (0.55 + n * 0.17) + n * 1.6));
          const vibrato = 0.16 * Math.sin(previewTime * 5.2 + n);
          const harmonics: [number, number][] = [
            [0, 0.72],
            [12, 0.36],
            [19, 0.18],
            [24, 0.1],
          ];
          for (const [off, gain] of harmonics) {
            const dist = i - (base + off + vibrato);
            if (Math.abs(dist) < 3) {
              energy += phrase * voice * gain * Math.exp(-(dist * dist) / 2.2);
            }
          }
        }
        bins[i] = Math.max(0, Math.min(255, Math.round(Math.min(1, energy) * 255)));
      }
      latestFrame = {
        bins,
        rmsDb: -34 + phrase * 22,
        peakDb: -26 + phrase * 22,
        sampleRate: 44100,
        sequence: previewSeq,
        active: true,
      };
    }, 33);
  } else if (!shouldRun && previewTimer !== null && typeof window !== 'undefined') {
    window.clearInterval(previewTimer);
    previewTimer = null;
  }
}

function handleVisibilityChange(): void {
  syncBackendAndPreview();
}

function ensureVisibilityHook(): void {
  if (visibilityBound || typeof document === 'undefined') {
    return;
  }
  visibilityBound = true;
  document.addEventListener('visibilitychange', handleVisibilityChange);
}

/**
 * Acquires a ref-counted subscription to the desktop visualizer stream.
 * Automatically disables Rust audio tapping and event streaming when all
 * subscribers unmount or when the window is hidden.
 */
export function acquireVisualizerStream(): () => void {
  ensureVisibilityHook();
  activeSubscribers += 1;
  syncBackendAndPreview();

  let released = false;
  return () => {
    if (released) {
      return;
    }
    released = true;
    activeSubscribers = Math.max(0, activeSubscribers - 1);
    if (activeSubscribers === 0) {
      latestFrame = EMPTY_FRAME;
    }
    syncBackendAndPreview();
  };
}
