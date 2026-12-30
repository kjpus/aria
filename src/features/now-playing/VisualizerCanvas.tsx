import { useEffect, useRef } from 'react';
import {
  VISUALIZER_BIN_COUNT,
  acquireVisualizerStream,
  getLatestVisualizerFrame,
} from '../../lib/visualizer-store';
import type { VisualizerMode } from '../../types/aria';

type VisualizerCanvasProps = {
  mode: VisualizerMode;
  isPlaying: boolean;
  isMotionPaused: boolean;
  trackId: string | null;
  variant?: 'card' | 'theater';
};

type CanvasPalette = {
  isLight: boolean;
  bg: string;
  grid: string;
  text: string;
  accentRgb: [number, number, number];
  accentStrong: string;
  accentFillTop: string;
  accentFillBot: string;
  peakStroke: string;
  flatRgb: [number, number, number];
  sharpRgb: [number, number, number];
};

const OCTAVE_LABELS = ['C2', 'C3', 'C4', 'C5', 'C6', 'C7'] as const;
const SPECTROGRAM_WIDTH = 480;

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
  const flatColor = style.getPropertyValue('--tonal-flat').trim() || (isLight ? '#3c75a6' : '#6b9bc4');
  const sharpColor =
    style.getPropertyValue('--tonal-sharp').trim() || (isLight ? '#c46535' : '#d98254');
  const muted = style.getPropertyValue('--muted').trim() || (isLight ? '#64748b' : '#8b99a7');

  const accentRgb = parseCssColorToRgb(accentHex, isLight ? [176, 133, 51] : [212, 175, 101]);
  const flatRgb = parseCssColorToRgb(flatColor, isLight ? [60, 117, 166] : [107, 155, 196]);
  const sharpRgb = parseCssColorToRgb(sharpColor, isLight ? [196, 101, 53] : [217, 130, 84]);
  const [ar, ag, ab] = accentRgb;

  return {
    isLight,
    bg: isLight ? '#f5f1e8' : '#0d1118',
    grid: isLight ? 'rgba(26, 32, 44, 0.09)' : 'rgba(255, 255, 255, 0.07)',
    text: muted,
    accentRgb,
    accentStrong,
    accentFillTop: `rgba(${ar}, ${ag}, ${ab}, ${isLight ? 0.36 : 0.34})`,
    accentFillBot: `rgba(${ar}, ${ag}, ${ab}, 0.02)`,
    peakStroke: `rgba(${ar}, ${ag}, ${ab}, ${isLight ? 0.42 : 0.34})`,
    flatRgb,
    sharpRgb,
  };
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

export function isVisualizerStubMode(mode: VisualizerMode): boolean {
  return mode === 'soundstage' || mode === 'halo';
}

export function VisualizerCanvas({
  mode,
  isPlaying,
  isMotionPaused,
  trackId,
  variant = 'card',
}: VisualizerCanvasProps) {
  const containerRef = useRef<HTMLDivElement>(null);
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const dynamicReadoutRef = useRef<HTMLElement>(null);
  const peakReadoutRef = useRef<HTMLElement>(null);
  const rateReadoutRef = useRef<HTMLElement>(null);

  const modeRef = useRef<VisualizerMode>(mode);
  const isPlayingRef = useRef<boolean>(isPlaying);
  const isMotionPausedRef = useRef<boolean>(isMotionPaused);
  modeRef.current = mode;
  isPlayingRef.current = isPlaying;
  isMotionPausedRef.current = isMotionPaused;

  // Persistent DSP smoothing buffers across renders (zero React state churn)
  const smoothedBinsRef = useRef<Float32Array>(new Float32Array(VISUALIZER_BIN_COUNT));
  const peakHoldRef = useRef<Float32Array>(new Float32Array(VISUALIZER_BIN_COUNT));
  const specBufferRef = useRef<HTMLCanvasElement | null>(null);
  const paletteRef = useRef<CanvasPalette | null>(null);
  const lastTrackIdRef = useRef<string | null>(trackId);
  const lastSpecSeqRef = useRef<number>(-1);
  const wakeLoopRef = useRef<(() => void) | null>(null);

  const isStub = isVisualizerStubMode(mode);

  // Acquire desktop Rust audio tap ONLY when rendering an active (non-stub) mode and not paused
  useEffect(() => {
    if (isStub || isMotionPaused) {
      return undefined;
    }
    return acquireVisualizerStream();
  }, [isStub, isMotionPaused]);

  // Clear spectrogram history & reset peaks on track switch
  useEffect(() => {
    if (lastTrackIdRef.current !== trackId) {
      lastTrackIdRef.current = trackId;
      smoothedBinsRef.current.fill(0);
      peakHoldRef.current.fill(0);
      lastSpecSeqRef.current = -1;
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

  // Wake rAF loop when playback state, mode, or motion pause changes
  useEffect(() => {
    wakeLoopRef.current?.();
  }, [isPlaying, isMotionPaused, mode]);

  useEffect(() => {
    if (isStub) {
      return undefined;
    }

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

      // Horizontal dB guides
      ctx.strokeStyle = pal.grid;
      ctx.lineWidth = 1;
      for (const frac of [0.25, 0.5, 0.75]) {
        const y = padT + plotH * frac;
        ctx.beginPath();
        ctx.moveTo(padL, y);
        ctx.lineTo(w - padR, y);
        ctx.stroke();
      }

      // Octave guides (C2..C7)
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

      // Luminous top contour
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

      // Octave pitch markers on Y axis (C2 bottom -> C7 near top)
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

        const targetRms = hasLiveSignal ? frame.rmsDb : -96;
        const targetPeak = hasLiveSignal ? frame.peakDb : -96;
        smoothedRmsDb += (targetRms - smoothedRmsDb) * 0.2;
        smoothedPeakDb += (targetPeak - smoothedPeakDb) * 0.25;

        // Advance scrolling spectrogram only when a fresh audio frame arrives (prevents speed drift across 60/120/144Hz monitors)
        if (
          modeRef.current === 'spectrogram' &&
          hasLiveSignal &&
          frame.sequence !== lastSpecSeqRef.current &&
          specBufferRef.current
        ) {
          lastSpecSeqRef.current = frame.sequence;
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
      }

      if (cssWidth > 0 && cssHeight > 0) {
        const ctx = canvas.getContext('2d');
        if (ctx) {
          ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
          if (modeRef.current === 'spectrogram') {
            drawSpectrogram(ctx, cssWidth, cssHeight, pal);
          } else {
            drawSpectrum(ctx, cssWidth, cssHeight, pal);
          }
        }
      }

      readoutAccum += dt;
      if (readoutAccum >= 0.14) {
        readoutAccum = 0;
        const mark = formatDynamicMarking(smoothedRmsDb);
        if (dynamicReadoutRef.current) {
          dynamicReadoutRef.current.textContent =
            smoothedRmsDb <= -62 ? '—' : `${mark} · ${smoothedRmsDb.toFixed(1)} dBFS`;
        }
        if (peakReadoutRef.current) {
          peakReadoutRef.current.textContent =
            smoothedPeakDb <= -62 ? '—' : `${smoothedPeakDb.toFixed(1)} dBFS`;
        }
        if (rateReadoutRef.current) {
          rateReadoutRef.current.textContent = formatSampleRateShort(frame.sampleRate);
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
  }, [isStub, variant]);

  if (mode === 'soundstage' || mode === 'halo') {
    const isSoundstage = mode === 'soundstage';
    return (
      <div
        className={`visualizer-stage visualizer-stage--stub${variant === 'theater' ? ' visualizer-stage--theater' : ''}`}
      >
        <div className="visualizer-stub">
          <span className="visualizer-stub__eyebrow">Planned Classical Mode</span>
          <h3 className="visualizer-stub__title">
            {isSoundstage ? 'Stereo Soundstage (Goniometer)' : 'Fifths Chromagram Halo'}
          </h3>
          <p className="visualizer-stub__body">
            {isSoundstage
              ? 'Coming soon: 45° Mid/Side concert-hall stereo vectorscope and phase correlation meter for evaluating solo vs. orchestral spatial width.'
              : 'Coming soon: real-time 12-pitch-class harmonic chromagram arranged in Circle-of-Fifths order, synced with Aria’s Tonality Analysis.'}
          </p>
        </div>
      </div>
    );
  }

  return (
    <div className="visualizer-surface">
      <div
        className={`visualizer-stage${variant === 'theater' ? ' visualizer-stage--theater' : ''}`}
        ref={containerRef}
      >
        <canvas
          aria-label={
            mode === 'spectrogram'
              ? 'Real-time CQT harmonic spectrogram from C2 to B7'
              : 'Real-time musical log-pitch spectrum from C2 to B7'
          }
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
            <span className="visualizer-readout__label">Dynamic</span>
            <strong className="visualizer-readout__value" ref={dynamicReadoutRef}>
              —
            </strong>
          </span>
          <span className="visualizer-readout__item">
            <span className="visualizer-readout__label">Peak</span>
            <strong className="visualizer-readout__value" ref={peakReadoutRef}>
              —
            </strong>
          </span>
          <span className="visualizer-readout__item">
            <span className="visualizer-readout__label">Stream</span>
            <strong className="visualizer-readout__value" ref={rateReadoutRef}>
              —
            </strong>
          </span>
        </div>
        <span className="visualizer-readout__scale">
          {mode === 'spectrogram'
            ? 'Log-pitch C2–B7 · Dual-window FFT (2048/8192)'
            : 'Log-pitch C2–B7 · -66 to -4 dBFS · Pre-volume'}
        </span>
      </div>
    </div>
  );
}
