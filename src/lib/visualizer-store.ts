import { listenToVisualizerFrames, setVisualizerActive } from './aria';
import { isTauriRuntime } from './runtime';
import type { VisualizerFrame } from '../types/aria';

export const VISUALIZER_BIN_COUNT = 72;
export const VISUALIZER_CHROMA_COUNT = 12;
export const VISUALIZER_SOUNDSTAGE_POINTS = 128;

const EMPTY_FRAME: VisualizerFrame = {
  bins: new Array<number>(VISUALIZER_BIN_COUNT).fill(0),
  chromaFifths: new Array<number>(VISUALIZER_CHROMA_COUNT).fill(0),
  soundstagePoints: [],
  rmsDb: -96,
  peakDb: -96,
  leftRmsDb: -96,
  rightRmsDb: -96,
  phaseCorrelation: 0,
  stereoWidth: 0,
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
      const rawChroma = new Array<number>(VISUALIZER_CHROMA_COUNT).fill(0);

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
        const clamped = Math.min(1, energy);
        bins[i] = Math.max(0, Math.min(255, Math.round(clamped * 255)));
        const fifthsIdx = ((i % 12) * 7) % 12;
        rawChroma[fifthsIdx] += clamped * clamped * (i < 24 ? 1.35 : 1.0);
      }

      const maxChroma = Math.max(0.001, ...rawChroma.map((v) => Math.sqrt(v)));
      const chromaFifths = rawChroma.map((v) =>
        Math.max(
          0,
          Math.min(255, Math.round((Math.sqrt(v) / maxChroma) * (0.35 + 0.65 * phrase) * 255)),
        ),
      );

      // Synthetic orchestral concert-hall stereo field
      const width = 0.52 + 0.24 * phrase;
      const soundstagePoints = new Array<number>(VISUALIZER_SOUNDSTAGE_POINTS * 2);
      for (let i = 0; i < VISUALIZER_SOUNDSTAGE_POINTS; i += 1) {
        const ph = previewTime * 9.5 + i * 0.26;
        const mid =
          (0.55 * Math.sin(ph) + 0.28 * Math.sin(ph * 2.01 + 0.4) + 0.17 * Math.sin(ph * 3.03 + 1.1)) *
          (0.45 + 0.5 * phrase);
        const side =
          (0.48 * Math.cos(ph * 1.49 + 0.7) + 0.32 * Math.sin(ph * 2.71) + 0.2 * Math.cos(ph * 4.13)) *
          width *
          (0.45 + 0.5 * phrase);
        soundstagePoints[i * 2] = Math.max(-127, Math.min(127, Math.round(Math.tanh(side * 1.2) * 127)));
        soundstagePoints[i * 2 + 1] = Math.max(-127, Math.min(127, Math.round(Math.tanh(mid * 1.2) * 127)));
      }

      const rmsDb = -34 + phrase * 22;
      const balanceOffset = 1.2 * Math.sin(previewTime * 0.6);

      latestFrame = {
        bins,
        chromaFifths,
        soundstagePoints,
        rmsDb,
        peakDb: -26 + phrase * 22,
        leftRmsDb: rmsDb + balanceOffset,
        rightRmsDb: rmsDb - balanceOffset,
        phaseCorrelation: Math.max(0.25, Math.min(0.96, 1 - width * 0.34)),
        stereoWidth: width,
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
