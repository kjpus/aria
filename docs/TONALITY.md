# Aria Tonality Analysis — Design & Algorithm

This document describes the architecture, runtime orchestration, DSP/ML algorithms, score alignment pipeline, and offline evaluation methodology behind Aria's classical tonality analysis.

## 1. Design Goals & Classical Music Constraints

Standard pop key detectors assume a single global key at $A = 440\text{ Hz}$. Classical music introduces several challenges that shape Aria's design:

- **Structural modulations vs. local harmony:** A movement modulates across large tonal areas (exposition, development, recapitulation, trio) while passing through rapid chord progressions and brief tonicizations. The analyzer must track structural key regions without flickering on every secondary dominant or passing chord.
- **Multi-movement works:** A symphony or sonata carries a work-level key in its title (e.g., *Serenade in G, K. 525*), yet inner movements are frequently in the subdominant, dominant, mediant, or relative key (e.g., *II. Romance* in C major). Work-level metadata must act as a soft prior rather than overriding the movement's own tonic.
- **Historical pitch and transposition:** Period-instrument Baroque recordings are often tuned around $A \approx 415\text{ Hz}$ (one semitone flat relative to the notated score), while Lieder and vocal works may be transposed. At the same time, Classical inner movements in mediant keys (e.g., E major inside a C major sonata) must never be misclassified as Baroque pitch shifts.
- **Real-time audio isolation:** All decoding, DSP, neural inference, and score lookups run on dedicated background worker threads and never touch real-time audio render callbacks or SQLite.

---

## 2. High-Level Architecture & Tiered Orchestration

```text
  Settings ("Enable tonality analysis") + PlayerPane (Collapsed / Expanded)
                                   |
                                   v
         AppCore -> TonalityCoordinator (crates/app-core/src/tonality_worker.rs)
           - LRU cache (24 entries) keyed by (track_id, is_expanded_tier)
           - AtomicBool cancellation on track switch / disable
           - In-memory CachedTonalityFeatures for instant manual home-key override
                                   |
            +----------------------+----------------------+
            |                                             |
            v                                             v
  [Mobile (Android) OR Desktop Collapsed]      [Desktop Expanded]
            |                                  1x audio decode -> DSP + ML features
            v                                             |
  Engine 1: Simple DSP + HMM                              +--> Stage 1: Engine 2 (Neural TCN, unconditional)
  (progressive 300 ms updates)                            |       publishes immediately to card & player strip
                                                          |
                                                          +--> Stage 2 (parallel): Engine 4 (RomanText Score + DTW)
                                                          |       local .rntxt / When-in-Rome -> upgrades to Detailed
                                                          |
                                                          +--> Stage 3 (if no score & Symphony/Concerto):
                                                                  Engine 3 (Neural CQT ONNX) -> upgrades to NeuralCqt
                                   |
                                   v
               AppEvent::Playback(PlaybackEvent::TonalityChanged)
                      -> Player Strip + TonalityAnalysisCard
```

### Runtime Tier Selection Policy

Users configure a single boolean setting (**Enable tonality analysis** in `Settings -> Playback`). Aria selects the analysis tier automatically based on platform, UI state, and repertoire:

| Context | Pipeline Executed | Effective Tier Published |
| --- | --- | --- |
| Tonality disabled | Cancelled & cleared | `None` |
| **Android (Mobile)** | Simple DSP + calibrated Viterbi HMM only | `Simple` |
| **Desktop — Panel Collapsed** | Simple DSP + calibrated Viterbi HMM (if no upgraded cache hit exists) | `Simple` (or previously cached upgraded tier) |
| **Desktop — Panel Expanded** | **Stage 1:** Neural TCN unconditionally<br>**Stage 2:** Concurrent manual/human score lookup (local `.rntxt` or When-in-Rome)<br>**Stage 3:** If no score aligned *and* track is a symphony or concerto, Neural CQT ONNX | `NeuralTcn` $\to$ upgraded in-place to `Detailed` or `NeuralCqt` |

Key orchestration invariants in `crates/app-core/src/tonality_worker.rs`:

1. **No downgrade on collapse:** Once a track has been upgraded while expanded (`(track_id, true)` in the 24-entry LRU cache), collapsing the panel keeps serving that upgraded result on the player strip without re-running Simple.
2. **Single audio decode on desktop expanded:** `decode_audio_with_ml_features` extracts both Simple DSP features and ML features (`split chroma + 72-bin log-CQT`) in one Symphonia pass, so Stage 1 (TCN), Stage 2 (DTW score alignment), and Stage 3 (CQT) all reuse the same in-memory features without re-decoding audio.
3. **Concurrent score lookup:** Stage 2 spawns a separate `aria-tonality-score` thread before decoding starts, so local/network score I/O never delays Stage 1 TCN results.
4. **Orchestral CQT gating (`is_symphony_or_concerto`):** Stage 3 runs only when the Unicode-folded `work`, `title`, or `genre` matches orchestral keywords (`symphony`, `symphonie`, `sinfonie`, `sinfonia`, `symph.`, `concerto`, `konzert`, `concertino`, `konzertstuck`), explicitly excluding solo piano *Symphonic Etudes* (`symphonic etude` / `symphonische etude`).
5. **Instant manual home-key override:** Right-clicking any key on the Circle of Fifths calls `set_tonality_home_key`, which updates `manual_home_keys` and calls `reanalyze_cached_features` directly on `last_features` (~2–40 ms) without re-decoding audio.

---

## 3. Metadata Priors & Pitch / Tuning Calibration

### Metadata Prior Precedence (`parse_metadata_priors`)

Before acoustic analysis, Aria extracts a `ParsedMetadataPriors` record from `TonalityMetadataHint` (`title`, `work`, `movement`, `composer`, `genre`, `year`, `catalog`, and raw `INITIALKEY`/`KEY`/`TKEY` tags) with strict confidence precedence:

1. **`HomeKeyConfidence::Manual`:** Explicit user selection from the Circle of Fifths UI. Always honored verbatim.
2. **`HomeKeyConfidence::MovementOrTag`:** Explicit key in a `KEY`/`TKEY`/`INITIALKEY` tag, `movement` field, or the substring after the last `:` in a combined `"Work: Movement"` title. Trusted unless acoustic evidence overwhelmingly contradicts it (guarding against rippers that copy the parent work's key into every track's `TKEY` tag).
3. **`HomeKeyConfidence::WorkLevel`:** Key parsed from `work` or the work portion of `title` (e.g., `"Piano Trio in C, H.XV No. 21"`). Treated as a gentle family prior so inner movements in contrasting keys resolve to their own tonic.

Metadata also selects an `EraProfile`:
- `BaroqueClassical` (Baroque & Classical composers or years $\le 1825$)
- `Romantic` (Romantic / Impressionist composers or $1826\text{–}1915$)
- `PostTonal` (20th-century / post-tonal composers or $> 1915$)
- `Standard` (fallback)

### Fine Tuning & Historical Pitch Estimation

1. **Sub-semitone fine tuning (`fine_cents`):** On every non-silent frame ($\text{RMS} > 0.002$), Aria locates local spectral magnitude peaks in $[110\text{ Hz}, 1760\text{ Hz}]$, refines each peak's frequency via 3-point parabolic interpolation, maps it to fractional semitone deviation $\delta \in [-0.5, 0.5]$, and accumulates an amplitude-weighted circular mean:
   $$\theta = \operatorname{atan2}\!\left(\sum w_i \sin(2\pi \delta_i),\; \sum w_i \cos(2\pi \delta_i)\right), \qquad \text{fine\_cents} = \frac{\theta}{2\pi} \cdot 100$$
   This yields the estimated concert pitch $A_4 = 440 \cdot 2^{\text{fine\_cents}/1200}\text{ Hz}$ and aligns all sub-semitone chroma/CQT bins prior to folding.
2. **Baroque $A \approx 415\text{ Hz}$ anchoring (`resolve_tuning_anchor`):** Enabled **only** when `allow_baroque_pitch` is true (`is_baroque_pitch_repertoire`: Baroque composers or years `1600–1759`). Compares global chroma unshifted vs. rotated `+1` semitone against the prior key (or closely related key family for `WorkLevel` priors). If the `+1` shift exceeds `0.58` correlation with a margin of $\ge 0.12$ (`0.18` for `WorkLevel`), all frames are rotated `+1` semitone so the display reflects the notated key while annotating `A ≈ 415 Hz · Baroque pitch (notated key)`.
3. **Vocal / Lieder transposition (`±2..±5` semitones):** Enabled **only** when `allow_vocal_transposition` is true (`is_vocal_or_lieder_repertoire`: vocal, Lieder, art song, or aria repertoire — excluding instrumental works such as *Songs Without Words* or *Goldberg Variations: Aria*). When `HomeKeyConfidence::MovementOrTag` is present (and in score alignment), checks shifts in $\{-5, -4, -3, -2, +2, +3, +4, +5\}$ semitones; in `resolve_tuning_anchor`, applies only if shifted correlation $> 0.64$ and margin $\ge 0.22$. Instrumental works never undergo `±2..±5` semitone transposition so a mistagged `KEY`/`TKEY` header cannot silently rotate the chromagram.

---

## 4. Audio Decoding & Feature Extraction

Audio decoding uses Symphonia in pure Rust (`crates/playback/src/tonality.rs` and `crates/playback/src/tonality_features.rs`):

- **Mono downmix & decimation:** Multi-channel PCM is averaged to mono and decimated by `4x` for sample rates $> 140\text{ kHz}$ or `2x` for $> 64\text{ kHz}$, keeping effective sample rates near `44.1–48 kHz`.
- **Frame rate:** All engines operate at **$4\text{ Hz}$** (`250 ms` hop per frame).

### Feature Representations

| Feature Set | FFT / Window | Frequency Range | Dimensions | Used By |
| --- | --- | --- | --- | --- |
| **Simple Chroma** | 4096-pt Hann FFT | `C2` (`65.41 Hz`) – `A7` (`3520 Hz`) | `[T, 36]` fine $\to$ `[T, 12]` L2-norm | Engine 1 (`Simple`), Engine 4 (`Detailed` DTW) |
| **Split Chroma + RMS** | 8192-pt Hann FFT (`5.38 Hz`/bin @ `44.1 kHz`) | Bass `C2–C4` (`<= 261.63 Hz`), Upper `C4–A7` | `[T, 25]` (`12` bass + `12` upper + log-RMS) | Engine 2 (`NeuralTcn`) |
| **6-Octave Log-CQT** | 8192-pt Hann FFT | `C2` (`MIDI 36`) – `B7` (`MIDI 107`), 12 bins/oct | `[T, 216]` fine $\to$ `[T, 72]` L2-norm | Engine 3 (`NeuralCqt`) |

Key DSP details:
- **Log-magnitude compression:** Every FFT bin uses $\ln(1 + \sqrt{\text{re}^2 + \text{im}^2})$ to prevent single loud partials from dominating harmonic content.
- **Bass weighting & upper taper:** Simple chroma boosts frequencies $\le 261.63\text{ Hz}$ by `1.65x` to anchor harmonic roots and linearly tapers frequencies above `1800 Hz` down to `0.45x`. The 8192-pt ML extractor splits bass and upper registers into separate 12-dim L2-normalized vectors so the TCN can distinguish root inversions and pedal points directly.
- **Log-CQT density normalization:** Because linear FFT bins become denser in higher octaves, each of the 216 fine CQT bins normalizes its accumulated mapping weights so low and high octaves contribute evenly before folding to 72 tuning- and pitch-corrected semitone bins.
- **Log-RMS channel (TCN index 24):** $\operatorname{clamp}(\ln(1 + 50 \cdot \text{rms}) / 4.0,\; 0.0,\; 1.5)$.
- **Exact train/serve parity:** Offline ML training datasets are generated directly by Rust (`decode_audio_with_ml_features`), eliminating Python/Rust feature drift.

---

## 5. Engine 1: Simple DSP + Calibrated Viterbi HMM (`tonality.rs`)

Used on Android, on desktop when the tonality panel is collapsed, and as the fallback if neural models fail.

### Pipeline Steps

1. **Triangular Chroma Smoothing:** Smooths 12-bin chroma over a symmetric triangular window of radius `18` frames (`9 s` total span, `~4.5 s` FWHM at `4 Hz`), weighted by $w_j = (1 - \frac{|i-j|}{r+1})(0.15 + \min(\text{rms}_j, 0.25))$, aggregating arpeggios and passing chords into phrase-level pitch distributions.
2. **Albrecht & Shanahan (2013) Profiles:** Scores each smoothed frame against 24 z-normalized classical major/minor key templates via Pearson correlation $r(c_t, p_s) \in [-1, 1]$.
3. **Movement Home Key Resolution (`resolve_movement_home_key`):** Combines global, opening (first `20%`, clamped `4–24 s`), and closing (last `20%`, when complete) energy-weighted chroma (`0.50 / 0.25 / 0.25`), then reconciles with `Manual`, `MovementOrTag`, or `WorkLevel` priors (granting a `+0.095` tie-break bonus if the movement opens in the work's key, or `+0.025` otherwise so inner movements resolve cleanly).
4. **24-State Music-Theoretic Viterbi HMM:**
   - **Emissions:** $e_t(s) = r(c_t, p_s) + b_{\text{home}} \mathbb{1}[s = s_{\text{home}}] + b_{\text{rel}} \mathbb{1}[s \in \mathcal{R}(s_{\text{home}})]$, where $\mathcal{R}$ is the set of keys within $\le 1$ fifth or parallel mode of $s_{\text{home}}$. Silent frames ($\text{RMS} < 0.0015$) emit `0` across all states so silences preserve the active key.
   - **Transitions:** Switching from $p \to s$ incurs `-close_transition_penalty` when $|d_{\text{fifths}}(p, s)| \le 1$ or $p, s$ are parallel major/minor, and `-distant_transition_penalty` otherwise. Returning to `home_key` receives a `home_return_discount` (`24%` in `tuned_v2`).
   - **Ambiguity gating:** Frames whose best correlation and top-1/top-2 margin both fall below era-specific floors (`ambiguity_corr_floor`, `ambiguity_margin_floor`) are tagged `Ambiguous`.
5. **Three-Stage Post-Processing (`tuned_v2`):**
   - **Micro-blip merge:** Absorbs segments shorter than `min_segment_duration_ms` (`5 s`) into adjacent runs.
   - **Oscillation (`A -> B -> A`) collapse:** Absorbs brief excursions `B` shorter than `brief_return_merge_ms` (`26 s`) when average emission gain over `A` is below `brief_return_margin_cap` (`0.26`).
   - **Transitional bridge (`A -> B -> C`) collapse:** Absorbs low-gain bridge segments `B` shorter than `bridge_merge_ms` (`13 s`, margin cap `0.18`) by splitting `B` at the optimal frame between `A` and `C`.

### Baseline (`v1`) vs. Calibrated (`tuned_v2`) Parameters

Calibrated via `crates/app-core/examples/tonality_tune.rs` against 36 When-in-Rome human-annotated movements, cutting false-positive key switches by **48.6%** (`385 -> 198`) and bringing auto/human segment ratio from `1.55x` to `0.99x`:

| Parameter | `baseline_v1` | `tuned_v2` (Active) |
| --- | ---: | ---: |
| Baroque/Classical close / distant penalty | `2.10` / `3.60` | `4.50` / `6.75` |
| Romantic close / distant penalty | `1.65` / `2.75` | `4.15` / `6.85` |
| Post-tonal close / distant penalty | `1.75` / `2.90` | `4.35` / `7.20` |
| Home-return penalty discount | `0%` | `24%` |
| Brief-return merge (`A -> B -> A`) | `8.5 s` (cap `0.14`) | `26.0 s` (cap `0.26`) |
| Bridge merge (`A -> B -> C`) | disabled (`0 s`) | `13.0 s` (cap `0.18`) |

---

## 6. Engine 2: Neural TCN — Pure Rust (`tonality_tcn.rs`)

Runs unconditionally as Stage 1 whenever the desktop tonality panel is expanded.

### Model Architecture (`AriaChromaTcn`)

- **Input:** `[T, 25]` split bass chroma (12) + upper chroma (12) + log-RMS (1) at `4 Hz`.
- **Stem:** `Conv1d(25 -> 64, kernel=1)`.
- **Backbone:** 5 residual dilated blocks with `dilations = [1, 2, 4, 8, 16]`. Each block applies:
  `Conv1d(64 -> 64, k=3, pad=d, dil=d) -> GroupNorm(8, 64) -> GELU -> Conv1d(64 -> 64, k=3, pad=d, dil=d) -> GroupNorm(8, 64) -> GELU -> + residual`.
- **Effective receptive field:** $1 + 2 \times 2 \times (1 + 2 + 4 + 8 + 16) = 125$ frames ($\approx 31.25\text{ s}$ centered around each frame).
- **Dual output heads:**
  - `key_head`: `Conv1d(64 -> 24, k=1) -> log_softmax` $\implies$ per-frame 24-key log-probabilities.
  - `boundary_head`: `Conv1d(64 -> 1, k=1) -> sigmoid` $\implies$ per-frame modulation boundary probability $p_{\text{bnd}}(t) \in [0, 1]$.

### Pure-Rust Runtime & Parity

- **Size & cost:** `128,089` parameters, `512,424` bytes (`~500 KB`) embedded via `include_bytes!("../models/aria_tcn_v1.bin")` in a custom little-endian `ATCN` v1 binary format (header + embedded Viterbi config + raw `f32` tensors). Zero external ML runtime dependencies.
- **Latency:** Average **~24 ms per track** on desktop CPU.
- **Numerical verification:** `embedded_tcn_matches_pytorch_golden_vector` unit test verifies both `key_log_probs` and `boundary_probs` match PyTorch outputs within `< 1e-4` (using exact Abramowitz & Stegun `erf`-based `GELU` and `f64`-accumulated `GroupNorm`).

---

## 7. Engine 3: Neural CQT — Pure-Rust ONNX (`tonality_cqt.rs`)

Runs as Stage 3 on desktop when expanded, no human score is aligned, and the work is a **symphony or concerto**—where dense orchestral polyphony, sustained timpani/bass pedals, and multi-octave harmonic voicing benefit most from 6-octave log-CQT resolution.

### Model Architecture (`AriaCqtModel`)

- **Input:** `[1, T, 72]` 6-octave L2-normalized log-CQT (`C2–B7`) at `4 Hz`.
- **2D Harmonic Front-End:** 4 `Conv2d + BatchNorm2d + GELU` layers capturing pitch intervals (thirds, fifths, octaves) across register while downsampling frequency `72 -> 36 -> 12` (`24 -> 32 -> 48 -> 32` channels, including frequency dilation `3` to span harmonic intervals).
- **Bridge:** Collapses `(32, 12) -> 384`, projects `Conv1d(384 -> 128, k=1) -> GroupNorm(8, 128) -> GELU`.
- **Backbone:** 6 residual dilated 1D blocks (`channels = 128`, `dilations = [1, 2, 4, 8, 16, 32]`), giving a temporal receptive field exceeding **63 s** (`253+` frames).
- **Heads:** `key_head (24)` and `boundary_head (1)` exported in the inference ONNX wrapper; an auxiliary `chord_root_head (12)` supervises local root harmony during training and is stripped at export.

### Pure-Rust ONNX Runtime

- **Size & compilation:** `679,461` parameters, `2.75 MB` opset-17 ONNX (`crates/playback/models/aria_cqt_v1.onnx`), compiled lazily once via pure-Rust `tract-onnx` (`OnceLock`, zero startup or RAM cost until first symphony/concerto).
- **Latency:** Average **~469 ms per track** on desktop CPU.
- **Numerical verification:** `embedded_cqt_onnx_matches_pytorch_golden_vector` unit test verifies `tract-onnx` matches PyTorch within `< 1e-4` (ORT parity diff `4.53e-6`).

---

## 8. Shared Neural Home-Key Resolution & Boundary-Modulated Viterbi

Both `NeuralTcn` and `NeuralCqt` share the same home-key resolver and Viterbi post-decoder in `crates/playback/src/tonality_tcn.rs`.

### Neural Home-Key Resolution (`resolve_neural_home_key`)

In classical forms such as rondo, binary, or sonata-allegro movements, a dominant or secondary key area can occupy more total wall-clock seconds than the tonic (e.g., Haydn's *Piano Trio in C, H.XV No. 21: 3. Finale* with structure `C (15s) -> G (55s) -> C -> G -> C`). Global chroma correlation alone mislabels `G major` as home (`IV - I - IV - I - IV`) instead of `C major` (`I - V - I - V - I`).

`resolve_neural_home_key` resolves the movement tonic directly from the neural model's own predictions before final decoding:

1. Collects non-silent frames ($\text{RMS} > 0.002$) and averages softmax key probabilities $\exp(\text{log\_prob})$ over:
   - **Global** active frames (`weight = 0.35`)
   - **Opening** edge: first `10%` of active frames, clamped to `2–10 s` (`weight = 0.30`)
   - **Closing** edge: last `10%` of active frames, clamped to `2–10 s` (`weight = 0.35`)
2. Runs an unconstrained neutral Viterbi pass (`home_bias = 0`, no home-return discount) to read `first_seg_state` and `last_seg_state`, adding structural framing bonuses:
   - `+0.28` **bookend bonus** when `first_seg_state == last_seg_state == s`
   - `+0.10` if `last_seg_state == s` only; `+0.05` if `first_seg_state == s` only
3. Reconciles with metadata priors:
   - `Manual`: honored verbatim.
   - `MovementOrTag`: honored unless neural evidence overwhelmingly contradicts it (`best - meta >= 0.45` and `meta < 0.20`).
   - `WorkLevel`: awards a `+0.18` confirmation bonus if the work key frames the opening or closing (`first_seg`, `last_seg`, or edge prob $\ge 0.25$), or `+0.03` otherwise (plus `+0.025` for keys within 2 fifths or parallel mode), preserving contrasting inner-movement tonics.

### Boundary-Modulated Viterbi Decoding (`decode_neural_viterbi_segments`)

Unlike Simple's static transition penalties, the neural decoder modulates transition cost at every frame $t$ using the model's learned boundary probability $p_{\text{bnd}}(t)$:

$$\text{scale}_t = \operatorname{clamp}\!\big(1.0 - \alpha \cdot p_{\text{bnd}}(t),\; 0.15,\; 1.0\big)$$

$$\text{DP}[t, s] = \max_{p \in \{0..23\}}\!\Big(\text{DP}[t-1, p] + \text{scale}_t \cdot T(p, s)\Big) + \log P(s \mid x_t) + b_{\text{home}} \mathbb{1}[s = s_{\text{home}}]$$

- When the boundary head fires at a real cadence/modulation, transition cost drops up to `(1 - alpha)` (`0.40x` at $\alpha = 0.60$), allowing sharp, accurate boundaries while keeping high stability mid-phrase.
- Transition penalties apply a `20%` home-return discount (`0.80x` when transitioning back to `home_key`).
- Calibrated decoding parameters:
  - **TCN:** `close_pen = 12.0`, `distant_pen = 21.6`, `boundary_alpha = 0.60`, `min_segment_ms = 5000`, `brief_return_merge_ms = 16000`.
  - **CQT:** `close_pen = 8.0`, `distant_pen = 14.4`, `boundary_alpha = 0.60`, `min_segment_ms = 5000`, `brief_return_merge_ms = 16000`.
- Post-merge absorbs micro-blips (`< 5 s`) and brief `A -> B -> A` oscillations (`< 16 s`) whose average log-prob gain over `A` is `< 0.75`.

---

## 9. Engine 4: Score-Aligned Analysis — RomanText & Banded DTW

Implemented in `crates/app-core/src/score_source.rs` and `crates/playback/src/score_align.rs`. Runs in parallel during Stage 2 on desktop expanded view and upgrades the track to `TonalityEffectiveTier::Detailed` with exact measure numbers and live Roman-numeral chords.

### Score Source Resolution

1. **Local sidecar override (offline-first):** Checks `<audio_stem>.rntxt` and `<audio_stem>.analysis.txt` next to the audio file.
2. **When-in-Rome corpus (`MarkGotham/When-in-Rome`):** Queries a disk-cached GitHub tree index (~1,294 human-annotated classical movements, 14-day TTL under `<cache_dir>/aria/tonality_scores/`) using composer surname, catalog/opus/number, and movement matching, then caches individual `analysis.txt` files locally by SHA-256 key.

### RomanText Parsing & Harmonic Synthesis

- Parses metadata headers (`Composer`, `Title`, `Time Signature`), measure numbers (`m1`, pickup `m0`), beat offsets (`b2`, `b3.5`), measure-copy directives (`m60-68=m1-9`), key changes (`C:`, `f#:`, `B-:`), secondary/applied chords (`V65/V`, `viio7/ii`, nested chains), cadential 6/4 (`Cad64`), Neapolitan (`N6`), and augmented sixth chords (`It6`, `Fr43`, `Ger65`).
- Synthesizes a 12-bin expected audio chroma template per chord event by summing chord tone weights (root `1.0`, fifth `0.85`, third `0.80`, seventh `0.68`), a `0.14x` 3rd-harmonic overtone on the root, and `0.18x` diatonic key context for passing tones/arpeggios, then L2-normalizing.

### Slope-Constrained Banded DTW Alignment

1. **Pitch anchoring against the score:** Compares global audio chroma vs. duration-weighted score chroma (checking Baroque `+1` semitone and `±2..±5` vocal transpositions).
2. **Compact DTW grid:** Resamples pitch-corrected audio chroma and beat-sampled score chroma to at most `MAX_DTW_FRAMES = 640` frames.
3. **Banded DTW (`banded_dtw_align`):** Uses cosine distance $1 - \cos(a_i, s_j)$ inside a `35%` Sakoe-Chiba band (min `24` frames) with `1.0x` diagonal step cost and `1.25x` horizontal/vertical warp penalty to prevent degenerate time stretching.
4. **Sanity rejection:** Runs a second DTW pass against the **time-reversed** score as a null baseline. Alignment is rejected (falling back cleanly to Stage 1 TCN or Stage 3 CQT) if:
   $$\text{forward\_sim} < 0.58 \quad\text{or}\quad (\text{forward\_sim} < 0.82 \;\land\; \text{forward\_sim} < \text{reverse\_sim} + 0.01)$$
5. **Timestamp projection:** Maps every score beat through the DTW path to audio milliseconds, emitting both contiguous `TonalitySegment` key areas and live `TonalityChordEvent` entries (`measure`, `chord`, `keyLabel`).

---

## 10. Tonic-Relative Harmonies & UI Presentation

Every segment's local key is expressed relative to the resolved movement `home_key` via `describe_key_relation` (`crates/playback/src/tonality.rs`), computing:
- **Roman numeral** (e.g., `I`, `V`, `IV`, `vi`, `iii`, `i`, `♭III`, `♭VI`, `#iv`),
- **Human relation label** (e.g., `Tonic (Home)`, `Dominant`, `Subdominant`, `Relative minor`, `Parallel minor`, `Chromatic mediant`),
- **Semantic `TonalityCategory`** (`home`, `dominant`, `subdominant`, `mediant`, `distant`, `ambiguous`) assigned consistently by semitone distance from the tonic across both major- and minor-key tracks (`0` = Home/Parallel `∥`, `7` = Dominant `V/v`, `2|5` = Subdominant `IV/iv/ii/II`, `3|4|8|9` = Relative/Mediant `III/iii/VI/vi`, others = Distant). Paired with a colorblind-safe Okabe-Ito-inspired palette across dark and light themes where **Major** renders as a brighter solid fill (uppercase numeral) and **Minor** renders as a darker shade with a `−45°` diagonal stripe pattern (lowercase numeral, dashed node ring on the Circle of Fifths). All ribbon segments keep consistent full color with an inset top/bottom ring marking the active segment.

In the frontend (`src/features/now-playing/TonalityAnalysisCard.tsx`, `PlayerPane.tsx`, `PlaybackBar.tsx`):
- **Player strip:** Displays the active key and Roman numeral in sync with playback position, automatically reflecting upgraded tiers (`NeuralTcn`, `NeuralCqt`, `Detailed`) as soon as they publish.
- **Interactive Circle of Fifths:** Highlights the home tonic and active local key with fifth-distance arcs; right-clicking any major/minor node sets (or clears) a manual home-key override.
- **Timeline & Detected Key Outline:** Clicking any segment bar or outline row seeks playback to that modulation boundary; `Detailed` tier additionally displays live measure numbers and Roman-numeral chords via binary search over `chordEvents`.

---

## 11. Offline Training, Tuning & Benchmark Results

### Dataset & Training Pipeline (`ml/tonality/`)

- **Dataset export (`crates/app-core/examples/export_tonality_dataset.rs`):** Matches local library recordings to When-in-Rome analyses via verified DTW alignment (`DTW >= 0.62`), exporting 414 tracks (~37.8 hours) of exact Rust-extracted `[T, 25]` and `[T, 72]` features plus frame-level key, boundary, and chord-root labels.
- **Leak-free work-grouped splits (`splits.json`):** `70%` train / `15%` val (59 tracks) / `15%` test (51 tracks) grouped by `(composer, work)` so neither alternate recordings nor sibling movements leak across splits.
- **Data augmentation:**
  - Option 1 (TCN): full 12-semitone circular chroma pitch-shift augmentation.
  - Option 2 (CQT): `±5` semitone CQT pitch-shift, random spectral-tilt EQ jitter, and SpecAugment time/frequency masking.
- **Multi-task optimization:** `AdamW` + cosine annealing, `CrossEntropyLoss(label_smoothing=0.05)` on 24 key classes + `BCEWithLogitsLoss(pos_weight=12.0)` on sparse modulation boundaries (plus auxiliary 12-class chord-root cross-entropy for Option 2 CQT). Viterbi transition penalties are grid-calibrated on `val` after training.

### Evaluation Metrics

- **MIREX Weighted Accuracy (`WAcc`):** Standard MIREX key scoring (`1.0` exact, `0.5` fifth, `0.3` relative, `0.2` parallel, `0.0` other) evaluated frame-by-frame against DTW-aligned human annotations.
- **Exact Key Accuracy (`Exact`):** Fraction of frames matching exact pitch class and mode.
- **Home Key Accuracy:** Fraction of pieces whose resolved movement home key matches the human score's home key.
- **Boundary Precision / Recall / F1 (`±4 s`):** Modulation boundary matching within a `±4 s` tolerance window.

### Held-Out Test Set (`n = 51` unseen works, `ml/tonality/artifacts/*_eval_report.json`)

| Model | MIREX WAcc | Exact Key Acc | Segments (Auto / Hum) | Boundary F1 (`±4 s`) | Composite Objective |
| --- | ---: | ---: | --- | ---: | ---: |
| Simple v2 (Tuned DSP) | 62.46% | 50.63% | 525 / 586 (`0.90x`) | 31.3% | 0.4303 |
| **Option 1: Neural TCN** | **73.19%** | **63.69%** | 421 / 586 (`0.72x`) | 27.8% | **0.4661** |
| **Option 2: Neural CQT** | **70.76%** | **61.91%** | 460 / 586 (`0.78x`) | 28.5% | **0.4602** |

### 4-Way Reference Benchmark (`tonality_tune --max-tracks 36 --min-align 0.62 --compare-models`)

| Model | Avg Latency | Home Key Acc | MIREX WAcc | Exact Key Acc | Segments (Auto / Hum) | Boundary Prec / Rec / F1 | Composite |
| --- | ---: | ---: | ---: | ---: | --- | --- | ---: |
| Simple v1 (Pre-tuning DSP) | — | 77.8% | 64.46% | 53.55% | 598 / 387 (`1.55x`) | 30.7% / 53.4% / 34.2% | 0.4038 |
| Simple v2 (Tuned DSP) | — | 77.8% | 67.57% | 57.65% | 383 / 387 (`0.99x`) | 44.4% / 45.4% / 36.3% | 0.4902 |
| **Option 1: Neural TCN** | **24.1 ms** | **91.7%** | **79.04%** | **71.54%** | 292 / 387 (`0.75x`) | 51.8% / 33.7% / 29.5% | **0.5256** |
| **Option 2: Neural CQT** | **468.9 ms** | **88.9%** | **82.61%** | **76.33%** | 280 / 387 (`0.72x`) | **63.7%** / 44.7% / **44.0%** | **0.5974** |

*(Replacing legacy Simple global-chroma home-key resolution with `resolve_neural_home_key` improved neural Home Key Accuracy from `77.8%` to `91.7%` for TCN and `88.9%` for CQT.)*

---

## 12. Module Ownership Map

| Path | Responsibility |
| --- | --- |
| `crates/domain/src/lib.rs` | Serializable DTOs (`TonalitySnapshot`, `TonalitySegment`, `TonalityChordEvent`, `TonalityKey`, `TonalityAnalysisMode`, `TonalityEffectiveTier`, `TonalityMetadataHint`) |
| `crates/playback/src/tonality.rs` | Metadata prior & era parsing, fine-tuning/Baroque pitch anchoring, Simple 4096-pt chroma extraction, Albrecht-Shanahan profiles, Simple Viterbi HMM (`baseline_v1` / `tuned_v2`), Roman-numeral key relations |
| `crates/playback/src/tonality_features.rs` | Dual 4096-pt + 8192-pt Symphonia extractor producing exact Simple + split-chroma `[T, 25]` + 6-octave log-CQT `[T, 72]` features |
| `crates/playback/src/tonality_tcn.rs` | Pure-Rust `ATCN` v1 TCN engine, `resolve_neural_home_key`, shared boundary-modulated neural Viterbi decoder, PyTorch golden parity & bookend-tonic tests |
| `crates/playback/src/tonality_cqt.rs` | Lazy `tract-onnx` 6-octave CQT inference engine and PyTorch golden parity test |
| `crates/playback/src/score_align.rs` | RomanText parser, chord chroma synthesizer, slope-constrained Banded DTW aligner with reverse-score rejection |
| `crates/playback/models/` | Embedded weights (`aria_tcn_v1.bin`, `aria_cqt_v1.onnx`) and golden parity vectors |
| `crates/app-core/src/tonality_worker.rs` | `TonalityCoordinator`: tiered desktop/mobile pipeline, symphony/concerto CQT gating, 24-entry LRU cache, cancellation, instant manual home-key override |
| `crates/app-core/src/score_source.rs` | Local `.rntxt`/`.analysis.txt` sidecar loader and disk-cached When-in-Rome corpus resolver |
| `crates/app-core/examples/tonality_tune.rs` | Offline DSP parameter tuner & 4-way benchmark against When-in-Rome references |
| `crates/app-core/examples/export_tonality_dataset.rs` | Offline Rust feature & ground-truth dataset exporter for GPU training |
| `ml/tonality/` | PyTorch training scripts (`train_tcn.py`, `train_cqt.py`, `models.py`, `dataset.py`, `metrics.py`) and evaluation reports |
| `src-tauri/src/commands/playback.rs` | Thin Tauri IPC commands (`get_tonality_snapshot`, `set_tonality_expanded`, `set_tonality_home_key`) |
| `src/features/now-playing/TonalityAnalysisCard.tsx` | Circle of Fifths, timeline bar, modulation outline, manual home-key context menu, live chord readout |
