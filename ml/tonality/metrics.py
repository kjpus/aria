"""Evaluation metrics (exact port of Aria's tonality_tune.rs) and neural-emission Viterbi HMM decoder."""

from __future__ import annotations

import math
from typing import Any

import numpy as np

FPS = 4
FRAME_MS = 1000 // FPS
BOUNDARY_TOLERANCE_MS = 4000


def state_circle_index(state: int) -> int:
    if state < 12:
        return (state * 7) % 12
    pc = state - 12
    return ((pc + 3) * 7) % 12


def signed_fifths(idx_a: int, idx_b: int) -> int:
    d = (idx_b - idx_a) % 12
    if d > 6:
        d -= 12
    return d


def key_similarity(human_state: int, auto_state: int | None) -> tuple[float, int]:
    """MIREX weighted key similarity matching Aria's tonality_tune.rs.
    Returns (weight, category_code: 0=exact, 1=fifth, 2=relative, 3=parallel, 4=other, 5=ambig).
    """
    if auto_state is None or auto_state < 0 or auto_state >= 24:
        return 0.0, 5
    if human_state == auto_state:
        return 1.0, 0
    h_mode = 0 if human_state < 12 else 1
    a_mode = 0 if auto_state < 12 else 1
    h_pc = human_state % 12
    a_pc = auto_state % 12
    fifths = abs(signed_fifths(state_circle_index(human_state), state_circle_index(auto_state)))
    if fifths == 1 and h_mode == a_mode:
        return 0.5, 1
    if fifths == 0 and h_mode != a_mode:
        return 0.3, 2
    if h_pc == a_pc and h_mode != a_mode:
        return 0.2, 3
    return 0.0, 4


def _build_transition_matrix(
    close_pen: float,
    distant_pen: float,
    home_state: int | None = None,
    home_return_discount: float = 0.20,
) -> np.ndarray:
    trans = np.zeros((24, 24), dtype=np.float32)
    home_mult = max(0.5, 1.0 - home_return_discount)
    for p in range(24):
        c_p = state_circle_index(p)
        pc_p = p % 12
        for s in range(24):
            if p == s:
                trans[p, s] = 0.0
            else:
                fifths = abs(signed_fifths(c_p, state_circle_index(s)))
                is_par = pc_p == (s % 12)
                base = close_pen if (fifths <= 1 or is_par) else distant_pen
                if home_state is not None and s == home_state:
                    base *= home_mult
                trans[p, s] = -base
    return trans


def viterbi_decode_neural(
    key_log_probs: np.ndarray,
    boundary_probs: np.ndarray,
    duration_ms: int,
    home_state: int | None = None,
    close_pen: float = 12.0,
    distant_pen: float = 20.0,
    boundary_alpha: float = 0.50,
    home_bias: float = 0.15,
    min_segment_ms: int = 5000,
    brief_return_merge_ms: int = 16000,
) -> list[dict[str, Any]]:
    """Decode neural per-frame log-probabilities + boundary probabilities into clean TonalitySegments.

    Boundary probability dynamically relaxes the transition penalty near detected cadences/modulations:
        pen(t) = base_pen * (1.0 - boundary_alpha * boundary_probs[t])
    """
    n = key_log_probs.shape[0]
    if n == 0:
        return []

    emissions = key_log_probs.astype(np.float32, copy=True)
    if home_state is not None and 0 <= home_state < 24 and home_bias > 0.0:
        emissions[:, home_state] += home_bias

    trans_base = _build_transition_matrix(close_pen, distant_pen, home_state=home_state)
    dp = np.full((n, 24), -1e20, dtype=np.float32)
    back = np.zeros((n, 24), dtype=np.int32)

    dp[0] = emissions[0]
    if home_state is not None and 0 <= home_state < 24:
        dp[0, home_state] += home_bias * 1.5

    b_probs = np.clip(boundary_probs.astype(np.float32), 0.0, 1.0)
    for t in range(1, n):
        scale = 1.0 - boundary_alpha * float(b_probs[t])
        # Vectorized DP step: scores[p, s] = dp[t-1, p] + scale * trans_base[p, s]
        scores = dp[t - 1, :, None] + scale * trans_base
        best_prev = np.argmax(scores, axis=0)
        dp[t] = scores[best_prev, np.arange(24)] + emissions[t]
        back[t] = best_prev

    end_scores = dp[n - 1].copy()
    if home_state is not None and 0 <= home_state < 24:
        end_scores[home_state] += home_bias
    path = np.zeros(n, dtype=np.int32)
    path[n - 1] = int(np.argmax(end_scores))
    for t in range(n - 1, 0, -1):
        path[t - 1] = back[t, path[t]]

    # Group contiguous runs
    runs: list[list[int]] = []
    run_start = 0
    for t in range(1, n + 1):
        if t == n or path[t] != path[run_start]:
            runs.append([run_start, t, int(path[run_start])])
            run_start = t

    # Merge micro-blips shorter than min_segment_ms
    min_frames = max(1, min_segment_ms // FRAME_MS)
    merged: list[list[int]] = []
    for run in runs:
        if (run[1] - run[0]) < min_frames and merged:
            merged[-1][1] = run[1]
            continue
        if merged and merged[-1][2] == run[2]:
            merged[-1][1] = run[1]
            continue
        merged.append(run)
    if len(merged) >= 2 and (merged[0][1] - merged[0][0]) < min_frames:
        lead = merged[0][0]
        merged.pop(0)
        merged[0][0] = lead

    # Merge brief A -> B -> A oscillations if B doesn't strongly beat A
    brief_frames = max(min_frames, brief_return_merge_ms // FRAME_MS)
    while True:
        collapsed = False
        i = 1
        while i + 1 < len(merged):
            b_start, b_end, b_st = merged[i]
            b_len = b_end - b_start
            if merged[i - 1][2] == merged[i + 1][2] and b_len < brief_frames:
                host_st = merged[i - 1][2]
                avg_gain = float(np.mean(np.maximum(0.0, emissions[b_start:b_end, b_st] - emissions[b_start:b_end, host_st])))
                if avg_gain < 0.75:
                    merged[i - 1][1] = merged[i + 1][1]
                    del merged[i : i + 2]
                    collapsed = True
                    continue
            i += 1
        if not collapsed:
            break

    segments: list[dict[str, Any]] = []
    for idx, (sf, ef, st) in enumerate(merged):
        start_ms = sf * FRAME_MS
        end_ms = max(duration_ms, ef * FRAME_MS) if idx + 1 == len(merged) else ef * FRAME_MS
        segments.append({"start_ms": int(start_ms), "end_ms": int(end_ms), "state": int(st)})
    return segments


def _state_at_ms(segments: list[dict[str, Any]], ms: int) -> int | None:
    if not segments:
        return None
    for s in segments:
        if s["start_ms"] <= ms < s["end_ms"]:
            return s["state"]
    return segments[-1]["state"]


def _interior_boundaries(segments: list[dict[str, Any]]) -> list[int]:
    if len(segments) <= 1:
        return []
    return [int(s["start_ms"]) for s in segments[1:]]


def _match_boundaries(
    human: list[int], auto: list[int], tol_ms: int = BOUNDARY_TOLERANCE_MS
) -> tuple[float, float, float, int, int]:
    if not human and not auto:
        return 1.0, 1.0, 1.0, 0, 0
    if not human:
        return 0.0, 1.0, 0.0, len(auto), 0
    if not auto:
        return 1.0, 0.0, 0.0, 0, len(human)

    pairs: list[tuple[int, int, int]] = []
    for hi, h in enumerate(human):
        for ai, a in enumerate(auto):
            d = abs(h - a)
            if d <= tol_ms:
                pairs.append((d, hi, ai))
    pairs.sort()
    used_h = [False] * len(human)
    used_a = [False] * len(auto)
    tp = 0
    for _, hi, ai in pairs:
        if not used_h[hi] and not used_a[ai]:
            used_h[hi] = True
            used_a[ai] = True
            tp += 1

    prec = tp / len(auto)
    rec = tp / len(human)
    f1 = (2.0 * prec * rec / (prec + rec)) if (prec + rec) > 0 else 0.0
    return prec, rec, f1, len(auto) - tp, len(human) - tp


def evaluate_segments(
    human_segments: list[dict[str, Any]],
    auto_segments: list[dict[str, Any]],
    duration_ms: int,
) -> dict[str, float | int]:
    total_ms = max(duration_ms, FRAME_MS)
    n_steps = max(1, total_ms // FRAME_MS)
    exact = 0.0
    weighted = 0.0
    valid = 0
    for i in range(n_steps):
        t_ms = i * FRAME_MS + FRAME_MS // 2
        h_st = _state_at_ms(human_segments, t_ms)
        if h_st is None:
            continue
        a_st = _state_at_ms(auto_segments, t_ms)
        w, cat = key_similarity(h_st, a_st)
        if cat == 0:
            exact += 1.0
        weighted += w
        valid += 1
    denom = max(1, valid)
    prec, rec, f1, fp, missed = _match_boundaries(
        _interior_boundaries(human_segments), _interior_boundaries(auto_segments)
    )
    return {
        "exact_acc": exact / denom,
        "weighted_acc": weighted / denom,
        "human_segs": len(human_segments),
        "auto_segs": len(auto_segments),
        "boundary_prec": prec,
        "boundary_rec": rec,
        "boundary_f1": f1,
        "fp_bounds": fp,
        "missed_bounds": missed,
    }


def aggregate_evals(piece_evals: list[dict[str, float | int]]) -> dict[str, float | int]:
    n = max(1, len(piece_evals))
    exact = sum(float(e["exact_acc"]) for e in piece_evals) / n
    wacc = sum(float(e["weighted_acc"]) for e in piece_evals) / n
    h_segs = sum(int(e["human_segs"]) for e in piece_evals)
    a_segs = sum(int(e["auto_segs"]) for e in piece_evals)
    bprec = sum(float(e["boundary_prec"]) for e in piece_evals) / n
    brec = sum(float(e["boundary_rec"]) for e in piece_evals) / n
    bf1 = sum(float(e["boundary_f1"]) for e in piece_evals) / n
    fp = sum(int(e["fp_bounds"]) for e in piece_evals)
    missed = sum(int(e["missed_bounds"]) for e in piece_evals)
    mean_ratio_err = (
        sum(abs(math.log(max(1, int(e["auto_segs"])) / max(1, int(e["human_segs"])))) for e in piece_evals) / n
    )
    beta2 = 0.8 * 0.8
    bf_beta = ((1.0 + beta2) * bprec * brec / (beta2 * bprec + brec)) if (bprec + brec) > 0 else 0.0
    global_ratio_err = abs(math.log(max(1, a_segs) / max(1, h_segs)))
    obj = 0.45 * wacc + 0.15 * exact + 0.35 * bf_beta - 0.10 * mean_ratio_err - 0.05 * global_ratio_err
    return {
        "count": len(piece_evals),
        "weighted_acc": wacc,
        "exact_acc": exact,
        "total_human_segs": h_segs,
        "total_auto_segs": a_segs,
        "seg_ratio": a_segs / max(1, h_segs),
        "mean_seg_ratio_err": mean_ratio_err,
        "boundary_prec": bprec,
        "boundary_rec": brec,
        "boundary_f1": bf1,
        "total_fp_bounds": fp,
        "total_missed_bounds": missed,
        "objective": obj,
    }


def tune_viterbi_on_val(
    val_outputs: list[tuple[np.ndarray, np.ndarray, dict[str, Any]]],
) -> tuple[dict[str, float], dict[str, float | int]]:
    """Grid-search Viterbi transition/boundary parameters on validation split only."""
    best_cfg = {
        "close_pen": 14.0,
        "distant_pen": 22.0,
        "boundary_alpha": 0.45,
        "home_bias": 0.15,
        "min_segment_ms": 5000,
        "brief_return_merge_ms": 16000,
    }
    best_agg: dict[str, float | int] = {"objective": -1e9}

    for close_pen in (8.0, 12.0, 16.0, 22.0, 30.0):
        for dist_mult in (1.4, 1.8):
            for b_alpha in (0.0, 0.35, 0.60):
                for h_bias in (0.0, 0.15, 0.30):
                    evals = []
                    for log_p, b_p, entry in val_outputs:
                        segs = viterbi_decode_neural(
                            log_p,
                            b_p,
                            int(entry["duration_ms"]),
                            home_state=entry.get("auto_home_state"),
                            close_pen=close_pen,
                            distant_pen=close_pen * dist_mult,
                            boundary_alpha=b_alpha,
                            home_bias=h_bias,
                        )
                        evals.append(evaluate_segments(entry["human_segments"], segs, int(entry["duration_ms"])))
                    agg = aggregate_evals(evals)
                    if float(agg["objective"]) > float(best_agg["objective"]):
                        best_agg = agg
                        best_cfg = {
                            "close_pen": close_pen,
                            "distant_pen": close_pen * dist_mult,
                            "boundary_alpha": b_alpha,
                            "home_bias": h_bias,
                            "min_segment_ms": 5000,
                            "brief_return_merge_ms": 16000,
                        }
    return best_cfg, best_agg


def format_agg_line(name: str, agg: dict[str, float | int]) -> str:
    return (
        f"{name:<18} | WAcc {agg['weighted_acc']*100:5.2f}% | Exact {agg['exact_acc']*100:5.2f}% | "
        f"Segs {agg['total_auto_segs']:3d}/{agg['total_human_segs']:<3d} ({agg['seg_ratio']:.2f}x) | "
        f"BPrec {agg['boundary_prec']*100:5.1f}% BRec {agg['boundary_rec']*100:5.1f}% BF1 {agg['boundary_f1']*100:5.1f}% | "
        f"FP={agg['total_fp_bounds']:3d}"
    )
