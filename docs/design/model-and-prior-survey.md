# Models and prior art survey (research notes)

Working notes for `sw-dt8`, current as of 2026-12-24. Third-party benchmark
claims below were not independently verified; check upstream model cards
before committing a port or license. Loom-package facts are cited in
[the serving analysis](../analysis/loom-audio-serving-surface.md).

## 1. Prior art: how voice agents are built

| Prior | Shape | What to take | What not to take |
| --- | --- | --- | --- |
| Home Assistant Assist + Wyoming | Satellites stream audio over a small JSON + chunked-binary TCP protocol; pipeline is wake word → STT → intent → TTS; wake word can run on the satellite or server | Surface capability split (device-side vs hub-side wake word / pre-conditioning); a framing as simple as "JSON events + binary chunks" | Fixed request/response pipeline with no session-level streaming or duplex; no auth; per-service ports/processes are a mashup of pieces |
| Pipecat | Python frame-processor pipeline, transport-agnostic; Smart Turn v3 is its default turn stop | Explicit pipeline stages that can be tapped and replaced; local open turn model | Framework dependency graph; carrier/transport abstraction without owning our own media plane |
| LiveKit Agents | Agent joins a WebRTC room; `AgentSession` offers pluggable STT/LLM/TTS, audio turn detector | WebRTC is the right remote-surface transport (NAT, jitter, AEC, data channel) | Running a media server/SFU for a single-user personal hub in v0 |
| OpenAI Realtime / Gemini Live | Stateful realtime session over WebRTC or WebSocket; event stream with `response.cancel`, audio deltas, tool calls; server-side semantic VAD | Event vocabulary and cancellation semantics (turn/response IDs, audio delta positions); thinking of a session as an event stream | Speech-to-speech black box with no transcript/decision visibility; vendor-locked protocol |
| Kyutai Unmute | Thin orchestration over streaming STT + text LLM + streaming TTS; always-on uplink; swaps the output queue and invalidates in-flight generation on interruption; uses STT pause-prediction heads | Generation-token/barge-in pattern ("old producer can only write to the old queue"); keep ASR running while speaking | Model-specific coupling; everything stays inside one library |
| Moshi / PersonaPlex / full-duplex S2S | One model listens and speaks simultaneously; interruptions native | Long-term research alternative if cascaded latency/turn-taking proves limiting | Not v0: needs text/tool/agent integration and explainable decisions; bigger VRAM budget |
| Alexa / AVS-style assistants | Wake word, streaming event protocol, thinking earcon, expectation of cloud | UX cues: wake ack, listening/thinking indicators, stop command | Cloud dependency, opaque routing |

Sources: <https://botcadence.com/blogs/open-source-ai-voice-agents>,
<https://www.home-assistant.io/integrations/wyoming>,
<https://www.bigiron.cc/guides/home-assistant-local-voice-wyoming-whisper-piper-openwakeword-walkthrough>,
<https://awesome-voice-ai.com/learn/turn-detection>,
<https://promtable.com/compare/openai-realtime-vs-gemini-live>,
<https://changegamer.ai/articles/voice-agent-transport-webrtc-vs-websocket-vs-sip>,
<https://github.com/wananing/voice-agent-handbook/blob/master/04-projects/full-duplex/unmute.md>,
<https://kyutai.org/2024/09/18/moshi-release.html>,
<https://arxiv.org/html/2602.06053v1>,
<https://vdf.ai/blog/open-source-speech-to-speech-models>.

## 2. Turn-taking, VAD, wake word, filtering

**Turn-taking (semantic endpointing).**

- **Pipecat Smart Turn v3** — open (BSD-2-Clause) native-audio model: Whisper-tiny
  encoder + classifier, ~8 MB int8, 23 languages, evaluates up to 8 s of
  16 kHz audio, reported tens of ms on CPU. Ran once per VAD stop.
- **LiveKit TurnDetector v1 / v1-mini** — audio-based turn detector; full model
  multilingual incl. audio + semantic branches, mini runs locally on CPU.
- **TEN Turn Detection** — transcript-based classifier on a Qwen2.5-7B backbone
  (`finished`/`unfinished`/`wait`); heavier, inherits ASR finalization latency.
- **STT-attached pause prediction** — Kyutai STT extra heads; Deepgram Flux
  `EagerEndOfTurn` / `TurnResumed` / `EndOfTurn` events (hosted).
- **Text-based EOU via decision models** — ask a SystemOne-style model
  `turn_complete` (noul) over the partial transcript; cheap and inspectable.

Sources: <https://awesome-voice-ai.com/learn/turn-detection>,
<https://agnost.ai/blog/voice-agent-latency>,
<https://www.evalgent.com/blog/end-of-turn-detection-flux-silero-turn-detector>.

**VAD.** Silero VAD v6 (MIT, 8/16 kHz, the default in many stacks), TEN VAD
(fast end-of-speech, licence adds conditions), FireRedVAD (March 2026; streaming
VAD + audio event detection for speech/singing/music across 100+ languages;
authors report 97.57 F1 on FLEURS-VAD-102 vs Silero 95.95), WebRTC VAD
(baseline). Sources: <https://huggingface.co/FireRedTeam/FireRedVAD/blob/main/README.md>,
<https://www.dograh.com/hub/blogs/open-source-vad-models>.

**Wake word.** openWakeWord (Apache-2.0, ONNX, synthetic speech + noise
training, pretrained models), microWakeWord (Apache-2.0, streaming tiny models,
TFLite-Micro on ESP32; behind ESPHome voice hardware), Porcupine (proprietary).
Custom phrases are trained from TTS-generated positives plus hard negatives.
Sources: <https://github.com/kahrendt/microWakeWord>,
<https://www.bigiron.cc/guides/microwakeword-vs-openwakeword-custom-wake-word-tuning>.

**Denoise / AEC.** RNNoise (BSD-3-Clause, ~85 KB hybrid DSP+GRU, 10 ms frames
at 48 kHz; pure-Rust `nnnoiseless` exists), DeepFilterNet3 (MIT/Apache,
~2.3M params, 48 kHz full-band, ~20–40 ms added latency, LADSPA/filter-chain),
WebRTC AEC3 / PipeWire `module-echo-cancel` (echo cancellation needs the
playback reference; order AEC before denoise; headphones remove the need).
Sources: <https://www.forasoft.com/learn/ai-for-video-engineering/articles-ai/real-time-noise-suppression-krisp-rnnoise-deepfilternet>,
<https://opensourcenoisesuppression.com/pipewire-echo-cancel>,
<https://opensourcenoisesuppression.com/deepfilternet>.

**Linux audio plumbing.** PipeWire `module-filter-chain` builds an arbitrary
processing graph (LADSPA/LV2/ffmpeg/builtin) as virtual sink/source or between
nodes; `module-echo-cancel` correlates far-end and near-end streams; client
nodes export processing nodes directly; WirePlumber smart filters can place
filters transparently on a device. Sources:
<https://docs.pipewire.org/page_module_filter_chain.html>,
<https://pipewire.pages.freedesktop.org/wireplumber/policies/smart_filters.html>.

## 3. Local decision models (SystemOne-style)

In September 2026 TypeSafe launched Jev / System One: a model that answers
typed questions over a `state` (choice with probabilities, score on ordered
levels, noul = P(true)), latency ~tens of ms to a few hundred ms, no generated
text. The wire format is `POST /v1/systemone`; Loom already implements the
adapter and a deterministic fixture, with source-owned heads/tokenization and
probability validation (`loom/src/loom/serve/service/finite/decision/README.md`).

Open-weights candidates reported in late 2026:

- **Laya** (Convai Innovations; Apache-2.0; ModernBERT-large encoder 421M +
  decision head; one pass per option; reported ~33–39 ms on a T4; multilingual;
  512-token context).
- **Von** (ModernBERT-large 395M, Apache-2.0; author stopped maintenance in
  Oct 2026 and points to Liquid AI `d1-omni-600M`).
- **Decider** (Qwen3.5-2B fine-tune), **Clef** (fine-tuned Qwen joint decision
  head 9B/27B), **Mapika** (2B/4B/35B-MoE), and others tracked by community
  leaderboards.

None of these is a Loom model package yet; a port is a work item. The hub's
"decision" layer should speak the SystemOne contract (state + questions →
probabilities) so the backing model is swappable, with a small-chat-model
fallback only if a port slips.

Sources: <https://hackernoon.com/20-best-open-source-ai-decision-models-you-can-run-locally-in-2026>,
<https://systemonemodels.org/guides/jev-alternatives>,
<https://github.com/rajasekharponakala/awesome-system1-decision-models>.

## 4. Streaming ASR candidates

| Model | Size | Languages | Streaming | License (per publisher) | Fit / status |
| --- | --- | --- | --- | --- | --- |
| **Moonshine Streaming Tiny** | ~27–60M | English | Native incremental encoder | MIT (weights + tokenizer) | **In Loom now** (`hrx-library`); English-only; 40.96 s / 4 streams per request limits |
| **NVIDIA Nemotron 3.5 ASR Streaming 0.6B** | 0.6B | 40 locales | Cache-aware FastConformer-RNNT; chunks 80 ms–1.12 s | OpenMDW-1.1 | Leading multilingual streaming candidate for a Loom port (~1.28 GB bf16) |
| Voxtral Mini 4B Realtime 2602 | 4B | 13 | WS streaming, 80 ms–2.4 s delay | Apache-2.0 | Accurate but heavy (~16 GB VRAM cited) |
| Qwen3-ASR 0.6B / 1.7B | 0.6B/1.7B | 52 | "Partial"/vLLM streaming that re-feeds accumulated audio | Apache-2.0 | Good multilingual accuracy; streaming is runtime-level, not cache-based |
| Kyutai STT 1B | 1B | EN/FR | ~0.5 s delay; pause prediction heads | CC-BY-4.0 | Interesting if pause-prediction heads are exposed |
| NVIDIA Parakeet TDT 0.6B v3 | 0.6B | 25 European | Chunked (NeMo) | CC-BY-4.0 | Batch-oriented; good accuracy baseline |
| Parakeet Realtime EOU 120M | 120M | English | 80–160 ms; emits end-of-utterance token | NVIDIA license | English-only; small |
| Whisper large-v3 / turbo | 1.5B / ~0.8B | 100+ | No (chunked batch) | MIT | Keep as finite-recordings baseline, not live path |

Sources: <https://www.assemblyai.com/blog/top-open-source-stt-options-for-voice-applications>,
<https://speechmodelmatch.com/guides/best-local-stt-for-streaming>,
<https://thundercompute.com/blog/best-open-source-speech-to-text-models>,
<https://www.dograh.com/hub/blogs/open-source-stt-models>,
<https://voice-ai-newsletter.krisp.ai/p/open-weight-voice-models-tracker>.

## 5. Streaming TTS candidates

| Model | Size | Languages | Streaming | License (per publishers) | Fit / status |
| --- | --- | --- | --- | --- | --- |
| **Pocket TTS** (Kyutai) | 100M | English (Loom package) | 24 kHz mono, 80 ms blocks, learned voice encoder, voice upload | Weights CC-BY-4.0; voices CC-BY/CC0 (Jean CC-BY-NC) | **In Loom now**; default v0 voice engine |
| Qwen3-TTS | 0.6B / 1.7B | 10 | Down to ~97 ms TTFA (publisher claim); 3 s cloning | Apache-2.0 | Strong next port for languages/cloning |
| Kokoro-82M | 82M | 1–8 (sources differ) | Fast CPU; fixed voices, no cloning | Apache-2.0 | Lightweight fixed-voice fallback; verify language list |
| Supertonic 2/3 | small | multilingual (31 for v3) | Streaming out; fast full passage | see card | Multilingual lightweight candidate |
| Chatterbox / Turbo | 0.35–0.5B | 23ish | Turbo reported sub-200 ms; expressive, cloning | MIT (watermarked) | One source reports retired Aug 2026 — verify before adopting |
| CosyVoice 3 | 0.5B | Chinese + cross-lingual | ~150 ms (publisher claim) | Apache-2.0 with academic-use disclaimer | If CJK needed |
| Orpheus / Dia 2 / Fish Audio S2 Pro | 1.6–4.4B | various | ~100–200 ms claims | Apache/MIT-ish | Higher-resource alternatives |

Sources: <https://picovoice.ai/blog/on-device-tts>,
<https://texttolab.com/blog/open-source-text-to-speech>,
<https://www.cekura.ai/blogs/open-source-tts>,
<https://andrewdotooo.substack.com/p/pocket-tts-review-kyutais-100m-cpu>.

## 6. Agent interop protocols

- **MCP** — agent ↔ tools/data. Text-first, stateless tool calls with
  SSE/streamable HTTP; not a media transport.
- **A2A** — agent ↔ agent across boundaries; Agent Card discovery, long-running
  task lifecycle, SSE task updates. The 2026 default for cross-vendor agent
  delegation.
- **ACP** — the name is overloaded: IBM's Agent Communication Protocol (now
  folded into A2A), Zed's Agent Client Protocol for editors↔coding agents, and
  AGNTCY's identity/messaging stack. Say which one is meant.
- **AG-UI / A2UI** — agent runtime → frontend event streams and declarative UI.

For media-hub: the control plane is our own JSON-RPC; the agent bridge starts
as an internal trait with one or two concrete adapters, and any external
protocol (A2A, ACP, Loom HTTP chat) is an adapter detail. MCP is not used for
audio or realtime control; a thin MCP shim over the CLI/RPC is possible later
if an agent host demands it.

Sources: <https://agentscamp.com/guides/mcp/agent-protocol-stack-mcp-acp-a2a-ag-ui-a2ui>,
<https://appscale.blog/en/blog/mcp-vs-a2a-vs-acp-agent-interop-standards-2026>.

## 7. Security priors

Voice is an unauthenticated audio channel: anyone audible is "input". Treat
audio/transcripts as untrusted data, never as authority: privileged actions
must be gated by hub policy/authorization outside the model, confirmations for
risky actions should require an explicit trusted action, voice biometrics are
not a credential, and background speech/recorded audio can inject instructions.
Also: retentive recording needs an explicit policy; mute state should be
visible; every decision should be logged for audit.

Sources: <https://appscale.blog/en/blog/voice-agent-security-audio-prompt-injection-voice-biometric-auth-2026>,
<https://qualiabits.com/blog/ai-voice-agent-security-caller-authentication>.

## 8. Loom ecosystem

- `loom-fun` on Hugging Face publishes many third-party Loom model packages
  built with the `loom-skills` workflow (text models, embedding, etc.) — useful
  as examples of how to package and port models outside `hrx-library`.
  <https://huggingface.co/loom-fun>, <https://github.com/loom-fun/loom-skills>
