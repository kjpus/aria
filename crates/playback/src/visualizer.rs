//! Desktop-only real-time audio visualization tap, two-window hybrid log-pitch FFT analyzer,
//! and static track-wide macro dynamics waveform extractor.
//!
//! # Real-Time Audio Safety
//! - [`VisualizerTap`] is completely lock-free and allocation-free on the audio producer path.
//! - When disabled (`enabled == false`), producer calls return after a single relaxed atomic load.
//! - On Android (`target_os = "android"`), tapping and analysis compile down to no-ops because
//!   visualization is desktop-only.

use std::{
    num::NonZero,
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

#[cfg(not(target_os = "android"))]
use std::{f32::consts::PI, fs::File, path::Path};

use aria_domain::{VisualizerFrame, VISUALIZER_PITCH_BINS};
use rodio::{source::SeekError, Source};

#[cfg(not(target_os = "android"))]
use aria_domain::{TrackWaveformSnapshot, TRACK_WAVEFORM_BUCKETS};
#[cfg(not(target_os = "android"))]
use realfft::{num_complex::Complex, RealFftPlanner, RealToComplex};
#[cfg(not(target_os = "android"))]
use symphonia::{
    core::{
        audio::SampleBuffer,
        codecs::{DecoderOptions, CODEC_TYPE_NULL},
        errors::Error as SymphoniaError,
        formats::FormatOptions,
        io::MediaSourceStream,
        meta::MetadataOptions,
        probe::Hint,
    },
    default::{get_codecs, get_probe},
};

/// Power-of-two ring capacity (65,536 mono samples ≈ 1.48 s @ 44.1 kHz, ≈ 341 ms @ 192 kHz).
const RING_CAPACITY: usize = 65_536;
const RING_MASK: usize = RING_CAPACITY - 1;

#[cfg(not(target_os = "android"))]
const BASS_FFT_SIZE: usize = 8192;
#[cfg(not(target_os = "android"))]
const TREBLE_FFT_SIZE: usize = 2048;
#[cfg(not(target_os = "android"))]
const CROSSOVER_HZ: f32 = 350.0;
#[cfg(not(target_os = "android"))]
const MIN_PITCH_MIDI: f32 = 36.0; // C2 (65.41 Hz)
#[cfg(not(target_os = "android"))]
const MIN_FREQ_HZ: f32 = 60.0;
#[cfg(not(target_os = "android"))]
const MAX_FREQ_HZ: f32 = 4200.0; // Slightly above B7 (3951 Hz)
#[cfg(not(target_os = "android"))]
const DB_FLOOR: f32 = -66.0;
#[cfg(not(target_os = "android"))]
const DB_CEIL: f32 = -4.0;

/// Lock-free, single-producer / single-consumer-friendly circular audio tap shared between
/// playback output paths and the desktop visualizer analyzer thread.
pub struct VisualizerTap {
    enabled: AtomicBool,
    sample_rate: AtomicU32,
    write_pos: AtomicUsize,
    generation: AtomicU64,
    #[cfg(not(target_os = "android"))]
    buffer: Box<[AtomicU32]>,
}

impl Default for VisualizerTap {
    fn default() -> Self {
        Self::new()
    }
}

impl VisualizerTap {
    pub fn new() -> Self {
        #[cfg(not(target_os = "android"))]
        let buffer = {
            let mut vec = Vec::with_capacity(RING_CAPACITY);
            for _ in 0..RING_CAPACITY {
                vec.push(AtomicU32::new(0));
            }
            vec.into_boxed_slice()
        };

        Self {
            enabled: AtomicBool::new(false),
            sample_rate: AtomicU32::new(44_100),
            write_pos: AtomicUsize::new(0),
            generation: AtomicU64::new(0),
            #[cfg(not(target_os = "android"))]
            buffer,
        }
    }

    #[inline]
    pub fn is_enabled(&self) -> bool {
        #[cfg(target_os = "android")]
        {
            false
        }
        #[cfg(not(target_os = "android"))]
        {
            self.enabled.load(Ordering::Relaxed)
        }
    }

    pub fn set_enabled(&self, enabled: bool) {
        #[cfg(target_os = "android")]
        {
            let _ = enabled;
        }
        #[cfg(not(target_os = "android"))]
        {
            let prev = self.enabled.swap(enabled, Ordering::Relaxed);
            if !prev && enabled {
                self.clear();
            }
        }
    }

    /// Flush buffered samples (called on seek, stop, pause, or track switch so stale audio
    /// never lingers in the spectrum or spectrogram).
    pub fn clear(&self) {
        #[cfg(not(target_os = "android"))]
        {
            self.write_pos.store(0, Ordering::Release);
            self.generation.fetch_add(1, Ordering::AcqRel);
        }
    }

    #[inline]
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate.load(Ordering::Relaxed).max(8_000)
    }

    #[inline]
    pub fn write_pos(&self) -> usize {
        self.write_pos.load(Ordering::Acquire)
    }

    #[inline]
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    #[inline]
    pub fn push_mono(&self, sample: f32, sample_rate: u32) {
        #[cfg(target_os = "android")]
        {
            let _ = (sample, sample_rate);
        }
        #[cfg(not(target_os = "android"))]
        {
            if !self.enabled.load(Ordering::Relaxed) {
                return;
            }
            if sample_rate > 0 && self.sample_rate.load(Ordering::Relaxed) != sample_rate {
                self.sample_rate.store(sample_rate, Ordering::Relaxed);
            }
            let pos = self.write_pos.load(Ordering::Relaxed);
            self.buffer[pos & RING_MASK].store(sample.to_bits(), Ordering::Relaxed);
            self.write_pos.store(pos.wrapping_add(1), Ordering::Release);
        }
    }

    /// Push interleaved `f32` PCM frames into the tap (downmixing multi-channel frames to mono).
    pub fn push_interleaved_f32(&self, samples: &[f32], channels: u16, sample_rate: u32) {
        #[cfg(target_os = "android")]
        {
            let _ = (samples, channels, sample_rate);
        }
        #[cfg(not(target_os = "android"))]
        {
            if !self.enabled.load(Ordering::Relaxed) || samples.is_empty() || channels == 0 {
                return;
            }
            if sample_rate > 0 && self.sample_rate.load(Ordering::Relaxed) != sample_rate {
                self.sample_rate.store(sample_rate, Ordering::Relaxed);
            }
            let ch = channels as usize;
            let inv_ch = 1.0 / ch as f32;
            let mut pos = self.write_pos.load(Ordering::Relaxed);
            for frame in samples.chunks_exact(ch) {
                let mut sum = 0.0f32;
                for &s in frame {
                    sum += s;
                }
                let mono = sum * inv_ch;
                self.buffer[pos & RING_MASK].store(mono.to_bits(), Ordering::Relaxed);
                pos = pos.wrapping_add(1);
            }
            self.write_pos.store(pos, Ordering::Release);
        }
    }

    /// Push raw little-endian WASAPI PCM bytes (`i16`, `i32`, or `f32`) safely without unaligned
    /// pointer casts. Called pre-volume on the WASAPI render thread before `GetBuffer`.
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub fn push_pcm_le_bytes(
        &self,
        bytes: &[u8],
        container_bits: u16,
        is_float: bool,
        channels: u16,
        sample_rate: u32,
    ) {
        #[cfg(target_os = "android")]
        {
            let _ = (bytes, container_bits, is_float, channels, sample_rate);
        }
        #[cfg(not(target_os = "android"))]
        {
            if !self.enabled.load(Ordering::Relaxed) || bytes.is_empty() || channels == 0 {
                return;
            }
            if sample_rate > 0 && self.sample_rate.load(Ordering::Relaxed) != sample_rate {
                self.sample_rate.store(sample_rate, Ordering::Relaxed);
            }
            let bytes_per_sample = (container_bits / 8) as usize;
            if bytes_per_sample == 0 {
                return;
            }
            let ch = channels as usize;
            let frame_bytes = bytes_per_sample * ch;
            if frame_bytes == 0 {
                return;
            }
            let inv_ch = 1.0 / ch as f32;
            let mut pos = self.write_pos.load(Ordering::Relaxed);

            match (container_bits, is_float) {
                (16, false) => {
                    for frame in bytes.chunks_exact(frame_bytes) {
                        let mut sum = 0.0f32;
                        for &sample_bytes in frame.as_chunks::<2>().0 {
                            let s = i16::from_le_bytes(sample_bytes);
                            sum += s as f32 / 32_768.0;
                        }
                        self.buffer[pos & RING_MASK]
                            .store((sum * inv_ch).to_bits(), Ordering::Relaxed);
                        pos = pos.wrapping_add(1);
                    }
                }
                (32, false) => {
                    for frame in bytes.chunks_exact(frame_bytes) {
                        let mut sum = 0.0f32;
                        for &sample_bytes in frame.as_chunks::<4>().0 {
                            let s = i32::from_le_bytes(sample_bytes);
                            sum += (s as f64 / 2_147_483_648.0) as f32;
                        }
                        self.buffer[pos & RING_MASK]
                            .store((sum * inv_ch).to_bits(), Ordering::Relaxed);
                        pos = pos.wrapping_add(1);
                    }
                }
                (32, true) => {
                    for frame in bytes.chunks_exact(frame_bytes) {
                        let mut sum = 0.0f32;
                        for &sample_bytes in frame.as_chunks::<4>().0 {
                            let s = f32::from_le_bytes(sample_bytes);
                            sum += s;
                        }
                        self.buffer[pos & RING_MASK]
                            .store((sum * inv_ch).to_bits(), Ordering::Relaxed);
                        pos = pos.wrapping_add(1);
                    }
                }
                _ => return,
            }

            self.write_pos.store(pos, Ordering::Release);
        }
    }

    /// Copy the most recent `out.len()` mono samples into `out` (oldest -> newest).
    /// Returns `(valid_sample_count, sample_rate, write_pos, generation)`.
    #[cfg(not(target_os = "android"))]
    pub fn copy_recent_mono(&self, out: &mut [f32]) -> (usize, u32, usize, u64) {
        let gen_before = self.generation.load(Ordering::Acquire);
        let write_pos = self.write_pos.load(Ordering::Acquire);
        let sample_rate = self.sample_rate();
        let available = write_pos.min(RING_CAPACITY);
        let count = out.len().min(available);
        if count == 0 {
            out.fill(0.0);
            return (0, sample_rate, write_pos, gen_before);
        }

        let start = write_pos.wrapping_sub(count);
        let pad = out.len() - count;
        if pad > 0 {
            out[..pad].fill(0.0);
        }
        for (i, slot) in out[pad..].iter_mut().enumerate() {
            let bits = self.buffer[start.wrapping_add(i) & RING_MASK].load(Ordering::Relaxed);
            let val = f32::from_bits(bits);
            *slot = if val.is_finite() { val } else { 0.0 };
        }
        (count, sample_rate, write_pos, gen_before)
    }
}

/// Thin `rodio::Source` wrapper that taps decoded samples pre-volume as the audio mixer pulls them.
pub struct VisualizerTapSource<S> {
    inner: S,
    tap: Arc<VisualizerTap>,
    channels: usize,
    sample_rate: u32,
    channel_index: usize,
    frame_acc: f32,
}

impl<S: Source> VisualizerTapSource<S> {
    pub fn new(inner: S, tap: Arc<VisualizerTap>) -> Self {
        let channels = inner.channels().get() as usize;
        let sample_rate = inner.sample_rate().get();
        Self {
            inner,
            tap,
            channels: channels.max(1),
            sample_rate,
            channel_index: 0,
            frame_acc: 0.0,
        }
    }
}

impl<S: Source> Iterator for VisualizerTapSource<S> {
    type Item = rodio::Sample;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let sample = self.inner.next()?;
        if self.tap.is_enabled() {
            if self.channel_index == 0 {
                self.channels = (self.inner.channels().get() as usize).max(1);
                self.sample_rate = self.inner.sample_rate().get();
            }
            self.frame_acc += sample;
            self.channel_index += 1;
            if self.channel_index >= self.channels {
                let mono = self.frame_acc / self.channels as f32;
                self.tap.push_mono(mono, self.sample_rate);
                self.frame_acc = 0.0;
                self.channel_index = 0;
            }
        } else if self.channel_index != 0 {
            self.frame_acc = 0.0;
            self.channel_index = 0;
        }
        Some(sample)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

impl<S: Source> Source for VisualizerTapSource<S> {
    fn current_span_len(&self) -> Option<usize> {
        self.inner.current_span_len()
    }

    fn channels(&self) -> NonZero<u16> {
        self.inner.channels()
    }

    fn sample_rate(&self) -> NonZero<u32> {
        self.inner.sample_rate()
    }

    fn total_duration(&self) -> Option<Duration> {
        self.inner.total_duration()
    }

    fn try_seek(&mut self, pos: Duration) -> Result<(), SeekError> {
        self.channel_index = 0;
        self.frame_acc = 0.0;
        self.tap.clear();
        self.inner.try_seek(pos)
    }
}

#[cfg(not(target_os = "android"))]
fn compute_decimation(sample_rate: u32) -> usize {
    if sample_rate > 140_000 {
        4
    } else if sample_rate > 64_000 {
        2
    } else {
        1
    }
}

/// Two-window hybrid `realfft` analyzer producing 72 log-pitch semitone bins (C2..B7).
///
/// Uses an 8192-pt Hann FFT below 350 Hz (crisp 5.4 Hz bass pitch resolution for cello/contrabass)
/// and a 2048-pt Hann FFT above 350 Hz (snappy 46 ms transient response for violins/timpani/piano).
#[cfg(not(target_os = "android"))]
pub struct VisualizerAnalyzer {
    fft_bass: Arc<dyn RealToComplex<f32>>,
    win_bass: Vec<f32>,
    in_bass: Vec<f32>,
    spec_bass: Vec<Complex<f32>>,
    scratch_bass: Vec<Complex<f32>>,

    fft_treble: Arc<dyn RealToComplex<f32>>,
    win_treble: Vec<f32>,
    in_treble: Vec<f32>,
    spec_treble: Vec<Complex<f32>>,
    scratch_treble: Vec<Complex<f32>>,

    raw_scratch: Vec<f32>,
    decimated: Vec<f32>,

    configured_eff_sr: u32,
    bass_map: Vec<(usize, usize, f32, usize, f32)>,
    treble_map: Vec<(usize, usize, f32, usize, f32)>,
    bin_weight_sums: [f32; VISUALIZER_PITCH_BINS],

    last_write_pos: usize,
    last_generation: u64,
    stale_ticks: u32,
    sequence: u64,
}

#[cfg(not(target_os = "android"))]
impl Default for VisualizerAnalyzer {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(not(target_os = "android"))]
impl VisualizerAnalyzer {
    pub fn new() -> Self {
        let mut planner = RealFftPlanner::<f32>::new();

        let fft_bass = planner.plan_fft_forward(BASS_FFT_SIZE);
        let in_bass = fft_bass.make_input_vec();
        let spec_bass = fft_bass.make_output_vec();
        let scratch_bass = fft_bass.make_scratch_vec();
        let win_bass: Vec<f32> = (0..BASS_FFT_SIZE)
            .map(|i| 0.5 * (1.0 - (2.0 * PI * i as f32 / (BASS_FFT_SIZE - 1) as f32).cos()))
            .collect();

        let fft_treble = planner.plan_fft_forward(TREBLE_FFT_SIZE);
        let in_treble = fft_treble.make_input_vec();
        let spec_treble = fft_treble.make_output_vec();
        let scratch_treble = fft_treble.make_scratch_vec();
        let win_treble: Vec<f32> = (0..TREBLE_FFT_SIZE)
            .map(|i| 0.5 * (1.0 - (2.0 * PI * i as f32 / (TREBLE_FFT_SIZE - 1) as f32).cos()))
            .collect();

        let mut analyzer = Self {
            fft_bass,
            win_bass,
            in_bass,
            spec_bass,
            scratch_bass,
            fft_treble,
            win_treble,
            in_treble,
            spec_treble,
            scratch_treble,
            raw_scratch: vec![0.0; BASS_FFT_SIZE * 4],
            decimated: vec![0.0; BASS_FFT_SIZE],
            configured_eff_sr: 0,
            bass_map: Vec::new(),
            treble_map: Vec::new(),
            bin_weight_sums: [1.0; VISUALIZER_PITCH_BINS],
            last_write_pos: 0,
            last_generation: 0,
            stale_ticks: 0,
            sequence: 0,
        };
        analyzer.rebuild_bin_maps(44_100);
        analyzer
    }

    fn rebuild_bin_maps(&mut self, eff_sr: u32) {
        if self.configured_eff_sr == eff_sr && eff_sr > 0 {
            return;
        }
        self.configured_eff_sr = eff_sr;
        self.bass_map.clear();
        self.treble_map.clear();
        self.bin_weight_sums = [0.0; VISUALIZER_PITCH_BINS];

        let sr = eff_sr as f32;
        let max_bin_idx = VISUALIZER_PITCH_BINS - 1;

        // Low-frequency map (60 Hz .. CROSSOVER_HZ) from 8192-pt FFT
        for bin in 1..(BASS_FFT_SIZE / 2) {
            let freq = (bin as f32) * sr / (BASS_FFT_SIZE as f32);
            if !(MIN_FREQ_HZ..CROSSOVER_HZ).contains(&freq) {
                continue;
            }
            let midi = 69.0 + 12.0 * (freq / 440.0).log2();
            let rel = midi - MIN_PITCH_MIDI;
            if rel < -0.5 || rel > (max_bin_idx as f32 + 0.5) {
                continue;
            }
            let clamped = rel.clamp(0.0, max_bin_idx as f32);
            let idx0 = (clamped.floor() as usize).min(max_bin_idx);
            let idx1 = (idx0 + 1).min(max_bin_idx);
            let frac = clamped - idx0 as f32;
            let w0 = 1.0 - frac;
            let w1 = frac;
            self.bin_weight_sums[idx0] += w0;
            self.bin_weight_sums[idx1] += w1;
            self.bass_map.push((bin, idx0, w0, idx1, w1));
        }

        // Mid/High-frequency map (CROSSOVER_HZ .. MAX_FREQ_HZ) from 2048-pt FFT
        for bin in 1..(TREBLE_FFT_SIZE / 2) {
            let freq = (bin as f32) * sr / (TREBLE_FFT_SIZE as f32);
            if !(CROSSOVER_HZ..=MAX_FREQ_HZ).contains(&freq) {
                continue;
            }
            let midi = 69.0 + 12.0 * (freq / 440.0).log2();
            let rel = midi - MIN_PITCH_MIDI;
            if rel < 0.0 || rel > (max_bin_idx as f32 + 0.5) {
                continue;
            }
            let clamped = rel.clamp(0.0, max_bin_idx as f32);
            let idx0 = (clamped.floor() as usize).min(max_bin_idx);
            let idx1 = (idx0 + 1).min(max_bin_idx);
            let frac = clamped - idx0 as f32;
            let w0 = 1.0 - frac;
            let w1 = frac;
            self.bin_weight_sums[idx0] += w0;
            self.bin_weight_sums[idx1] += w1;
            self.treble_map.push((bin, idx0, w0, idx1, w1));
        }

        for w in &mut self.bin_weight_sums {
            if *w < 1e-4 {
                *w = 1.0;
            }
        }
    }

    /// Analyze the latest samples from `tap` and return a compact `VisualizerFrame`.
    pub fn analyze_tap(&mut self, tap: &VisualizerTap, is_playing: bool) -> VisualizerFrame {
        self.sequence = self.sequence.wrapping_add(1);
        let sample_rate = tap.sample_rate();

        if !is_playing {
            self.stale_ticks = 0;
            return VisualizerFrame::silent(self.sequence, sample_rate);
        }

        let decim = compute_decimation(sample_rate);
        let raw_needed = BASS_FFT_SIZE * decim;
        if self.raw_scratch.len() != raw_needed {
            self.raw_scratch.resize(raw_needed, 0.0);
        }

        let (count, actual_sr, write_pos, generation) = tap.copy_recent_mono(&mut self.raw_scratch);
        if generation != self.last_generation {
            self.last_generation = generation;
            self.last_write_pos = write_pos;
            self.stale_ticks = 0;
        } else if write_pos == self.last_write_pos {
            self.stale_ticks = self.stale_ticks.saturating_add(1);
            // If no new samples arrived for ~160 ms (5 ticks at 30 Hz), treat as idle/draining.
            if self.stale_ticks >= 5 {
                return VisualizerFrame::silent(self.sequence, actual_sr);
            }
        } else {
            self.last_write_pos = write_pos;
            self.stale_ticks = 0;
        }

        if count < 256 {
            return VisualizerFrame::silent(self.sequence, actual_sr);
        }

        let decim = compute_decimation(actual_sr);
        let eff_sr = (actual_sr / decim as u32).max(8_000);
        self.rebuild_bin_maps(eff_sr);

        // Boxcar decimate raw_scratch into self.decimated (length BASS_FFT_SIZE)
        if decim == 1 {
            self.decimated.copy_from_slice(&self.raw_scratch[..BASS_FFT_SIZE]);
        } else {
            let inv_d = 1.0 / decim as f32;
            for (dst, chunk) in self
                .decimated
                .iter_mut()
                .zip(self.raw_scratch[..BASS_FFT_SIZE * decim].chunks_exact(decim))
            {
                let mut s = 0.0f32;
                for &v in chunk {
                    s += v;
                }
                *dst = s * inv_d;
            }
        }

        self.analyze_decimated_window(actual_sr)
    }

    /// Analyze a caller-supplied mono window (length >= `BASS_FFT_SIZE`, at `sample_rate`).
    /// Used both internally and in deterministic unit tests.
    pub fn analyze_samples(&mut self, samples: &[f32], sample_rate: u32) -> VisualizerFrame {
        self.sequence = self.sequence.wrapping_add(1);
        let decim = compute_decimation(sample_rate);
        let eff_sr = (sample_rate / decim as u32).max(8_000);
        self.rebuild_bin_maps(eff_sr);

        self.decimated.fill(0.0);
        if decim == 1 {
            let n = samples.len().min(BASS_FFT_SIZE);
            let src_start = samples.len() - n;
            let dst_start = BASS_FFT_SIZE - n;
            self.decimated[dst_start..].copy_from_slice(&samples[src_start..]);
        } else {
            let max_decim = (samples.len() / decim).min(BASS_FFT_SIZE);
            let src_start = samples.len() - max_decim * decim;
            let dst_start = BASS_FFT_SIZE - max_decim;
            let inv_d = 1.0 / decim as f32;
            for (dst, chunk) in self.decimated[dst_start..]
                .iter_mut()
                .zip(samples[src_start..].chunks_exact(decim))
            {
                let mut s = 0.0f32;
                for &v in chunk {
                    s += v;
                }
                *dst = s * inv_d;
            }
        }

        self.analyze_decimated_window(sample_rate)
    }

    fn analyze_decimated_window(&mut self, reported_sample_rate: u32) -> VisualizerFrame {
        // Compute pre-volume RMS & peak on the most recent 2048-sample slice (~46 ms)
        let recent_slice = &self.decimated[(BASS_FFT_SIZE - TREBLE_FFT_SIZE)..];
        let mut sum_sq = 0.0f32;
        let mut peak = 0.0f32;
        for &s in recent_slice {
            sum_sq += s * s;
            let a = s.abs();
            if a > peak {
                peak = a;
            }
        }
        let rms = (sum_sq / TREBLE_FFT_SIZE as f32).sqrt();
        let rms_db = if rms > 1e-6 {
            (20.0 * rms.log10()).clamp(-96.0, 0.0)
        } else {
            -96.0
        };
        let peak_db = if peak > 1e-6 {
            (20.0 * peak.log10()).clamp(-96.0, 0.0)
        } else {
            -96.0
        };

        // 1. Bass 8192-pt Hann FFT
        for ((dst, &src), &w) in self
            .in_bass
            .iter_mut()
            .zip(self.decimated.iter())
            .zip(self.win_bass.iter())
        {
            *dst = src * w;
        }
        let _ = self
            .fft_bass
            .process_with_scratch(&mut self.in_bass, &mut self.spec_bass, &mut self.scratch_bass);

        // 2. Treble 2048-pt Hann FFT on most recent slice
        for ((dst, &src), &w) in self
            .in_treble
            .iter_mut()
            .zip(recent_slice.iter())
            .zip(self.win_treble.iter())
        {
            *dst = src * w;
        }
        let _ = self.fft_treble.process_with_scratch(
            &mut self.in_treble,
            &mut self.spec_treble,
            &mut self.scratch_treble,
        );

        // Normalize FFT amplitude: for a Hann window, coherent gain is 0.5, so 0 dBFS sine
        // produces magnitude ≈ N / 4.
        let bass_norm = 4.0 / (BASS_FFT_SIZE as f32);
        let treble_norm = 4.0 / (TREBLE_FFT_SIZE as f32);

        let mut pitch_energy = [0.0f32; VISUALIZER_PITCH_BINS];
        let mut pitch_peak = [0.0f32; VISUALIZER_PITCH_BINS];

        for &(bin, idx0, w0, idx1, w1) in &self.bass_map {
            let c = self.spec_bass[bin];
            let mag = (c.re * c.re + c.im * c.im).sqrt() * bass_norm;
            pitch_energy[idx0] += mag * mag * w0;
            pitch_energy[idx1] += mag * mag * w1;
            if mag * w0 > pitch_peak[idx0] {
                pitch_peak[idx0] = mag * w0;
            }
            if mag * w1 > pitch_peak[idx1] {
                pitch_peak[idx1] = mag * w1;
            }
        }

        for &(bin, idx0, w0, idx1, w1) in &self.treble_map {
            let c = self.spec_treble[bin];
            let mag = (c.re * c.re + c.im * c.im).sqrt() * treble_norm;
            pitch_energy[idx0] += mag * mag * w0;
            pitch_energy[idx1] += mag * mag * w1;
            if mag * w0 > pitch_peak[idx0] {
                pitch_peak[idx0] = mag * w0;
            }
            if mag * w1 > pitch_peak[idx1] {
                pitch_peak[idx1] = mag * w1;
            }
        }

        let mut bins = vec![0u8; VISUALIZER_PITCH_BINS];
        let db_span = DB_CEIL - DB_FLOOR;
        for i in 0..VISUALIZER_PITCH_BINS {
            // Blend RMS energy density with local spectral peak so pure solo notes stay vivid
            // across octaves without wide high-frequency bands over-darkening.
            let avg_amp = (pitch_energy[i] / self.bin_weight_sums[i]).sqrt();
            let amp = avg_amp.max(pitch_peak[i] * 0.85);
            let db = if amp > 1e-6 {
                20.0 * amp.log10()
            } else {
                -120.0
            };
            let norm = ((db - DB_FLOOR) / db_span).clamp(0.0, 1.0);
            bins[i] = (norm * 255.0).round() as u8;
        }

        VisualizerFrame {
            bins,
            rms_db,
            peak_db,
            sample_rate: reported_sample_rate,
            sequence: self.sequence,
            active: true,
        }
    }
}

/// Fast single-pass `symphonia` extractor that computes a compact static macro dynamics silhouette
/// (`TRACK_WAVEFORM_BUCKETS` normalized RMS values) for the desktop `PlayerBar` seekbar.
#[cfg(not(target_os = "android"))]
pub fn extract_track_waveform(
    path: &Path,
    track_id: &str,
    fallback_duration_ms: u64,
    num_buckets: usize,
    cancel: &AtomicBool,
) -> Result<TrackWaveformSnapshot, String> {
    let buckets = num_buckets.clamp(32, 512);
    let file = File::open(path).map_err(|e| format!("failed to open audio file: {e}"))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());

    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }

    let probed = get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|e| format!("symphonia probe failed: {e}"))?;

    let mut format = probed.format;
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        .ok_or_else(|| "no playable audio track found".to_string())?;
    let track_id_num = track.id;
    let codec_params = track.codec_params.clone();
    let sample_rate = codec_params.sample_rate.unwrap_or(44_100).max(1);
    let total_frames_hint = codec_params.n_frames;
    let duration_ms = total_frames_hint
        .map(|frames| ((frames as f64 / sample_rate as f64) * 1000.0).round() as u64)
        .filter(|&ms| ms > 0)
        .unwrap_or(fallback_duration_ms);

    let mut decoder = get_codecs()
        .make(&codec_params, &DecoderOptions::default())
        .map_err(|e| format!("symphonia decoder init failed: {e}"))?;

    // Collect coarse ~50 ms RMS chunks (~20 chunks/sec, so a 20-minute symphony is only ~24k f32s)
    // and then downsample to exact `buckets` so tracks with missing `n_frames` metadata still
    // span 100% of the seekbar accurately.
    let chunk_frames = ((sample_rate as usize) / 20).max(512);
    let mut chunk_rms: Vec<f32> = Vec::with_capacity(
        total_frames_hint
            .map(|f| (f as usize / chunk_frames).saturating_add(4))
            .unwrap_or(1024),
    );
    let mut acc_sq = 0.0f64;
    let mut acc_frames = 0usize;
    let mut total_decoded_frames = 0u64;
    let mut sample_buf: Option<SampleBuffer<f32>> = None;

    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("waveform extraction cancelled".to_string());
        }

        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(SymphoniaError::ResetRequired) => break,
            Err(err) => return Err(format!("demux error: {err}")),
        };

        if packet.track_id() != track_id_num {
            continue;
        }

        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(SymphoniaError::DecodeError(_)) => continue,
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(_) => break,
        };

        let spec = *decoded.spec();
        let channels = spec.channels.count().max(1);
        let buf = sample_buf
            .get_or_insert_with(|| SampleBuffer::<f32>::new(decoded.capacity() as u64, spec));
        if buf.capacity() < decoded.capacity() {
            *buf = SampleBuffer::<f32>::new(decoded.capacity() as u64, spec);
        }
        buf.copy_interleaved_ref(decoded);
        let samples = buf.samples();
        let inv_ch = 1.0 / channels as f32;

        // Stride by 2 frames on hi-res audio (>64 kHz) for speed; RMS envelope is unaffected.
        let stride = if sample_rate > 140_000 {
            4
        } else if sample_rate > 64_000 {
            2
        } else {
            1
        };
        let frame_count = samples.len() / channels;
        total_decoded_frames += frame_count as u64;

        let mut f = 0usize;
        while f < frame_count {
            let base = f * channels;
            let mut mono = 0.0f32;
            for c in 0..channels {
                mono += samples[base + c];
            }
            mono *= inv_ch;
            acc_sq += (mono as f64) * (mono as f64);
            acc_frames += stride;
            if acc_frames >= chunk_frames {
                let effective_samples = (acc_frames / stride).max(1);
                chunk_rms.push((acc_sq / effective_samples as f64).sqrt() as f32);
                acc_sq = 0.0;
                acc_frames = 0;
            }
            f += stride;
        }
    }

    if acc_frames > 0 {
        let stride = if sample_rate > 140_000 {
            4
        } else if sample_rate > 64_000 {
            2
        } else {
            1
        };
        let effective_samples = (acc_frames / stride).max(1);
        chunk_rms.push((acc_sq / effective_samples as f64).sqrt() as f32);
    }

    let final_duration_ms = if total_decoded_frames > 0 {
        ((total_decoded_frames as f64 / sample_rate as f64) * 1000.0).round() as u64
    } else {
        duration_ms
    };

    let peaks = resample_rms_to_buckets(&chunk_rms, buckets);
    Ok(TrackWaveformSnapshot {
        track_id: track_id.to_string(),
        duration_ms: final_duration_ms,
        peaks,
    })
}

#[cfg(not(target_os = "android"))]
pub fn default_waveform_buckets() -> usize {
    TRACK_WAVEFORM_BUCKETS
}

#[cfg(not(target_os = "android"))]
fn resample_rms_to_buckets(chunks: &[f32], num_buckets: usize) -> Vec<u8> {
    if chunks.is_empty() || num_buckets == 0 {
        return vec![0; num_buckets];
    }

    let mut raw = vec![0.0f32; num_buckets];
    let n = chunks.len();
    for (b, slot) in raw.iter_mut().enumerate() {
        let start = (b * n) / num_buckets;
        let end = (((b + 1) * n) / num_buckets).max(start + 1).min(n);
        let mut sum_sq = 0.0f32;
        let mut local_peak = 0.0f32;
        for &v in &chunks[start..end] {
            sum_sq += v * v;
            if v > local_peak {
                local_peak = v;
            }
        }
        let rms = (sum_sq / (end - start) as f32).sqrt();
        // Blend RMS with local peak so orchestral attacks remain visible while keeping smooth arcs.
        *slot = rms * 0.72 + local_peak * 0.28;
    }

    // Track-relative normalization with a classical dB floor so quiet Adagio recordings
    // still display rich contour while preserving pp -> ff contrast within the movement.
    let track_max = raw
        .iter()
        .copied()
        .fold(0.0f32, f32::max)
        .max(0.02); // Avoid magnifying pure digital silence

    raw.into_iter()
        .map(|v| {
            let rel = (v / track_max).clamp(0.0, 1.0);
            // Gentle perceptual curve (power 0.62) preserves pianissimo detail without crushing ff.
            let shaped = if rel < 0.002 { 0.0 } else { rel.powf(0.62) };
            (shaped * 255.0).round().clamp(0.0, 255.0) as u8
        })
        .collect()
}

#[cfg(all(test, not(target_os = "android")))]
mod tests {
    use super::*;

    #[test]
    fn tap_ignores_samples_when_disabled_and_wraps_when_enabled() {
        let tap = VisualizerTap::new();
        tap.push_interleaved_f32(&[0.5, 0.5, 0.25, 0.25], 2, 44_100);
        assert_eq!(tap.write_pos(), 0);

        tap.set_enabled(true);
        tap.push_interleaved_f32(&[0.5, -0.1, 0.8, 0.4], 2, 48_000);
        assert_eq!(tap.write_pos(), 2);
        assert_eq!(tap.sample_rate(), 48_000);

        let mut out = [0.0f32; 4];
        let (count, sr, _, _) = tap.copy_recent_mono(&mut out);
        assert_eq!(count, 2);
        assert_eq!(sr, 48_000);
        assert!((out[2] - 0.2).abs() < 1e-5);
        assert!((out[3] - 0.6).abs() < 1e-5);

        tap.clear();
        assert_eq!(tap.write_pos(), 0);
    }

    #[test]
    fn analyzer_resolves_a4_and_a2_to_exact_semitone_bins() {
        let sr = 44_100u32;
        let mut analyzer = VisualizerAnalyzer::new();

        // A4 = 440 Hz -> MIDI 69 -> bin 69 - 36 = 33 (handled by treble 2048-pt FFT)
        let a4: Vec<f32> = (0..BASS_FFT_SIZE)
            .map(|i| 0.5 * (2.0 * PI * 440.0 * i as f32 / sr as f32).sin())
            .collect();
        let frame_a4 = analyzer.analyze_samples(&a4, sr);
        assert_eq!(frame_a4.bins.len(), VISUALIZER_PITCH_BINS);
        let peak_bin_a4 = frame_a4
            .bins
            .iter()
            .enumerate()
            .max_by_key(|(_, &v)| v)
            .map(|(i, _)| i)
            .unwrap();
        assert!(
            (peak_bin_a4 as isize - 33).abs() <= 1,
            "expected A4 near bin 33, got bin {peak_bin_a4}"
        );
        assert!(frame_a4.bins[peak_bin_a4] > 180);

        // A2 = 110 Hz -> MIDI 45 -> bin 45 - 36 = 9 (handled by bass 8192-pt FFT)
        let a2: Vec<f32> = (0..BASS_FFT_SIZE)
            .map(|i| 0.5 * (2.0 * PI * 110.0 * i as f32 / sr as f32).sin())
            .collect();
        let frame_a2 = analyzer.analyze_samples(&a2, sr);
        let peak_bin_a2 = frame_a2
            .bins
            .iter()
            .enumerate()
            .max_by_key(|(_, &v)| v)
            .map(|(i, _)| i)
            .unwrap();
        assert!(
            (peak_bin_a2 as isize - 9).abs() <= 1,
            "expected A2 near bin 9, got bin {peak_bin_a2}"
        );
        assert!(frame_a2.bins[peak_bin_a2] > 180);
    }

    #[test]
    fn extract_track_waveform_captures_crescendo_envelope() {
        let dir = std::env::temp_dir().join(format!(
            "aria-vis-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let wav_path = dir.join("crescendo.wav");

        // Write a 2-second 44.1 kHz mono WAV that crescendos linearly from 0.05 to 0.9
        let sr = 44_100u32;
        let num_frames = sr * 2;
        let data_size = num_frames * 2;
        let mut bytes = Vec::with_capacity((44 + data_size) as usize);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_size).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&sr.to_le_bytes());
        bytes.extend_from_slice(&(sr * 2).to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_size.to_le_bytes());
        for i in 0..num_frames {
            let progress = i as f32 / num_frames as f32;
            let amp = 0.05 + 0.85 * progress;
            let s = amp * (2.0 * PI * 440.0 * i as f32 / sr as f32).sin();
            let q = (s * 32_767.0).round() as i16;
            bytes.extend_from_slice(&q.to_le_bytes());
        }
        std::fs::write(&wav_path, bytes).unwrap();

        let cancel = AtomicBool::new(false);
        let wf = extract_track_waveform(&wav_path, "test-track", 2000, 64, &cancel).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(wf.track_id, "test-track");
        assert_eq!(wf.peaks.len(), 64);
        assert!(wf.duration_ms >= 1950 && wf.duration_ms <= 2050);
        let first_quarter: u32 = wf.peaks[..16].iter().map(|&v| v as u32).sum();
        let last_quarter: u32 = wf.peaks[48..].iter().map(|&v| v as u32).sum();
        assert!(
            last_quarter > first_quarter * 2,
            "expected crescendo waveform (first={first_quarter}, last={last_quarter})"
        );
    }
}
