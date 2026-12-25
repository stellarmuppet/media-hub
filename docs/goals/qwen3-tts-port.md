# Goal prompt: port Qwen3-TTS to Loom (first TTS provider-ladder port, D19)

Copy the block below to the dedicated porting agent. Beads live in
`/home/stella/media-hub-ws/.beads`; the epic is **`sw-tts-nlt`** (TTS provider
ladder, D19); this first bead is **`sw-tts-nlt.1`**.

---

You are the dedicated porting agent for the **first TTS port in media-hub's
provider ladder: Qwen3-TTS-12Hz on Loom**. Work in
`/home/stella/media-hub-ws`; your bead is **`sw-tts-nlt.1`** under epic
`sw-tts-nlt`. Claim it atomically before starting:

```sh
cd /home/stella/media-hub-ws
programs/br/bin/br show sw-tts-nlt.1
programs/br/bin/br update sw-tts-nlt.1 --claim --actor <your-agent-name>
```

The goal is **nice sounding voices** for the companion ("shit-talking
friend" persona) plus a clean, config-swappable model behind the hub's `tts`
role. Pocket TTS remains the bring-up package until your package passes the
bake-off.

## Read first (mandatory)

- `sources/media-hub/docs/guides/model-implementation-guide.md` — MUST follow
  (assets/archive, numerical contract first, C++/Loom authoring rules,
  validation ladder, metrics, definition of done, gfx11 + x86-64 CPU dual
  targets §6.4).
- `sources/media-hub/docs/design/high-level-design.md` — D19/D20, §2.4, §4
  (§TTS), §5; `docs/design/model-and-prior-survey.md` §5 (TTS candidates);
  `docs/design/adr/0006-tts-provider-open.md`; `docs/design/status.md`.
- Loom speech service contracts: `sources/hrx-system/loom/docs/src/serving/`
  (`model-documents.md`, `model-programs.md` §"Stream speech with independent
  requests", `workflows/stream-speech.md`, `http-profiles.md`);
  `loom/src/loom/serve/service/speech/model.h` + `README.md` +
  `loom/src/loom/serve/fixture/speech/`;
  `sources/hrx-library/model/kyutai/pocket-tts/` — the current Loom speech
  package (layout, prepare/control/voice programs, streaming blocks, voice
  upload reference; do not modify hrx-library).
- Upstream model: `QwenLM/Qwen3-TTS` GitHub + `Qwen3-TTS Technical Report`
  (arXiv 2601.15621), HF model cards for the selected checkpoints, and the
  reference `qwen-tts`/transformers implementation (numerical oracle).
- Worked porting precedent: `sources/qwen3-asr-loom/` (most recent Loom
  package: contract-first docs, harness scripts, validation record,
  benchmarks) and `sources/qwen3-coder-next/` (+ `~/workspace/docs/porting/`).

## Checkpoints at tee-up (not yet fetched — human pulls; verify before work)

All six HF repos are Apache-2.0 and ungated (checked 2026-12-25); each model
repo contains `model.safetensors` (the TTS LLM) + `speech_tokenizer/` codec
weights + tokenizer files; the separate tokenizer repo is the standalone
12 Hz speech tokenizer:

| HF repo | revision (sha) | approx size |
| --- | --- | ---: |
| `Qwen/Qwen3-TTS-12Hz-1.7B-CustomVoice` | `0c0e3051f131929182e2c023b9537f8b1c68adfe` | 4.52 GB |
| `Qwen/Qwen3-TTS-12Hz-1.7B-VoiceDesign` | `5ecdb67327fd37bb2e042aab12ff7391903235d3` | 4.52 GB |
| `Qwen/Qwen3-TTS-12Hz-1.7B-Base` | `fd4b254389122332181a7c3db7f27e918eec64e3` | 4.54 GB |
| `Qwen/Qwen3-TTS-12Hz-0.6B-CustomVoice` | `85e237c12c027371202489a0ec509ded67b5e4b5` | 2.50 GB |
| `Qwen/Qwen3-TTS-12Hz-0.6B-Base` | `5d83992436eae1d760afd27aff78a71d676296fc` | 2.52 GB |
| `Qwen/Qwen3-TTS-Tokenizer-12Hz` | `7dd38ad4e9bad454aae9cd937d0cd577604fe229` | 0.68 GB |

Human-side cache pull command (run from workspace root; not yet fetched at
tee-up, add `--revision <sha>` if pinning):

```sh
for repo in \
  Qwen/Qwen3-TTS-12Hz-1.7B-CustomVoice \
  Qwen/Qwen3-TTS-12Hz-1.7B-VoiceDesign \
  Qwen/Qwen3-TTS-12Hz-1.7B-Base \
  Qwen/Qwen3-TTS-12Hz-0.6B-CustomVoice \
  Qwen/Qwen3-TTS-12Hz-0.6B-Base \
  Qwen/Qwen3-TTS-Tokenizer-12Hz; do
  .venv/bin/hf download "$repo"
done
```

Verify exact revisions, file lists, sizes + sha256; record provenance and
archive read-only under `/archive` per workspace policy (never commit
weights/tokenizer files).

## Scope

- Port the **Qwen3-TTS-12Hz family** as a Loom **speech** model package in a
  new independent owned repo under `sources/` (e.g. `sources/qwen3-tts-loom`,
  planned `stellarmuppet/qwen3-tts-loom`; register in `workspace.toml`;
  follow GitHub/remote rules; never inline weights).
- Start with the variants that deliver **nice voices**: 1.7B CustomVoice
  (9 premium timbres + natural-language style/emotion instructions),
  1.7B VoiceDesign (voice from a text description), and 1.7B Base (3-second
  voice clone from reference audio + transcript) — decide the package
  variant/preset layout (also consider 0.6B variants if quality/latency
  warrants). 10 languages supported by the model; v0 hub interaction is
  English (D20) — smoke English plus one other language if cheap.
- Architecture to pin in the numerical contract against upstream
  `QwenLM/Qwen3-TTS` / `qwen-tts` code (do not guess): 12 Hz speech tokenizer
  (codec encoder/decoder + waveform), Qwen3-based TTS transformer/LM over
  text tokens + codec tokens, codebook layout, sampling/greedy behavior,
  seed/RNG, prompt/instruction templates, voice-clone prompt construction
  (ref audio + ref text; `create_voice_clone_prompt` / x_vector-only mode),
  supported speakers/languages, max text length, streaming vs non-streaming
  generation, dtype/precision, frame rate/block geometry (12.5 Hz), expected
  output 24 kHz mono PCM.
- Serving path: Loom **speech** service ABI **2** (reusable uploaded voices;
  `speech_prepare_v2`/`speech_prepare_voice_v2`/`speech_prepare_request_v2`
  and streaming request lifecycle) through `loom-serve`
  `POST /v1/audio/speech` (`response_format: "pcm"`, 24 kHz mono PCM16,
  `voice`, `seed`, speed if supported) and `POST /v1/audio/voices` upload for
  cloning. Phrase-level streaming (hub chunks speakable phrases ≤240 chars);
  v0 full-context/streaming as the model/ABI allows. No partial-dictation
  work; no upstream ABI 3/takes dependency; no Loom fork transport changes.
- Express the hub-side voice story in the package/card: stock CustomVoice
  speaker(s), VoiceDesign instruction example(s), Base clone path; provide a
  short **TTS bake-off** script/report generating WAVs for the companion
  lines (short quips, dry/sarcastic banter, calm answers, excitement/style
  instructions, a long bounded reply up to ~600 chars / ~20 s) at 1.7B (and
  0.6B if evaluated) on W7900, plus Kokoro-82M comparisons only if the lead
  coordinates it (Kokoro is a separate follow-up bead).
- Targets: **gfx11 (`amdgpu://1`, `--target=amdgpu:gfx11-generic`) and
  x86-64 CPU (`--device=task --pool_backing=fixed`, `--target=x86:avx2`)**.
  Portable Loom C++ first; arch-specific templates only where measurements
  require them; keep the portable/scalar reference per guide §6.4. The human
  accepted the `x86:scalar` LOWERING/034 gap for Qwen3-ASR (no scalar path
  needed); if the same compiler gap blocks this port, document it in
  `docs/porting-notes.md` and confirm rather than silently dropping it.

## Verification procedure (prescriptive — TTS is not verifiable by numerics alone)

TTS cannot be reduced to sample-exact waveform equality or WER alone:
sampling/codec/phase differences break bitwise audio comparison, and ASR
loop-back measures intelligibility, not whether a voice is pleasant. Use all
five tiers below, record every result in `docs/porting-notes.md` with commands
and numbers, and do not claim PASS from a single tier.

### V1. Reference-oracle numeric parity (per stage; dev-time Python oracle)

Pin and record the reference stack (upstream `QwenLM/Qwen3-TTS` commit /
`qwen-tts` version + transformers version + checkpoint revisions). Never
commit weights; small expected arrays/IDs may live in git-ignored scratch or
be checked on demand.

- **Prompt/text tokenizer:** token-ID exact vs the HF processor for fixed lines
  (English + one other language; with/without language/instruct; CustomVoice,
  VoiceDesign, Base templates); byte/token-exact.
- **Conditioning:** CustomVoice speaker embeddings, VoiceDesign instruction
  embeddings, and Base voice-clone prompt features
  (`create_voice_clone_prompt` with ref audio + ref transcript;
  `x_vector_only_mode` variant) vs reference within documented BF16/precision
  tolerances (report max/mean abs error).
- **TTS transformer:** for short fixed prompt/voice/seed cases, compare
  prefill logits and greedy/fixed-seed generated codec token IDs vs
  reference. Require exact argmax/token match or document BF16 near-tie
  agreement (logit deltas/top-k); record every divergence.
- **Speech tokenizer/codec decoder:** feed the same fixed codec-token
  sequence into both decoders; compare 24 kHz waveforms aligned to reference
  with meaningful tolerances — e.g. SI-SDR/SNR, log-mel spectral distance
  (L1/L2 per frame), STFT correlation — and state why the tolerance is
  appropriate. Sample-exact equality is not required if phase/FFT
  implementation differs, but per-stage error must be bounded and explained.
- **Determinism:** same seed/prompt/voice repeated on the same target must
  produce bit-identical token IDs and PCM in the deterministic test mode. If
  stochastic sampling makes that impossible without a seed, add a
  deterministic mode for tests and document it.
- **Cross-target parity:** same input/seed on gfx11 (`amdgpu://1`) and CPU
  (`task`/`x86:avx2`) must yield identical codec token IDs in deterministic
  mode (or quantify any BF16 near-tie divergences); normalized ASR-loop
  transcripts must match.

### V2. Kernel / ABI / format correctness (must pass)

- Guide §11 ladder: compile reports 0 warnings/errors both targets; kernel
  unit tests (small shapes + boundary rows, versus F32 reference) + GPU
  access sanitizer; isolated kernel benchmarks on idle GPU.
- `smoke_tts.py` + `tts_boundary.py` on GPU and CPU against `loom-serve`:
  `/v1/models` reports the speech service/version/voices; synthesize via
  `POST /v1/audio/speech` (`response_format: "pcm"`, 24 kHz mono PCM16);
  voice upload via `POST /v1/audio/voices` (speech ABI 2); streaming blocks
  and EOF; empty text, UTF-8/emoji/multilingual text, long text near/over
  limit, unsupported voice/instruct, disconnect/cancel mid-stream, voice
  slot reuse/capacity; direct card + `loom-fetch`-materialized card verified.
- Output-file contract checks on every generated WAV: declared 24 kHz mono
  PCM16 geometry, non-empty, plausible duration vs text length, peak ≤ -1 dBFS
  (no clipping), no DC offset, no stuck repeats/truncation, report leading/
  trailing silence; streaming blocks concatenated must match non-streaming
  output (or document the block geometry/tolerance); cancellation stops audio
  promptly.

### V3. ASR loop-back (objective intelligibility / catastrophic-error gate)

ASR-in-the-loop is the objective intelligibility gate, **not** a quality or
prettiness metric. Use the pinned Qwen3-ASR-1.7B Loom package
(`sources/qwen3-asr-loom`; serve with `/v1/audio/transcriptions` on GPU or
CPU); optionally cross-check a subset with Granite Speech once ported.

- Versioned manifest `test/tts_cases.json` (~20–40 English lines):
  (a) short quips + companion "shit-talking friend" banter, (b) numbers/dates/
  names/abbreviations/punctuation/contractions, (c) style/emotion instruct
  prompts for CustomVoice/VoiceDesign, (d) long bounded replies near hub caps
  (~600 chars / ~20 s, multi-phrase chunks), (e) Base voice-clone with a
  repo-usable reference clip (keep fixture licensing clean), (f) one
  non-English line if cheap.
- For each generated WAV: transcribe with ASR, normalize (casefold, strip
  punctuation, normalize numbers/whitespace; keep raw too), compute WER/CER
  per line + aggregate. Gates: zero empty transcripts for non-empty text;
  zero truncated outputs (word-count ratio too low); zero repeat loops
  (n-gram repetition); aggregate normalized WER ≤ 5% for clean English
  CustomVoice/VoiceDesign and ≤ 8% for Base-clone / long / style-stressed
  lines (report ASR's own fixture WER ~5% as the baseline and investigate any
  line >10%). Any ASR discrepancy on numbers/names goes to review.
- Re-run the loop-back for GPU vs CPU outputs and require matching normalized
  transcripts in deterministic mode; report divergences as bugs or
  documented BF16 near-ties.
- Never present ASR loop-back as a substitute for V4 listening.

### V4. Human listening / voice bake-off (required; decides "nice voices")

- Generate a fixed bake-off packet with a script (e.g. `test/bakeoff_tts.py`)
  into git-ignored scratch: WAVs + manifest + randomized blind IDs + answer
  key. Cover CustomVoice speakers (sample the 9), 2–4 VoiceDesign descriptions
  aimed at the companion persona (dry/sarcastic/warm/expressive), Base clone
  sample(s) with licensed reference audio, 0.6B vs 1.7B if evaluated, and the
  current Pocket TTS bring-up as baseline.
- Lead/human listens on the headset and records blind pairwise/5-point
  ratings: naturalness, persona fit, emotion/style adherence, artifacts
  (clicks/clipping/noise/robotic), long-form stability + consistency across
  phrase chunks. Pick and record the recommended companion voice + exact
  speaker/instruct/seed settings; archive the small winning sample set
  (respect licenses) and listening notes.
- The porting agent does not self-certify "nice"; it delivers the packet and
  the lead/human decides. Optional automatic proxies (UTMOS/NISQA/log-mel
  distances) are informative only, never gates or substitutes.

### V5. Performance (record; W7900 GPU 1 at 204 W cap, concurrency 1)

- TTFA p50/p95 (request → first audio block), RTF, audio block cadence (12 Hz
  tokenizer frame rate), streaming cancellation latency, peak pool VRAM/RAM,
  warmup/cold, CPU RTF/latency; compare 0.6B vs 1.7B and variants. TTFA
  contributes to the hub's end-of-speech → first-audio ≤500 ms p50 / ≤900 ms
  p95 budget; report truthful streaming numbers, not just full-clip times.
- Record exact commands/fixtures in the dated validation record.

### Acceptance gates (summary)

- **Must pass:** V1 oracles within documented tolerances + determinism +
  cross-target parity; V2 compile/unit/sanitizer/smoke/boundary/output-format;
  V3 ASR-loop gates; V5 performance numbers recorded.
- **V4:** human bake-off packet + ratings/notes delivered and recommended
  companion voice/settings recorded; final choice by human/lead.
- Any V1–V3 failure or unexplained ASR-loop failure blocks handoff. Voice
  niceness/ranking is deliberately a V4 human decision, not an automated
  threshold.

## Metrics / acceptance

- Quality: see V4 (human listening/bake-off) plus V3 ASR-loop intelligibility
  and V1 per-stage numeric parity; "nice sounding voices" is decided by the
  human listening packet, not by an agent self-assessment.
- Latency/throughput: see V5 (TTFA p50/p95, RTF, block cadence, CPU
  RTF/latency, memory, cancel behavior).
- Correctness/validation: see V1–V3 and guide §11.
- Deliverables: `sources/qwen3-tts-loom` with valid speech `model.json`
  (origins/pinned revisions, programs, variants, presets, voice/conditioning
  definitions), portable C++/Loom programs, tests/scripts including
  `smoke_tts.py`, `tts_boundary.py`, `tts_cases.json`, bake-off/bench
  scripts, README, `docs/porting-notes.md` (checkpoint identity, numerical
  contract, dated validation record with V1–V5 evidence), LICENSE/NOTICE;
  archive manifest/checksums + `docs/setup.md` provenance + `workspace.toml`
  entry; bead `sw-tts-nlt.1` closed with handoff comment (repo commit,
  checkpoint revisions/archive paths, preset/memory/serve/bench commands,
  TTFA/RTF/memory numbers, ASR-loop results, V4 listening notes/recommended
  voice, limitations, follow-ups).

## Hard rules

- Follow the guide MUSTs: never commit weights/tokenizer, no silent
  precision changes, reference/oracle comparisons, validation ladder order,
  idle-GPU benchmarks, exclusive access etiquette.
- GPU 1 `amdgpu://1` only; read `sw-agent motd` (and ack its current hash)
  and check GPU processes/VRAM before GPU work. Wrap every GPU 1 functional
  or performance activity in the workspace lock:
  `tools/gpu-lock run --owner <your-agent> --bead <bead-id> --mode functional|benchmark -- <CMD...>`
  (on `PATH` as `gpu-lock`; see `docs/gpu-lock.md` and the model-implementation
  guide §3/§8). Wrap the whole GPU lifecycle (server start + wait ready +
  tests/bench + cleanup) in one invocation; the kernel flock auto-releases on
  exit/crash/kill -9 (no manual unlock). Check `tools/gpu-lock status` /
  `preflight`; benchmark mode refuses a busy GPU 1 unless `--allow-busy`.
  Keep CPU-only work (compiles, `--device=task`, docs) outside the lock so
  agents can overlap. Do not contend with live serving or other agents; never
  re-enable `loom-serve-live.service`; restore any settings you change.
- Repos: owned `stellarmuppet/*` repos may be committed/pushed per rules;
  never touch another agent's dirty checkout (`sources/qwen3-asr-loom` is
  owned by the optimization agent); upstream `ROCm/*` writes require
  explicit human permission (read-only otherwise). Preserve existing work.
- Loom tooling baseline: `sources/hrx-system` `main` @ `ad1e21cf40` (C++
  facades, PR #4256); tip tools in `/home/stella/workspace/venvs/hrx-serve/bin`
  (`loom-serve`, `loom-fetch`, `loom-compile-report`, `loom-test`, …);
  `.venv` has `hf`. Checkpoints must be prefetched/verified first (see
  command above; coordinate with human if downloads are managed).
- Keep bead comments concise/factual; ask early if a decision needs the
  human (archive unavailable, CPU infeasibility, license issue, missing
  assets, Loom ABI limitation).

## Reporting

At the end report: bead closed, repo/commit, checkpoint revisions + archive
paths, model variants/presets/serve/bench commands, TTFA/RTF/memory numbers,
listening/bake-off summary and recommended companion voice, limitations /
caveats, and follow-ups (e.g. Kokoro-82M light fallback, Chatterbox/Turbo,
half-streaming/ABI 3 takes when upstream lands).
