//! Offline Tonality Auto-Tagger Benchmark & Tuning Harness
//!
//! Compares Aria's Simple (Tier 1+2 DSP/Viterbi) tonality analyzer against human-annotated
//! Detailed (Tier 3 When-in-Rome / RomanText) score-aligned references on real tracks from
//! the user's Aria library, then performs parameter sweeps and cross-validation.
//!
//! Usage:
//!   cargo run --release -p aria-app-core --example tonality_tune -- [OPTIONS]
//!
//! Options:
//!   --db <PATH>               Path to aria.sqlite3 (default: Aria local app data)
//!   --max-tracks <N>          Max reference tracks to evaluate (default: 36)
//!   --min-align <FLOAT>       Minimum DTW alignment score for ground truth (default: 0.62)
//!   --sweep                   Run parameter sweep + cross-validation
//!   --verbose                 Print per-track timeline diffs
//!   --export-dataset <DIR>    Export Option 1 (split chroma) + Option 2 (72-bin CQT) GPU training dataset
//!   --max-per-piece <N>       Max recordings per unique When-in-Rome movement when exporting (default: 2)

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    time::Instant,
};

use aria_app_core::{
    build_metadata_hint_from_track,
    score_source::{
        load_or_fetch_when_in_rome_analysis_default, load_or_fetch_when_in_rome_index_default,
        match_when_in_rome_path,
    },
};
use aria_domain::{
    ScannedTrack, TonalityAnalysisMode, TonalityEffectiveTier, TonalityKey, TonalityMetadataHint,
    TonalityMode, TonalitySegment,
};
use aria_playback::{
    score_align::{parse_romantext, roman_chord_root_pc},
    tonality::{
        align_cached_features_to_score, analyze_cached_features_with_params, decode_audio_features,
        parse_metadata_priors, reanalyze_cached_features, CachedTonalityFeatures, EraProfile,
        TonalityTuningParams,
    },
    tonality_features::{decode_audio_with_ml_features, CQT_SEMITONE_BINS, ML_FRAMES_PER_SECOND},
};
use aria_storage::AppDatabase;
use serde::Serialize;

const EVAL_STEP_MS: u64 = 250;
const BOUNDARY_TOLERANCE_MS: u64 = 4_000;

struct CliArgs {
    db_path: Option<PathBuf>,
    max_tracks: usize,
    min_align: f32,
    run_sweep: bool,
    compare_models: bool,
    verbose: bool,
    export_dataset: Option<PathBuf>,
    max_per_piece: usize,
}

fn parse_args() -> CliArgs {
    let mut args = std::env::args().skip(1);
    let mut out = CliArgs {
        db_path: None,
        max_tracks: 36,
        min_align: 0.62,
        run_sweep: false,
        compare_models: false,
        verbose: false,
        export_dataset: None,
        max_per_piece: 2,
    };
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--db" => {
                if let Some(p) = args.next() {
                    out.db_path = Some(PathBuf::from(p));
                }
            }
            "--max-tracks" => {
                if let Some(v) = args.next().and_then(|s| s.parse().ok()) {
                    out.max_tracks = v;
                }
            }
            "--min-align" => {
                if let Some(v) = args.next().and_then(|s| s.parse().ok()) {
                    out.min_align = v;
                }
            }
            "--sweep" => out.run_sweep = true,
            "--compare-models" => out.compare_models = true,
            "--verbose" => out.verbose = true,
            "--export-dataset" => {
                if let Some(p) = args.next() {
                    out.export_dataset = Some(PathBuf::from(p));
                }
            }
            "--max-per-piece" => {
                if let Some(v) = args.next().and_then(|s| s.parse().ok()) {
                    out.max_per_piece = v;
                }
            }
            _ => {}
        }
    }
    out
}

struct ReferencePiece {
    label: String,
    corpus_path: String,
    era: EraProfile,
    duration_ms: u64,
    alignment_score: f32,
    hint: TonalityMetadataHint,
    features: CachedTonalityFeatures,
    human_segments: Vec<TonalitySegment>,
    human_home: TonalityKey,
}

#[derive(Debug, Clone, Default)]
struct PieceEval {
    exact_acc: f64,
    weighted_acc: f64,
    human_segs: usize,
    auto_segs: usize,
    boundary_prec: f64,
    boundary_rec: f64,
    boundary_f1: f64,
    false_pos_bounds: usize,
    missed_bounds: usize,
    home_key_match: bool,
    err_fifth_frac: f64,
    err_relative_frac: f64,
    err_parallel_frac: f64,
    err_other_frac: f64,
    err_ambiguous_frac: f64,
}

#[derive(Debug, Clone, Default)]
struct AggregateEval {
    count: usize,
    exact_acc: f64,
    weighted_acc: f64,
    total_human_segs: usize,
    total_auto_segs: usize,
    mean_seg_ratio_err: f64,
    boundary_prec: f64,
    boundary_rec: f64,
    boundary_f1: f64,
    total_fp_bounds: usize,
    total_missed_bounds: usize,
    home_key_acc: f64,
    err_fifth_frac: f64,
    err_relative_frac: f64,
    err_parallel_frac: f64,
    err_other_frac: f64,
    err_ambiguous_frac: f64,
    objective: f64,
}

fn signed_fifths(a: u8, b: u8) -> i8 {
    let mut d = ((b as i16 - a as i16).rem_euclid(12)) as i8;
    if d > 6 {
        d -= 12;
    }
    d
}

fn key_similarity(human: &TonalityKey, auto: Option<&TonalityKey>) -> (f64, u8) {
    // category codes: 0=exact, 1=fifth, 2=relative, 3=parallel, 4=other, 5=ambiguous
    let Some(a) = auto else {
        return (0.0, 5);
    };
    if human.pitch_class == a.pitch_class && human.mode == a.mode {
        return (1.0, 0);
    }
    let fifths = signed_fifths(human.circle_index, a.circle_index).abs();
    if fifths == 1 && human.mode == a.mode {
        return (0.5, 1);
    }
    if fifths == 0 && human.mode != a.mode {
        return (0.3, 2);
    }
    if human.pitch_class == a.pitch_class && human.mode != a.mode {
        return (0.2, 3);
    }
    (0.0, 4)
}

fn key_at_time(segments: &[TonalitySegment], ms: u64) -> Option<&TonalityKey> {
    if segments.is_empty() {
        return None;
    }
    for seg in segments {
        if ms >= seg.start_ms && ms < seg.end_ms {
            return seg.key.as_ref();
        }
    }
    segments.last().and_then(|s| s.key.as_ref())
}

fn interior_boundaries(segments: &[TonalitySegment]) -> Vec<u64> {
    if segments.len() <= 1 {
        return Vec::new();
    }
    segments[1..].iter().map(|s| s.start_ms).collect()
}

fn match_boundaries(human: &[u64], auto: &[u64], tol_ms: u64) -> (f64, f64, f64, usize, usize) {
    if human.is_empty() && auto.is_empty() {
        return (1.0, 1.0, 1.0, 0, 0);
    }
    if human.is_empty() {
        return (0.0, 1.0, 0.0, auto.len(), 0);
    }
    if auto.is_empty() {
        return (1.0, 0.0, 0.0, 0, human.len());
    }

    // Greedy closest-pair matching within tolerance
    let mut pairs: Vec<(u64, usize, usize)> = Vec::new();
    for (hi, &h) in human.iter().enumerate() {
        for (ai, &a) in auto.iter().enumerate() {
            let d = h.abs_diff(a);
            if d <= tol_ms {
                pairs.push((d, hi, ai));
            }
        }
    }
    pairs.sort_by_key(|p| p.0);
    let mut used_h = vec![false; human.len()];
    let mut used_a = vec![false; auto.len()];
    let mut tp = 0usize;
    for (_, hi, ai) in pairs {
        if !used_h[hi] && !used_a[ai] {
            used_h[hi] = true;
            used_a[ai] = true;
            tp += 1;
        }
    }

    let prec = tp as f64 / auto.len() as f64;
    let rec = tp as f64 / human.len() as f64;
    let f1 = if prec + rec > 0.0 {
        2.0 * prec * rec / (prec + rec)
    } else {
        0.0
    };
    (prec, rec, f1, auto.len() - tp, human.len() - tp)
}

fn evaluate_snapshot(piece: &ReferencePiece, snap: &aria_domain::TonalitySnapshot) -> PieceEval {
    let total_ms = piece.duration_ms.max(EVAL_STEP_MS);
    let n_steps = (total_ms / EVAL_STEP_MS).max(1) as usize;
    let mut exact_sum = 0.0f64;
    let mut weighted_sum = 0.0f64;
    let mut counts = [0usize; 6];
    let mut valid = 0usize;

    for i in 0..n_steps {
        let t_ms = (i as u64) * EVAL_STEP_MS + EVAL_STEP_MS / 2;
        let Some(h_key) = key_at_time(&piece.human_segments, t_ms) else {
            continue;
        };
        let a_key = key_at_time(&snap.segments, t_ms);
        let (w, cat) = key_similarity(h_key, a_key);
        if cat == 0 {
            exact_sum += 1.0;
        }
        weighted_sum += w;
        counts[cat as usize] += 1;
        valid += 1;
    }

    let denom = valid.max(1) as f64;
    let h_bounds = interior_boundaries(&piece.human_segments);
    let a_bounds = interior_boundaries(&snap.segments);
    let (prec, rec, f1, fp, missed) = match_boundaries(&h_bounds, &a_bounds, BOUNDARY_TOLERANCE_MS);

    PieceEval {
        exact_acc: exact_sum / denom,
        weighted_acc: weighted_sum / denom,
        human_segs: piece.human_segments.len(),
        auto_segs: snap.segments.len(),
        boundary_prec: prec,
        boundary_rec: rec,
        boundary_f1: f1,
        false_pos_bounds: fp,
        missed_bounds: missed,
        home_key_match: snap.home_key.as_ref() == Some(&piece.human_home),
        err_fifth_frac: counts[1] as f64 / denom,
        err_relative_frac: counts[2] as f64 / denom,
        err_parallel_frac: counts[3] as f64 / denom,
        err_other_frac: counts[4] as f64 / denom,
        err_ambiguous_frac: counts[5] as f64 / denom,
    }
}

fn aggregate_from_piece_evals(evals: &[PieceEval]) -> AggregateEval {
    let mut agg = AggregateEval {
        count: evals.len(),
        ..Default::default()
    };
    if evals.is_empty() {
        return agg;
    }
    for e in evals {
        agg.exact_acc += e.exact_acc;
        agg.weighted_acc += e.weighted_acc;
        agg.total_human_segs += e.human_segs;
        agg.total_auto_segs += e.auto_segs;
        let ratio = (e.auto_segs.max(1) as f64) / (e.human_segs.max(1) as f64);
        agg.mean_seg_ratio_err += ratio.ln().abs();
        agg.boundary_prec += e.boundary_prec;
        agg.boundary_rec += e.boundary_rec;
        agg.boundary_f1 += e.boundary_f1;
        agg.total_fp_bounds += e.false_pos_bounds;
        agg.total_missed_bounds += e.missed_bounds;
        if e.home_key_match {
            agg.home_key_acc += 1.0;
        }
        agg.err_fifth_frac += e.err_fifth_frac;
        agg.err_relative_frac += e.err_relative_frac;
        agg.err_parallel_frac += e.err_parallel_frac;
        agg.err_other_frac += e.err_other_frac;
        agg.err_ambiguous_frac += e.err_ambiguous_frac;
    }

    let n = evals.len() as f64;
    agg.exact_acc /= n;
    agg.weighted_acc /= n;
    agg.mean_seg_ratio_err /= n;
    agg.boundary_prec /= n;
    agg.boundary_rec /= n;
    agg.boundary_f1 /= n;
    agg.home_key_acc /= n;
    agg.err_fifth_frac /= n;
    agg.err_relative_frac /= n;
    agg.err_parallel_frac /= n;
    agg.err_other_frac /= n;
    agg.err_ambiguous_frac /= n;

    let beta2 = 0.8 * 0.8;
    let bf_beta = if agg.boundary_prec + agg.boundary_rec > 0.0 {
        (1.0 + beta2) * agg.boundary_prec * agg.boundary_rec
            / (beta2 * agg.boundary_prec + agg.boundary_rec)
    } else {
        0.0
    };
    let global_ratio_err = ((agg.total_auto_segs.max(1) as f64)
        / (agg.total_human_segs.max(1) as f64))
        .ln()
        .abs();
    agg.objective = 0.45 * agg.weighted_acc
        + 0.15 * agg.exact_acc
        + 0.35 * bf_beta
        - 0.10 * agg.mean_seg_ratio_err
        - 0.05 * global_ratio_err;
    agg
}

fn load_split_map_by_corpus_path() -> HashMap<String, String> {
    let manifest_p = Path::new("ml/tonality/dataset/manifest.json");
    let splits_p = Path::new("ml/tonality/dataset/splits.json");
    let (Ok(m_raw), Ok(s_raw)) = (fs::read_to_string(manifest_p), fs::read_to_string(splits_p)) else {
        return HashMap::new();
    };
    let (Ok(m_val), Ok(s_val)) = (
        serde_json::from_str::<serde_json::Value>(&m_raw),
        serde_json::from_str::<serde_json::Value>(&s_raw),
    ) else {
        return HashMap::new();
    };
    let mut id_to_split: HashMap<String, String> = HashMap::new();
    for split_name in ["train", "val", "test"] {
        if let Some(arr) = s_val.get(split_name).and_then(|v| v.as_array()) {
            for item in arr {
                if let Some(id) = item.as_str() {
                    id_to_split.insert(id.to_string(), split_name.to_string());
                }
            }
        }
    }
    let mut out = HashMap::new();
    if let Some(tracks) = m_val.get("tracks").and_then(|v| v.as_array()) {
        for tr in tracks {
            if let (Some(id), Some(cp)) = (
                tr.get("id").and_then(|v| v.as_str()),
                tr.get("corpus_path").and_then(|v| v.as_str()),
            ) {
                if let Some(sp) = id_to_split.get(id) {
                    out.insert(cp.to_string(), sp.clone());
                }
            }
        }
    }
    out
}

fn evaluate_piece(piece: &ReferencePiece, params: &TonalityTuningParams) -> (PieceEval, Vec<TonalitySegment>) {
    let snap = analyze_cached_features_with_params(
        &piece.label,
        TonalityAnalysisMode::Simple,
        TonalityEffectiveTier::Simple,
        None,
        &piece.hint,
        &piece.features,
        params,
    );

    let total_ms = piece.duration_ms.max(EVAL_STEP_MS);
    let n_steps = (total_ms / EVAL_STEP_MS).max(1) as usize;
    let mut exact_sum = 0.0f64;
    let mut weighted_sum = 0.0f64;
    let mut counts = [0usize; 6];
    let mut valid = 0usize;

    for i in 0..n_steps {
        let t_ms = (i as u64) * EVAL_STEP_MS + EVAL_STEP_MS / 2;
        let Some(h_key) = key_at_time(&piece.human_segments, t_ms) else {
            continue;
        };
        let a_key = key_at_time(&snap.segments, t_ms);
        let (w, cat) = key_similarity(h_key, a_key);
        if cat == 0 {
            exact_sum += 1.0;
        }
        weighted_sum += w;
        counts[cat as usize] += 1;
        valid += 1;
    }

    let denom = valid.max(1) as f64;
    let h_bounds = interior_boundaries(&piece.human_segments);
    let a_bounds = interior_boundaries(&snap.segments);
    let (prec, rec, f1, fp, missed) = match_boundaries(&h_bounds, &a_bounds, BOUNDARY_TOLERANCE_MS);

    let eval = PieceEval {
        exact_acc: exact_sum / denom,
        weighted_acc: weighted_sum / denom,
        human_segs: piece.human_segments.len(),
        auto_segs: snap.segments.len(),
        boundary_prec: prec,
        boundary_rec: rec,
        boundary_f1: f1,
        false_pos_bounds: fp,
        missed_bounds: missed,
        home_key_match: snap.home_key.as_ref() == Some(&piece.human_home),
        err_fifth_frac: counts[1] as f64 / denom,
        err_relative_frac: counts[2] as f64 / denom,
        err_parallel_frac: counts[3] as f64 / denom,
        err_other_frac: counts[4] as f64 / denom,
        err_ambiguous_frac: counts[5] as f64 / denom,
    };
    (eval, snap.segments)
}

fn aggregate(pieces: &[&ReferencePiece], params: &TonalityTuningParams) -> (AggregateEval, Vec<PieceEval>) {
    let mut agg = AggregateEval {
        count: pieces.len(),
        ..Default::default()
    };
    if pieces.is_empty() {
        return (agg, Vec::new());
    }
    let mut evals = Vec::with_capacity(pieces.len());
    for piece in pieces {
        let (e, _) = evaluate_piece(piece, params);
        agg.exact_acc += e.exact_acc;
        agg.weighted_acc += e.weighted_acc;
        agg.total_human_segs += e.human_segs;
        agg.total_auto_segs += e.auto_segs;
        let ratio = (e.auto_segs.max(1) as f64) / (e.human_segs.max(1) as f64);
        agg.mean_seg_ratio_err += ratio.ln().abs();
        agg.boundary_prec += e.boundary_prec;
        agg.boundary_rec += e.boundary_rec;
        agg.boundary_f1 += e.boundary_f1;
        agg.total_fp_bounds += e.false_pos_bounds;
        agg.total_missed_bounds += e.missed_bounds;
        if e.home_key_match {
            agg.home_key_acc += 1.0;
        }
        agg.err_fifth_frac += e.err_fifth_frac;
        agg.err_relative_frac += e.err_relative_frac;
        agg.err_parallel_frac += e.err_parallel_frac;
        agg.err_other_frac += e.err_other_frac;
        agg.err_ambiguous_frac += e.err_ambiguous_frac;
        evals.push(e);
    }

    let n = pieces.len() as f64;
    agg.exact_acc /= n;
    agg.weighted_acc /= n;
    agg.mean_seg_ratio_err /= n;
    agg.boundary_prec /= n;
    agg.boundary_rec /= n;
    agg.boundary_f1 /= n;
    agg.home_key_acc /= n;
    agg.err_fifth_frac /= n;
    agg.err_relative_frac /= n;
    agg.err_parallel_frac /= n;
    agg.err_other_frac /= n;
    agg.err_ambiguous_frac /= n;

    // Composite objective balancing key accuracy, boundary precision/recall, and over-segmentation control:
    // Weight precision slightly above recall via F0.8 (beta=0.8) so noisy extra key changes are penalized
    // without collapsing real modulations (which still drop weighted_acc and recall).
    let beta2 = 0.8 * 0.8;
    let bf_beta = if agg.boundary_prec + agg.boundary_rec > 0.0 {
        (1.0 + beta2) * agg.boundary_prec * agg.boundary_rec
            / (beta2 * agg.boundary_prec + agg.boundary_rec)
    } else {
        0.0
    };
    let global_ratio_err = ((agg.total_auto_segs.max(1) as f64)
        / (agg.total_human_segs.max(1) as f64))
        .ln()
        .abs();
    agg.objective = 0.45 * agg.weighted_acc
        + 0.15 * agg.exact_acc
        + 0.35 * bf_beta
        - 0.10 * agg.mean_seg_ratio_err
        - 0.05 * global_ratio_err;

    (agg, evals)
}

fn format_mmss(ms: u64) -> String {
    let secs = ms / 1000;
    format!("{}:{:02}", secs / 60, secs % 60)
}

fn format_timeline(segments: &[TonalitySegment]) -> String {
    segments
        .iter()
        .map(|s| {
            let k = s
                .key
                .as_ref()
                .map(|k| k.short_label.as_str())
                .unwrap_or("Ambig");
            format!("{}-{} {}", format_mmss(s.start_ms), format_mmss(s.end_ms), k)
        })
        .collect::<Vec<_>>()
        .join(" | ")
}

fn short_corpus_label(corpus_path: &str) -> String {
    let parts: Vec<&str> = corpus_path.split('/').collect();
    if parts.len() >= 5 {
        let comp = parts[2].split(',').next().unwrap_or(parts[2]).replace('_', " ");
        let work = parts[3].replace('_', " ");
        if parts.len() >= 6 {
            format!("{comp} · {work} / {}", parts[4].replace('_', " "))
        } else {
            format!("{comp} · {work}")
        }
    } else {
        corpus_path.to_string()
    }
}

fn select_diverse_candidates<'a>(
    tracks: &'a [ScannedTrack],
    corpus_index: &[String],
    target_pool: usize,
) -> Vec<(&'a ScannedTrack, String, EraProfile)> {
    // Group by unique corpus_path, preferring medium-length local FLAC/M4A files (45s..600s)
    let mut by_corpus: HashMap<String, (&ScannedTrack, EraProfile)> = HashMap::new();

    for track in tracks {
        if track.path.starts_with("remote://") {
            continue;
        }
        let dur_ms = track.audio.duration_ms;
        if !(45_000..=600_000).contains(&dur_ms) {
            continue;
        }
        let hint = build_metadata_hint_from_track(track);
        let Some(corpus_path) = match_when_in_rome_path(corpus_index, &hint) else {
            continue;
        };
        if !Path::new(&track.path).is_file() {
            continue;
        }
        let priors = parse_metadata_priors(&hint);
        by_corpus.entry(corpus_path).or_insert((track, priors.era));
    }

    let total_unique_matches = by_corpus.len();
    println!("Total unique When-in-Rome movements matched in local library: {total_unique_matches}");

    type BucketEntry<'b> = (String, &'b ScannedTrack, EraProfile);
    // Bucket by (era_name, composer_folder, genre_folder) and round-robin so we get balanced coverage
    let mut buckets: BTreeMap<(String, String), Vec<BucketEntry<'a>>> = BTreeMap::new();
    for (corpus_path, (track, era)) in by_corpus {
        let parts: Vec<&str> = corpus_path.split('/').collect();
        let genre = parts.get(1).copied().unwrap_or("Other").to_string();
        let composer = parts.get(2).copied().unwrap_or("Unknown").to_string();
        let era_tag = match era {
            EraProfile::BaroqueClassical => "1_BC",
            EraProfile::Romantic => "2_Rom",
            EraProfile::PostTonal => "3_Post",
            EraProfile::Standard => "4_Std",
        };
        buckets
            .entry((era_tag.to_string(), format!("{composer}/{genre}")))
            .or_default()
            .push((corpus_path, track, era));
    }

    for list in buckets.values_mut() {
        list.sort_by(|a, b| a.0.cmp(&b.0));
    }

    // Interleave BaroqueClassical and Romantic buckets evenly
    let mut bc_keys: Vec<_> = buckets
        .keys()
        .filter(|(e, _)| e == "1_BC")
        .cloned()
        .collect();
    let mut non_bc_keys: Vec<_> = buckets
        .keys()
        .filter(|(e, _)| e != "1_BC")
        .cloned()
        .collect();

    let mut ordered_keys = Vec::new();
    let max_k = bc_keys.len().max(non_bc_keys.len());
    for i in 0..max_k {
        if i < bc_keys.len() {
            ordered_keys.push(bc_keys[i].clone());
        }
        if i < non_bc_keys.len() {
            ordered_keys.push(non_bc_keys[i].clone());
        }
    }
    bc_keys.clear();
    non_bc_keys.clear();

    let mut selected: Vec<(&'a ScannedTrack, String, EraProfile)> = Vec::new();
    let mut seen_works: HashSet<String> = HashSet::new();
    let mut pass = 0usize;
    while selected.len() < target_pool {
        let mut added_any = false;
        for key in &ordered_keys {
            if let Some(list) = buckets.get(key) {
                // Keep at most 2 movements per work across passes so one 4-movement quartet
                // doesn't dominate the benchmark
                let mut picked = None;
                for (idx, (cp, tr, era)) in list.iter().enumerate() {
                    if idx < pass {
                        continue;
                    }
                    let work_key = cp.split('/').take(4).collect::<Vec<_>>().join("/");
                    let work_count = selected
                        .iter()
                        .filter(|(_, existing_cp, _)| {
                            existing_cp.split('/').take(4).collect::<Vec<_>>().join("/") == work_key
                        })
                        .count();
                    if (pass == 0 && seen_works.contains(&work_key)) || work_count >= 2 {
                        continue;
                    }
                    if selected.iter().any(|(_, existing_cp, _)| existing_cp == cp) {
                        continue;
                    }
                    seen_works.insert(work_key);
                    picked = Some((*tr, cp.clone(), *era));
                    break;
                }
                if let Some(item) = picked {
                    selected.push(item);
                    added_any = true;
                    if selected.len() >= target_pool {
                        break;
                    }
                }
            }
        }
        pass += 1;
        if !added_any || pass > 12 {
            break;
        }
    }

    selected
}

fn coordinate_tune(pieces: &[&ReferencePiece], passes: usize) -> TonalityTuningParams {
    // Stage 1: Coarse sweep over global temporal structure (viterbi_step, smooth_radius, penalty scale)
    let mut best = TonalityTuningParams::baseline_v1();
    let mut best_obj = aggregate(pieces, &best).0.objective;

    for &step in &[1usize, 2, 4] {
        for &smooth_r in &[18usize, 24, 30] {
            for &pen_scale in &[1.2f32, 1.8, 2.5, 3.5] {
                let eff_scale = pen_scale / step as f32;
                let mut cand = TonalityTuningParams::baseline_v1();
                cand.viterbi_step_frames = step;
                cand.chroma_smooth_radius_frames = smooth_r;
                cand.baroque_classical.close_transition_penalty = 2.10 * eff_scale;
                cand.baroque_classical.distant_transition_penalty = 3.60 * eff_scale;
                cand.romantic.close_transition_penalty = 1.65 * eff_scale;
                cand.romantic.distant_transition_penalty = 2.75 * eff_scale;
                cand.standard.close_transition_penalty = 1.85 * eff_scale;
                cand.standard.distant_transition_penalty = 3.20 * eff_scale;
                cand.post_tonal.close_transition_penalty = 1.75 * eff_scale;
                cand.post_tonal.distant_transition_penalty = 2.90 * eff_scale;
                let obj = aggregate(pieces, &cand).0.objective;
                if obj > best_obj {
                    best_obj = obj;
                    best = cand;
                }
            }
        }
    }

    // Stage 2: Coordinate descent over era-specific penalties, merging, and boundary refinement
    for _pass in 0..passes {
        // 2a. Smooth radius
        for &r in &[16usize, 20, 24, 28, 34, 40] {
            let mut cand = best;
            cand.chroma_smooth_radius_frames = r;
            let obj = aggregate(pieces, &cand).0.objective;
            if obj > best_obj {
                best_obj = obj;
                best = cand;
            }
        }

        // 2b. BaroqueClassical close & distant penalties
        let step_f = best.viterbi_step_frames as f32;
        for &close_raw in &[2.5f32, 3.5, 4.5, 6.0, 8.0, 10.5] {
            for &ratio in &[1.5f32, 1.8, 2.2] {
                let mut cand = best;
                cand.baroque_classical.close_transition_penalty = close_raw / step_f;
                cand.baroque_classical.distant_transition_penalty = (close_raw * ratio) / step_f;
                let obj = aggregate(pieces, &cand).0.objective;
                if obj > best_obj {
                    best_obj = obj;
                    best = cand;
                }
            }
        }

        // 2c. Romantic close & distant penalties
        for &close_raw in &[2.5f32, 3.5, 5.0, 6.5, 8.5, 11.0] {
            for &ratio in &[1.5f32, 1.8, 2.2] {
                let mut cand = best;
                cand.romantic.close_transition_penalty = close_raw / step_f;
                cand.romantic.distant_transition_penalty = (close_raw * ratio) / step_f;
                let obj = aggregate(pieces, &cand).0.objective;
                if obj > best_obj {
                    best_obj = obj;
                    best = cand;
                }
            }
        }

        // 2d. Home return discount
        for &disc in &[0.0f32, 0.12, 0.24] {
            let mut cand = best;
            cand.home_return_discount = disc;
            let obj = aggregate(pieces, &cand).0.objective;
            if obj > best_obj {
                best_obj = obj;
                best = cand;
            }
        }

        // 2e. Min segment duration + brief return merge (using host-gain cap)
        for &min_ms in &[5_000u64, 7_000, 9_000, 11_000] {
            for &brief_ms in &[10_000u64, 15_000, 20_000, 26_000] {
                if brief_ms < min_ms {
                    continue;
                }
                for &cap in &[0.10f32, 0.18, 0.26, 0.35] {
                    let mut cand = best;
                    cand.min_segment_duration_ms = min_ms;
                    cand.brief_return_merge_ms = brief_ms;
                    cand.brief_return_margin_cap = cap;
                    let obj = aggregate(pieces, &cand).0.objective;
                    if obj > best_obj {
                        best_obj = obj;
                        best = cand;
                    }
                }
            }
        }

        // 2f. A -> B -> C bridge merge (using neighbor-gain cap)
        for &bridge_ms in &[0u64, 9_000, 13_000, 18_000] {
            for &cap in &[0.10f32, 0.18, 0.28] {
                let mut cand = best;
                cand.bridge_merge_ms = bridge_ms;
                cand.bridge_margin_cap = cap;
                let obj = aggregate(pieces, &cand).0.objective;
                if obj > best_obj {
                    best_obj = obj;
                    best = cand;
                }
            }
        }

        // 2g. Boundary refinement radius
        for &ref_r in &[0usize, 8, 16] {
            let mut cand = best;
            cand.boundary_refine_radius_frames = ref_r;
            let obj = aggregate(pieces, &cand).0.objective;
            if obj > best_obj {
                best_obj = obj;
                best = cand;
            }
        }

        // 2h. Home key prior bias
        for &hb_mov in &[0.065f32, 0.085, 0.11] {
            for &hb_work in &[0.035f32, 0.055, 0.08] {
                let mut cand = best;
                cand.home_bias_movement = hb_mov;
                cand.home_bias_work = hb_work;
                cand.home_bias_manual = (hb_mov + 0.02).min(0.14);
                let obj = aggregate(pieces, &cand).0.objective;
                if obj > best_obj {
                    best_obj = obj;
                    best = cand;
                }
            }
        }
    }

    // Keep Standard / PostTonal scaled cleanly between BaroqueClassical and Romantic
    best.standard.close_transition_penalty =
        0.5 * (best.baroque_classical.close_transition_penalty + best.romantic.close_transition_penalty);
    best.standard.distant_transition_penalty =
        0.5 * (best.baroque_classical.distant_transition_penalty + best.romantic.distant_transition_penalty);
    best.post_tonal.close_transition_penalty = best.romantic.close_transition_penalty * 1.05;
    best.post_tonal.distant_transition_penalty = best.romantic.distant_transition_penalty * 1.05;

    best
}

fn print_summary(title: &str, agg: &AggregateEval) {
    println!("=== {title} (n = {}) ===", agg.count);
    println!(
        "  MIREX Weighted Acc : {:6.2}%   | Exact Key Acc    : {:6.2}%   | Home Key Acc: {:5.1}%",
        agg.weighted_acc * 100.0,
        agg.exact_acc * 100.0,
        agg.home_key_acc * 100.0
    );
    println!(
        "  Segments (Auto/Hum): {:4} / {:4} (ratio {:4.2}x, mean |ln ratio| = {:.3})",
        agg.total_auto_segs,
        agg.total_human_segs,
        agg.total_auto_segs as f64 / agg.total_human_segs.max(1) as f64,
        agg.mean_seg_ratio_err
    );
    println!(
        "  Boundary (±4s)     : Prec {:5.1}% | Rec {:5.1}% | F1 {:5.1}%  (FP={}, Missed={})",
        agg.boundary_prec * 100.0,
        agg.boundary_rec * 100.0,
        agg.boundary_f1 * 100.0,
        agg.total_fp_bounds,
        agg.total_missed_bounds
    );
    println!(
        "  Frame Error Split  : Fifth {:4.1}% | Rel {:4.1}% | Par {:4.1}% | Other {:4.1}% | Ambig {:4.1}%",
        agg.err_fifth_frac * 100.0,
        agg.err_relative_frac * 100.0,
        agg.err_parallel_frac * 100.0,
        agg.err_other_frac * 100.0,
        agg.err_ambiguous_frac * 100.0
    );
    println!("  Composite Objective: {:.4}", agg.objective);
}

#[derive(Debug, Serialize)]
struct ExportSegment {
    start_ms: u64,
    end_ms: u64,
    state: Option<u8>,
}

#[derive(Debug, Serialize)]
struct ExportTrackEntry {
    id: String,
    label: String,
    corpus_path: String,
    composer: String,
    work_key: String,
    era_id: u8,
    era_label: String,
    duration_ms: u64,
    num_frames: usize,
    dtw_score: f32,
    fine_cents: f32,
    semitone_correction: i8,
    human_home_state: u8,
    auto_home_state: Option<u8>,
    human_segments: Vec<ExportSegment>,
    simple_v2_segments: Vec<ExportSegment>,
}

#[derive(Debug, Serialize)]
struct ExportManifest {
    version: u32,
    fps: usize,
    chroma_dim: usize,
    cqt_dim: usize,
    min_align: f32,
    tracks: Vec<ExportTrackEntry>,
}

fn key_to_state_u8(key: &TonalityKey) -> u8 {
    match key.mode {
        TonalityMode::Major => key.pitch_class % 12,
        TonalityMode::Minor => 12 + (key.pitch_class % 12),
    }
}

fn era_to_id(era: EraProfile) -> u8 {
    match era {
        EraProfile::BaroqueClassical => 0,
        EraProfile::Romantic => 1,
        EraProfile::PostTonal => 2,
        EraProfile::Standard => 3,
    }
}

fn write_f32_le(path: &Path, values: &[f32]) -> std::io::Result<()> {
    let mut f = fs::File::create(path)?;
    let mut buf = Vec::with_capacity(values.len() * 4);
    for &v in values {
        buf.extend_from_slice(&v.to_le_bytes());
    }
    f.write_all(&buf)
}

fn export_gpu_dataset(
    tracks: &[ScannedTrack],
    corpus_index: &[String],
    out_dir: &Path,
    min_align: f32,
    max_per_piece: usize,
    cancel: &AtomicBool,
) {
    let tracks_dir = out_dir.join("tracks");
    fs::create_dir_all(&tracks_dir).expect("create export tracks dir");

    // Collect up to `max_per_piece` distinct recordings per unique When-in-Rome movement
    let mut grouped: BTreeMap<String, Vec<(&ScannedTrack, EraProfile)>> = BTreeMap::new();
    for track in tracks {
        if track.path.starts_with("remote://") {
            continue;
        }
        let dur_ms = track.audio.duration_ms;
        if !(30_000..=720_000).contains(&dur_ms) {
            continue;
        }
        let hint = build_metadata_hint_from_track(track);
        let Some(corpus_path) = match_when_in_rome_path(corpus_index, &hint) else {
            continue;
        };
        if !Path::new(&track.path).is_file() {
            continue;
        }
        let priors = parse_metadata_priors(&hint);
        let entry = grouped.entry(corpus_path).or_default();
        if entry.len() < max_per_piece.max(1) {
            entry.push((track, priors.era));
        }
    }

    let total_candidates: usize = grouped.values().map(|v| v.len()).sum();
    println!(
        "Exporting GPU dataset: {} unique When-in-Rome movements ({} candidate recordings, max {}/piece, min DTW >= {:.2})...",
        grouped.len(),
        total_candidates,
        max_per_piece,
        min_align
    );

    let simple_v2 = TonalityTuningParams::default();
    let frame_ms = 1000u64 / ML_FRAMES_PER_SECOND as u64;
    let mut manifest_entries: Vec<ExportTrackEntry> = Vec::new();
    let mut processed = 0usize;
    let mut skipped_dtw = 0usize;
    let t0 = Instant::now();

    for (corpus_path, rec_list) in grouped {
        let Some(romantext) = load_or_fetch_when_in_rome_analysis_default(&corpus_path, cancel)
        else {
            continue;
        };
        let Some(parsed) = parse_romantext(&romantext) else {
            continue;
        };

        let parts: Vec<&str> = corpus_path.split('/').collect();
        let composer = parts
            .get(2)
            .copied()
            .unwrap_or("Unknown")
            .split(',')
            .next()
            .unwrap_or("Unknown")
            .replace('_', " ");
        let work_key = parts.iter().take(4).copied().collect::<Vec<_>>().join("/");
        let label = short_corpus_label(&corpus_path);

        for (track, era) in rec_list {
            processed += 1;
            let hint = build_metadata_hint_from_track(track);
            let Ok((cached, raw_ml)) =
                decode_audio_with_ml_features(Path::new(&track.path), track.audio.duration_ms, cancel)
            else {
                continue;
            };
            let Some(aligned) = align_cached_features_to_score(&hint, &cached, &parsed) else {
                skipped_dtw += 1;
                continue;
            };
            if aligned.alignment_score < min_align {
                skipped_dtw += 1;
                continue;
            }

            let extracted = raw_ml.fold_and_normalize(aligned.semitone_correction);
            let n_frames = extracted.rms.len();
            if n_frames < 40 {
                continue;
            }

            // Also run Simple v2 baseline so the GPU script can report exact before/after metrics
            let simple_snap = analyze_cached_features_with_params(
                &label,
                TonalityAnalysisMode::Simple,
                TonalityEffectiveTier::Simple,
                None,
                &hint,
                &cached,
                &simple_v2,
            );

            // Build [T, 25] Option 1 features: bass_12 + upper_12 + normalized log-rms
            let mut chroma25 = Vec::with_capacity(n_frames * 25);
            for i in 0..n_frames {
                chroma25.extend_from_slice(&extracted.bass_chroma[i]);
                chroma25.extend_from_slice(&extracted.upper_chroma[i]);
                let log_rms = ((1.0 + extracted.rms[i] * 50.0).ln() / 4.0).clamp(0.0, 1.5);
                chroma25.push(log_rms);
            }

            // Build [T, 72] Option 2 CQT features
            let mut cqt72 = Vec::with_capacity(n_frames * CQT_SEMITONE_BINS);
            for frame in extracted.cqt_72.iter().take(n_frames) {
                cqt72.extend_from_slice(frame);
            }

            // Build [T, 3] labels: [key_state (0..23|255), boundary (0|1), chord_root (0..11|255)]
            let h_bounds = interior_boundaries(&aligned.segments);
            // Precompute chord_root per aligned chord_event
            let chord_roots: Vec<(u64, u64, u8)> = aligned
                .chord_events
                .iter()
                .map(|ev| {
                    let root = ev
                        .key_label
                        .as_deref()
                        .and_then(aria_playback::tonality::parse_key_tag)
                        .and_then(|k| roman_chord_root_pc(&k, &ev.chord))
                        .unwrap_or(255);
                    (ev.start_ms, ev.end_ms, root)
                })
                .collect();

            let mut labels = Vec::with_capacity(n_frames * 3);
            let mut chord_cursor = 0usize;
            for i in 0..n_frames {
                let t_ms = (i as u64) * frame_ms + frame_ms / 2;
                let key_st = key_at_time(&aligned.segments, t_ms)
                    .map(key_to_state_u8)
                    .unwrap_or(255);
                let is_bound = if h_bounds.iter().any(|&b| b.abs_diff(t_ms) <= 500) {
                    1u8
                } else {
                    0u8
                };
                while chord_cursor + 1 < chord_roots.len()
                    && chord_roots[chord_cursor].1 <= t_ms
                {
                    chord_cursor += 1;
                }
                let chord_root = chord_roots
                    .get(chord_cursor)
                    .filter(|(s, e, _)| t_ms >= *s && t_ms <= *e)
                    .map(|(_, _, r)| *r)
                    .unwrap_or(255);

                labels.push(key_st);
                labels.push(is_bound);
                labels.push(chord_root);
            }

            let id = format!("track_{:04}", manifest_entries.len() + 1);
            let track_out = tracks_dir.join(&id);
            fs::create_dir_all(&track_out).expect("create track subdir");
            write_f32_le(&track_out.join("chroma25.f32"), &chroma25).expect("write chroma25");
            write_f32_le(&track_out.join("cqt72.f32"), &cqt72).expect("write cqt72");
            fs::write(track_out.join("labels.u8"), &labels).expect("write labels");

            let human_segments: Vec<ExportSegment> = aligned
                .segments
                .iter()
                .map(|s| ExportSegment {
                    start_ms: s.start_ms,
                    end_ms: s.end_ms,
                    state: s.key.as_ref().map(key_to_state_u8),
                })
                .collect();
            let simple_v2_segments: Vec<ExportSegment> = simple_snap
                .segments
                .iter()
                .map(|s| ExportSegment {
                    start_ms: s.start_ms,
                    end_ms: s.end_ms,
                    state: s.key.as_ref().map(key_to_state_u8),
                })
                .collect();

            manifest_entries.push(ExportTrackEntry {
                id,
                label: label.clone(),
                corpus_path: corpus_path.clone(),
                composer: composer.clone(),
                work_key: work_key.clone(),
                era_id: era_to_id(era),
                era_label: era.label().to_string(),
                duration_ms: extracted.duration_ms,
                num_frames: n_frames,
                dtw_score: aligned.alignment_score,
                fine_cents: extracted.fine_cents,
                semitone_correction: aligned.semitone_correction,
                human_home_state: key_to_state_u8(&aligned.home_key),
                auto_home_state: simple_snap.home_key.as_ref().map(key_to_state_u8),
                human_segments,
                simple_v2_segments,
            });

            if manifest_entries.len().is_multiple_of(20) {
                println!(
                    "  exported {:3} tracks (scanned {}/{}, skipped_dtw={}, elapsed {:.1}s)",
                    manifest_entries.len(),
                    processed,
                    total_candidates,
                    skipped_dtw,
                    t0.elapsed().as_secs_f32()
                );
            }
        }
    }

    let manifest = ExportManifest {
        version: 1,
        fps: ML_FRAMES_PER_SECOND,
        chroma_dim: 25,
        cqt_dim: CQT_SEMITONE_BINS,
        min_align,
        tracks: manifest_entries,
    };

    let manifest_json = serde_json::to_string_pretty(&manifest).expect("serialize manifest");
    fs::write(out_dir.join("manifest.json"), manifest_json).expect("write manifest.json");
    println!(
        "\nExport complete: {} verified tracks saved to {} in {:.1}s (skipped {} below DTW {:.2}).",
        manifest.tracks.len(),
        out_dir.display(),
        t0.elapsed().as_secs_f32(),
        skipped_dtw,
        min_align
    );
}

fn main() {
    let args = parse_args();
    let db_path = args
        .db_path
        .unwrap_or_else(|| AppDatabase::default_path().expect("resolve default db path"));

    println!("Loading Aria library from: {}", db_path.display());
    let tracks = AppDatabase::load_scanned_tracks_readonly(&db_path)
        .expect("failed to load tracks from aria.sqlite3");
    println!("Loaded {} scanned tracks.", tracks.len());

    let cancel = AtomicBool::new(false);
    println!("Loading/fetching When-in-Rome corpus index...");
    let corpus_index = load_or_fetch_when_in_rome_index_default(&cancel)
        .expect("failed to load When-in-Rome index (needs cache or network)");
    println!("When-in-Rome index has {} analysis files.", corpus_index.len());

    if let Some(ref export_dir) = args.export_dataset {
        export_gpu_dataset(
            &tracks,
            &corpus_index,
            export_dir,
            args.min_align,
            args.max_per_piece,
            &cancel,
        );
        return;
    }

    let candidates = select_diverse_candidates(&tracks, &corpus_index, args.max_tracks * 8);
    println!(
        "Selected {} diverse candidate pairs (collecting up to {} verified alignments, min DTW >= {:.2})...",
        candidates.len(),
        args.max_tracks,
        args.min_align
    );

    let mut refs: Vec<ReferencePiece> = Vec::new();
    let t0 = Instant::now();
    for (track, corpus_path, era) in candidates {
        if refs.len() >= args.max_tracks {
            break;
        }
        let hint = build_metadata_hint_from_track(track);
        let Some(romantext) = load_or_fetch_when_in_rome_analysis_default(&corpus_path, &cancel)
        else {
            continue;
        };
        let Some(parsed) = parse_romantext(&romantext) else {
            continue;
        };
        let dur_hint = track.audio.duration_ms;
        let features = if args.compare_models {
            let Ok((cached, raw_ml)) =
                decode_audio_with_ml_features(Path::new(&track.path), dur_hint, &cancel)
            else {
                continue;
            };
            cached.with_raw_ml(raw_ml)
        } else {
            let Ok(cached) = decode_audio_features(Path::new(&track.path), dur_hint, &cancel)
            else {
                continue;
            };
            cached
        };
        let Some(aligned) = align_cached_features_to_score(&hint, &features, &parsed) else {
            continue;
        };
        if aligned.alignment_score < args.min_align {
            continue;
        }
        let label = short_corpus_label(&corpus_path);
        println!(
            "  [{:2}/{}] {:<48} | {:<18} | {} | DTW {:.3} | {} hum segs",
            refs.len() + 1,
            args.max_tracks,
            label.chars().take(48).collect::<String>(),
            era.label(),
            format_mmss(features.duration_ms()),
            aligned.alignment_score,
            aligned.segments.len()
        );
        refs.push(ReferencePiece {
            label,
            corpus_path,
            era,
            duration_ms: features.duration_ms(),
            alignment_score: aligned.alignment_score,
            hint,
            features,
            human_segments: aligned.segments,
            human_home: aligned.home_key,
        });
    }

    println!(
        "\nPrepared {} high-confidence reference pieces in {:.1}s.\n",
        refs.len(),
        t0.elapsed().as_secs_f32()
    );
    if refs.is_empty() {
        eprintln!("No aligned reference pieces found.");
        std::process::exit(1);
    }

    if args.compare_models {
        let split_map = load_split_map_by_corpus_path();
        let baseline = TonalityTuningParams::baseline_v1();
        let simple_v2 = TonalityTuningParams::default();

        // Warm up ONNX model compilation once before timing
        let _ = aria_playback::tonality_cqt::forward_cqt_onnx(&[[0.0f32; CQT_SEMITONE_BINS]; 8]);

        let mut v1_evals = Vec::with_capacity(refs.len());
        let mut v2_evals = Vec::with_capacity(refs.len());
        let mut tcn_evals = Vec::with_capacity(refs.len());
        let mut cqt_evals = Vec::with_capacity(refs.len());
        let mut tcn_ms_total = 0.0f64;
        let mut cqt_ms_total = 0.0f64;

        for piece in &refs {
            let s1 = analyze_cached_features_with_params(
                &piece.label,
                TonalityAnalysisMode::Simple,
                TonalityEffectiveTier::Simple,
                None,
                &piece.hint,
                &piece.features,
                &baseline,
            );
            v1_evals.push(evaluate_snapshot(piece, &s1));

            let s2 = analyze_cached_features_with_params(
                &piece.label,
                TonalityAnalysisMode::Simple,
                TonalityEffectiveTier::Simple,
                None,
                &piece.hint,
                &piece.features,
                &simple_v2,
            );
            v2_evals.push(evaluate_snapshot(piece, &s2));

            let t_tcn = Instant::now();
            let s_tcn = reanalyze_cached_features(
                &piece.label,
                TonalityAnalysisMode::NeuralTcn,
                TonalityEffectiveTier::NeuralTcn,
                None,
                &piece.hint,
                &piece.features,
            );
            tcn_ms_total += t_tcn.elapsed().as_secs_f64() * 1000.0;
            tcn_evals.push(evaluate_snapshot(piece, &s_tcn));

            let t_cqt = Instant::now();
            let s_cqt = reanalyze_cached_features(
                &piece.label,
                TonalityAnalysisMode::NeuralCqt,
                TonalityEffectiveTier::NeuralCqt,
                None,
                &piece.hint,
                &piece.features,
            );
            cqt_ms_total += t_cqt.elapsed().as_secs_f64() * 1000.0;
            cqt_evals.push(evaluate_snapshot(piece, &s_cqt));
        }

        print_summary("SIMPLE v1 (Pre-tuning DSP)", &aggregate_from_piece_evals(&v1_evals));
        println!();
        print_summary("SIMPLE v2 (Tuned DSP)", &aggregate_from_piece_evals(&v2_evals));
        println!();
        print_summary(
            &format!("OPTION 1: NEURAL TCN (avg {:.1} ms/track)", tcn_ms_total / refs.len() as f64),
            &aggregate_from_piece_evals(&tcn_evals),
        );
        println!();
        print_summary(
            &format!("OPTION 2: NEURAL CQT ONNX (avg {:.1} ms/track)", cqt_ms_total / refs.len() as f64),
            &aggregate_from_piece_evals(&cqt_evals),
        );

        // Breakdown by split (Unseen val+test vs train) so generalization is transparent
        let unseen_idx: Vec<usize> = refs
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                matches!(
                    split_map.get(&p.corpus_path).map(|s| s.as_str()),
                    Some("val" | "test") | None
                )
            })
            .map(|(i, _)| i)
            .collect();
        let train_idx: Vec<usize> = refs
            .iter()
            .enumerate()
            .filter(|(_, p)| split_map.get(&p.corpus_path).map(|s| s.as_str()) == Some("train"))
            .map(|(i, _)| i)
            .collect();

        for (group_name, indices) in [
            ("UNSEEN PIECES (val + test)", &unseen_idx),
            ("TRAINING-SPLIT PIECES", &train_idx),
        ] {
            if indices.is_empty() {
                continue;
            }
            println!("\n=== {group_name} (n = {}) ===", indices.len());
            for (name, all) in [
                ("Simple v1", &v1_evals),
                ("Simple v2", &v2_evals),
                ("Neural TCN", &tcn_evals),
                ("Neural CQT", &cqt_evals),
            ] {
                let sub: Vec<PieceEval> = indices.iter().map(|&i| all[i].clone()).collect();
                let a = aggregate_from_piece_evals(&sub);
                println!(
                    "  {:<10} | WAcc {:5.2}% | Exact {:5.2}% | Segs {:3}/{:<3} ({:.2}x) | BPrec {:5.1}% BRec {:5.1}% BF1 {:5.1}% | FP={:3}",
                    name,
                    a.weighted_acc * 100.0,
                    a.exact_acc * 100.0,
                    a.total_auto_segs,
                    a.total_human_segs,
                    a.total_auto_segs as f64 / a.total_human_segs.max(1) as f64,
                    a.boundary_prec * 100.0,
                    a.boundary_rec * 100.0,
                    a.boundary_f1 * 100.0,
                    a.total_fp_bounds
                );
            }
        }

        // Per-era breakdown
        for era in [EraProfile::BaroqueClassical, EraProfile::Romantic] {
            let indices: Vec<usize> = refs
                .iter()
                .enumerate()
                .filter(|(_, p)| p.era == era)
                .map(|(i, _)| i)
                .collect();
            if indices.is_empty() {
                continue;
            }
            println!("\n[Era: {} (n = {})]", era.label(), indices.len());
            for (name, all) in [
                ("Simple v1", &v1_evals),
                ("Simple v2", &v2_evals),
                ("Neural TCN", &tcn_evals),
                ("Neural CQT", &cqt_evals),
            ] {
                let sub: Vec<PieceEval> = indices.iter().map(|&i| all[i].clone()).collect();
                let a = aggregate_from_piece_evals(&sub);
                println!(
                    "  {:<10} | WAcc {:5.2}% | Exact {:5.2}% | Segs {:3}/{:<3} ({:.2}x) | BPrec {:5.1}% BRec {:5.1}% BF1 {:5.1}% | FP={:3}",
                    name,
                    a.weighted_acc * 100.0,
                    a.exact_acc * 100.0,
                    a.total_auto_segs,
                    a.total_human_segs,
                    a.total_auto_segs as f64 / a.total_human_segs.max(1) as f64,
                    a.boundary_prec * 100.0,
                    a.boundary_rec * 100.0,
                    a.boundary_f1 * 100.0,
                    a.total_fp_bounds
                );
            }
        }

        // Per-piece 4-way table
        println!("\n=== PER-PIECE 4-WAY COMPARISON (36 Reference Pieces) ===");
        println!(
            "{:<36} | {:<4} | {:<5} | {:>3} | {:>14} | {:>23} | {:>23}",
            "Piece", "Era", "Split", "Hum", "Segs v2/TCN/CQ", "WAcc  v2 / TCN / CQT", "Exact v2 / TCN / CQT"
        );
        println!("{}", "-".repeat(126));
        for i in 0..refs.len() {
            let piece = &refs[i];
            let era_s = match piece.era {
                EraProfile::BaroqueClassical => "B/Cl",
                EraProfile::Romantic => "Rom",
                EraProfile::PostTonal => "Post",
                EraProfile::Standard => "Std",
            };
            let split_s = split_map
                .get(&piece.corpus_path)
                .map(|s| s.as_str())
                .unwrap_or("new");
            let e2 = &v2_evals[i];
            let et = &tcn_evals[i];
            let ec = &cqt_evals[i];
            println!(
                "{:<36} | {:<4} | {:<5} | {:>3} | {:>3} / {:>3} / {:>3} | {:5.1}% / {:5.1}% / {:5.1}% | {:5.1}% / {:5.1}% / {:5.1}%",
                piece.label.chars().take(36).collect::<String>(),
                era_s,
                split_s,
                piece.human_segments.len(),
                e2.auto_segs,
                et.auto_segs,
                ec.auto_segs,
                e2.weighted_acc * 100.0,
                et.weighted_acc * 100.0,
                ec.weighted_acc * 100.0,
                e2.exact_acc * 100.0,
                et.exact_acc * 100.0,
                ec.exact_acc * 100.0,
            );
        }
        return;
    }

    let all_ptrs: Vec<&ReferencePiece> = refs.iter().collect();
    let baseline = TonalityTuningParams::baseline_v1();
    let current_default = TonalityTuningParams::default();

    let (base_agg, base_evals) = aggregate(&all_ptrs, &baseline);
    print_summary("BASELINE (v1)", &base_agg);

    if current_default != baseline {
        let (def_agg, _) = aggregate(&all_ptrs, &current_default);
        println!();
        print_summary("CURRENT DEFAULT", &def_agg);
    }

    let tuned = if args.run_sweep {
        println!("\nRunning parameter sweep...");
        let sweep_start = Instant::now();
        let best = coordinate_tune(&all_ptrs, 2);
        println!("Sweep finished in {:.2}s.", sweep_start.elapsed().as_secs_f32());
        println!("\nBest Tuned Parameters:\n{:#?}\n", best);

        // 5-fold cross-validation to check generalization
        let k_folds = 5usize.min(refs.len());
        let mut cv_evals: Vec<PieceEval> = Vec::with_capacity(refs.len());
        for fold in 0..k_folds {
            let train: Vec<&ReferencePiece> = refs
                .iter()
                .enumerate()
                .filter(|(i, _)| i % k_folds != fold)
                .map(|(_, p)| p)
                .collect();
            let val: Vec<&ReferencePiece> = refs
                .iter()
                .enumerate()
                .filter(|(i, _)| i % k_folds == fold)
                .map(|(_, p)| p)
                .collect();
            let fold_params = coordinate_tune(&train, 1);
            for p in val {
                cv_evals.push(evaluate_piece(p, &fold_params).0);
            }
        }
        let n = cv_evals.len() as f64;
        let cv_wacc = cv_evals.iter().map(|e| e.weighted_acc).sum::<f64>() / n;
        let cv_exact = cv_evals.iter().map(|e| e.exact_acc).sum::<f64>() / n;
        let cv_bf1 = cv_evals.iter().map(|e| e.boundary_f1).sum::<f64>() / n;
        let cv_hsegs: usize = cv_evals.iter().map(|e| e.human_segs).sum();
        let cv_asegs: usize = cv_evals.iter().map(|e| e.auto_segs).sum();
        let cv_fp: usize = cv_evals.iter().map(|e| e.false_pos_bounds).sum();
        let cv_fn: usize = cv_evals.iter().map(|e| e.missed_bounds).sum();
        println!(
            "=== 5-FOLD HELD-OUT CROSS-VALIDATION (n = {}) ===\n  WAcc: {:6.2}% | Exact: {:6.2}% | BF1: {:5.1}% | Segs: {}/{} ({:.2}x) | FP={} Missed={}\n",
            cv_evals.len(),
            cv_wacc * 100.0,
            cv_exact * 100.0,
            cv_bf1 * 100.0,
            cv_asegs,
            cv_hsegs,
            cv_asegs as f64 / cv_hsegs.max(1) as f64,
            cv_fp,
            cv_fn
        );
        best
    } else {
        current_default
    };

    let (tuned_agg, tuned_evals) = aggregate(&all_ptrs, &tuned);
    print_summary("TUNED", &tuned_agg);

    println!("\n=== SMOOTHNESS PARETO FRONTIER (scaling tuned transition penalties) ===");
    println!(
        "{:<10} | {:>7} | {:>7} | {:>11} | {:>6} | {:>6} | {:>6} | {:>4} | {:>6}",
        "Pen Scale", "WAcc", "Exact", "Auto/Hum", "BPrec", "BRec", "BF1", "FP", "Missed"
    );
    for &scale in &[0.6f32, 0.85, 1.0, 1.3, 1.6, 2.0, 2.6] {
        let mut p = tuned;
        p.baroque_classical.close_transition_penalty *= scale;
        p.baroque_classical.distant_transition_penalty *= scale;
        p.romantic.close_transition_penalty *= scale;
        p.romantic.distant_transition_penalty *= scale;
        p.standard.close_transition_penalty *= scale;
        p.standard.distant_transition_penalty *= scale;
        p.post_tonal.close_transition_penalty *= scale;
        p.post_tonal.distant_transition_penalty *= scale;
        let (a, _) = aggregate(&all_ptrs, &p);
        println!(
            "{:>8.2}x  | {:6.2}% | {:6.2}% | {:4}/{:<4} ({:.2}x) | {:5.1}% | {:5.1}% | {:5.1}% | {:4} | {:6}",
            scale,
            a.weighted_acc * 100.0,
            a.exact_acc * 100.0,
            a.total_auto_segs,
            a.total_human_segs,
            a.total_auto_segs as f64 / a.total_human_segs.max(1) as f64,
            a.boundary_prec * 100.0,
            a.boundary_rec * 100.0,
            a.boundary_f1 * 100.0,
            a.total_fp_bounds,
            a.total_missed_bounds
        );
    }

    // List home key mismatches if any
    let home_misses: Vec<_> = refs
        .iter()
        .zip(tuned_evals.iter())
        .filter(|(_, e)| !e.home_key_match)
        .collect();
    if !home_misses.is_empty() {
        println!("\nHome key mismatches ({}):", home_misses.len());
        for (piece, _) in home_misses {
            let snap = analyze_cached_features_with_params(
                &piece.label,
                TonalityAnalysisMode::Simple,
                TonalityEffectiveTier::Simple,
                None,
                &piece.hint,
                &piece.features,
                &tuned,
            );
            println!(
                "  - {}: Human = {} | Auto = {} (src: {:?}, tuning: {:?})",
                piece.label,
                piece.human_home.short_label,
                snap.home_key
                    .as_ref()
                    .map(|k| k.short_label.as_str())
                    .unwrap_or("None"),
                snap.home_key_source,
                snap.tuning_label
            );
        }
    }

    // Per-era breakdown
    for era in [EraProfile::BaroqueClassical, EraProfile::Romantic] {
        let era_ptrs: Vec<&ReferencePiece> = refs.iter().filter(|p| p.era == era).collect();
        if era_ptrs.is_empty() {
            continue;
        }
        let (b_era, _) = aggregate(&era_ptrs, &baseline);
        let (t_era, _) = aggregate(&era_ptrs, &tuned);
        println!(
            "\n[Era: {} (n={})]",
            era.label(),
            era_ptrs.len()
        );
        println!(
            "  Before: WAcc {:5.1}% | Exact {:5.1}% | BF1 {:5.1}% | Segs {:3}/{:3} ({:.2}x) | FP={}",
            b_era.weighted_acc * 100.0,
            b_era.exact_acc * 100.0,
            b_era.boundary_f1 * 100.0,
            b_era.total_auto_segs,
            b_era.total_human_segs,
            b_era.total_auto_segs as f64 / b_era.total_human_segs.max(1) as f64,
            b_era.total_fp_bounds
        );
        println!(
            "  After : WAcc {:5.1}% | Exact {:5.1}% | BF1 {:5.1}% | Segs {:3}/{:3} ({:.2}x) | FP={}",
            t_era.weighted_acc * 100.0,
            t_era.exact_acc * 100.0,
            t_era.boundary_f1 * 100.0,
            t_era.total_auto_segs,
            t_era.total_human_segs,
            t_era.total_auto_segs as f64 / t_era.total_human_segs.max(1) as f64,
            t_era.total_fp_bounds
        );
    }

    // Per-piece comparison table
    println!("\n=== PER-PIECE BEFORE vs AFTER ===");
    println!(
        "{:<42} | {:<4} | {:>5} | {:>4} | {:>3} | {:>9} | {:>13} | {:>13}",
        "Piece", "Era", "Dur", "DTW", "Hum", "Auto B->A", "WAcc B -> A", "BF1  B -> A"
    );
    println!("{}", "-".repeat(113));
    for ((piece, b), t) in refs.iter().zip(base_evals.iter()).zip(tuned_evals.iter()) {
        let era_short = match piece.era {
            EraProfile::BaroqueClassical => "B/Cl",
            EraProfile::Romantic => "Rom",
            EraProfile::PostTonal => "Post",
            EraProfile::Standard => "Std",
        };
        println!(
            "{:<42} | {:<4} | {:>5} | {:.2} | {:>3} | {:>3} -> {:<3} | {:5.1}%->{:5.1}% | {:5.1}%->{:5.1}%",
            piece.label.chars().take(42).collect::<String>(),
            era_short,
            format_mmss(piece.duration_ms),
            piece.alignment_score,
            piece.human_segments.len(),
            b.auto_segs,
            t.auto_segs,
            b.weighted_acc * 100.0,
            t.weighted_acc * 100.0,
            b.boundary_f1 * 100.0,
            t.boundary_f1 * 100.0
        );
    }

    if args.verbose {
        println!("\n=== SAMPLE TIMELINE DIFFS (10 most over-segmented pieces in baseline) ===");
        let mut order: Vec<usize> = (0..refs.len()).collect();
        order.sort_by(|&a, &b| {
            let ea = base_evals[a].auto_segs as isize - base_evals[a].human_segs as isize;
            let eb = base_evals[b].auto_segs as isize - base_evals[b].human_segs as isize;
            eb.cmp(&ea)
        });
        for idx in order.into_iter().take(10) {
            let piece = &refs[idx];
            let (_, b_segs) = evaluate_piece(piece, &baseline);
            let (_, t_segs) = evaluate_piece(piece, &tuned);
            println!("\n* {} ({})", piece.label, piece.corpus_path);
            println!("  Human ({:2}): {}", piece.human_segments.len(), format_timeline(&piece.human_segments));
            println!("  Base  ({:2}): {}", b_segs.len(), format_timeline(&b_segs));
            println!("  Tuned ({:2}): {}", t_segs.len(), format_timeline(&t_segs));
        }
    }
}
