"""Quick sanity check: generates/verifies frozen splits, prints dataset statistics and Simple v2
test baseline, and runs a 1-batch forward/backward + binary export smoke test for both models.
"""

from __future__ import annotations

import tempfile
from pathlib import Path

import torch
import torch.nn as nn
import torch.nn.functional as F

from dataset import (
    ChromaTcnDataset,
    CqtSeqDataset,
    load_manifest,
    load_or_create_splits,
)
from metrics import aggregate_evals, evaluate_segments, format_agg_line, viterbi_decode_neural
from models import AriaChromaTcn, AriaCqtModel, export_tcn_binary


def main() -> None:
    here = Path(__file__).resolve().parent
    dataset_dir = here / "dataset"

    manifest = load_manifest(dataset_dir)
    splits = load_or_create_splits(dataset_dir, seed=42)
    tracks = manifest["tracks"]
    by_id = {t["id"]: t for t in tracks}

    total_hours = sum(int(t["duration_ms"]) for t in tracks) / 3_600_000.0
    composers = sorted({t["composer"] for t in tracks})
    works = sorted({(t["composer"], t["work_key"]) for t in tracks})
    era_counts: dict[str, int] = {}
    for t in tracks:
        era_counts[t["era_label"]] = era_counts.get(t["era_label"], 0) + 1

    print(f"Dataset summary: {len(tracks)} tracks | {total_hours:.1f} hours | {len(composers)} composers | {len(works)} works")
    print(f"Era breakdown  : {era_counts}")
    print(f"Composers      : {', '.join(composers)}")
    print(f"Work-grouped splits: train={len(splits['train'])}, val={len(splits['val'])}, test={len(splits['test'])}")

    # Verify strict zero work overlap between splits
    split_works = {
        k: {(by_id[i]["composer"], by_id[i]["work_key"]) for i in ids}
        for k, ids in splits.items()
    }
    assert split_works["train"].isdisjoint(split_works["val"]), "work leak train/val!"
    assert split_works["train"].isdisjoint(split_works["test"]), "work leak train/test!"
    assert split_works["val"].isdisjoint(split_works["test"]), "work leak val/test!"
    print("Split integrity: PASSED (zero work overlap across train/val/test)")

    test_entries = [by_id[i] for i in splits["test"]]
    simple_evals = [
        evaluate_segments(e["human_segments"], e["simple_v2_segments"], int(e["duration_ms"]))
        for e in test_entries
    ]
    simple_agg = aggregate_evals(simple_evals)
    print("\nBaseline on frozen held-out test split:")
    print(" ", format_agg_line("Simple v2 (DSP)", simple_agg))

    # Smoke-test Option 1 (TCN)
    sample_entries = [by_id[i] for i in splits["train"][:4]]
    ds1 = ChromaTcnDataset(dataset_dir, sample_entries, chunk_frames=128, augment=True, samples_per_track=1)
    b1 = ds1[0]
    m1 = AriaChromaTcn()
    kl1, bl1 = m1(b1["x"].unsqueeze(0))
    loss1 = nn.CrossEntropyLoss(ignore_index=-100)(kl1.reshape(-1, 24), b1["key"].unsqueeze(0).reshape(-1))
    loss1 = loss1 + 0.35 * F.binary_cross_entropy_with_logits(bl1, b1["boundary"].unsqueeze(0))
    loss1.backward()
    assert torch.isfinite(loss1)
    segs1 = viterbi_decode_neural(
        F.log_softmax(kl1, dim=-1).squeeze(0).detach().numpy(),
        torch.sigmoid(bl1).squeeze(0).detach().numpy(),
        duration_ms=32_000,
    )
    assert len(segs1) >= 1
    with tempfile.TemporaryDirectory() as tmp:
        export_tcn_binary(
            m1,
            Path(tmp) / "test.bin",
            {
                "close_pen": 14.0,
                "distant_pen": 22.0,
                "boundary_alpha": 0.45,
                "home_bias": 0.15,
                "min_segment_ms": 5000,
                "brief_return_merge_ms": 16000,
            },
        )
        assert (Path(tmp) / "test.bin").stat().st_size > 100_000

    # Smoke-test Option 2 (CQT)
    ds2 = CqtSeqDataset(dataset_dir, sample_entries, chunk_frames=128, augment=True, samples_per_track=1)
    b2 = ds2[0]
    m2 = AriaCqtModel()
    kl2, bl2, rl2 = m2(b2["x"].unsqueeze(0))
    loss2 = nn.CrossEntropyLoss(ignore_index=-100)(kl2.reshape(-1, 24), b2["key"].unsqueeze(0).reshape(-1))
    loss2 = loss2 + 0.35 * F.binary_cross_entropy_with_logits(bl2, b2["boundary"].unsqueeze(0))
    if (b2["chord_root"] != -100).any():
        loss2 = loss2 + 0.25 * nn.CrossEntropyLoss(ignore_index=-100)(
            rl2.reshape(-1, 12), b2["chord_root"].unsqueeze(0).reshape(-1)
        )
    loss2.backward()
    assert torch.isfinite(loss2)

    print(f"\nSmoke test PASSED! Option 1 TCN loss={loss1.item():.4f} | Option 2 CQT loss={loss2.item():.4f}")
    print(f"PyTorch {torch.__version__} | CUDA available: {torch.cuda.is_available()}")


if __name__ == "__main__":
    main()
