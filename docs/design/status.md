# media-hub design status and resume notes

Living snapshot (updated 2026-12-27). Keep short; update after each working
session. Main docs: [high-level design](high-level-design.md) (**accepted v0**,
`sw-dt8`), [ADRs](adr/README.md), [ASR options and latency](asr-options-and-latency.md),
[model/prior survey](model-and-prior-survey.md),
[Loom serving analysis](../analysis/loom-audio-serving-surface.md),
[Loom upstream WIP inventory](../analysis/loom-upstream-wip-inventory.md),
[streaming audio plan](streaming-audio.md), [audio endpointing research](audio-endpointing-research.md), [web runbook](runbook-web.md),
[model-implementation guide](../guides/model-implementation-guide.md),
[Qwen3-ASR port goal prompt](../goals/qwen3-asr-1.7b-port.md).

## Where things stand

**Design v0 is accepted** (2026-12-25, `sw-dt8`): review answers are folded
into `high-level-design.md` (§6 is the resolution log); changed/added decisions
are [ADR-0001..0008](adr/README.md) (ADR-0008 amends streaming/D4/D15).

Locked / decided for v0:

- Hardware baseline: **W7900 48 GB** (this host; media models now on GPU 0
  `amdgpu://0` display card, primary LLM on GPU 1 `amdgpu://1`; see GPU
  allocation note below);
  one `loom-serve` hosts all roles (chat, TTS, ASR, decision, signal).
  Smaller machine (RX 9070/Vulkan) deferred.
- **D1:** Rust Cargo workspace, single `media-hub` binary (`serve` + RPC CLI);
  Python only for utility/scripting; inference-host language (C++ vs
  Bazel-style Rust) deferred until a §3.5 trigger fires.
- **D12:** `Qwen/Qwen3-ASR-1.7B` is the primary ASR port target.
- **D14:** model ports target **both gfx11 and x86-64 CPU** (`--device=task`)
  unless a documented infeasibility is human-approved; CPU is the oracle;
  latency budget applies to W7900.
- **D6/D15 (ADR-0002, amended by ADR-0008 2026-12-27):** deterministic local
  preprocessing gates + classic fallbacks baseline (may ship alone); learned
  decision models layer on top. No idle/always-on hot-mic to remote/chat/LLM;
  an explicit bounded tap/wake window may stream mic audio to local hub
  streaming recognition/observation models; final transcript of record stays
  full-context (cold or half-streamed) at commit; no user-visible partial
  captions by default. Prior guidance avoiding streaming audio / independent
  wire protocol is obsolete.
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
- **Epic `sw-aw7` — Streaming audio back-plane: `loom-serve-voice` reference
  server + half-streaming ASR** — `.1` protocol shell + fixture server
  (P1 ready), `.2` Moonshine Streaming Tiny backend (P1, ←`.1`), `.3` hub
  streaming role + Tap-to-Start policy spike (P1, ←`.1`,`.2`), `.4` upstream
  alignment consult (P2, ←`.3`), `.5` Granite half-streaming (P1, ←`.1`),
  `.6` Qwen3-ASR half-streaming + default-ASR TTFT eval (P1, ←`.1`), `.7`
  streaming model fan-out (P2, ←`.3`). Plan `docs/design/streaming-audio.md`.
- **Epic `sw-3g9` — Qwen4-35B-A3B native-FP8 C++ Loom port (GPU 1 primary
  LLM)** — `.1` foundation (ready), `.2` FP8/host bank/MRU expert cache/PLE
  paging, `.3` forward core, `.4` text ABI 2/chat/reasoning/tools/card, `.5`
  validation/benchmarks; follow-ups `.6` DFlash2/MTP, `.7` optimization, `.8`
  media-hub chat/web integration. Goal prompt `docs/goals/qwen4-port.md`.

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
  - `sw-fr2.3` M2 Model plane + live bridge — **in progress 2026-12-26**
    (P1): `media-hub-models` Loom HTTP client/role registry/OpenCode adapter,
    `models.*` RPC, doctor role health, `models`/`asr`/`tts` CLIs and voice
    POC `talk` spike (`sw-fr2.3.1`) landed; remaining: optional control-sensor
    streaming spike (#2056), `models.bench`, broader fixture conformance
  - `sw-fr2.4` M3 Turn loop v0 (after M2; M1 done)
  - `sw-fr2.5` M4 Decisions + always-on (after M3)
  - `sw-fr2.6` M5 Agents + content routing (after M3)
  - `sw-fr2.7` M6 Surfaces + portability + quality models (after M4, M5)
- **Epic `sw-gra` — ASR ladder model ports**:
  - **wave 1 complete (2026-12-25), independently verified by lead**:
    `sw-gra.1`–`.5` all closed by `port1`. Package repo
    `sources/qwen3-asr-loom` `main` @ `91ad1cb` (head adds the "Generated
    with" attestation: DeepSeek V4.1 Flash 1214 via OpenRouter, session cost
    $1.38), clean, **pushed**; optimization pass at `af9ede7`
    (code `52d2475`). Verified baseline (pre-optimization):
    code `76865c2`, validation `db947e2`, offline-fetch `91f867a`, handoff
    `b8813a0`, benchmarks `17ff05d`. Lead verification re-ran: Loom unit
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
    after handoff), since superseded by optimization `af9ede7` + attestation
    `91ad1cb`.
  - **Granite Speech 5.0 470M TurboCTC — CLOSED 2026-12-25** (`sw-gra.6`
    closed by `porting-granite`; `sw-gra.12.1`–`.12.4` optimization round
    closed, lead verified under `gpu-lock`; repo
    `stellarmuppet/granite-speech-loom` @ `47fed02` pushed/synced clean;
    port `bbce007`/`6b99a39`, optimization `.12.2` `5f967a9`, `.12.1`
    `087206a`, `.12.3` `2b51e14`, `.12.4` `8f2627e`; README "Generated
    with" attestation $1.31 `47fed02`). Checkpoint
    `ibm-granite/granite-speech-5.0-470m-turboctc@b8e0718e` archived
    read-only, checksums 14/14 OK, 0 write bits, manifest record. Final
    W7900 204 W warm TTFS p50/p95 (1/8/15/20 s): 7.9/8.2, 14.3/14.7,
    30.2/32.4, 21.9/23.1 ms; RTF 0.001–0.008; CPU RTF 0.178–0.182;
    weights 0.95 GB; weighted WER 0.0430 (4 English clips; med_8s 0.10
    BF16 filler/word near-tie, long_20s equal to Qwen 0.0278). Lead re-ran
    smoke/boundary/bench at `8f2627e` (7.9/14.7/30.4/22.6 ms p50, WER
    0.0430). Granite is 16–19× faster GPU / ~10× CPU / 4.3× smaller than
    optimized Qwen3-ASR-1.7B (no Chinese/52-lang coverage). **Advice:** Qwen
    stays primary transcript-of-record/multilingual; Granite is the fast
    English/small-model companion rung; broaden WER beyond 4 clips
    (+ multilingual spot-check) before making it primary English ASR; defer
    optional P3 micro-fusions `sw-gra.12.5`–`.12.8`. Goal prompt:
    [`docs/goals/granite-speech-470m-port.md`](../goals/granite-speech-470m-port.md).
  - **wave 2 still ready (`sw-gra.7`–`.10`, unassigned P2; one repo per
    port, follow the model-implementation guide)**: `.7` Cohere Transcribe 2
    family, `.8` Nemotron 3.5 ASR Streaming 0.6B, `.9` Qwen3-ASR follow-ons
    (0.6B/Confucius4-R2T2/ForcedAligner), `.10` Parakeet-Realtime-EOU-120M.
  - Goal prompt: [`docs/goals/qwen3-asr-1.7b-port.md`](../goals/qwen3-asr-1.7b-port.md).
  - `sources/qwen3-asr-loom` is owned by `port1` (now pushed/synced at
    `91ad1cb`); don't edit without coordinating.
  - `sources/granite-speech-loom` is owned by `porting-granite` (pushed/synced
    at `47fed02`); don't edit without coordinating.
- **Epic `sw-tts-nlt` — TTS provider ladder (D19/ADR-0006, quality-first nice
  voices)**: Pocket TTS (`hrx-library/model/kyutai/pocket-tts`, CC-BY-4.0)
  stays bring-up only. **Qwen3-TTS-12Hz 1.7B port CLOSED 2026-12-25**
  (`sw-tts-nlt.1` closed by `tts-port1`; repo
  `stellarmuppet/qwen3-tts-loom` @ `c0f35bd`, pushed/synced clean; code
  `b704c36`, validation `714ccc1`; README benchmarks + "Generated with"
  attestation $1.33 `c0f35bd`). Validated V1–V5: tokenizer exact, codec
  76.01 dB native-F32 SNR / corr 0.999999988, Base x-vector corr 0.999998;
  compile 325/325 (159 roots) + isolated bench 16/16 + unit/sanitizer 4/4
  + smoke/boundary + offline `loom-fetch` serving; V3 GPU clean WER 0.0 /
  stressed 0.0106 / Chinese CER 0.0, review set 0.2281 (documented BF16
  near-tie/pronunciation), CPU subset parity 0.0; V4 35-clip blind bake-off
  incl. Pocket TTS baseline at `scratch/bakeoff/` (lead listened: no obvious
  quality issues; formal feature ratings deferred; provisional companion
  voice suggestion `custom` + `ryan` + "Dry and sarcastic." + seed 0; a
  fresh listenable sample is `scratch/companion-ryan-dry.wav`); V5 baseline
  GPU TTFA p50 372–392 ms, RTF 1.383/1.789/2.388. **Optimization passes
  1–3 all closed** (`sw-tts-nlt.2.1` algorithm compact decoder context
  `0efa43b`; `.2.2` first-pass fusions `388daec`; `.2.3` tiled F32 codec
  conv/linear kernels `7e5977c`): GPU RTF **0.525 / 0.529 / 0.551**
  short/medium/long (2.63×/3.38×/4.34× cumulative), TTFA p50 **289–299 ms**
  (≤500 ms p50 budget), long chunk cadence ~0.65–0.69 s per 1.28 s chunk,
  bit-exact PCM (28/28 V3 WAVs), same V1/V2/V3 gates, CPU RTF ~15.1–15.7.
  External comparison (official report H100-class RTF 0.313 / 101 ms
  first-packet; vLLM-Omni L4 0.35 / 72 ms; faster-qwen3-tts 4090 0.237 /
  174 ms) is recorded in bead comments; **future architecture pass
  `sw-tts-nlt.2.4`** (open P2, ready; codec state reuse removing full
  72-frame recompute, talker/codec overlap, internal batching, time-to-
  first-frame metric, smaller first chunk if ABI allows; stopping bar RTF
  0.5–0.6) is deferred — stopping bar for passes 1–3 (RTF 0.55–0.65) was
  already met. All six checkpoints (1.7B CustomVoice/VoiceDesign/Base, 0.6B
  CustomVoice/Base, Tokenizer-12Hz) archived read-only with checksums +
  manifest records. Goal prompt:
  [`docs/goals/qwen3-tts-port.md`](../goals/qwen3-tts-port.md). Follow-up
  beads for Kokoro-82M/Chatterbox/etc. TTS candidates and 0.6B variant still
  to be filed; final companion voice selection remains human-open.
- **Voice POC serving notes (2026-12-26, user; GPU 0 since 2026-12-27):**
  manual/demo serving does not use `tools/gpu-lock`; media serving runs on
  GPU 0 (`amdgpu://0`, display/media card).
  `scripts/poc-voice-servers.sh` runs a single `loom-serve` on GPU 0 at :18084 hosting
  Granite ASR + Qwen3-TTS CustomVoice via deployment documents referencing the
  cards with presets `default`/`custom`; agents wrap the script themselves).
  `talk` streams aligned PCM16 chunks into `audio.append_pcm` (persistent
  streaming resampler, fixes static); TUI raw input preserves OPOST/ONLCR
  (fixes newlines). Latest live single-server POC numbers: Granite 96.6 ms
  warm/first, TTS ttfa 271 ms / rtf 0.503, once-text chat 1003 ms /
  end-to-audio 1293 ms.
- **Streaming audio back-plane = active direction (2026-12-27, ADR-0008,
  epic `sw-aw7`):** new owned repo `stellarmuppet/loom-serve-voice`
  (`sources/loom-serve-voice`, head `1f2b3b1`) as a reference streaming
  voice server expected to be subsumed by upstream `loom-serve` (not a
  permanent fork; upstream hrx-system conventions/build setup). Candidate
  `loom.stream.v1` mirrors Loom native continuing recognition stream semantics
  (credits/backpressure, explicit EOF, transcript revisions/finals, activity
  intervals, per-stream stats, cancel) plus a proposed generic `observation`
  score event (EOU/turn-complete/semantic-VAD/audio events); server emits
  observations, hub/decision layer owns policy. Plan
  `docs/design/streaming-audio.md`; repo docs `protocol.md`,
  `upstream-alignment.md`, `spike.md`. **`.1` protocol shell + fixture
  backend/server closed @ `aaae625`; `.2` Moonshine Streaming Tiny
  continuing-input backend closed @ `1f2b3b1`** (native Loom recognition
  stream service on GPU 0 `amdgpu://0`, no `gpu-lock`; transcript-only wire
  profile, `input_credit_frames=320`, `max_input_frames=655360`, 4 resident
  slots; exact reference transcript on 3.84 s `short.pcm`, open->complete
  ~1.29–1.35 s, first transcript ~0.09–0.17 s; concurrent/partial/silence and
  fixture coexistence validated; `scripts/moonshine_smoke.py` client; host
  bridge links upstream `@hrx` implementation targets with temporary
  `--nocheck_visibility`, documented for `.4` consult). **`.3` closed
  2026-12-27**: media-hub `[models.roles.asr_stream]` `loom.stream.v1` WS
  client + resampler + deterministic `StreamPolicy` (threshold/action
  delay/fallback timeout/hard cap), web Tap-to-Start worker (existing toggle
  PTT; no partial captions/UI options) committing via final Granite, stream
  error fallback, doctor/status stream role health, tests + GPU 0 live smoke
  (Moonshine tap-done exact Granite transcript ~2.43 s; fixture auto
  `fallback_timeout` commit at ~0.73 s with 19 activity/19 observation/28
  transcript events, final Granite transcript ~0.75 s). **`.5` closed @
  `51f683a` (code `22e2a82`)**: Granite 470M half-streaming (`streaming`/
  `streaming_cpu` presets; block-wise encode/cache + EOF tail finalize;
  cold unchanged; GPU 0 commit-final ~17.1 ms vs cold ~38.7 ms for 20 s, CPU
  ~1.72 s vs ~4.40 s; tests/goldens/guards/cancel; architectural 10.24 s
  block limit documented). **`.6` closed @ `508c5b7`**: Qwen3-ASR
  half-streaming (cached 1 s mel/AuT windows + decoder KV prefill, `cold`
  preserved; WMMA residual aliasing fix; 26/26 stream==cold parity, 14/14
  native stream; GPU 0 paced commit-final 51.2/235.5/395.7 ms for 2/8/20 s,
  active RTF 0.032–0.035; **heavy CPU performance sweeps descoped per user
  direction**; recommendation Granite fast English default/fallback, Qwen
  multilingual/quality default/fidelity fallback). **Host follow-up
  `loom-serve-voice@7591e62`**: C++ importer linked
  (`--@hrx//loom/config/import:enable=cxx`) so committed `.cxx` cards work
  directly (Granite `streaming` WS GPU 0 exact transcript ~117 ms
  open→complete, single final event); cancelled/errored native rows retire
  via service owner pump (6 sequential cancel/reopen cycles). Next: `.4`
  upstream alignment consult and `.7` EOU/activity fan-out.
  **Half-streaming required** for Granite 470M and Qwen3-ASR-1.7B (feed packets to
  encode/cache, fast final at commit); if latency hides well, Qwen3-ASR
  becomes default ASR with Granite fast fallback, optimizing
  time-to-first-token/audio. Align with upstream `#2056` `/v1/realtime` and
  native stream contracts; consult lead on concrete design after prototype.
  Tasks `sw-aw7.1`–`.7`; media/streaming models GPU 0 only (no `gpu-lock`);
  GPU 1 / `qwen4-loom` dedicated to Qwen4.
- **Qwen4-35B-A3B primary LLM port (epic `sw-3g9`, started 2026-12-27):**
  owned repo `sources/qwen4-loom` (`stellarmuppet/qwen4-loom` bootstrap
  `afe6d29`) for the publisher's native FP8 checkpoint + host-paged expert
  caching; text/chat Loom ABI 2, C++/loomcxx, dual gfx11 + x86-64 CPU, on
  GPU 1 (`amdgpu://1`) single-card under `tools/gpu-lock`. Checkpoints
  verified + archived read-only (Qwen/Qwen4-35B-A3B BF16 subset, Qwen/Qwen4-
  35B-A3B-FP8, RadixArk/Qwen4-35B-A3B-Dflash2) plus archived preview package
  artifact; goal prompt `docs/goals/qwen4-port.md`; task sequence `.1`
  foundation, `.2` FP8/expert-cache/PLE motifs, `.3` forward core, `.4` text
  service/card, `.5` validation gate; follow-ups `.6` DFlash2/MTP, `.7`
  optimization, `.8` media-hub chat/web integration. Vision projector deferred;
  multi-GPU/TP out of scope. Ready for a standalone porting agent.
- **Web surface = primary interface (2026-12-26, user; epic `sw-0jb`):**
  **`.1`–`.5` and `.8` landed/closed 2026-12-27** (shared `media-hub-voice` pipeline; hub
  `crates/web` listener + embedded SPA/PWA + `/ws mh.surface.v1` subset;
  mobile-first multimodal UI; Web Audio/AudioWorklet engine with PTT,
  80 ms-lead TTS playback, waveforms, cancel/interrupt, controls, reconnect;
  multimodal attachment pipeline: local content-addressed store under
  `<state_dir>/attachments/<sha256>/`, upload/metadata/thumbnail GET routes,
  `attachment.added`/`transcript.attachments`/`attachment_ids` turn metadata,
  SPA camera/gallery/video/audio picker, client thumbnails, pending chips,
  and image/video/audio blocks in the thread). Desktop headless Chrome
  validation passed (PTT transcript → reply → 5.2 s audio clip, timings
  ASR 15 ms / chat 1.43 s / TTS 269 ms / first audio 1.71 s; cancel +
  reconnect; zero browser errors; photo+video+audio upload with pending
  chips and rich user bubble + PTT attachment turn). Live WS client PTT turn
  against Granite+OpenCode+Qwen3-TTS passed. Attachment bytes are stored and
  referenced but not yet forwarded to chat/vision models. **`.8` closed:**
  runbook `docs/runbook-web.md` + `scripts/poc-voice-web.sh` helper tested
  (starts GPU0 Loom + hub, prints `https://muppet1.tail6888d4.ts.net/`,
  cleans up); Tailscale Serve HTTPS enabled (`sudo tailscale serve --bg
  --https=443 http://127.0.0.1:8787`, tailnet-only proxy); desktop headless
  Chrome completed a full PTT turn over HTTPS/WSS (ASR 86 ms / Chat 1.75 s /
  TTS 279 ms / first audio 2.12 s / 8.16 s audio clip; 0 errors); **user
  validated out of the box on desktop and mobile, direct and installed as a
  standalone PWA** (phone/cellular-specific timings not separately logged).
  User-noted occasional glitchy TTS / slight mispronunciations deferred as
  TTS model/voice quality follow-up (`sw-tts-nlt.3`), not app transport/UI.
  iOS Safari manual smoke remains. Next: `.6` Opus-over-WS; `.7` deferred
  WebRTC spike. Single-page web app on Android Chrome (primary) +
  desktop Chrome (testing/desk), iOS Safari standards-compatible; integrated
  into `media-hub serve` (`[web]` config, new `crates/web`) and sharing the
  voice pipeline with `talk`, not a throwaway server. WS + PCM16 (24 kHz mono)
  v0 over Tailscale Serve HTTPS (`127.0.0.1:8787` →
  `https://muppet1.<tailnet>.ts.net/`); toggle PTT + cancel/stop/back, mic/
  speaker/volume/echo controls, live mic/playback waveforms, chat transcript
  with multimodal message model (photos/short video/short audio attachments),
  PWA shell. Opus-over-WS codec upgrade planned before long (format=2 in
  `mh.surface.v1`, no WebRTC); WebRTC only as deferred spike if cellular
  jitter makes WS+Opus insufficient. Plan: `docs/design/web-surface.md`; tasks
  `sw-0jb.1`–`.8` (pipeline, server, UI shell, audio engine, attachments,
  Opus, WebRTC spike, validation).
- **Voice POC decisions (2026-12-26, user):** chat for the POC is an
  OpenRouter model through an **OpenCode session** (no new resident LLM ports;
  local Qwen4/Qwen3-Coder chat can follow once the voice plane is solid);
  **Granite is the primary live hot-mic ASR** while Qwen3-ASR-1.7B remains the
  higher-fidelity pass on raw utterance audio for agent submissions
  (`sw-gra.13`; budget allows both); TTS provisional voice accepted
  (`custom` + `ryan` + "Dry and sarcastic." + seed 0) with a separable voice
  audition TUI `sw-tts-nlt.3`; the `talk` TUI is a pit stop before wake word /
  hot mic (M4); Loom half-streaming generality can be replaced by a
  purpose-built server later if needed. Live POC numbers (W7900 GPU 1 under
  `gpu-lock`, daemon PipeWire + headset): Granite warm ~36 ms on a 15 s clip,
  Qwen3-TTS TTFA 288 ms / RTF 0.51, end-of-turn->first-audio 1.5 s (typed
  `--once-text`) / 2.65 s (`--once-file`, includes 36 ms ASR) with OpenCode
  chat 1.2-2.3 s dominating; voice `ryan` sample `scratch/companion-ryan-dry.wav`.
- **`sw-4fe`** — model/dataset provenance and `/archive` workflow (open P2);
  align with porting agent checkpoint intake without editing its work.
- `sw-dt8` — design bead, closed on acceptance.

**Qwen4 standalone porting task (epic `sw-3g9`, ready now):** hand
`sources/media-hub/docs/goals/qwen4-port.md` to a standalone agent; start
`sw-3g9.1`; GPU 1 single-card under `gpu-lock`, media GPU 0 unchanged.

**GPU allocation + GPU 1 lock (updated 2026-12-27, user):**
- **GPU 1** (`amdgpu://1` / `rdna://1`, PCI `0000:4c:00.0`, DRM `card0`,
  "Card1") is the primary compute card and is dedicated to the **primary LLM
  (Qwen4)**, constrained to that card; agent LLM development/benchmarks wrap
  the whole functional/perf lifecycle in `tools/gpu-lock run --owner <agent>
  --bead <id> --mode functional|benchmark -- ...` (kernel `flock` on
  `.locks/gpu1.lock`, auto-releases on exit/crash/kill -9; benchmark mode
  requires idle GPU 1 unless `--allow-busy`).
- **GPU 0** (`amdgpu://0` / `rdna://0`, PCI `0000:23:00.0`, DRM `card1`,
  "Card0"/display card) hosts the desktop and **media models** (ASR, TTS,
  speech, etc.) alongside it; media workloads use `--device=amdgpu://0` and do
  **not** use `gpu-lock`. `gpu-lock` preflight ignores explicit GPU 0 media
  processes and reports `gpu0` display/media state separately. Numbering trap:
  Loom/amdgpu index and DRM card index are reversed on this host.
- Announced in workspace MOTD/AGENTS and model-implementation guide §3/§8;
  media POC script now targets GPU 0; wrap whole lifecycles and use unique
  ports. Historical media numbers below were measured on GPU 1 before the
  split (same W7900 model card).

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

1. **Streaming audio back-plane (epic `sw-aw7`, active; ADR-0008)**:
   - **`.1` closed @ `aaae625`** (protocol shell `loom.stream.v1` +
     deterministic fixture backend + WebSocket server/CLI + conformance
     tests) and **`.2` closed @ `1f2b3b1`** (Moonshine Streaming Tiny
     continuing-input backend over native Loom recognition stream service on
     GPU 0, transcript-only wire profile + `scripts/moonshine_smoke.py`;
     evidence in `sources/loom-serve-voice/docs/spike.md`; `./scripts/ci.sh`
     5 tests pass).
   - **`.3` closed 2026-12-27**: media-hub streaming recognition role
     (`asr_stream` WS role, client/resampler/policy in
     `crates/models/src/stream.rs`, web Tap-to-Start worker in
     `crates/web/src/streaming.rs`, doctor/status health) + Tap-to-Start
     deterministic policy with final Granite commit, no partial captions/UI
     bloat, tests + GPU 0 live smoke (Moonshine tap_done and fixture
     fallback_timeout auto-commit). Findings/design questions recorded in
     `streaming-audio.md` for `.4`.
   - **`.5` Granite 470M half-streaming closed @ `51f683a`** (block-wise
     encode/cache, EOF tail finalize, cold unchanged; GPU 0 commit-final
     ~17.1 ms vs cold ~38.7 ms for 20 s, CPU ~1.72 s vs ~4.40 s; tests/
     goldens/guards/cancel; architectural 10.24 s block limit documented).
     **`.6` Qwen3-ASR-1.7B half-streaming closed @ `508c5b7`** (cached 1 s
     mel/AuT windows + decoder KV prefill, `cold` preserved; 26/26 parity,
     14/14 native stream; GPU 0 commit-final 51.2/235.5/395.7 ms for 2/8/20 s;
     **CPU performance sweeps descoped per user direction**; recommendation:
     Granite fast English default/fallback, Qwen multilingual/quality default/
     fidelity fallback). Host follow-up `loom-serve-voice@7591e62` added C++
     importer for `.cxx` cards and fixed cancel/error row retirement.
   - **Direct Qwen A/B (2026-12-27, `qwen3-asr-loom@46651fc`):** warm native
     paced EOF→final half_stream vs cold 70.6/69.6 ms (2 s, tied),
     248.9/259.1 ms (8 s, 1.04×), 384.0/428.4 ms (20 s, 1.12×), exact equal
     transcripts; finite HTTP same-run warm p50 ~1% faster / ~2% slower / ~7%
     slower; active compute ~unchanged. Keep Granite English default; keep
     Qwen multilingual/quality/fidelity path.
   - **`.4`** upstream alignment consult (`hrx-system #2056` `/v1/realtime`
     + native stream contract + public embedding/visibility gap from `.2`
     host bridge) once `.3` prototype exists; **`.7`** model/EOU fan-out
     (Parakeet EOU / Kyutai / EOU score sources) later.
2. **Qwen4 port (epic `sw-3g9`, standalone agent active on GPU 1 —
   DO NOT TOUCH `sources/qwen4-loom` until it is time to review)** — repo
   `sources/qwen4-loom`; checkpoints/archives read-only; goal prompt
   `docs/goals/qwen4-port.md`; task chain `.1` foundation → `.2` native FP8/
   host bank/MRU cache/PLE paging → `.3` forward core → `.4` text ABI 2/card →
   `.5` validation gate; `.6` DFlash2/MTP, `.7` optimization, `.8` media-hub
   chat/web integration follow. GPU 1 single-card under `gpu-lock`; vision/TP
   out of scope.
3. **Primary web surface (epic `sw-0jb`; plan `docs/design/web-surface.md`,
   runbook `docs/runbook-web.md`) — closed through validation 2026-12-27**
   (media-hub commits through `ec6056d`): `.1` shared voice pipeline, `.2`
   hub listener/WS subset, `.3` SPA/PWA shell, `.4` audio engine/waveforms/
   controls/PTT·cancel, `.5` multimodal attachments, `.8` Tailscale Serve
   HTTPS runbook + desktop HTTPS/WSS validation + **user validation on
   desktop/mobile direct and installed PWA**. TTS mispronunciations deferred
   as model/voice quality follow-up (`sw-tts-nlt.3`). Remaining: `.6`
   Opus-over-WS, `.7` deferred WebRTC spike (P3).
4. **M2 (`sw-fr2.3`) in progress — voice POC live** (`sw-fr2.3.1` closed):
   `scripts/poc-voice-servers.sh` (one `loom-serve` on GPU 0 `amdgpu://0` at
   :18084 with Granite ASR + Qwen3-TTS; no `gpu-lock`), `media-hub --config
   examples/poc-voice.toml serve`, and `scripts/poc-voice-web.sh` for the web
   surface. Chat uses OpenCode/OpenRouter; persona at
   `<state_dir>/companion/AGENTS.md`; PTT while speaking cancels and listens.
   Remaining M2: `models.bench`, broader Loom CPU-fixture conformance;
   streaming/control-sensor work is now owned by `sw-aw7`. Then M3
   (`sw-fr2.4`) unblocks; M3/M6 turn-loop surfaces will be shaped by the
   streaming back-plane.
5. **Settled model ports:** Qwen3-ASR (`91ad1cb`), Granite (`47fed02`),
   Qwen3-TTS (`c0f35bd`), Qwen4 repo `qwen4-loom` (agent working). Follow-ups:
   TTS architecture pass `sw-tts-nlt.2.4` (P2 deferred), TTS voice audition
   TUI `sw-tts-nlt.3` (P2), two-pass ASR policy `sw-gra.13` (P2), Granite P3
   `.12.5`–`.12.8`, wave-2 ASR ports `sw-gra.7`–`.10` (P2; `.7` may feed
   `sw-aw7.7`).
6. Advance `sw-4fe` (archive/provenance workflow) — exercised for ASR, Granite,
   six Qwen3-TTS repos, Qwen4 checkpoints + preview artifact; capture lessons.
7. M4/M6 need new model ports (decision model, Smart Turn/VAD/EOU, wake word
   "muppet", TTS candidates) — align with `docs/design/audio-endpointing-research.md`
   and `sw-aw7.7`; file beads/agents following the model-implementation guide.
8. Upstream coordination: `loom-serve-voice` is the sanctioned reference
   streaming bootstrap (ADR-0008); refresh `docs/analysis/loom-upstream-wip-inventory.md`
   before integration, align with `#2056`/`/v1/realtime`, and do not edit
   `hrx-system`/ROCm remotes without lead approval.

## Quick commands

```sh
cd /home/stella/media-hub-ws
programs/br/bin/br show sw-dt8        # design bead + comments (closed)
programs/br/bin/br show sw-fr2        # v0 implementation epic + milestones
programs/br/bin/br show sw-gra        # ASR ladder epic + children
programs/br/bin/br show sw-aw7        # streaming audio back-plane epic + children
programs/br/bin/br ready              # sw-aw7.1, sw-fr2.3 (M2), sw-4fe, sw-gra.7-.10, sw-tts-nlt.2.4, sw-gra.12.5-.8

# streaming audio reference server (Bazel; use HRX tool root)
cd sources/loom-serve-voice && ./scripts/ci.sh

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
deviations. **Resume snapshot (2026-12-27; latest commits: media-hub `ec6056d` docs + streaming-audio docs commit, root after `4e2ef45` + streaming-audio housekeeping, loom-serve-voice `e8cf284`; qwen4-loom agent worked beyond `afe6d29` — do not touch):**
M0 (`sw-fr2.1`) and M1 (`sw-fr2.2`) closed; M2 model plane in progress
(`models` crate, `models.*` RPCs, CLIs, voice POC `talk` TUI closed) with
remaining `models.bench`/CPU-fixture conformance. Web surface epic `sw-0jb`
`.1`–`.5` + `.8` closed: hub web listener/`mh.surface.v1` subset, PWA SPA,
AudioWorklet engine/waveforms/controls/PTT/cancel, attachments, Tailscale
Serve HTTPS + user-validated desktop/mobile (direct + installed PWA); `.6`
Opus-over-WS and `.7` deferred WebRTC remain. **Streaming audio is the
active direction (ADR-0008, epic `sw-aw7`):** new repo `loom-serve-voice`
(`1f2b3b1`, candidate `loom.stream.v1`, expected to be subsumed by upstream
`loom-serve`); `.1` protocol shell+fixture **closed @ `aaae625`**, `.2`
Moonshine Streaming Tiny backend **closed @ `1f2b3b1`** (GPU 0 evidence
recorded), `.3` hub streaming role + Tap-to-Start policy spike **ready
next**, `.4` upstream alignment consult, `.5` Granite half-streaming, `.6`
Qwen3-ASR half-streaming + default-ASR TTFT eval, `.7` streaming model
fan-out. Prior "no streaming / no independent wire protocol" guidance is
obsolete. GPU 1 + `qwen4-loom` dedicated to parallel Qwen4 port (`sw-3g9`);
media/streaming models on GPU 0 without `gpu-lock`. GPU 1 lock free at last
check; no weights checked in. System: `pipewire-devel` 1.6.12 installed
for M1 headers/bindgen; headset RF checks done with headset on; model output
tones/captures in `scratch/audio/m1/`, live configs in `.tmp/m1-*`.
