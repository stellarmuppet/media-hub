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

## Metrics / acceptance

- Quality (primary for "nice sounding voices"): generated samples on the
  fixed companion lines, human listening/A-B notes (lead/human evaluates),
  consistency across phrase chunks, no obvious glitches/repeats/clicks,
  punctuation/prosody/emotion instruction adherence, voice-clone similarity
  for Base.
- Latency/throughput: TTFA (request → first audio block) p50/p95 at
  concurrency 1 on W7900 `amdgpu::gfx11` (target contributes to the hub's
  end-of-speech → first-audio ≤500/900 ms budget; Qwen3-TTS publisher claims
  down to ~97 ms streaming), RTF, audio block cadence (12 Hz tokenizer frame
  rate), CPU RTF/latency, peak pool/VRAM/RAM, warmup/cold, streaming cancel
  behavior.
- Correctness/validation per guide §11: compile reports 0 warnings/errors
  both targets; kernel unit suite + access sanitizer on GPU; isolated kernel
  benchmarks (idle GPU); full-model `loom-serve` smoke/boundary tests on
  both targets (voices, upload, streaming blocks, EOF, long text/over-limit
  rejection, disconnect/cancel, empty/UTF-8/instructions, deterministic
  seed where supported); `loom-fetch` + direct-card flow verified.
- Deliverables: `sources/qwen3-tts-loom` with valid speech `model.json`
  (origins/pinned revisions, programs, variants, presets, voice/conditioning
  definitions), portable C++/Loom programs, tests/scripts, README,
  `docs/porting-notes.md` (checkpoint identity, numerical contract, dated
  validation record), LICENSE/NOTICE; archive manifest/checksums +
  `docs/setup.md` provenance + `workspace.toml` entry; beam `sw-tts-nlt.1`
  closed with handoff comment (repo commit, checkpoint revisions/archive
  paths, preset/memory/serve/bench commands, TTFA/RTF/memory numbers,
  listening notes, limitations, follow-ups).

## Hard rules

- Follow the guide MUSTs: never commit weights/tokenizer, no silent
  precision changes, reference/oracle comparisons, validation ladder order,
  idle-GPU benchmarks, exclusive access etiquette.
- GPU 1 `amdgpu://1` only; read `sw-agent motd` and check GPU processes/VRAM
  before GPU work; do not contend with live serving, the Qwen3-ASR
  optimization pass or other porting agents; never re-enable
  `loom-serve-live.service`; restore any settings you change.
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
