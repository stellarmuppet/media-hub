# HRX / Loom audio, speech, and transcription serving surface

Analysis for `sw-81h` (2026-12-24). Sources surveyed:

- `sources/hrx-system` @ `ad1e21cf40` (our fork of `ROCm/hrx-system`)
- `sources/hrx-library` @ `8966651c` (read-only upstream model library)

Citations use paths relative to each checkout. No upstream changes were made.

## 1. What exists today

`loom-serve` is one process that owns its listeners, shared CPU workers, a device
group, and a model registry. Models are source-defined packages loaded from model
documents (a.k.a. model cards); they can be registered, drained, trimmed,
pinned, varied, and removed while the server runs. Devices are selected
explicitly (`--device=URI`, or `--devices=devices.json`); targets include x86
CPU (`task`), AMD GPU via libamdf (`amdgpu`, RDNA3 primary), Vulkan/SPIR-V, and
XDNA. See `loom/README.md`, `loom/docs/src/serving/index.md`,
`loom/docs/src/targets/index.md`.

The `hrx-loom` SDK wheel ships the compiler, runtime and CLI tools
(`loom-serve`, `loom-fetch`, ...) plus Python authoring/model packages with
standard-library-only Python APIs; it does not ship a Python client for the
serving API (`loom/packaging/python/README.md`). C headers for embedding
(`loom_serve_registry_*`, recognition/speech stream handles) exist in the
source tree, but `loom/src/loom/serve/README.md` describes native headers as
implementation interfaces, "rather than a separately versioned embedding SDK".

There is no built-in authentication or TLS: listeners are trusted-network
boundaries. `--listen=[grants@]address` accepts IPv4, IPv6, or `unix:path`;
listener grants split management / telemetry / conversation access
(`loom/docs/src/serving/http-profiles.md` "Request framing",
`loom/docs/src/serving/index.md` "Process options"). Linux wheels also ship
`loom-serve-sandbox`, a bubblewrap launcher that exposes a networkless server
over a Unix socket with read-only model mounts and explicit accelerator access
(`loom/packaging/python/README.md`, `loom/docs/src/serving/sandboxing.md`).

## 2. Model packages relevant to audio

The `hrx-library` catalog (`catalog.json`) currently has five models: Qwen
chat/embedding (`Qwen3.8-27B`, `Qwen3.8-Flash-Next`, `Qwen3-Embedding-0.6B`),
Krea image generation, `kyutai/pocket-tts`, and
`moonshine-ai/moonshine-streaming-tiny`.

### Moonshine Streaming Tiny

(Reference: `sources/hrx-library/model/moonshine-ai/moonshine-streaming-tiny/OVERVIEW.md`.)

- Streaming English ASR from 16 kHz mono audio. Learned frontend, incremental
  encoder and autoregressive decoder implemented in Loom on AMDGPU (libamdf);
  CPU and NPU execution require numerical kernel ports.
- Greedy decoding, empty prompt; accepts up to 655,360 input samples
  (40.96 s at 16 kHz); 4 independent resident request histories; 512-token
  hypothesis limit including EOS; encoder advances in 320-sample quanta;
  hypotheses may revise; no diarization or word alignment.
- Weights/tokenizer MIT; pinned upstream snapshot
  `moonshine-ai/moonshine-streaming-tiny@f8e9dfd8…`.
- The model package declares the `recognition` service with the `streaming`
  preset (pending queue depth 4).

### Pocket TTS

(Reference: `sources/hrx-library/model/kyutai/pocket-tts/OVERVIEW.md`.)

- English streaming TTS: 100M-parameter learned voice encoder, FlowLM
  generator and Mimi waveform decoder in Loom on AMDGPU. Returns mono PCM16 at
  24 kHz in 1,920-sample blocks (80 ms).
- Voices in the `streaming` preset: `alba`, `marius`, `anna` (recordings under
  CC BY 4.0 / CC0 / CC BY 4.0). The `streaming-noncommercial` preset adds
  `jean` (CC BY-NC 4.0). Checkpoint license CC-BY-4.0; package ~222 MB.
- Voice uploads supported (Speech ABI 2); uploaded voices are prepared once
  and reused; they live for the model's lifetime and are not written to disk.
- 4 resident request rows / 4-row acoustic batches; 512-position FlowLM
  context; 4,096 rotary positions; at most 4,096 input tokens and 50 tokens
  per text chunk; `speed` must be 1 and `instructions` must be empty for the
  stock preset; unknown voices/options reject.

Nothing in the library implements VAD/activity, wake word, semantic turn
detection, denoising, or a learned decision model. Loom has service surfaces
for some of them (§4, §5).

## 3. HTTP surface

`loom-serve` exposes OpenAI-shaped profiles "but not the entire OpenAI API";
each profile lists the fields it consumes. Requests select a deployment with a
`model` field (JSON or multipart). Summary from
`loom/docs/src/serving/http-profiles.md`:

| Endpoint | What it does | Streaming / notes |
| --- | --- | --- |
| `POST /v1/chat/completions`, `/v1/completions` | Text chat/raw completion | `stream:true` gives SSE `chat.completion.chunk` events; `stream_options.include_usage`; tool calls and tool results; sampling/reasoning controls; `max_completion_tokens` / `max_tokens`. |
| `POST /v1/chat/completions/input_tokens` | Counts prepared input tokens | Independent CPU task. |
| `POST /v1/audio/speech` | Source-defined TTS | Requires `model`, nonempty `input`, `voice`, explicit `response_format` (`pcm` = 24 kHz mono PCM16; `pcm_native` = model geometry). `stream_format:"audio"` returns chunked PCM with a `Loom-Request-Metrics` trailer; `"sse"` returns `speech.audio.delta` events (base64 PCM16 + position/frames/rate/channels) and `speech.audio.done`. Optional `instructions`, `speed` (0.25–4), `seed`. Encoded file formats and omitted format reject. Disconnect cancels; slow readers stall only themselves. |
| `POST /v1/audio/voices` | Register a reference recording as a named voice (Speech ABI 2) | Multipart `model`, `id`, `file`; same codecs as dictation; reply only after conditioning is prepared; 409 duplicate, 503 capacity, 501 unsupported ABI. `POST /v1/audio/voices/remove` hides it. Not persisted. |
| `POST /v1/audio/transcriptions` | Finite transcription of a complete recording | Multipart `model`, `file`; optional `language`, `prompt`, `temperature`, `response_format` (`json` default with `text`+`timings`, or `text`). `stream:true` rejects. Chunked upload is buffered and completes before recognition starts: "not an appendable microphone session". Raw PCM16LE/F32LE with explicit `audio/pcm;rate=…;channels=…`, or WAV/MP3/FLAC when codecs are enabled. No provisional hypotheses, timings or speakers. |
| `POST /v1/systemone` | Finite typed decisions (SystemOne profile) | `state` (string/object/array) + nonempty `questions` map; question types `choice` (1–255 options), `score` (2–10 ordered levels), `noul` (P(true)). Returns winning label/probabilities or expected score/probability map; no streaming; 1024-question bound; source-owned tokenization/probability calibration. |
| `POST /v1/embeddings`, `/v1/images/generations` | Embeddings and image generation | Not used by media-hub initially. |
| Discovery/admin | `GET /v1/models[/{id}]`, `/v1/status`, `/health*`, `/ready*`, `/metrics`, `/logz[/stream]`, `/v1/requests`, `/v1/sessions`, `POST /v1/models/register|drain|undrain|trim|unregister`, `/pin`, `/unpin`, `/activate`, `/deactivate`, `/v1/models/variants*`, `/v1/pools/trim`, `/v1/devices/trim` | `/v1/models` rows expose modalities, `loom.kind`, optional `loom.endpoint` (native-only activity has none), tokenizer, context length, output limits, reasoning levels. `/v1/status` carries per-model counters, preparation state, and resources. |

Retained conversations for text (`http-profiles.md` "Retained conversations",
"Named checkpoints"): clients send full history each request; completed rows can
supply cached state when tokens match a prefix. `X-Loom-Session: NAME` selects a
named live/cached history; untagged requests use the longest eligible idle row.
`X-Loom-Checkpoint: NAME` pins immutable branch points. Usage reports
`prompt_tokens_details.cached_tokens`.

The text profile also supports function tools (`tools`, `tool_choice`, output
items and streaming argument deltas; §"Tools and output"), which the Loom
conversation dashboard uses for its own agent sessions
(`loom/docs/src/serving/workflows/use-conversation.md`). That dashboard is a
browser-hosted orchestration layer, not an audio surface.

Request bounds (`http-profiles.md`, `index.md`): `--request_body_bytes`
(default 8 MiB), `--connections` (64), `--held_requests`, `--model_capacity`,
`--workers` (8); multipart parsing preserves field names/order/bytes.

## 4. Native streaming audio services (not exposed over HTTP)

### Recognition / activity

`loom/src/loom/serve/service/recognition/README.md` documents a native stream
contract that matches what a live voice front-end needs:

- `loom_serve_registry_try_open_recognition(name, options, outputs)` opens a
  caller-owned stream; outputs are `LOOM_SERVE_RECOGNITION_OUTPUT_TRANSCRIPT`
  and/or `LOOM_SERVE_RECOGNITION_OUTPUT_ACTIVITY`. A compound source can
  produce both; the role `recognition` requires transcript support, the role
  `activity` requires activity support (an activity deployment is native-only
  and rejects HTTP inference).
- Input is continuing interleaved F32LE frames at the model's normalized
  format (`stream_format`). `stream_write` copies an accepted prefix into a
  fixed input ring and returns the accepted frame count; `stream_credit` is
  per-stream input budget; `stream_finish` sends explicit EOF. "Packet
  boundaries never imply padding, endpoint detection, or EOF."
- `stream_peek` / `stream_consume` yield typed events in source order.
  Transcript events carry segment identity + increasing revision number (which
  hypothesis they replace) + a `final` flag that commits a segment without
  ending the request, plus sample intervals and optional speaker/word
  alignment. Activity events carry a finite speech probability in `[0,1]` and
  the covered input interval; coverage partitions the acknowledged input
  prefix without gaps or overlap.
- `stream_document` returns finalized segments after completion;
  `stream_statistics` reports normalized input frames, event counts, batch
  shapes, and host-observed phase timings (preparation, admission, input wait,
  submission, readiness, collection, output wait, release, first transcript,
  recognition complete). Streams outlive model removal.
- HTTP upload decoding and PCM conversion run on the shared CPU executor
  (WAV/MP3/FLAC optional; raw S16LE/F32LE always), with a core resampler that
  keeps per-request history; the finite HTTP adapter shares the same request
  ledger and admission as native calls.

### Speech

`loom/src/loom/serve/service/speech/README.md`: native requests are initialized
with text, voice and instructions (`loom_serve_speech_request_initialize_text`,
`loom_serve_registry_try_open_speech`); the returned stream yields copied F32
waveform blocks with sample rate, channel count and absolute frame position,
with credit-based consumption and close-to-cancel. Voice upload has a native
completion handle (`loom_serve_registry_try_upload_voice`). Text is supplied
up front per request; there is no incremental text-append API documented. The
HTTP consumer requires 24 kHz mono for `response_format:"pcm"`.

### WebSocket transport

`loom/src/loom/serve/transport/websocket/README.md` provides an in-place
RFC 6455 upgrade with bounded message assembly (512 KiB/message, 1 MiB
allocated payload, 64 records). It is currently used by live server
observation (`loom/src/loom/serve/server/http/live.c`), not by the audio
services. The docs are explicit that live microphone transport is a separate
hosting concern (`moonshine-streaming-tiny/OVERVIEW.md`,
`recognition/README.md`).

## 5. Deployment, lifecycle, observation

- Startup: `--model=path` (repeatable), `--model_catalog=file` (export/restore
  of the managed catalog via `/v1/config` per `operate-model-server.md`),
  model documents select `device` and `pool` keys from a `--devices` file or
  the `--device` shortcut.
- Lifecycle: register (JSON or multipart source package; weights stay
  server-local), drain/undrain, trim, pin/unpin, activate/deactivate,
  unregister (`drain` or `abort`), variant staging/selection/removal with
  expected-current protection, pool/device trims
  (`http-profiles.md`, `server/README.md`).
- Observation: `/metrics` (Prometheus counters/gauges), `/logz` and
  `/logz/stream` (bounded JSONL/SSE with cursors), `/v1/status` per-model
  counters and shared resources, per-request `Loom-Request-Metrics` trailer or
  `timings` object (speech: `first_audio_ms`, `audio_complete_ms`,
  `service_ms`, …; transcription: `first_transcript_ms`,
  `recognition_complete_ms`, `service_realtime_factor`, …; decisions:
  `input_tokens`, `service_ms`, …), and dashboards for conversation, telemetry
  and management.
- Device targets: RDNA3/3.5/4 native are primary supported; Vulkan/SPIR-V is
  portable execution with "Growing" correctness coverage and a Vulkan 1.3
  feature list (`targets/index.md`). The two audio model packages are built
  for AMDGPU (libamdf) today.

## 6. Gaps for an agent media hub

1. **No continuing-audio transport over the network.** HTTP transcription is
   finite upload only. Live streaming ASR needs either a new live recognition
   endpoint in our `hrx-system` fork over the existing native stream API and
   WebSocket transport, embedding the native API, or per-utterance uploads
   (which lose partials and pay admission per utterance).
2. **Speech input text is per request.** Streaming LLM text must be chunked
   by the hub into speakable phrases/sentences and sent as independent
   streaming requests, or a new incremental-text speech session is added.
3. **Utility models are missing.** The recognition service can emit activity
   probabilities but no VAD/activity model package exists; no wake-word,
   semantic turn-detection, denoise, or AEC package exists; `/v1/systemone`
   has no learned decision model package in the library (only the
   deterministic arithmetic fixture).
4. **Coverage.** ASR is English-only (Moonshine Streaming Tiny); TTS is
   English-only (Pocket TTS). Other languages/accuracies need ports.
5. **Portability.** Current speech/ASR packages are AMDGPU-only (CPU/NPU need
   kernel ports); Vulkan/SPIR-V works at compiler/runtime level but is untested
   for these packages. RDNA3 native should carry over to a smaller AMD machine;
   Vulkan needs a validation spike.
6. **No session/stream orchestration.** `loom-serve` has no notion of audio
   devices, wake word, barge-in, mixing/ducking, or a conversation spanning
   surfaces. That is the media hub's job.
7. **Trust boundary.** No auth/TLS: bind Unix sockets or loopback, or use the
   sandbox launcher; remote surfaces terminate at the hub, not at `loom-serve`.
8. **Voice lifetime.** Uploaded voices are in-memory for the model's lifetime;
   the hub must re-register voices after a model reload/restart.
9. **No cross-service turn tracing.** Per-request metrics exist, but causal
   traces across ASR → decision → chat → TTS must live in the hub.

## 7. Integration options and recommendation

| Option | Pros | Cons |
| --- | --- | --- |
| HTTP profiles only | No fork work; SDK wheel suffices; well documented | No partial transcripts; per-utterance uploads; speech must be phrase-chunked (acceptable); no live activity stream over HTTP |
| **HTTP + live recognition WebSocket endpoint in our fork (recommended for live ASR)** | Reuses existing native recognition stream API, WS transport, ledger/admission, metrics; keeps model server separate from the hub; transport is our code | A fork feature to design, test, and maintain; requires building hrx-system (tool env exists) |
| Embed native API in a custom host | No transport hop; lowest latency | Native headers are not a versioned SDK; build/ownership coupling; duplicates server lifecycle work; helpers lack Python/Rust bindings |
| Per-utterance finite upload fallback | Works today | No provisional hypotheses; extra latency and admission; poor fit for model-driven turn-taking |

Recommendation for the design: keep `loom-serve` as the model server; drive
chat/TTS/decisions over existing HTTP profiles; keep a finite-upload fallback
behind the hub's model-client interface. The deterministic CPU fixtures in
`loom/src/loom/serve/fixture/{decision,recognition,speech}` can serve as
conformance targets without GPU or learned weights.

## Addendum (2026-12-24, after upstream WIP review)

See [the upstream WIP inventory](loom-upstream-wip-inventory.md). The
recommendation on gap 1 changes: upstream is actively building a native
realtime voice-conversation WebSocket (`/v1/realtime`, closed draft #2056 being
split into reviewable PRs) plus continuing/growable speech (draft stack
#4234/#4240/#4230/#4241), and a continuing-text speech PR (#2132) that is
currently design-blocked. Adding our own live recognition WebSocket to the
fork would duplicate that protocol work. New call: define the hub's streaming
recognizer adapter with a finite-upload fallback now, align the live path with
upstream's realtime work when it lands (optionally spike against the preserved
#2056 head ref), and keep the hub's own orchestration (decision models, agent
bridge, audio plane, traces) independent of whether Loom exposes `/v1/realtime`.
The speech side stays on current HTTP `/v1/audio/speech` + phrase chunking
until upstream's ABI 3 / takes land.
