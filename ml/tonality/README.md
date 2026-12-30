# Aria Tonality GPU Training Package (Option 1 + Option 2)

This self-contained package trains two classical tonality models against human-annotated When-in-Rome ground truth extracted directly by Aria's Rust DSP pipeline (ensuring exact train/serve feature parity):

- **Option 1 (`aria_tcn_v1.bin`)**: Lightweight dilated 1D-TCN (~128K params, ~500 KB) over 25-dim split bass/treble chroma + RMS. Runs in pure Rust with zero ML runtime dependencies (Desktop + Android).
- **Option 2 (`aria_cqt_v1.onnx`)**: 2D-Conv harmonic front-end + 6-layer dilated TCN (~650K params, ~2.6 MB ONNX) over 72-bin 6-octave log-CQT, with auxiliary chord-root supervision. Runs via `tract-onnx` / ONNX Runtime.

---

## 1. Copy & Unzip on the GPU Machine

Copy `aria_tonality_gpu_pack.zip` to the GPU machine and extract it:

```bash
unzip aria_tonality_gpu_pack.zip -d aria_tonality_gpu
cd aria_tonality_gpu
```

*(On Windows PowerShell: `Expand-Archive aria_tonality_gpu_pack.zip -DestinationPath aria_tonality_gpu; cd aria_tonality_gpu`)*

---

## 2. Create Environment & Install Dependencies

Check your CUDA driver version with `nvidia-smi`, then create a venv and install PyTorch (CUDA) + packages:

### Linux / WSL
```bash
python3 -m venv .venv
source .venv/bin/activate
pip install --upgrade pip
# Pick the CUDA wheel matching your driver (cu124, cu126, or cu121):
pip install torch --index-url https://download.pytorch.org/whl/cu126
pip install -r requirements.txt
```

### Windows PowerShell
```powershell
python -m venv .venv
.\.venv\Scripts\Activate.ps1
pip install --upgrade pip
pip install torch --index-url https://download.pytorch.org/whl/cu126
pip install -r requirements.txt
```

Verify GPU & dataset setup (takes ~3 seconds):
```bash
python smoke_test.py
```

---

## 3. Run Training (Both Models + 3-Way Evaluation)

Run everything in one command (typically **2–5 minutes total** on a modern NVIDIA GPU):

```bash
python run_all.py
```

Or run them individually with custom epochs / batch sizes:

```bash
# Option 1: Pure-Rust Tiny TCN (~1 min on GPU)
python train_tcn.py --dataset dataset --out artifacts --epochs 45 --batch-size 24

# Option 2: ONNX CQT Sequence Model (~2–4 min on GPU)
python train_cqt.py --dataset dataset --out artifacts --epochs 50 --batch-size 16
```

What `run_all.py` automatically does:
1. Uses the frozen **work-grouped** `dataset/splits.json` (70% train / 15% val / 15% test — no movements or alternate recordings of the same work leak across splits).
2. Trains **Option 1** with 12× circular semitone pitch-shift augmentation, calibrates Viterbi decoding on `val`, evaluates on `test` vs Aria's `Simple v2`, and exports `artifacts/aria_tcn_v1.bin` + golden parity vector.
3. Trains **Option 2** with ±5 semitone CQT pitch-shift, spectral-tilt EQ jitter, SpecAugment, and auxiliary chord-root supervision, calibrates Viterbi on `val`, exports `artifacts/aria_cqt_v1.onnx` (verified against `onnxruntime`), and prints the final 3-way test table (`Simple v2` vs `Option 1 TCN` vs `Option 2 CQT`).

---

## 4. Copy Artifacts Back to Your Aria Machine

You only need to copy back the small **`artifacts/`** folder (~4–6 MB total; you don't need to copy the `.pt` checkpoints unless you want to resume training later) into the repository at:

```text
ml/tonality/artifacts/
```

Files needed for Rust integration:
- `aria_tcn_v1.bin`, `aria_tcn_v1.meta.json`, `aria_tcn_v1_golden.json`
- `aria_cqt_v1.onnx`, `aria_cqt_v1.meta.json`, `aria_cqt_v1_golden.json`
- `tcn_eval_report.json`, `cqt_eval_report.json`

Once those are back in `ml/tonality/artifacts/`, tell me and I'll wire up the pure-Rust TCN engine, the ONNX CQT engine, the UI mode selector, and parity unit tests!
