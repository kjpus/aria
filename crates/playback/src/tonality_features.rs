//! Shared ML feature extraction for Option 1 (Pure-Rust Tiny TCN) and Option 2 (ONNX CQT).
//!
//! Uses an 8192-point Hann FFT at 4 Hz hop (5.38 Hz bin resolution at 44.1 kHz) so bass
//! fundamentals down to C2 (65.41 Hz) are cleanly resolved, producing:
//! - Split **bass chroma** (`[T, 12]`, C2..C4) and **upper chroma** (`[T, 12]`, C4..A7)
//!   plus RMS energy (Option 1 input `[T, 25]`).
//! - Tuning-corrected **72-bin log-CQT** (`[T, 72]`, 6 octaves C2..B7 at 12 bins/octave,
//!   Option 2 input `[T, 72]`).
//!
//! Extracting these features in Rust guarantees exact bit-for-bit parity between offline
//! GPU training datasets and live inference inside Aria.

use std::{
    f32::consts::PI,
    fs::File,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

use realfft::RealFftPlanner;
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

use crate::tonality::CachedTonalityFeatures;

pub const ML_FRAMES_PER_SECOND: usize = 4;
pub const CQT_SEMITONE_BINS: usize = 72; // C2 (MIDI 36) .. B7 (MIDI 107)
pub const CQT_SUB_BINS: usize = 3;
pub const CQT_FINE_BINS: usize = CQT_SEMITONE_BINS * CQT_SUB_BINS;
pub const CHROMA_FINE_BINS: usize = 36;

const SIMPLE_FFT_SIZE: usize = 4096;
const ML_FFT_SIZE: usize = 8192;
const MIN_FREQ_HZ: f32 = 65.41; // C2 (MIDI 36)
const MAX_CHROMA_FREQ_HZ: f32 = 3520.0; // A7
const MAX_CQT_FREQ_HZ: f32 = 3951.07; // B7 (MIDI 107)
const BASS_CUTOFF_HZ: f32 = 261.63; // C4 (MIDI 60)
const CQT_MIDI_MIN: f32 = 36.0; // C2

#[derive(Debug, Clone)]
pub struct RawMlFeatures {
    pub bass_fine: Vec<[f32; CHROMA_FINE_BINS]>,
    pub upper_fine: Vec<[f32; CHROMA_FINE_BINS]>,
    pub cqt_fine: Vec<[f32; CQT_FINE_BINS]>,
    pub frame_energies: Vec<f32>,
    pub fine_cents: f32,
    pub duration_ms: u64,
}

#[derive(Debug, Clone)]
pub struct ExtractedMlFeatures {
    pub bass_chroma: Vec<[f32; 12]>,
    pub upper_chroma: Vec<[f32; 12]>,
    pub rms: Vec<f32>,
    pub cqt_72: Vec<[f32; CQT_SEMITONE_BINS]>,
    pub fine_cents: f32,
    pub semitone_correction: i8,
    pub duration_ms: u64,
}

impl RawMlFeatures {
    /// Fold fine sub-semitone bins into tuning- and pitch-corrected 12-bin split chroma and
    /// 72-bin log-CQT frames, L2-normalized per frame for recording-level invariance.
    pub fn fold_and_normalize(&self, semitone_correction: i8) -> ExtractedMlFeatures {
        let n = self.frame_energies.len();
        let mut bass_chroma = Vec::with_capacity(n);
        let mut upper_chroma = Vec::with_capacity(n);
        let mut cqt_72 = Vec::with_capacity(n);

        for i in 0..n {
            let is_silent = self.frame_energies[i] < 0.0015;
            if is_silent {
                bass_chroma.push([0.0f32; 12]);
                upper_chroma.push([0.0f32; 12]);
                cqt_72.push([0.0f32; CQT_SEMITONE_BINS]);
                continue;
            }

            let mut bass = fold_chroma_36(&self.bass_fine[i], self.fine_cents);
            let mut upper = fold_chroma_36(&self.upper_fine[i], self.fine_cents);
            if semitone_correction != 0 {
                rotate_12_in_place(&mut bass, semitone_correction);
                rotate_12_in_place(&mut upper, semitone_correction);
            }
            bass_chroma.push(bass);
            upper_chroma.push(upper);

            let cqt = fold_cqt_216(&self.cqt_fine[i], self.fine_cents, semitone_correction);
            cqt_72.push(cqt);
        }

        ExtractedMlFeatures {
            bass_chroma,
            upper_chroma,
            rms: self.frame_energies.clone(),
            cqt_72,
            fine_cents: self.fine_cents,
            semitone_correction,
            duration_ms: self.duration_ms,
        }
    }
}

fn normalize_slice_l2(v: &mut [f32]) {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 1e-6 {
        for x in v.iter_mut() {
            *x /= norm;
        }
    }
}

fn fold_chroma_36(fine: &[f32; CHROMA_FINE_BINS], fine_cents: f32) -> [f32; 12] {
    let shift_bins = (fine_cents / 100.0) * (CQT_SUB_BINS as f32);
    let mut out = [0.0f32; 12];
    for (idx, &val) in fine.iter().enumerate() {
        let adjusted = (idx as f32 - shift_bins).rem_euclid(CHROMA_FINE_BINS as f32);
        let pc = ((adjusted / CQT_SUB_BINS as f32).round() as usize) % 12;
        out[pc] += val;
    }
    normalize_slice_l2(&mut out);
    out
}

fn rotate_12_in_place(chroma: &mut [f32; 12], semitones_up: i8) {
    let shift = semitones_up.rem_euclid(12) as usize;
    if shift == 0 {
        return;
    }
    let copy = *chroma;
    for i in 0..12 {
        chroma[(i + shift) % 12] = copy[i];
    }
}

fn fold_cqt_216(
    fine: &[f32; CQT_FINE_BINS],
    fine_cents: f32,
    semitone_correction: i8,
) -> [f32; CQT_SEMITONE_BINS] {
    let shift_sub = (fine_cents / 100.0) * (CQT_SUB_BINS as f32);
    let mut out = [0.0f32; CQT_SEMITONE_BINS];
    for (idx, &val) in fine.iter().enumerate() {
        let adjusted_semi = ((idx as f32 - shift_sub) / CQT_SUB_BINS as f32).round() as i32
            + semitone_correction as i32;
        if (0..CQT_SEMITONE_BINS as i32).contains(&adjusted_semi) {
            out[adjusted_semi as usize] += val;
        }
    }
    normalize_slice_l2(&mut out);
    out
}

fn compute_decimation(sample_rate: u32) -> u32 {
    if sample_rate > 140_000 {
        4
    } else if sample_rate > 64_000 {
        2
    } else {
        1
    }
}

struct DualFrameExtractor {
    // 4096-pt FFT matching Simple tonality.rs exactly
    fft_simple: std::sync::Arc<dyn realfft::RealToComplex<f32>>,
    win_simple: Vec<f32>,
    in_simple: Vec<f32>,
    spec_simple: Vec<realfft::num_complex::Complex<f32>>,
    scratch_simple: Vec<realfft::num_complex::Complex<f32>>,
    simple_bin_map: Vec<(usize, usize, f32, usize, f32)>,

    // 8192-pt FFT for high-resolution bass/treble chroma + 72-bin log-CQT
    fft_ml: std::sync::Arc<dyn realfft::RealToComplex<f32>>,
    win_ml: Vec<f32>,
    in_ml: Vec<f32>,
    spec_ml: Vec<realfft::num_complex::Complex<f32>>,
    scratch_ml: Vec<realfft::num_complex::Complex<f32>>,
    ml_bass_map: Vec<(usize, usize, f32, usize, f32)>,
    ml_upper_map: Vec<(usize, usize, f32, usize, f32)>,
    ml_cqt_map: Vec<(usize, usize, f32, usize, f32)>,

    sample_rate: u32,
}

impl DualFrameExtractor {
    fn new(sample_rate: u32) -> Self {
        let mut planner = RealFftPlanner::<f32>::new();

        // Simple 4096-pt planner
        let fft_simple = planner.plan_fft_forward(SIMPLE_FFT_SIZE);
        let in_simple = fft_simple.make_input_vec();
        let spec_simple = fft_simple.make_output_vec();
        let scratch_simple = fft_simple.make_scratch_vec();
        let win_simple: Vec<f32> = (0..SIMPLE_FFT_SIZE)
            .map(|i| 0.5 * (1.0 - (2.0 * PI * i as f32 / (SIMPLE_FFT_SIZE - 1) as f32).cos()))
            .collect();

        let mut simple_bin_map = Vec::new();
        for bin in 1..(SIMPLE_FFT_SIZE / 2) {
            let freq = (bin as f32) * (sample_rate as f32) / (SIMPLE_FFT_SIZE as f32);
            if !(MIN_FREQ_HZ..=MAX_CHROMA_FREQ_HZ).contains(&freq) {
                continue;
            }
            let midi = 69.0 + 12.0 * (freq / 440.0).log2();
            let fine_pos = (midi * CQT_SUB_BINS as f32).rem_euclid(CHROMA_FINE_BINS as f32);
            let idx0 = (fine_pos.floor() as usize) % CHROMA_FINE_BINS;
            let idx1 = (idx0 + 1) % CHROMA_FINE_BINS;
            let frac = fine_pos - fine_pos.floor();
            let bass_boost = if freq <= BASS_CUTOFF_HZ { 1.65 } else { 1.0 };
            let high_taper = if freq > 1800.0 {
                (1.0 - ((freq - 1800.0) / (MAX_CHROMA_FREQ_HZ - 1800.0)) * 0.55).max(0.45)
            } else {
                1.0
            };
            let w = bass_boost * high_taper;
            simple_bin_map.push((bin, idx0, w * (1.0 - frac), idx1, w * frac));
        }

        // ML 8192-pt planner
        let fft_ml = planner.plan_fft_forward(ML_FFT_SIZE);
        let in_ml = fft_ml.make_input_vec();
        let spec_ml = fft_ml.make_output_vec();
        let scratch_ml = fft_ml.make_scratch_vec();
        let win_ml: Vec<f32> = (0..ML_FFT_SIZE)
            .map(|i| 0.5 * (1.0 - (2.0 * PI * i as f32 / (ML_FFT_SIZE - 1) as f32).cos()))
            .collect();

        let mut ml_bass_map = Vec::new();
        let mut ml_upper_map = Vec::new();
        let mut ml_cqt_map = Vec::new();
        let mut cqt_bin_weights = [0.0f32; CQT_FINE_BINS];

        for bin in 1..(ML_FFT_SIZE / 2) {
            let freq = (bin as f32) * (sample_rate as f32) / (ML_FFT_SIZE as f32);
            if !(MIN_FREQ_HZ..=MAX_CQT_FREQ_HZ).contains(&freq) {
                continue;
            }
            let midi = 69.0 + 12.0 * (freq / 440.0).log2();

            // 1. Split bass / upper chroma (36 fine bins each)
            if freq <= MAX_CHROMA_FREQ_HZ {
                let fine_pos = (midi * CQT_SUB_BINS as f32).rem_euclid(CHROMA_FINE_BINS as f32);
                let idx0 = (fine_pos.floor() as usize) % CHROMA_FINE_BINS;
                let idx1 = (idx0 + 1) % CHROMA_FINE_BINS;
                let frac = fine_pos - fine_pos.floor();
                if freq <= BASS_CUTOFF_HZ {
                    ml_bass_map.push((bin, idx0, 1.0 - frac, idx1, frac));
                } else {
                    let high_taper = if freq > 1800.0 {
                        (1.0 - ((freq - 1800.0) / (MAX_CHROMA_FREQ_HZ - 1800.0)) * 0.55).max(0.45)
                    } else {
                        1.0
                    };
                    ml_upper_map.push((bin, idx0, high_taper * (1.0 - frac), idx1, high_taper * frac));
                }
            }

            // 2. 6-octave log-CQT (MIDI 36..108 -> 216 fine bins)
            let rel_midi = midi - CQT_MIDI_MIN;
            if rel_midi >= 0.0 && rel_midi < CQT_SEMITONE_BINS as f32 {
                let cqt_pos = rel_midi * CQT_SUB_BINS as f32;
                let idx0 = (cqt_pos.floor() as usize).min(CQT_FINE_BINS - 1);
                let idx1 = (idx0 + 1).min(CQT_FINE_BINS - 1);
                let frac = cqt_pos - cqt_pos.floor();
                let w0 = 1.0 - frac;
                let w1 = frac;
                cqt_bin_weights[idx0] += w0;
                cqt_bin_weights[idx1] += w1;
                ml_cqt_map.push((bin, idx0, w0, idx1, w1));
            }
        }

        // Normalize CQT mapping weights per fine bin so high octaves (more FFT bins per semitone)
        // don't overpower low octaves!
        for &mut (_, idx0, ref mut w0, idx1, ref mut w1) in &mut ml_cqt_map {
            if cqt_bin_weights[idx0] > 1.0 {
                *w0 /= cqt_bin_weights[idx0];
            }
            if cqt_bin_weights[idx1] > 1.0 {
                *w1 /= cqt_bin_weights[idx1];
            }
        }

        Self {
            fft_simple,
            win_simple,
            in_simple,
            spec_simple,
            scratch_simple,
            simple_bin_map,
            fft_ml,
            win_ml,
            in_ml,
            spec_ml,
            scratch_ml,
            ml_bass_map,
            ml_upper_map,
            ml_cqt_map,
            sample_rate,
        }
    }

    #[allow(clippy::type_complexity)]
    fn process_frame(
        &mut self,
        samples_8192: &[f32],
    ) -> (
        [f32; CHROMA_FINE_BINS],
        [f32; CHROMA_FINE_BINS],
        [f32; CHROMA_FINE_BINS],
        [f32; CQT_FINE_BINS],
        f32,
        f64,
        f64,
    ) {
        // 1. Simple 4096-pt frame (first 4096 samples, matching tonality.rs frame alignment)
        let s4 = &samples_8192[..SIMPLE_FFT_SIZE];
        let mut energy = 0.0f32;
        for i in 0..SIMPLE_FFT_SIZE {
            let s = s4[i];
            energy += s * s;
            self.in_simple[i] = s * self.win_simple[i];
        }
        let rms = (energy / SIMPLE_FFT_SIZE as f32).sqrt();

        let mut simple_fine = [0.0f32; CHROMA_FINE_BINS];
        let mut t_cos = 0.0f64;
        let mut t_sin = 0.0f64;

        if self
            .fft_simple
            .process_with_scratch(
                &mut self.in_simple,
                &mut self.spec_simple,
                &mut self.scratch_simple,
            )
            .is_ok()
        {
            for &(bin, idx0, w0, idx1, w1) in &self.simple_bin_map {
                let c = self.spec_simple[bin];
                let mag = (1.0 + (c.re * c.re + c.im * c.im).sqrt()).ln();
                simple_fine[idx0] += mag * w0;
                simple_fine[idx1] += mag * w1;
            }

            let min_peak_bin =
                ((110.0 * SIMPLE_FFT_SIZE as f32) / self.sample_rate as f32).ceil() as usize;
            let max_peak_bin =
                (((1760.0 * SIMPLE_FFT_SIZE as f32) / self.sample_rate as f32).floor() as usize)
                    .min(self.spec_simple.len().saturating_sub(2));
            if rms > 0.002 && max_peak_bin > min_peak_bin + 1 {
                for b in (min_peak_bin.max(1))..max_peak_bin {
                    let m_prev = self.spec_simple[b - 1].norm_sqr();
                    let m_curr = self.spec_simple[b].norm_sqr();
                    let m_next = self.spec_simple[b + 1].norm_sqr();
                    if m_curr > m_prev && m_curr > m_next && m_curr > 1e-4 {
                        let denom = m_prev - 2.0 * m_curr + m_next;
                        let delta = if denom.abs() > 1e-12 {
                            0.5 * (m_prev - m_next) / denom
                        } else {
                            0.0
                        }
                        .clamp(-0.5, 0.5);
                        let freq = ((b as f64) + delta as f64) * (self.sample_rate as f64)
                            / (SIMPLE_FFT_SIZE as f64);
                        let midi = 69.0 + 12.0 * (freq / 440.0).log2();
                        let frac_semitone = midi - midi.round();
                        let angle = frac_semitone * 2.0 * std::f64::consts::PI;
                        let weight = (m_curr as f64).sqrt();
                        t_cos += weight * angle.cos();
                        t_sin += weight * angle.sin();
                    }
                }
            }
        }

        // 2. ML 8192-pt frame (high-resolution bass/treble chroma + 72-bin log-CQT)
        for i in 0..ML_FFT_SIZE {
            self.in_ml[i] = samples_8192[i] * self.win_ml[i];
        }
        let mut bass_fine = [0.0f32; CHROMA_FINE_BINS];
        let mut upper_fine = [0.0f32; CHROMA_FINE_BINS];
        let mut cqt_fine = [0.0f32; CQT_FINE_BINS];

        if self
            .fft_ml
            .process_with_scratch(&mut self.in_ml, &mut self.spec_ml, &mut self.scratch_ml)
            .is_ok()
        {
            for &(bin, idx0, w0, idx1, w1) in &self.ml_bass_map {
                let c = self.spec_ml[bin];
                let mag = (1.0 + (c.re * c.re + c.im * c.im).sqrt()).ln();
                bass_fine[idx0] += mag * w0;
                bass_fine[idx1] += mag * w1;
            }
            for &(bin, idx0, w0, idx1, w1) in &self.ml_upper_map {
                let c = self.spec_ml[bin];
                let mag = (1.0 + (c.re * c.re + c.im * c.im).sqrt()).ln();
                upper_fine[idx0] += mag * w0;
                upper_fine[idx1] += mag * w1;
            }
            for &(bin, idx0, w0, idx1, w1) in &self.ml_cqt_map {
                let c = self.spec_ml[bin];
                let mag = (1.0 + (c.re * c.re + c.im * c.im).sqrt()).ln();
                cqt_fine[idx0] += mag * w0;
                cqt_fine[idx1] += mag * w1;
            }
        }

        (simple_fine, bass_fine, upper_fine, cqt_fine, rms, t_cos, t_sin)
    }
}

/// Decode an audio file once, returning both `CachedTonalityFeatures` (for Simple + DTW score
/// alignment) and `RawMlFeatures` (for Option 1 split chroma + Option 2 72-bin log-CQT).
pub fn decode_audio_with_ml_features(
    path: &Path,
    duration_ms_hint: u64,
    cancel: &AtomicBool,
) -> Result<(CachedTonalityFeatures, RawMlFeatures), String> {
    let file = File::open(path).map_err(|e| format!("open failed: {e}"))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut format_hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        if !ext.is_empty() {
            format_hint.with_extension(ext);
        }
    }

    let probed = get_probe()
        .format(
            &format_hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|e| format!("probe failed: {e}"))?;

    let mut format_reader = probed.format;
    let track = format_reader
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        .ok_or_else(|| "no audio stream".to_string())?;

    let track_id_num = track.id;
    let source_sr = track.codec_params.sample_rate.unwrap_or(44_100).max(8_000);
    let decimation = compute_decimation(source_sr);
    let eff_sr = source_sr / decimation;
    let hop_samples = (eff_sr as usize / ML_FRAMES_PER_SECOND).max(512);

    let probed_duration_ms = track
        .codec_params
        .n_frames
        .map(|frames| ((frames as f64 / source_sr as f64) * 1000.0).round() as u64)
        .unwrap_or(0);
    let total_duration_ms = if duration_ms_hint > 0 {
        duration_ms_hint
    } else {
        probed_duration_ms
    };

    let mut decoder = get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .map_err(|e| format!("decoder init failed: {e}"))?;

    let mut extractor = DualFrameExtractor::new(eff_sr);
    let mut sample_buf: Option<SampleBuffer<f32>> = None;
    let mut dec_acc = 0.0f32;
    let mut dec_count = 0usize;
    let mut mono_ring: Vec<f32> = Vec::with_capacity(ML_FFT_SIZE * 2);

    let mut fine_frames: Vec<[f32; CHROMA_FINE_BINS]> = Vec::new();
    let mut bass_fine: Vec<[f32; CHROMA_FINE_BINS]> = Vec::new();
    let mut upper_fine: Vec<[f32; CHROMA_FINE_BINS]> = Vec::new();
    let mut cqt_fine: Vec<[f32; CQT_FINE_BINS]> = Vec::new();
    let mut frame_energies: Vec<f32> = Vec::new();
    let mut tuning_cos_sum = 0.0f64;
    let mut tuning_sin_sum = 0.0f64;

    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        let packet = match format_reader.next_packet() {
            Ok(pkt) => pkt,
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(SymphoniaError::ResetRequired) => {
                decoder.reset();
                continue;
            }
            Err(_) => break,
        };
        if packet.track_id() != track_id_num {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(SymphoniaError::DecodeError(_)) => continue,
            Err(_) => break,
        };
        let spec = *decoded.spec();
        let channels = spec.channels.count().max(1);
        let frames = decoded.frames();
        if frames == 0 {
            continue;
        }
        let needed = frames * channels;
        let buf = sample_buf
            .get_or_insert_with(|| SampleBuffer::<f32>::new(decoded.capacity() as u64, spec));
        if buf.len() < needed {
            *buf = SampleBuffer::<f32>::new(decoded.capacity() as u64, spec);
        }
        buf.copy_interleaved_ref(decoded);
        let interleaved = &buf.samples()[..needed];

        for frame_slice in interleaved.chunks_exact(channels) {
            let mut mono = 0.0f32;
            for &s in frame_slice {
                mono += s;
            }
            mono /= channels as f32;

            dec_acc += mono;
            dec_count += 1;
            if dec_count == decimation as usize {
                mono_ring.push(dec_acc / decimation as f32);
                dec_acc = 0.0;
                dec_count = 0;
            }
        }

        let step_needed = hop_samples.max(ML_FFT_SIZE);
        while mono_ring.len() >= step_needed {
            let (s_fine, b_fine, u_fine, c_fine, energy, t_cos, t_sin) =
                extractor.process_frame(&mono_ring[..ML_FFT_SIZE]);
            fine_frames.push(s_fine);
            bass_fine.push(b_fine);
            upper_fine.push(u_fine);
            cqt_fine.push(c_fine);
            frame_energies.push(energy);
            tuning_cos_sum += t_cos;
            tuning_sin_sum += t_sin;
            mono_ring.drain(..hop_samples);
        }
    }

    let analyzed_ms = ((fine_frames.len() as u64) * 1000) / (ML_FRAMES_PER_SECOND as u64);
    let final_duration_ms = total_duration_ms.max(analyzed_ms);
    let fine_cents = if tuning_cos_sum.hypot(tuning_sin_sum) > 1e-6 {
        let angle = tuning_sin_sum.atan2(tuning_cos_sum);
        ((angle / (2.0 * std::f64::consts::PI)) * 100.0) as f32
    } else {
        0.0
    };

    let cached = CachedTonalityFeatures {
        fine_frames,
        frame_energies: frame_energies.clone(),
        tuning_cos_sum,
        tuning_sin_sum,
        duration_ms: final_duration_ms,
        raw_ml: None,
    };
    let raw_ml = RawMlFeatures {
        bass_fine,
        upper_fine,
        cqt_fine,
        frame_energies,
        fine_cents,
        duration_ms: final_duration_ms,
    };
    Ok((cached, raw_ml))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fold_cqt_shifts_by_semitone_correction_cleanly() {
        let mut fine = [0.0f32; CQT_FINE_BINS];
        // Energy at MIDI 60 (C4 = bin 24 * 3 = 72)
        fine[24 * CQT_SUB_BINS] = 1.0;
        let unshifted = fold_cqt_216(&fine, 0.0, 0);
        assert!(unshifted[24] > 0.99);

        let up1 = fold_cqt_216(&fine, 0.0, 1);
        assert!(up1[25] > 0.99);
        assert!(up1[24] < 1e-6);
    }
}
