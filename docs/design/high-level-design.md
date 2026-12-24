# media-hub — high-level design (draft for review)

Status: **draft for review** (`sw-dt8`, 2026-12-24). Not yet locked in.
Companion documents: [Loom serving surface analysis](../analysis/loom-audio-serving-surface.md),
[Loom upstream WIP inventory](../analysis/loom-upstream-wip-inventory.md),
[models and prior art survey](model-and-prior-survey.md).

## 0. The one-page version

media-hub is a single-user, local-first **voice companion and audio front end
for agents**. It owns the audio plane (devices, streams, processing, mixing),
holds conversation and turn state, decides what to do with what it hears
through explicit *decision models*, talks to models served by Loom, and bridges
to agent sessions. It is not a general voice-agent framework and not a mashup
of Pipecat, LiveKit, Wyoming, GStreamer, and friends: it is one Rust codebase
(daemon + CLI) whose parts sit behind small, tested interfaces.

```
   surfaces                        media-hub (one process)                     models (Loom)
 ─────────────────             ─────────────────────────────────────       ─────────────────────────
 local audio (PipeWire) ─┐      audio plane: graph · mixer · DSP · taps ─┐  loom-serve (GPU 1)
 remote WS / WebRTC ─────┼──►   signal: wake · VAD · denoise · turn      ├─► HTTP profiles: chat · TTS ·
 discrete devices ───────┘      session/turn controller + decisions       │   voices · systemone · models
                                agent bridge (companion + agent sessions) ─┘  live WS recognition bridge
                                event log · traces · replay
                                RPC (Unix socket) ◄── media-hub CLI (§ human + agent interface)
```

The voice path is a **cascade**: wake/PTT → streaming ASR → decision models →
companion LLM or agent session → streaming TTS → output mixer, with
generation-tagged output so barge-in cancels speech without losing
conversational or agent state. Every decision, transcript revision, audio
transition, and model timing is recorded; each RPC result points at a trace.

Proposed decisions to review:

| # | Decision | Alternative(s) considered |
| --- | --- | --- |
| D1 | Rust Cargo workspace; one binary `media-hub` where `media-hub serve` is the daemon and other subcommands are RPC clients | Python monolith; separate daemon/CLI binaries |
| D2 | Hub is a PipeWire client (capture/playback streams + virtual content sink); logical audio graph exposed via RPC/CLI | Manage PipeWire via subprocesses (`pw-cli`, `wpctl`); own ALSA devices exclusively |
| D3 | Control plane = JSON-RPC 2.0 over a Unix socket, CLI mirrors it 1:1 with `--json`; no MCP in the core | MCP server; HTTP REST; gRPC |
| D4 | Model plane = `loom-serve` over existing HTTP profiles; live audio path aligns with upstream's realtime/speech WIP (see [WIP inventory](../analysis/loom-upstream-wip-inventory.md)) instead of our own fork endpoint; hub keeps a narrow recognizer adapter and a finite-upload fallback | Build our own live recognition WS bridge in the fork; embed native Loom serving; finite uploads only |
| D5 | Cascaded pipeline for v0/v1; full-duplex speech-to-speech models are a later research alternative | Moshi/PersonaPlex-style end-to-end S2S now |
| D6 | Decision models (SystemOne-style, plus acoustic turn/activity models) drive turn-taking, routing, barge-in; deterministic policy thresholds and timeouts remain fallbacks | Fixed VAD/timeout endpointer; LLM-only policy |
| D7 | Barge-in via output *generations*: cancel current response stream, keep partial spoken-text state, never cancel agent work | Stop on any speech; no cancellation |
| D8 | Event log + traces + replay from step 1; isolated debug CLIs per subsystem | Logging-only; add observability later |
| D9 | Surfaces: local PipeWire in v0; WebSocket surface protocol for remote/discrete devices; WebRTC later | Wyoming compatibility; WebRTC from day one |
| D10 | Media/AV is deferred but stream kinds, surface capabilities, and routing are typed so video/capture can be added later | Design only for audio |

## 1. Scope

### 1.1 Problem

The user wants a personal voice companion: "Alexa, but for me" — always-on and
interactive, push-to-talk and hands-free, over local audio hardware, remote
audio (phone, car), and discrete input devices that may do their own wake
word/pre-conditioning or defer it to the hub. It starts as a verbal companion
and grows into a front end that can drive agent sessions and later handle
A/V (screen share/capture, music routing) from devices.

Modern open models and a unified, hackable codebase are required; models run
in Loom for portability to a smaller machine with RDNA3 and Vulkan/SPIR-V.
Existing open voice-agent stacks are priors, not building blocks.

### 1.2 Goals

**v0 — first usable local companion (single host, local headset).**

1. Audio plane: enumerate local devices, build a logical source → bus → sink
   graph, manage gain/ducking, tap/record/play streams, all inspectable and
   controllable from CLI/RPC.
2. Model plane: discover and use `loom-serve` deployments by role; stream chat
   tokens; stream TTS PCM; stream live ASR (with the fork bridge); evaluate
   typed decisions.
3. Turn loop: push-to-talk and conversation window; streaming transcript;
   companion LLM conversation with retained history; streamed speech reply;
   barge-in; interruption-aware history.
4. Signal layer: VAD and denoise on the interaction input; wake word and
   semantic end-of-turn added in the same architecture (§5 M4).
5. Agent bridge: a session abstraction with the companion as the first
   "session", one external adapter, asynchronous submissions and announcements.
6. Observability: structured logs, append-only event log, per-turn traces,
   replay, `doctor`, per-stage timings; isolated CLIs (`asr listen`,
   `tts say`, `decide`, `audio monitor`, …).

**v1 — always-on, multi-surface, agent-driven.**

- Wake-word activation and model-driven turn-taking/barge-in policy.
- WebSocket surface protocol + reference remote client; multiple surfaces with
  arbitration; WebRTC path for mobile/car when needed.
- Content/media routing with ducking of music/content during responses and
  sound effects.
- External agent sessions driven by voice; notification/announcement policy.
- Multilingual/better models ported to Loom; Vulkan/SPIR-V validated on a
  smaller RDNA3-class machine.

### 1.3 Non-goals for now

A/V and screen capture (seams only), telephony/SIP, mobile/car apps,
smart-home integrations, multi-user/room diarization, speaker identity or
voice biometrics, music library management, model training/fine-tuning,
Windows/macOS hosts, cloud-only services, and changes anywhere in
`ROCm/*` (our fork is ours; upstream requires explicit permission).

### 1.4 Quality targets

| Property | Target (local host, v0) |
| --- | --- |
| End-of-speech → first audio out (p50 / p95) | ≤ 500 ms / ≤ 900 ms with local models, recorded per turn |
| Barge-in reaction (speech onset → output ducked) | ≤ 100 ms; full cancel ≤ 250 ms |
| Streaming partial transcript cadence | visible while speaking; revisions logged |
| Audio callback safety | no allocation, locks, or I/O in real-time audio callbacks |
| Losslessness | no dropped turns; audio/transcript/decision evidence for every turn; replay reproduces decisions |
| Portability | ML only via Loom; host audio Linux/PipeWire; no CUDA/ROCm SDK dependency; Vulkan-spike documented |
| Dependencies | small, locked Cargo dependency set; no framework stack; each addition justified in review |

### 1.5 Surfaces

| Surface kind | v0 | v1+ | Notes |
| --- | --- | --- | --- |
| Local audio via PipeWire (headset, mic, speakers) | yes | yes | Hub opens PipeWire capture/playback streams; VOID WIRELESS v2 is the first device |
| Remote client (browser/mobile/car) over `mh.surface.v1` WS | reference simulator only | reference client | Carries PCM/JSON events; later WebRTC/Opus |
| Discrete device with own wake word / preconditioning | no | via same protocol with capability flags | Device may send only post-wake audio or continuous audio |
| Caller/agent-driven text turn (`turns.start`, `say`, …) | yes (debug) | yes | Lets an agent or CLI inject a turn without a microphone |

A surface declares capabilities in its handshake: `wakeword` (`device|hub|none`),
`vad` (`device|hub`), `aec` (`device|hub|none`), `full_duplex`, input/output
PCM geometry, and clock hints. The hub adapts (skips denoise/AEC when the
device did it, does not run wake word when the device did, etc.).

### 1.6 Glossary

- **Surface** — an interaction endpoint (a local device, a remote client, a
  discrete device). Owns zero or more audio **streams**.
- **Stream** — a media flow with an identity, direction, format and tags
  (`mic.local`, `tts.response`, `sfx.chime`, `content.music`, `remote.<id>.in`).
- **Bus** — named mix point (`interaction`, `content`, `master`).
- **Link** — an edge between streams/buses/devices; **tap** — read-only copy.
- **Turn** — one user interaction from activation through final played audio;
  owns a `turn_id`.
- **Generation** — monotonically increasing id for a specific output run
  (reply text + TTS audio). Cancelling/barge-in bumps the generation; stale
  audio/events are dropped.
- **Decision** — a typed question (`choice`, `score`, `noul`) evaluated by a
  decision model over a state snapshot, with logged probabilities and the
  threshold policy that consumed them.
- **Role** — a model capability the hub asks for (`asr`, `tts`, `chat`,
  `decision`, `transcribe`, …), bound to a Loom deployment by config.
- **Agent session** — a long-running work session (companion chat, external
  coding/assistant agent) with a state machine and event stream.

## 2. Architecture

### 2.1 Principles

1. **One owner per concern.** The audio plane owns devices, digital signal
   processing, mixing, and timing. The session controller owns turns and
   conversation state. The model plane owns all Loom interaction. The agent
   bridge owns task sessions. No module reaches around another.
2. **Real-time and control worlds are separate.** Audio callbacks run in
   dedicated threads on preallocated buffers and lock-free rings, never
   waiting on the network, models, or RPC. The control plane is async
   (`tokio`). All crossings are bounded channels with explicit drop/backpressure
   rules; audio is dropped/faded only deliberately and always recorded as an
   event.
3. **Policy is explicit.** Model outputs are probabilities; policy thresholds,
   timeouts, and fallbacks live in hub code, not in prompts. Every decision
   records its question, inputs, model, probabilities, threshold, and outcome.
4. **Generation-based cancellation.** All reply text, TTS audio, SFX, and
   announcements carry `turn_id` + `generation`. Barge-in, stop, and error
   bump the generation; the audio plane and surface drop stale frames.
5. **Models are roles, not names.** Config maps roles to Loom deployments;
   startup validates the catalog; everything is swappable without code changes.
6. **Observability is part of the feature.** Structured logs, an append-only
   event log, per-turn traces, deterministic replay, taps, and isolated debug
   CLIs exist from the first milestone and are how we debug tricky parts.
7. **Light, boring dependencies with narrow seams.** Own protocols; traits at
   the boundaries that change (audio backend, analyzers, model clients, agent
   adapters); crates small enough to test without a device or GPU.
8. **Portable by construction.** No CUDA/ROCm-only code in the hub; ML goes
   through Loom deployments; Linux audio through PipeWire; nothing assumes
   this host's GPU.

### 2.2 Process and repository layout

One binary, `media-hub`. `media-hub serve` runs the daemon in the foreground
(systemd user unit in deployment); every other subcommand is a thin client to
the running daemon over the control socket, except a few explicitly offline
commands (`replay`, `decode`, `bench`) that run in-process. `loom-serve` is a
separate process; nothing in the hub links Loom code.

Cargo workspace (names indicative; to be locked in M0):

| Crate | Responsibility | Depends on |
| --- | --- | --- |
| `protocol` | Wire types: RPC methods/results/errors, event kinds, decision questions, surface frames, IDs; schema/version constants. No I/O. | serde |
| `audio` | Pure DSP and graph logic: sample formats, resamplers, gain/duck envelopes, mixer, arbitration, timeline/clock types, `Backend` trait, deterministic simulated backend. Unit-tested offline. | `protocol` (ids) |
| `audio-pipewire` | PipeWire backend: device discovery, capture/playback streams, virtual sink node, parameter/link changes. Behind `Backend`. | `audio`, pipewire |
| `signal` | Analyzers behind traits: denoise (RNNoise), VAD, wake word, turn-taking helpers, 16 kHz view of the mic. Native DSP and Loom-backed adapters. | `audio` |
| `models` | Loom clients: chat SSE, speech PCM, voice registration, finite transcription, systemone decisions, live recognition WS, `/v1/models` discovery, role registry, timings; fake server for tests. | `protocol`, HTTP/WS crates |
| `session` | Turn/session controller, decision templates and thresholds, conversation state, generation handling, announcement policy. | `protocol`, `models` (traits), `store` |
| `agents` | `AgentSession` trait, companion brain session, external adapters, submission/announcement flow. | `protocol`, `store` |
| `store` | Event log (JSONL), trace builder/query, replay sources, optional indexes. | `protocol` |
| `hub` | Daemon composition: config, wiring, RPC server, subscriptions, lifecycle; `serve` entry. | all of the above |
| `cli` | `clap` CLI mapping to RPC + offline tools + human/agent output. Binary `media-hub`. | `protocol` (client only) |

Boundary traits kept deliberately small: `audio::Backend`, `signal::Analyzer`
(with concrete denoise/VAD/wake/turn implementations), `models::ChatClient`,
`models::StreamingRecognizer`, `models::StreamingSynthesizer`,
`models::DecisionClient`, `agents::AgentSession`.

### 2.3 Audio plane

**Logical graph.** The agent-facing model is a simple patchbay, not the raw
PipeWire graph:

- `source` — capture endpoint: `local.default`, `local.<device>`,
  `remote.<surface>.in`, `file.<name>` (replay/test).
- `sink` — output endpoint: `local.default`, `local.<device>`,
  `remote.<surface>.out`, `file.<name>`.
- `stream` — named media flow, created by a subsystem (mic stream, response
  TTS stream, SFX, content). Has direction, format, tags, gain, state.
- `bus` — mix point: `interaction` (voice in/out), `content` (music etc.),
  `master` (sum sent to a sink). A sink receives a bus or a stream.
- `link` — edge (`stream → bus`, `bus → sink`, `source → stream`).
  `tap` — non-destructive copy of any stream/bus for recording, ASR, meters.
- `envelope` — sample-accurate gain automation on a stream/bus, used for
  fades, ducking, mute.

**Internal format and time.** Canonical internal audio is 48 kHz F32; voice
streams are mono, content may be stereo; resampling happens at the edges
(capture device rate → 48 kHz; 48 kHz → 16 kHz analysis/ASR view; TTS 24 kHz →
48 kHz output). Processing quanta are 10 ms (480 frames at 48 kHz) for
control/analysis; the mixer can run on smaller blocks. Every chunk carries a
monotonic media position in 48 kHz frames from hub start, plus the wall-clock
mapping captured at the device boundary, so events from analyzers, ASR, and
playback align on one timeline.

**Input chain (per surface).** capture → optional AEC (needs playback
reference; skipped if surface declares device AEC) → DC/high-pass → optional
denoise (skipped when surface declares pre-conditioning) → fan-out:
wake-word analyzer (always, if hub does wake word), VAD/activity analyzer,
ASR feed (only while listening), recorder/tap with a 300–500 ms pre-roll ring.
Pre-roll lets ASR begin at the detected speech onset; a ring buffer also keeps
recent audio for debugging and interruption evidence.

**Output muxing and ducking.** Output streams are mixed into the bus with:

- **Gain envelopes** (linear ramps in dB over attack/release; e.g. 20–50 ms
  fade for barge-in, 150 ms/400 ms for ducking) applied sample-accurately —
  tested with golden envelopes so no clicks or zipper noise.
- **Stream classes and arbitration**: `response` (TTS of the current turn),
  `sfx` (chimes/earcons), `content` (music/audio managed by the hub or pulled
  through the virtual content sink), `announcement` (agent notifications,
  queued behind policy). Within a turn, TTS phrases are sequenced;
  announcements never interrupt an active response unless policy says urgent.
- **Duck rules**: e.g. `when response active: content −12 dB (attack 150 ms)`;
  `when sfx active: content −6 dB`; rules are data, inspectable and editable
  via `audio duck`, applied by the mixer.
- **Barge-in**: on cancel, the response stream ramps to silence (≤ 50 ms),
  its queued frames are dropped, the TTS HTTP stream is closed (server cancels),
  and the generation is bumped. Content/duck state follows the rules back up.

**Local devices via PipeWire.** The hub is a normal PipeWire client: it
captures from the chosen source node and plays to the chosen sink node; it
never takes exclusive device ownership. For content it exports a virtual sink
node (working name `media_hub.content`) so any application can play into the
hub's content bus and therefore be ducked and mixed by the same envelopes.
PipeWire does graph mixing for external apps; media-hub does the mixing,
ducking, and arbitration for streams it owns. Speaker surfaces that need
acoustic echo cancellation start with PipeWire/WebRTC AEC (or device AEC);
AEC in our DSP using the known output reference is a later option. A mock/file
backend implements the same `Backend` trait for tests and replay without
PipeWire.

**Audio CLI/RPC surface (agent-facing).** All commands support `--json`,
return structured state (and a `trace_id` for mutations), use stable names,
and never have hidden side effects. Sketch:

```
media-hub audio status                     # devices, surfaces, buses, active streams, links, duck rules
media-hub audio devices [--json]
media-hub audio link stream:tts.response bus:interaction
media-hub audio unlink ...
media-hub audio gain content.music -6dB
media-hub audio duck add --by response --target content --db -12 --attack-ms 150 --release-ms 400
media-hub audio record --source local.default --seconds 5 --out take.wav
media-hub audio play chime.wav --stream sfx.chime
media-hub audio monitor --source local.default   # live level / VAD / wake-word / speech-rate meters
media-hub audio tap add local.default --ring 10s --name mic.tap
```

`media-hub describe` (or `system.describe`) returns a compact capability
snapshot an agent can read first: devices, surfaces, models/roles, active
sessions, available verbs. `media-hub rpc <method> [json]` is the raw escape
hatch.

### 2.4 Model plane (Loom clients)

- **Role registry.** Config binds roles to deployments: `chat`, `decision`,
  `asr`, `tts`, `transcribe` (finite), optional `turn`, `activity`,
  `wakeword`. At startup the hub reads `GET /v1/models` and `/v1/status`,
  checks capabilities/modalities, and reports missing or unhealthy roles via
  `doctor`. Deployments can be swapped in config without code changes.
- **Chat** — `POST /v1/chat/completions`, `stream:true` SSE; the hub owns the
  conversation history and sends the full prepared history each turn (interruption
  annotations included, §2.5). `X-Loom-Session`/prefix reuse is an optional
  optimization once the history shape is stable. Loom `timings` and usage are
  recorded on the turn. Tool calls, if used by the companion, come back as
  structured events and are executed by the hub/agent layer, never directly by
  the audio path.
- **TTS** — `POST /v1/audio/speech` with `response_format:"pcm"` (24 kHz mono
  PCM16), `voice`, `seed`, per speakable chunk. The hub's phrase chunker splits
  the streaming chat text at sentence/clause boundaries (and length limits)
  and sends one request per chunk; audio blocks flow directly into the response
  stream through a bounded queue, so HTTP backpressure paces generation. Each
  phrase finishes with a `Loom-Request-Metrics` trailer whose timing fields are
  logged. Voices: stock voices come from the package; uploaded voices are
  registered with `POST /v1/audio/voices` at startup/after model reload (they
  do not survive model unload, so the hub owns re-registration). Upstream's
  draft speech stack (ABI 3, growable context, ordered voices, persistent
  "takes"; see the WIP inventory) will later enable multi-voice dialogue and
  saved voices/performances; it is not a v0 dependency.
- **Streaming ASR** — a `StreamingRecognizer` consumes 16 kHz mono F32 and
  emits typed events: `partial`/`transcript` revisions (segment id, revision,
  text) and a committed `final`, plus optional `activity` (start, end,
  probability) and model EOU signals. Only the `final` feeds the LLM/agent;
  partials drive live indicators and turn decisions. The live transport aligns
  with upstream's realtime/speech work (§3.4) — an upstream `/v1/realtime`
  session or continuing recognition stream when available — with
  `/v1/audio/transcriptions` (utterance end) as the working fallback.
  Per-utterance streams are opened with pre-roll and closed with explicit
  finish; an utterance hitting a package limit is force-committed and
  continued. **Quality tiers**: the hub keeps the utterance audio and records
  whether the final came from a streaming model or a full-context verify pass;
  when a high-quality batch/offline model is configured, the final may be
  re-decoded with it (the DEVL / late-verify idea; exactness-grade engine
  support is a later Loom item).
- **Decisions** — `POST /v1/systemone`: `state` plus named typed questions.
  The hub wraps this in named **decision templates** (stable question text and
  criteria, e.g. `turn_complete`, `intent_route`, `barge_in`,
  `needs_confirmation`, `should_announce`) with thresholds in config. Results,
  probabilities, model id, and threshold outcome go to the event log.
- **Failure handling** — connect lazily, bounded timeouts per stage, one retry
  only for idempotent pre-first-byte failures; chat/TTS aborts are
  generation-scoped; model outages degrade to earcons/holding phrases +
  `bridge status`, never hang the audio loop. All client errors are typed.

### 2.5 Session controller, turns, and decisions

A session is created when a surface activates (wake word, PTT, or injected
text turn) and ends after an idle window or explicit close. States per session:

- `idle` — no active dialogue; surfaces may be asleep (wake word/PTT armed).
- `listening` — capturing an utterance for the hub; streaming ASR; partial
  transcripts logged and optionally shown on surfaces.
- `deliberating` — candidate end of utterance; decision models judge
  `turn_complete`; commit, extend, or time out.
- `responding` — reply text streaming (companion/agent) and/or TTS playing;
  ASR keeps listening for barge-in. Sub-status `thinking`/`speaking` is exposed
  to surfaces for indicators.

Agent work is **not** a controller state: submissions run asynchronously in
their sessions; their events may propose an announcement (policy: `should_announce`).

**Turn record** (stored in the event log): `turn_id`; utterances with all
ASR revisions and final text; activation source; decisions with evidence;
response text chunks; TTS phrases with per-phrase state (`queued`, `playing`,
`completed`, `cut`); timing marks; terminal state (`completed`, `interrupted`,
`failed`, `cancelled`). If barge-in cuts a phrase, the turn records the spoken
prefix (completed phrases + current phrase truncated) and the generated full
text. The conversation history keeps the actually-spoken text with a marker
("… [interrupted]") so the next LLM call knows what the user heard.

**Decision points** (templates; thresholds and timeouts in config):

| Trigger | Question | Type | Consumer / fallback |
| --- | --- | --- | --- |
| End of speech candidate (VAD silence or PTT release) | `turn_complete`: "Has the speaker finished their turn?" | noul | p ≥ high → commit; low ≤ p < high → wait up to T; then commit or ask again on more audio/transcript; hard max timeout commits. Fallback: VAD silence timer. |
| Speech detected while speaking | `barge_in`: `interrupt` / `backchannel` / `noise` | choice | First duck response −6 dB quickly on any speech onset; if `interrupt`, cancel generation and listen; if `backchannel`, restore and keep speaking; `noise`, restore. Fallback: cancel on speech energy + ASR words. |
| Committed user turn | `intent_route`: `answer` / `agent` / `audio_control` / `stop` / `ignore` | choice | Route to companion LLM, agent bridge, audio plane command, or drop. Fallback: `answer`. |
| Before privileged action or agent submission | `needs_confirmation` | noul | Policy layer requires explicit confirmation; voice-only "yes" is not an authenticator (§2.6). |
| Agent session event while busy | `should_announce` | noul | Queue announcement vs stay silent; fallback: queue and announce when idle. |

Decisions are always logged with inputs, model id, version, probabilities,
thresholds and the chosen branch. When a decision model is unavailable, the
fallback is deterministic and visible in the trace.

**Barge-in and interruption flow.** On speech onset during `responding`:
duck → `barge_in` decision → on interrupt: `generation += 1`, fade/cancel
response stream, close TTS/LLM requests, record spoken prefix, mark turn
`interrupted`, set state `listening` for the interrupting utterance (fresh
turn linked to the previous one). Agent sessions are untouched; if an agent
created the reply, its work continues and its own events remain intact.

**Announcements.** Agent sessions emit candidate announcements (completion,
question needing input, failure). Policy (`should_announce`, priorities,
quiet/idle checks) decides when the hub speaks them; announcements are queued
and ordered, never preempt an active response unless marked urgent.

### 2.6 Agent bridge and safety

- **`AgentSession` trait**: id, kind, state (`idle`, `working`,
  `waiting_input`, `done`, `failed`), `submit(task, context)`, `cancel`,
  `events()` stream. The companion brain is a session whose "model" is the
  Loom chat role plus hub-owned history; external sessions are adapters.
- **Adapters**: v0 ships the companion session plus one external adapter
  (choice to lock in review — candidates: Loom chat session via
  `/v1/chat/completions` with `X-Loom-Session` + tools, a CLI agent spawned
  per task emitting JSON events, or an A2A/ACP endpoint). Adapters translate
  into the same event vocabulary (`submitted`, `progress`, `needs_input`,
  `completed`, `failed`) and never block the audio path.
- **Voice-driven dispatch**: `intent_route: agent` → hub creates or resumes an
  agent session and submits the utterance plus a compact context (recent
  turns, user-specified references); the spoken reply may acknowledge and
  report that work continues. Asking for status is a normal route (either a
  direct controller answer from session state or a question to the agent).
- **Safety and authority**: audio is untrusted input; transcripts are data,
  not authority. The policy layer — not the LLM and not the decision model —
  authorizes privileged actions and tool calls. Risky actions need explicit
  confirmation and an allow-list per adapter/surface; voice alone is not an
  authenticator. Every submission, authorized action, and confirmation is in
  the event log. Privacy defaults: transcripts retained in the local event
  log; raw audio recording off unless a tap/recording is explicitly enabled.

### 2.7 Observability and debugging

- **Event log**: append-only JSONL per session (`$XDG_STATE_HOME/media-hub/sessions/<date>/<session>.jsonl`)
  with typed events: session/turn lifecycle, audio graph changes, transcript
  revisions, decisions, response text chunks, TTS phrase/audio transitions,
  duck/cancel, model requests with timings, agent events, errors. Events
  carry `ts_mono_ms`, `ts_wall`, `session_id`, `turn_id`, `generation`,
  `trace_id`, `kind`, payload; schema shared in `protocol`. In-memory bounded
  rings feed live commands; the log is the source of truth for replay.
- **Traces**: a turn's trace is its causal tree. `media-hub trace last` prints
  a compact timeline with latency marks (activation → speech end → commit →
  decision → first text token → first TTS phrase → first audio played →
  completion or interruption), decisions with probabilities, and model
  timings (Loom metrics parsed and attached).
- **Replay**: `media-hub replay <session|fixture>` feeds recorded audio and
  events through the hub with a simulated clock and fake/short-circuited
  models; `media-hub bench` runs latency scripts. Golden replay tests guard
  decision behavior.
- **Isolated tools**: `asr listen [--file|--mic]`, `tts say "..." [--voice]`,
  `decide <template> --state …`, `audio monitor`, `models status`,
  `agents list`, `signal analyze <file>`, `doctor`. Each talks to the daemon
  for live state or runs the same library code offline.
- **Logs/metrics**: `tracing` structured logs with `trace_id` spans; RUST_LOG
  control; counters and latency histograms exposed as text via
  `media-hub metrics` (Prometheus format) and mirrored from Loom's `/metrics`
  and `/v1/status` in `doctor`.

### 2.8 Config, state, deployment

- Config: `$XDG_CONFIG_HOME/media-hub/config.toml` (override `--config`).
  Sections: `[hub]` (socket path, state dir, log filter), `[[surfaces]]`
  (id, kind, PipeWire device match, processing overrides), `[audio]`
  (default source/sink, content virtual sink, duck rules), `[models]`
  (endpoint — Unix socket or loopback URL — and role → deployment map),
  `[decisions]` (thresholds/timeouts), `[agents]` (adapters/sessions),
  `[policy]` (confirmation rules, retention). Config is validated at startup
  and on `system.reload` where safe.
- Runtime: socket at `$XDG_RUNTIME_DIR/media-hub/hub.sock`, permissions 0600.
- Deployment: `media-hub serve` as a systemd user unit; `loom-serve` as its
  own unit on GPU 1 (`amdgpu://1` per workspace GPU allocation) with loopback
  or Unix-socket listeners (or the sandbox launcher). Model packages are
  fetched with `loom-fetch` from archived/cached assets (asset procedure is
  `sw-4fe`). `media-hub doctor` verifies devices, socket, Loom readiness, role
  bindings, and model package requirements.
- Dependencies (initial review list, all to be justified in M0): `tokio`,
  `serde`/`serde_json`, `toml`, `clap`, `tracing`+`tracing-subscriber`,
  `thiserror`, `reqwest` (or hyper) with streaming, `tokio-tungstenite`,
  `pipewire` (client bindings), `nnnoiseless` (RNNoise), `rubato`
  (resampling), a lock-free SPSC ring crate, `bytes`. No SQLite initially: the
  event log is JSONL with in-memory indexes; indexes can be added later if
  queries need it.

## 3. Protocols

### 3.1 Layers

| Boundary | Transport | Encoding | Notes |
| --- | --- | --- | --- |
| Device ↔ hub | PipeWire client API (ALSA fallback later) | F32 native | Hub plays/captures via streams; virtual content sink |
| Surface ↔ hub (remote/discrete) | WebSocket `mh.surface.v1`; later WebRTC (Opus/SRTP + data channel) | JSON text events + binary PCM frames (§3.3) | Local PipeWire surfaces bypass this |
| CLI/programs ↔ hub | Unix stream socket | JSON-RPC 2.0, newline-delimited JSON (§3.2) | 1:1 CLI mapping; `events.subscribe` notifications |
| Hub ↔ loom-serve | HTTP/1.1 over Unix socket or loopback + WS for live recognition (§3.4) | OpenAI-shaped JSON/multipart, SSE, raw PCM, `Loom-Request-Metrics` | No auth in Loom: keep it on Unix socket/loopback/sandbox |
| Hub ↔ agent sessions | Adapter-specific (internal trait) | JSON events | ACP/A2A/HTTP/CLI are adapter choices |
| Hub → storage | Files | JSONL | Event log, traces, fixtures |

### 3.2 Control RPC and CLI

Transport: one Unix stream socket; each message is a single JSON-RPC 2.0
object on one line (newline-terminated), max 1 MiB; server notifications are
JSON-RPC notifications with method `event` filtered by `events.subscribe`.
Every result of a mutating call carries `trace_id`; errors use stable string
codes plus `data.hint`. `media-hub rpc METHOD [JSON]` exposes the raw surface
and `media-hub schema` prints method/event schemas so agents can discover
verbs without parsing help text.

Method groups (first cut):

| Namespace | Examples |
| --- | --- |
| `system.*` | `describe`, `status`, `doctor`, `version`, `config.get`, `reload`, `metrics`, `shutdown` |
| `audio.*` | `devices`, `status`, `graph`, `link`, `unlink`, `gain`, `mute`, `duck.list/add/remove`, `tap.add/remove`, `record`, `play`, `monitor.start/stop`, `content.status` |
| `models.*` | `catalog`, `roles`, `health`, `voices.list/register`, `bench` |
| `surfaces.*` | `list`, `status`, `enable/disable`, `config.set` |
| `sessions.*` | `list`, `get`, `open`, `close`, `interrupt` |
| `turns.*` | `start` (inject text or simulated PTT), `push_to_talk`, `cancel`, `say`, `get`, `trace` |
| `decisions.*` | `ask <template>`, `list`, `thresholds.get/set` |
| `agents.*` | `list`, `submit`, `cancel`, `events`, `output`, `announce` |
| `trace.*` | `get`, `last`, `follow`, `export` |
| `events.*` | `subscribe`, `unsubscribe`, `recent` |
| `debug.*` | `inject_audio`, `feed_file`, `echo_roundtrip`, `replay` |

CLI rules: `media-hub <noun> <verb>`, `--json` for machine output, human
summary by default; mutating commands print the resulting state/diff; exit
codes distinguish usage, not-found, conflict, backend-unavailable. The CLI
never keeps state; it is always a projection of the daemon.

### 3.3 Surface protocol `mh.surface.v1`

For remote clients and discrete devices. One WebSocket connection per
surface. Text frames are JSON events with a `type` field; binary frames are
PCM audio with a fixed 24-byte header (little-endian unless noted):

```
offset 0: u8  version=1 · u8 kind (1=input, 2=output) · u8 format (1=PCM16LE) · u8 channels
offset 4: u32 sample_rate
offset 8: u32 stream_id
offset 12: u32 generation
offset 16: u64 start_frame      (frame position in the stream at 48 kHz hub timeline)
offset 24: payload              (interleaved PCM16)
```

Handshake and events (names draft):

- client → hub: `hello` {protocol, surface_id, capabilities {wakeword, vad,
  aec, full_duplex}, input/output geometry, clock}, `ptt.down`, `ptt.up`,
  `wake.detected` (when device did wake word), `speech.started`,
  `speech.stopped` (when device VAD is authoritative), binary input frames,
  `playback.done` {generation, frames_played}, `interrupt` (stop button),
  `configure`, `ping`.
- hub → client: `welcome` {session_id, assigned stream ids, output geometry,
  duck/clock hints}, `state` {state: idle/listening/thinking/speaking},
  `transcript` {turn_id, segment_id, revision, text, final}, `response.text`
  {turn_id, generation, delta}; binary output frames, `output.cancel`
  {generation, fade_ms}, `announcement` (optional), `agent.status`, `error`,
  `pong`.

Rules: binary frame boundaries are not playback timestamps — positions come
from `start_frame` and cumulative samples; surfaces retain partial samples
across reads. `generation` in output frames must match the latest generation
or be dropped. On `output.cancel`, the surface fades/stops queued playback
within `fade_ms` and reports `playback.done` with frames actually played.
The hub does format conversion; a surface declares only its native geometry.
Input frames carry hub-timeline positions estimated from the client clock at
session start with periodic offset correction (jitter buffer in the hub;
target 60–120 ms for remote surfaces; local PipeWire needs none).

Why not Wyoming: it frames per-service request/response pipelines, not a
session with generations, cancellation, and duplex audio. Why not MCP: MCP is
text-first tool request/response, not a realtime media transport. Neither is
ruled out as an adapter later.

### 3.4 Loom live-audio access: align with upstream WIP

Upstream is building the live voice surface itself (details in
[the WIP inventory](../analysis/loom-upstream-wip-inventory.md)):

- closed draft **#2056** (`/v1/realtime?model=assistant`, WebSocket): named
  assistants composing recognition, text, speech and optional activity
  deployments; OpenAI GA-style events (`input_audio_buffer.append/commit`,
  `response.create`, `response.output_audio.delta`, `response.cancel`,
  `conversation.item.truncate`, `function_call_output`), base64 PCM16 24 kHz
  mono, `server_vad` via the activity service, tools, interruption, weighted
  execution budget. It was closed for splitting into reviewable PRs; its head
  ref is preserved as the integration reference.
- draft stack **#4234 / #4240 / #4230 / #4241**: growable speech request
  caches, Speech ABI 3 (fixed/growable state, ordered voices, portable takes),
  and HTTP save/replay of voice references and performances.
- **#2132** continuing-text speech is design-blocked; do not depend on it.

Hub plan: do not add a competing live-audio wire protocol to our fork. The
hub's `StreamingRecognizer` and speech clients stay transport-agnostic; the
M2 bring-up uses existing HTTP profiles with the finite-upload fallback and
Loom CPU fixtures, and can optionally spike (read-only) against the preserved
#2056 head ref to validate event semantics. When upstream lands live
recognition or realtime sessions, one adapter speaks it. The hub's turn
controller, decision models, agent bridge, audio plane and traces remain
hub-owned whether or not Loom's realtime endpoint is used. TTS continues with
phrase-chunked `/v1/audio/speech` requests; incremental text into speech waits
for an approved upstream design.

### 3.5 Agent bridge protocol boundary

Internal trait first; external protocols as adapters. The survey's take on
A2A/ACP/AG-UI/MCP: MCP for tools only if an adapter exposes tools; A2A if we
delegate to independently operated agents; ACP (Zed's coding-agent protocol)
or a CLI adapter for coding agents; Loom's own HTTP chat with
`X-Loom-Session` for the companion/tool-using chat. The hub's event vocabulary
(`submitted`, `progress`, `needs_input`, `completed`, `failed`) is what the
voice layer and trace see, regardless of adapter.

### 3.6 Versioning

`mh.rpc.v1`, `mh.surface.v1`, and an event `schema_version`
in the log header. Additive fields allowed in events; unknown event kinds
logged and ignored by old readers; breaking changes bump versions. Loom
profiles are OpenAI-shaped and validated via `/v1/models` capabilities rather
than assumed.

## 4. Models

Selection criteria: **output quality first** (within the machine's budget),
then streaming behavior and latency, license compatibility, fit to Loom's
execution model and portability targets, language coverage, and active
maintenance. Candidate details, numbers, and sources are in the
[survey](model-and-prior-survey.md).

**v0 defaults (on this host, GPU 1) and quality-first targets:**

| Role | v0 bring-up | Quality target / next port | Caveats |
| --- | --- | --- | --- |
| ASR (partials + final) | **Moonshine Streaming Tiny** (only recognition package in `hrx-library` today; AMDGPU; adapter with finite fallback) | **Qwen3-ASR-1.7B family** (Apache-2.0, 52 languages, 5.76% avg English WER): Qwen3-ASR for offline finals, Confucius4-R2T2 checkpoint for stable-prefix streaming; **Nemotron 3.5 ASR Streaming 0.6B** (40 locales) for native streaming; **Cohere Transcribe 2 / Granite Speech 5.0 470M** as batch-final candidates | Moonshine: English only, ≤ 40.96 s per stream, no diarization/alignment — bootstrap only. Finals follow the verified-final tier (§2.4) |
| TTS | **Pocket TTS** (existing Loom package; `/v1/audio/speech` per phrase; voice upload) | Qwen3-TTS (Apache-2.0, 10 languages, cloning), Kokoro/Supertonic as light alternatives; upstream ABI 3 + takes for multi-voice/persistent voices when landed | English stock voices (alba/marius/anna); 4 rows; 4,096 input tokens; speed 1 |
| Chat / companion brain | Loom chat deployment bound to the `chat` role | Same; pick per machine budget | `/v1/chat/completions` SSE, full history; Qwen3.8-Flash-Next / 27B in library today; loom-fun has smaller packages |
| Decisions | SystemOne profile via `/v1/systemone`; deterministic thresholds until a model port lands | Laya-class decision model (421M ModernBERT, Apache-2.0) or similar; port to Loom | No learned decision package in `hrx-library` yet |
| VAD / activity | Loom activity model (port FireRedVAD or Silero) | Recognition service activity output | No package yet; energy VAD for tests only |
| Wake word | Loom port of openWakeWord-style model (CPU for efficiency) | Device-side wake word on discrete surfaces later | Phrase(s) to choose in review |
| Turn detection | Smart Turn v3 port (audio) and/or text `turn_complete` decision; EOU tokens from ASR models when present | Same, fed as decision inputs | 8 MB int8, 23 languages, BSD-2-Clause |
| Denoise | RNNoise via `nnnoiseless` (Rust) | DeepFilterNet3 optional Loom port; A/B against ASR WER | Per-surface toggle |
| AEC | none for headset v0 | PipeWire/WebRTC AEC on speaker surfaces (before denoise) | — |

**Loom gaps to close (work items, not blockers for M0–M1)** — see the
[WIP inventory](../analysis/loom-upstream-wip-inventory.md) for what upstream
is already doing:

- G1 live audio over the network: **align with upstream** `/v1/realtime` /
  continuing recognition work; hub adapter + finite fallback now, optional
  spike against the #2056 head ref; no own wire protocol.
- G2 incremental text into speech: upstream design-blocked (#2132); hub uses
  phrase-chunked HTTP TTS and revisits only if upstream approves.
- G3 utility model packages: VAD/activity, wake word, audio turn classifier
  (Smart Turn v3), denoise (later); plus EOU-aware ASR checkpoints (Parakeet
  EOU, turn-aware Qwen3-ASR LoRA).
- G4 decision model package for `/v1/systemone`.
- G5 quality ASR/TTS ports: Qwen3-ASR-1.7B family (Confucius4-R2T2), Nemotron
  3.5 ASR Streaming 0.6B, Cohere Transcribe 2 / Granite Speech 5.0, Qwen3-TTS;
  multilingual.
- G6 Vulkan/SPIR-V validation and CPU (`task`) ports where needed (upstream is
  hardening Vulkan; track #3692 and Vulkan branches).
- G7 any service-shape additions (e.g. audio classifier) kept minimal and
  aligned with existing recognition/decision patterns; upstream ABI 3 / takes
  are theirs, not ours.

**Assets and provenance.** Initial needs: Moonshine package + weights;
Pocket TTS package + stock voice recordings; small test fixtures (synthetic
audio + Loom's deterministic fixtures). Downloads, staging, `/archive`
promotion, and provenance docs follow `sw-4fe`; no downloads are performed by
this design.

## 5. Milestones and verification

Proposed implementation packages (decompose into beads only after review
locks this design):

| Milestone | Scope | Acceptance (testable) | Depends on |
| --- | --- | --- | --- |
| **M0 Foundations** | Cargo workspace; protocol types; config; RPC server/client; CLI skeleton; event log + trace skeleton; `serve` loop; `doctor`; CI script | `media-hub serve` + `rpc system.status` roundtrip over Unix socket; protocol serde tests; `doctor` reports missing Loom/socket cleanly; simulated backend compiles | — |
| **M1 Audio plane** | `audio` graph/mixer/envelopes/arbitration/timeline; PipeWire backend; virtual content sink; taps/record/play; `audio.*` CLI | Golden tests for fade/duck envelopes and mixer; on VOID headset: live tone playback, 10 s mic capture, duck demo, tap recording; `audio graph --json` stable | M0 |
| **M2 Model plane + live bridge** | Install `hrx-loom` SDK + fetch models (cache); hub `models` clients (HTTP profiles SSE/PCM/voices/transcriptions/systemone), role registry, fakes; finite-upload recognizer fallback + deterministic Loom fixtures; optional spike against upstream #2056 head ref; `asr listen`, `tts say`, `models status` | Client conformance against Loom CPU fixtures; finite transcription + phrase TTS against fixture/Loom GPU; first-audio/RTF timings recorded; failure-mode tests; upstream live path tracked in the WIP inventory (no fork endpoint required) | M0; parallel with M1 |
| **M3 Turn loop v0** | PTT + turn controller; pre-roll + streaming ASR per utterance; VAD/silence commit + timeout; chat SSE; phrase chunker; TTS streaming; barge-in generations; conversation state; trace + replay | Scripted e2e: fixture audio → hub (sim audio backend) → Loom fixture servers passes in CI; live PTT conversation with local models; barge-in cuts audio and next turn's prompt contains spoken prefix; `trace last` shows stage timings | M1, M2 |
| **M4 Decisions + always-on** | SystemOne wrapper + template/threshold config; port a decision model package to Loom; Smart Turn v3 and/or text EOU; VAD/activity model; wake word in Loom; RNNoise; `decide`, `monitor`, `signal analyze` | Wake word starts session; EOU decision logged with probabilities and beats fixed timeout on fixtures; backchannel vs interrupt fixtures; denoise toggle changes ASR input (A/B logged); decision fallbacks tested | M3 |
| **M5 Agents + content routing** | `AgentSession` trait + companion session + one external adapter; submissions, status, announcements; content bus virtual sink; duck rules for content vs response/sfx; SFX assets; `agents.*` CLI | Voice "ask <agent> …" creates session and acknowledges; completion announcement queued/announced by policy; music through `media_hub.content` ducks −12 dB during response and restores; cancel/timeout tests | M3 |
| **M6 Surfaces + portability + quality models** | `mh.surface.v1` server + reference remote client; surface capabilities/arbitration; WebRTC spike; Vulkan/SPIR-V validation on GPU 1/target; first ASR quality port (Qwen3-ASR family / Confucius4-R2T2 or Nemotron 3.5 Streaming) with verify-late final comparison; model ports as needed; systemd unit; archive assets per `sw-4fe` | Reference client does PTT/wake and receives streamed transcript/TTS over WS with cancellation; Vulkan smoke of ASR/TTS packages documented; WER/latency comparison (Moonshine vs quality target) recorded; clean-machine deployment runbook | M4, M5 |

**Testing strategy**

- Pure unit tests for `protocol`, `audio`, `signal` envelopes/mixer,
  decision thresholds, history/interruption construction; simulated clock
  where time matters.
- Protocol conformance against Loom's deterministic CPU fixtures
  (`fixture/speech`, `fixture/recognition`, `fixture/decision`) so CI needs no
  GPU or weights; the same client code hits learned packages on GPU 1.
- Fake model server for timeouts, disconnects, malformed events, slow readers.
- End-to-end scripted sessions with recorded WAV fixtures and the simulated
  audio backend; golden replay of decision outcomes; trace assertions
  (stage latency marks, decision evidence present).
- Live smoke tests on the VOID headset + GPU 1 (tone, capture, PTT turn,
  barge-in) with results noted in `docs/`.
- Latency benchmark (`media-hub bench`) with p50/p95 per stage checked against
  §1.4 targets.

**Risks and mitigations**

| Risk | Mitigation |
| --- | --- |
| Fork drift from `ROCm/hrx-system` | Check the [WIP inventory](../analysis/loom-upstream-wip-inventory.md) before any serving change; keep the fork small; align live audio with upstream's realtime series; rebase regularly; upstream writes need permission |
| Bootstrapped, English-only v0 models | Moonshine is bring-up only; the quality-model plan (§4) has named targets; the recognizer interface supports a verified-final tier from day one; quality port scheduled for M6 (earlier spike if budget allows) |
| Decision model port slips | Deterministic VAD/timeout/LLM-free fallbacks from M3; decision templates and thresholds exist independent of the model |
| Latency on smaller machine | Streaming everywhere; model sizing by role in config; benchmark in M6; text decisions are tiny compared with chat |
| Vulkan/SPIR-V gaps | Validate early (M2/M6 spikes); RDNA3 native is the fallback target on AMD hardware |
| Barge-in mistakes (false triggers) | Two-stage duck → decision; logged evidence; tune thresholds on fixtures and real use |
| Scope creep into a framework | One owner per concern, traits only at real seams, CLI/RPC/JSON as the interface; non-goals list enforced in review |
| Privacy / misuse of voice | Local-only defaults, explicit recording taps, voice not an authenticator, policy-gated actions, logged decisions |

## 6. Open questions for review

1. **Language and shape.** Rust workspace, single `media-hub` binary with
   `serve` + RPC CLI (recommended) — or Python monolith for faster hacking?
2. **Live ASR path.** Align with upstream's realtime/speech WIP — hub adapter
   + finite fallback now, optional spike against the preserved #2056 head ref,
   no competing fork endpoint (recommended after the WIP inventory) — or build
   our own short-term bridge anyway?
3. **Decision layer in v0.** Model-driven `turn_complete`/`barge_in`/
   `intent_route` from M3–M4 with deterministic fallbacks (recommended), or
   PTT + silence timeout first and decisions later?
4. **Wake word phrase(s) and placement.** Hub-side first (recommended, with a
   Loom CPU model) or wait for a discrete device that does its own?
5. **Agent bridge first adapter.** Which comes first: companion-only
   (Loom chat role), Loom chat sessions with tools, a CLI coding agent, or an
   A2A/ACP endpoint? What are the first concrete agent tasks to drive by
   voice?
6. **TTS voice/persona.** Start with a stock Pocket TTS voice; when do we
   register a custom voice (and whose recording)?
7. **Ducking scope.** Hub-managed content + `media_hub.content` virtual sink
   (recommended) vs also ducking arbitrary PipeWire applications via node
   volumes?
8. **Target machine budget.** CPU/GPU/RAM of the smaller RDNA3/Vulkan machine,
   to size chat/ASR/TTS model choices per role?
9. **Retention/privacy default.** Event log retains transcripts and decisions
   by default, raw audio only via explicit tap/recording (recommended) — or
   audio retention off always?
10. **Lock-in mechanics.** After review: mark this doc accepted, create ADRs
    for any changed decisions, and split §5 milestones into beads with
    dependencies.
11. **ASR quality budget.** For the smaller machine (specs still unknown):
    can we afford a 1.7B-class ASR (Qwen3-ASR family) alongside chat + TTS and
    a verify-late final, or do we size ASR to a 0.6B-class streaming model
    (Nemotron 3.5 / Granite 470M) and use the larger model only on this host?
    Which languages must v1 cover beyond English?
