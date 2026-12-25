# Goal prompt: port Granite Speech 5.0 470M TurboCTC to Loom (wave-2 fast/small ASR)

Copy the block below to the next dedicated porting agent. Beads live in
`/home/stella/media-hub-ws/.beads`; the epic is **`sw-gra`**, bead
**`sw-gra.6`**.

---

You are the dedicated porting agent for **Granite Speech 5.0 470M TurboCTC
on Loom**, the fast/small companion ASR port in media-hub's ladder (D12).
Work in `/home/stella/media-hub-ws`; your bead is **`sw-gra.6`** under epic
`sw-gra`. Claim it atomically before starting:

```sh
cd /home/stella/media-hub-ws
programs/br/bin/br show sw-gra.6
programs/br/bin/br update sw-gra.6 --claim --actor <your-agent-name>
```

It is the only wave-2 bead to work; do not edit other `sw-gra.*` beads or the
Qwen3-ASR port's checkout (`sources/qwen3-asr-loom`, currently being
optimized by another agent).

## Read first (mandatory)

- `sources/media-hub/docs/guides/model-implementation-guide.md` — MUST follow
  (asset/archive policy, numerical contract first, C++ authoring rules,
  validation ladder, metrics, definition of done, dual targets §6.4).
- `sources/media-hub/docs/design/high-level-design.md` — D11–D14, §2.4, §4,
  §5; `docs/design/asr-options-and-latency.md` — Granite 470M is the
  fast/small companion (encoder + CTC head, no decoder loop/KV, ~1 GB BF16);
  `docs/design/status.md`.
- `sources/qwen3-asr-loom/` — the validated wave-1 package (layout,
  recognition ABI 1 prepare/control split, test harness/bench scripts, docs)
  is the closest template; reuse patterns, don't copy blindly.
- `sources/qwen3-coder-next/` and `~/workspace/docs/porting/*` — traps and
  lessons.
- Loom contracts: `sources/hrx-system/loom/docs/src/serving/`
  (`model-documents.md`, `model-programs.md` §"Recognize continuing audio"),
  `loom/src/loom/serve/service/recognition/{README.md,model.h}` and
  `loom/src/loom/serve/fixture/recognition/`;
  `sources/hrx-library/docs/{model-authoring.md,component-authoring.md}`.

## Scope

- Port **`ibm-granite/granite-speech-5.0-470m-turboctc`** (Apache-2.0,
  multilingual 7 languages: En/Fr/De/Es/Pt/It/Ja; 470M params) as a Loom
  model package in a new independent owned repo under `sources/` (e.g.
  `sources/granite-speech-loom`, planned `stellarmuppet/granite-speech-loom`;
  register it in `workspace.toml`; follow GitHub/remote rules; never inline
  weights).
- Pinned checkpoint identified at tee-up: revision
  `b8e0718e5b6d70b2e079add8a07c7689c95b89f1` (2026-10-21 multilingual
  release), `model.safetensors` 946,311,576 B (sha256
  `5b569c3744c42a9172ac976881539926b66176d03fbaaa3c51b5d2960067f6fc`); files: `config.json`
  (`architectures: ["GraniteSpeech5ForCTC"]`, `model_type:
  "granite_speech5_ctc"`), `processor_config.json`, `generation_config.json`,
  `tokenizer.json`, `tokenizer_config.json`, `model.sig`, README/assets.
  Verify the exact snapshot/revision and record file sizes + sha256; verify
  license/terms and that this is the multilingual (not NC) variant. The
  full snapshot (incl. 903 MiB BF16 weights) was prefetched into the HF cache
  at tee-up (sha256 verified against the HF LFS oid); re-run
  `.venv/bin/hf download ibm-granite/granite-speech-5.0-470m-turboctc
  --revision b8e0718e5b6d70b2e079add8a07c7689c95b89f1` if needed and archive
  per the workspace policy
  (`/archive/staging` → verify → promote read-only → manifest/checksums →
  `docs/setup.md` provenance). Never commit weights/tokenizer files.
- Architecture to pin in the numerical contract against upstream
  transformers 5.16.1 `granite_speech5` code (do not guess from config alone):
  conformer acoustic encoder (16 layers, hidden 1024, 8 heads, FFN 4096,
  block self-attention context 128, conv module kernel 7 / expansion 2,
  subsample layers [0,1], self-conditioning), 80-bin log-mel front end
  (feature size 320, n_fft 512, win_length 400, hop 160, 16 kHz, delta
  windows), CTC head over 16,384 BPE tokens, greedy CTC collapse, native
  punctuation/capitalization, `<|nospeech|>` control token, temporal
  downsampling/12.5 Hz-or-actual-rate, max audio length and padding/masking
  behavior, dtype/precision. Keep the source compatible with continuing
  input so later streaming experiments remain possible; v0 is full-context
  cold encode + CTC at utterance commit.
- Recognition service: ABI 1 continuing normalized F32 PCM + explicit EOF
  through Loom recognition service; finite HTTP upload via
  `POST /v1/audio/transcriptions` is the observed path. No partial
  transcripts / dictation metrics; no timestamps/diarization/activity in v0
  unless Loom recognition ABI provides them (document).
- Targets: **gfx11 (`amdgpu://1`, `--target=amdgpu:gfx11-generic`) and
  x86-64 CPU (`--device=task --pool_backing=fixed`, `--target=x86:avx2`)**.
  Portable Loom C++ first; arch-specific templates only where measurements
  require them; keep the portable/scalar reference per guide §6.4. The human
  accepted the `x86:scalar` LOWERING/034 compiler-gap exception for the
  Qwen3-ASR port; if the same gap blocks this port, record the evidence in
  `docs/porting-notes.md` and ask/confirm rather than silently dropping it.
- Docs/tests to deliver: `README.md`, `LICENSE`, `NOTICE`,
  `docs/porting-notes.md` (checkpoint identity, numerical contract, dated
  validation record, limits), `model.json` (origins, programs, variants,
  presets, recognition service/version/constraints), stdlib-only
  `test/smoke_asr.py`, `test/asr_boundary.py`, `test/bench_asr.py`, kernel
  unit checks and runner (mirror the wave-1 harness).

## Metrics / acceptance (bead `sw-gra.6` + guide §11)

- Compile reports: 0 errors / 0 warnings for all kernel roots on both
  `amdgpu:gfx11-generic` and `x86:avx2`; VM control roots OK.
- Unit checks + GPU access sanitizer pass on both targets; isolated kernel
  benchmarks recorded (idle GPU, exclusivity etiquette).
- Full `loom-serve` tests on gfx11 and CPU: `smoke_asr.py`,
  `asr_boundary.py` (empty, silence/nospeech, max length, over-limit 400,
  disconnect/cancel), matching transcripts; direct-card and
  `loom-fetch`-materialized flow verified.
- Quality/latency: WER on local English fixtures (e.g.
  `scratch/audio/asr_en.wav`, `scratch/audio/bench_{med_8s,long_20s}.wav`;
  multilingual smoke if feasible) compared with Qwen3-ASR-1.7B and Moonshine;
  TTFS p50/p95 on W7900 `amdgpu://1` at concurrency 1 (target budget ≤250 ms
  p50 / ≤500 ms p95; Granite should be the latency-oriented rung); CPU RTF
  and latency; peak memory; warmup/cold notes. Report honest numbers even if
  below expectations (the Qwen3-ASR kernel optimization experience showed
  scalar FP32 GEMMs can leave large headroom — plan portable tiled/vectorized
  math where manageable, then measure).
- Provenance: archive manifest/checksums + `docs/setup.md` row + workspace
  repo entry; package repo committed/pushed per rules; close `sw-gra.6` with
  a handoff comment (repo commit, checkpoint revision/archive path,
  preset/memory/serve/bench commands, WER/TTFS/RTF, limitations,
  follow-ups).

## Hard rules

- Follow the guide's MUSTs: no committed weights/tokenizer, no silent
  precision changes, reference kernels as oracles, validation ladder order,
  idle-GPU benchmarks with exclusive access.
- GPU 1 `amdgpu://1` only; read `sw-agent motd` (and ack its current hash)
  and check GPU processes/VRAM before GPU work. Wrap every GPU 1 functional
  or performance activity in the workspace lock:
  `tools/gpu-lock run --owner <your-agent> --bead sw-gra.6 --mode functional|benchmark -- <CMD...>`
  (on `PATH` as `gpu-lock`; see `docs/gpu-lock.md` and the model-implementation
  guide §3/§8). Wrap the whole GPU lifecycle (server start + wait ready +
  tests/bench + cleanup) in one invocation; the kernel flock auto-releases on
  exit/crash/kill -9 (no manual unlock). Check `tools/gpu-lock status` /
  `preflight`; benchmark mode refuses a busy GPU 1 unless `--allow-busy`.
  Keep CPU-only work (compiles, `--device=task`, docs) outside the lock so
  agents can overlap. Do not contend with live serving or the other porting
  agent (Qwen3-ASR optimization work / `sources/qwen3-asr-loom` is theirs);
  never re-enable `loom-serve-live.service`; restore settings.
- Owned repos `stellarmuppet/*` may be committed/pushed as appropriate;
  never touch another agent's dirty checkout; upstream `ROCm/*` writes
  require explicit human permission (read-only). Preserve existing work.
- Loom tooling baseline: `sources/hrx-system` `main` @ `ad1e21cf40` (C++
  facades, PR #4256); tip tools in `/home/stella/workspace/venvs/hrx-serve/bin`
  (`loom-serve`, `loom-fetch`, `loom-link`, `loom-test`, `loom-import-cxx`,
  `loom-benchmark`, `loom-compile-report`); `.venv` has `hf`.
- Keep bead comments concise/factual; comment evidence and ask early if a
  decision needs the human (archive unavailable, CPU infeasibility, missing
  assets, Loom limitation).

## Reporting

At the end report: bead closed, repo/commit, checkpoint revision + archive
path, serving/bench commands and memory/preset, WER + TTFS p50/p95 on W7900
and CPU RTF, comparison vs Qwen3-ASR-1.7B/Moonshine, limitations/caveats,
and recommended follow-ups.
