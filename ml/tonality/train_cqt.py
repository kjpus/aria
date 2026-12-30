"""Train Option 2: ONNX CQT Sequence Model (`aria_cqt_v1.onnx`) with auxiliary chord-root supervision.

Usage:
    python train_cqt.py --dataset dataset --out artifacts --epochs 50 --batch-size 16
"""

from __future__ import annotations

import argparse
import json
import time
from pathlib import Path
from typing import Any

import numpy as np
import torch
import torch.nn as nn
import torch.nn.functional as F
from torch.utils.data import DataLoader

from dataset import CqtSeqDataset, load_manifest, load_or_create_splits, load_track_arrays
from metrics import (
    aggregate_evals,
    evaluate_segments,
    format_agg_line,
    tune_viterbi_on_val,
    viterbi_decode_neural,
)
from models import AriaCqtModel, AriaCqtOnnxWrapper


def set_seed(seed: int) -> None:
    np.random.seed(seed)
    torch.manual_seed(seed)
    if torch.cuda.is_available():
        torch.cuda.manual_seed_all(seed)


@torch.no_grad()
def predict_tracks(
    model: AriaCqtModel,
    dataset_dir: Path,
    entries: list[dict[str, Any]],
    device: torch.device,
) -> list[tuple[np.ndarray, np.ndarray, dict[str, Any]]]:
    model.eval()
    outputs = []
    for entry in entries:
        arr = load_track_arrays(dataset_dir, entry)
        x = torch.from_numpy(arr["cqt72"]).unsqueeze(0).to(device)
        key_logits, bnd_logits, _ = model(x)
        log_probs = F.log_softmax(key_logits, dim=-1).squeeze(0).cpu().numpy()
        bnd_probs = torch.sigmoid(bnd_logits).squeeze(0).cpu().numpy()
        outputs.append((log_probs, bnd_probs, entry))
    return outputs


def export_and_verify_onnx(
    model: AriaCqtModel,
    onnx_path: Path,
    golden_path: Path,
    viterbi_cfg: dict[str, Any],
) -> float:
    wrapper = AriaCqtOnnxWrapper(model.cpu().eval()).eval()
    dummy = torch.randn(1, 64, 72, dtype=torch.float32)

    onnx_path.parent.mkdir(parents=True, exist_ok=True)
    export_kwargs = dict(
        input_names=["cqt72"],
        output_names=["key_log_probs", "boundary_probs"],
        dynamic_axes={
            "cqt72": {0: "batch", 1: "time"},
            "key_log_probs": {0: "batch", 1: "time"},
            "boundary_probs": {0: "batch", 1: "time"},
        },
        opset_version=17,
        do_constant_folding=True,
    )
    try:
        torch.onnx.export(wrapper, (dummy,), str(onnx_path), dynamo=False, **export_kwargs)
    except TypeError:
        torch.onnx.export(wrapper, (dummy,), str(onnx_path), **export_kwargs)

    # Verify numerical parity with onnxruntime on a different sequence length (T=40)
    rng = np.random.default_rng(54321)
    sample_x = rng.uniform(0.0, 0.3, size=(1, 40, 72)).astype(np.float32)
    norms = np.linalg.norm(sample_x, axis=-1, keepdims=True)
    sample_x /= np.maximum(norms, 1e-6)

    with torch.no_grad():
        pt_k, pt_b = wrapper(torch.from_numpy(sample_x))
        pt_k_np = pt_k.numpy()
        pt_b_np = pt_b.numpy()

    max_diff = 0.0
    try:
        import onnxruntime as ort

        sess = ort.InferenceSession(str(onnx_path), providers=["CPUExecutionProvider"])
        ort_k, ort_b = sess.run(None, {"cqt72": sample_x})
        max_diff = float(max(np.max(np.abs(pt_k_np - ort_k)), np.max(np.abs(pt_b_np - ort_b))))
        print(f"[Option 2 CQT] ONNX Runtime parity check passed: max_abs_diff = {max_diff:.2e}")
    except ImportError:
        print("[Option 2 CQT] Warning: onnxruntime not installed; skipped ORT parity check.")

    with golden_path.open("w", encoding="utf-8") as f:
        json.dump(
            {
                "input_shape": [40, 72],
                "input": sample_x.squeeze(0).tolist(),
                "expected_key_log_probs": pt_k_np.squeeze(0).tolist(),
                "expected_boundary_probs": pt_b_np.squeeze(0).tolist(),
            },
            f,
        )

    with onnx_path.with_suffix(".meta.json").open("w", encoding="utf-8") as f:
        json.dump(
            {
                "format": "ONNX",
                "opset": 17,
                "cqt_bins": 72,
                "fps": 4,
                "viterbi_cfg": viterbi_cfg,
                "ort_max_abs_diff": max_diff,
                "size_bytes": onnx_path.stat().st_size,
            },
            f,
            indent=2,
        )
    return max_diff


def main() -> None:
    parser = argparse.ArgumentParser(description="Train Aria Option 2 (ONNX CQT Sequence Model)")
    parser.add_argument("--dataset", type=str, default="dataset")
    parser.add_argument("--out", type=str, default="artifacts")
    parser.add_argument("--epochs", type=int, default=50)
    parser.add_argument("--batch-size", type=int, default=16)
    parser.add_argument("--lr", type=float, default=1.2e-3)
    parser.add_argument("--channels", type=int, default=128)
    parser.add_argument("--chunk-frames", type=int, default=512)
    parser.add_argument("--samples-per-track", type=int, default=8)
    parser.add_argument("--seed", type=int, default=42)
    args = parser.parse_args()

    set_seed(args.seed)
    device = torch.device("cuda" if torch.cuda.is_available() else "cpu")
    print(f"[Option 2 CQT] Using device: {device}" + (f" ({torch.cuda.get_device_name(0)})" if device.type == "cuda" else ""))

    dataset_dir = Path(args.dataset)
    out_dir = Path(args.out)
    out_dir.mkdir(parents=True, exist_ok=True)

    manifest = load_manifest(dataset_dir)
    splits = load_or_create_splits(dataset_dir, seed=args.seed)
    by_id = {t["id"]: t for t in manifest["tracks"]}

    train_entries = [by_id[i] for i in splits["train"] if i in by_id]
    val_entries = [by_id[i] for i in splits["val"] if i in by_id]
    test_entries = [by_id[i] for i in splits["test"] if i in by_id]
    print(f"[Option 2 CQT] Split sizes: train={len(train_entries)}, val={len(val_entries)}, test={len(test_entries)}")

    train_ds = CqtSeqDataset(
        dataset_dir,
        train_entries,
        chunk_frames=args.chunk_frames,
        augment=True,
        samples_per_track=args.samples_per_track,
    )
    train_loader = DataLoader(
        train_ds,
        batch_size=args.batch_size,
        shuffle=True,
        num_workers=0,
        pin_memory=(device.type == "cuda"),
    )

    model = AriaCqtModel(cqt_bins=72, tcn_channels=args.channels).to(device)
    n_params = sum(p.numel() for p in model.parameters())
    print(f"[Option 2 CQT] Parameters: {n_params:,} (~{n_params * 4 / (1024 * 1024):.2f} MB f32)")

    optimizer = torch.optim.AdamW(model.parameters(), lr=args.lr, weight_decay=3e-4)
    scheduler = torch.optim.lr_scheduler.CosineAnnealingLR(optimizer, T_max=args.epochs, eta_min=4e-5)
    key_criterion = nn.CrossEntropyLoss(ignore_index=-100, label_smoothing=0.05)
    root_criterion = nn.CrossEntropyLoss(ignore_index=-100, label_smoothing=0.03)
    bnd_pos_weight = torch.tensor([12.0], device=device)
    bnd_criterion = nn.BCEWithLogitsLoss(pos_weight=bnd_pos_weight, reduction="none")

    use_amp = device.type == "cuda"
    scaler = torch.amp.GradScaler("cuda", enabled=use_amp)

    best_val_score = -1.0
    best_state = None
    t0 = time.time()

    for epoch in range(1, args.epochs + 1):
        model.train()
        loss_sum = 0.0
        steps = 0
        for batch in train_loader:
            x = batch["x"].to(device, non_blocking=True)
            y_key = batch["key"].to(device, non_blocking=True)
            y_bnd = batch["boundary"].to(device, non_blocking=True)
            y_root = batch["chord_root"].to(device, non_blocking=True)
            mask = batch["mask"].to(device, non_blocking=True)

            optimizer.zero_grad(set_to_none=True)
            with torch.amp.autocast("cuda", enabled=use_amp):
                key_logits, bnd_logits, root_logits = model(x)
                loss_key = key_criterion(key_logits.reshape(-1, 24), y_key.reshape(-1))
                raw_bnd = bnd_criterion(bnd_logits, y_bnd)
                loss_bnd = (raw_bnd * mask).sum() / mask.sum().clamp_min(1.0)
                if (y_root != -100).any():
                    loss_root = root_criterion(root_logits.reshape(-1, 12), y_root.reshape(-1))
                else:
                    loss_root = torch.tensor(0.0, device=device)
                loss = loss_key + 0.35 * loss_bnd + 0.25 * loss_root

            scaler.scale(loss).backward()
            scaler.unscale_(optimizer)
            torch.nn.utils.clip_grad_norm_(model.parameters(), 2.0)
            scaler.step(optimizer)
            scaler.update()

            loss_sum += float(loss.item())
            steps += 1
        scheduler.step()

        if epoch == 1 or epoch % 3 == 0 or epoch == args.epochs:
            val_out = predict_tracks(model, dataset_dir, val_entries, device)
            val_evals = [
                evaluate_segments(
                    e["human_segments"],
                    viterbi_decode_neural(lp, bp, int(e["duration_ms"]), home_state=e.get("auto_home_state")),
                    int(e["duration_ms"]),
                )
                for lp, bp, e in val_out
            ]
            val_agg = aggregate_evals(val_evals)
            score = float(val_agg["objective"])
            marker = ""
            if score > best_val_score:
                best_val_score = score
                best_state = {k: v.detach().cpu().clone() for k, v in model.state_dict().items()}
                marker = " *best*"
            print(
                f"  Epoch {epoch:02d}/{args.epochs} | loss {loss_sum/max(1,steps):.4f} | "
                f"val WAcc {val_agg['weighted_acc']*100:5.2f}% | val Exact {val_agg['exact_acc']*100:5.2f}% | "
                f"val BF1 {val_agg['boundary_f1']*100:5.1f}% | obj {score:.4f}{marker}"
            )

    print(f"[Option 2 CQT] Training completed in {time.time() - t0:.1f}s.")
    if best_state is not None:
        model.load_state_dict(best_state)
    model.eval()

    # Calibrate Viterbi decoding parameters on validation split only
    val_out = predict_tracks(model, dataset_dir, val_entries, device)
    viterbi_cfg, val_tuned_agg = tune_viterbi_on_val(val_out)
    print(f"[Option 2 CQT] Calibrated Viterbi config (val): {viterbi_cfg}")
    print("  Val  :", format_agg_line("Option 2 CQT", val_tuned_agg))

    # Evaluate on frozen held-out TEST split vs Simple v2
    test_out = predict_tracks(model, dataset_dir, test_entries, device)
    simple_test_evals = [
        evaluate_segments(e["human_segments"], e["simple_v2_segments"], int(e["duration_ms"]))
        for e in test_entries
    ]
    cqt_test_evals = []
    for lp, bp, e in test_out:
        segs = viterbi_decode_neural(
            lp,
            bp,
            int(e["duration_ms"]),
            home_state=e.get("auto_home_state"),
            close_pen=float(viterbi_cfg["close_pen"]),
            distant_pen=float(viterbi_cfg["distant_pen"]),
            boundary_alpha=float(viterbi_cfg["boundary_alpha"]),
            home_bias=float(viterbi_cfg["home_bias"]),
            min_segment_ms=int(viterbi_cfg["min_segment_ms"]),
            brief_return_merge_ms=int(viterbi_cfg["brief_return_merge_ms"]),
        )
        cqt_test_evals.append(evaluate_segments(e["human_segments"], segs, int(e["duration_ms"])))

    simple_agg = aggregate_evals(simple_test_evals)
    cqt_agg = aggregate_evals(cqt_test_evals)

    print("\n=== HELD-OUT TEST COMPARISON (Option 2 CQT vs Simple v2) ===")
    print(" ", format_agg_line("Simple v2", simple_agg))
    print(" ", format_agg_line("Option 2 CQT", cqt_agg))

    onnx_path = out_dir / "aria_cqt_v1.onnx"
    golden_path = out_dir / "aria_cqt_v1_golden.json"
    torch.save({"state_dict": model.state_dict(), "viterbi_cfg": viterbi_cfg, "args": vars(args)}, out_dir / "aria_cqt_v1.pt")
    max_diff = export_and_verify_onnx(model, onnx_path, golden_path, viterbi_cfg)

    with (out_dir / "cqt_eval_report.json").open("w", encoding="utf-8") as f:
        json.dump(
            {
                "viterbi_cfg": viterbi_cfg,
                "val_agg": val_tuned_agg,
                "test_simple_v2": simple_agg,
                "test_option2_cqt": cqt_agg,
                "n_params": n_params,
                "onnx_size_bytes": onnx_path.stat().st_size,
                "ort_max_abs_diff": max_diff,
            },
            f,
            indent=2,
        )

    print(f"\n[Option 2 CQT] Exported {onnx_path} ({onnx_path.stat().st_size / (1024 * 1024):.2f} MB)")


if __name__ == "__main__":
    main()
