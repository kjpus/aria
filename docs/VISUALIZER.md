# Aria Desktop Visualizer — Design & Implementation

This document describes the architecture, real-time audio safety model, DSP algorithms, IPC protocol, UI layout, theming, and testing of Aria's desktop-only classical music visualizer and `PlayerBar` macro dynamics waveform.

> **Platform scope:** Visualization and track-wide waveform extraction are **strictly desktop-only** (Windows, macOS, Linux). On Android (`target_os = "android"`), backend tapping, analysis, and waveform extraction compile to lightweight no-ops, and the frontend hides all visualizer and waveform controls whenever running on Android or a narrow/touch viewport (`(pointer: coarse), (max-width: 768px)`).

---

## 1. Design Goals & Classical Music Constraints

Standard club/EDM visualizers (blocky linear-Hz bar equalizers, aggressive beat-reactive pulsing) are poorly suited to classical recordings. Aria's visualizer is designed around four classical-specific constraints:

- **Wide dynamic range:** Orchestral and chamber recordings regularly span 40–60 dB from *pianissimo* (*pp*) to *fortissimo* (*ff*). Spectral amplitudes are mapped over a **`-66 dBFS` to `-4 dBFS`** window with gentle attack/release smoothing and pre-volume tapping so quiet listening levels never flatten the display.
- **Logarithmic pitch structure:** Linear FFT bins waste most horizontal width on upper harmonics above 4 kHz. All spectral and harmonic views map onto **72 log-spaced semitone bins (`C2–B7`, 6 octaves)** via a two-window hybrid `realfft` analyzer.
- **Polyphony, stereo acoustics, and harmony:** Rather than a single bar graph, Aria offers four complementary views—**Musical Spectrum**, **CQT Spectrogram** (waterfall), **Stereo Soundstage** (45° M/S goniometer + phase correlation), and **Fifths Chromagram Halo** (synced live with [`TonalitySnapshot`](./TONALITY.md)).
- **Real-time audio isolation & zero idle cost:** Audio render threads never block, allocate, or compute FFTs. When the visualizer is collapsed, hidden, on another pane, or the window is backgrounded, the tap is disabled, the worker thread parks on a `Condvar`, and `requestAnimationFrame` stops completely.

---

## 2. End-to-End Architecture

```text
+------------------------------------------------------------------------+
| Audio Output Paths (crates/playback)                                   |
|  - Shared (rodio): VisualizerTapSource<Decoder> (pre-volume)           |
|  - Windows WASAPI Exclusive: fill_render_buffer() before GetBuffer()   |
|    & before software volume scaling                                    |
|  - Android: compile-time no-op                                         |
+----------------------------------+-------------------------------------+
                                   | lock-free AtomicU32 stereo write
                                   | (skipped via 1 relaxed load when off)
                                   v
+------------------------------------------------------------------------+
| VisualizerTap (crates/playback/src/visualizer.rs)                      |
|  - Parallel left / right circular buffers (65,536 stereo frames each)  |
|  - Atomic write_pos + generation counter (flushed on seek/pause/stop)  |
+----------------------------------+-------------------------------------+
                                   | polled only while active & playing
                                   v
+------------------------------------------------------------------------+
| VisualizerCoordinator ("aria-visualizer" thread, ~30 Hz)               |
| (crates/app-core/src/visualizer_worker.rs)                             |
|  - Condvar-parked when collapsed / hidden (0% CPU)                     |
|  - Runs VisualizerAnalyzer:                                            |
|      • 8192-pt Hann FFT (< 350 Hz) + 2048-pt Hann FFT (>= 350 Hz)      |
|      • 72 log-pitch bins (C2..B7), 12 fifths chroma bins               |
|      • 128 M/S goniometer (x, y) pairs, L/R RMS, phase, width          |
|  - Broadcasts compact VisualizerFrame (tokio broadcast capacity: 4)    |
+----------------------------------+-------------------------------------+
                                   | dedicated Tauri event:
                                   | "aria://visualizer-frame"
                                   | (isolated from aria://app-event)
                                   v
+------------------------------------------------------------------------+
| Frontend Store (src/lib/visualizer-store.ts)                           |
|  - Ref-counted acquireVisualizerStream() + visibilitychange auto-pause |
|  - Mutable module-level latestFrame (zero React useState churn)        |
|  - Deterministic synthetic classical phrase in browser preview mode    |
+----------------------------------+-------------------------------------+
                                   | read inside requestAnimationFrame
                                   v
+------------------------------------------------------------------------+
| UI Layer (src/features/now-playing/)                                   |
|  - VisualizerCard.tsx (Layout A: collapsible SectionCard)              |
|  - Native <dialog> Theater Mode (Layout C: showModal() overlay)        |
|  - VisualizerCanvas.tsx (Canvas 2D, DPR capped at 2, live CSS tokens)  |
+------------------------------------------------------------------------+
```

### Separate Static Macro Dynamics Pipeline (`PlayerBar`)

Track-wide dynamics waveforms are computed **once per track** off the playback thread, never streamed per frame:

```text
AppEvent::Playback(SnapshotChanged) -> "aria-waveform-coord" thread
  -> WaveformCoordinator (32-track LRU cache, AtomicBool cancellation)
  -> extract_track_waveform() (single-pass Symphonia decode -> 160 RMS/peak buckets)
  -> AppEvent::Playback(PlaybackEvent::WaveformChanged)
  -> PlayerBar.tsx (memoized SVG silhouette clipped by playback progress)
```

---

## 3. Data Contracts (DTOs)

Defined in [`crates/domain/src/visualizer.rs`](../crates/domain/src/visualizer.rs) and mirrored in [`src/types/aria.ts`](../src/types/aria.ts) (`camelCase` JSON):

### Constants

| Constant | Value | Purpose |
| --- | --- | --- |
| `VISUALIZER_PITCH_BINS` | `72` | 6 octaves of semitone bins (`C2` = MIDI 36 .. `B7` = MIDI 107) |
| `VISUALIZER_CHROMA_BINS` | `12` | Pitch-class energies in Circle-of-Fifths order (`C, G, D, A, E, B, F♯, D♭, A♭, E♭, B♭, F`) |
| `VISUALIZER_SOUNDSTAGE_POINTS` | `128` | Interleaved `(x, y)` goniometer pairs (`256` signed bytes per frame) |
| `TRACK_WAVEFORM_BUCKETS` | `160` | Chronological macro dynamics buckets for `PlayerBar` |

### `VisualizerFrame`

Streamed on `aria://visualizer-frame` (never on `aria://app-event`, so 30 Hz frames cannot cause `RecvError::Lagged` snapshot resyncs):

| Field | Type (Rust / TS) | Description |
| --- | --- | --- |
| `bins` | `Vec<u8>` / `number[]` | 72 log-pitch magnitudes quantized `0..=255` over `-66..-4 dBFS` |
| `chromaFifths` | `Vec<u8>` / `number[]` | 12 bass-weighted pitch-class energies in Circle-of-Fifths order (`0..=255`) |
| `soundstagePoints` | `Vec<i8>` / `number[]` | 128 interleaved `(x, y)` M/S points quantized `-127..=127` |
| `rmsDb`, `peakDb` | `f32` / `number` | Pre-volume mono RMS and peak levels in dBFS (`-96.0` when silent) |
| `leftRmsDb`, `rightRmsDb` | `f32` / `number` | Pre-volume per-channel RMS levels in dBFS |
| `phaseCorrelation` | `f32` / `number` | Stereo correlation in `-1.0..=1.0` (`+1` mono, `0` uncorrelated, `-1` anti-phase) |
| `stereoWidth` | `f32` / `number` | Stereo width ratio `2·side / (mid + side)` clamped to `0.0..=1.0` |
| `sampleRate` | `u32` / `number` | Native stream sample rate in Hz |
| `sequence` | `u64` / `number` | Monotonic frame sequence number (used to gate spectrogram/trail advances) |
| `active` | `bool` / `boolean` | `false` triggers smooth decay to silence and idle `rAF` shutdown |

### `TrackWaveformSnapshot`

Published via `AppEvent::Playback(PlaybackEvent::WaveformChanged)` and fetched on startup via `get_track_waveform`:

| Field | Type (Rust / TS) | Description |
| --- | --- | --- |
| `trackId` | `String` / `string` | Queue track identifier |
| `durationMs` | `u64` / `number` | Actual decoded duration in ms (falls back to track metadata) |
| `peaks` | `Vec<u8>` / `number[]` | Track-relative normalized RMS/peak dynamics silhouette (`0..=255`) |

---

## 4. Audio Tapping & Real-Time Safety (`crates/playback`)

Implemented in [`crates/playback/src/visualizer.rs`](../crates/playback/src/visualizer.rs) and wired into [`crates/playback/src/service.rs`](../crates/playback/src/service.rs) and [`crates/playback/src/exclusive_wasapi.rs`](../crates/playback/src/exclusive_wasapi.rs).

### Consumer-Side Pre-Volume Tapping

Because exclusive playback decodes ahead into a bounded lookahead queue (`LOOKAHEAD_QUEUE_CAPACITY`), tapping the decoder thread would cause visuals to run ahead of what the listener hears. Aria instead taps on the **consumer/output side** and **before software volume attenuation**:

1. **Shared output (`rodio`):** `start_request()` wraps the `Decoder` in `VisualizerTapSource<S>` before calling `player.append(...)` and `player.set_volume(...)`. As the mixer pulls interleaved samples, `VisualizerTapSource` forwards every sample untouched and pushes `(L, R)` frames into `VisualizerTap` (folding channel 2 at `0.5×` into both `L` and `R` for 5.0/5.1 classical releases).
2. **Windows WASAPI exclusive:** `fill_render_buffer()` calls `visualizer_tap.push_pcm_le_bytes(...)` immediately after `consumer.copy_next_bytes_into(staging)`—*before* `apply_volume_to_bytes(...)` and *before* acquiring the hardware render buffer via `GetBuffer`. Little-endian PCM (`i16`, `i32`, `f32`) is decoded via `slice::as_chunks::<N>()` + `from_le_bytes` with zero unaligned pointer casts.
3. **Android:** `VisualizerTap` methods compile to no-ops and `exclusive_android.rs` is not tapped.

### Lock-Free Ring Buffer & Flushing

- `VisualizerTap` stores parallel `Box<[AtomicU32]>` `left` and `right` arrays of length `RING_CAPACITY = 65_536` (power-of-two mask; ~1.48 s at 44.1 kHz, ~341 ms at 192 kHz) storing `f32::to_bits()`.
- When `enabled == false`, producers return after a single `Ordering::Relaxed` atomic load.
- `clear()` resets `write_pos` to `0` and bumps `generation` (`Ordering::AcqRel`). It is called on:
  - `set_enabled(true)` transition
  - `VisualizerTapSource::try_seek`
  - `PlaybackService::pause`, `stop`, `shutdown`, and `start_request` (track change / seek)
- If `write_pos` stops advancing for 5 consecutive analyzer ticks (~160 ms), `VisualizerAnalyzer::analyze_tap` treats the stream as idle/draining and emits a silent frame.

---

## 5. DSP Algorithms (`VisualizerAnalyzer`)

### Two-Window Hybrid Log-Pitch FFT (Spectrum & Spectrogram)

Naive time-domain CQT correlates dozens of long kernels per frame. Instead, Aria reuses `realfft = "3.5"` with **hi-res boxcar decimation** (`4×` for `> 140 kHz`, `2×` for `> 64 kHz`, `1×` otherwise) and two Hann-windowed FFTs computed only on the visualizer thread:

| Window | FFT Size | Frequency Band | Purpose |
| --- | --- | --- | --- |
| **Bass** | `8192` (~186 ms @ 44.1 kHz) | `60 Hz .. 350 Hz` (`~5.4 Hz/bin`) | Clean semitone separation for double bass, cello, and bassoon |
| **Treble** | `2048` (~46 ms @ 44.1 kHz) | `350 Hz .. 4200 Hz` | Crisp transient response for violins, piano attacks, and timpani |

1. Each linear FFT bin is mapped onto adjacent fractional semitone indices relative to `C2` (`MIDI 36`) using precomputed sparse lookup tables (`bass_map`, `treble_map`), rebuilt only when effective sample rate changes.
2. Per-bin amplitude blends RMS energy density (`sqrt(pitch_energy[i] / bin_weight_sums[i])`) with `0.85 × local_peak` so pure solo notes stay vivid across octaves without wide upper-octave bands over-darkening.
3. Magnitudes are normalized by Hann coherent gain (`4.0 / N`), converted to dBFS, and linearly quantized over **`[-66.0, -4.0] dBFS`** into `0..=255`.

### Fifths Chromagram Folding (Halo)

While iterating over the 72 pitch bins, Aria folds squared amplitudes directly into 12 Circle-of-Fifths pitch classes (`fifths_idx = ((i % 12) * 7) % 12`):

- Octave weights emphasize harmonic foundations: **`1.35×`** for `C2–B3`, **`1.0×`** for `C4–B5`, and **`0.72×`** for `C6–B7`.
- Each pitch class is normalized relative to the frame's strongest pitch class, shaped with `rel.powf(0.85)`, and multiplied by a loudness envelope `(0.28 + 0.72 × loudness_scale)` so rests collapse gracefully rather than amplifying room noise.

### Stereo Soundstage Metrics & M/S Goniometer

Computed over the most recent `2048`-frame (~46 ms) stereo window using `f64` accumulators (with `FRAC_1_SQRT_2` for orthonormal Mid/Side rotation):

- **Phase correlation:**
  $$\rho = \frac{\sum L \cdot R}{\sqrt{\sum L^2 \cdot \sum R^2}} \in [-1, 1]$$
- **Stereo width:**
  $$W = \operatorname{clamp}\!\left(\frac{2 \cdot \text{RMS}_{\text{side}}}{\text{RMS}_{\text{mid}} + \text{RMS}_{\text{side}}},\; 0,\; 1\right)$$
- **Soft classical AGC:** A slow-following gain (`1.0..6.5`, attack `0.22`, release `0.06`) keeps quiet *pp* chamber recordings legible while allowing *ff* orchestral climaxes to expand outward.
- **128 goniometer points:** Evenly sampled from the latest `1024`-frame window (~23 ms) and soft-clipped via `tanh`:
  $$x = \tanh\!\left(\frac{R - L}{\sqrt{2}} \cdot g\right), \qquad y = \tanh\!\left(\frac{L + R}{\sqrt{2}} \cdot g\right)$$
  Left-panned sound leans negative (`-x`), right-panned sound leans positive (`+x`), and mono sits vertically along the center axis (`x = 0`).

### Macro Dynamics Waveform (`extract_track_waveform`)

Runs a single-pass Symphonia decode on the `aria-waveform` background thread (with `2×`/`4×` frame striding on hi-res audio `> 64 kHz` / `> 140 kHz`):

1. Accumulates coarse `~50 ms` mono RMS chunks (`sample_rate / 20` frames) so tracks missing `n_frames` metadata still span 100% of the seekbar.
2. Resamples into `160` chronological buckets blending `0.72 × RMS + 0.28 × local_peak` so both smooth dynamic arcs and sharp orchestral attacks remain visible.
3. Normalizes against the movement's maximum (floored at `0.02` so silent tracks stay flat) and applies a perceptual curve (`rel.powf(0.62)`) to preserve *pp* detail without crushing *ff*.

---

## 6. Worker Lifecycle & IPC Integration

### `crates/app-core/src/visualizer_worker.rs`

- **`VisualizerCoordinator`:**
  - Spawns the `"aria-visualizer"` thread (2 MB stack) parked on a `Condvar` until `set_active(true)` is called.
  - Emits frames every **`33 ms` (~30 Hz)** while playing, or checks every `120 ms` while paused/idle (sending a single silent frame to trigger smooth decay).
  - Broadcast channel capacity is `4` so slow consumers drop stale frames cleanly rather than building latency.
- **`WaveformCoordinator`:**
  - Listens on `"aria-waveform-coord"` for `AppEvent::Playback(PlaybackEvent::SnapshotChanged)`.
  - Maintains a **32-entry LRU cache** keyed by `track_id` and cancels superseded jobs via `AtomicBool`.
  - Clears stale waveforms when switching to an uncached `remote://` track and retries once playback starts (when the remote file is cached locally).

### `src-tauri` Commands & Event Forwarding

- **Commands** ([`src-tauri/src/commands/playback.rs`](../src-tauri/src/commands/playback.rs)):
  - `set_visualizer_active(active: bool)` — enables/disables the tap and wakes/parks the analyzer thread.
  - `get_track_waveform() -> Option<TrackWaveformSnapshot>` — returns the current track's cached waveform on startup.
- **Dedicated event forwarder** ([`src-tauri/src/lib.rs`](../src-tauri/src/lib.rs)):
  - On desktop (`#[cfg(not(target_os = "android"))]`), a dedicated `tauri::async_runtime::spawn` task forwards `setup_core.subscribe_visualizer()` onto `"aria://visualizer-frame"`, ignoring `RecvError::Lagged` without affecting `aria://app-event`.

---

## 7. Frontend Architecture & UI Design

### Zero-Churn Frame Store (`src/lib/visualizer-store.ts`)

- Holds `latestFrame` in a module-level mutable reference (following the same decoupled pattern as [`src/lib/playback-position.ts`](../src/lib/playback-position.ts)) so incoming 30 Hz frames **never trigger React re-renders**.
- Uses ref-counted `acquireVisualizerStream()` + a `visibilitychange` listener: the Rust tap is enabled only while at least one active desktop canvas is mounted, motion is unpaused, and `document.visibilityState !== 'hidden'`.
- Synthesizes a deterministic classical harmonic string phrase with stereo hall spread in browser preview mode (`npm run dev`).

### Layouts & Controls

1. **Layout A — Collapsible Card (`VisualizerCard.tsx` inside `PlayerPane.tsx`)**
   - Placed directly below the Hero card, matching `Background Information` and `Tonality Analysis`.
   - Mode switcher tabs: `Spectrum`, `Spectrogram`, `Soundstage`, `Halo`.
   - Includes a visible **Pause / Resume** motion toggle and **Theater** expand button.
   - `visualizerCollapsed` (default `true`) and `visualizerMode` (default `'spectrum'`) persist in `localStorage` via [`src/lib/ui-preferences.ts`](../src/lib/ui-preferences.ts).
2. **Layout C — Concert Hall Theater Mode (`<dialog>` inside `VisualizerCard.tsx`)**
   - Uses a native modal `<dialog>` opened via `showModal()` (providing top-layer `::backdrop`, focus containment, `Escape` dismissal, and `overscroll-behavior: contain` without custom focus traps).
   - Displays album art, work/movement/credits, live tonality pill, mode tabs, Pause/Resume control, enlarged canvas, and transport controls (`Prev`, `Play`/`Stop`, `Next`, elapsed/duration).
   - [`src/app/App.tsx`](../src/app/App.tsx) guards its global `Escape` handler with `document.querySelector('dialog[open], [role="dialog"]')` so pressing `Esc` exits Theater Mode back to `PlayerPane` instead of navigating back to `Library`.
3. **Desktop `PlayerBar` Integration (`src/features/playback/PlayerBar.tsx`)**
   - Renders a compact `16px` (`18px` on hover) **SVG macro dynamics waveform** inside `.player-progress` above the tonality ribbon, clipped via `clipPath: inset(...)` as playback progresses with a crisp playhead hairline.
   - Adds a desktop-only visualizer icon button next to the tonality pill that opens `PlayerPane` and expands the Visualizer card.

### Four Visualization Modes (`src/features/now-playing/VisualizerCanvas.tsx`)

| Mode | Visual Representation | Key Details | Live Readouts |
| --- | --- | --- | --- |
| **Spectrum** | Smooth quadratic-bezier log-pitch curve + gradient fill + peak-hold whisper ridge | `C2–C7` octave guides, `-18`/`-48 dB` lines, asymmetric attack (`0.32`) / release (`0.095`) | `Dynamic`, `Peak`, `Stream` |
| **Spectrogram** | Scrolling harmonic waterfall (`480 × 72` offscreen canvas) | Advances **only when `frame.sequence` changes** so scroll speed is identical on 60/120/144 Hz monitors; color ramp interpolates `--tonal-subdominant` → `--accent` → `--tonal-dominant` | `Dynamic`, `Peak`, `Stream` |
| **Soundstage** | 45° acoustic hall fan goniometer + flanking `L`/`R` meters + phase correlation bar | 5-frame phosphor decay trail; lower hemisphere folds by negating **both** `x` and `y` (`if (sy < 0) { sx = -sx; sy = -sy; }`) to preserve true left/right diagonal angles | `Dynamic`, `Stereo Width`, `Phase` |
| **Halo** | Radial 12-pitch Circle-of-Fifths harmonic bloom + outer peak outline | Reads `getPlaybackPositionMs()` & `findActiveTonalitySegment()` directly inside `rAF`; rings home & active local keys with Aria's tonal relationship colors and labels the center medallion with the active key / Roman numeral | `Dynamic`, `Dominant Pitch`, `Tonality` |

### Theming, Accessibility & Performance

- **Live theme & accent sync:** A `MutationObserver` watches `data-theme` and `style` on `document.documentElement`, re-reading `--accent`, `--accent-strong`, `--tonal-home`, `--tonal-subdominant`, `--tonal-dominant`, `--tonal-mediant`, `--tonal-distant`, `--tonal-ambiguous`, `--muted`, and `--text` whenever the user switches dark/light mode or any of Aria's 6 accent presets.
- **Reduced motion (`prefers-reduced-motion: reduce`):** Softens attack/release smoothing, shortens spectrogram scroll step (`1px` vs `2px`), and trims soundstage phosphor trails (`2` frames vs `5`).
- **Idle shutdown:** When paused and all smoothed values/trails decay below `0.002`, `requestAnimationFrame` stops scheduling itself until woken by playback, mode change, resize, theme change, or visibility restore.
- **HiDPI efficiency:** Single `ResizeObserver` on the stage container, canvas `devicePixelRatio` capped at `2`, and direct DOM `textContent` updates for the 3 footer readouts throttled to ~7 Hz (`140 ms`).

---

## 8. File Map

| File | Responsibility |
| --- | --- |
| [`crates/domain/src/visualizer.rs`](../crates/domain/src/visualizer.rs) | `VisualizerFrame`, `TrackWaveformSnapshot`, and shared bin/bucket constants |
| [`crates/domain/src/events.rs`](../crates/domain/src/events.rs) | `PlaybackEvent::WaveformChanged` variant |
| [`crates/playback/src/visualizer.rs`](../crates/playback/src/visualizer.rs) | Lock-free stereo `VisualizerTap`, `VisualizerTapSource`, `VisualizerAnalyzer`, and `extract_track_waveform` |
| [`crates/playback/src/service.rs`](../crates/playback/src/service.rs) | Wraps shared `rodio` decoder, forwards tap to WASAPI exclusive, clears tap on pause/stop/seek/shutdown |
| [`crates/playback/src/exclusive_wasapi.rs`](../crates/playback/src/exclusive_wasapi.rs) | Pre-volume, pre-`GetBuffer` stereo PCM byte tap inside `fill_render_buffer` |
| [`crates/app-core/src/visualizer_worker.rs`](../crates/app-core/src/visualizer_worker.rs) | `Condvar`-parked `VisualizerCoordinator` and LRU-cached `WaveformCoordinator` |
| [`crates/app-core/src/lib.rs`](../crates/app-core/src/lib.rs) | Spawns/shuts down workers and exposes `subscribe_visualizer`, `set_visualizer_active`, `track_waveform_snapshot` |
| [`src-tauri/src/commands/playback.rs`](../src-tauri/src/commands/playback.rs) | `set_visualizer_active` and `get_track_waveform` IPC commands |
| [`src-tauri/src/lib.rs`](../src-tauri/src/lib.rs) | Desktop-only `aria://visualizer-frame` forwarder task and command registration |
| [`src/types/aria.ts`](../src/types/aria.ts) | TypeScript mirrors for `VisualizerMode`, `VisualizerFrame`, `TrackWaveformSnapshot`, `waveform_changed` |
| [`src/lib/aria.ts`](../src/lib/aria.ts) | `getTrackWaveform`, `setVisualizerActive`, `listenToVisualizerFrames`, and browser preview waveform fixture |
| [`src/lib/visualizer-store.ts`](../src/lib/visualizer-store.ts) | Ref-counted mutable frame store, `visibilitychange` handling, and preview synthesis |
| [`src/lib/ui-preferences.ts`](../src/lib/ui-preferences.ts) | Persists `visualizerCollapsed` and `visualizerMode` in `localStorage` |
| [`src/features/now-playing/VisualizerCanvas.tsx`](../src/features/now-playing/VisualizerCanvas.tsx) | Canvas 2D renderers for all 4 modes, live theme sync, readouts, and `rAF` lifecycle |
| [`src/features/now-playing/VisualizerCard.tsx`](../src/features/now-playing/VisualizerCard.tsx) | Collapsible `SectionCard` (Layout A) and native `<dialog>` Theater Mode (Layout C) |
| [`src/features/now-playing/PlayerPane.tsx`](../src/features/now-playing/PlayerPane.tsx) | Desktop-only mount of `VisualizerCard` and updated memo comparator |
| [`src/features/playback/PlayerBar.tsx`](../src/features/playback/PlayerBar.tsx) | Desktop-only SVG macro dynamics waveform seekbar and visualizer quick-open button |
| [`src/app/App.tsx`](../src/app/App.tsx) | Waveform startup/event wiring, persisted visualizer handlers, and `dialog[open]` `Escape` guard |
| [`src/styles.css`](../src/styles.css) | Semantic-token CSS for card, mode tabs, theater `<dialog>`, and seekbar waveform |

---

## 9. Testing & Verification

Self-contained unit tests in [`crates/playback/src/visualizer.rs`](../crates/playback/src/visualizer.rs) verify DSP correctness using synthetic signals and temporary generated WAV fixtures:

1. `tap_preserves_stereo_channels_and_respects_enabled_flag` — confirms disabled taps drop samples, enabled taps preserve independent `L`/`R` samples and sample rate, and `clear()` resets indices.
2. `analyzer_resolves_pitch_bins_and_fifths_chroma_for_a4_and_a2` — confirms `A4` (`440 Hz`) hits semitone bin `33` and Circle-of-Fifths index `3` (`A`), and `A2` (`110 Hz`) hits bass bin `9`.
3. `analyzer_computes_accurate_soundstage_correlation_width_and_panning` — confirms pure mono (`ρ > 0.99`, width `< 0.02`, `x ≈ 0`), inverted anti-phase (`ρ < -0.99`, width `> 0.98`), and pure Left/Right signals stay on their exact side after upper-hemisphere folding.
4. `extract_track_waveform_captures_crescendo_envelope` — writes a temporary 2-second linear crescendo WAV, checks bucket count and decoded duration, and verifies the final quarter significantly exceeds the opening quarter.

Verification commands:

```bash
npm run build
cargo check --manifest-path src-tauri/Cargo.toml
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```
