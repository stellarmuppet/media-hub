# ADR-0008: Streaming audio back-plane and reference voice server

- Status: accepted (2026-12-27)
- Decisions: amends D4, D11, D15; supersedes avoidance of streaming audio /
  independent streaming wire work from the late-2026 WIP inventory; adds
  streaming-audio epic `sw-aw7`.

## Context

The finite-upload HTTP path (`POST /v1/audio/transcriptions`) accepts only a
completed utterance. That forced interaction experiments and turn-taking
improvements to lean on heuristics or weaker models and made it hard to exploit
streaming-native models, semantic end-of-turn signals, and half-streaming
(Qwen3-ASR cached encoder/KV, Granite continuing encode). Upstream Loom
already has a native continuing recognition stream service (credits/EOF,
transcript revisions, activity observations, stats) but no network profile or
audio-observation events beyond finite HTTP. The earlier WIP guidance said
live streaming was "not required" and told us not to ship an independent wire
protocol; the user has decided that guidance is obsolete for this phase.

## Decision

- Treat streaming audio as first-class. Build a **reference streaming voice
  server** in the new owned repo `stellarmuppet/loom-serve-voice`
  (`sources/loom-serve-voice`, bootstrap `e8cf284`), explicitly expected to be
  **subsumed by upstream `loom-serve`**; not a permanent fork. Follow upstream
  hrx-system conventions/build setup to the extent practical.
- Mirror Loom's native continuing-stream semantics over a versioned wire
  protocol (`loom.stream.v1` candidate): continuing audio with credits/
  backpressure, explicit EOF, transcript revisions/finals, activity interval
  observations, per-stream stats, cancellation/disconnect. Add a generic
  **observation/score event** (named scalar + frame/window/horizon) for
  EOU/turn-complete/semantic-VAD/audio-event signals as a proposed upstream
  extension; model-specific token/score translation stays in model packages.
- The server emits observations/transcript events; the hub/decision layer owns
  thresholds, action delay, fallback timeout, commit/cancel, generation and
  UI. No idle/always-on microphone; explicit user-opened bounded listening
  windows (Tap-to-Start) may stream to the local hub/streaming models.
- Use/adapt the existing **Moonshine Streaming Tiny** Loom package as the
  first real backend to bring up the server (fixture backend first). Model
  fan-out follows once the basics are stable.
- Require **half-streaming** modes for **Granite Speech 470M** and
  **Qwen3-ASR-1.7B**: feed audio packets during speech into encoder/cached
  decoder state and finalize quickly at commit. Qwen3-ASR may become the
  default ASR model with Granite as fast fallback once latency is hidden; the
  optimization metric is time-to-first-token/audio, not cold-only TTFS.
- Align with upstream `hrx-system` (native recognition stream service,
  WebSocket transport, `#2056` `/v1/realtime` WIP) and consult the lead on
  concrete design after the prototype. No upstream edits without approval.
- Media/streaming models run on GPU 0 (`amdgpu://0`, media card, no
  `gpu-lock`); GPU 1 remains Qwen4-only. Keep `loom-serve` cold HTTP as finite
  fallback.

## Consequences

- D4 is amended: independent streaming wire work is now sanctioned as an
  upstream-reference bootstrap; hub keeps a narrow streaming client role in
  addition to the finite HTTP fallback.
- D15 is amended: streaming microphone audio to local hub streaming
  recognition/observation models during an explicit bounded tap/listening
  window is allowed; no idle/always-on microphone and no cloud/chat/LLM
  receiving raw mic audio. Final transcript of record remains a full-context
  (cold or half-streamed) decode at commit; no user-visible partial captions
  by default.
- D11 remains: partial/draft transcript outputs are control/sensor data, not
  the transcript of record or UI caption stream.
- The WIP-inventory "not required / do not ship independent wire protocol"
  lines and model-guide §9 no-fork-endpoint wording are marked superseded for
  this phase by `sw-aw7`; `loom-serve-voice` protocol/host findings are to be
  proposed upstream after consultation.
