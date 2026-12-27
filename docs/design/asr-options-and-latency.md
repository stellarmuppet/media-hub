# ASR options for stream-1 full-utterance turns

> **Status update 2026-12-27 (ADR-0008):** half-streaming is now an active requirement for Granite 470M and Qwen3-ASR-1.7B (`sw-aw7.5`/`.6`), delivered over the `loom-serve-voice` continuing-stream reference server (`loom.stream.v1`); Qwen3-ASR may become the default ASR with Granite fast fallback, optimizing time-to-first-token/audio. See `streaming-audio.md`.


Working note for `sw-dt8` (2026-12-24). Scope: the media-hub primary case —
one user, one utterance at a time, voice-only sideband conversation next to
game or movie audio, full-context transcript at utterance end, then an LLM
turn. Estimates are **guesstimates** derived from published numbers and rough
hardware scaling; the point is to pick candidates for the M2 benchmark, not to
declare results.

## 1. The metric

**Time-to-final (TTFS):** time from the last audio sample of the utterance
(PTT release or semantic-EOU commit point) to the complete final transcript
text being available to the router/LLM. This is the number to optimize and
record per turn (p50/p95, by utterance length).

It excludes, but sits inside, the full turn budget from end of speech to first
assistant audio:

| Stage | Working budget (local W7900) | Notes |
| --- | --- | --- |
| EOU commit (end of speech → commit) | 0 ms on PTT; 100–300 ms with semantic auto-EOU | Decision-model latency included; the main reason not to use silence timers |
| **ASR final (TTFS)** | **target ≤ 250 ms p50 / ≤ 500 ms p95** | The number this note estimates; some budget must go to recognition, the rest to LLM/TTS |
| Route/decision | 20–60 ms | SystemOne-style model; can overlap with LLM prefill for the common `answer` path |
| LLM first token | 150–500 ms typical; 0.5–1.5 s for larger local models | Model-, context-, and prompt-size dependent |
| First speakable phrase + TTS first audio | 100–350 ms | Phrase chunker emits early; Pocket TTS 80 ms blocks; measure on GPU |
| **End of speech → first audio** | **~0.5–1.0 s p50, 0.8–1.5 s p95 guesstimate** | Sum of the above; measure with `media-hub bench` |

If a model's TTFS exceeds the budget, the ladder in §4 says what to trade
(quality → architecture → quantization → context size).

## 2. "Half streaming": which families benefit?

Half streaming = stream audio in during speech, keep whatever state is
reusable, and emit **one final transcript** at commit (no partial transcript
output). Whether it helps TTFS is a property of the model architecture and the
serving engine, not of the transport alone.

| Family / example | Encoder / decoder shape | What can be cached during speech | Half-stream benefit | Gotchas |
| --- | --- | --- | --- | --- |
| **Qwen3-ASR-1.7B / 0.6B** (and Confucius4-R2T2) | 300M AuT encoder (12.5 Hz tokens; dynamic flash-attention windows 1–8 s) + projector + Qwen3 LLM decoder | Encoder blocks already encoded + decoder KV prefill of the audio tokens | **Yes, the canonical case.** DEVL's cached "encoder blocks + decoder KV": with streaming encode/prefill and no drafts, TTFS is 78–115 ms median at 1 stream on an A100; drafts take it to 22–26 ms. Cold full-utterance decode at commit is slower (~180 ms p50 on an L40S, ~340 ms on an L4; vLLM path misses a 200 ms p99 target at 1 stream) | Qwen's own streaming toolkit re-encodes accumulated audio every 2 s and keeps no cross-chunk encoder/KV cache — the benefit needs an engine that keeps the cache. Accuracy is still the streaming-mode caveat if you freeze earlier prefixes |
| VibeVoice-ASR | causal-chunk encoder | Encoder output of past chunks | Yes (DEVL lists cached encoder output; tail encoded at commit) | Bigger (7B class); lower Open ASR rank than the leaders |
| **Granite Speech 5.0 470M TurboCTC** | 16-layer FastConformer encoder, block self-attention, 12.5 Hz output, **CTC head, no autoregressive decoder, no KV cache** | Encoder blocks (block attention); no decoder state | Partial: the whole clip is one encoder pass; chunked encode can overlap speech (there is a streaming WebGPU demo), but TTFS is dominated by the encoder pass itself, and CTC collapse needs the final frames | Non-autoregressive → very fast single-pass TTFS (great latency/quality ratio); 470M weights ~1 GB BF16; verify multilingual vs English 470M variant and license details |
| **Cohere Transcribe 2 / Nano** | FastConformer variant encoder (48 blocks, self-attention over all frames) + 8-layer GQA decoder; 2.15B / 450M; offline, no official streaming | Nothing across chunks (whole-clip encoder); only KV of already-decoded output tokens | **No** — streaming audio in gives no speed-up; cold decode at commit only | Top Open ASR accuracy (4.97% / 5.77% claimed) and very high throughput (4,310× RT on one H100), but TTFS is the full encode+decode. 2B ≈ 4 GiB BF16 |
| Nemotron 3.5 Transcribe 30B-A4B | offline SALM, whole clip | Nothing | No | Far too large for the small machine; fine on 48 GB if TTFS allows |
| Whisper large-v3 / turbo | whole-clip encoder, cross-attending decoder | Nothing | No | Baseline only |
| **Nemotron 3.5 ASR Streaming 0.6B** | cache-aware FastConformer-RNNT, 80–1120 ms chunks | Designed for streaming; state carries per chunk | Native streaming: if we buffer tokens and emit one final, TTFS ≈ emission lag (roughly the chunk setting) + tiny compute | 40 locales; quality below the offline leaders; choose 160–320 ms chunk settings for conversation |
| Parakeet Realtime EOU 120M | streaming FastConformer with `<EOU>` token | Native | Native, 80–160 ms emission | English; lower accuracy; excellent as EOU/control sensor |
| Kyutai STT 1B | delay-streaming; pause-prediction heads | Native | Native, ~0.5 s delay | EN/FR; ~6.4% WER; CC-BY-4.0 |
| Voxtral Mini 4B Realtime 2602 | delay-trained streaming, 80 ms–2.4 s (480 ms recommended) | Native | Native, ~0.5–0.9 s at recommended delay | 13 languages; 4B BF16 ~8 GB; heavy for 16 GB alongside LLM+TTS |
| Moonshine Streaming Tiny | incremental encoder/decoder | Native | Native, tens of ms | English, small; bring-up and control-sensor duty |

**Conclusion for the primary case:** the family that most benefits from
half-streaming is the **windowed-encoder + cached-KV speech-LLM family**
(Qwen3-ASR and its fine-tunes; VibeVoice). Granite 470M's non-autoregressive
CTC is the other latency-friendly shape, but mostly because there is no
decoder loop at all, not because of streaming-in. Whole-clip offline models
(Cohere Transcribe 2, Nemotron 3.5 Transcribe, Whisper) only get cold decode
at commit — choose them for quality if their cold TTFS fits the budget.

**Where the benefit comes from is the serving engine, not the wire.** The
current Loom HTTP profile `/v1/audio/transcriptions` is a finite upload: it
starts recognition only after the complete body arrives, so it is always a
cold decode. Half-streaming needs a continuing-audio path into the recognition
service — upstream's realtime/continuing recognition work when it lands, or a
model package plus host that keeps encoder/KV state across continuing input
(Loom's native recognition stream contract already supports continuing input
and source-defined state). Our plan: baseline = cold `/v1/audio/transcriptions`
at commit; add a half-streaming adapter when a continuing path is available.

## 3. Local hardware guesstimates (TTFS)

Assumptions: single stream, 3–10 s utterance, ~10–30 output tokens, Loom-style
kernels and BF16/FP16 unless noted, ~60–70% of theoretical memory bandwidth
sustained. Local host: 2× **Radeon PRO W7900** (48 GB, 864 GB/s, RDNA3).
Smaller target: **Radeon RX 9070** (16 GB, ~645 GB/s, RDNA4; ~0.7× bandwidth
and less compute). Anchors: DEVL paper (A100), L40S/L4 batch measurements
(oinf.org), H100 throughput (Cohere), model cards.

| Model (class) | Weights (BF16) | W7900: cold decode at commit | W7900: with half-stream cache | RX 9070: cold / half-stream | Notes |
| --- | --- | --- | --- | --- | --- |
| **Qwen3-ASR-1.7B** | ~4 GB | 150–300 ms p50 / 300–600 ms p95 | **70–180 ms p50 / 180–350 ms p95** (stream encode + prefill cached; drafts not included) | 250–450 / 450–800 cold; **110–260 / 250–480 half-stream** | Same port unlocks Confucius4-R2T2 (stable-prefix streaming) if it is ever needed. Quantizing the LLM (Q8/Q4) trims decode; test |
| Qwen3-ASR-0.6B | ~1.5 GB | 80–180 / 180–350 | 40–100 / 100–200 | 130–280 / 280–500 cold; 65–150 / 150–300 | Less accurate than 1.7B; fits 16 GB comfortably |
| **Cohere Transcribe 2** (2.15B) | ~4.3 GB | 150–350 p50 / 350–700 p95 | n/a (whole-clip; no benefit) | 250–550 / 550–1,000 | Highest Open ASR accuracy; cold only; 14 languages; word timestamps |
| Cohere Transcribe 2 Nano (450M) | ~0.9 GB | 40–110 / 110–250 | n/a | 70–180 / 180–350 | Quality/size sweet spot to test on 16 GB |
| **Granite Speech 5.0 470M TurboCTC** | ~1 GB | **30–100 p50 / 100–220 p95** | partial (block-attention encode; encoder pass dominates) | 50–160 / 160–320 | CTC, one encoder forward, no KV; 5.60% avg English WER; verify languages/license for the exact variant |
| Nemotron 3.5 ASR Streaming 0.6B | ~1.3 GB | native streaming only | ~100–250 ms at 160–320 ms chunk; 0.5–1.1 s at 560–1120 ms chunks | similar (small model; ~1.1–1.3× slower) | 40 locales; quality below offline leaders; good latency floor |
| Parakeet Realtime EOU 120M | ~0.3 GB | native | ~80–200 ms + EOU | ~80–220 ms | English; control sensor / EOU first |
| Kyutai STT 1B | ~2 GB | native | ~0.5–0.9 s | ~0.6–1.1 s | EN/FR; pause heads |
| Voxtral Mini 4B Realtime 2602 | ~8 GB | native | ~0.5–0.9 s at 480 ms delay | ~0.6–1.1 s | 13 languages; tight on 16 GB |
| Whisper large-v3-turbo | ~1.6 GB | 120–300 / 300–600 | n/a | 200–450 / 450–900 | Baseline; accuracy dated |
| Moonshine Streaming Tiny | ~0.1–0.2 GB | native | tens of ms | tens of ms | English; bring-up + control sensor |

These ranges are **not measurements**. They are sized to be falsified in M2
by a `media-hub models bench asr` run: send recorded utterances of 2, 5, 10,
and 20 s, measure TTFS p50/p95 per model, on both GPUs, alongside WER on the
fixture set. The first candidates to measure: Qwen3-ASR-1.7B (cold, then with
cached encoder/KV if the engine work is available), Granite 470M TurboCTC,
Cohere Transcribe 2 / Nano, and Nemotron 3.5 Streaming 0.6B.

### VRAM coupling

- **W7900 (48 GB):** no real constraint. Qwen3-ASR-1.7B BF16 (~4 GB) + Pocket
  TTS + decision model + a 14–30B-class quantized chat model all fit, so the
  ASR choice is purely quality vs TTFS.
- **RX 9070 (16 GB):** the ASR model competes with chat + TTS + decision
  state. A 4 GB BF16 Qwen3-ASR plus ~1 GB TTS plus ~1 GB decision model plus
  ~1–2 GB workspaces leaves ~8–9 GB for the chat model. Either quantize
  ASR/chat, or lean on Granite 470M TurboCTC / Cohere Nano (~1 GB) so the
  chat model keeps the budget. This coupling is a reason to keep the ASR
  `role` swappable per machine.

## 4. Quality/latency ladder

1. **Quality first, if TTFS fits:** Cohere Transcribe 2 (cold offline, top
   WER) or Qwen3-ASR-1.7B with half-stream caching (and optionally DEVL-style
   draft verification later for 2–4× lower TTFS).
2. **Balanced:** Qwen3-ASR-1.7B cold or half-stream (multilingual), Granite
   Speech 5.0 470M TurboCTC (very fast, strong English), Cohere Nano.
3. **Latency floor / 16 GB:** Nemotron 3.5 Streaming 0.6B (multilingual) or
   Cohere Nano / Granite 470M.
4. **Control sensors (always cheap, not the transcript of record):** Parakeet
   Realtime EOU 120M, Moonshine Streaming Tiny, VAD/activity, wake word.
5. **Deferred:** DEVL-style speculative verification and Confucius4-R2T2
   stable-prefix streaming (only if we need streaming finals/multi-stream).

## 5. Signal-based streaming observations

The other streaming layer is not text at all: time-aligned per-frame/segment
observations that drive segmentation and routing. Loom's recognition service
already has the carrier — typed stream events with `activity` probabilities
(`[0,1]` over input intervals, partitioning the acknowledged prefix) and
per-segment revisions — and a compound source can emit both. The hub should
treat these as first-class **observations** on the media timeline (producer,
model/version, metric, interval, value/probability), logged and replayable:

- speech probability / VAD (and speech vs music/singing events, e.g. FireRedVAD AED);
- turn-yield / end-of-talk probability (acoustic + semantic; Smart Turn-class
  audio models, Kyutai pause heads, EOU-token models);
- address/wake score ("is this meant for the companion?");
- barge-in type (interrupt vs backchannel vs noise) and prosodic features;
- utterance-level confidence for routing/fallback.

Decisions consume observation streams plus, optionally, draft text from a tiny
streaming recognizer; nothing about the flow requires a user-visible
transcript. In Loom terms: port/keep utility signal models as activity or
small classifier outputs (CPU or GPU), keep the transcript path separate, and
never let a dictation-oriented streaming decoder dictate the architecture.

## 6. Decision (locked for v0): Qwen3-ASR-1.7B primary ASR port target on W7900

**Locked for v0 (2026-12-24):** Qwen3-ASR-1.7B family is the primary ASR port
target, on the W7900 (48 GB). RX 9070 16 GB sizing/Vulkan is deferred; the
Granite 470M / Cohere / Nemotron bench candidates stay as later alternatives.

**Targets (D14):** the port must compile and pass correctness on **gfx11
(W7900) and x86-64 CPU (`--device=task`, `--target=x86:avx2`)** unless an
infeasibility is documented and approved. The TTFS numbers in §3 are gfx11
targets only; CPU serves correctness, reference-oracle, and no-GPU test
utility, and its RTF/latency is reported separately.

Why it is the attractive option:

- **Quality/coverage fit.** Apache-2.0; 52 languages/dialects; 5.76% avg
  English WER on the Open ASR leaderboard (top tier, behind only Cohere
  Transcribe 2's claimed 4.97%); language identification; 1.7B and 0.6B
  variants (0.6B + 300M encoder is ~1.5–2 GB BF16, 1.7B + 300M encoder ~4 GB).
- **Architecture fit for our metric.** The AuT encoder uses 1–8 s dynamic
  attention windows and the decoder is a plain Qwen3 LLM: it is the one family
  where half-streaming (cached encoder blocks + decoder KV, single final at
  commit) gives a large TTFS cut, and where DEVL-style draft verification
  already has published exactness results (22–26 ms at 64 streams, A100).
  Cold full-context decode at commit is already inside the W7900 budget
  (~150–300 ms p50 estimated).
- **Loom leverage and ecosystem.** Loom already has Qwen text-model packages
  and kernels; the port adds the AuT encoder + projector + streaming/offline
  modes. One port also unlocks Confucius4-R2T2 (stable-prefix checkpoint),
  the Qwen3-ForcedAligner-0.6B (word timestamps), the turn-aware Qwen3-ASR
  LoRA recipe (arXiv:2609.04225) and the 0.6B light variant. No Qwen3-ASR
  package or port is currently in flight in `ROCm/hrx-loom-library` (checked
  2026-12-24), so the port is ours to define.
- **Not dictation-dependent.** Its streaming-mode caveats (official streaming
  re-encodes; chunked mode degrades; CPU is not real-time) do not matter for
  the cold-upload / half-stream single-final path on GPU.

Caveats to keep honest:

- Not the absolute English WER leader: Cohere Transcribe 2 (4.97%, offline,
  14 languages, 2.15B / 450M Nano) stays as the quality-batch bench target.
- Port effort is real: conv/transformer audio encoder with windowed attention,
  Fbank front end, projector, Qwen3 decode, and later cached-prefix state.
  Granite Speech 5.0 470M TurboCTC (encoder + CTC head, no decoder loop) is a
  much simpler port and a good second candidate for the 16 GB RX 9070 and as
  the first exercise of our audio-model porting pipeline.
- Half-streaming latency needs a continuing-audio path + engine cache
  retention; the M2 baseline is cold `/v1/audio/transcriptions`.
- RX 9070 16 GB: 4 GB ASR + TTS + decision leaves ~8–9 GB for chat; quantize
  the 1.7B (Q8/Q4) or use the 0.6B variant / Granite 470M if tight.
- Validate on our own audio (sideband mic, short quips, movie-chatter
  distractors): WER and TTFS p50/p95 via `models bench asr` before locking.

Suggested M2 sequence: port Qwen3-ASR-1.7B cold (recognition service, finite
upload) and bench TTFS + WER on W7900; in parallel or next, port Granite 470M
TurboCTC as the fast/small comparison; add half-stream caching when a
continuing-audio path (upstream realtime/continuing work) is available.

## 7. Open decisions this note feeds

- Confirm the TTFS budget: is ≤ 250 ms p50 / ≤ 500 ms p95 on W7900 the right
  target, or should recognition get more of the turn budget?
- Half-streaming engine work: fund cached encoder/KV in our own model host or
  wait for upstream's continuing/realtime path (design §3.5, D13), or stay
  with cold `/v1/audio/transcriptions` if the M2 bench shows it is enough?
- (Deferred) RX 9070 16 GB / Vulkan sizing and language coverage.
