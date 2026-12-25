# media-hub design status and resume notes

Living snapshot (updated 2026-12-25). Keep short; update after each working
session. Main docs: [high-level design](high-level-design.md) (**accepted v0**,
`sw-dt8`), [ADRs](adr/README.md), [ASR options and latency](asr-options-and-latency.md),
[model/prior survey](model-and-prior-survey.md),
[Loom serving analysis](../analysis/loom-audio-serving-surface.md),
[Loom upstream WIP inventory](../analysis/loom-upstream-wip-inventory.md),
[model-implementation guide](../guides/model-implementation-guide.md),
[Qwen3-ASR port goal prompt](../goals/qwen3-asr-1.7b-port.md).

## Where things stand

**Design v0 is accepted** (2026-12-25, `sw-dt8`): review answers are folded
into `high-level-design.md` (§6 is the resolution log); changed/added decisions
are [ADR-0001..0007](adr/README.md).

Locked / decided for v0:

- Hardware baseline: **W7900 48 GB** (this host, GPU 1 `amdgpu://1`);
  one `loom-serve` hosts all roles (chat, TTS, ASR, decision, signal).
  Smaller machine (RX 9070/Vulkan) deferred.
- **D1:** Rust Cargo workspace, single `media-hub` binary (`serve` + RPC CLI);
  Python only for utility/scripting; inference-host language (C++ vs
  Bazel-style Rust) deferred until a §3.5 trigger fires.
- **D12:** `Qwen/Qwen3-ASR-1.7B` is the primary ASR port target.
- **D14:** model ports target **both gfx11 and x86-64 CPU** (`--device=task`)
  unless a documented infeasibility is human-approved; CPU is the oracle;
  latency budget applies to W7900.
- **D6/D15 (ADR-0002):** deterministic local preprocessing gates + classic
  fallbacks are the baseline (may ship alone); learned decision models layer
  on top; **no hot-mic streaming to models** — only gated segmented utterances.
- **D16 (ADR-0003):** wake word **"muppet"**, hub-side local CPU Loom analyzer
  (phrase feasibility checked early M4); PTT first (M3); conversation windows
  (linger, VAD-segmented utterances, idle/"stop" closes) tuned by feel.
- **D17 (ADR-0005):** bounded spoken replies — speak-friendly prompt +
  model-free speakability/length gate (gist-or-whole offer, e.g. "The muppet
  has responded with NNNN characters of text. Do you want to hear it or ask
  for a summary?") + per-turn spoken-time cap.
- **D18 (ADR-0004):** companion = "shit-talking friend" persona; first
  external adapter = **OpenCode session** in a named per-topic workspace
  directory whose `AGENTS.md` is the persona (fork per movie); custom harness
  later; no cross-session memory v0.
- **D19 (ADR-0006):** TTS provider **open**, treated like the ASR ladder;
  Pocket TTS is bring-up only.
- **D20 (ADR-0007):** v0 English-only interaction.
- Other accepted draft decisions: D2 PipeWire/virtual sink, D3 JSON-RPC 2.0
  Unix socket CLI, D4 align with upstream live WIP (no own fork endpoint),
  D5 cascade, D7 generation-tagged barge-in, D8 event log/trace/replay/CLIs,
  D9 surfaces WS now/WebRTC later, D10 A/V deferred seams, D11 utterance-level
  full-context transcript of record, D13 dedicated inference host
  designed-for not decided (triggers §3.5).
- TTFS budget ≤250 ms p50 / ≤500 ms p95 (W7900, concurrency 1) accepted as a
  starting target, revisit with measurements; §1.4 speech-end → first-audio
  ≤500/900 ms stands.
- Deferred: retention/rotation numbers, wake fallback phrase, announcement
  policy tuning, smaller-machine specs, v1 languages, media content tap.

**Beads** (workspace `.beads/`, `programs/br/bin/br` / `sw-agent beads`):

- **Epic `sw-fr2` — media-hub v0 implementation (M0–M6)**, milestone beads:
  - `sw-fr2.1` M0 Foundations — **closed 2026-12-25** (Rust workspace in
    `sources/media-hub`, `protocol` + `rpc` + `store` + `hub` + `cli` +
    stub crates; CI script; notes in `docs/implementation-notes.md`). Rust
    toolchain is workspace-local: `programs/rust` + wrappers in
    `programs/bin` (`cargo`, `rustc`, `rustfmt`, `cargo-clippy`, …).
  - `sw-fr2.2` M1 Audio plane — **closed 2026-12-25** (`audio` DSP/graph/
    engine + `audio-pipewire` backend + `audio.*` RPC/CLI, golden envelope/
    duck/mixer tests, RT zero-alloc test; live PipeWire check recorded in
    `docs/implementation-notes.md`). Follow-ups landed:
    - `c8ccd91` fix content-sink chopping/static: 80 ms content prebuffer
      (8 quanta; PipeWire delivers ~2048-frame bursts), playback ring 16
      quanta with 4-quanta top-up target, `counters.playback_underruns`
      exposed (0 live); golden test for chunk mismatch.
    - `fa83815` docs: VOID headset checks with headset on — non-silent mic
      capture (peak -7.12 dBFS speech, floor ~-85 dBFS), 16 s voice loopback
      via `tts.response` (`playback_underruns 0`), user confirmed clean;
      duck demo re-verified (content tap -15.1 -> -27.1 dBFS steady).
  - `sw-fr2.3` M2 Model plane + live bridge (ready now)
  - `sw-fr2.4` M3 Turn loop v0 (after M2; M1 done)
  - `sw-fr2.5` M4 Decisions + always-on (after M3)
  - `sw-fr2.6` M5 Agents + content routing (after M3)
  - `sw-fr2.7` M6 Surfaces + portability + quality models (after M4, M5)
- **Epic `sw-gra` — ASR ladder model ports**:
  - **wave 1 complete (2026-12-25), independently verified by lead**:
    `sw-gra.1`–`.5` all closed by `port1`. Package repo
    `sources/qwen3-asr-loom` `main` @ `17ff05d`, clean, **pushed**
    (`origin/main` = `17ff05d`; head adds self-measured benchmark/host docs;
    code `76865c2`, validation `db947e2`, offline-fetch `91f867a`, handoff
    `b8813a0`, benchmarks `17ff05d`). Lead verification re-ran: Loom unit
    checks 8 cases on GPU 1 and CPU (`amdgpu://1`, `task`/`x86:avx2`);
    GPU access-sanitizer unit pass; GPU `loom-serve` smoke + boundary pass;
    GPU bench (warm=5) WER 0.0323, warm TTFS p50 212.8 / 1060.3 / 2431.7 ms
    for 2/8/20 s (matches claimed 214.9/1071.8/2455.8 within run variance;
    short cold 689.8 vs 524.5 this run); CPU `loom-serve` smoke + boundary
    pass (115 s + 104 s); compile evidence reports 73 gfx11 + 73 x86 OK,
    6 VM control OK, 1 expected `qwen_asr_enc_layernorm_scalar`
    FAILED_PRECONDITION for the documented `x86:scalar` compiler gap
    (LOWERING/034; `x86:avx2` is the validated CPU target — human **accepted
    this §6.4 exception 2026-12-25**: no scalar path needed); checkpoint
    sha256 checksums, read-only archive and manifest verified; no weights/
    tokenizer tracked. Root provenance (`docs/setup.md`, `workspace.toml`)
    committed and `/checkpoints/` added to root `.gitignore` (local weight
    copies never checked in). Checkpoint
    `Qwen/Qwen3-ASR-1.7B@7278e1e7` archived read-only under
    `/archive/checkpoints/huggingface/Qwen/Qwen3-ASR-1.7B/7278e1e7…/`;
    tokenizer `Qwen/Qwen3-ASR-1.7B-hf@bcd2b5b7`.
    Serving: GPU `loom-serve --device=amdgpu://1 --pool_backing=elastic
    --memory_bytes=8gib --workers=8 --model=model.json --preset=default
    --listen=127.0.0.1:18080`; CPU `--device=task --pool_backing=fixed
    --workers=8 --model=model.json --preset=cpu --listen=127.0.0.1:18082`.
    Recognition ABI 1 `/v1/audio/transcriptions` (WAV/raw PCM, 30 s /
    480000-frame max, language/prompt options); `/v1/models` reports
    recognition v1. Baseline numbers: weighted WER **0.0323** (GPU=CPU); GPU
    TTFS p50 214.9 / 1071.8 / 2455.8 ms for 2/8/20 s, RTF 0.107/0.134/0.123;
    CPU RTF 4.70/5.03/4.22; GPU pool peak 4.17 GiB. **Optimization pass
    `sw-gra.11` closed (code `52d2475` + docs/benchmarks `af9ede7`, pushed,
    validated under `gpu-lock`)**: wave32 BF16 WMMA tiled projections and
    conv2/conv3 (im2col+GEMM), vectorized single-token GEMV/lm_head, flash
    decode attention, vectorized norms, 2-stage argmax, portable fallbacks.
    Final GPU warm TTFS p50/p95 **49.4/49.9, 232.2/233.8, 423.6/424.3 ms**
    (2/8/20 s; RTF 0.025/0.029/0.021; 4.35x/4.62x/5.80x faster; all buckets
    meet the ≤250 ms p50 / ≤500 ms p95 target under the 204 W cap); weighted
    WER unchanged 0.0323 and warm transcripts identical; CPU RTF
    2.37/1.90/1.72 (2–2.6x faster); Vulkan/RADV smoke+bench pass (152.2/
    648.8/1481.4 ms warm, 2.8–3.5x slower than native WMMA path; experimental);
    decode linear/lm_head now HBM-bandwidth-limited (~650–720 GB/s).
    Limits: 30 s max, cold
    full-context decode (no half-streaming), BF16 near-tie token caveat vs
    F32 reference, x86:scalar compiler gap, task sanitizer unsupported.
    Handoff details in `sw-gra.5` comment + package
    `docs/porting-notes.md`/`README.md`; provenance in workspace
    `docs/setup.md`/`workspace.toml` (committed in root). Minor drift:
    handoff checklist commit list omits `17ff05d` (benchmark/host docs added
    after handoff).
  - **wave 2 ready now (`sw-gra.6`–`.10`, unassigned; split across tandem
    agents, one repo per port, follow the model-implementation guide)**:
    `.6` Granite Speech 5.0 470M TurboCTC, `.7` Cohere Transcribe 2 family,
    `.8` Nemotron 3.5 ASR Streaming 0.6B, `.9` Qwen3-ASR follow-ons
    (0.6B/Confucius4-R2T2/ForcedAligner), `.10` Parakeet-Realtime-EOU-120M.
  - Goal prompt: [`docs/goals/qwen3-asr-1.7b-port.md`](../goals/qwen3-asr-1.7b-port.md).
  - `sources/qwen3-asr-loom` is owned by `port1` (now pushed/synced at
    `17ff05d`); don't edit without coordinating.
- **Epic `sw-tts-nlt` — TTS provider ladder (D19/ADR-0006, quality-first nice
  voices)**: Pocket TTS (`hrx-library/model/kyutai/pocket-tts`, CC-BY-4.0)
  stays bring-up only. First port bead **`sw-tts-nlt.1`** (P1, unassigned) —
  port **Qwen3-TTS-12Hz** family (0.6B/1.7B; Base 3 s clone, CustomVoice 9
  timbres + style/emotion instructions, VoiceDesign natural-language voice;
  Apache-2.0; 10 languages; 12 Hz speech tokenizer; streaming claimed ~97 ms
  TTFA) to Loom speech ABI 2. Goal prompt:
  [`docs/goals/qwen3-tts-port.md`](../goals/qwen3-tts-port.md). Checkpoints
  (Apache-2.0, ungated, **not yet fetched** 2026-12-25): 1.7B-CustomVoice @
  `0c0e3051f131…` (4.52 GB), 1.7B-VoiceDesign @ `5ecdb67327fd…` (4.52 GB),
  1.7B-Base @ `fd4b25438912…` (4.54 GB), 0.6B-CustomVoice @ `85e237c12c02…`
  (2.50 GB), 0.6B-Base @ `5d83992436ea…` (2.52 GB), Tokenizer-12Hz @
  `7dd38ad4e9ba…` (0.68 GB). Human cache pull:
  `.venv/bin/hf download Qwen/Qwen3-TTS-12Hz-1.7B-CustomVoice` (repeat per
  repo; ~14 GB for all three 1.7B + tokenizer, ~19 GB full family); human
  downloads complete 2026-12-25 — all six snapshots present in HF cache with
  pinned revisions, expected file sizes, 0 `.incomplete` blobs; sha256
  spot-check of 1.7B-CustomVoice model/speech_tokenizer matches HF LFS oids
  (archive/provenance still to be done by porting agent). Scaffold repo
  created + pushed 2026-12-25:
  `stellarmuppet/qwen3-tts-loom` @ `1801ebd` (LICENSE, NOTICE, README,
  docs/porting-notes scaffold; `sources/qwen3-tts-loom`). Other
  TTS candidates (Kokoro-82M Apache-2.0 fixed-voice light fallback,
  Chatterbox/Turbo MIT, Supertonic/Ming/VoxCPM2/CosyVoice) to be filed as
  follow-up beads; bake-off picks the companion voice.
- **`sw-4fe`** — model/dataset provenance and `/archive` workflow (open P2);
  align with porting agent checkpoint intake without editing its work.
- `sw-dt8` — design bead, closed on acceptance.

**GPU 1 lock (2026-12-25):** `tools/gpu-lock` + `docs/gpu-lock.md` (root
repo) serialize all agent GPU functional/perf work via kernel `flock` held by
the wrapped command (`gpu-lock run --owner <agent> --bead <id> --mode
functional|benchmark -- CMD...`; auto-releases on exit/crash/kill -9; no
manual unlock). `gpu-lock status`/`preflight`; benchmark mode requires idle
GPU 1 (refuses busy unless `--allow-busy`); CPU-only `--device=task` work does
not lock. Announced in workspace MOTD/AGENTS and model-implementation guide
§3/§8; wrap the whole server+test lifecycle and use unique ports.

**Tooling/assets:** system `pipewire-devel` 1.6.12 installed 2026-12-25 for
the M1 PipeWire backend (headers/pkg-config for bindgen); audio test tones/
captures under `scratch/audio/m1/`; m1 live configs under `.tmp/m1-*`.
`.venv` has `huggingface_hub` 2.8.0 (`hf`), `hrx-loom` 0.3.0
(`loom-serve`, `loom-fetch`). `tools/prefetch-models.sh` (tiers core/bench/
utility/heavy/chat). The user manages downloads; partial `Qwen/Qwen3-ASR-1.7B`
snapshot in `~/.cache/huggingface` may exist; don't disturb in-flight
downloads. `kyutai/pocket-tts` is gated (needs HF login + accepted terms).
Checkouts: `hrx-system` fork `ad1e21cf40` (C++ facades, PR #4256),
`hrx-library` `8966651c` read-only, `qwen3-coder-next` `225f4e2` reference,
`media-hub` design docs.

## Intentionally open product choices (non-blocking)

- TTS provider/voice selection (D19); wake-word phrase fallback if "muppet"
  can't be made reliable.
- Agent harness beyond the OpenCode adapter (D18) — main experimental area.
- Turn-taking/speech-gate defaults tuned by feel (pre-roll 400 ms, window
  linger 20 s, bounded-reply thresholds ~600 chars / ~20 s / ~90 s cap,
  announcement queue policy).
- Log retention/rotation; smaller-machine specs and v1 languages; media
  content tap.

## Next steps

1. **M2 (`sw-fr2.3`) is ready** (P1) — Loom HTTP clients (chat SSE, speech
   PCM, voices, finite transcriptions, systemone, `/v1/models` discovery,
   role registry, fake server), deterministic Loom fixtures, `models.*` CLI,
   utterance-upload recognizer, optional control-sensor streaming/#2056
   spike. After M2, M3 (`sw-fr2.4`) unblocks. The Qwen3-ASR-1.7B package is
   now available for the M2 live/GPU Loom tests (serving commands above;
   repo pushed/synced at `17ff05d`).
2. **`sw-gra.6` Granite Speech 5.0 470M TurboCTC — CLOSED 2026-12-25**
   (`porting-granite`; `stellarmuppet/granite-speech-loom` @ `8f2627e`
   pushed/synced; port `bbce007`/`6b99a39`, optimization `.12.2` `5f967a9`,
   `.12.1` `087206a`, `.12.3` `2b51e14`, `.12.4` `8f2627e`). Checkpoint
   `ibm-granite/granite-speech-5.0-470m-turboctc@b8e0718e` archived read-only,
   checksums 14/14 OK, 0 write bits, manifest record. **Final W7900 204 W
   warm TTFS p50/p95 (1/8/15/20 s): 7.9/8.2, 14.3/14.7, 30.2/32.4,
   21.9/23.1 ms; RTF 0.001–0.008; CPU RTF 0.178–0.182; weights 0.95 GB;
   weighted WER 0.0430 (4 English clips; med_8s 0.10 BF16 filler/word
   near-tie, long_20s equal to Qwen 0.0278).** First optimization round
   (`sw-gra.12.1`–`.12.4` closed): small-M padded WMMA tile (short1s
   31.7→7.9 ms), NT2/MT2 rows-1024 WMMA (~5% long), fused LDS block-rel-pos
   attention (6.3× isolated), workgroup FFT log-mel (2.93 ms→28.8 µs ~101×).
   Lead re-ran smoke/boundary/bench under `gpu-lock` at `8f2627e` (7.9/14.7/
   30.4/22.6 ms p50, WER 0.0430). Granite is 16–19× faster GPU / ~10× CPU /
   4.3× smaller than optimized Qwen3-ASR-1.7B (no Chinese/52-lang coverage).
   **Advice:** Qwen stays primary transcript-of-record/multilingual; Granite
   is the fast English/small-model companion rung; broaden WER beyond 4 clips
   (+ multilingual spot-check) before making it primary English ASR; defer
   optional P3 micro-fusions `sw-gra.12.5`–`.12.8` (latency already 10–20×
   inside budget). Other wave-2 beads (`.7`–`.10`) remain ready P2.
3. **TTS started**: `sw-tts-nlt.1` Qwen3-TTS port ready once the human pulls
   its checkpoints into HF cache (not yet fetched; command above) and an
   agent claims it; goal prompt written. Kokoro-82M/Chatterbox/etc. TTS
   ports to file as follow-ups; listening bake-off chooses the companion
   voice.
4. Advance `sw-4fe` (archive/provenance workflow) — wave-1 checkpoint was
   archived/verified in practice; capture lessons + workflow.
5. M4/M6 need new model ports (decision model, Smart Turn/VAD, wake word
   "muppet", TTS candidate) — file beads/agents following the
   model-implementation guide when reached (Qwen3-TTS now filed under
   `sw-tts-nlt.1`).
6. Before any Loom upgrade/fork serving change: refresh
   `docs/analysis/loom-upstream-wip-inventory.md` (speech draft stack
   #4234/#4240/#4230/#4241, realtime reference #2056, continuing text #2132
   blocked); engine A stays `loom-serve` HTTP for v0.

## Quick commands

```sh
cd /home/stella/media-hub-ws
programs/br/bin/br show sw-dt8        # design bead + comments (closed)
programs/br/bin/br show sw-fr2        # v0 implementation epic + milestones
programs/br/bin/br show sw-gra        # ASR ladder epic + children
programs/br/bin/br ready              # sw-fr2.3 (M2), sw-4fe, sw-gra.6-.10 (wave 2)

# workspace: toolchain is workspace-local (programs/bin wrappers)
cd sources/media-hub
export PATH=/home/stella/media-hub-ws/programs/bin:$PATH
./scripts/ci.sh                       # fmt + clippy -D warnings + tests (offline; simulated audio)
# live audio smoke (PipeWire; config with [audio] backend = "pipewire" or "auto"):
CARGO_TARGET_DIR=/home/stella/media-hub-ws/build/media-hub cargo build
/home/stella/media-hub-ws/build/media-hub/debug/media-hub --config config.toml serve
# (another shell) media-hub --config config.toml audio status --json
#   audio graph --json | audio devices | audio play tone.wav --stream sfx.chime
#   audio record --source local.default --seconds 10 --out take.wav
#   audio duck list | audio content status | audio monitor start / stop
#   system doctor | system shutdown
# GPU 1 lock for agents (wrap all GPU functional/perf work):
tools/gpu-lock status
gpu-lock run --owner <agent> --bead <id> --mode functional|benchmark -- <CMD...>
```

See `docs/implementation-notes.md` for crate layout, wire details (§M0 and
§M1 audio plane), CLI/exit codes, toolchain setup, live check results and
deviations. Post-compaction state (2026-12-25): M0 (`sw-fr2.1`) closed @
media-hub `b2d4bc3`; M1 (`sw-fr2.2`) closed @ `3c86738` + fixes `c8ccd91`
(content prebuffer/playback ring/underrun counter) + docs `fa83815` (VOID
loopback clean); 90 tests pass via `./scripts/ci.sh`; wave-1 ASR port
(`sw-gra.1`–`.5`) closed by `port1` and independently verified by lead,
`sources/qwen3-asr-loom` @ `17ff05d` pushed (`origin/main` synced); wave-2
`sw-gra.6`–`.10` ready; root provenance (`docs/setup.md`, `workspace.toml`)
committed and `/checkpoints/` gitignored (local weights never checked in).
System: `pipewire-devel` 1.6.12 installed
for M1 headers/bindgen; headset RF checks done with headset on; model output
tones/captures in `scratch/audio/m1/`, live configs in `.tmp/m1-*`.
