# media-hub — high-level design (accepted v0)

Status: **v0 design accepted** (2026-12-25, `sw-dt8`; first draft 2026-12-24).
Review answers are folded in below; changed/added decisions are recorded in
[ADRs](adr/) and §6 is the resolution log plus the product choices still
intentionally open. Milestones M0–M6 (§5) are implementation beads under epic
`sw-fr2` (`sw-fr2.1`–`sw-fr2.7`).
Companion documents: [Loom serving surface analysis](../analysis/loom-audio-serving-surface.md),
[Loom upstream WIP inventory](../analysis/loom-upstream-wip-inventory.md),
[models and prior art survey](model-and-prior-survey.md),
[ASR options and latency estimates](asr-options-and-latency.md),
[model-implementation guide](../guides/model-implementation-guide.md).

## 0. The one-page version

media-hub is a single-user, local-first **voice companion and audio front end
for agents**. It owns the audio plane (devices, streams, processing, mixing),
holds conversation and turn state, decides what to do with what it hears
through a deterministic gate/policy layer (VAD, wake, timeouts, speakability)
topped by optional *decision models*, talks to models served by Loom, and
bridges to agent sessions. It is not a general voice-agent framework and not a mashup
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

The voice path is a **cascade**: wake/PTT → utterance ASR (full-context decode at commit) → decision models →
companion LLM or agent session → streaming TTS → output mixer, with
generation-tagged output so barge-in cancels speech without losing
conversational or agent state. Every decision, transcript revision, audio
transition, and model timing is recorded; each RPC result points at a trace.

Decisions (accepted for v0 unless marked open/deferred):

| # | Decision | Alternative(s) considered |
| --- | --- | --- |
| D1 | **Locked.** Rust Cargo workspace; one binary `media-hub` where `media-hub serve` is the daemon and other subcommands are RPC clients. Python only for utility/scripting tools, never the daemon. If the optional inference host (§3.5) is ever built, its implementation language (C++ or Bazel-style Rust, whichever fits the rest of the project then) is deferred to that decision | Python monolith; separate daemon/CLI binaries |
| D2 | Hub is a PipeWire client (capture/playback streams + virtual content sink); logical audio graph exposed via RPC/CLI | Manage PipeWire via subprocesses (`pw-cli`, `wpctl`); own ALSA devices exclusively |
| D3 | Control plane = JSON-RPC 2.0 over a Unix socket, CLI mirrors it 1:1 with `--json`; no MCP in the core | MCP server; HTTP REST; gRPC |
| D4 | **Amended by [ADR-0008](adr/0008-streaming-audio-backplane.md) (2026-12-27).** Model plane = `loom-serve` HTTP profiles for finite roles plus the `loom-serve-voice` reference streaming recognition/observation server using candidate `loom.stream.v1` aligned with Loom's native continuing recognition stream semantics; independent streaming wire work is sanctioned as an upstream bootstrap (not a permanent fork) and upstream `loom-serve` is the target home; hub keeps a narrow streaming client role and finite-upload fallback | Build a permanent parallel engine; embed native Loom serving; finite uploads only; avoid streaming audio entirely |
| D5 | Cascaded pipeline for v0/v1; full-duplex speech-to-speech models are a later research alternative | Moshi/PersonaPlex-style end-to-end S2S now |
| D6 | **Deterministic gates first, learned decisions second.** Local preprocessing/gating runs unconditionally (VAD, pre-roll, wake/address gate, timeout policy); classic deterministic fallbacks (VAD silence, PTT release, energy) are the baseline and may ship as the only implementation. Decision models (SystemOne-style, plus acoustic turn/activity models) layer on top and may be absent | Model-first policy; LLM-only policy |
| D7 | Barge-in via output *generations*: cancel current response stream, keep partial spoken-text state, never cancel agent work | Stop on any speech; no cancellation |
| D8 | Event log + traces + replay from step 1; isolated debug CLIs per subsystem | Logging-only; add observability later |
| D9 | Surfaces: local PipeWire in v0; WebSocket surface protocol for remote/discrete devices; WebRTC later | Wyoming compatibility; WebRTC from day one |
| D10 | Media/AV is deferred but stream kinds, surface capabilities, and routing are typed so video/capture can be added later | Design only for audio |
| D11 | Utterance-level, final full-context ASR at commit is the transcript of record (cold or half-streamed: stream-encoded blocks + cached decoder KV, finalized at commit per ADR-0008); dictation metrics are not goals; streaming/draft outputs are control/sensor data for turn-taking/address/barge-in, not user-visible partial captions by default | Streaming ASR with stable user-visible partials (dictation/caption style) |
| D12 | **Locked for v0.** Primary ASR port target: **Qwen3-ASR-1.7B family** on the W7900 (full-context cold decode first, half-stream cached encoder/KV later); one port also unlocks Confucius4-R2T2, the forced aligner and turn-aware LoRA. **Granite Speech 5.0 470M TurboCTC** as the fast/small companion port; Cohere Transcribe 2 / Nemotron 3.5 Streaming kept as bench alternatives | Cohere Transcribe 2 (top English batch), Nemotron 3.5 ASR Streaming 0.6B (native multilingual streaming), other ports first |
| D13 | Model engine boundary stays hub-owned (`ModelPlane` / `models` adapter): `loom-serve` HTTP is engine A for v0; a **dedicated audio inference host** (Loom kernels/packages, loom-serve decisions in spirit, hub-owned Unix protocol) is designed-for but **not decided** — triggers in §3.5 | Commit to loom-serve audio internals; build a dedicated host now |

| D14 | **Model ports in v0 target both gfx11 (W7900) and x86-64 CPU (`task` device)** unless a documented infeasibility is approved; portable kernels first, architecture-specific templates only where needed; CPU doubles as the scalar/reference oracle. Latency budgets apply to the W7900; CPU correctness + RTF are reported | GPU-only port; wait for Vulkan |
| D15 | **Amended by [ADR-0008](adr/0008-streaming-audio-backplane.md) (2026-12-27).** No idle/always-on hot-mic streaming to models or cloud. An explicitly opened, bounded tap/wake listening window may stream mic audio to local hub streaming recognition/observation models (VAD/EOU/streaming ASR control sensors, half-streaming ASR); chat/LLM never receives raw audio. The transcript of record stays a final full-context (cold or half-streamed) decode at commit; the window auto-closes | Continuous idle mic stream to remote/chat/LLM; strict no-streaming reading that blocks continuing audio/control sensors |
| D16 | **Activation:** push-to-talk first (M3); wake word **"muppet"** hub-side with a local CPU model (M4, phrase feasibility verified early); conversation windows (a wake/PTT-opened hot window with VAD-segmented utterances, linger timeout/"stop" closes it) are the intended long-term experience, tuned by feel | Wake word device-side first; PTT forever |
| D17 | **Bounded spoken replies:** the companion/agent prompt asks for speak-friendly text, and a model-free hub gate holds long or non-speakable replies (code, ASCII art, tables, URLs) before TTS and offers a choice ("The muppet wrote NNNN characters of text — want the gist or the whole thing?"), with a per-turn spoken-time cap | Send all agent text to TTS; prompt-only control |
| D18 | **Companion and agent harness:** the companion is a "shit-talking friend" with a persona prompt (config/`AGENTS.md`-style). v0 ships the built-in companion session plus one external adapter: an **OpenCode session** bound to a named per-topic workspace directory whose `AGENTS.md` is the persona (e.g. a movie shit-talking persona forked per movie). A custom harness may replace it later — keep the `AgentSession` trait small | Custom harness first; tools-only Loom chat; A2A/ACP endpoint first |
| D19 | **TTS provider is open** (treated like ASR: survey + port ladder, quality first). Pocket TTS is the current bring-up package, not a locked choice; voices/persona come later | Lock Pocket TTS as the v0 voice engine |
| D20 | **v0 is English-only** interaction. ASR models may be multilingual internally, but the product scope, prompts, and evaluation are English until v1 | Multilingual v0 |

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

**Primary use cases (voice-only companionship, v0):**

1. **Game companion.** The user plays a game and chats with the companion by
   voice — questions, notes, help, encouragement — without looking at a chat
   window or breaking immersion. Turns are utterance-level and interleaved
   with an activity that is already producing audio.
2. **Co-watching / movie shit-talking.** The user watches old movies and talks
   back to them; the companion reacts, jokes, or answers "who is that?" /
   "what did she say?". No screen attention is available; the user may be
   quiet for long stretches, then fire short quips.

What follows from this — it changes the ASR design relative to dictation
systems:

- **No dictation metrics.** Nobody watches partial transcripts. Hypothesis
  stability, flicker, and intra-utterance visual feedback do not matter and
  are not optimized. The transcript of record is produced at utterance end
  by the best full-context (bidirectional) model that fits the latency budget
  at concurrency 1. Plain batch decode at commit is fast enough for one user:
  Qwen3-ASR-1.7B takes ~80–115 ms median time-to-final at one stream on an
  A100 with no speculative drafts. Streaming ASR is optional; if used, a
  small streaming model is a *control sensor* (end-of-turn, barge-in, address
  detection) whose revisions are never user-visible and never sent to the LLM.
  Half-streaming (stream audio in, single final out) only helps model families
  whose encoder/decoder state can be cached during speech — windowed-encoder
  speech-LLMs like Qwen3-ASR; details and candidates in
  [ASR options and latency](asr-options-and-latency.md).
- **Turn-taking is the latency budget.** End-of-turn detection (patient,
  semantic, context-aware), final decode, LLM first token, and the first TTS
  phrase dominate felt delay. Short quips, thinking pauses, and long quiet
  stretches need a partner-like `turn_complete` decision, not a fixed silence
  timer. The metric to watch is time-to-final: last audio sample → final
  transcript text.
- **Signal-based observations are first-class.** The useful streaming output
  is not text: time-aligned per-frame/segment probabilities (speech activity,
  turn-yield, address/wake, barge-in type, audio events) drive segmentation
  and routing. Loom's recognition `activity` events plus hub signal analyzers
  feed an observation stream on the media timeline; decisions consume
  observations and optional drafts, never needing a visible transcript.
- **Sideband conversation (v0 assumption).** The user wears an earbud + mic
  and keeps hearing the primary content; the companion is a point-to-point
  sideband. Conversation is a long-lived session spanning the activity;
  context is given verbally or injected as a typed turn (`turns.start` text,
  the same path as agent-injected turns). v0 does not route, duck, or tap the
  game/movie audio; content bus, ducking, and shared media context layer on
  later without changing the primary modality.
- **Everything is conveyed by audio.** Thinking/listening cues (if any) are
  earcons or voiced, not screens; errors and "what?" moments are handled
  verbally.

**Initial hardware baseline (locked for v0):** Radeon PRO W7900 (48 GB, this
host). RX 9070 16 GB / Vulkan tuning is deferred; keep model roles swappable.

### 1.2 Goals

**v0 — first usable local companion (single host, local headset).**

1. Audio plane: enumerate local devices, build a logical source → bus → sink
   graph, manage gain/ducking, tap/record/play streams, all inspectable and
   controllable from CLI/RPC.
2. Model plane: discover and use `loom-serve` deployments by role; stream chat
   tokens; stream TTS PCM; utterance-level full-context ASR at commit; evaluate
   typed decisions.
3. Turn loop: push-to-talk first, conversation windows after wake word;
   utterance capture with pre-roll; deterministic gate/timeout commit with
   optional model-driven end-of-turn; full-context final transcript;
   companion LLM conversation ("shit-talking friend" persona) with retained
   history; bounded streamed speech reply (speakability/length gate);
   barge-in; interruption-aware history.
4. Signal layer: local VAD and denoise on the interaction input always on;
   wake word **"muppet"** (hub-side, local CPU analyzer) and semantic
   end-of-turn added in the same architecture (§5 M4). No model hears a hot
   mic: only gated, segmented utterances reach ASR/decision/chat.
5. Agent bridge: a session abstraction with the companion as the first
   "session", the OpenCode-session adapter as the first external adapter
   (named per-topic workspaces), asynchronous submissions and announcements.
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
Windows/macOS hosts, cloud-only services, dictation/caption UX (partial
transcript display or stability), and changes anywhere in `ROCm/*` (our fork
is ours; upstream requires explicit permission).

### 1.4 Quality targets

| Property | Target (local host, v0) |
| --- | --- |
| End-of-speech → first audio out (p50 / p95) | ≤ 500 ms / ≤ 900 ms with local models, recorded per turn |
| Time-to-final (last audio sample → final transcript text) | Starting target: ≤ 250 ms p50 / ≤ 500 ms p95 on W7900 with the chosen full-context model at concurrency 1; revisit with real measurements (validated by `sw-gra.4`; RX 9070 by bench) |
| Barge-in reaction (speech onset → output ducked) | ≤ 100 ms; full cancel ≤ 250 ms |
| Spoken reply boundedness | The hub never auto-speaks code/ASCII art/tables or a reply beyond the configured spoken-length threshold: it offers a gist or the full text instead; a per-turn spoken-time cap asks "shall I go on?" |
| Partial transcripts | not user-visible; control-sensor revisions logged only for debugging |
| Media distractions | wake/address/EOU robust to movie dialogue and game audio; tested with distractor fixtures |
| Audio callback safety | no allocation, locks, or I/O in real-time audio callbacks |
| Losslessness | no dropped turns; audio/transcript/decision evidence for every turn; replay reproduces decisions |
| Portability | ML only via Loom; host audio Linux/PipeWire; no CUDA/ROCm SDK dependency; model ports compile and pass correctness on gfx11 and x86-64 CPU (`task`), arch-specific paths isolated; Vulkan-spike documented |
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
wake-word analyzer (always, if hub does wake word; phrase **"muppet"**),
VAD/activity analyzer, ASR feed (only while listening), recorder/tap with a
300–500 ms pre-roll ring (initial default 400 ms).
This deterministic local gate is always on and does not depend on any model:
wake detection opens a conversation window (or VAD speech onset while a window
is open); VAD segments utterances; only those segments (with pre-roll) are sent
to ASR/decision/chat. No mic stream is ever handed to a model indefinitely
(D15). Pre-roll lets ASR begin at the detected speech onset; a ring buffer also
keeps recent audio for debugging and interruption evidence.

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
In the v0 sideband setup the game/movie audio is not routed through the hub
(the user hears it directly and the companion mixes into the same earbud via
PipeWire), so content routing, ducking, and content tapping are later layers;
the microphone path stays isolated from content audio.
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
  **v0 topology:** one `loom-serve` instance on GPU 1 hosts all Loom roles
  (chat, TTS, ASR, decision, signal) on the 48 GB W7900 (static budget in
  §3.5); a second process (`media-hub-infer`) is only added if a §3.5 trigger —
  e.g. streaming ASR — fires. Verification: `loom-serve --model=…` cards per
  role, or one instance with the role→deployment map in config; M2 wires this
  up and `doctor` reports the mapping.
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
- **ASR (utterance-level, full-context)** — the hub buffers the utterance
  (pre-roll + VAD speech boundaries); at commit it sends the complete
  utterance to the best quality model via `POST /v1/audio/transcriptions`
  (raw PCM or WAV, optional `language`/`prompt` hints). This bidirectional
  decode is the transcript of record; the hub keeps the utterance audio in the
  turn trace. There is no user-visible partial transcript and no
  dictation-stability requirement. Streaming and half-streaming are now
  first-class (ADR-0008, epic `sw-aw7`): a reference continuing-stream server
  (`loom-serve-voice`, candidate `loom.stream.v1`, aligned with Loom native
  recognition stream semantics and expected to be subsumed by upstream
  `loom-serve`) exposes typed transcript revisions, activity intervals and
  named observations (e.g. `turn_complete`/EOU, semantic-VAD horizons) to the
  hub; model packages translate their own outputs into these observations.
  While an explicitly opened, bounded tap/wake window is active, local hub
  models may consume continuing audio/control sensors; no idle/always-on
  microphone and no chat/LLM receives raw audio. **Half-streaming** modes for
  Qwen3-ASR-1.7B (cached encoder blocks + decoder KV) and Granite 470M feed
  packets during speech and finalize quickly at commit, making Qwen3-ASR a
  candidate default ASR with Granite as fast fallback while keeping the final
  full-context transcript of record at commit. Cold `/v1/audio/transcriptions`
  remains the finite fallback ([ASR options and latency](asr-options-and-latency.md)).
- **Signals / observations** — time-aligned observations on the hub media
  timeline (producer, model/version, metric, interval, value): speech
  activity, turn-yield/EOU probability, address/wake score, barge-in type,
  audio events (speech/music/etc.), optional prosody. Loom recognition
  `activity` events are one producer (compound sources can emit transcripts
  and activity together); the hub `signal` crate adds analyzer outputs; all
  are logged/replayable and consumed by the decision layer. Draft text from a
  tiny streaming recognizer is optional and only another observation.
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

A session is created when a surface activates (wake word "muppet", PTT, or
injected text turn) and ends after an idle window or explicit close.

**Activation and conversation windows.** Three activation shapes share one
controller; which is enabled is config/surface policy, tuned by feel:

- **PTT** (M3 default): press/release; release starts the commit path. Release
  is a deterministic commit trigger; an utterance can also be reviewed by
  `turn_complete` if enabled.
- **Wake word** (M4): a local hub-side analyzer hears "muppet" and opens a
  window. Wake audio is segmented externally: the wake detector (not a
  cloud/LLM) decides; a surface with its own wake word sends `wake.detected`
  instead.
- **Conversation window**: after wake/PTT the interaction mic can linger
  "hot" for a bounded window (initial default 20 s of no speech; configurable)
  so the next utterance needs no re-wake. Inside the window VAD segments each
  utterance (the same pre-roll/buffer path); "stop"/"that's all"/PTT toggle or
  the idle timeout closes it. Even while a window is open, only segmented
  utterances reach ASR — no model receives an open mic stream.

States per session:

- `idle` — no active dialogue; surfaces may be asleep (wake word/PTT armed);
  only local DSP/wake/VAD run.
- `listening` — capturing an utterance for the hub (pre-roll + utterance
  buffer); optional control-sensor draft text for end-of-turn/address
  decisions; no user-visible partial transcript.
- `deliberating` — candidate end of utterance; decision models judge
  `turn_complete`; commit, extend, or time out.
- `responding` — reply text streaming (companion/agent) and/or TTS playing;
  ASR keeps listening for barge-in. Sub-status `thinking`/`speaking` is exposed
  to surfaces for indicators.

Agent work is **not** a controller state: submissions run asynchronously in
their sessions; their events may propose an announcement (policy: `should_announce`).

**Turn record** (stored in the event log): `turn_id`; utterance audio reference
or checksum, final full-context transcript, optional control-sensor drafts;
activation source; decisions with evidence;
response text chunks; TTS phrases with per-phrase state (`queued`, `playing`,
`completed`, `cut`); timing marks; terminal state (`completed`, `interrupted`,
`failed`, `cancelled`). If barge-in cuts a phrase, the turn records the spoken
prefix (completed phrases + current phrase truncated) and the generated full
text. The conversation history keeps the actually-spoken text with a marker
("… [interrupted]") so the next LLM call knows what the user heard.

**Decision points** (templates; thresholds and timeouts in config):

| Trigger | Question | Type | Consumer / fallback |
| --- | --- | --- | --- |
| End of speech candidate (VAD silence or PTT release) | `turn_complete`: "Has the speaker finished their turn?" over the transcript tail + recent conversation + whether media is playing / assistant is busy | noul | p ≥ high → commit; low ≤ p < high → wait up to T (patient for thinking pauses, decisive after a finished question/quip); then commit or ask again on more audio/text; hard max timeout commits. Fallback: VAD silence timer. |
| Always-on speech candidate (no PTT/wake word) | `addressed_to_hub`: "Is this utterance addressed to the companion rather than background/media speech or a side comment?" | noul | Gates whether speech opens/continues a turn; fallback: require wake word or PTT. |
| Speech detected while speaking | `barge_in`: `interrupt` / `backchannel` / `noise` | choice | First duck response −6 dB quickly on any speech onset; if `interrupt`, cancel generation and listen; if `backchannel`, restore and keep speaking; `noise`, restore. Fallback: cancel on speech energy + ASR words. |
| Committed user turn | `intent_route`: `answer` / `agent` / `audio_control` / `stop` / `ignore` | choice | Route to companion LLM, agent bridge, audio plane command, or drop. Fallback: `answer`. |
| Before privileged action or agent submission | `needs_confirmation` | noul | Policy layer requires explicit confirmation; voice-only "yes" is not an authenticator (§2.6). |
| Agent session event while busy | `should_announce` | noul | Queue announcement vs stay silent; fallback: queue and announce when idle. |

Decisions are always logged with inputs, model id, version, probabilities,
thresholds and the chosen branch. The deterministic fallbacks (PTT release,
VAD silence/timeouts, wake gate, energy heuristic) are first-class and work
with no decision model loaded; learned decision models are an optional layer
that can improve them. When a decision model is unavailable, the fallback is
deterministic and visible in the trace.

**Bounded spoken replies (runaway-TTS gate).** Agent and companion output is
text; a reply like ASCII art, a code block, a table, or an essay must never be
auto-spoken in full. Three layers, all visible in traces:

1. *Prompt*: the companion/agent system prompt requires speak-friendly replies
   (short plain speech; no lists/code/ASCII art/markdown; say what can't be
   spoken; offer to summarize long results).
2. *Model-free gate before TTS* (initial defaults, config): the reply is
   checked for speakability (code fences, ASCII art / box drawing, tables,
   URLs, markdown, long digit runs) and estimated spoken length
   (~15 chars/s). A non-speakable or long reply (default > ~600 chars or
   > ~20 s estimated) is held: the hub speaks a short offer instead —
   "The muppet has responded with NNNN characters of text. Do you want to
   hear it or ask for a summary?" — and decides from the user's next turn
   (`read it` / `summarize` / ignore). Speakable text is sanitized (strip
   markdown markers, expand unpronounceable tokens or route to summary).
3. *Spoken-time cap*: a per-turn cap (initial default ~90 s of speech) pauses
   output with "shall I go on?"; TTS phrase chunks are length-capped so a
   single chunk can't run away.

The gate is a deterministic policy decision with logged reason; these
thresholds are expected to be tuned by feel.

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
- **Companion session**: the "shit-talking friend" — a Loom chat role plus
  hub-owned history and a persona prompt (config file / `AGENTS.md`-style
  prompt). The persona prompt is expected to be iterated heavily (it carries
  the bounded-reply instructions in §2.5). No cross-session long-term memory
  in v0: history lives per session; a topic's workspace directory is where
  persistent persona/context lives for external agent sessions.
- **Adapters**: v0 ships the companion session plus one external adapter:
  an **OpenCode session adapter** (D18). A voice agent submission maps to a
  named OpenCode session bound to a per-topic workspace directory whose
  `AGENTS.md` is the persona (e.g. a "movie shit-talking" workspace forked
  per movie). The adapter starts/attaches the session, forwards the task plus
  compact context, streams its events into the hub vocabulary, and handles
  cancel. The harness is the main experimental area after v0 basics; the
  `AgentSession` trait stays small so a custom harness, a tools-enabled Loom
  chat session, or ACP/A2A can replace it without touching the audio path.
  Adapters translate into the same event vocabulary (`submitted`, `progress`,
  `needs_input`, `completed`, `failed`) and never block the audio path.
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
  Log retention/rotation numbers are deliberately deferred (local single-user
  v0); raw audio retention stays off by default.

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
  `[decisions]` (thresholds/timeouts), `[activation]` (wake phrase "muppet",
  window linger, pre-roll), `[speech]` (bounded-reply thresholds),
  `[agents]` (adapters/sessions, OpenCode workspace roots), `[policy]`
  (confirmation rules, log retention deferred). Config is validated at startup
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
| Hub ↔ model server | HTTP/1.1 over Unix socket or loopback to `loom-serve` (engine A); optional dedicated audio host over Unix socket (§3.5); upstream WS realtime when landed (§3.4) | OpenAI-shaped JSON/multipart, SSE, raw PCM, `Loom-Request-Metrics`; hub-owned frames for the optional host | No auth in Loom: keep it on Unix socket/loopback/sandbox |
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

Hub plan: do not add a competing live-audio wire protocol to our fork. For
the primary voice-only use cases, utterance-level `/v1/audio/transcriptions`
already fits the ASR path, and `/v1/chat/completions` + phrase-chunked
`/v1/audio/speech` cover chat and speech; no live audio transport is required
for v0. The one thing a continuing transport would add is half-streaming
(cached encoder/KV state during speech, single final at commit); upstream's
realtime/continuing recognition work is the path to it, and it is an
optimization, not a blocker. The hub's recognizer and speech clients stay transport-agnostic: the
M2 bring-up uses existing HTTP profiles with Loom CPU fixtures, optional
control-sensor streaming (a tiny model during speech) can be added behind the
same adapter, and any optional spike against the preserved #2056 head ref is
read-only. When upstream lands live recognition or realtime sessions, one
adapter speaks it. The hub's turn controller, decision models, agent bridge,
audio plane and traces remain hub-owned whether or not Loom's realtime
endpoint is used. TTS continues with phrase-chunked `/v1/audio/speech`
requests; incremental text into speech waits for an approved upstream design.

### 3.5 Dedicated audio inference host (designed-for option; not decided)

`loom-serve` is mature for text serving, but its audio services are moving
quickly (ABI 3, takes, realtime conversation; see the
[WIP inventory](../analysis/loom-upstream-wip-inventory.md)), and nothing
guarantees its evolution targets our narrow case: stream-1, utterance-level
full-context ASR at commit, half-streaming (cached encoder/KV, single final),
time-aligned signal observations, and the Qwen3-ASR-1.7B port on a single
W7900. If loom-serve's audio path does not fit, media-hub can grow its own
dedicated audio inference process, reusing Loom (compiler, runtime kernels,
model packages) but not loom-serve's service layer.

What it would be:

- A separate process (working name `media-hub-infer`) hosting only the audio
  models — utterance ASR (Qwen3-ASR-1.7B cold, then half-stream with cached
  encoder blocks + decoder KV), streaming TTS, tiny decision/signal models —
  behind a hub-owned Unix-socket protocol. Chat stays on `loom-serve` (mature
  text serving: SSE, retained sessions, prefix reuse, tools).
- **Loom underneath, loom-serve decisions in spirit.** Model packages keep the
  model-card/program/weights shape (`model.json`, Loom programs, `loom-fetch`
  provenance). The runtime keeps loom-serve's good contracts — explicit
  ownership across admission/cancel/retirement, bounded input credit and
  output blocks, immutable request state at admission, per-request
  statistics/timings, deterministic replay fixtures — but only the subset a
  single-user, single-stream host needs: no OpenAI surface, no multipart, no
  listener grants, no dashboard.
- **Protocol shape.** Per-utterance ASR streams: open(model, language,
  prompt) → write PCM with credit → `finish` → final transcript + typed
  observations + stats; cancel discards. TTS requests return PCM blocks with
  frame positions and a terminal done/cancel; finite decision calls are
  synchronous. JSON events + binary frames like the surface protocol, not
  OpenAI HTTP; request ids tie outputs to hub turns.
- **Why it could win.** It removes upstream audio-ABI churn from our critical
  path, lets the Qwen3-ASR port own its cache/streaming state, makes
  multi-signal observations first-class alongside the transcript, and keeps
  the hub's model-facing contract stable. Pieces can still influence upstream
  later (half-stream state reuse, observation outputs), and model packages
  stay upstream-compatible.

Costs and risks:

- We would own a model runner (weights, KV/cache state, scheduling, kernel
  bring-up) for the models it hosts; Loom supplies kernels/runtime/HAL, not a
  ready-made utterance runner. That overlaps with loom-serve's moving audio
  services and is only worth it when their shape blocks us.
- Two processes share one W7900: chat decode can overlap ASR/TTS bursts.
  48 GB makes static VRAM budgets easy (ASR ~4 GB, TTS ~1 GB, signal/decision
  ~1 GB, chat the rest), but latency under concurrent chat generation needs
  measurement.
- Host language/FFI: **deferred with the decision to build it (D1)** — C++
  with Loom's C++ facades (our fork's PR #4256 direction) or Bazel-style Rust
  like the rest of the project, whichever fits best when a trigger fires; the
  Unix-socket boundary keeps that choice out of the hub.

Triggers to revisit (any one):

1. cold `/v1/audio/transcriptions` TTFS misses the §1.4 budget on the W7900
   and upstream has no continuing path with cache reuse;
2. the Qwen3-ASR half-stream/DEVL work needs model-side state loom-serve's
   audio ABI does not expose;
3. signal-based observation outputs are needed beyond recognition `activity`;
4. upstream audio ABI churn repeatedly breaks or delays our packages.

Until a trigger fires: the model plane stays adapter-based (`models` crate,
`LoomHttp` backend), loom-serve is engine A for chat/TTS/baseline ASR, and the
dedicated host is a designed-for alternative, not a v0 deliverable.

### 3.6 Agent bridge protocol boundary

Internal trait first; external protocols as adapters. The first external
adapter is an **OpenCode session** (D18): a named session bound to a per-topic
workspace directory (`AGENTS.md` = persona; fork the directory per topic, e.g.
per movie). The survey's take on the others: A2A/ACP/AG-UI for independently
operated agents or coding agents if OpenCode's own headless session/ACP surface
proves insufficient; MCP for tools only if an adapter exposes tools; Loom's
own HTTP chat with `X-Loom-Session` for the companion/tool-using chat. The
hub's event vocabulary (`submitted`, `progress`, `needs_input`, `completed`,
`failed`) is what the voice layer and trace see, regardless of adapter.

### 3.7 Versioning

`mh.rpc.v1`, `mh.surface.v1`, and an event `schema_version`
in the log header. Additive fields allowed in events; unknown event kinds
logged and ignored by old readers; breaking changes bump versions. Loom
profiles are OpenAI-shaped and validated via `/v1/models` capabilities rather
than assumed.

## 4. Models

Selection criteria: **output quality first** (within the machine's budget),
then time-to-final at concurrency 1, license compatibility, fit to Loom's
execution model and portability targets, language coverage, and active
maintenance. Candidate details, numbers, and sources are in the
[survey](model-and-prior-survey.md); half-streaming taxonomy, turn-budget
allocation, and W7900 / RX 9070 TTFS guesstimates are in
[ASR options and latency](asr-options-and-latency.md).

**v0 defaults (locked: W7900, GPU 1, English-only interaction per D20) and
quality-first targets:**

| Role | v0 bring-up | Quality target / next port | Caveats |
| --- | --- | --- | --- |
| ASR (transcript of record, utterance-level) | **Moonshine Streaming Tiny** via `/v1/audio/transcriptions` for bring-up (the only recognition package in `hrx-library` today) | **Locked v0 port target: Qwen3-ASR-1.7B family** (Apache-2.0, 52 languages, 5.76% avg English WER; ~80–115 ms median decode at one stream on A100 with stream-encoded cache, no drafts). Alternative bench candidates: Cohere Transcribe 2 / Nano (Apache-2.0, 14 languages, 4.97% / 5.77% claimed); Granite Speech 5.0 470M TurboCTC (5.60%, compact, fast companion port) | No partial transcript; streaming models only as optional control sensors (§2.4). W7900 48 GB makes the ASR choice quality-vs-TTFS only; see [ASR options and latency](asr-options-and-latency.md) |
| TTS | **Pocket TTS** — current Loom package; **bring-up only** (`/v1/audio/speech` per phrase; voice upload). **Provider selection is open (D19)**, treated like ASR: quality-first survey + port ladder | Open candidates: Qwen3-TTS (Apache-2.0, 10 languages, cloning), Kokoro, Supertonic, others; upstream ABI 3 + takes for multi-voice/persistent voices when landed | English stock voices (alba/marius/anna); 4 rows; 4,096 input tokens; speed 1; not thrilling — do not lock as the voice engine |
| Chat / companion brain | Loom chat deployment bound to the `chat` role + hub-owned history + persona prompt ("shit-talking friend", config/`AGENTS.md`-style, iterated) | Same; pick per machine budget; OpenCode session (D18) is the first external adapter | `/v1/chat/completions` SSE, full history; Qwen3.8-Flash-Next / 27B in library today; loom-fun has smaller packages. One `loom-serve` hosts all roles on the W7900 |
| Decisions | Deterministic gates/policy thresholds first (VAD, PTT, timeouts, speakability); SystemOne profile via `/v1/systemone` layered on when a decision model port lands | Laya-class decision model (421M ModernBERT, Apache-2.0) or similar; port to Loom | No learned decision package in `hrx-library` yet; fallbacks ship without any model |
| VAD / activity | Local DSP VAD (energy/heuristic) is the baseline; Loom activity model (port FireRedVAD or Silero) layered on | Recognition service activity output | No package yet; deterministic VAD gate is always on before any model |
| Wake word | **"muppet"**, hub-side, local CPU Loom analyzer (openWakeWord-style port/training); phrase feasibility checked early in M4 | Device-side wake word on discrete surfaces later (protocol already carries `wake.detected`) | Phrase is config; if "muppet" can't be made reliable/collision-free with the chosen model, record and fall back to a tested phrase |
| Turn detection | Smart Turn v3 port (audio) and/or text `turn_complete` decision; EOU tokens from ASR models when present | Same, fed as decision inputs | 8 MB int8, 23 languages, BSD-2-Clause |
| Denoise | RNNoise via `nnnoiseless` (Rust) | DeepFilterNet3 optional Loom port; A/B against ASR WER | Per-surface toggle |
| AEC | none for headset v0 | PipeWire/WebRTC AEC on speaker surfaces (before denoise) | — |

**Loom gaps to close (work items, not blockers for M0–M1)** — see the
[WIP inventory](../analysis/loom-upstream-wip-inventory.md) for what upstream
is already doing:

- G1 live audio over the network: **not required for the primary use case**
  (utterance upload at commit via `/v1/audio/transcriptions` works today).
  Optional control-sensor streaming / direct realtime mode aligns with
  upstream `/v1/realtime` / continuing recognition work; no own wire protocol.
- G2 incremental text into speech: upstream design-blocked (#2132); hub uses
  phrase-chunked HTTP TTS and revisits only if upstream approves.
- G3 utility model packages: VAD/activity, wake word, audio turn classifier
  (Smart Turn v3), denoise (later); plus EOU-aware ASR checkpoints (Parakeet
  EOU, turn-aware Qwen3-ASR LoRA).
- G4 decision model package for `/v1/systemone`.
- G5 quality ASR/TTS ports: Qwen3-ASR-1.7B family (Confucius4-R2T2), Nemotron
  3.5 ASR Streaming 0.6B, Cohere Transcribe 2 / Granite Speech 5.0, Qwen3-TTS;
  multilingual.
- G6 Portability: **v0 model ports must also compile and pass correctness on
  x86-64 CPU (`--device=task`)**, not just gfx11 — isolated arch-specific
  kernels with a portable/scalar reference path, CPU as numeric oracle (D14);
  Vulkan/SPIR-V validation later (upstream is hardening it; track #3692 and
  Vulkan branches).
- G7 any service-shape additions (e.g. audio classifier) kept minimal and
  aligned with existing recognition/decision patterns; upstream ABI 3 / takes
  are theirs, not ours.

**Porting process.** Any agent implementing a model port MUST follow the
[model-implementation guide](../guides/model-implementation-guide.md)
(asset/archive rules, numerical contract first, C++ authoring rules,
validation ladder, metrics, definition of done). This is not a suggestion:
it codifies the Qwen3-Coder-Next port lessons for the Qwen3-ASR-1.7B work.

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
| **M2 Model plane + live bridge** | Install `hrx-loom` SDK + fetch models (cache); hub `models` clients (HTTP profiles SSE/PCM/voices/transcriptions/systemone), role registry, fakes; utterance-upload recognizer + deterministic Loom fixtures; optional control-sensor streaming and optional spike against upstream #2056 head ref; `asr listen`, `tts say`, `models status` | Client conformance against Loom CPU fixtures; finite transcription + phrase TTS against fixture/Loom GPU; single `loom-serve` role→deployment map validated by `doctor`; time-to-final / first-audio / RTF timings recorded; failure-mode tests; upstream live path tracked in the WIP inventory (no fork endpoint required) | M0; parallel with M1 |
| **M3 Turn loop v0** | PTT + turn controller; pre-roll + utterance buffer; deterministic VAD/PTT commit + timeout; full-context transcription at commit; chat SSE; phrase chunker; TTS streaming; **bounded-response gate** (speakability/length check + gist-or-whole offer + spoken-time cap); barge-in generations; conversation state; trace + replay | Scripted e2e: fixture audio → hub (sim audio backend) → Loom fixture servers passes in CI; live PTT conversation ("shit-talking friend" persona) with local models; ASCII-art/code/long reply is held and offered instead of auto-spoken; barge-in cuts audio and next turn's prompt contains spoken prefix; `trace last` shows stage timings | M1, M2 |
| **M4 Decisions + always-on** | Deterministic gates stay baseline; SystemOne wrapper + template/threshold config; port a decision model package to Loom; Smart Turn v3 and/or text EOU; VAD/activity model; wake word **"muppet"** in Loom (phrase feasibility checked early); conversation window linger/timeout policy; RNNoise; `decide`, `monitor`, `signal analyze` | Wake word "muppet" starts a session and opens a conversation window (follow-up turns with no re-wake; idle timeout/"stop" closes); no model receives mic audio outside gated utterances; EOU decision logged with probabilities and beats fixed timeout on fixtures; backchannel vs interrupt fixtures; denoise toggle changes ASR input (A/B logged); decision fallbacks tested | M3 |
| **M5 Agents + content routing** | `AgentSession` trait + companion session + **OpenCode session adapter** (named per-topic workspace dirs, `AGENTS.md` persona, e.g. movie shit-talking forked per movie); submissions, status, announcements; content bus virtual sink; duck rules for content vs response/sfx; SFX assets; `agents.*` CLI | Voice "ask <agent> …" creates/resumes a named OpenCode session in a topic workspace and acknowledges; completion announcement queued/announced by policy; OpenCode output that is long/non-speakable goes through the bounded-reply offer; music through `media_hub.content` ducks −12 dB during response and restores; cancel/timeout tests | M3 |
| **M6 Surfaces + portability + quality models** | `mh.surface.v1` server + reference remote client; surface capabilities/arbitration; WebRTC spike; Vulkan/SPIR-V validation on GPU 1/target; first ASR quality port (Qwen3-ASR family / Confucius4-R2T2 or Nemotron 3.5 Streaming) on **gfx11 + x86-64 CPU (`task`)** with verify-late final comparison; TTS provider selection / port ladder candidate (D19); model ports as needed; systemd unit; archive assets per `sw-4fe` | Reference client does PTT/wake and receives streamed transcript/TTS over WS with cancellation; ASR quality port: gfx11 WER/TTFS recorded, CPU smoke passes with matching transcripts and CPU RTF recorded (or approved infeasibility); TTS provider chosen from evaluated candidates (or decision deferred with notes); Vulkan smoke of ASR/TTS packages documented; clean-machine deployment runbook | M4, M5 |

**Testing strategy**

- Pure unit tests for `protocol`, `audio`, `signal` envelopes/mixer,
  decision thresholds, history/interruption construction; simulated clock
  where time matters.
- Protocol conformance against Loom's deterministic CPU fixtures
  (`fixture/speech`, `fixture/recognition`, `fixture/decision`) so CI needs no
  GPU or weights; the same client code hits learned packages on GPU 1.
- Fake model server for timeouts, disconnects, malformed events, slow readers.
- Bounded-reply tests: ASCII art, code blocks, tables, URLs and over-long
  replies are held and offered (gist/whole) instead of auto-spoken; sanitized
  speakable text; per-turn cap pauses with "shall I go on?".
- Gate tests: no ASR/model request carries audio outside a gated utterance or
  an open conversation window; wake "muppet" opens/extends the window; idle
  timeout/"stop" closes it.
- Media-distractor fixtures (movie dialogue, game audio under the mic) for
  wake word/address/EOU robustness; patience fixtures (long thinking pauses
  mid-utterance, quiet stretches, rapid short quips); latency budget measured
  end-of-speech → final transcript → first LLM token → first audio out.
- End-to-end scripted sessions with recorded WAV fixtures and the simulated
  audio backend; golden replay of decision outcomes; trace assertions
  (stage latency marks, decision evidence present).
- Live smoke tests on the VOID headset + GPU 1 (tone, capture, PTT turn,
  barge-in) with results noted in `docs/`.
- Latency benchmark (`media-hub bench`, `models bench asr`) with p50/p95 per
  stage — especially time-to-final per ASR model on both GPUs — checked
  against §1.4 targets.

**Risks and mitigations**

| Risk | Mitigation |
| --- | --- |
| Fork drift from `ROCm/hrx-system` | Check the [WIP inventory](../analysis/loom-upstream-wip-inventory.md) before any serving change; keep the fork small; align live audio with upstream's realtime series; rebase regularly; upstream writes need permission |
| Bootstrapped, English-only v0 models | Moonshine is bring-up only; the quality-model plan (§4) has named targets; the recognizer interface supports a verified-final tier from day one; quality port scheduled for M6 (earlier spike if budget allows) |
| Decision model port slips | Deterministic VAD/timeout/LLM-free fallbacks from M3; decision templates and thresholds exist independent of the model |
| Latency on smaller machine | Streaming everywhere; model sizing by role in config; benchmark in M6; text decisions are tiny compared with chat |
| Vulkan/SPIR-V gaps | Validate early (M2/M6 spikes); RDNA3 native is the fallback target on AMD hardware |
| Barge-in mistakes (false triggers) | Two-stage duck → decision; logged evidence; tune thresholds on fixtures and real use |
| Runaway / unspeakable agent text read aloud (ASCII art, code, essays) | Three-layer bounded-reply gate (§2.5): speak-friendly prompt + model-free speakability/length check with gist-or-whole offer + per-turn spoken-time cap |
| Scope creep into a framework | One owner per concern, traits only at real seams, CLI/RPC/JSON as the interface; non-goals list enforced in review |
| Privacy / misuse of voice | Local-only defaults, explicit recording taps, voice not an authenticator, policy-gated actions, logged decisions |

## 6. Review resolutions and remaining open items

Resolved 2026-12-25 (`sw-dt8`); answers folded into the sections above, and
changed/added decisions are in [ADRs](adr/README.md).

| # | Question | Resolution |
| --- | --- | --- |
| 1 | Language and shape | **Rust** workspace, single `media-hub` binary (`serve` + RPC CLI). Python only for utility/scripting. Optional inference host's language (C++ or Bazel-style Rust) deferred to when/if it's built (D1, ADR-0001) |
| 2 | Live ASR path | Align with upstream realtime/speech WIP; hub adapter + finite HTTP fallback now; optional read-only spike at #2056; no competing fork endpoint (D4, §3.4) |
| 3 | Decision layer in v0 | **Deterministic local preprocessing gates + classic fallbacks are the baseline** (they may ship as the only implementation); model-driven decisions layer on top and may stay absent. No hot-mic streaming to models (D6, D15, ADR-0002) |
| 4 | Wake word phrase/placement | **"muppet"**, hub-side with a local CPU Loom analyzer first; externally segmented wake (detector opens a window; no model hears an open mic). PTT first in M3; **conversation windows** (lingering hot window, segmented utterances, idle/"stop" closes) are the intended experience, tuned by feel (D16, ADR-0003) |
| 5 | Agent bridge / companion harness | Companion is a **"shit-talking friend"** with a persona prompt. First external adapter = **OpenCode session** in a named per-topic workspace directory whose `AGENTS.md` is the persona (e.g. movie shit-talking forked per movie); a custom harness may replace it — this is the main area to hack after basics (D18, ADR-0004) |
| 6 | TTS voice/persona | **Provider selection open**, treated like ASR (survey + port ladder, quality first). Pocket TTS is bring-up only, not a locked engine; voice/persona later (D19, ADR-0005) |
| 7 | Ducking scope | Deferred with the v0 sideband assumption (§1.1) |
| 8 | Smaller-machine budget | Deferred; W7900 locked for v0 |
| 9 | Retention/privacy default | Defaults as drafted (transcripts/decisions in the local event log, raw audio only via explicit taps); retention/rotation numbers deferred |
| 10 | Lock-in mechanics | Done: doc accepted; ADRs written; milestones M0–M6 split into beads (epic `sw-fr2`: `sw-fr2.1` M0 → `.2` M1 /.3 M2 → `.4` M3 → `.5` M4 /.6 M5 → `.7` M6) |
| 11 | Smaller-hardware quality / languages | Deferred; **v0 interaction is English-only** (D20) |
| 12 | Media context tap | Deferred (sideband assumption; content bus seam stays) |
| 13 | TTFS budget | ≤ 250 ms p50 / ≤ 500 ms p95 on W7900 accepted as a **starting target**; revisit when `sw-gra.4` and real turns give measurements |

**Intentionally still open (non-blocking):**

- TTS provider/voice choice (D19); wake-word phrase fallback if "muppet" can't
  be made reliable with the chosen model.
- Agent harness shape beyond the OpenCode adapter (D18) — experimental.
- Turn-taking and speech-gate defaults: pre-roll (400 ms), conversation
  window linger (20 s), bounded-reply thresholds (~600 chars / ~20 s estimate,
  ~90 s per-turn cap), announcement queue policy (queue while busy, announce
  when idle, urgent only if explicitly flagged) — dealer's-choice defaults in
  config, tuned by feel.
- Log retention/rotation numbers; smaller-machine specs and v1 languages;
  media content tap.
