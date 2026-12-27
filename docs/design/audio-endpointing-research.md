# Streaming audio endpointing / Tap-to-Start research (2026-12-27)

> **Status update (2026-12-27, ADR-0008):** the research below stands as the
> model/prior/training survey. Direction has moved to the streaming audio
> back-plane: build the reference server `loom-serve-voice` + candidate
> `loom.stream.v1`, bring up Moonshine Streaming Tiny, and add half-streaming
> modes for Granite/Qwen3-ASR (`docs/design/streaming-audio.md`, epic
> `sw-aw7`). The earlier recommendation/notes about not shipping an
> independent wire profile or prototyping live in `loom-serve` are obsolete.
>
> Discussion/research note for the next audio-ergonomics step. **No code is
> implied by this document yet.** Scope: UI is just **Tap to Start** (plus
Stop/Cancel), audio streams to the hub only while that explicit window is
open, and the hub / local models own VAD, segmentation, end-of-turn (EOU) and
commit. Goal: a good conversational experience without dumping tunables or
options into the UI, while keeping the spirit of D15 (no always-on hot-mic
streaming to models; full-context final transcript of record).

Third-party benchmark claims below are as published in late 2026 and are
**not independently verified**; check model cards/licenses before adopting.

## 1. Thought experiment: Tap-to-Start with hub streaming

What happens if the UI only has Tap to Start?

1. Tap opens a bounded, explicit listening window (no idle hot mic). Browser
   streams 24 kHz mono PCM16 (later Opus) to the local hub.
2. Hub keeps the current candidate utterance buffer (+ pre-roll) and runs a
   streaming **VAD/activity** model or local DSP on incoming frames.
3. Short silence (a pause candidate, e.g. 150–300 ms) triggers an **EOU /
   turn-completion** check on the accumulated utterance audio (up to ~8 s,
   with ~400–500 ms pre-speech), optionally with the companion's last text.
4. Hub policy (threshold + minimum delay + fallback timeout + hard cap)
   decides **commit** or **keep listening**. If the user resumes, the same
   utterance continues and EOU re-runs at the next pause.
5. On commit: full-context ASR (Granite today; Qwen3-ASR later if desired) →
   chat → gate → TTS, exactly as today. The window closes on commit/cancel/
   timeout.
6. UI shows only Listening / Finishing (optional) / Thinking / Speaking;
   no VAD knobs, no partial captions, no model choices.

The important realization: **a good experience here does not require a
streaming ASR model or full streaming LLM audio.** VAD streams over frames;
EOU can be a finite call on the gated utterance buffer at each pause. Models
only see the current candidate utterance (not idle room audio), and the
full-context final stays unchanged. That is almost D15-compatible already;
see §6.

## 2. Models needed

| Layer | Needed? | Candidates | Training needed? |
| --- | --- | --- | --- |
| VAD / speech activity | **Yes** (streaming on hub frames) | Silero VAD v6.3 (MIT, tiny, mature); FireRedVAD (Apache-2.0, streaming + music/singing events) | No; pick one from a small fixture benchmark |
| End-of-turn / semantic endpointing | **Yes**, this is what makes it feel good instead of a timer | Smart Turn v3.2 (BSD-2, 8M, buffer-at-pause); p99lab turn-1-mini (Apache-2.0, 5.4M, CPU streaming); p99lab turn-1 / ISSEN-EOT (Apache-2.0, heavier, context-aware) | No for off-the-shelf weights; fine-tune only if needed |
| Streaming ASR / control sensor | **Not required for Tap-to-Start** | Parakeet Realtime EOU 120M; Kyutai STT 1B; Nemotron 3.5 Streaming 0.6B; Moonshine Streaming Tiny (already in Loom packages, but live transport gap) | No if porting open weights; porting is engineering, not training |
| Text decision model (SystemOne-style) | Not for baseline EOU | Laya (Apache-2.0 ModernBERT-large 421M) / Loom `/v1/systemone` | Optional calibration/port; not first |
| Wake/address/barge-in | **No** for Tap-to-Start half-duplex | — | Later M4 / separate |
| Final ASR / chat / TTS | Unchanged | Granite 470M, OpenCode/OpenRouter (Qwen4 later), Qwen3-TTS | — |

**Minimal good stack: one VAD + one EOU model**, both tiny and permissive.
No new ASR, no decision model, no training.

## 3. VAD / activity candidates

| Model | License | Size / streaming | Notes |
| --- | --- | --- | --- |
| **Silero VAD v6.3** (Nov 2026) | MIT | ~260–310K params, ~1.2–2 MB; 8/16 kHz; 512-sample / 32 ms chunks with explicit LSTM state; `<1 ms` per chunk CPU | Default in many stacks/Pipecat; v6.3 improved short pauses, long-audio stability, faster end-of-speech; mature, safest default. |
| **FireRedVAD** (Mar 2026) | Apache-2.0 | ~0.6M DFSMN; 10 ms frames / 25 ms windows, 16 kHz; streaming + non-streaming; ONNX int8 662 KB | Vendor reports 97.57 F1 on FLEURS-VAD-102 vs Silero 95.95 (non-streaming); supports speech/singing/music audio-event detection — attractive for movie/game sideband; younger ecosystem. Default streaming min_silence 20 frames (200 ms). |
| TEN VAD | Apache-2.0 **with additional conditions** | 277–731 KB; 16 kHz; 10/16 ms | Fast offset claims; license restricts competing deployments (Agora) — avoid for a reusable hub. |
| WebRTC VAD | BSD-style | tiny C/GMM; 10/20/30 ms | Baseline only; weaker in noise; no model file. |

**Recommendation:** benchmark Silero v6.3 and FireRedVAD on our recordings and
media-distractor fixtures and pick one; Silero is the safe default, FireRedVAD
is the interesting challenger if music/singing/TV background matters.
(Tap-to-Start is an explicit gesture, so address/wake gating is out of scope.)

## 4. End-of-turn / semantic endpointing candidates

### Permissive open models usable in our stack

| Model | License | Size / runtime | Input / invocation | Published results / caveats |
| --- | --- | --- | --- | --- |
| **Smart Turn v3.2** (Pipecat/Daily, Jan 2026) | BSD-2-Clause; weights + data + training code open | 8M params; 8 MB int8 CPU / 32 MB fp32; Whisper-Tiny encoder + linear head; ~10–60 ms CPU per call | 16 kHz mono PCM, up to 8 s padded at the **beginning**; run at VAD pause on the full turn audio; re-run if speech resumes; 23 languages | Vendor/Pipecat test set 92.6% int8 / 93.7% fp32 overall (31,527 clips); v3.1 English 94.7% int8 / 95.6% fp32; Pipecat defaults: VAD `stop_secs=0.2`, Smart Turn fallback `stop_secs=3.0`, `pre_speech_ms=500`, max 8 s. Independent eot-bench (Dec 2026): 46.8% false cutoffs @300 ms / 22.9% @600 ms, 1384/956 ms latency at 5/10% cutoff; TurnBench v2 AUC ~0.50 — benchmark semantics/domain differ; do not rely on a single number. |
| **p99lab turn-1-mini** (v2, late 2026) | Apache-2.0; own weights/code (no third-party encoders) | 5.4M params, 21 MB; CPU; streaming audio-only; up to 40 s causal prefix | Audio-only; no transcript/context; v2 adds multi-party + interruption; single-channel EOU same as v1 | eot-bench (v1.2.3 adapter): 39.6% false cutoffs @300 ms / 18.7% @600 ms; latency 1169/862 ms at 5/10% cutoff — better than Smart Turn v3.2 on that leaderboard, but newer/less deployed. Strong candidate to test head-to-head. |
| **p99lab turn-1** (full, Oct 2026) | Apache-2.0 (weights/code); third-party Qwen3-ASR encoders Apache-2.0 | 18.9M head (76 MB) + Qwen3-ASR 1.7B encoder (4.7 GB) + 0.6B encoder (1.9 GB) + 14.8M LoRA/head | Up to 8 s audio + **last assistant message**; audio-only (no transcript of user); ~20 GB CUDA recommended | eot-bench: 19.3% false cutoffs @300 / 8.7% @600, latency 912/529 ms. Strong open contextual model; heavier, but we already have a Qwen3-ASR-1.7B port to build on. |
| **ISSEN-EOT v1.1 / v1.2** (Dec 2026) | Apache-2.0 | v1.1: Qwen3-ASR-1.7B (4.14 GB BF16); v1.2: Voxtral-Mini-4B-Realtime (9.38 GB VRAM); streaming | v1.2: 15 languages, optional conversation text, 50 Hz stereo full-duplex + interruption; sub-100 ms GPU latency claimed | Claims top TurnBench v2 single-model dev (EOT ~90.5% / INT ~89.9% AUC), Krisp v1 98.05%; very new; eot-bench placement still settling; bigger port. |
| Easy Turn | Apache-2.0 | ~850M, ~263 ms | Audio end-of-turn | Mentioned in Next-Turn paper; weaker latency/size fit. |
| UltraVAD | License unclear/custom (model card did not state) | Llama-8B + Whisper-large-v3-turbo audio tower; GPU | Audio + dialogue text | eot-bench 39.7%/20.8%, 1321/891 ms; avoid until license is clear. |
| **LiveKit Turn Detector v1.1 / mini** | Full: LiveKit Inference cloud only. Mini: open weights under **LiveKit Model License**, restricted to use inside LiveKit Agents | mini ~310–340 MB RSS CPU; 14 languages | Audio-only mini; full also reads agent's last message; VAD + endpointing policy | eot-bench leader: full 13.4% false cutoffs @300 ms / 7.5% @600 ms, 810/414 ms latency @5/10%; mini 25.6%/12.9%, 1124/738 ms. Great prior, **not usable directly in our hub** due to license/cloud restriction. |

### Priors from these designs

- **Pipecat default shape (buffered audio EOU):** Silero VAD at short silence
  (0.2 s) → Smart Turn on the whole turn buffer (≤8 s, 500 ms pre-speech) →
  complete commits now; incomplete keeps listening; 3 s silence fallback; if
  caller resumes, re-run on the longer buffer. This maps directly to a hub
  segmenter using finite EOU calls; no token/partial transcripts and no live
  model streaming needed.
- **LiveKit / p99lab turn-1 / ISSEN-EOT:** conversation context matters for
  short replies ("Seven" after "How many guests?" vs "What's your phone
  number?"). Adding the **last companion message** (text, already in the hub)
  to the EOU input improves this without exposing user partial transcripts.
  LiveKit's endpointing policy also uses explicit min/max delays with a
  probability threshold; benchmark on **policy curves**, not raw accuracy.
- **Kyutai Unmute:** streaming STT + semantic-VAD heads (0.5/1/2/3 s
  horizons, 0.5 s delay) + a "flush trick" at EOS to warp generation; powerful
  but couples STT and turn-taking and needs a continuing-audio transport.
- **NVIDIA NeMo Voice Agent:** Parakeet Realtime EOU emits an explicit
  `<EOU>` token at 80–160 ms; the model itself signals end-of-utterance, no
  separate VAD timer needed (English, 120M, lowercase/no punctuation).
- **Deepgram Flux / OpenAI semantic VAD:** product event vocabulary is useful:
  eager candidate end, turn resumed, final end; threshold + timeout policy
  knobs. Not local/self-hosted.

## 5. Streaming ASR / control sensor candidates (optional later)

Only needed if we want live draft text for a text decision model, or an
integrated streaming-ASR+EOU signal instead of buffered EOU.

| Model | License | Size / streaming | Notes |
| --- | --- | --- | --- |
| **Parakeet Realtime EOU 120M** | NVIDIA Open Model License | 120M; cache-aware FastConformer-RNNT; 80–160 ms | English; emits `<EOU>`/`<EOB>`; no punctuation/caps; EOU latency p50 160 / p90 280 / p95 320 ms on TTS data + 3 s silence; ONNX 160 ms step exists; strong control sensor, port required. |
| **Kyutai STT 1B** (`stt-1b-en_fr`) | CC-BY-4.0 weights; code MIT/Apache | ~1B; 0.5 s delay; EN/FR; streaming | Built-in semantic VAD heads (0.5/1/2/3 s horizons; 2 s head primary); semantic VAD implemented in Rust server; heavier port; 1B competes with other GPU work. |
| **Nemotron 3.5 ASR Streaming 0.6B** | OpenMDW-1.1 | 600M; 40 locales; 80 ms–1.12 s chunks; native streaming | Punctuation/capitalization; no explicit EOU token (EOU via decode silence/VAD/settings); good streaming draft/transcript sensor; port required. |
| **Moonshine Streaming Tiny** | MIT | ~27–60M; English; native incremental encoder/decoder | Already in `hrx-library` (Loom package; 40.96 s / 4 histories per request); **no EOU head**; HTTP `/v1/audio/transcriptions` collects full upload before feeding incremental service; live continuing transport is a separate hosting concern (upstream realtime WIP #2056 not landed). Bring-up/control-sensor candidate, not a turn-taker by itself. |
| **Voxtral Mini 4B Realtime 2602** | Apache-2.0 | 4B; 13 langs; 80 ms–2.4 s delay | Heavy (~8 GB BF16); ISSEN-EOT v1.2 builds on this; not first choice. |
| Qwen3-ASR streaming / Confucius4-R2T2 / DEVL | Apache-2.0 | 1.7B/0.6B; draft/final | Research/toolkit caveats; DEVL needs KV checkpoint/rollback engine work; not first for endpointing. |
| Streaming text EOU (Laya / SystemOne-style) | Laya Apache-2.0 (ModernBERT-large 421M) | 30–40 ms class latency | Needs draft transcript from streaming ASR; Loom has `/v1/systemone` adapter/fixture, no model package ported; useful later for `turn_complete` with context, `address`, routing, barge-in. |

## 6. D15: don't abandon it; narrow it explicitly

D15 says: no hot-mic streaming to models; mic audio reaches an ASR/decision/
chat model only as a gated, segmented utterance (or an explicitly opened
conversation window's segmented utterances); always-on path is local DSP +
wake/VAD only; transcript of record is full-context at commit.

With the Tap-to-Start thought experiment, we can preserve the intent without
abandoning it:

- **No idle/always-on microphone.** Tap explicitly opens a bounded listening
  window; auto-close on commit/cancel/timeout. No remote/cloud model sees
  microphone audio.
- **Hub receives the stream only inside that window.** Local VAD/activity
  runs on frames; audio-native EOU models receive only the current candidate
  utterance buffer (bounded to ~8 s + pre-roll) and optionally the last
  companion text — not idle room audio or continuous raw mic to chat/LLM.
- **Final transcript of record remains full-context ASR at commit**, unchanged
  Granite (Qwen3-ASR optional). No user-visible streaming captions.
- **Chat/LLM never receives raw audio**; only transcript + attachment
  references after commit.

Proposed narrow D15 amendment (for decision, not yet written into the ADR):
> No idle or always-on hot-mic streaming to models. An explicitly tap-opened,
> bounded listening window may stream microphone audio to the local hub;
> local activity/VAD and audio-native end-of-turn control sensors may evaluate
> the current candidate utterance (bounded audio, optionally with recent
> assistant text). ASR final/chat/decision models receive only committed/gated
> utterances (or explicitly opened window segments); the transcript of record
> stays full-context decode at commit. The window auto-closes and no
> remote/cloud model receives microphone audio.

If we add a continuous streaming ASR/LLM control sensor inside that window,
that is a further D15 widening and higher privacy review; not needed for the
first Tap-to-Start experience.

## 7. Training territory?

- **VAD (Silero/FireRed): off-the-shelf.** Integration/porting + threshold
  tuning only; no training.
- **EOU (Smart Turn v3.2 / p99lab turn-1-mini/turn-1 / ISSEN-EOT): off-the-shelf
  first.** All publish open weights; no training needed to start. Expect
  threshold/action-delay/timeout tuning on our own recordings; policy is part
  of the design (eot-bench sweeps threshold + action_delay + timeout).
- **Where domain adaptation becomes training:** off-the-shelf EOU models are
  trained mostly on task-oriented/cloud voice-agent data. Our domain (one
  user, dry companion quips, sideband game/movie audio, short replies, phone
  mic) is different. otoTurn (oto, Aug 2026) fine-tuned Smart Turn 3.2 on
  104 h of spontaneous full-duplex conversation and reports AUC 0.724 → 0.888
  and false cutoffs @300 ms 63% → 33% on spontaneous conversation. That is a
  real domain-fine-tune gain. Datasets: `livekit/eot-bench-data`
  (Apache-2.0, human-agent, 14 languages, task-oriented), Pipecat Smart Turn
  data (CC-BY-4.0), TurnBench/otoSpeech 104 h (gated) — none are our exact
  domain; a small private fixture set of our own recordings would be needed
  for unbiased evaluation/calibration. Full fine-tuning is a later step, likely
  LoRA/small head on a tiny model (e.g. Smart Turn/turn-1-mini), not training
  from scratch.
- **Streaming ASR+EOU (Parakeet/Kyutai/Nemotron): porting territory**, not
  training, if we need it. Fine-tune only if control-sensor quality proves
  insufficient.
- **Text decision models (SystemOne/Laya):** pretrained decision heads exist,
  but question formatting/calibration for `turn_complete` and our context may
  need evaluation/light calibration; not first.

## 8. Benchmarks that matter (and traps)

- **eot-bench** (`livekit/eot-bench`, Apache-2.0 harness + data): real
  human-to-agent turns in 14 languages, every ≥100 ms silence labeled `eot` or
  `hold`; evaluates **policy curves** (threshold, action_delay, timeout) at
  explicit latency/false-cutoff budgets. Most useful public prior for
  endpointing evaluation, but task-oriented human-agent domain ≠ our
  companion/game sideband.
- **TurnBench v2** (Sesame): 154 dual-channel dyadic conversations (~30 h,
  dev/test gated; `otoSpeech` 104 h train); v1 event scorer was gameable by
  VAD-only rules; v2 uses hidden decision points at +200 ms; different task
  (dyadic turn-taking, includes interruption) — not the same as single-mic
  Tap-to-Start EOU. Do not read a single benchmark score as universal.
- **Smart Turn / Pipecat benchmark**: 31,527 clips, 23 languages; high
  accuracy on their distribution; imported `livekit/eot-bench` numbers are
  notably lower for Smart Turn v3.2 — domain/policy/invocation timing matter.
- **Krisp turn-taking test v1**, **Multilingual Turn-Taking Bench** (ISSEN),
  **oto/duplexturn** leaderboards: additional published comparisons; all
  vendor/community-run, check methodology/licenses.
- **Evaluate before porting:** build a small offline harness on scratch with
  recorded companion turns (including deliberate mid-sentence pauses, short
  replies, quiet/noisy, movie/game/TV distractors), run the same policy sweep
  as eot-bench, compare (a) VAD + silence timer, (b) VAD + Smart Turn v3.2,
  (c) VAD + p99lab turn-1-mini, (d) context-aware model if needed. Collect
  false-cutoff vs latency curves, fallback rate, and end-to-end end-of-speech
  → first audio.

## 9. Loom integration reality (important engineering gap)

The hub stays thin (`media-hub` calls Loom HTTP profiles; it does not load
models itself), but current Loom serving profiles have a gap for this step:

- **activity deployments**: native-stream only; **no HTTP inference endpoint**
  (`/v1/models` advertises kind activity, omits endpoint); activity events
  are available only through native stream handles, not the finite HTTP
  transcription endpoint.
- **recognition deployments**: `/v1/audio/transcriptions` accepts finite
  uploads and returns only a finalized **transcript** document; it does not
  expose activity events or arbitrary classifier scores.
- **decision deployments** (`/v1/systemone`): finite **text/object/array**
  decisions only; no audio input.
- **Loom SDK realtime/continuing transport**: upstream WIP #2056 not landed;
  no independent fork endpoint (D4).

Consequences/options to settle before porting EOU to Loom:

1. Add a tiny upstream Loom finite **audio score/activity/EOU** profile or
   allow activity evaluation via an HTTP/native adapter (cleanest long-term;
   needs lead decision / upstream coordination).
2. Encode Smart Turn/turn-1 as a recognition package whose finite response
   text carries the label/score (works with current HTTP profile, but abuses
   transcript semantics; useful for a spike only).
3. Hub-local tiny signal analyzer (Rust/C/ONNX) outside Loom model serving
   (keeps hub self-contained but diverges from "all models in Loom" and
   model-port rules; needs explicit decision).
4. Use a recognition-package streaming model with an explicit EOU token, e.g.
   Parakeet Realtime EOU 120M, through native continuing input or finite
   recognition (with silence padding and `<EOU>` parsing) — more port work,
   but uses existing recognition contract.

VAD itself may be acceptable as a local DSP / `signal` analyzer in the hub
(deterministic preprocessing is allowed/required by D6) or as a Loom activity
model if the native stream path is wired. Smart Turn/EOU needs a resolved
inference endpoint before implementation. (The Loom integration gap is now
being tackled through the `loom-serve-voice` streaming back-plane; see
`docs/design/streaming-audio.md`.)

## 10. Suggested next experiment / recommendation

1. **Agree the narrow D15 clarification** above: tap-opened bounded window,
   local hub VAD stream, EOU on gated utterance buffers + optional last
   companion text, full-context final at commit, auto-close, no idle/cloud
   streaming. UI stays Tap to Start / Stop/Cancel (no beta modes).
2. **Spike offline measurement before porting models**: record/collect a small
   fixture set (our turns with pauses/short replies + media noise); run
   Silero v6.3 vs FireRedVAD and Smart Turn v3.2 vs p99lab turn-1-mini (and
   p99lab turn-1 if feasible) through, ideally, the eot-bench policy sweep.
   Pick one VAD + one EOU based on our data, not vendor leaderboards alone.
3. **Resolve Loom inference path** for the chosen EOU (upstream finite audio
   score/activity profile vs hub-local signal analyzer vs recognition-token
   spike) and port VAD/EOU packages under the model implementation guide.
4. **Implement hub segmenter/turn controller**: pre-roll ring, VAD state,
   candidate pauses, EOU calls, threshold/action_delay/timeout policy,
   fallback and hard cap, Tap Done/Cancel, trace/metrics; final ASR (Granite)
   unchanged; no partial captions. Tune with real use; add a context-aware
   EOU (p99lab turn-1/ISSEN) only if short replies/domain pauses justify it.
5. Only if needed later: streaming ASR/EOU control sensor (Parakeet 120M /
   Kyutai 1B / Nemotron 0.6B) and/or text decision model (Laya/SystemOne),
   plus wake/address/barge-in models; those are separate ports and a further
   D15 conversation.

## 11. Sources (accessed 2026-12-27)

- Silero VAD (v6.3 release, MIT): https://github.com/snakers4/silero-vad ,
  https://github.com/snakers4/silero-vad/wiki/Version-history-and-Available-Models
- FireRedVAD (Apache-2.0): https://github.com/FireRedTeam/FireRedVAD ,
  https://huggingface.co/FireRedTeam/FireRedVAD ,
  https://k2-fsa.github.io/sherpa/onnx/vad/firered-vad.html
- TEN VAD (Apache-2.0 + conditions): https://github.com/ten-framework/ten-vad
- Smart Turn v3/v3.2 (BSD-2): https://github.com/pipecat-ai/smart-turn ,
  https://huggingface.co/pipecat-ai/smart-turn-v3 ,
  https://docs.pipecat.ai/api-reference/server/utilities/turn-detection/smart-turn-overview ,
  https://docs.pipecat.ai/pipecat/learn/speech-input ,
  https://github.com/pipecat-ai/pipecat/blob/main/src/pipecat/audio/turn/smart_turn/base_smart_turn.py
- p99lab turn-1 / turn-1-mini (Apache-2.0): https://huggingface.co/p99lab/turn-1 ,
  https://huggingface.co/p99lab/turn-1-mini , https://www.p99lab.com/docs/turn-1 ,
  https://github.com/P99Lab/turn-1-mini
- ISSEN-EOT (Apache-2.0): https://huggingface.co/isseninc/issen-eot ,
  https://www.issen.com/isseneot/
- LiveKit Turn Detector v1.1 / eot-bench:
  https://docs.livekit.io/agents/logic/turns/turn-detector/ ,
  https://livekit.com/blog/turn-detector-v1-1 ,
  https://livekit.com/benchmarks/eot-bench , https://github.com/livekit/eot-bench
- UltraVAD: https://huggingface.co/fixie-ai/ultraVAD ,
  https://www.ultravox.ai/blog/ultravad-is-now-open-source-introducing-the-first-context-aware-audio-native-endpointing-model
- Kyutai STT / delayed streams modeling (CC-BY-4.0 weights):
  https://github.com/kyutai-labs/delayed-streams-modeling ,
  https://kyutai.org/stt/ , https://huggingface.co/kyutai/stt-1b-en_fr
- NVIDIA Parakeet Realtime EOU 120M (NVIDIA Open Model License):
  https://huggingface.co/nvidia/parakeet_realtime_eou_120m-v1 ,
  https://huggingface.co/imbcmdth/parakeet-realtime-eou-120m-onnx ,
  https://docs.nvidia.com/nemo/labs-voice-agent/about/core-concepts/speech-pipeline/speech-recognition
- NVIDIA Nemotron 3.5 ASR Streaming 0.6B (OpenMDW-1.1):
  https://huggingface.co/nvidia/nemotron-3.5-asr-streaming-0.6b
- Moonshine Streaming Tiny (MIT; in hrx-library):
  https://huggingface.co/moonshine-ai/moonshine-streaming-tiny ,
  `sources/hrx-library/model/moonshine-ai/moonshine-streaming-tiny/OVERVIEW.md`
- TurnBench v2 / otoTurn / Next-Turn / otoSpeech:
  https://github.com/SesameAILabs/turnbench ,
  https://turnbench.sesame.com/ ,
  https://www.oto.earth/research/ototurn-end-of-turn.html ,
  https://www.isca-archive.org/interspeech_2026/tsoi26_interspeech.pdf
- Loom serving profiles: `sources/hrx-system/loom/docs/src/serving/model-documents.md`
  (`Recognition and activity definitions`), `http-profiles.md` (`Finite
  decisions`, `/v1/audio/transcriptions`), `service/recognition/README.md`.
- Existing media-hub research: `docs/design/model-and-prior-survey.md`,
  `docs/design/asr-options-and-latency.md`.
