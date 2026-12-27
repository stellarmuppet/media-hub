# Streaming audio back-plane — decisions, reference server, half-streaming ASR

Status: active direction (2026-12-27, user decisions). Epic **`sw-aw7`**.

## Decisions (2026-12-27, user)

- media-hub is now solidly in **streaming-audio territory**. Prior guidance
  that avoided streaming audio / independent streaming wire work (the
  WIP-inventory "not required / do not ship an independent Loom wire
  protocol" call and the strict no-streaming reading of D15) is **obsolete**;
  see [ADR-0008](adr/0008-streaming-audio-backplane.md).
- Build **our own streaming voice server** in a new owned repo:
  **`stellarmuppet/loom-serve-voice`** → `sources/loom-serve-voice`
  (bootstrap `e8cf284`). The README states this is a reference/incubation
  server expected to be **subsumed by upstream `loom-serve`** (ROCm/hrx-system)
  rather than a permanent fork. Follow upstream `hrx-system` conventions and
  build setup to the extent practical (Apache-2.0 WITH LLVM-exception, SPDX
  headers, Bazel, clang-format/editorconfig, tests, upstream alignment notes).
- **First backend:** use/adapt the existing **Moonshine Streaming Tiny** Loom
  package (`sources/hrx-library/model/moonshine-ai/moonshine-streaming-tiny`,
  MIT, streaming incremental encoder/decoder) just to bring up the server and
  validate the continuing-stream protocol. Fixture backend first; model
  implementation fan-out comes later once basics are in.
- **Half-streaming is required** for both **Granite Speech 470M** and
  **Qwen3-ASR-1.7B**: feed audio packets while the user speaks to update
  encoder/cached decoder state, then finalize quickly at commit. If latency can
  be hidden well, higher-quality Qwen3-ASR can become the **default ASR
  model** with Granite as the fast fallback; the optimization metric is
  **time-to-first-token / first-audio** (encode latency hidden behind speech),
  not just cold TTFS.
- **Align with upstream where possible** (Loom native continuing recognition
  stream contract, credit/EOF/typed-event/statistics semantics, upstream
  WebSocket transport, `#2056` `/v1/realtime` WIP naming/framing). Consult the
  lead on concrete design **once prototyped**; the hard part is expected to be
  alignment/direction and implementation complexity, less so the protocol
  sketch. No edits to `hrx-system`/ROCm remotes without explicit approval.
- **GPU rules unchanged:** media/streaming models run on **GPU 0**
  (`amdgpu://0` / `rdna://0`, PCI `0000:23:00.0`, DRM `card1`, display card)
  with **no `tools/gpu-lock`**. **GPU 1** (`amdgpu://1`, PCI `0000:4c:00.0`,
  DRM `card0`) is dedicated to Qwen4, single-card under `gpu-lock`; do not
  touch GPU 1 or `sources/qwen4-loom` unless it is time to review.

## Architecture

```
browser / surfaces
      │  mh.surface.v1 (WS + PCM16 24 kHz; later Opus)
      ▼
media-hub serve (web surface + turn controller/decision policy + event log)
      │  hub client role: continuing audio frames + typed events
      │  (loom.stream.v1 candidate protocol; credits, EOF, ack, cancel)
      ▼
loom-serve-voice  (reference server in sources/loom-serve-voice)
      │  fixture backend (protocol shell) → Moonshine Streaming Tiny backend
      │  → later Granite/Qwen3-ASR half-streaming + model fan-out
      ▼
Loom model packages / native continuing recognition stream semantics
      │  (upstream hrx-system loom-serve is the long-term home)
```

- **Server emits observations, hub owns policy.** Typed source-ordered events:
  transcript revisions/finals, activity probabilities over input intervals,
  named scalar observations (`turn_complete`/EOU, semantic-VAD horizons,
  audio-event labels). Threshold, action delay, fallback timeout, hard cap,
  commit/cancel, generation, chat/TTS and UI stay in media-hub (D6).
- **Protocol base:** serialize Loom's native continuing recognition stream
  contract (credits/backpressure, explicit EOF, transcript segment revisions +
  final flag, activity interval partitioning, per-stream stats, cancellation)
  instead of an unrelated API. Candidate protocol draft:
  `sources/loom-serve-voice/docs/protocol.md`; upstream mapping:
  `docs/upstream-alignment.md`.
- **New upstream-able piece:** a generic `observation` event (named scalar +
  frame/window/horizon) since Loom currently has transcript + activity only;
  model packages translate their own outputs (`<EOU>` token, semantic-VAD
  heads, Smart Turn/turn-1 scores) into normalized events. The wire protocol
  never contains model-specific token strings.
- **No runtime fork:** `loom-serve-voice` owns protocol/session/observation
  routing + a minimal continuing-input host; it must reuse Loom model packages
  and upstream recognition stream/service code rather than vendoring or
  forking the Loom runtime. Fixture backend is dependency-free.
- **Moonshine host validated (`sw-aw7.2`, `loom-serve-voice@1f2b3b1`):**
  the reference server can load `cache/loom/moonshine-streaming-tiny` model
  card through upstream `loom_serve_model_configuration_*` /
  `loom_serve_recognition_load_*` and serve it through the native
  `loom_serve_recognition_stream_service_*` continuing stream on GPU 0
  (`amdgpu://0`, no `gpu-lock`). Wire profile: models `moonshine`,
  `moonshine-ai/moonshine-streaming-tiny`, `moonshine-streaming-tiny`;
  transcript output only (activity/observation -> `unsupported_output`);
  omit `language`/`prompt` (or `"en"` / no prompt); 16 kHz mono PCM16 geometry
  (host converts to F32LE); limits `max_input_frames=655360`,
  `input_credit_frames=320` (20 ms native quantum), `max_unacked_events=64`;
  native consumption drives `input.credit`; statistics include `native_*_ms`
  timing breakdown. `loom-serve-voice` embeds the fixture model alongside
  Moonshine. Prototype host links upstream implementation targets via the
  local `../hrx-system` override with `build --nocheck_visibility` (no
  `hrx-system` edits); upstream public embedding/aliases remain a `.4`
  alignment question. GPU 0 validation: exact reference transcript
  `"Good day, streaming speech should remain clear when the listener
  interrupts."` on 61,440-frame `short.pcm` (3.84 s), 10 transcript events /
  296 batches, open->complete ~1.29-1.35 s (RTF ≈0.34-0.35), first transcript
  ~0.09-0.17 s; chunk 160/320, 3 concurrent streams, 100-frame partial EOF
  and 1 s silence empty transcripts, fixture coexistence, graceful SIGTERM
  exit 0. Test client `scripts/moonshine_smoke.py`. CPU Moonshine reference
  is unavailable upstream (AMDGPU-only kernels); fixture tests cover CPU.
- **Finite fallback remains:** cold `/v1/audio/transcriptions` via
  `loom-serve` stays for PTT/final fallback and for Granite until
  half-streaming lands. Final transcript of record at commit remains
  full-context (cold or half-streamed); no user-visible partial captions by
  default (D11).
- **Reference research:** `docs/design/audio-endpointing-research.md` (EOU/VAD
  model survey, priors, training territory, Loom integration gap). Streaming
  back-plane now takes priority over live `loom-serve` endpointing prototypes.

## Task map (`sw-aw7`)

| Bead | Task | Pri | Depends | Notes |
| --- | --- | --- | --- | --- |
| `sw-aw7.1` | loom-serve-voice: protocol shell (`loom.stream.v1`) + fixture-backed streaming server + conformance tests | P1 | — | **Closed 2026-12-27 @ `aaae625`** — fixture protocol shell + WebSocket `/v1/stream` server + 5 tests, `./scripts/ci.sh` passes |
| `sw-aw7.2` | loom-serve-voice: bring up Moonshine Streaming Tiny backend (continuing input) and validate protocol | P1 | `.1` | **Closed 2026-12-27 @ `1f2b3b1`** — native Loom recognition stream service host on GPU 0 (`amdgpu://0`, no `gpu-lock`), transcript-only profile (`input_credit_frames=320`, `max_input_frames=655360`, 4 resident slots), exact reference transcript on `short.pcm` (open->complete ~1.29-1.35 s, first transcript ~0.09-0.17 s), concurrent/partial/silence/fixture-coexistence validated; `scripts/moonshine_smoke.py` client; upstream host bridge uses `@hrx` targets + `--nocheck_visibility` pending `.4` consult |
| `sw-aw7.3` | media-hub: streaming recognition role + Tap-to-Start policy spike against loom-serve-voice | P1 | `.1`, `.2` | **Closed 2026-12-27** — `[models.roles.asr_stream]` WS client (`crates/models/src/stream.rs`), deterministic policy, web PTT/Tap-to-Start worker (`crates/web/src/streaming.rs`), doctor/status role health, tests + GPU 0 live smoke (Moonshine tap-done + fixture auto-commit); Granite remains final; no partial captions/UI options |
| `sw-aw7.4` | Upstream alignment consult: compare `loom.stream.v1` + Moonshine host with `hrx-system #2056 /v1/realtime` + native recognition stream | P2 | `.3` | Read-only study + concrete proposal; consult lead after prototype; no upstream writes |
| `sw-aw7.5` | Granite Speech 470M half-streaming mode (continuing encode/cache, fast final) in `granite-speech-loom` | P1 | `.1` | **Closed 2026-12-27 @ `51f683a` (code `22e2a82`)** — source-owned `half_streaming` option + `streaming`/`streaming_cpu` presets; blocks encode/cache greedily while speech streams, EOF finalizes tail/CTC collapse once; cold default unchanged; GPU 0 + CPU tests/goldens; commit-final ~17.1 ms (20 s) vs cold ~38.7 ms on GPU 0, ~1.72 s vs ~4.40 s on CPU; architectural block limit documented |
| `sw-aw7.6` | Qwen3-ASR-1.7B half-streaming mode (cached encoder/KV) + default-ASR TTFT evaluation | P1 | `.1` | **Closed 2026-12-27 @ `508c5b7`** — half-streaming cached 1 s mel/AuT windows + decoder KV prefill, `cold` preset preserved; fixed shared WMMA residual aliasing; 26/26 stream==cold parity, 14/14 native stream, GPU 0 paced commit-final 51.2/235.5/395.7 ms (2/8/20 s); **CPU performance sweeps descoped per user direction**; recommendation: Granite fast English default/fallback, Qwen multilingual/quality default/fidelity fallback (not unconditional low-latency default yet); direct warm native A/B (same host/binary, 20 ms paced) EOF→final half vs cold 70.6/69.6 ms (2 s, tied), 248.9/259.1 ms (8 s, 1.04×), 384.0/428.4 ms (20 s, 1.12×), exact equal transcripts; finite HTTP same-run warm p50 ~1% faster / ~2% slower / ~7% slower; active compute ~unchanged; docs `qwen3-asr-loom@46651fc` |
| `sw-aw7.7` | Streaming model fan-out: Parakeet EOU / Kyutai / EOU score backends behind `loom.stream.v1` (later) | P2 | `.3` | After basics; normalized observation backends; policy sweeps on own recordings |

Dependencies: `.2`←`.1`; `.3`←`.1`,`.2`; `.4`←`.3`; `.5`←`.1`; `.6`←`.1`;
`.7`←`.3`. No cycles. Existing `sw-fr2.4` (M3) and `sw-fr2.7` (M6) remain in
the tracker; streaming audio may reshape their surfaces/turn-loop internals,
not delete them. `sw-gra.8` (Nemotron streaming port) and `sw-gra.10`
(Parakeet EOU port) are wave-2 candidates that `.7` may draw on.

## Tap-to-Start hub integration (`sw-aw7.3`, 2026-12-27)

Implemented in `sources/media-hub`:

- **Streaming recognition role (`[models.roles.asr_stream]`)**:
  - `media-hub-models::stream` implements a candidate `loom.stream.v1`
    WebSocket client (`StreamClientConfig`/`StreamConnection`): `stream.open`
    with model/input geometry/optional language/prompt/outputs, `opened`
    capabilities/geometry/limits, `input.credit` accounting, binary 16-byte
    header PCM16 frames (contiguous `start_frame`), cumulative `events.ack`,
    `input.eof`, `cancel`, typed transcript/activity/observation events,
    terminal `completed` stats and `error`/`closed` handling.
  - `Pcm16Resampler` wraps the existing `media-hub-audio` windowed-sinc
    resampler (surface 24 kHz → model geometry, e.g. 16 kHz); tests cover
    resampled frame geometry and credit enforcement.
  - Role config requires an explicit `ws://` endpoint (e.g.
    `ws://127.0.0.1:8088/v1/stream`) and deployment (`moonshine`, `fixture`,
    later default ASR model). `crates/hub/src/models.rs::role_health` probes
    the streaming endpoint over TCP and returns an `adapter:"stream"`,
    `protocol:"loom.stream.v1"` model entry for `doctor`/`models status`.
  - `examples/poc-voice.toml` has a commented example role. Invalid
    `asr_stream` endpoint/policy config fails config validation.
- **Deterministic hub policy (`StreamPolicy`)**:
  - `turn_complete` observation `>= turn_complete_threshold` (default 0.8)
    arms commit after `action_delay_ms` (default 200); a below-threshold
    observation before the deadline disarms it.
  - `activity` speech probability `>= speech_threshold` (default 0.5) marks
    speech; trailing silence for `fallback_timeout_ms` (default 3000, 0
    disables) commits (`fallback_timeout`); resumed speech clears the timer.
  - `hard_max_ms` (default 30000) auto-commits the bounded window
    (`hard_max`); Tap Done commits (`tap_done`); user cancel returns
    `Cancel(cancelled)`.
  - Pure policy unit tests cover threshold/action delay/disarm, fallback
    timeout with resumed speech, hard cap, tap-done/cancel, config parsing.
- **Web surface integration (minimal UI, no option bloat)**:
  - The existing toggle PTT button is the explicit **Tap-to-Start / Tap-to-Done**
    bounded listening window when `asr_stream` is configured (no idle mic, no
    new toggle/beta/options; surfaces unchanged otherwise). Half-duplex PTT
    while speaking still cancels TTS and starts a fresh listening generation.
  - While listening, the hub buffers the 24 kHz mono PCM16 utterance as before
    and a background worker (`crates/web/src/streaming.rs`) resamples/forwards
    audio under credits, consumes/acks typed server events, feeds policy, and
    emits `web.stream.open` / `web.stream.commit` / `web.stream.cancel` /
    `web.stream.error` trace events with event counts/timing. Stale
    generation notices are ignored; worker tasks are aborted when the
    listening window closes/is replaced/cancelled.
  - Policy/user commit closes streaming and triggers the **existing final
    transcript path (Granite `/v1/audio/transcriptions` full-context WAV) →
    chat → gate → TTS**; streaming transcript revisions never become
    user-visible captions. On streaming connect/transport error the worker
    records `web.stream.error` and keeps the buffered listening window so Tap
    Done still commits via final Granite (graceful fallback).
  - Existing web tests cover auto commit via `turn_complete` observation
    (asserts final Granite transcript, no partial caption, acks/credits
    observed, event counts) and stream error → Tap Done fallback. Full
    `./scripts/ci.sh` (fmt + clippy + all workspace tests) passes.
- **Live GPU 0 smoke (2026-12-27, Moonshine `loom-serve-voice` on
  `--device=amdgpu://0`, no `gpu-lock`; existing POC Granite/TTS loom-serve at
  `:18084`)**:
  - Moonshine real backend via hub web `/ws`: `web.stream.open` model
    `moonshine`/`loom.stream.v1` 16 kHz; Tap Done at 2.4 s → policy commit
    `tap_done` → final Granite transcript
    `"Good day. Streaming speech should remain clear when the listener
    interrupts."`; states `listening → thinking`; total ~2.43 s.
  - Fixture backend auto-policy (fallback silence): `web.stream.open` model
    `fixture`; 19 activity, 19 observation, 28 transcript events consumed +
    acked; `web.stream.commit` reason `fallback_timeout` at 733 ms; final
    Granite transcript same reference text; states `listening → thinking`;
    total ~0.75 s (audio sent + 1 s trailing silence).
  - `doctor` and `models.health` report `asr_stream=moonshine@ws://…[ready]`
    alongside Granite/TTS/chat roles.

### Findings / design questions for `.4` upstream consultation

- **Moonshine emits transcript only.** No activity/observation EOU signal, so
  auto-policy cannot fire from Moonshine alone; Tap Done and `hard_max` bound
  the window (fixture/scripted/future `.7` EOU backends exercise auto-commit).
  Need model fan-out (§ `.7`) or a separate local VAD/EOU source for full
  hands-free Tap-to-Start; evaluate whether VAD/activity belongs in
  `loom.stream.v1` source capabilities or hub-local DSP first.
- **Policy clocks are event-arrival wall time** (`now_ms` since stream open in
  the worker); upstream/EOU sources that annotate frame/horizon times may want
  policy deadlines tied to audio frame time for deterministic replay/offline
  sweeps. Consider exposing both in observation events or trace.
- **Wire/role naming:** `asr_stream` is hub-local; upstream `/v1/realtime`
  `#2056` alignment should decide whether the stream profile is a nested
  recognition stream or a top-level realtime session and how hub role config
  maps. Current endpoint is explicit `ws://` local only (no `wss://` client in
  hub; Tailscale Serve terminates TLS at the web surface → hub loopback).
- **Cancellation/cleanup:** hub worker abort closes the WS (server implicit
  cancel); explicit `cancel` is sent by worker on policy commit/error. Upstream
  may want a graceful close/half-close guarantee and metrics/trace for
  dropped frames when the 256-message audio queue overflows.
- **Final transcript-of-record** stays a separate full-context Granite call
  (`asr` role); half-streaming Qwen3-ASR/Granite commit path (`sw-aw7.5`/`.6`)
  should later be evaluated as the commit decode source while keeping the same
  policy/observation boundary.
- **Privacy:** the Tap-to-Start window is explicit/bounded and only streams
  microphone audio to the local hub/streaming source; no idle/always-on mic
  and no raw audio to chat/LLM preserved.

## Half-streaming ASR results — Granite Speech 470M (`sw-aw7.5`, 2026-12-27)

Landed in `sources/granite-speech-loom@51f683a` (code `22e2a82`; cold path
unchanged, no weights/fixtures tracked):

- **Mode:** source-owned `half_streaming` preparation option and `streaming` /
  `streaming_cpu` presets. Incoming 16 kHz mono audio packets fill a bounded
  163,840-frame (10.24 s) input window = one 128-token encoder attention
  block. Complete blocks encode while speech streams in; greedy CTC frame ids
  are cached in request-owned state (~1.5 KiB, max 375). Explicit EOF encodes
  only the trailing partial block and performs one CTC collapse/tokenizer
  decode into a single finalized transcript event (`revision 1`, `final:true`,
  coverage `[0, input_frames)`). Exact block boundaries / sub-70 ms tails
  finalize via a small `granite_finalize` marker stage without re-encoding.
- **Cold path:** `default`/`cpu` presets remain the unchanged full-context
  single-encode path. Clips ≤10.24 s in streaming mode execute the same
  single-block compute and produce bit-identical transcripts.
- **Tests/evidence:** compile/registration 2 commands / 44 kernels 0
  warnings/errors on gfx11 and `x86:avx2`; 17 kernel unit cases (2 frontend +
  15 encoder) pass CPU and GPU 0, GPU 0 `--sanitizer=access` passes; cold
  smoke/boundary unchanged; `smoke_asr.py` and `asr_boundary.py` pass on GPU 0
  `streaming` and CPU `streaming_cpu`; new `test/streaming_asr.py` +
  `test/streaming_golden.json` WebSocket suite passes both targets (goldens,
  chunk-size invariance 160/317/1600/8000 frames, partial windows/exact
  boundary/sub-70 ms tail/min tail, EOF, guards/recovery, sequential
  reset/no leakage, empty EOF, cancel). Fixture WER unchanged
  (`0 / 0.10 / 0.0278 / 0.0278`).
- **Commit-final latency (`input.eof` → final transcript/completed):**
  GPU 0 (`streaming`) `long_20s` ~17.1 ms vs cold ~38.7 ms (~2.2×), `asr_en`
  15.05 s ~11.6 ms vs ~27.9 ms (~2.4×), realtime-paced 20 s 20.6 ms; CPU
  (`streaming_cpu`) `long_20s` ~1.72 s vs cold ~4.40–4.54 s (~2.6×),
  `asr_en` ~0.83–0.98 s vs ~3.35–3.38 s (~3.5×), block encode ~1.80 s hidden
  behind 10.24 s boundary, realtime-paced commit-final 1.73 s. GPU 0 elastic
  2 GiB: weights 946,249,728 B (~902.4 MiB), committed/peak ~1.01 GiB,
  workspace ~80.7–84.1 MiB, streaming input ring 0.64 MiB vs cold 1.92 MiB.
- **Architectural limit:** bidirectional attention inside a 128-token block
  plus cross-layer depthwise-conv coupling makes the encoder non-causal
  within a block; exact incremental compute inside a partial block is
  impossible and smaller blocks (64/32/16 tokens) degraded transcripts
  sharply. So ≤10.24 s clips get no commit speedup (same as cold); longer
  clips pay only the trailing ≤10.24 s tail at commit.
- **Host compatibility:** the model card works through the existing generic
  `loom-serve-voice --moonshine-model/--moonshine-preset` slot (model id
  `ibm-granite/granite-speech-5.0-470m-turboctc`, transcript-only, 16 kHz mono
  PCM16, `max_input_frames=480000`, `input_credit_frames=163840`, single
  final event at EOF). Later `loom-serve-voice@7591e62` links the C++ importer
  (`--@hrx//loom/config/import:enable=cxx`), so the committed `.cxx` card
  works directly (verified over WS on GPU 0: `short.pcm` exact transcript,
  single final event, ~117 ms open→complete including audio burst); the
  earlier `.loom`-import workaround is no longer needed. Cancelled/errored
  rows now retire via the service owner pump (6 sequential cancel/reopen
  cycles pass). Commands/results in `granite-speech-loom` `README.md`,
  `docs/porting-notes.md`, `docs/cxx-authoring-notes.md`.

## Half-streaming ASR results — Qwen3-ASR-1.7B (`sw-aw7.6`, 2026-12-27)

Landed in `sources/qwen3-asr-loom@508c5b7` (cold path preserved; heavy CPU
performance sweeps **descoped per user direction**):

- **Mode:** `default`/`cpu` presets select `{"mode": "half_stream"}` with a
  16,320-frame (1.02 s) input window; 1 s mel chunks with 200-sample tail
  context + STFT lookahead, staged conv/projection rows, cached complete
  104-token AuT windows, incremental decoder KV prefill during speech, exact
  rebuild when global log-mel max rises, one final transcript event at EOF.
  New `cold` preset preserves the legacy full-context stages and 480,000-frame
  input window. Also fixed a shared WMMA duplicate-tile residual aliasing in
  `epilogue2` projections (`o_proj`/`fc2`) with a bitwise regression case
  `linear_tile_alias_residual`; cold stages unchanged; WER on existing
  fixtures unchanged (near-tie punctuation/filler can differ).
- **Tests/evidence:** new `test/stream_parity.py`, `test/native_stream.py`;
  kernel unit suite 11 cases pass on GPU 0; HTTP parity 26/26 exact
  stream==cold (short_2s/med_8s/long_20s, zh/en, silence/empty, synthetic
  boundaries 8k–480k frames, quiet→loud rebuild, sequential reset/no-leak);
  native continuing stream via `loom-serve-voice` 14/14 (chunk sizes
  160/320/777/16000/16320, partial EOFs 8000/16032/128640, empty EOF,
  sequential reset), one final transcript event; `smoke_asr.py` and
  `asr_boundary.py` pass both presets. Quick CPU HTTP parity 19/19 passed
  before descope (6m47s); CPU latency/RTF/memory sweeps descoped.
- **GPU 0 evidence (`amdgpu://0`, no `gpu-lock`; GPU 1/qwen4 untouched):**
  HTTP warm p50/p95 (5 repeats): `short_2s` stream 51.9/53.0 ms vs cold
  52.4/52.9 ms (WER 0); `med_8s` 245.0/245.2 vs 240.1/240.7 ms (WER 0.05);
  `long_20s` 473.5/473.7 vs 440.7/441.6 ms (WER 0.0278); weighted WER 0.0323
  both. Native paced commit-final EOF→first-final: 51.2 / 235.5 / 395.7 ms
  for 2/8/20 s; active RTF 0.032–0.035.
- **Direct warm native A/B (2026-12-27; same host/GPU 0, same
  `loom-serve-voice@7591e62` binary, 20 ms paced packets, warmed):** EOF→first
  final `half_stream` vs `cold` preset: `short_2s` 70.6 vs 69.6 ms (~tied),
  `med_8s` 248.9 vs 259.1 ms (−10.1 ms, 1.04×), `long_20s` 384.0 vs 428.4 ms
  (−44.3 ms, 1.12×); transcripts exact and equal. Active service compute
  (`service_ms − input_wait_ms`): 77.6/279.3/519.0 vs 75.2/281.0/502.1 ms —
  total work ~unchanged; half-streaming shifts completed-window/KV prefill
  work into speech but final ≤8 s attention window + greedy decode remain.
  Finite HTTP same-run warm p50/p95: 51.9/53.0 vs 52.4/52.9 (2 s, ~1% faster),
  245.0/245.2 vs 240.1/240.7 (8 s, ~2% slower), 473.5/473.7 vs 440.7/441.6
  (20 s, ~7% slower) — staging costs when there is no live overlap. Recorded
  in `qwen3-asr-loom@46651fc` README/porting notes.
- **Recommendation:** do **not** make Qwen3-ASR the unconditional
  low-latency default yet. Granite 470M half-streaming reports ~11.6–20.6 ms
  commit-final and ~0.95 GB weights vs Qwen ~51–396 ms commit and 4.08 GB;
  Qwen commit is dominated by the final ≤8 s attention window and greedy
  28-layer decode loop. Keep **Granite as fast English default/fallback** and
  **Qwen3-ASR as multilingual/quality default or fidelity fallback** (30
  languages + language ID incl. Chinese; stronger small-fixture WER). Revisit
  after decoder commit latency work.
- **Limitations/compatibility:** final ≤8 s AuT window cannot encode before
  EOF; no speculative decoding/partial transcripts by design. Native testing
  used a git-ignored `loombc` card via the generic host slot; later
  `loom-serve-voice@7591e62` links the C++ importer and fixes the cancel/error
  row-retirement caveat (so committed `.cxx` cards work directly). CPU
  performance evaluation descoped; correctness/parity evidence remains. See
  qwen repo `README.md` and `docs/porting-notes.md`.

## First spike definition (`.1` → `.3`)

1. `.1` (**done** 2026-12-27 @ `aaae625`): protocol shell + deterministic
   fixture backend, tests for ordering, coverage, credits/backpressure,
   unacked-event stalls, EOF, cancel, malformed input, limits, stats.
2. `.2` (**done** 2026-12-27 @ `1f2b3b1`): Moonshine Streaming Tiny real
   backend via a minimal continuing-input host using upstream recognition
   stream/service semantics; transcript revisions/finals/stats over
   `loom.stream.v1`; GPU 0 (`amdgpu://0`, no `gpu-lock`) evidence recorded in
   `loom-serve-voice/docs/spike.md` (CPU reference unavailable upstream).
3. `.3` (**done** 2026-12-27): hub streaming recognition role + explicit
   Tap-to-Start bounded listening window + deterministic policy; existing
   Granite full-context final for the spike; minimal UI (existing toggle PTT,
   no chatty option/beta); tests + live Moonshine/fixture GPU 0 smoke
   recorded above. Note Moonshine emits transcript only (no EOU observation);
   fixture/scripted fake server exercise `activity`/`observation` auto-commit
   until model fan-out; hub sends Moonshine-compatible request context when
   configured (omit language/prompt or `"en"` and no prompt).
4. `.4`: prototype-driven upstream alignment consultation.
5. `.5`/`.6` model package half-streaming tasks can proceed in parallel after
   `.1` establishes the continuing-stream contract.
6. `.7` model fan-out follows basics, based on lead direction and
   `audio-endpointing-research.md` findings.

## Housekeeping notes

- `sources/loom-serve-voice` registered in `workspace.toml`, `AGENTS.md`,
  `docs/setup.md`; README explicitly notes likely upstream subsumption.
- Obsolete guidance marked in `docs/analysis/loom-upstream-wip-inventory.md`,
  `docs/design/high-level-design.md` (D4/D15 amended by ADR-0008),
  `docs/guides/model-implementation-guide.md` (§9), and
  `docs/design/audio-endpointing-research.md`.
- Do not touch GPU 1 / `sources/qwen4-loom` while the parallel qwen4 agent
  works; review only when handoff arrives.
