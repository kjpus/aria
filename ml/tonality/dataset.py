"""Dataset loading, strict work-grouped train/val/test splitting, and pitch-shift augmentations
for Aria Option 1 (Pure-Rust Tiny TCN on split bass/treble chroma) and Option 2 (ONNX CQT sequence model).
"""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any

import numpy as np
import torch
from torch.utils.data import Dataset


def load_manifest(dataset_dir: str | Path) -> dict[str, Any]:
    manifest_path = Path(dataset_dir) / "manifest.json"
    with manifest_path.open("r", encoding="utf-8") as f:
        return json.load(f)


def make_work_grouped_splits(
    dataset_dir: str | Path,
    out_path: str | Path | None = None,
    seed: int = 42,
    val_ratio: float = 0.15,
    test_ratio: float = 0.15,
) -> dict[str, list[str]]:
    """Create deterministic train/val/test splits grouped strictly by (composer, work_key)
    and stratified by era so different movements/recordings of the same work never leak.
    """
    dataset_dir = Path(dataset_dir)
    manifest = load_manifest(dataset_dir)
    tracks = manifest["tracks"]

    # Group track IDs by (era_id, composer, work_key)
    by_era_work: dict[int, dict[str, list[str]]] = {}
    for tr in tracks:
        era = int(tr["era_id"])
        work_group = f"{tr['composer']}::{tr['work_key']}"
        by_era_work.setdefault(era, {}).setdefault(work_group, []).append(tr["id"])

    rng = np.random.default_rng(seed)
    splits: dict[str, list[str]] = {"train": [], "val": [], "test": []}

    for era in sorted(by_era_work.keys()):
        groups = sorted(by_era_work[era].keys())
        rng.shuffle(groups)
        n_groups = len(groups)
        n_test = max(1, round(n_groups * test_ratio)) if n_groups >= 5 else (1 if n_groups >= 3 else 0)
        n_val = max(1, round(n_groups * val_ratio)) if n_groups >= 4 else (1 if n_groups >= 2 else 0)

        test_groups = groups[:n_test]
        val_groups = groups[n_test : n_test + n_val]
        train_groups = groups[n_test + n_val :]

        for g in train_groups:
            splits["train"].extend(by_era_work[era][g])
        for g in val_groups:
            splits["val"].extend(by_era_work[era][g])
        for g in test_groups:
            splits["test"].extend(by_era_work[era][g])

    for k in splits:
        splits[k].sort()

    target = Path(out_path) if out_path else dataset_dir / "splits.json"
    with target.open("w", encoding="utf-8") as f:
        json.dump(splits, f, indent=2)
    return splits


def load_or_create_splits(dataset_dir: str | Path, seed: int = 42) -> dict[str, list[str]]:
    splits_path = Path(dataset_dir) / "splits.json"
    if splits_path.is_file():
        with splits_path.open("r", encoding="utf-8") as f:
            return json.load(f)
    return make_work_grouped_splits(dataset_dir, splits_path, seed=seed)


def load_track_arrays(dataset_dir: str | Path, entry: dict[str, Any]) -> dict[str, np.ndarray]:
    tdir = Path(dataset_dir) / "tracks" / entry["id"]
    n_frames = int(entry["num_frames"])
    chroma25 = np.fromfile(tdir / "chroma25.f32", dtype="<f4").reshape(n_frames, 25)
    cqt72 = np.fromfile(tdir / "cqt72.f32", dtype="<f4").reshape(n_frames, 72)
    labels = np.fromfile(tdir / "labels.u8", dtype=np.uint8).reshape(n_frames, 3)
    return {
        "chroma25": chroma25,
        "cqt72": cqt72,
        "key": labels[:, 0].astype(np.int64),
        "boundary": labels[:, 1].astype(np.float32),
        "chord_root": labels[:, 2].astype(np.int64),
    }


def shift_key_labels(keys: np.ndarray, semitones: int) -> np.ndarray:
    out = np.full_like(keys, -100)
    valid_maj = (keys >= 0) & (keys < 12)
    valid_min = (keys >= 12) & (keys < 24)
    out[valid_maj] = (keys[valid_maj] + semitones) % 12
    out[valid_min] = 12 + ((keys[valid_min] - 12 + semitones) % 12)
    return out


def shift_chord_roots(roots: np.ndarray, semitones: int) -> np.ndarray:
    out = np.full_like(roots, -100)
    valid = (roots >= 0) & (roots < 12)
    out[valid] = (roots[valid] + semitones) % 12
    return out


class ChromaTcnDataset(Dataset):
    """Option 1 dataset: [T, 25] split bass+treble chroma + log-RMS with 12x pitch-shift augmentation."""

    def __init__(
        self,
        dataset_dir: str | Path,
        entries: list[dict[str, Any]],
        chunk_frames: int = 512,
        augment: bool = True,
        samples_per_track: int = 6,
    ):
        self.dataset_dir = Path(dataset_dir)
        self.entries = entries
        self.chunk_frames = chunk_frames
        self.augment = augment
        self.samples_per_track = samples_per_track if augment else 1
        self.cache = [load_track_arrays(self.dataset_dir, e) for e in entries]

    def __len__(self) -> int:
        return len(self.entries) * self.samples_per_track

    def __getitem__(self, idx: int) -> dict[str, torch.Tensor]:
        track_idx = idx % len(self.entries)
        arr = self.cache[track_idx]
        x = arr["chroma25"]
        y_key = arr["key"]
        y_bnd = arr["boundary"]
        t_len = x.shape[0]

        if self.augment:
            if t_len > self.chunk_frames:
                start = int(np.random.randint(0, t_len - self.chunk_frames + 1))
                end = start + self.chunk_frames
                x_c = x[start:end].copy()
                k_c = y_key[start:end].copy()
                b_c = y_bnd[start:end].copy()
                valid_len = self.chunk_frames
            else:
                x_c = np.zeros((self.chunk_frames, 25), dtype=np.float32)
                k_c = np.full((self.chunk_frames,), 255, dtype=np.int64)
                b_c = np.zeros((self.chunk_frames,), dtype=np.float32)
                x_c[:t_len] = x
                k_c[:t_len] = y_key
                b_c[:t_len] = y_bnd
                valid_len = t_len

            # Exact 12x circular semitone transposition
            shift = int(np.random.randint(0, 12))
            if shift != 0:
                x_c[:, 0:12] = np.roll(x_c[:, 0:12], shift, axis=1)
                x_c[:, 12:24] = np.roll(x_c[:, 12:24], shift, axis=1)
            k_out = shift_key_labels(k_c, shift)

            # Mild acoustic robustness jitter
            if np.random.rand() < 0.7:
                noise = np.random.normal(0.0, 0.015, size=(valid_len, 24)).astype(np.float32)
                x_c[:valid_len, :24] = np.clip(x_c[:valid_len, :24] + noise, 0.0, 2.0)
                # Re-normalize non-silent bass/upper halves
                for sl in (slice(0, 12), slice(12, 24)):
                    norms = np.linalg.norm(x_c[:valid_len, sl], axis=1, keepdims=True)
                    nz = norms[:, 0] > 1e-5
                    x_c[:valid_len, sl][nz] /= norms[nz]
            # Occasional bass dropout (simulates solo violin / high-register passages)
            if np.random.rand() < 0.08:
                x_c[:valid_len, 0:12] *= float(np.random.uniform(0.0, 0.35))
            # Mild RMS gain jitter
            x_c[:valid_len, 24] = np.clip(
                x_c[:valid_len, 24] * float(np.random.uniform(0.85, 1.15)), 0.0, 1.5
            )
            mask = np.zeros((self.chunk_frames,), dtype=np.float32)
            mask[:valid_len] = 1.0
        else:
            x_c = x.copy()
            k_out = shift_key_labels(y_key, 0)
            b_c = y_bnd.copy()
            mask = np.ones((t_len,), dtype=np.float32)

        return {
            "x": torch.from_numpy(x_c),  # [T, 25]
            "key": torch.from_numpy(k_out),  # [T]
            "boundary": torch.from_numpy(b_c),  # [T]
            "mask": torch.from_numpy(mask),  # [T]
        }


class CqtSeqDataset(Dataset):
    """Option 2 dataset: [T, 72] 6-octave log-CQT with pitch-shift, spectral tilt, and SpecAugment."""

    def __init__(
        self,
        dataset_dir: str | Path,
        entries: list[dict[str, Any]],
        chunk_frames: int = 512,
        augment: bool = True,
        samples_per_track: int = 6,
    ):
        self.dataset_dir = Path(dataset_dir)
        self.entries = entries
        self.chunk_frames = chunk_frames
        self.augment = augment
        self.samples_per_track = samples_per_track if augment else 1
        self.cache = [load_track_arrays(self.dataset_dir, e) for e in entries]
        self._freq_axis = np.linspace(-1.0, 1.0, 72, dtype=np.float32)

    def __len__(self) -> int:
        return len(self.entries) * self.samples_per_track

    def __getitem__(self, idx: int) -> dict[str, torch.Tensor]:
        track_idx = idx % len(self.entries)
        arr = self.cache[track_idx]
        x = arr["cqt72"]
        y_key = arr["key"]
        y_bnd = arr["boundary"]
        y_root = arr["chord_root"]
        t_len = x.shape[0]

        if self.augment:
            if t_len > self.chunk_frames:
                start = int(np.random.randint(0, t_len - self.chunk_frames + 1))
                end = start + self.chunk_frames
                x_c = x[start:end].copy()
                k_c = y_key[start:end].copy()
                b_c = y_bnd[start:end].copy()
                r_c = y_root[start:end].copy()
                valid_len = self.chunk_frames
            else:
                x_c = np.zeros((self.chunk_frames, 72), dtype=np.float32)
                k_c = np.full((self.chunk_frames,), 255, dtype=np.int64)
                b_c = np.zeros((self.chunk_frames,), dtype=np.float32)
                r_c = np.full((self.chunk_frames,), 255, dtype=np.int64)
                x_c[:t_len] = x
                k_c[:t_len] = y_key
                b_c[:t_len] = y_bnd
                r_c[:t_len] = y_root
                valid_len = t_len

            # Pitch-shift along 72-bin CQT axis (±5 semitones)
            shift = int(np.random.randint(-5, 6))
            if shift > 0:
                shifted = np.zeros_like(x_c)
                shifted[:, shift:] = x_c[:, :-shift]
                x_c = shifted
            elif shift < 0:
                shifted = np.zeros_like(x_c)
                shifted[:, :shift] = x_c[:, -shift:]
                x_c = shifted

            k_out = shift_key_labels(k_c, shift)
            r_out = shift_chord_roots(r_c, shift)

            # Spectral tilt / EQ augmentation (bridges solo piano <-> quartet <-> orchestra)
            if np.random.rand() < 0.7:
                tilt = float(np.random.uniform(-0.28, 0.28))
                eq = np.exp(tilt * self._freq_axis)[None, :]
                x_c[:valid_len] *= eq

            # Mild Gaussian noise
            if np.random.rand() < 0.6:
                x_c[:valid_len] = np.clip(
                    x_c[:valid_len] + np.random.normal(0.0, 0.012, size=(valid_len, 72)).astype(np.float32),
                    0.0,
                    2.0,
                )

            # Light SpecAugment (frequency & short time masking)
            if np.random.rand() < 0.45:
                f_w = int(np.random.randint(1, 5))
                f_0 = int(np.random.randint(0, 72 - f_w))
                x_c[:valid_len, f_0 : f_0 + f_w] = 0.0
            if np.random.rand() < 0.35 and valid_len > 16:
                t_w = int(np.random.randint(2, 9))
                t_0 = int(np.random.randint(0, valid_len - t_w))
                x_c[t_0 : t_0 + t_w, :] = 0.0

            # Re-normalize non-silent frames to unit L2 norm
            norms = np.linalg.norm(x_c[:valid_len], axis=1, keepdims=True)
            nz = norms[:, 0] > 1e-5
            x_c[:valid_len][nz] /= norms[nz]

            mask = np.zeros((self.chunk_frames,), dtype=np.float32)
            mask[:valid_len] = 1.0
        else:
            x_c = x.copy()
            k_out = shift_key_labels(y_key, 0)
            b_c = y_bnd.copy()
            r_out = shift_chord_roots(y_root, 0)
            mask = np.ones((t_len,), dtype=np.float32)

        return {
            "x": torch.from_numpy(x_c),  # [T, 72]
            "key": torch.from_numpy(k_out),  # [T]
            "boundary": torch.from_numpy(b_c),  # [T]
            "chord_root": torch.from_numpy(r_out),  # [T]
            "mask": torch.from_numpy(mask),  # [T]
        }
