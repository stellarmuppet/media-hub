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
| `sw-aw7.1` | loom-serve-voice: protocol shell (`loom.stream.v1`) + fixture-backed streaming server + conformance tests | P1 | — | Ready now; dependency-free Bazel/upstream conventions; credits/EOF/cancel/events/observation/stats |
| `sw-aw7.2` | loom-serve-voice: bring up Moonshine Streaming Tiny backend (continuing input) and validate protocol | P1 | `.1` | Use/adapt existing hrx-library package; GPU 0 media/no lock + CPU reference; host/upstream gaps doc |
| `sw-aw7.3` | media-hub: streaming recognition role + Tap-to-Start policy spike against loom-serve-voice | P1 | `.1`, `.2` | Narrow hub client/role; tap-opened bounded window; deterministic policy; Granite remains final for spike; minimal UI |
| `sw-aw7.4` | Upstream alignment consult: compare `loom.stream.v1` + Moonshine host with `hrx-system #2056 /v1/realtime` + native recognition stream | P2 | `.3` | Read-only study + concrete proposal; consult lead after prototype; no upstream writes |
| `sw-aw7.5` | Granite Speech 470M half-streaming mode (continuing encode/cache, fast final) in `granite-speech-loom` | P1 | `.1` | Preserve cold path; GPU0 + x86 CPU tests/metrics; docs |
| `sw-aw7.6` | Qwen3-ASR-1.7B half-streaming mode (cached encoder/KV) + default-ASR TTFT evaluation | P1 | `.1` | Preserve cold path; measure first-token/commit-final vs Granite; recommend default/fallback policy |
| `sw-aw7.7` | Streaming model fan-out: Parakeet EOU / Kyutai / EOU score backends behind `loom.stream.v1` (later) | P2 | `.3` | After basics; normalized observation backends; policy sweeps on own recordings |

Dependencies: `.2`←`.1`; `.3`←`.1`,`.2`; `.4`←`.3`; `.5`←`.1`; `.6`←`.1`;
`.7`←`.3`. No cycles. Existing `sw-fr2.4` (M3) and `sw-fr2.7` (M6) remain in
the tracker; streaming audio may reshape their surfaces/turn-loop internals,
not delete them. `sw-gra.8` (Nemotron streaming port) and `sw-gra.10`
(Parakeet EOU port) are wave-2 candidates that `.7` may draw on.

## First spike definition (`.1` → `.3`)

1. `.1`: protocol shell + deterministic fixture backend, tests for ordering,
   coverage, credits/backpressure, unacked-event stalls, EOF, cancel,
   malformed input, limits, stats.
2. `.2`: Moonshine Streaming Tiny real backend via a minimal continuing-input
   host using upstream recognition stream/service semantics; transcript
   revisions/finals/stats over `loom.stream.v1`; evidence on GPU 0 / CPU.
3. `.3`: hub client role + explicit Tap-to-Start bounded listening window +
   deterministic observation/policy spike; existing Granite full-context final
   for the spike; minimal UI (no chatty option/beta).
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
