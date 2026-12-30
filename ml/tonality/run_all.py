"""One-command runner for the GPU machine: creates frozen splits, trains Option 1 (TCN) and
Option 2 (ONNX CQT), exports both models + golden vectors, and prints the 3-way test comparison.

Usage:
    python run_all.py
"""

from __future__ import annotations

import argparse
import json
import subprocess
import sys
from pathlib import Path

from dataset import load_or_create_splits
from metrics import format_agg_line


def run_step(cmd: list[str]) -> None:
    print("\n" + "=" * 78)
    print("RUNNING:", " ".join(cmd))
    print("=" * 78)
    subprocess.run(cmd, check=True)


def main() -> None:
    parser = argparse.ArgumentParser(description="Train and export Aria Option 1 & Option 2 tonality models")
    parser.add_argument("--dataset", type=str, default="dataset")
    parser.add_argument("--out", type=str, default="artifacts")
    parser.add_argument("--tcn-epochs", type=int, default=45)
    parser.add_argument("--cqt-epochs", type=int, default=50)
    parser.add_argument("--seed", type=int, default=42)
    args = parser.parse_args()

    here = Path(__file__).resolve().parent
    dataset_dir = (here / args.dataset) if not Path(args.dataset).is_absolute() else Path(args.dataset)
    out_dir = (here / args.out) if not Path(args.out).is_absolute() else Path(args.out)

    splits = load_or_create_splits(dataset_dir, seed=args.seed)
    print(
        f"Frozen work-grouped splits ready: "
        f"train={len(splits['train'])}, val={len(splits['val'])}, test={len(splits['test'])}"
    )

    py = sys.executable
    run_step(
        [
            py,
            str(here / "train_tcn.py"),
            "--dataset",
            str(dataset_dir),
            "--out",
            str(out_dir),
            "--epochs",
            str(args.tcn_epochs),
            "--seed",
            str(args.seed),
        ]
    )
    run_step(
        [
            py,
            str(here / "train_cqt.py"),
            "--dataset",
            str(dataset_dir),
            "--out",
            str(out_dir),
            "--epochs",
            str(args.cqt_epochs),
            "--seed",
            str(args.seed),
        ]
    )

    tcn_rep = json.loads((out_dir / "tcn_eval_report.json").read_text(encoding="utf-8"))
    cqt_rep = json.loads((out_dir / "cqt_eval_report.json").read_text(encoding="utf-8"))

    print("\n" + "=" * 78)
    print("FINAL 3-WAY HELD-OUT TEST COMPARISON (identical work-grouped test split)")
    print("=" * 78)
    print(" ", format_agg_line("Simple v2 (DSP)", tcn_rep["test_simple_v2"]))
    print(" ", format_agg_line("Option 1 (TCN)", tcn_rep["test_option1_tcn"]))
    print(" ", format_agg_line("Option 2 (CQT)", cqt_rep["test_option2_cqt"]))
    print("=" * 78)
    print(f"\nCopy the '{out_dir.name}/' folder back to your Aria machine at ml/tonality/artifacts/")
    print("Key files to bring back:")
    for fname in (
        "aria_tcn_v1.bin",
        "aria_tcn_v1.meta.json",
        "aria_tcn_v1_golden.json",
        "aria_cqt_v1.onnx",
        "aria_cqt_v1.meta.json",
        "aria_cqt_v1_golden.json",
        "tcn_eval_report.json",
        "cqt_eval_report.json",
    ):
        p = out_dir / fname
        if p.is_file():
            print(f"  - {fname:<28} ({p.stat().st_size / 1024:7.1f} KB)")


if __name__ == "__main__":
    main()
