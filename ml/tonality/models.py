"""PyTorch architectures for Aria Option 1 (Pure-Rust Tiny TCN) and Option 2 (ONNX CQT Sequence Model)."""

from __future__ import annotations

import json
import struct
from pathlib import Path
from typing import Any

import torch
import torch.nn as nn
import torch.nn.functional as F


class ResidualDilatedBlock1D(nn.Module):
    def __init__(self, channels: int, dilation: int, groups: int = 8, dropout: float = 0.15):
        super().__init__()
        self.conv1 = nn.Conv1d(channels, channels, kernel_size=3, padding=dilation, dilation=dilation)
        self.gn1 = nn.GroupNorm(groups, channels)
        self.conv2 = nn.Conv1d(channels, channels, kernel_size=3, padding=dilation, dilation=dilation)
        self.gn2 = nn.GroupNorm(groups, channels)
        self.drop = nn.Dropout(dropout)

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        h = self.drop(F.gelu(self.gn1(self.conv1(x))))
        h = self.drop(F.gelu(self.gn2(self.conv2(h))))
        return x + h


class AriaChromaTcn(nn.Module):
    """Option 1: Lightweight pure-Rust-friendly dilated 1D-TCN over [B, T, 25] split chroma + RMS.

    Uses only Conv1d, GroupNorm, GELU, and residual addition so pure-Rust inference in
    `crates/playback/src/tonality_tcn.rs` is ~150 lines with exact numerical parity.
    """

    def __init__(
        self,
        in_dim: int = 25,
        channels: int = 64,
        dilations: tuple[int, ...] = (1, 2, 4, 8, 16),
        groups: int = 8,
        dropout: float = 0.15,
    ):
        super().__init__()
        self.in_dim = in_dim
        self.channels = channels
        self.dilations = dilations
        self.groups = groups

        self.in_proj = nn.Conv1d(in_dim, channels, kernel_size=1)
        self.blocks = nn.ModuleList(
            [ResidualDilatedBlock1D(channels, d, groups=groups, dropout=dropout) for d in dilations]
        )
        self.key_head = nn.Conv1d(channels, 24, kernel_size=1)
        self.boundary_head = nn.Conv1d(channels, 1, kernel_size=1)

    def forward(self, x: torch.Tensor) -> tuple[torch.Tensor, torch.Tensor]:
        # x: [B, T, 25] -> [B, 25, T]
        h = self.in_proj(x.transpose(1, 2))
        for blk in self.blocks:
            h = blk(h)
        key_logits = self.key_head(h).transpose(1, 2)  # [B, T, 24]
        boundary_logits = self.boundary_head(h).squeeze(1)  # [B, T]
        return key_logits, boundary_logits


def export_tcn_binary(
    model: AriaChromaTcn,
    out_bin: str | Path,
    viterbi_cfg: dict[str, Any],
) -> None:
    """Export AriaChromaTcn weights to a compact little-endian binary format (`ATCN` v1)
    directly readable by pure Rust with zero ML runtime dependencies.

    Header layout (little-endian):
      - magic: 4 bytes b"ATCN"
      - version: u32 (1)
      - in_dim, channels, num_blocks, groups: 4 x u32
      - dilations: num_blocks x u32
      - viterbi_cfg: 6 x f32 (close_pen, distant_pen, boundary_alpha, home_bias, min_segment_ms, brief_return_merge_ms)
    Followed by raw little-endian f32 tensors in fixed layer order:
      - in_proj.weight [C, in_dim], in_proj.bias [C]
      - for each block:
          conv1.weight [C, C, 3], conv1.bias [C], gn1.weight [C], gn1.bias [C],
          conv2.weight [C, C, 3], conv2.bias [C], gn2.weight [C], gn2.bias [C]
      - key_head.weight [24, C], key_head.bias [24]
      - boundary_head.weight [1, C], boundary_head.bias [1]
    """
    model.eval()
    out_bin = Path(out_bin)
    out_bin.parent.mkdir(parents=True, exist_ok=True)

    with out_bin.open("wb") as f:
        f.write(b"ATCN")
        f.write(
            struct.pack(
                "<5I",
                1,  # version
                model.in_dim,
                model.channels,
                len(model.dilations),
                model.groups,
            )
        )
        for d in model.dilations:
            f.write(struct.pack("<I", int(d)))
        f.write(
            struct.pack(
                "<6f",
                float(viterbi_cfg["close_pen"]),
                float(viterbi_cfg["distant_pen"]),
                float(viterbi_cfg["boundary_alpha"]),
                float(viterbi_cfg["home_bias"]),
                float(viterbi_cfg["min_segment_ms"]),
                float(viterbi_cfg["brief_return_merge_ms"]),
            )
        )

        def write_tensor(t: torch.Tensor) -> None:
            arr = t.detach().cpu().contiguous().numpy().astype("<f4")
            f.write(arr.tobytes())

        write_tensor(model.in_proj.weight.squeeze(-1))
        write_tensor(model.in_proj.bias)
        for blk in model.blocks:
            write_tensor(blk.conv1.weight)
            write_tensor(blk.conv1.bias)
            write_tensor(blk.gn1.weight)
            write_tensor(blk.gn1.bias)
            write_tensor(blk.conv2.weight)
            write_tensor(blk.conv2.bias)
            write_tensor(blk.gn2.weight)
            write_tensor(blk.gn2.bias)
        write_tensor(model.key_head.weight.squeeze(-1))
        write_tensor(model.key_head.bias)
        write_tensor(model.boundary_head.weight.squeeze(-1))
        write_tensor(model.boundary_head.bias)

    meta_path = out_bin.with_suffix(".meta.json")
    with meta_path.open("w", encoding="utf-8") as mf:
        json.dump(
            {
                "format": "ATCN",
                "version": 1,
                "in_dim": model.in_dim,
                "channels": model.channels,
                "dilations": list(model.dilations),
                "groups": model.groups,
                "viterbi_cfg": viterbi_cfg,
                "size_bytes": out_bin.stat().st_size,
            },
            mf,
            indent=2,
        )


class AriaCqtModel(nn.Module):
    """Option 2: 2D-Conv harmonic front-end + 6-layer dilated TCN over [B, T, 72] 6-octave log-CQT.

    Uses purely static Conv2d/Conv1d/BatchNorm/GroupNorm/GELU ops so ONNX export works seamlessly
    with both `tract-onnx` (pure Rust, desktop + Android) and `onnxruntime`.
    """

    def __init__(
        self,
        cqt_bins: int = 72,
        tcn_channels: int = 128,
        dilations: tuple[int, ...] = (1, 2, 4, 8, 16, 32),
        dropout: float = 0.20,
    ):
        super().__init__()
        self.cqt_bins = cqt_bins
        self.tcn_channels = tcn_channels
        self.dilations = dilations

        # 2D harmonic front-end: captures octaves, fifths, and triads across 6 octaves
        self.fe = nn.Sequential(
            nn.Conv2d(1, 24, kernel_size=(3, 5), padding=(1, 2)),
            nn.BatchNorm2d(24),
            nn.GELU(),
            nn.Conv2d(24, 32, kernel_size=(3, 5), padding=(1, 6), dilation=(1, 3)),
            nn.BatchNorm2d(32),
            nn.GELU(),
            nn.Conv2d(32, 48, kernel_size=(3, 3), padding=(1, 1), stride=(1, 2)),  # 72 -> 36
            nn.BatchNorm2d(48),
            nn.GELU(),
            nn.Conv2d(48, 32, kernel_size=(1, 3), padding=(0, 1), stride=(1, 3)),  # 36 -> 12
            nn.BatchNorm2d(32),
            nn.GELU(),
        )
        # 32 * 12 = 384 -> tcn_channels
        self.bridge = nn.Sequential(
            nn.Conv1d(32 * (cqt_bins // 6), tcn_channels, kernel_size=1),
            nn.GroupNorm(8, tcn_channels),
            nn.GELU(),
        )
        self.blocks = nn.ModuleList(
            [ResidualDilatedBlock1D(tcn_channels, d, groups=8, dropout=dropout) for d in dilations]
        )
        self.key_head = nn.Conv1d(tcn_channels, 24, kernel_size=1)
        self.boundary_head = nn.Conv1d(tcn_channels, 1, kernel_size=1)
        self.chord_root_head = nn.Conv1d(tcn_channels, 12, kernel_size=1)

    def forward(self, x: torch.Tensor) -> tuple[torch.Tensor, torch.Tensor, torch.Tensor]:
        # x: [B, T, 72] -> [B, 1, T, 72]
        h2d = self.fe(x.unsqueeze(1))  # [B, 32, T, 12]
        b, c, t, f = h2d.shape
        # Collapse (C, F) -> [B, C*F, T]
        h1d = h2d.permute(0, 1, 3, 2).reshape(b, c * f, t)
        h = self.bridge(h1d)
        for blk in self.blocks:
            h = blk(h)
        key_logits = self.key_head(h).transpose(1, 2)  # [B, T, 24]
        boundary_logits = self.boundary_head(h).squeeze(1)  # [B, T]
        chord_root_logits = self.chord_root_head(h).transpose(1, 2)  # [B, T, 12]
        return key_logits, boundary_logits, chord_root_logits


class AriaCqtOnnxWrapper(nn.Module):
    """Inference-only ONNX wrapper outputting (key_log_probs [B, T, 24], boundary_probs [B, T])."""

    def __init__(self, model: AriaCqtModel):
        super().__init__()
        self.model = model

    def forward(self, x: torch.Tensor) -> tuple[torch.Tensor, torch.Tensor]:
        key_logits, boundary_logits, _ = self.model(x)
        return F.log_softmax(key_logits, dim=-1), torch.sigmoid(boundary_logits)
