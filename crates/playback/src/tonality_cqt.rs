//! Option 2: ONNX 6-Octave Log-CQT Sequence Model (`aria_cqt_v1.onnx`) via pure-Rust `tract-onnx`.
//!
//! Lazily compiles the embedded ~2.6 MB ONNX model once on the background worker thread on first
//! use (zero startup or memory cost when using Simple or Neural TCN modes) and feeds its
//! `(key_log_probs, boundary_probs)` into the shared neural Viterbi decoder.

use std::{io::Cursor, sync::OnceLock};

use aria_domain::{TonalityKey, TonalitySegment};
use tract_onnx::prelude::*;

use crate::{
    tonality::HomeKeyConfidence,
    tonality_features::{ExtractedMlFeatures, CQT_SEMITONE_BINS},
    tonality_tcn::{decode_neural_viterbi_segments, NeuralViterbiConfig},
};

const EMBEDDED_CQT_ONNX: &[u8] = include_bytes!("../models/aria_cqt_v1.onnx");

/// Calibrated validation Viterbi config from `aria_cqt_v1.meta.json`.
pub const CQT_VITERBI_CONFIG: NeuralViterbiConfig = NeuralViterbiConfig {
    close_pen: 8.0,
    distant_pen: 14.4,
    boundary_alpha: 0.60,
    home_bias: 0.0,
    min_segment_ms: 5_000,
    brief_return_merge_ms: 16_000,
};

type RunnableCqtModel = SimplePlan<TypedFact, Box<dyn TypedOp>, Graph<TypedFact, Box<dyn TypedOp>>>;

static GLOBAL_CQT_MODEL: OnceLock<Result<RunnableCqtModel, String>> = OnceLock::new();

fn load_cqt_model() -> Result<RunnableCqtModel, String> {
    let mut cursor = Cursor::new(EMBEDDED_CQT_ONNX);
    let mut model = tract_onnx::onnx()
        .model_for_read(&mut cursor)
        .map_err(|e| format!("failed to parse aria_cqt_v1.onnx: {e}"))?;

    let time_sym = model.symbols.sym("time");
    model
        .set_input_fact(
            0,
            InferenceFact::dt_shape(
                f32::datum_type(),
                tvec!(
                    TDim::from(1usize),
                    TDim::from(time_sym),
                    TDim::from(CQT_SEMITONE_BINS)
                ),
            ),
        )
        .map_err(|e| format!("failed to set ONNX input fact: {e}"))?;

    model
        .into_optimized()
        .map_err(|e| format!("failed to optimize aria_cqt_v1.onnx: {e}"))?
        .into_runnable()
        .map_err(|e| format!("failed to build runnable ONNX plan: {e}"))
}

fn get_cqt_model() -> Result<&'static RunnableCqtModel, String> {
    GLOBAL_CQT_MODEL
        .get_or_init(load_cqt_model)
        .as_ref()
        .map_err(Clone::clone)
}

/// Run forward pass on `[T, 72]` log-CQT input frames, returning `(key_log_probs [T, 24], boundary_probs [T])`.
pub fn forward_cqt_onnx(
    cqt_frames: &[[f32; CQT_SEMITONE_BINS]],
) -> Result<(Vec<[f32; 24]>, Vec<f32>), String> {
    let t_len = cqt_frames.len();
    if t_len == 0 {
        return Ok((Vec::new(), Vec::new()));
    }
    let model = get_cqt_model()?;

    let mut flat = Vec::with_capacity(t_len * CQT_SEMITONE_BINS);
    for frame in cqt_frames {
        flat.extend_from_slice(frame);
    }
    let input_tensor = tract_ndarray::Array3::from_shape_vec((1, t_len, CQT_SEMITONE_BINS), flat)
        .map_err(|e| format!("invalid CQT tensor shape: {e}"))?
        .into_tensor();

    let outputs = model
        .run(tvec!(input_tensor.into()))
        .map_err(|e| format!("ONNX CQT inference failed: {e}"))?;

    let key_slice = outputs[0]
        .as_slice::<f32>()
        .map_err(|e| format!("unexpected key_log_probs dtype: {e}"))?;
    let bnd_slice = outputs[1]
        .as_slice::<f32>()
        .map_err(|e| format!("unexpected boundary_probs dtype: {e}"))?;

    if key_slice.len() != t_len * 24 || bnd_slice.len() != t_len {
        return Err(format!(
            "unexpected ONNX output sizes: key={}, bnd={}, expected T={t_len}",
            key_slice.len(),
            bnd_slice.len()
        ));
    }

    let mut key_log_probs = Vec::with_capacity(t_len);
    for &chunk in key_slice.as_chunks::<24>().0 {
        key_log_probs.push(chunk);
    }
    let boundary_probs = bnd_slice.to_vec();
    Ok((key_log_probs, boundary_probs))
}

/// Run Option 2 ONNX CQT sequence model inference + boundary-modulated Viterbi decoding.
pub fn infer_cqt_segments(
    features: &ExtractedMlFeatures,
    home_key: &TonalityKey,
    home_conf: Option<HomeKeyConfidence>,
) -> Result<Vec<TonalitySegment>, String> {
    let (key_log_probs, boundary_probs) = forward_cqt_onnx(&features.cqt_72)?;
    Ok(decode_neural_viterbi_segments(
        &key_log_probs,
        &boundary_probs,
        home_key,
        home_conf,
        &CQT_VITERBI_CONFIG,
        features.duration_ms,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(serde::Deserialize)]
    struct GoldenCqt {
        input: Vec<Vec<f32>>,
        expected_key_log_probs: Vec<[f32; 24]>,
        expected_boundary_probs: Vec<f32>,
    }

    #[test]
    fn embedded_cqt_onnx_matches_pytorch_golden_vector() {
        let golden_raw = include_str!("../models/aria_cqt_v1_golden.json");
        let golden: GoldenCqt = serde_json::from_str(golden_raw).expect("parse cqt golden json");

        let frames: Vec<[f32; CQT_SEMITONE_BINS]> = golden
            .input
            .iter()
            .map(|row| {
                let mut arr = [0.0f32; CQT_SEMITONE_BINS];
                arr.copy_from_slice(row);
                arr
            })
            .collect();

        let (k_lp, b_p) = forward_cqt_onnx(&frames).expect("tract-onnx CQT forward pass");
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
            "CQT ONNX key_log_probs diverged from PyTorch: max_diff={max_key_diff}"
        );
        assert!(
            max_bnd_diff < 1e-4,
            "CQT ONNX boundary_probs diverged from PyTorch: max_diff={max_bnd_diff}"
        );
    }
}
