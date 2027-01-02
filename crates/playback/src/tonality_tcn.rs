//! Option 1: Pure-Rust Tiny Dilated 1D-TCN + Neural Viterbi HMM decoder.
//!
//! Runs `aria_tcn_v1.bin` (~500 KB, ~128K parameters) directly in pure Rust with zero external
//! ML runtime dependencies (works identically on Windows, macOS, Linux, and Android).
//! Also provides the shared boundary-modulated neural Viterbi decoder used by both Option 1
//! (`NeuralTcn`) and Option 2 (`NeuralCqt`).

use std::sync::OnceLock;

use aria_domain::{TonalityKey, TonalityMode, TonalitySegment};

use crate::{
    tonality::{describe_key_relation, make_key, HomeKeyConfidence, ParsedMetadataPriors},
    tonality_features::{ExtractedMlFeatures, ML_FRAMES_PER_SECOND},
};

const EMBEDDED_TCN_BYTES: &[u8] = include_bytes!("../models/aria_tcn_v1.bin");

#[derive(Debug, Clone, Copy)]
pub struct NeuralViterbiConfig {
    pub close_pen: f32,
    pub distant_pen: f32,
    pub boundary_alpha: f32,
    pub home_bias: f32,
    pub min_segment_ms: u64,
    pub brief_return_merge_ms: u64,
}

#[derive(Debug, Clone)]
struct ResidualBlockWeights {
    dilation: usize,
    conv1_w: Vec<f32>, // [C, C, 3]
    conv1_b: Vec<f32>, // [C]
    gn1_w: Vec<f32>,   // [C]
    gn1_b: Vec<f32>,   // [C]
    conv2_w: Vec<f32>, // [C, C, 3]
    conv2_b: Vec<f32>, // [C]
    gn2_w: Vec<f32>,   // [C]
    gn2_b: Vec<f32>,   // [C]
}

#[derive(Debug, Clone)]
pub struct AriaChromaTcnWeights {
    pub in_dim: usize,
    pub channels: usize,
    pub groups: usize,
    pub viterbi_cfg: NeuralViterbiConfig,
    in_proj_w: Vec<f32>, // [C, in_dim]
    in_proj_b: Vec<f32>, // [C]
    blocks: Vec<ResidualBlockWeights>,
    key_head_w: Vec<f32>,      // [24, C]
    key_head_b: Vec<f32>,      // [24]
    boundary_head_w: Vec<f32>, // [1, C]
    boundary_head_b: Vec<f32>, // [1]
}

struct ByteReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> ByteReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn read_bytes(&mut self, n: usize) -> Result<&'a [u8], String> {
        if self.pos + n > self.data.len() {
            return Err("unexpected EOF while parsing ATCN binary".into());
        }
        let slice = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(slice)
    }

    fn read_u32(&mut self) -> Result<u32, String> {
        let b = self.read_bytes(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_f32(&mut self) -> Result<f32, String> {
        let b = self.read_bytes(4)?;
        Ok(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_f32_vec(&mut self, count: usize) -> Result<Vec<f32>, String> {
        let b = self.read_bytes(count * 4)?;
        let mut out = Vec::with_capacity(count);
        for &chunk in b.as_chunks::<4>().0 {
            out.push(f32::from_le_bytes(chunk));
        }
        Ok(out)
    }
}

impl AriaChromaTcnWeights {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        let mut r = ByteReader::new(bytes);
        let magic = r.read_bytes(4)?;
        if magic != b"ATCN" {
            return Err("invalid ATCN magic header".into());
        }
        let version = r.read_u32()?;
        if version != 1 {
            return Err(format!("unsupported ATCN version: {version}"));
        }
        let in_dim = r.read_u32()? as usize;
        let channels = r.read_u32()? as usize;
        let num_blocks = r.read_u32()? as usize;
        let groups = r.read_u32()? as usize;

        let mut dilations = Vec::with_capacity(num_blocks);
        for _ in 0..num_blocks {
            dilations.push(r.read_u32()? as usize);
        }

        let viterbi_cfg = NeuralViterbiConfig {
            close_pen: r.read_f32()?,
            distant_pen: r.read_f32()?,
            boundary_alpha: r.read_f32()?,
            home_bias: r.read_f32()?,
            min_segment_ms: r.read_f32()?.max(1000.0).round() as u64,
            brief_return_merge_ms: r.read_f32()?.max(1000.0).round() as u64,
        };

        let in_proj_w = r.read_f32_vec(channels * in_dim)?;
        let in_proj_b = r.read_f32_vec(channels)?;

        let mut blocks = Vec::with_capacity(num_blocks);
        for dilation in dilations {
            let conv1_w = r.read_f32_vec(channels * channels * 3)?;
            let conv1_b = r.read_f32_vec(channels)?;
            let gn1_w = r.read_f32_vec(channels)?;
            let gn1_b = r.read_f32_vec(channels)?;
            let conv2_w = r.read_f32_vec(channels * channels * 3)?;
            let conv2_b = r.read_f32_vec(channels)?;
            let gn2_w = r.read_f32_vec(channels)?;
            let gn2_b = r.read_f32_vec(channels)?;
            blocks.push(ResidualBlockWeights {
                dilation,
                conv1_w,
                conv1_b,
                gn1_w,
                gn1_b,
                conv2_w,
                conv2_b,
                gn2_w,
                gn2_b,
            });
        }

        let key_head_w = r.read_f32_vec(24 * channels)?;
        let key_head_b = r.read_f32_vec(24)?;
        let boundary_head_w = r.read_f32_vec(channels)?;
        let boundary_head_b = r.read_f32_vec(1)?;

        Ok(Self {
            in_dim,
            channels,
            groups,
            viterbi_cfg,
            in_proj_w,
            in_proj_b,
            blocks,
            key_head_w,
            key_head_b,
            boundary_head_w,
            boundary_head_b,
        })
    }

    /// Run full forward pass on `[T, 25]` input features, returning `(key_log_probs [T, 24], boundary_probs [T])`.
    pub fn forward(&self, input_t_by_25: &[[f32; 25]]) -> (Vec<[f32; 24]>, Vec<f32>) {
        let t_len = input_t_by_25.len();
        if t_len == 0 {
            return (Vec::new(), Vec::new());
        }
        let c = self.channels;

        // 1. in_proj: [T, 25] -> channel-first [C, T]
        let mut x = vec![0.0f32; c * t_len];
        for oc in 0..c {
            let b = self.in_proj_b[oc];
            let w_row = &self.in_proj_w[oc * self.in_dim..(oc + 1) * self.in_dim];
            let out_row = &mut x[oc * t_len..(oc + 1) * t_len];
            for (t, frame) in input_t_by_25.iter().enumerate() {
                let mut acc = b;
                for i in 0..self.in_dim {
                    acc += w_row[i] * frame[i];
                }
                out_row[t] = acc;
            }
        }

        // Reusable scratch buffers for residual blocks
        let mut h1 = vec![0.0f32; c * t_len];
        let mut h2 = vec![0.0f32; c * t_len];

        for blk in &self.blocks {
            conv1d_k3_dilated(&x, &blk.conv1_w, &blk.conv1_b, c, t_len, blk.dilation, &mut h1);
            group_norm_gelu_in_place(&mut h1, &blk.gn1_w, &blk.gn1_b, c, t_len, self.groups);

            conv1d_k3_dilated(&h1, &blk.conv2_w, &blk.conv2_b, c, t_len, blk.dilation, &mut h2);
            group_norm_gelu_in_place(&mut h2, &blk.gn2_w, &blk.gn2_b, c, t_len, self.groups);

            for i in 0..(c * t_len) {
                x[i] += h2[i];
            }
        }

        // 2. Output heads: key_head [24, C] + log_softmax, boundary_head [1, C] + sigmoid
        let mut key_log_probs = vec![[0.0f32; 24]; t_len];
        let mut boundary_probs = vec![0.0f32; t_len];

        for t in 0..t_len {
            let mut logits = [0.0f32; 24];
            let mut max_v = f32::NEG_INFINITY;
            for (k, slot) in logits.iter_mut().enumerate() {
                let w_row = &self.key_head_w[k * c..(k + 1) * c];
                let mut acc = self.key_head_b[k];
                for ic in 0..c {
                    acc += w_row[ic] * x[ic * t_len + t];
                }
                *slot = acc;
                if acc > max_v {
                    max_v = acc;
                }
            }
            let mut sum_exp = 0.0f32;
            for &v in &logits {
                sum_exp += (v - max_v).exp();
            }
            let lse = max_v + sum_exp.ln();
            for k in 0..24 {
                key_log_probs[t][k] = logits[k] - lse;
            }

            let mut b_acc = self.boundary_head_b[0];
            for ic in 0..c {
                b_acc += self.boundary_head_w[ic] * x[ic * t_len + t];
            }
            boundary_probs[t] = 1.0 / (1.0 + (-b_acc).exp());
        }

        (key_log_probs, boundary_probs)
    }
}

/// Contiguous SIMD-friendly dilated 1D convolution (`kernel = 3`, `padding = dilation`).
fn conv1d_k3_dilated(
    input: &[f32],
    weight: &[f32],
    bias: &[f32],
    c: usize,
    t_len: usize,
    d: usize,
    output: &mut [f32],
) {
    for oc in 0..c {
        let out_row = &mut output[oc * t_len..(oc + 1) * t_len];
        out_row.fill(bias[oc]);

        let w_oc = &weight[oc * c * 3..(oc + 1) * c * 3];
        for ic in 0..c {
            let in_row = &input[ic * t_len..(ic + 1) * t_len];
            let w0 = w_oc[ic * 3];
            let w1 = w_oc[ic * 3 + 1];
            let w2 = w_oc[ic * 3 + 2];

            // Tap 1 (center): out[t] += w1 * in[t]
            for t in 0..t_len {
                out_row[t] += w1 * in_row[t];
            }
            if d < t_len {
                // Tap 0 (left): out[t] += w0 * in[t - d] for t in d..t_len
                let out_right = &mut out_row[d..t_len];
                let in_left = &in_row[0..t_len - d];
                for i in 0..out_right.len() {
                    out_right[i] += w0 * in_left[i];
                }
                // Tap 2 (right): out[t] += w2 * in[t + d] for t in 0..t_len - d
                let out_left = &mut out_row[0..t_len - d];
                let in_right = &in_row[d..t_len];
                for i in 0..out_left.len() {
                    out_left[i] += w2 * in_right[i];
                }
            }
        }
    }
}

/// PyTorch-exact `GroupNorm(groups, c, eps=1e-5)` followed by exact `GELU` in-place.
fn group_norm_gelu_in_place(
    buf: &mut [f32],
    weight: &[f32],
    bias: &[f32],
    c: usize,
    t_len: usize,
    groups: usize,
) {
    let cg = c / groups;
    let group_elems = (cg * t_len) as f64;
    for g in 0..groups {
        let c0 = g * cg;
        let c1 = c0 + cg;
        let slice = &mut buf[c0 * t_len..c1 * t_len];

        let mut sum = 0.0f64;
        for &v in slice.iter() {
            sum += v as f64;
        }
        let mean = sum / group_elems;

        let mut var_sum = 0.0f64;
        for &v in slice.iter() {
            let diff = v as f64 - mean;
            var_sum += diff * diff;
        }
        let inv_std = 1.0 / ((var_sum / group_elems) + 1e-5).sqrt();

        for local_c in 0..cg {
            let ch = c0 + local_c;
            let gamma = weight[ch] as f64;
            let beta = bias[ch] as f64;
            let row = &mut slice[local_c * t_len..(local_c + 1) * t_len];
            for v in row.iter_mut() {
                let norm = ((*v as f64 - mean) * inv_std) * gamma + beta;
                *v = gelu_exact(norm) as f32;
            }
        }
    }
}

/// Exact Gaussian Error Linear Unit `0.5 * x * (1 + erf(x / sqrt(2)))` matching PyTorch `F.gelu`.
#[inline]
fn gelu_exact(x: f64) -> f64 {
    0.5 * x * (1.0 + erf_approx(x * std::f64::consts::FRAC_1_SQRT_2))
}

/// Abramowitz & Stegun 7.1.26 rational approximation for `erf(x)` (max error < 1.5e-7).
#[inline]
fn erf_approx(x: f64) -> f64 {
    let sign = if x < 0.0 { -1.0 } else { 1.0 };
    let ax = x.abs();
    let t = 1.0 / (1.0 + 0.3275911 * ax);
    let poly = t
        * (0.254829592
            + t * (-0.284496736 + t * (1.421413741 + t * (-1.453152027 + t * 1.061405429))));
    sign * (1.0 - poly * (-ax * ax).exp())
}

static GLOBAL_TCN: OnceLock<Result<AriaChromaTcnWeights, String>> = OnceLock::new();

pub fn get_embedded_tcn() -> Result<&'static AriaChromaTcnWeights, String> {
    GLOBAL_TCN
        .get_or_init(|| AriaChromaTcnWeights::from_bytes(EMBEDDED_TCN_BYTES))
        .as_ref()
        .map_err(Clone::clone)
}

/// Build `[T, 25]` Option 1 input matrix (`bass_12 + upper_12 + normalized log-rms`) from extracted features.
pub fn build_tcn_input(features: &ExtractedMlFeatures) -> Vec<[f32; 25]> {
    let n = features.rms.len();
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let mut row = [0.0f32; 25];
        row[0..12].copy_from_slice(&features.bass_chroma[i]);
        row[12..24].copy_from_slice(&features.upper_chroma[i]);
        row[24] = ((1.0 + features.rms[i] * 50.0).ln() / 4.0).clamp(0.0, 1.5);
        out.push(row);
    }
    out
}

/// Run Option 1 pure-Rust Tiny TCN inference + boundary-modulated Viterbi decoding.
pub fn infer_tcn_segments(
    features: &ExtractedMlFeatures,
    home_key: &TonalityKey,
    home_conf: Option<HomeKeyConfidence>,
) -> Result<Vec<TonalitySegment>, String> {
    let model = get_embedded_tcn()?;
    let input = build_tcn_input(features);
    let (key_log_probs, boundary_probs) = model.forward(&input);
    Ok(decode_neural_viterbi_segments(
        &key_log_probs,
        &boundary_probs,
        home_key,
        home_conf,
        &model.viterbi_cfg,
        features.duration_ms,
    ))
}

fn state_to_key(state: usize) -> TonalityKey {
    if state < 12 {
        make_key(state as u8, TonalityMode::Major)
    } else {
        make_key((state - 12) as u8, TonalityMode::Minor)
    }
}

fn key_to_state(key: &TonalityKey) -> usize {
    match key.mode {
        TonalityMode::Major => (key.pitch_class % 12) as usize,
        TonalityMode::Minor => 12 + (key.pitch_class % 12) as usize,
    }
}

fn signed_fifths(a: u8, b: u8) -> i8 {
    let mut d = ((b as i16 - a as i16).rem_euclid(12)) as i8;
    if d > 6 {
        d -= 12;
    }
    d
}

/// Resolve the movement's home key directly from the neural model's per-frame key probabilities
/// and unconstrained Viterbi bookends (opening + closing keys), combined with metadata priors.
///
/// This prevents a movement whose true tonic frames the piece (`C -> G (long) -> C -> G -> C`)
/// from being mislabeled with the dominant as home key when raw global chroma favors the dominant.
pub fn resolve_neural_home_key(
    key_log_probs: &[[f32; 24]],
    boundary_probs: &[f32],
    frame_energies: &[f32],
    priors: &ParsedMetadataPriors,
    cfg: &NeuralViterbiConfig,
    total_ms: u64,
) -> (TonalityKey, Option<String>, Option<HomeKeyConfidence>) {
    if let (Some(manual_key), Some(HomeKeyConfidence::Manual)) =
        (&priors.home_key, priors.home_key_confidence)
    {
        return (
            manual_key.clone(),
            Some("Manual".into()),
            Some(HomeKeyConfidence::Manual),
        );
    }

    let n = key_log_probs.len();
    if n == 0 {
        return (
            priors
                .home_key
                .clone()
                .unwrap_or_else(|| make_key(0, TonalityMode::Major)),
            priors.home_key_source.clone(),
            priors.home_key_confidence,
        );
    }

    // 1. Collect indices of non-silent frames (fallback to all frames if track is very quiet)
    let active_indices: Vec<usize> = (0..n)
        .filter(|&i| frame_energies.get(i).copied().unwrap_or(1.0) > 0.002)
        .collect();
    let active: Vec<usize> = if active_indices.len() >= 8 {
        active_indices
    } else {
        (0..n).collect()
    };

    let m = active.len();
    let edge_len = (m / 10).clamp(8, 40).min(m); // ~10% of track, 2–10 s at 4 Hz

    let avg_probs = |indices: &[usize]| -> [f32; 24] {
        let mut acc = [0.0f32; 24];
        if indices.is_empty() {
            return acc;
        }
        for &t in indices {
            for s in 0..24 {
                acc[s] += key_log_probs[t][s].exp();
            }
        }
        let inv = 1.0 / indices.len() as f32;
        for v in &mut acc {
            *v *= inv;
        }
        acc
    };

    let global_prob = avg_probs(&active);
    let opening_prob = avg_probs(&active[..edge_len]);
    let closing_prob = avg_probs(&active[m - edge_len..]);

    // 2. Unconstrained neural Viterbi decode to inspect opening & closing key segments
    let neutral_home = make_key(0, TonalityMode::Major);
    let neutral_cfg = NeuralViterbiConfig {
        home_bias: 0.0,
        ..*cfg
    };
    let prelim_segs = decode_neural_viterbi_segments_inner(
        key_log_probs,
        boundary_probs,
        &neutral_home,
        None,
        &neutral_cfg,
        total_ms,
        false,
    );
    let first_seg_state = prelim_segs
        .first()
        .and_then(|s| s.key.as_ref())
        .map(key_to_state);
    let last_seg_state = prelim_segs
        .last()
        .and_then(|s| s.key.as_ref())
        .map(key_to_state);

    // 3. Score each candidate tonic from neural opening + closing + global evidence + bookend framing
    let mut scores = [0.0f32; 24];
    for s in 0..24 {
        let mut sc = 0.35 * global_prob[s] + 0.30 * opening_prob[s] + 0.35 * closing_prob[s];
        if first_seg_state == Some(s) && last_seg_state == Some(s) {
            sc += 0.28;
        } else if last_seg_state == Some(s) {
            sc += 0.10;
        } else if first_seg_state == Some(s) {
            sc += 0.05;
        }
        scores[s] = sc;
    }

    let (neural_best_state, neural_best_score) = scores
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1))
        .map(|(idx, &sc)| (idx, sc))
        .unwrap_or((0, 0.0));

    match (&priors.home_key, priors.home_key_confidence) {
        (Some(meta_key), Some(HomeKeyConfidence::MovementOrTag)) => {
            let meta_state = key_to_state(meta_key);
            let meta_score = scores[meta_state];
            if neural_best_state != meta_state
                && neural_best_score - meta_score >= 0.45
                && meta_score < 0.20
            {
                (
                    state_to_key(neural_best_state),
                    Some("Neural (movement)".into()),
                    Some(HomeKeyConfidence::MovementOrTag),
                )
            } else {
                (
                    meta_key.clone(),
                    priors.home_key_source.clone(),
                    Some(HomeKeyConfidence::MovementOrTag),
                )
            }
        }

        (Some(work_key), Some(HomeKeyConfidence::WorkLevel)) => {
            let work_state = key_to_state(work_key);
            let work_framed = first_seg_state == Some(work_state)
                || last_seg_state == Some(work_state)
                || opening_prob[work_state] >= 0.25
                || closing_prob[work_state] >= 0.25;
            let work_bonus = if work_framed { 0.18 } else { 0.03 };

            let mut best_state = 0usize;
            let mut best_score = f32::NEG_INFINITY;
            for (s, &base) in scores.iter().enumerate() {
                let mut sc = base;
                if s == work_state {
                    sc += work_bonus;
                } else {
                    let ks = state_to_key(s);
                    let fifths = signed_fifths(work_key.circle_index, ks.circle_index).abs();
                    if fifths <= 2 || ks.pitch_class == work_key.pitch_class {
                        sc += 0.025;
                    }
                }
                if sc > best_score {
                    best_score = sc;
                    best_state = s;
                }
            }

            let resolved = state_to_key(best_state);
            let source = if best_state == work_state {
                Some("Neural + Work metadata".into())
            } else {
                let (roman, _rel, _cat) = describe_key_relation(work_key, &resolved);
                Some(format!("Neural · {} of {}", roman, work_key.short_label))
            };
            (resolved, source, Some(HomeKeyConfidence::MovementOrTag))
        }

        _ => (
            state_to_key(neural_best_state),
            Some("Neural estimate".into()),
            Some(HomeKeyConfidence::WorkLevel),
        ),
    }
}

/// Shared neural-emission Viterbi HMM decoder used by both Option 1 (`NeuralTcn`) and Option 2 (`NeuralCqt`).
///
/// Matches `ml/tonality/metrics.py::viterbi_decode_neural` so offline GPU validation scores match
/// live runtime decoding inside Aria.
pub fn decode_neural_viterbi_segments(
    key_log_probs: &[[f32; 24]],
    boundary_probs: &[f32],
    home_key: &TonalityKey,
    home_conf: Option<HomeKeyConfidence>,
    cfg: &NeuralViterbiConfig,
    total_ms: u64,
) -> Vec<TonalitySegment> {
    decode_neural_viterbi_segments_inner(
        key_log_probs,
        boundary_probs,
        home_key,
        home_conf,
        cfg,
        total_ms,
        true,
    )
}

fn decode_neural_viterbi_segments_inner(
    key_log_probs: &[[f32; 24]],
    boundary_probs: &[f32],
    home_key: &TonalityKey,
    home_conf: Option<HomeKeyConfidence>,
    cfg: &NeuralViterbiConfig,
    total_ms: u64,
    use_home_return_discount: bool,
) -> Vec<TonalitySegment> {
    let n = key_log_probs.len();
    if n == 0 {
        return Vec::new();
    }

    let home_state = key_to_state(home_key);
    let home_bias = match home_conf {
        Some(HomeKeyConfidence::Manual) => cfg.home_bias.max(0.25),
        _ => cfg.home_bias,
    };

    // Build 24x24 music-theoretic transition penalty matrix with 20% home-return discount
    let home_mult = if use_home_return_discount { 0.80f32 } else { 1.0f32 };
    let mut trans = [[0.0f32; 24]; 24];
    for (p, row) in trans.iter_mut().enumerate() {
        let kp = state_to_key(p);
        for (s, cell) in row.iter_mut().enumerate() {
            if p == s {
                *cell = 0.0;
            } else {
                let ks = state_to_key(s);
                let fifths = signed_fifths(kp.circle_index, ks.circle_index).abs();
                let is_par = kp.pitch_class == ks.pitch_class;
                let mut pen = if fifths <= 1 || is_par {
                    cfg.close_pen
                } else {
                    cfg.distant_pen
                };
                if s == home_state {
                    pen *= home_mult;
                }
                *cell = -pen;
            }
        }
    }

    let mut emissions = key_log_probs.to_vec();
    if home_bias > 0.0 {
        for row in &mut emissions {
            row[home_state] += home_bias;
        }
    }

    let mut dp = vec![[f32::NEG_INFINITY; 24]; n];
    let mut back = vec![[0usize; 24]; n];

    dp[0] = emissions[0];
    if home_bias > 0.0 {
        dp[0][home_state] += home_bias * 1.5;
    }

    for t in 1..n {
        let b_prob = boundary_probs.get(t).copied().unwrap_or(0.0).clamp(0.0, 1.0);
        let scale = (1.0 - cfg.boundary_alpha * b_prob).clamp(0.15, 1.0);
        for s in 0..24 {
            let mut best_prev = 0usize;
            let mut best_val = f32::NEG_INFINITY;
            for p in 0..24 {
                let val = dp[t - 1][p] + scale * trans[p][s];
                if val > best_val {
                    best_val = val;
                    best_prev = p;
                }
            }
            dp[t][s] = best_val + emissions[t][s];
            back[t][s] = best_prev;
        }
    }

    let mut path = vec![0usize; n];
    let mut best_last = 0usize;
    let mut best_last_val = f32::NEG_INFINITY;
    for (s, &score) in dp[n - 1].iter().enumerate() {
        let bonus = if s == home_state { home_bias } else { 0.0 };
        if score + bonus > best_last_val {
            best_last_val = score + bonus;
            best_last = s;
        }
    }
    path[n - 1] = best_last;
    for t in (1..n).rev() {
        path[t - 1] = back[t][path[t]];
    }

    // Group contiguous runs
    let frame_ms = 1000u64 / ML_FRAMES_PER_SECOND as u64;
    let mut raw_runs: Vec<(usize, usize, usize)> = Vec::new();
    let mut run_start = 0usize;
    for t in 1..=n {
        if t == n || path[t] != path[run_start] {
            raw_runs.push((run_start, t, path[run_start]));
            run_start = t;
        }
    }

    // 1. Merge micro-blips shorter than min_segment_ms
    let min_frames = (cfg.min_segment_ms / frame_ms).max(1) as usize;
    let mut merged: Vec<(usize, usize, usize)> = Vec::new();
    for run in raw_runs {
        if (run.1 - run.0) < min_frames {
            if let Some(prev) = merged.last_mut() {
                prev.1 = run.1;
                continue;
            }
        }
        if let Some(prev) = merged.last_mut() {
            if prev.2 == run.2 {
                prev.1 = run.1;
                continue;
            }
        }
        merged.push(run);
    }
    if merged.len() >= 2 && (merged[0].1 - merged[0].0) < min_frames {
        let lead = merged[0].0;
        merged.remove(0);
        merged[0].0 = lead;
    }

    // 2. Absorb brief A -> B -> A oscillations if B doesn't strongly beat A
    let brief_frames = (cfg.brief_return_merge_ms / frame_ms).max(min_frames as u64) as usize;
    loop {
        let mut collapsed = false;
        let mut i = 1usize;
        while i + 1 < merged.len() {
            let (b_start, b_end, b_st) = merged[i];
            let b_len = b_end - b_start;
            if merged[i - 1].2 == merged[i + 1].2 && b_len < brief_frames {
                let host_st = merged[i - 1].2;
                let avg_gain = emissions[b_start..b_end]
                    .iter()
                    .map(|e| (e[b_st] - e[host_st]).max(0.0))
                    .sum::<f32>()
                    / b_len as f32;
                if avg_gain < 0.75 {
                    let right_end = merged[i + 1].1;
                    merged[i - 1].1 = right_end;
                    merged.drain(i..=i + 1);
                    collapsed = true;
                    continue;
                }
            }
            i += 1;
        }
        if !collapsed {
            break;
        }
    }

    let merged_len = merged.len();
    merged
        .into_iter()
        .enumerate()
        .map(|(idx, (start_f, end_f, st))| {
            let start_ms = (start_f as u64) * frame_ms;
            let end_ms = if idx + 1 == merged_len {
                total_ms.max((end_f as u64) * frame_ms)
            } else {
                ((end_f as u64) * frame_ms).min(total_ms.max((end_f as u64) * frame_ms))
            };
            let avg_prob = key_log_probs[start_f..end_f]
                .iter()
                .map(|lp| lp[st].exp())
                .sum::<f32>()
                / (end_f - start_f).max(1) as f32;
            let confidence = avg_prob.clamp(0.20, 0.99);
            let local_key = state_to_key(st);
            let (roman_numeral, relation_label, category) =
                describe_key_relation(home_key, &local_key);
            TonalitySegment {
                start_ms,
                end_ms,
                key: Some(local_key),
                roman_numeral,
                relation_label,
                category,
                confidence,
                measure: None,
                section: None,
                chord: None,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(serde::Deserialize)]
    struct GoldenTcn {
        input: Vec<[f32; 25]>,
        expected_key_log_probs: Vec<[f32; 24]>,
        expected_boundary_probs: Vec<f32>,
    }

    #[test]
    fn embedded_tcn_matches_pytorch_golden_vector() {
        let model = get_embedded_tcn().expect("load embedded ATCN v1 weights");
        assert_eq!(model.in_dim, 25);
        assert_eq!(model.channels, 64);

        let golden_raw = include_str!("../models/aria_tcn_v1_golden.json");
        let golden: GoldenTcn = serde_json::from_str(golden_raw).expect("parse golden json");
        let (k_lp, b_p) = model.forward(&golden.input);

        assert_eq!(k_lp.len(), golden.expected_key_log_probs.len());
        assert_eq!(b_p.len(), golden.expected_boundary_probs.len());

        let mut max_key_diff = 0.0f32;
        for (a, b) in k_lp.iter().zip(golden.expected_key_log_probs.iter()) {
            for i in 0..24 {
                max_key_diff = max_key_diff.max((a[i] - b[i]).abs());
            }
        }
        let mut max_bnd_diff = 0.0f32;
        for (a, b) in b_p.iter().zip(golden.expected_boundary_probs.iter()) {
            max_bnd_diff = max_bnd_diff.max((a - b).abs());
        }

        assert!(
            max_key_diff < 1e-4,
            "TCN key_log_probs diverged from PyTorch: max_diff={max_key_diff}"
        );
        assert!(
            max_bnd_diff < 1e-4,
            "TCN boundary_probs diverged from PyTorch: max_diff={max_bnd_diff}"
        );
    }

    #[test]
    fn neural_home_key_prefers_bookend_tonic_over_longer_dominant_section() {
        // Simulate Haydn Piano Trio in C Finale: C (15s) -> G (55s) -> C (15s) -> G (40s) -> C (15s)
        // Even though G major has more total frames (95s vs 45s), C major both opens and closes
        // the movement (bookend tonic), so home key must resolve to C major (I-V-I-V-I).
        let make_lp = |winner: usize| -> [f32; 24] {
            let mut lp = [-4.5f32; 24];
            lp[winner] = -0.15;
            lp
        };
        let mut key_lps = Vec::new();
        for (frames, st) in [(60, 0usize), (220, 7), (60, 0), (160, 7), (60, 0)] {
            for _ in 0..frames {
                key_lps.push(make_lp(st));
            }
        }
        let bnd = vec![0.05f32; key_lps.len()];
        let energies = vec![0.1f32; key_lps.len()];
        let cfg = NeuralViterbiConfig {
            close_pen: 12.0,
            distant_pen: 21.6,
            boundary_alpha: 0.6,
            home_bias: 0.0,
            min_segment_ms: 5_000,
            brief_return_merge_ms: 16_000,
        };

        // Even with ZERO metadata priors, bookend C major must beat G major
        let priors_none = ParsedMetadataPriors {
            home_key: None,
            home_key_source: None,
            home_key_confidence: None,
            era: crate::tonality::EraProfile::BaroqueClassical,
            allow_baroque_pitch: false,
            manual_baroque_pitch_semitones: None,
            allow_vocal_transposition: false,
        };
        let (home_none, _, _) = resolve_neural_home_key(
            &key_lps,
            &bnd,
            &energies,
            &priors_none,
            &cfg,
            (key_lps.len() as u64) * 250,
        );
        assert_eq!(home_none.label, "C major");

        // And with WorkLevel "in C" metadata, it also resolves cleanly to C major
        let priors_work = ParsedMetadataPriors {
            home_key: Some(make_key(0, TonalityMode::Major)),
            home_key_source: Some("Work metadata".into()),
            home_key_confidence: Some(HomeKeyConfidence::WorkLevel),
            era: crate::tonality::EraProfile::BaroqueClassical,
            allow_baroque_pitch: false,
            manual_baroque_pitch_semitones: None,
            allow_vocal_transposition: false,
        };
        let (home_work, src_work, _) = resolve_neural_home_key(
            &key_lps,
            &bnd,
            &energies,
            &priors_work,
            &cfg,
            (key_lps.len() as u64) * 250,
        );
        assert_eq!(home_work.label, "C major");
        assert_eq!(src_work.as_deref(), Some("Neural + Work metadata"));
    }
}
