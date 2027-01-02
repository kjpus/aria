import { useEffect, useRef } from 'react';
import { getPlaybackPositionMs } from '../../lib/playback-position';
import {
  VISUALIZER_BIN_COUNT,
  VISUALIZER_CHROMA_COUNT,
  acquireVisualizerStream,
  getLatestVisualizerFrame,
} from '../../lib/visualizer-store';
import { findActiveTonalitySegment } from './TonalityAnalysisCard';
import type { TonalityCategory, TonalitySnapshot, VisualizerMode } from '../../types/aria';

type VisualizerCanvasProps = {
  mode: VisualizerMode;
  isPlaying: boolean;
  isMotionPaused: boolean;
  trackId: string | null;
  tonality?: TonalitySnapshot | null;
  variant?: 'card' | 'theater';
};

type CanvasPalette = {
  isLight: boolean;
  bg: string;
  grid: string;
  text: string;
  textStrong: string;
  accentRgb: [number, number, number];
  accentStrong: string;
  accentFillTop: string;
  accentFillBot: string;
  peakStroke: string;
  flatColor: string;
  flatRgb: [number, number, number];
  sharpColor: string;
  sharpRgb: [number, number, number];
  parallelColor: string;
  remoteColor: string;
  homeColor: string;
  ambiguousColor: string;
};

const OCTAVE_LABELS = ['C2', 'C3', 'C4', 'C5', 'C6', 'C7'] as const;
const FIFTHS_LABELS = ['C', 'G', 'D', 'A', 'E', 'B', 'F♯', 'D♭', 'A♭', 'E♭', 'B♭', 'F'] as const;
const SPECTROGRAM_WIDTH = 480;
const SOUNDSTAGE_TRAIL_FRAMES = 5;

function parseCssColorToRgb(raw: string, fallback: [number, number, number]): [number, number, number] {
  const value = raw.trim();
  if (value.startsWith('#')) {
    const hex = value.slice(1);
    if (hex.length === 3) {
      return [
        parseInt(hex[0] + hex[0], 16),
        parseInt(hex[1] + hex[1], 16),
        parseInt(hex[2] + hex[2], 16),
      ];
    }
    if (hex.length >= 6) {
      return [
        parseInt(hex.slice(0, 2), 16),
        parseInt(hex.slice(2, 4), 16),
        parseInt(hex.slice(4, 6), 16),
      ];
    }
  }
  const rgbMatch = value.match(/rgba?\(\s*([\d.]+)\s*,\s*([\d.]+)\s*,\s*([\d.]+)/i);
  if (rgbMatch) {
    return [
      Math.round(Number(rgbMatch[1])),
      Math.round(Number(rgbMatch[2])),
      Math.round(Number(rgbMatch[3])),
    ];
  }
  return fallback;
}

function readCanvasPalette(): CanvasPalette {
  const root = document.documentElement;
  const isLight = root.getAttribute('data-theme') === 'light';
  const style = getComputedStyle(root);

  const accentHex = style.getPropertyValue('--accent').trim() || (isLight ? '#b08533' : '#d4af65');
  const accentStrong =
    style.getPropertyValue('--accent-strong').trim() || (isLight ? '#8d6620' : '#e8c988');
  const homeColor = style.getPropertyValue('--tonal-home').trim() || accentHex;
  const flatColor =
    style.getPropertyValue('--tonal-subdominant').trim() || (isLight ? '#2479cc' : '#4696eb');
  const sharpColor =
    style.getPropertyValue('--tonal-dominant').trim() || (isLight ? '#d9530f' : '#e06020');
  const parallelColor =
    style.getPropertyValue('--tonal-mediant').trim() || (isLight ? '#2aa882' : '#6cd6b0');
  const remoteColor =
    style.getPropertyValue('--tonal-distant').trim() || (isLight ? '#bd4f8f' : '#c968a2');
  const ambiguousColor =
    style.getPropertyValue('--tonal-ambiguous').trim() || (isLight ? '#64748b' : '#6e7b8a');
  const muted = style.getPropertyValue('--muted').trim() || (isLight ? '#64748b' : '#8b99a7');
  const textStrong = style.getPropertyValue('--text').trim() || (isLight ? '#1a202c' : '#edf2f7');

  const accentRgb = parseCssColorToRgb(accentHex, isLight ? [176, 133, 51] : [212, 175, 101]);
  const flatRgb = parseCssColorToRgb(flatColor, isLight ? [36, 121, 204] : [70, 150, 235]);
  const sharpRgb = parseCssColorToRgb(sharpColor, isLight ? [217, 83, 15] : [224, 96, 32]);
  const [ar, ag, ab] = accentRgb;

  return {
    isLight,
    bg: isLight ? '#f5f1e8' : '#0d1118',
    grid: isLight ? 'rgba(26, 32, 44, 0.09)' : 'rgba(255, 255, 255, 0.07)',
    text: muted,
    textStrong,
    accentRgb,
    accentStrong,
    accentFillTop: `rgba(${ar}, ${ag}, ${ab}, ${isLight ? 0.36 : 0.34})`,
    accentFillBot: `rgba(${ar}, ${ag}, ${ab}, 0.02)`,
    peakStroke: `rgba(${ar}, ${ag}, ${ab}, ${isLight ? 0.42 : 0.34})`,
    flatColor,
    flatRgb,
    sharpColor,
    sharpRgb,
    parallelColor,
    remoteColor,
    homeColor,
    ambiguousColor,
  };
}

function tonalityCategoryColor(category: TonalityCategory, pal: CanvasPalette): string {
  switch (category) {
    case 'home':
      return pal.homeColor;
    case 'dominant':
      return pal.sharpColor;
    case 'subdominant':
      return pal.flatColor;
    case 'mediant':
      return pal.parallelColor;
    case 'distant':
      return pal.remoteColor;
    default:
      return pal.ambiguousColor;
  }
}

function lerpChannel(a: number, b: number, t: number): number {
  return Math.round(a + (b - a) * t);
}

function spectrogramColor(v: number, pal: CanvasPalette): string {
  const [fr, fg, fb] = pal.flatRgb;
  const [ar, ag, ab] = pal.accentRgb;
  const [sr, sg, sb] = pal.sharpRgb;

  if (pal.isLight) {
    if (v < 0.05) return pal.bg;
    if (v < 0.38) {
      const k = (v - 0.05) / 0.33;
      return `rgba(${fr}, ${fg}, ${fb}, ${(0.1 + k * 0.56).toFixed(2)})`;
    }
    if (v < 0.74) {
      const k = (v - 0.38) / 0.36;
      return `rgb(${lerpChannel(fr, ar, k)},${lerpChannel(fg, ag, k)},${lerpChannel(fb, ab, k)})`;
    }
    const k = (v - 0.74) / 0.26;
    return `rgb(${lerpChannel(ar, sr, k)},${lerpChannel(ag, sg, k)},${lerpChannel(ab, sb, k)})`;
  }

  if (v < 0.04) return pal.bg;
  if (v < 0.34) {
    const k = (v - 0.04) / 0.3;
    return `rgb(${lerpChannel(18, fr, k)},${lerpChannel(26, fg, k)},${lerpChannel(42, fb, k)})`;
  }
  if (v < 0.72) {
    const k = (v - 0.34) / 0.38;
    return `rgb(${lerpChannel(fr, ar, k)},${lerpChannel(fg, ag, k)},${lerpChannel(fb, ab, k)})`;
  }
  const k = (v - 0.72) / 0.28;
  return `rgb(${lerpChannel(ar, Math.min(255, sr + 36), k)},${lerpChannel(ag, Math.min(255, sg + 52), k)},${lerpChannel(ab, Math.min(255, sb + 48), k)})`;
}

function formatDynamicMarking(db: number): string {
  if (db <= -62) return '—';
  if (db < -38) return 'pp';
  if (db < -29) return 'p';
  if (db < -21) return 'mp';
  if (db < -14) return 'mf';
  if (db < -8) return 'f';
  return 'ff';
}

function formatSampleRateShort(sr: number): string {
  if (!sr || sr <= 0) return '—';
  const khz = sr / 1000;
  return `${Number.isInteger(khz) ? khz : khz.toFixed(1)} kHz`;
}

function dbToUnit(db: number): number {
  return Math.max(0, Math.min(1, (db + 66) / 62));
}

function modeReadoutLabels(mode: VisualizerMode): {
  label1: string;
  label2: string;
  label3: string;
  scaleHint: string;
  ariaLabel: string;
} {
  switch (mode) {
    case 'spectrogram':
      return {
        label1: 'Dynamic',
        label2: 'Peak',
        label3: 'Stream',
        scaleHint: 'Log-pitch C2–B7 · Dual-window FFT (2048/8192)',
        ariaLabel: 'Real-time CQT harmonic spectrogram from C2 to B7',
      };
    case 'soundstage':
      return {
        label1: 'Dynamic',
        label2: 'Stereo Width',
        label3: 'Phase',
        scaleHint: '45° M/S Hall Goniometer · L/R Pre-volume · Phase Correlation',
        ariaLabel: 'Real-time stereo soundstage goniometer and phase correlation meter',
      };
    case 'halo':
      return {
        label1: 'Dynamic',
        label2: 'Dominant Pitch',
        label3: 'Tonality',
        scaleHint: '12-Pitch Circle-of-Fifths Chromagram · Bass-weighted',
        ariaLabel: 'Real-time Circle-of-Fifths harmonic chromagram halo',
      };
    default:
      return {
        label1: 'Dynamic',
        label2: 'Peak',
        label3: 'Stream',
        scaleHint: 'Log-pitch C2–B7 · -66 to -4 dBFS · Pre-volume',
        ariaLabel: 'Real-time musical log-pitch spectrum from C2 to B7',
      };
  }
}

export function VisualizerCanvas({
  mode,
  isPlaying,
  isMotionPaused,
  trackId,
  tonality = null,
  variant = 'card',
}: VisualizerCanvasProps) {
  const containerRef = useRef<HTMLDivElement>(null);
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const readout1Ref = useRef<HTMLElement>(null);
  const readout2Ref = useRef<HTMLElement>(null);
  const readout3Ref = useRef<HTMLElement>(null);

  const modeRef = useRef<VisualizerMode>(mode);
  const isPlayingRef = useRef<boolean>(isPlaying);
  const isMotionPausedRef = useRef<boolean>(isMotionPaused);
  const tonalityRef = useRef<TonalitySnapshot | null>(tonality);
  modeRef.current = mode;
  isPlayingRef.current = isPlaying;
  isMotionPausedRef.current = isMotionPaused;
  tonalityRef.current = tonality;

  // Persistent DSP smoothing buffers across renders (zero React state churn)
  const smoothedBinsRef = useRef<Float32Array>(new Float32Array(VISUALIZER_BIN_COUNT));
  const peakHoldRef = useRef<Float32Array>(new Float32Array(VISUALIZER_BIN_COUNT));
  const smoothedChromaRef = useRef<Float32Array>(new Float32Array(VISUALIZER_CHROMA_COUNT));
  const chromaPeakRef = useRef<Float32Array>(new Float32Array(VISUALIZER_CHROMA_COUNT));
  const soundstageHistoryRef = useRef<Int8Array[]>([]);
  const specBufferRef = useRef<HTMLCanvasElement | null>(null);
  const paletteRef = useRef<CanvasPalette | null>(null);
  const lastTrackIdRef = useRef<string | null>(trackId);
  const lastAudioSeqRef = useRef<number>(-1);
  const wakeLoopRef = useRef<(() => void) | null>(null);

  // Acquire desktop Rust audio tap whenever mounted and motion is not paused
  useEffect(() => {
    if (isMotionPaused) {
      return undefined;
    }
    return acquireVisualizerStream();
  }, [isMotionPaused]);

  // Clear spectrogram, soundstage trails, and peak holds on track switch
  useEffect(() => {
    if (lastTrackIdRef.current !== trackId) {
      lastTrackIdRef.current = trackId;
      smoothedBinsRef.current.fill(0);
      peakHoldRef.current.fill(0);
      smoothedChromaRef.current.fill(0);
      chromaPeakRef.current.fill(0);
      soundstageHistoryRef.current = [];
      lastAudioSeqRef.current = -1;
      const buf = specBufferRef.current;
      if (buf && paletteRef.current) {
        const sctx = buf.getContext('2d');
        if (sctx) {
          sctx.fillStyle = paletteRef.current.bg;
          sctx.fillRect(0, 0, buf.width, buf.height);
        }
      }
      wakeLoopRef.current?.();
    }
  }, [trackId]);

  // Wake rAF loop when playback state, mode, tonality, or motion pause changes
  useEffect(() => {
    wakeLoopRef.current?.();
  }, [isPlaying, isMotionPaused, mode, tonality]);

  useEffect(() => {
    const canvas = canvasRef.current;
    const container = containerRef.current;
    if (!canvas || !container) {
      return undefined;
    }

    if (!specBufferRef.current) {
      const offscreen = document.createElement('canvas');
      offscreen.width = SPECTROGRAM_WIDTH;
      offscreen.height = VISUALIZER_BIN_COUNT;
      specBufferRef.current = offscreen;
    }

    const clearSpecBuffer = (pal: CanvasPalette) => {
      const buf = specBufferRef.current;
      if (!buf) return;
      const sctx = buf.getContext('2d');
      if (!sctx) return;
      sctx.fillStyle = pal.bg;
      sctx.fillRect(0, 0, buf.width, buf.height);
    };

    paletteRef.current = readCanvasPalette();
    clearSpecBuffer(paletteRef.current);

    let cssWidth = container.clientWidth;
    let cssHeight = container.clientHeight;
    let dpr = Math.min(window.devicePixelRatio || 1, 2);

    const resizeCanvas = () => {
      cssWidth = container.clientWidth;
      cssHeight = container.clientHeight;
      if (cssWidth <= 0 || cssHeight <= 0) return;
      dpr = Math.min(window.devicePixelRatio || 1, 2);
      const nextW = Math.round(cssWidth * dpr);
      const nextH = Math.round(cssHeight * dpr);
      if (canvas.width !== nextW || canvas.height !== nextH) {
        canvas.width = nextW;
        canvas.height = nextH;
      }
    };
    resizeCanvas();

    const resizeObserver = new ResizeObserver(() => {
      resizeCanvas();
      wakeLoopRef.current?.();
    });
    resizeObserver.observe(container);

    // Track live Aria theme & accent preset mutations
    const themeObserver = new MutationObserver(() => {
      const prevLight = paletteRef.current?.isLight;
      paletteRef.current = readCanvasPalette();
      if (prevLight !== paletteRef.current.isLight) {
        clearSpecBuffer(paletteRef.current);
      }
      wakeLoopRef.current?.();
    });
    themeObserver.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ['data-theme', 'style'],
    });

    const reducedMotionQuery =
      typeof window.matchMedia === 'function'
        ? window.matchMedia('(prefers-reduced-motion: reduce)')
        : null;

    let rafId: number | null = null;
    let lastTs = performance.now();
    let readoutAccum = 0;
    let smoothedRmsDb = -96;
    let smoothedPeakDb = -96;
    let smoothedLeftDb = -96;
    let smoothedRightDb = -96;
    let smoothedPhase = 0;
    let smoothedWidth = 0;

    const drawSpectrum = (ctx: CanvasRenderingContext2D, w: number, h: number, pal: CanvasPalette) => {
      ctx.fillStyle = pal.bg;
      ctx.fillRect(0, 0, w, h);

      const padL = 36;
      const padR = 14;
      const padT = 14;
      const padB = 24;
      const plotW = Math.max(10, w - padL - padR);
      const plotH = Math.max(10, h - padT - padB);
      const bins = smoothedBinsRef.current;
      const peaks = peakHoldRef.current;

      ctx.strokeStyle = pal.grid;
      ctx.lineWidth = 1;
      for (const frac of [0.25, 0.5, 0.75]) {
        const y = padT + plotH * frac;
        ctx.beginPath();
        ctx.moveTo(padL, y);
        ctx.lineTo(w - padR, y);
        ctx.stroke();
      }

      ctx.font = '11px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace';
      ctx.fillStyle = pal.text;
      ctx.textAlign = 'center';
      for (let idx = 0; idx < OCTAVE_LABELS.length; idx += 1) {
        const x = padL + ((idx * 12) / (VISUALIZER_BIN_COUNT - 1)) * plotW;
        ctx.strokeStyle = pal.grid;
        ctx.beginPath();
        ctx.moveTo(x, padT);
        ctx.lineTo(x, padT + plotH);
        ctx.stroke();
        ctx.fillText(OCTAVE_LABELS[idx], x, h - 7);
      }
      ctx.textAlign = 'right';
      ctx.fillText('-18', padL - 6, padT + plotH * 0.25 + 4);
      ctx.fillText('-48', padL - 6, padT + plotH * 0.75 + 4);

      // Gentle peak-hold whisper ridge
      ctx.beginPath();
      for (let i = 0; i < VISUALIZER_BIN_COUNT; i += 1) {
        const x = padL + (i / (VISUALIZER_BIN_COUNT - 1)) * plotW;
        const y = padT + plotH * (1 - Math.min(1, peaks[i] * 0.96));
        if (i === 0) ctx.moveTo(x, y);
        else ctx.lineTo(x, y);
      }
      ctx.strokeStyle = pal.peakStroke;
      ctx.lineWidth = 1;
      ctx.stroke();

      // Smooth quadratic curve fill
      const pts: [number, number][] = new Array(VISUALIZER_BIN_COUNT);
      for (let i = 0; i < VISUALIZER_BIN_COUNT; i += 1) {
        pts[i] = [
          padL + (i / (VISUALIZER_BIN_COUNT - 1)) * plotW,
          padT + plotH * (1 - Math.min(1, bins[i] * 0.96)),
        ];
      }

      ctx.beginPath();
      ctx.moveTo(padL, padT + plotH);
      ctx.lineTo(pts[0][0], pts[0][1]);
      for (let i = 0; i < pts.length - 1; i += 1) {
        const mx = (pts[i][0] + pts[i + 1][0]) * 0.5;
        const my = (pts[i][1] + pts[i + 1][1]) * 0.5;
        ctx.quadraticCurveTo(pts[i][0], pts[i][1], mx, my);
      }
      ctx.lineTo(pts[pts.length - 1][0], pts[pts.length - 1][1]);
      ctx.lineTo(padL + plotW, padT + plotH);
      ctx.closePath();

      const grad = ctx.createLinearGradient(0, padT, 0, padT + plotH);
      grad.addColorStop(0, pal.accentFillTop);
      grad.addColorStop(1, pal.accentFillBot);
      ctx.fillStyle = grad;
      ctx.fill();

      ctx.beginPath();
      ctx.moveTo(pts[0][0], pts[0][1]);
      for (let i = 0; i < pts.length - 1; i += 1) {
        const mx = (pts[i][0] + pts[i + 1][0]) * 0.5;
        const my = (pts[i][1] + pts[i + 1][1]) * 0.5;
        ctx.quadraticCurveTo(pts[i][0], pts[i][1], mx, my);
      }
      ctx.lineTo(pts[pts.length - 1][0], pts[pts.length - 1][1]);
      ctx.strokeStyle = pal.accentStrong;
      ctx.lineWidth = variant === 'theater' ? 2.2 : 1.8;
      ctx.stroke();
    };

    const drawSpectrogram = (
      ctx: CanvasRenderingContext2D,
      w: number,
      h: number,
      pal: CanvasPalette,
    ) => {
      const padL = 36;
      const padR = 10;
      const padT = 10;
      const padB = 12;
      const plotW = Math.max(10, w - padL - padR);
      const plotH = Math.max(10, h - padT - padB);

      ctx.fillStyle = pal.bg;
      ctx.fillRect(0, 0, w, h);

      const buf = specBufferRef.current;
      if (buf) {
        ctx.imageSmoothingEnabled = true;
        ctx.drawImage(buf, padL, padT, plotW, plotH);
      }

      ctx.font = '11px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace';
      ctx.fillStyle = pal.text;
      ctx.textAlign = 'right';
      ctx.strokeStyle = pal.grid;
      ctx.lineWidth = 1;
      for (let idx = 0; idx < OCTAVE_LABELS.length; idx += 1) {
        const fracFromBottom = (idx * 12) / (VISUALIZER_BIN_COUNT - 1);
        const y = padT + plotH * (1 - fracFromBottom);
        ctx.fillText(OCTAVE_LABELS[idx], padL - 6, y + 4);
        ctx.beginPath();
        ctx.moveTo(padL, y);
        ctx.lineTo(padL + plotW, y);
        ctx.stroke();
      }
    };

    const drawSoundstage = (
      ctx: CanvasRenderingContext2D,
      w: number,
      h: number,
      pal: CanvasPalette,
    ) => {
      ctx.fillStyle = pal.bg;
      ctx.fillRect(0, 0, w, h);

      const cx = w * 0.5;
      const bottomBarSpace = 34;
      const topPad = 24;
      const cy = h - bottomBarSpace;
      const r = Math.max(36, Math.min((w - 112) * 0.48, cy - topPad));

      // Flanking pre-volume L / R level meters
      const meterW = 6;
      const meterH = Math.max(40, r * 0.88);
      const meterTop = cy - meterH;
      const leftMeterX = Math.max(16, cx - r - 38);
      const rightMeterX = Math.min(w - 16 - meterW, cx + r + 32);

      const drawMeter = (mx: number, db: number, label: string) => {
        const frac = dbToUnit(db);
        ctx.fillStyle = pal.grid;
        ctx.fillRect(mx, meterTop, meterW, meterH);
        const fillH = frac * meterH;
        if (fillH > 0.5) {
          const mGrad = ctx.createLinearGradient(0, meterTop, 0, meterTop + meterH);
          mGrad.addColorStop(0, pal.sharpColor);
          mGrad.addColorStop(0.35, pal.accentStrong);
          mGrad.addColorStop(1, pal.flatColor);
          ctx.fillStyle = mGrad;
          ctx.fillRect(mx, meterTop + meterH - fillH, meterW, fillH);
        }
        ctx.font = '11px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace';
        ctx.fillStyle = pal.text;
        ctx.textAlign = 'center';
        ctx.fillText(label, mx + meterW * 0.5, cy + 14);
      };
      drawMeter(leftMeterX, smoothedLeftDb, 'L');
      drawMeter(rightMeterX, smoothedRightDb, 'R');

      // Concentric concert-hall acoustic fan arcs
      ctx.strokeStyle = pal.grid;
      ctx.lineWidth = 1;
      for (const frac of [0.33, 0.66, 1.0]) {
        ctx.beginPath();
        ctx.arc(cx, cy, r * frac, Math.PI, 0);
        ctx.stroke();
      }
      // Baseline
      ctx.beginPath();
      ctx.moveTo(cx - r, cy);
      ctx.lineTo(cx + r, cy);
      ctx.stroke();

      // L (-45°), CENTER (0°), R (+45°) guide rays
      for (const ang of [-Math.PI * 0.75, -Math.PI * 0.5, -Math.PI * 0.25]) {
        ctx.beginPath();
        ctx.moveTo(cx, cy);
        ctx.lineTo(cx + Math.cos(ang) * r, cy + Math.sin(ang) * r);
        ctx.stroke();
      }

      ctx.font = '11px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace';
      ctx.fillStyle = pal.text;
      ctx.textAlign = 'center';
      ctx.fillText('L', cx - r * 0.76, cy - r * 0.72);
      ctx.fillText('CENTER', cx, cy - r - 7);
      ctx.fillText('R', cx + r * 0.76, cy - r * 0.72);

      // Phosphor persistence stereo goniometer trails (oldest -> newest)
      const history = soundstageHistoryRef.current;
      const [ar, ag, ab] = pal.accentRgb;
      const [fr, fg, fb] = pal.flatRgb;

      for (let hIdx = 0; hIdx < history.length; hIdx += 1) {
        const pts = history[hIdx];
        const ageFrac = history.length === 1 ? 1 : (hIdx + 1) / history.length;
        const isNewest = hIdx === history.length - 1;
        const traceAlpha = isNewest ? (pal.isLight ? 0.62 : 0.56) : ageFrac * 0.22;
        const dotAlpha = isNewest ? (pal.isLight ? 0.85 : 0.82) : ageFrac * 0.28;

        ctx.beginPath();
        let started = false;
        for (let i = 0; i + 1 < pts.length; i += 2) {
          let sx = pts[i] / 127;
          let sy = pts[i + 1] / 127;
          // Fold lower hemisphere by negating BOTH x and y to preserve true L/R diagonal angle
          if (sy < 0) {
            sx = -sx;
            sy = -sy;
          }
          const px = cx + sx * r * 0.94;
          const py = cy - sy * r * 0.94;
          if (!started) {
            ctx.moveTo(px, py);
            started = true;
          } else {
            ctx.lineTo(px, py);
          }
        }
        ctx.strokeStyle = `rgba(${ar}, ${ag}, ${ab}, ${traceAlpha.toFixed(3)})`;
        ctx.lineWidth = isNewest ? (variant === 'theater' ? 1.8 : 1.45) : 1;
        ctx.stroke();

        // Luminous sample constellation dots
        const dotStride = isNewest ? 2 : 4;
        const dotRadius = isNewest ? (variant === 'theater' ? 2.0 : 1.65) : 1.25;
        for (let i = 0; i + 1 < pts.length; i += dotStride * 2) {
          let sx = pts[i] / 127;
          let sy = pts[i + 1] / 127;
          if (sy < 0) {
            sx = -sx;
            sy = -sy;
          }
          const px = cx + sx * r * 0.94;
          const py = cy - sy * r * 0.94;
          const useAccent = (i / 2) % 2 === 0;
          ctx.fillStyle = useAccent
            ? `rgba(${ar}, ${ag}, ${ab}, ${dotAlpha.toFixed(3)})`
            : `rgba(${fr}, ${fg}, ${fb}, ${(dotAlpha * 0.85).toFixed(3)})`;
          ctx.beginPath();
          ctx.arc(px, py, dotRadius, 0, Math.PI * 2);
          ctx.fill();
        }
      }

      // Phase correlation bar (-1 .. 0 .. +1) at bottom
      const barW = Math.min(280, Math.max(120, w * 0.42));
      const bx = cx - barW * 0.5;
      const by = h - 16;
      const barH = 5;
      ctx.fillStyle = pal.grid;
      ctx.fillRect(bx, by, barW, barH);

      // Center zero tick
      ctx.fillStyle = pal.text;
      ctx.fillRect(cx - 0.5, by - 2, 1, barH + 4);

      const clampedPhase = Math.max(-1, Math.min(1, smoothedPhase));
      const phaseW = (clampedPhase * 0.5) * barW;
      ctx.fillStyle = clampedPhase >= 0 ? pal.parallelColor : pal.sharpColor;
      if (phaseW >= 0) {
        ctx.fillRect(cx, by, phaseW, barH);
      } else {
        ctx.fillRect(cx + phaseW, by, -phaseW, barH);
      }

      // Needle cap
      const needleX = cx + phaseW;
      ctx.fillStyle = pal.textStrong;
      ctx.fillRect(needleX - 1, by - 1.5, 2, barH + 3);

      ctx.font = '11px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace';
      ctx.fillStyle = pal.text;
      ctx.textAlign = 'right';
      ctx.fillText('-1', bx - 7, by + 5.5);
      ctx.textAlign = 'left';
      ctx.fillText('+1', bx + barW + 7, by + 5.5);
    };

    const drawHalo = (
      ctx: CanvasRenderingContext2D,
      w: number,
      h: number,
      pal: CanvasPalette,
    ) => {
      ctx.fillStyle = pal.bg;
      ctx.fillRect(0, 0, w, h);

      const cx = w * 0.5;
      const cy = h * 0.5;
      const maxR = Math.max(40, Math.min(w, h) * 0.37);
      const innerR = maxR * 0.35;
      const chroma = smoothedChromaRef.current;
      const chromaPeaks = chromaPeakRef.current;

      // Resolve live tonality sync (zero React re-renders)
      const currentTonality = tonalityRef.current;
      const activeTonalitySeg = currentTonality
        ? findActiveTonalitySegment(currentTonality, getPlaybackPositionMs())?.segment ?? null
        : null;
      const homeCircleIdx = currentTonality?.homeKey?.circleIndex ?? null;
      const activeCircleIdx = activeTonalitySeg?.key?.circleIndex ?? homeCircleIdx;
      const activeKeyColor = activeTonalitySeg
        ? tonalityCategoryColor(activeTonalitySeg.category, pal)
        : pal.accentStrong;

      // Concentric reference circles & 12 radial fifths spokes
      ctx.strokeStyle = pal.grid;
      ctx.lineWidth = 1;
      for (const frac of [0.35, 0.68, 1.0]) {
        ctx.beginPath();
        ctx.arc(cx, cy, maxR * frac, 0, Math.PI * 2);
        ctx.stroke();
      }
      for (let k = 0; k < VISUALIZER_CHROMA_COUNT; k += 1) {
        const ang = -Math.PI * 0.5 + (k / VISUALIZER_CHROMA_COUNT) * Math.PI * 2;
        ctx.beginPath();
        ctx.moveTo(cx + Math.cos(ang) * innerR, cy + Math.sin(ang) * innerR);
        ctx.lineTo(cx + Math.cos(ang) * maxR, cy + Math.sin(ang) * maxR);
        ctx.stroke();
      }

      // Subtle outer peak-hold halo
      const peakPts: [number, number][] = new Array(VISUALIZER_CHROMA_COUNT);
      const pts: [number, number][] = new Array(VISUALIZER_CHROMA_COUNT);
      let strongestIdx = 0;
      let strongestVal = 0;
      for (let k = 0; k < VISUALIZER_CHROMA_COUNT; k += 1) {
        const ang = -Math.PI * 0.5 + (k / VISUALIZER_CHROMA_COUNT) * Math.PI * 2;
        const val = chroma[k];
        if (val > strongestVal) {
          strongestVal = val;
          strongestIdx = k;
        }
        const rad = innerR + val * (maxR - innerR) * 1.02;
        const peakRad = innerR + chromaPeaks[k] * (maxR - innerR) * 1.02;
        pts[k] = [cx + Math.cos(ang) * rad, cy + Math.sin(ang) * rad];
        peakPts[k] = [cx + Math.cos(ang) * peakRad, cy + Math.sin(ang) * peakRad];
      }

      const traceClosedSmooth = (poly: [number, number][]) => {
        ctx.beginPath();
        const n = poly.length;
        const startMidX = (poly[n - 1][0] + poly[0][0]) * 0.5;
        const startMidY = (poly[n - 1][1] + poly[0][1]) * 0.5;
        ctx.moveTo(startMidX, startMidY);
        for (let k = 0; k < n; k += 1) {
          const curr = poly[k];
          const next = poly[(k + 1) % n];
          const mx = (curr[0] + next[0]) * 0.5;
          const my = (curr[1] + next[1]) * 0.5;
          ctx.quadraticCurveTo(curr[0], curr[1], mx, my);
        }
        ctx.closePath();
      };

      // Peak whisper outline
      traceClosedSmooth(peakPts);
      ctx.strokeStyle = pal.peakStroke;
      ctx.lineWidth = 1;
      ctx.stroke();

      // Main harmonic bloom
      traceClosedSmooth(pts);
      const radGrad = ctx.createRadialGradient(cx, cy, innerR * 0.4, cx, cy, maxR);
      radGrad.addColorStop(0, pal.accentFillBot);
      radGrad.addColorStop(1, pal.accentFillTop);
      ctx.fillStyle = radGrad;
      ctx.fill();
      ctx.strokeStyle = pal.accentStrong;
      ctx.lineWidth = variant === 'theater' ? 2.1 : 1.7;
      ctx.stroke();

      // Perimeter pitch-class nodes + labels
      const labelOffset = variant === 'theater' ? 19 : 16;
      ctx.textAlign = 'center';
      ctx.textBaseline = 'middle';
      for (let k = 0; k < VISUALIZER_CHROMA_COUNT; k += 1) {
        const ang = -Math.PI * 0.5 + (k / VISUALIZER_CHROMA_COUNT) * Math.PI * 2;
        const [px, py] = pts[k];
        const isActiveKey = activeCircleIdx === k;
        const isHomeKey = homeCircleIdx === k;
        const isPeakLive = strongestVal > 0.08 && strongestIdx === k;

        if (isActiveKey || isHomeKey) {
          ctx.strokeStyle = isActiveKey ? activeKeyColor : pal.homeColor;
          ctx.lineWidth = 1.5;
          ctx.beginPath();
          ctx.arc(px, py, 6.2, 0, Math.PI * 2);
          ctx.stroke();
        }

        ctx.fillStyle = isActiveKey
          ? activeKeyColor
          : isPeakLive
            ? pal.accentStrong
            : pal.flatColor;
        ctx.beginPath();
        ctx.arc(px, py, isActiveKey || isPeakLive ? 3.8 : 2.5, 0, Math.PI * 2);
        ctx.fill();

        const lx = cx + Math.cos(ang) * (maxR + labelOffset);
        const ly = cy + Math.sin(ang) * (maxR + labelOffset);
        ctx.font =
          isActiveKey || isHomeKey
            ? '700 12px -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif'
            : '500 11px -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif';
        ctx.fillStyle = isActiveKey
          ? activeKeyColor
          : isHomeKey
            ? pal.homeColor
            : isPeakLive
              ? pal.textStrong
              : pal.text;
        ctx.fillText(FIFTHS_LABELS[k], lx, ly);
      }

      // Center medallion showing live active tonality or dominant live pitch class
      ctx.fillStyle = pal.bg;
      ctx.beginPath();
      ctx.arc(cx, cy, innerR - 1, 0, Math.PI * 2);
      ctx.fill();

      const centerMain =
        activeTonalitySeg?.key?.shortLabel ??
        currentTonality?.homeKey?.shortLabel ??
        (strongestVal > 0.08 ? FIFTHS_LABELS[strongestIdx] : '—');
      const centerSub =
        activeTonalitySeg && activeTonalitySeg.romanNumeral !== '—'
          ? activeTonalitySeg.romanNumeral
          : currentTonality?.homeKey
            ? 'Home'
            : strongestVal > 0.08
              ? 'Live'
              : '';

      ctx.font = `600 ${variant === 'theater' ? 14 : 12}px -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif`;
      ctx.fillStyle = activeTonalitySeg ? activeKeyColor : pal.textStrong;
      ctx.fillText(centerMain, cx, centerSub ? cy - 6 : cy);
      if (centerSub) {
        ctx.font = '500 11px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace';
        ctx.fillStyle = pal.text;
        ctx.fillText(centerSub, cx, cy + 9);
      }
      ctx.textBaseline = 'alphabetic';
    };

    const stepAndRender = (now: number) => {
      rafId = null;
      if (document.visibilityState === 'hidden') {
        return;
      }

      const dt = Math.min(0.05, Math.max(0.004, (now - lastTs) / 1000));
      lastTs = now;

      const pal = paletteRef.current ?? readCanvasPalette();
      const frame = getLatestVisualizerFrame();
      const reducedMotion = Boolean(reducedMotionQuery?.matches);
      const pausedMotion = isMotionPausedRef.current;
      const playing = isPlayingRef.current;
      const hasLiveSignal = playing && frame.active && !pausedMotion;

      const bins = smoothedBinsRef.current;
      const peaks = peakHoldRef.current;
      const chroma = smoothedChromaRef.current;
      const chromaPeaks = chromaPeakRef.current;
      const attack = reducedMotion ? 0.14 : 0.32;
      const release = reducedMotion ? 0.05 : 0.095;
      const peakDecay = (reducedMotion ? 0.12 : 0.22) * dt;

      let maxResidual = 0;
      if (!pausedMotion) {
        for (let i = 0; i < VISUALIZER_BIN_COUNT; i += 1) {
          const target = hasLiveSignal ? (frame.bins[i] ?? 0) / 255 : 0;
          const alpha = target > bins[i] ? attack : release;
          bins[i] += (target - bins[i]) * alpha;
          if (bins[i] < 0.0015) bins[i] = 0;
          peaks[i] = Math.max(bins[i], peaks[i] - peakDecay);
          if (peaks[i] < 0.0015) peaks[i] = 0;
          if (peaks[i] > maxResidual) maxResidual = peaks[i];
        }

        for (let k = 0; k < VISUALIZER_CHROMA_COUNT; k += 1) {
          const target = hasLiveSignal ? (frame.chromaFifths?.[k] ?? 0) / 255 : 0;
          const alpha = target > chroma[k] ? (reducedMotion ? 0.14 : 0.26) : (reducedMotion ? 0.05 : 0.1);
          chroma[k] += (target - chroma[k]) * alpha;
          if (chroma[k] < 0.0015) chroma[k] = 0;
          chromaPeaks[k] = Math.max(chroma[k], chromaPeaks[k] - peakDecay * 0.85);
          if (chromaPeaks[k] < 0.0015) chromaPeaks[k] = 0;
          if (chromaPeaks[k] > maxResidual) maxResidual = chromaPeaks[k];
        }

        const targetRms = hasLiveSignal ? frame.rmsDb : -96;
        const targetPeak = hasLiveSignal ? frame.peakDb : -96;
        const targetLeft = hasLiveSignal ? (frame.leftRmsDb ?? frame.rmsDb) : -96;
        const targetRight = hasLiveSignal ? (frame.rightRmsDb ?? frame.rmsDb) : -96;
        const targetPhase = hasLiveSignal ? (frame.phaseCorrelation ?? 0) : 0;
        const targetWidth = hasLiveSignal ? (frame.stereoWidth ?? 0) : 0;

        smoothedRmsDb += (targetRms - smoothedRmsDb) * 0.2;
        smoothedPeakDb += (targetPeak - smoothedPeakDb) * 0.25;
        smoothedLeftDb += (targetLeft - smoothedLeftDb) * 0.22;
        smoothedRightDb += (targetRight - smoothedRightDb) * 0.22;
        smoothedPhase += (targetPhase - smoothedPhase) * 0.16;
        smoothedWidth += (targetWidth - smoothedWidth) * 0.16;

        // Advance frame-synced buffers (spectrogram & soundstage phosphor trail) on fresh frames
        if (hasLiveSignal && frame.sequence !== lastAudioSeqRef.current) {
          lastAudioSeqRef.current = frame.sequence;

          if (modeRef.current === 'spectrogram' && specBufferRef.current) {
            const buf = specBufferRef.current;
            const sctx = buf.getContext('2d');
            if (sctx) {
              const stepPx = reducedMotion ? 1 : 2;
              sctx.drawImage(buf, -stepPx, 0);
              for (let i = 0; i < VISUALIZER_BIN_COUNT; i += 1) {
                const v = Math.min(1, Math.pow(bins[i], 0.88));
                sctx.fillStyle = spectrogramColor(v, pal);
                sctx.fillRect(buf.width - stepPx, buf.height - 1 - i, stepPx, 1);
              }
            }
          }

          const rawPts = frame.soundstagePoints;
          if (rawPts && rawPts.length >= 4) {
            const copy = new Int8Array(rawPts.length);
            for (let i = 0; i < rawPts.length; i += 1) {
              copy[i] = rawPts[i];
            }
            const history = soundstageHistoryRef.current;
            history.push(copy);
            const maxFrames = reducedMotion ? 2 : SOUNDSTAGE_TRAIL_FRAMES;
            while (history.length > maxFrames) {
              history.shift();
            }
          }
        } else if (!hasLiveSignal && soundstageHistoryRef.current.length > 0) {
          // Gently drain phosphor trail to empty when playback stops
          soundstageHistoryRef.current.shift();
          if (soundstageHistoryRef.current.length > 0) {
            maxResidual = Math.max(maxResidual, 0.05);
          }
        }
      }

      if (cssWidth > 0 && cssHeight > 0) {
        const ctx = canvas.getContext('2d');
        if (ctx) {
          ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
          if (modeRef.current === 'spectrogram') {
            drawSpectrogram(ctx, cssWidth, cssHeight, pal);
          } else if (modeRef.current === 'soundstage') {
            drawSoundstage(ctx, cssWidth, cssHeight, pal);
          } else if (modeRef.current === 'halo') {
            drawHalo(ctx, cssWidth, cssHeight, pal);
          } else {
            drawSpectrum(ctx, cssWidth, cssHeight, pal);
          }
        }
      }

      readoutAccum += dt;
      if (readoutAccum >= 0.14) {
        readoutAccum = 0;
        const mark = formatDynamicMarking(smoothedRmsDb);
        const dynText = smoothedRmsDb <= -62 ? '—' : `${mark} · ${smoothedRmsDb.toFixed(1)} dBFS`;
        if (readout1Ref.current) {
          readout1Ref.current.textContent = dynText;
        }

        if (modeRef.current === 'soundstage') {
          if (readout2Ref.current) {
            readout2Ref.current.textContent =
              smoothedRmsDb <= -62 ? '—' : `${Math.round(smoothedWidth * 100)}%`;
          }
          if (readout3Ref.current) {
            readout3Ref.current.textContent =
              smoothedRmsDb <= -62
                ? '—'
                : `${smoothedPhase >= 0 ? '+' : ''}${smoothedPhase.toFixed(2)}`;
          }
        } else if (modeRef.current === 'halo') {
          let topIdx = 0;
          let topVal = 0;
          for (let k = 0; k < VISUALIZER_CHROMA_COUNT; k += 1) {
            if (chroma[k] > topVal) {
              topVal = chroma[k];
              topIdx = k;
            }
          }
          if (readout2Ref.current) {
            readout2Ref.current.textContent = topVal > 0.08 ? FIFTHS_LABELS[topIdx] : '—';
          }
          if (readout3Ref.current) {
            const curTon = tonalityRef.current;
            const seg = curTon
              ? findActiveTonalitySegment(curTon, getPlaybackPositionMs())?.segment ?? null
              : null;
            if (seg?.key) {
              readout3Ref.current.textContent =
                seg.romanNumeral !== '—'
                  ? `${seg.key.shortLabel} (${seg.romanNumeral})`
                  : seg.key.shortLabel;
            } else if (curTon?.homeKey) {
              readout3Ref.current.textContent = curTon.homeKey.shortLabel;
            } else {
              readout3Ref.current.textContent = '—';
            }
          }
        } else {
          if (readout2Ref.current) {
            readout2Ref.current.textContent =
              smoothedPeakDb <= -62 ? '—' : `${smoothedPeakDb.toFixed(1)} dBFS`;
          }
          if (readout3Ref.current) {
            readout3Ref.current.textContent = formatSampleRateShort(frame.sampleRate);
          }
        }
      }

      // Stop rAF completely when paused and fully decayed to silence (zero idle GPU/CPU)
      if (!pausedMotion && (playing || maxResidual > 0.002)) {
        rafId = window.requestAnimationFrame(stepAndRender);
      }
    };

    const wake = () => {
      if (rafId === null && document.visibilityState !== 'hidden') {
        lastTs = performance.now();
        rafId = window.requestAnimationFrame(stepAndRender);
      }
    };
    wakeLoopRef.current = wake;

    const handleVisibility = () => {
      if (document.visibilityState === 'hidden') {
        if (rafId !== null) {
          window.cancelAnimationFrame(rafId);
          rafId = null;
        }
      } else {
        wake();
      }
    };
    document.addEventListener('visibilitychange', handleVisibility);

    wake();

    return () => {
      wakeLoopRef.current = null;
      document.removeEventListener('visibilitychange', handleVisibility);
      resizeObserver.disconnect();
      themeObserver.disconnect();
      if (rafId !== null) {
        window.cancelAnimationFrame(rafId);
        rafId = null;
      }
    };
  }, [variant]);

  const labels = modeReadoutLabels(mode);

  return (
    <div className="visualizer-surface">
      <div
        className={`visualizer-stage${variant === 'theater' ? ' visualizer-stage--theater' : ''}`}
        ref={containerRef}
      >
        <canvas
          aria-label={labels.ariaLabel}
          className="visualizer-stage__canvas"
          ref={canvasRef}
          role="img"
        />
        {isMotionPaused ? (
          <div className="visualizer-stage__paused-badge">Visualization paused</div>
        ) : null}
      </div>
      <div className="visualizer-readout">
        <div className="visualizer-readout__metrics">
          <span className="visualizer-readout__item">
            <span className="visualizer-readout__label">{labels.label1}</span>
            <strong className="visualizer-readout__value" ref={readout1Ref}>
              —
            </strong>
          </span>
          <span className="visualizer-readout__item">
            <span className="visualizer-readout__label">{labels.label2}</span>
            <strong className="visualizer-readout__value" ref={readout2Ref}>
              —
            </strong>
          </span>
          <span className="visualizer-readout__item">
            <span className="visualizer-readout__label">{labels.label3}</span>
            <strong className="visualizer-readout__value" ref={readout3Ref}>
              —
            </strong>
          </span>
        </div>
        <span className="visualizer-readout__scale">{labels.scaleHint}</span>
      </div>
    </div>
  );
}
