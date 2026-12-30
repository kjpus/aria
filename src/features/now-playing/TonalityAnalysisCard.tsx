import { useEffect, useMemo, useRef, useState, type MouseEvent } from 'react';
import { ContextMenu } from '../../components/ContextMenu';
import { SectionCard } from '../../components/SectionCard';
import { setTonalityHomeKey } from '../../lib/aria';
import { usePlaybackPositionMs } from '../../lib/playback-position';
import type {
  TonalityAnalysisMode,
  TonalityCategory,
  TonalityChordEvent,
  TonalityMode,
  TonalitySegment,
  TonalitySnapshot,
} from '../../types/aria';
import { formatDuration } from '../library/view-models';

const MAJOR_CIRCLE_LABELS = ['C', 'G', 'D', 'A', 'E', 'B', 'F♯', 'D♭', 'A♭', 'E♭', 'B♭', 'F'] as const;
const MINOR_CIRCLE_LABELS = ['a', 'e', 'b', 'f♯', 'c♯', 'g♯', 'd♯', 'b♭', 'f', 'c', 'g', 'd'] as const;
const MINOR_CIRCLE_FULL_NAMES = ['A', 'E', 'B', 'F♯', 'C♯', 'G♯', 'E♭', 'B♭', 'F', 'C', 'G', 'D'] as const;

function circleNodePitchClass(circleIndex: number, mode: TonalityMode): number {
  return mode === 'major' ? (circleIndex * 7) % 12 : (circleIndex * 7 + 9) % 12;
}

function circleNodeFullLabel(circleIndex: number, mode: TonalityMode): string {
  return mode === 'major'
    ? `${MAJOR_CIRCLE_LABELS[circleIndex]} major`
    : `${MINOR_CIRCLE_FULL_NAMES[circleIndex]} minor`;
}

export function findActiveTonalitySegment(
  tonality: TonalitySnapshot | null,
  positionMs: number,
): { segment: TonalitySegment; index: number } | null {
  if (!tonality || tonality.segments.length === 0) {
    return null;
  }
  for (let i = 0; i < tonality.segments.length; i += 1) {
    const seg = tonality.segments[i];
    if (positionMs >= seg.startMs && (positionMs < seg.endMs || i === tonality.segments.length - 1)) {
      return { segment: seg, index: i };
    }
  }
  if (positionMs < tonality.segments[0].startMs) {
    return { segment: tonality.segments[0], index: 0 };
  }
  const last = tonality.segments.length - 1;
  return { segment: tonality.segments[last], index: last };
}

export function findActiveChordEvent(
  tonality: TonalitySnapshot | null,
  positionMs: number,
): TonalityChordEvent | null {
  const events = tonality?.chordEvents;
  if (!events || events.length === 0) {
    return null;
  }
  // Binary search for the active chord span
  let lo = 0;
  let hi = events.length - 1;
  while (lo <= hi) {
    const mid = (lo + hi) >>> 1;
    const ev = events[mid];
    if (positionMs < ev.startMs) {
      hi = mid - 1;
    } else if (positionMs >= ev.endMs && mid < events.length - 1) {
      lo = mid + 1;
    } else {
      return ev;
    }
  }
  return events[Math.max(0, Math.min(lo, events.length - 1))];
}

export function tonalityCategoryClass(category: TonalityCategory): string {
  return `tonality-cat--${category}`;
}

function signedFifthsDistance(fromIdx: number, toIdx: number): number {
  let diff = ((toIdx - fromIdx) % 12 + 12) % 12;
  if (diff > 6) diff -= 12;
  return diff;
}

type TonalityAnalysisCardProps = {
  mode: TonalityAnalysisMode;
  tonality: TonalitySnapshot | null;
  positionMs?: number;
  durationMs: number;
  collapsed: boolean;
  onCollapsedChange: (collapsed: boolean) => void;
  onSeek: (positionMs: number) => void | Promise<void>;
};

export function TonalityAnalysisCard({
  mode,
  tonality,
  positionMs: positionMsProp,
  durationMs,
  collapsed,
  onCollapsedChange,
  onSeek,
}: TonalityAnalysisCardProps) {
  const livePositionMs = usePlaybackPositionMs();
  const positionMs = positionMsProp ?? livePositionMs;
  const [hoveredIdx, setHoveredIdx] = useState<number | null>(null);
  const [keyContextMenu, setKeyContextMenu] = useState<{
    x: number;
    y: number;
    target: CircleKeyTarget;
  } | null>(null);
  const outlineListRef = useRef<HTMLDivElement>(null);
  const activeRowRef = useRef<HTMLButtonElement>(null);
  const isOutlineHoveredRef = useRef(false);

  const canSetHomeKey = Boolean(
    tonality &&
      tonality.trackId &&
      (mode === 'simple' ||
        mode === 'neural_tcn' ||
        mode === 'neural_cqt' ||
        tonality.effectiveTier === 'simple' ||
        tonality.effectiveTier === 'neural_tcn' ||
        tonality.effectiveTier === 'neural_cqt'),
  );

  useEffect(() => {
    setKeyContextMenu(null);
  }, [tonality?.trackId, canSetHomeKey, collapsed]);

  const effectiveDurationMs = Math.max(
    durationMs,
    tonality?.durationMs ?? 0,
    tonality?.analyzedMs ?? 0,
  );

  const activeMatch = useMemo(
    () => findActiveTonalitySegment(tonality, positionMs),
    [tonality, positionMs],
  );
  const activeSeg = activeMatch?.segment ?? null;
  const activeIdx = activeMatch?.index ?? -1;

  const activeChord = useMemo(
    () => findActiveChordEvent(tonality, positionMs),
    [tonality, positionMs],
  );

  useEffect(() => {
    if (mode === 'none' || collapsed || activeIdx < 0) {
      return undefined;
    }

    const scrollActiveRowIntoCenter = (smooth: boolean) => {
      if (isOutlineHoveredRef.current) {
        return;
      }
      const container = outlineListRef.current;
      const row = activeRowRef.current;
      if (!container || !row) {
        return;
      }
      const containerRect = container.getBoundingClientRect();
      const rowRect = row.getBoundingClientRect();
      if (containerRect.height <= 0 || rowRect.height <= 0) {
        return;
      }
      const rowTopInScroll = rowRect.top - containerRect.top + container.scrollTop;
      const targetTop = rowTopInScroll - (container.clientHeight - rowRect.height) / 2;
      const maxScroll = Math.max(0, container.scrollHeight - container.clientHeight);
      const clampedTop = Math.max(0, Math.min(targetTop, maxScroll));
      const prefersReducedMotion =
        typeof window !== 'undefined' &&
        typeof window.matchMedia === 'function' &&
        window.matchMedia('(prefers-reduced-motion: reduce)').matches;

      container.scrollTo({
        top: clampedTop,
        behavior: smooth && !prefersReducedMotion ? 'smooth' : 'auto',
      });
    };

    const rafId = window.requestAnimationFrame(() => scrollActiveRowIntoCenter(true));
    const timerId = window.setTimeout(() => scrollActiveRowIntoCenter(true), 220);

    return () => {
      window.cancelAnimationFrame(rafId);
      window.clearTimeout(timerId);
    };
  }, [mode, collapsed, activeIdx, tonality?.trackId, tonality?.segments.length]);

  const recentTrail = useMemo(() => {
    if (!tonality || activeIdx < 0) return [];
    const trail: TonalitySegment[] = [];
    for (let i = 0; i <= activeIdx; i += 1) {
      const seg = tonality.segments[i];
      if (!seg.key) continue;
      const prev = trail[trail.length - 1];
      if (
        !prev?.key ||
        prev.key.circleIndex !== seg.key.circleIndex ||
        prev.key.mode !== seg.key.mode
      ) {
        trail.push(seg);
      }
    }
    return trail.slice(-4);
  }, [tonality, activeIdx]);

  if (mode === 'none') {
    return null;
  }

  const isAnalyzing = tonality?.status === 'analyzing';
  const isDetailedAligned =
    tonality?.effectiveTier === 'detailed' && !isAnalyzing && Boolean(tonality?.scoreSource);
  const tierLabel = isDetailedAligned
    ? 'Detailed (Score-aligned)'
    : mode === 'detailed' && isAnalyzing
      ? 'Detailed (Matching score…)'
      : tonality?.effectiveTier === 'neural_cqt' || (mode === 'neural_cqt' && isAnalyzing)
        ? 'Neural CQT (ONNX)'
        : tonality?.effectiveTier === 'neural_tcn' || (mode === 'neural_tcn' && isAnalyzing)
          ? 'Neural TCN'
          : 'Simple (Live analysis)';

  const headerAction = (
    <div className="tonality-card__header-summary">
      {activeChord ? (
        <span
          className="tonality-chord-chip"
          title={`Measure ${activeChord.measure} · ${activeChord.chord} in ${activeChord.keyLabel}`}
        >
          <span className="tonality-chord-chip__measure">m. {activeChord.measure}</span>
          <span>{activeChord.chord}</span>
        </span>
      ) : null}
      {activeSeg ? (
        <span
          className={`tonality-pill ${tonalityCategoryClass(activeSeg.category)}`}
          title={`${activeSeg.key?.label ?? 'Chromatic / ambiguous'} (${activeSeg.relationLabel})`}
        >
          <span className="tonality-pill__dot" />
          <span>{activeSeg.key?.shortLabel ?? 'Chromatic'}</span>
          {activeSeg.romanNumeral && activeSeg.romanNumeral !== '—' ? (
            <span className="tonality-pill__rel">· {activeSeg.romanNumeral}</span>
          ) : null}
        </span>
      ) : tonality?.homeKey ? (
        <span className="tonality-pill tonality-cat--home">
          <span className="tonality-pill__dot" />
          <span>{tonality.homeKey.shortLabel}</span>
          {isAnalyzing ? <span className="tonality-pill__rel">· Analyzing…</span> : null}
        </span>
      ) : isAnalyzing ? (
        <span className="tonality-card__status-text">Analyzing audio…</span>
      ) : null}
    </div>
  );

  const previewSeg =
    hoveredIdx !== null && tonality?.segments[hoveredIdx]
      ? tonality.segments[hoveredIdx]
      : activeSeg;

  const progressPct =
    effectiveDurationMs > 0
      ? Math.min(100, Math.max(0, (positionMs / effectiveDurationMs) * 100))
      : 0;

  return (
    <SectionCard
      actions={headerAction}
      alignActions="inline"
      collapsed={collapsed}
      collapsible
      onCollapsedChange={onCollapsedChange}
      title="Tonality Analysis"
    >
      <div className="tonality-card">
        {tonality?.error ? (
          <p className="tonality-card__error">{tonality.error}</p>
        ) : null}

        {/* Top Live Readout Row */}
        <div className="tonality-card__readout">
          <div className="tonality-card__readout-main">
            <div className="tonality-card__source-line">
              <span>{tierLabel}</span>
              {tonality?.eraProfile ? (
                <>
                  <span>·</span>
                  <span>{tonality.eraProfile}</span>
                </>
              ) : null}
              {isAnalyzing ? (
                <>
                  <span>·</span>
                  <span>
                    Analyzing {formatDuration(tonality.analyzedMs)}
                    {effectiveDurationMs > 0 ? ` / ${formatDuration(effectiveDurationMs)}` : ''}
                  </span>
                </>
              ) : null}
            </div>

            <div className="tonality-card__key-headline">
              <strong
                className={`tonality-card__key-name${activeSeg?.category === 'ambiguous' ? ' tonality-card__key-name--dim' : ''}`}
              >
                {activeSeg?.key?.label ??
                  (activeSeg?.category === 'ambiguous'
                    ? 'Chromatic / ambiguous'
                    : tonality?.homeKey?.label ?? (isAnalyzing ? 'Analyzing…' : 'No key detected'))}
              </strong>

              {activeSeg ? (
                <span
                  className={`tonality-pill ${tonalityCategoryClass(activeSeg.category)}`}
                >
                  <span className="tonality-pill__dot" />
                  <span>
                    {activeSeg.romanNumeral !== '—'
                      ? `${activeSeg.romanNumeral} · ${activeSeg.relationLabel}`
                      : activeSeg.relationLabel}
                  </span>
                </span>
              ) : null}

              {activeChord ? (
                <span
                  className="tonality-chord-chip"
                  title={`Score-aligned chord at measure ${activeChord.measure} (${activeChord.keyLabel})`}
                >
                  <span className="tonality-chord-chip__measure">m. {activeChord.measure}</span>
                  <span>{activeChord.chord}</span>
                </span>
              ) : null}
            </div>
          </div>

          <div className="tonality-card__meta-chips">
            {tonality?.homeKey ? (
              <span className="tonality-meta-chip">
                <span className="tonality-meta-chip__label">Home</span>
                <strong>{tonality.homeKey.label}</strong>
                {tonality.homeKeySource ? (
                  <small>({tonality.homeKeySource})</small>
                ) : null}
              </span>
            ) : null}
            {tonality?.scoreSource ? (
              <span className="tonality-meta-chip tonality-meta-chip--accent">
                <span className="tonality-meta-chip__label">Score</span>
                <strong>{tonality.scoreSource}</strong>
              </span>
            ) : null}
            {tonality?.tuningLabel ? (
              <span className="tonality-meta-chip tonality-meta-chip--accent">
                {tonality.tuningLabel}
              </span>
            ) : null}
            {activeSeg ? (
              <span className="tonality-meta-chip">
                <span className="tonality-meta-chip__label">
                  {isDetailedAligned ? 'Alignment' : 'Confidence'}
                </span>
                <strong>{Math.round(activeSeg.confidence * 100)}%</strong>
              </span>
            ) : null}
          </div>
        </div>

        {/* Harmonic Ribbon */}
        {tonality && tonality.segments.length > 0 && effectiveDurationMs > 0 ? (
          <div className="tonality-ribbon-wrap">
            <div className="tonality-ribbon-header">
              <span className="tonality-ribbon-caption">
                {previewSeg
                  ? `${hoveredIdx !== null ? 'Jump to' : 'Now'}: ${previewSeg.key?.label ?? 'Chromatic / ambiguous'} (${previewSeg.romanNumeral})${previewSeg.measure ? ` · ${previewSeg.measure}` : ''} · ${formatDuration(previewSeg.startMs)}–${formatDuration(previewSeg.endMs)}`
                  : 'Click any tonal segment to seek'}
              </span>
              <div className="tonality-legend" aria-hidden="true">
                <span className="tonality-legend__item">
                  <span className="tonality-legend__swatch tonality-cat--home" />
                  Home
                </span>
                <span className="tonality-legend__item">
                  <span className="tonality-legend__swatch tonality-cat--sharp" />
                  Sharp
                </span>
                <span className="tonality-legend__item">
                  <span className="tonality-legend__swatch tonality-cat--flat" />
                  Flat
                </span>
                <span className="tonality-legend__item">
                  <span className="tonality-legend__swatch tonality-cat--parallel" />
                  Parallel
                </span>
                <span className="tonality-legend__item">
                  <span className="tonality-legend__swatch tonality-cat--ambiguous" />
                  Chromatic
                </span>
              </div>
            </div>

            <div className="tonality-ribbon" role="group" aria-label="Harmonic key timeline">
              {tonality.segments.map((seg, idx) => {
                const widthPct = Math.max(
                  0.6,
                  ((seg.endMs - seg.startMs) / effectiveDurationMs) * 100,
                );
                const isActive = idx === activeIdx;
                const isFutureInLive =
                  tonality.status === 'analyzing' && seg.startMs > tonality.analyzedMs;
                return (
                  <button
                    className={`tonality-ribbon__seg ${tonalityCategoryClass(seg.category)}${isActive ? ' tonality-ribbon__seg--active' : ''}`}
                    key={`${seg.startMs}-${idx}`}
                    onClick={() => void onSeek(seg.startMs)}
                    onMouseEnter={() => setHoveredIdx(idx)}
                    onMouseLeave={() => setHoveredIdx(null)}
                    style={{
                      width: `${widthPct}%`,
                      opacity: isFutureInLive ? 0.28 : undefined,
                    }}
                    title={`${seg.key?.label ?? 'Chromatic / ambiguous'} (${seg.romanNumeral})${seg.measure ? ` · ${seg.measure}` : ''} · ${formatDuration(seg.startMs)}`}
                    type="button"
                  >
                    {widthPct >= 12 ? (
                      <span className="tonality-ribbon__seg-label">
                        {seg.key?.shortLabel ?? 'Chrom.'}
                      </span>
                    ) : null}
                  </button>
                );
              })}
              <div
                aria-hidden="true"
                className="tonality-ribbon__playhead"
                style={{ left: `${progressPct}%` }}
              />
            </div>
          </div>
        ) : (
          <p className="player-pane__note-placeholder">
            {isAnalyzing
              ? 'Decoding audio frames and computing tuned chromagram…'
              : 'Play a local or cached audio track to view real-time key & modulation tracking.'}
          </p>
        )}

        {/* Two-column Inspector: Circle of Fifths Compass + Harmonic Timeline */}
        {tonality && tonality.segments.length > 0 ? (
          <div className="tonality-inspector-grid">
            <div className="tonality-compass-card">
              <div className="tonality-compass-card__header">
                <span>Circle of Fifths</span>
                <small>
                  {activeSeg?.key && tonality.homeKey
                    ? (() => {
                        const dist = signedFifthsDistance(
                          tonality.homeKey.circleIndex,
                          activeSeg.key.circleIndex,
                        );
                        if (dist === 0 && activeSeg.key.mode === tonality.homeKey.mode) {
                          return 'Tonic center';
                        }
                        if (dist === 0) return 'Relative pair';
                        return `${Math.abs(dist)} fifth${Math.abs(dist) > 1 ? 's' : ''} (${dist > 0 ? `+${dist}` : dist})`;
                      })()
                    : 'Outer: Major · Inner: Minor'}
                </small>
              </div>
              <CircleOfFifthsSvg
                activeSeg={activeSeg}
                homeKey={tonality.homeKey ?? null}
                onKeyContextMenu={
                  canSetHomeKey
                    ? (event, target) => {
                        setKeyContextMenu({
                          x: event.clientX,
                          y: event.clientY,
                          target,
                        });
                      }
                    : undefined
                }
                recentTrail={recentTrail}
              />
              {recentTrail.length > 0 ? (
                <div className="tonality-trail">
                  <span className="tonality-trail__label">Path:</span>
                  {recentTrail.map((seg, idx) => (
                    <span className="tonality-trail__item" key={`${seg.startMs}-${idx}`}>
                      {idx > 0 ? <span className="tonality-trail__arrow">→</span> : null}
                      <span
                        className={`tonality-trail__chip ${tonalityCategoryClass(seg.category)}${idx === recentTrail.length - 1 ? ' tonality-trail__chip--active' : ''}`}
                      >
                        {seg.key?.shortLabel ?? 'Chrom.'}
                      </span>
                    </span>
                  ))}
                </div>
              ) : null}
            </div>

            <div className="tonality-outline-card">
              <div className="tonality-outline-card__header">
                <span>
                  {isDetailedAligned ? 'Score-Aligned Key Timeline' : 'Detected Key Timeline'}
                </span>
                <small>Click to seek</small>
              </div>
              <div
                className="tonality-outline-list"
                onMouseEnter={() => {
                  isOutlineHoveredRef.current = true;
                }}
                onMouseLeave={() => {
                  isOutlineHoveredRef.current = false;
                }}
                ref={outlineListRef}
              >
                {tonality.segments.map((seg, idx) => {
                  const isActive = idx === activeIdx;
                  const detailText = seg.measure
                    ? seg.chord
                      ? `${seg.measure} · ${seg.chord}`
                      : seg.section
                        ? `${seg.measure} · ${seg.section}`
                        : `${seg.measure} · ${seg.relationLabel}`
                    : seg.section
                      ? seg.section
                      : seg.relationLabel;
                  return (
                    <button
                      className={`tonality-outline-row${isActive ? ' tonality-outline-row--active' : ''}`}
                      key={`${seg.startMs}-${idx}`}
                      onClick={() => void onSeek(seg.startMs)}
                      ref={isActive ? activeRowRef : null}
                      title={detailText}
                      type="button"
                    >
                      <span
                        className={`tonality-outline-row__dot ${tonalityCategoryClass(seg.category)}`}
                      />
                      <span className="tonality-outline-row__key">
                        {seg.key?.label ?? 'Chromatic'}
                      </span>
                      <span className="tonality-outline-row__roman">{seg.romanNumeral}</span>
                      <span className="tonality-outline-row__rel">{detailText}</span>
                      <span className="tonality-outline-row__time">
                        {formatDuration(seg.startMs)}
                      </span>
                    </button>
                  );
                })}
              </div>
            </div>
          </div>
        ) : null}
      </div>

      {keyContextMenu && canSetHomeKey && tonality?.trackId ? (
        <ContextMenu
          anchorX={keyContextMenu.x}
          anchorY={keyContextMenu.y}
          onClose={() => setKeyContextMenu(null)}
        >
          <button
            onClick={() => {
              const { pitchClass, mode: keyMode } = keyContextMenu.target;
              const trackId = tonality.trackId;
              setKeyContextMenu(null);
              void setTonalityHomeKey(trackId, pitchClass, keyMode);
            }}
            type="button"
          >
            Set home key ({keyContextMenu.target.label})
          </button>
          {tonality.homeKeySource === 'Manual' ? (
            <button
              onClick={() => {
                const trackId = tonality.trackId;
                setKeyContextMenu(null);
                void setTonalityHomeKey(trackId, null, null);
              }}
              type="button"
            >
              Reset home key (Auto)
            </button>
          ) : null}
        </ContextMenu>
      ) : null}
    </SectionCard>
  );
}

type CircleKeyTarget = {
  pitchClass: number;
  mode: TonalityMode;
  label: string;
};

type CircleOfFifthsSvgProps = {
  homeKey: TonalitySnapshot['homeKey'];
  activeSeg: TonalitySegment | null;
  recentTrail: TonalitySegment[];
  onKeyContextMenu?: (event: MouseEvent<SVGGElement>, target: CircleKeyTarget) => void;
};

function CircleOfFifthsSvg({
  homeKey,
  activeSeg,
  recentTrail,
  onKeyContextMenu,
}: CircleOfFifthsSvgProps) {
  const cx = 260;
  const cy = 260;
  const rOuter = 198;
  const rInner = 126;
  const rHub = 64;

  function nodePos(idx: number, mode: 'major' | 'minor') {
    const angle = (idx * 30 - 90) * (Math.PI / 180);
    const r = mode === 'major' ? rOuter : rInner;
    return {
      x: cx + r * Math.cos(angle),
      y: cy + r * Math.sin(angle),
      angle,
    };
  }

  const activeCategoryVar = activeSeg
    ? `var(--tonal-${activeSeg.category})`
    : 'var(--accent)';

  const homePos = homeKey ? nodePos(homeKey.circleIndex, homeKey.mode) : null;

  // Collect all 24 nodes and paint tonic / active nodes last so rings & badges stay on top
  const allNodes = MAJOR_CIRCLE_LABELS.flatMap((majorLabel, i) => [
    { idx: i, label: majorLabel, mode: 'major' as const, baseR: 30 },
    { idx: i, label: MINOR_CIRCLE_LABELS[i], mode: 'minor' as const, baseR: 24.5 },
  ]).sort((a, b) => {
    const aHome = homeKey?.circleIndex === a.idx && homeKey?.mode === a.mode ? 1 : 0;
    const bHome = homeKey?.circleIndex === b.idx && homeKey?.mode === b.mode ? 1 : 0;
    const aAct = activeSeg?.key?.circleIndex === a.idx && activeSeg?.key?.mode === a.mode ? 2 : 0;
    const bAct = activeSeg?.key?.circleIndex === b.idx && activeSeg?.key?.mode === b.mode ? 2 : 0;
    return aHome + aAct - (bHome + bAct);
  });

  return (
    <svg
      aria-label="Circle of Fifths tonality compass"
      className="tonality-compass-svg"
      role="img"
      viewBox="0 0 520 520"
    >
      <circle
        cx={cx}
        cy={cy}
        fill="none"
        r={rOuter}
        stroke="var(--panel-border)"
        strokeDasharray="3 5"
        strokeWidth="1.4"
      />
      <circle
        cx={cx}
        cy={cy}
        fill="none"
        r={rInner}
        stroke="var(--panel-border)"
        strokeDasharray="3 5"
        strokeWidth="1.4"
      />

      {MAJOR_CIRCLE_LABELS.map((_, i) => {
        const p1 = nodePos(i, 'major');
        const p2 = nodePos(i, 'minor');
        const isHomeSpoke = homeKey?.circleIndex === i;
        return (
          <line
            key={`spoke-${i}`}
            opacity={isHomeSpoke ? '0.88' : '0.55'}
            stroke={isHomeSpoke ? 'var(--tonal-home)' : 'var(--panel-border)'}
            strokeWidth={isHomeSpoke ? '2.4' : '1.2'}
            x1={p1.x}
            x2={p2.x}
            y1={p1.y}
            y2={p2.y}
          />
        );
      })}

      {/* Radial tonic anchor ray from hub to home key */}
      {homePos ? (
        <line
          opacity="0.75"
          stroke="var(--tonal-home)"
          strokeDasharray="6 4"
          strokeLinecap="round"
          strokeWidth="3.2"
          x1={cx + rHub * Math.cos(homePos.angle)}
          x2={homePos.x}
          y1={cy + rHub * Math.sin(homePos.angle)}
          y2={homePos.y}
        />
      ) : null}

      {recentTrail.slice(1).map((curr, idx) => {
        const prev = recentTrail[idx];
        if (!prev.key || !curr.key) return null;
        const p1 = nodePos(prev.key.circleIndex, prev.key.mode);
        const p2 = nodePos(curr.key.circleIndex, curr.key.mode);
        return (
          <line
            key={`trail-${idx}`}
            opacity={0.42 + ((idx + 1) / recentTrail.length) * 0.55}
            stroke={`var(--tonal-${curr.category})`}
            strokeLinecap="round"
            strokeWidth="3.5"
            x1={p1.x}
            x2={p2.x}
            y1={p1.y}
            y2={p2.y}
          />
        );
      })}

      <circle
        cx={cx}
        cy={cy}
        fill="var(--bg-soft)"
        r={rHub}
        stroke={homeKey ? 'var(--tonal-home)' : 'var(--panel-border)'}
        strokeOpacity={homeKey ? 0.78 : 1}
        strokeWidth={homeKey ? 2.4 : 1.4}
      />
      <text
        fill="var(--muted)"
        fontSize="13"
        fontWeight="700"
        letterSpacing="0.09em"
        textAnchor="middle"
        x={cx}
        y={cy - 22}
      >
        TONIC
      </text>
      <text
        fill="var(--text)"
        fontSize="24"
        fontWeight="800"
        textAnchor="middle"
        x={cx}
        y={cy + 8}
      >
        {homeKey?.shortLabel ?? '—'}
      </text>
      <text
        fill={activeCategoryVar}
        fontSize="19"
        fontWeight="700"
        textAnchor="middle"
        x={cx}
        y={cy + 34}
      >
        {activeSeg ? (activeSeg.romanNumeral === '—' ? 'Chrom.' : activeSeg.romanNumeral) : ''}
      </text>

      {allNodes.map((item) => {
        const p = nodePos(item.idx, item.mode);
        const isHome = homeKey?.circleIndex === item.idx && homeKey?.mode === item.mode;
        const isActive =
          activeSeg?.key?.circleIndex === item.idx && activeSeg?.key?.mode === item.mode;
        const wasVisited = recentTrail.some(
          (t) => t.key?.circleIndex === item.idx && t.key?.mode === item.mode,
        );

        const rNode = isHome ? item.baseR + 3 : item.baseR;
        const fill = isActive
          ? activeCategoryVar
          : isHome
            ? 'var(--tonal-home-bg)'
            : wasVisited
              ? 'var(--bg-soft)'
              : 'var(--panel)';
        const stroke = isHome
          ? 'var(--tonal-home)'
          : isActive
            ? activeCategoryVar
            : 'var(--panel-border)';
        const textFill = isActive
          ? '#11151e'
          : isHome || wasVisited
            ? 'var(--text)'
            : 'var(--muted)';

        // Place the I / i tonic badge along the radial ray away from adjacent rings
        const badgeRadius = item.mode === 'major' ? rOuter + rNode + 5 : rInner - rNode - 6;
        const badgeX = cx + badgeRadius * Math.cos(p.angle);
        const badgeY = cy + badgeRadius * Math.sin(p.angle);
        const fontSize =
          item.mode === 'major' ? (isHome ? 28 : 26) : isHome ? 24 : 22;

        const fullLabel = circleNodeFullLabel(item.idx, item.mode);
        const pitchClass = circleNodePitchClass(item.idx, item.mode);

        return (
          <g
            className={onKeyContextMenu ? 'tonality-compass-node--interactive' : undefined}
            key={`${item.mode}-${item.idx}`}
            onContextMenu={
              onKeyContextMenu
                ? (event) => {
                    event.preventDefault();
                    event.stopPropagation();
                    onKeyContextMenu(event, {
                      pitchClass,
                      mode: item.mode,
                      label: fullLabel,
                    });
                  }
                : undefined
            }
          >
            <title>
              {onKeyContextMenu
                ? `${fullLabel} — right-click to set home key`
                : fullLabel}
            </title>
            {isHome ? (
              <>
                <circle
                  cx={p.x}
                  cy={p.y}
                  fill="var(--tonal-home)"
                  opacity={isActive ? '0.32' : '0.2'}
                  r={rNode + 11}
                />
                <circle
                  cx={p.x}
                  cy={p.y}
                  fill="none"
                  r={rNode + 5.5}
                  stroke="var(--tonal-home)"
                  strokeWidth="2.8"
                />
              </>
            ) : isActive ? (
              <circle
                cx={p.x}
                cy={p.y}
                fill={activeCategoryVar}
                opacity="0.26"
                r={rNode + 8}
              />
            ) : null}

            <circle
              className="tonality-compass-node__disc"
              cx={p.x}
              cy={p.y}
              fill={fill}
              r={rNode}
              stroke={stroke}
              strokeWidth={isHome ? 3.8 : isActive ? 2.8 : 1.3}
            />
            <text
              fill={textFill}
              fontSize={fontSize}
              fontWeight={isHome || isActive ? 800 : 600}
              pointerEvents="none"
              textAnchor="middle"
              x={p.x}
              y={p.y + Math.round(fontSize * 0.34)}
            >
              {item.label}
            </text>

            {isHome ? (
              <g aria-hidden="true">
                <circle
                  cx={badgeX}
                  cy={badgeY}
                  fill="var(--tonal-home)"
                  r={12}
                  stroke="var(--bg-soft)"
                  strokeWidth="2"
                />
                <text
                  fill="#11151e"
                  fontSize="14"
                  fontWeight="800"
                  textAnchor="middle"
                  x={badgeX}
                  y={badgeY + 5}
                >
                  {item.mode === 'major' ? 'I' : 'i'}
                </text>
              </g>
            ) : null}
          </g>
        );
      })}
    </svg>
  );
}
