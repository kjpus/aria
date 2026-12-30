"""Train Option 1: Pure-Rust Tiny TCN over split bass+treble chroma + RMS (`aria_tcn_v1.bin`).

Usage:
    python train_tcn.py --dataset dataset --out artifacts --epochs 45 --batch-size 24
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

from dataset import ChromaTcnDataset, load_manifest, load_or_create_splits, load_track_arrays
from metrics import (
    aggregate_evals,
    evaluate_segments,
    format_agg_line,
    tune_viterbi_on_val,
    viterbi_decode_neural,
)
from models import AriaChromaTcn, export_tcn_binary


def set_seed(seed: int) -> None:
    np.random.seed(seed)
    torch.manual_seed(seed)
    if torch.cuda.is_available():
        torch.cuda.manual_seed_all(seed)


@torch.no_grad()
def predict_tracks(
    model: AriaChromaTcn,
    dataset_dir: Path,
    entries: list[dict[str, Any]],
    device: torch.device,
) -> list[tuple[np.ndarray, np.ndarray, dict[str, Any]]]:
    model.eval()
    outputs = []
    for entry in entries:
        arr = load_track_arrays(dataset_dir, entry)
        x = torch.from_numpy(arr["chroma25"]).unsqueeze(0).to(device)
        key_logits, bnd_logits = model(x)
        log_probs = F.log_softmax(key_logits, dim=-1).squeeze(0).cpu().numpy()
        bnd_probs = torch.sigmoid(bnd_logits).squeeze(0).cpu().numpy()
        outputs.append((log_probs, bnd_probs, entry))
    return outputs


def eval_raw_frame_acc(outputs: list[tuple[np.ndarray, np.ndarray, dict[str, Any]]]) -> float:
    correct = 0
    total = 0
    for log_p, _, entry in outputs:
        pred = np.argmax(log_p, axis=-1)
        segs = entry["human_segments"]
        dur_ms = int(entry["duration_ms"])
        # Quick sample at native 4 Hz frames
        for i in range(len(pred)):
            t_ms = i * 250 + 125
            h_st = None
            for s in segs:
                if s["start_ms"] <= t_ms < s["end_ms"]:
                    h_st = s["state"]
                    break
            if h_st is None and segs and t_ms >= dur_ms - 250:
                h_st = segs[-1]["state"]
            if h_st is not None:
                if int(pred[i]) == int(h_st):
                    correct += 1
                total += 1
    return correct / max(1, total)


def main() -> None:
    parser = argparse.ArgumentParser(description="Train Aria Option 1 (Pure-Rust Tiny TCN)")
    parser.add_argument("--dataset", type=str, default="dataset")
    parser.add_argument("--out", type=str, default="artifacts")
    parser.add_argument("--epochs", type=int, default=45)
    parser.add_argument("--batch-size", type=int, default=24)
    parser.add_argument("--lr", type=float, default=1.5e-3)
    parser.add_argument("--channels", type=int, default=64)
    parser.add_argument("--chunk-frames", type=int, default=512)
    parser.add_argument("--samples-per-track", type=int, default=8)
    parser.add_argument("--seed", type=int, default=42)
    args = parser.parse_args()

    set_seed(args.seed)
    device = torch.device("cuda" if torch.cuda.is_available() else "cpu")
    print(f"[Option 1 TCN] Using device: {device}" + (f" ({torch.cuda.get_device_name(0)})" if device.type == "cuda" else ""))

    dataset_dir = Path(args.dataset)
    out_dir = Path(args.out)
    out_dir.mkdir(parents=True, exist_ok=True)

    manifest = load_manifest(dataset_dir)
    splits = load_or_create_splits(dataset_dir, seed=args.seed)
    by_id = {t["id"]: t for t in manifest["tracks"]}

    train_entries = [by_id[i] for i in splits["train"] if i in by_id]
    val_entries = [by_id[i] for i in splits["val"] if i in by_id]
    test_entries = [by_id[i] for i in splits["test"] if i in by_id]
    print(f"[Option 1 TCN] Split sizes: train={len(train_entries)}, val={len(val_entries)}, test={len(test_entries)}")

    train_ds = ChromaTcnDataset(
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

    model = AriaChromaTcn(in_dim=25, channels=args.channels).to(device)
    n_params = sum(p.numel() for p in model.parameters())
    print(f"[Option 1 TCN] Parameters: {n_params:,} (~{n_params * 4 / 1024:.1f} KB f32)")

    optimizer = torch.optim.AdamW(model.parameters(), lr=args.lr, weight_decay=2e-4)
    scheduler = torch.optim.lr_scheduler.CosineAnnealingLR(optimizer, T_max=args.epochs, eta_min=5e-5)
    key_criterion = nn.CrossEntropyLoss(ignore_index=-100, label_smoothing=0.05)
    # Boundaries are sparse (~2-4% of frames), so weight positive boundary frames higher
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
            mask = batch["mask"].to(device, non_blocking=True)

            optimizer.zero_grad(set_to_none=True)
            with torch.amp.autocast("cuda", enabled=use_amp):
                key_logits, bnd_logits = model(x)
                loss_key = key_criterion(key_logits.reshape(-1, 24), y_key.reshape(-1))
                raw_bnd = bnd_criterion(bnd_logits, y_bnd)
                loss_bnd = (raw_bnd * mask).sum() / mask.sum().clamp_min(1.0)
                loss = loss_key + 0.35 * loss_bnd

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
            val_frame_acc = eval_raw_frame_acc(val_out)
            # Also score quick decoded Viterbi MIREX accuracy on val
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
                f"val raw_exact {val_frame_acc*100:5.2f}% | val WAcc {val_agg['weighted_acc']*100:5.2f}% | "
                f"val BF1 {val_agg['boundary_f1']*100:5.1f}% | obj {score:.4f}{marker}"
            )

    print(f"[Option 1 TCN] Training completed in {time.time() - t0:.1f}s.")
    if best_state is not None:
        model.load_state_dict(best_state)
    model.eval()

    # Calibrate Viterbi decoding parameters on validation split only
    val_out = predict_tracks(model, dataset_dir, val_entries, device)
    viterbi_cfg, val_tuned_agg = tune_viterbi_on_val(val_out)
    print(f"[Option 1 TCN] Calibrated Viterbi config (val): {viterbi_cfg}")
    print("  Val  :", format_agg_line("Option 1 TCN", val_tuned_agg))

    # Evaluate on frozen held-out TEST split vs Simple v2 baseline
    test_out = predict_tracks(model, dataset_dir, test_entries, device)
    simple_test_evals = [
        evaluate_segments(e["human_segments"], e["simple_v2_segments"], int(e["duration_ms"]))
        for e in test_entries
    ]
    tcn_test_evals = []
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
        tcn_test_evals.append(evaluate_segments(e["human_segments"], segs, int(e["duration_ms"])))

    simple_agg = aggregate_evals(simple_test_evals)
    tcn_agg = aggregate_evals(tcn_test_evals)

    print("\n=== HELD-OUT TEST COMPARISON (Option 1 TCN vs Simple v2) ===")
    print(" ", format_agg_line("Simple v2", simple_agg))
    print(" ", format_agg_line("Option 1 TCN", tcn_agg))

    # Export binary weights + PyTorch checkpoint + golden parity vector + eval report
    bin_path = out_dir / "aria_tcn_v1.bin"
    export_tcn_binary(model, bin_path, viterbi_cfg)
    torch.save({"state_dict": model.state_dict(), "viterbi_cfg": viterbi_cfg, "args": vars(args)}, out_dir / "aria_tcn_v1.pt")

    # Save deterministic golden input/output vector for Rust parity unit test
    model_cpu = model.cpu().eval()
    rng = np.random.default_rng(12345)
    sample_x = rng.uniform(0.0, 1.0, size=(1, 32, 25)).astype(np.float32)
    with torch.no_grad():
        kl, bl = model_cpu(torch.from_numpy(sample_x))
        k_lp = F.log_softmax(kl, dim=-1).squeeze(0).numpy()
        b_p = torch.sigmoid(bl).squeeze(0).numpy()
    with (out_dir / "aria_tcn_v1_golden.json").open("w", encoding="utf-8") as f:
        json.dump(
            {
                "input_shape": [32, 25],
                "input": sample_x.squeeze(0).tolist(),
                "expected_key_log_probs": k_lp.tolist(),
                "expected_boundary_probs": b_p.tolist(),
            },
            f,
        )

    with (out_dir / "tcn_eval_report.json").open("w", encoding="utf-8") as f:
        json.dump(
            {
                "viterbi_cfg": viterbi_cfg,
                "val_agg": val_tuned_agg,
                "test_simple_v2": simple_agg,
                "test_option1_tcn": tcn_agg,
                "n_params": n_params,
                "bin_size_bytes": bin_path.stat().st_size,
            },
            f,
            indent=2,
        )

    print(f"\n[Option 1 TCN] Exported {bin_path} ({bin_path.stat().st_size / 1024:.1f} KB)")


if __name__ == "__main__":
    main()
