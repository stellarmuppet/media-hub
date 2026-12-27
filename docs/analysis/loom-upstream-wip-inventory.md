# Loom upstream WIP inventory — speech, realtime, media, serving

Snapshot: **2026-12-24**. Upstream `ROCm/hrx-system` `main` =
`ca2bea57ff` (2026-12-20); our fork `main` = `ad1e21cf40` (upstream through
#4235/#4236 plus our C++ facades). Read-only survey: `git fetch upstream`
of all heads plus `gh pr list/view` (no upstream writes).

Refresh this inventory before any Loom upgrade or before deciding to build a
serving feature ourselves. Procedure in §5.

## 1. Headline

Upstream is actively building the server-side pieces media-hub would
otherwise have to invent: growable long-form speech, reusable speakers,
portable voice/performance "takes", and a native realtime voice-conversation
endpoint. The first slices landed on 2026-12-20 (#4235/#4236 and tokenizer
work); five speech PRs are open drafts from 2026-12-20/21; the big realtime
coordinator was opened as draft #2056 on 2026-10-19, closed on 2026-11-13 to
be split into reviewable PRs, and its branch is preserved as the integration
reference.

Implication: **do not build a competing long-lived Loom voice transport.**
Keep media-hub's model-client interface narrow, use today's HTTP profiles
(with the finite-upload fallback), and align the live path with upstream's
realtime work. The hub still owns audio devices, stream/session policy,
decision models, the agent bridge, and cross-service traces.

## 2. Voice / speech WIP

| Item | State (updated) | What it does | Implication for media-hub |
| --- | --- | --- | --- |
| **PR #4234** `users/benvanik/loom/request-storage` — "Let native services grow per-request caches on demand" (+1386/−426) | draft, base `main`, 2026-12-21 | `loom/runtime/storage/rows.*`: row `variable_capacity`, `plane_count`; `try_reserve_state`, `try_grow` (`AVAILABLE`/`DEFERRED`/`CAPACITY`), planned offsets; elastic pools map pages on demand; fixed pools relocate. Speech/recognition still request fixed storage; no client-visible change alone | Prerequisite for growable speech; no hub action. Watch for memory/admission behavior. |
| branch `users/benvanik/loom/speech-prerequisites` (9 commits) | no PR; base `main`@`d3432dfcd5`; 2026-12-20; overlaps merged #4235/#4236, in flux | Combined prerequisites for review: request storage, native-rate PCM16 events, voice registry/registration lifetime, typed buffer selections, speech service exports, shared admission | Treat as in flux; rely on PR numbers, not branch state. |
| **PR #4240** `users/benvanik/loom/speech-scheduling` — "Schedule growable speech requests and reusable speaker state" (+1603/−194) | draft, base speech-prerequisites, 2026-12-21 | Generator `try_grow` before submission; shrink batch on `CAPACITY`; host canonical speaker + leased device prefix (`SAVE`/`RESTORE`/`UNCACHED`, LRU evict idle prefixes); ordered voices (`prepare_selection`, `loom_serve_speech_request_initialize_text_voices`); enrollment with transcript; portable takes (`return_take`, `usage`, `finish_reason`, `pcm16` flag); native F32 default, S16 passthrough optional | Long-form TTS, multi-speaker dialogue, voice prefix reuse; embedding headers are private and break for embedders; packages need ABI 3. |
| **PR #4230** `users/benvanik/loom/streaming-speech` — "Add one speech model ABI for fixed and growing request state" (+2334/−431) | draft, base speech-scheduling, 2026-12-21 | **Speech ABI 3**: `speech_prepare_v3` / `prepare_work_v3` / `complete_v3`; context window + position reporting; length stop (partial audio, no take); realistic variable storage planes; ordered cast; portable takes; 40-byte batch directory; 0.3.0 server rejects ABI 3 cards; ABI 1/2 unchanged | ABI for the next generation of speech packages (Pocket TTS etc. would need a v3 port). Our v0 can stay on ABI 2. |
| **PR #4241** `users/benvanik/loom/speech-performances` — "Save and replay speaker references and performances over HTTP" (+1041/−133) | draft, base streaming-speech, 2026-12-21 | HTTP speech requests take `references` and `history` arrays of opaque model-defined base64 **takes**; voice upload accepts `transcript` and `return_take`; SSE `speech.audio.done` carries `take`/`usage`/`finish_reason`; discovery advertises `loom.voice_selection: "ordered"`; requests need `manage` grant for registration, `infer` for synthesis; interrupted stream has no `speech.audio.done`; `--request_body_bytes` covers base64 expansion | Persistent voices across restarts and branching "performances" (replay a different second line from the same history). Later: companion persona voice persisted as a take; not required for v0 (hub currently re-registers voices after model reload). |
| **PR #2132** `users/benvanik/loom-serve-continuing-speech` — "Stream continuing text into independently batched speech" (+4773/−413) | draft, last touch 2026-10-20; **design blocked**: application-specific `input.encoder`/`input.decoder` registrations in the core compiler were rejected; "unlandable until the compiler/application ownership boundary is resolved" | Native speech request accepts continuing UTF-8 text with byte credit/EOF; source-owned streaming tokenizer; text-model content stream to speech request in same registry; backpressure; independent batches | Upstream wants this too (part of realtime path) but it is not approved. Tokenizer streaming pieces landed separately (#2054, #4030, #4132, #4139, ...). **Do phrase-chunked TTS now; do not wait.** |
| **PR #2056** `users/benvanik/loom-serve-realtime-native` — "Run native realtime voice conversations with independent model services" (+41079/−5402; closed draft 2026-11-13; branch deleted, PR head ref preserved as integration reference) | closed draft; opened 2026-10-19; split into smaller PRs | `ws://…/v1/realtime?model=assistant`. `--realtime_assistant=assistant.json`: `{name, recognition, text, speech, activity?, voice, instructions, max_output_tokens, seed?, execution_weight?}` composing existing deployments. OpenAI GA-style event names: `session.created`, `input_audio_buffer.append/commit`, `response.create`, `response.output_audio.delta`, `response.output_audio_transcript.delta`, `response.cancel`, `conversation.item.truncate`, `function_call_output`; PCM16 24 kHz mono base64 in JSON events; `response.create` with `conversation:"none"` for side responses; `server_vad` turn detection via an activity deployment with explicit threshold/prefix-padding/silence/interruption settings; `--execution_concurrency` + `execution_weight` budget across services; tools/function-call transactions; model replacement/checkpoint ownership; Vulkan/AMDGPU/CPU fixtures | This is the reference for what upstream considers the live voice surface. If it lands (in pieces), media-hub can consume it or mirror its event semantics. It still does not replace the hub's audio plane, decision/routing policy, agent bridge, or cross-service trace. |
| branch `users/benvanik/fish-drama-3` (26 commits) | no PR, last 2026-12-08, base 2026-11-24; appears superseded by the Dec 20–21 stack | Integrated speech playback/audition benchmarks against listener playback cursor, speaker save/replay, native-rate PCM over HTTP, adaptive packet sizes, context-backed request state; includes SPIR-V subgroup result-type fix (`ef3543ae`) | Reference for TTS playback-cursor benchmarking and SPIR-V fix; do not build on. |
| merged into `main` (already in our fork base) | — | #4235 speech at native rates + PCM16 SSE events; #4236 registration lifetime vs device slots; #4238 recording-duration bound; #3681 cross-modality timings; #3946 unified outcomes; #2140 activity/transcription ownership; #1875 batched recognition + PCM transcription; #2189 PCM resampling; #1903 optional WAV/MP3/FLAC uploads | The serving surface documented in [loom-audio-serving-surface.md](loom-audio-serving-surface.md). |

## 3. Related WIP that affects nearby decisions

| Area | Items | State | Why it matters here |
| --- | --- | --- | --- |
| Constrained outputs, tools | #3639 token-mask ABI, #3640 `json_object`, #3641 `json_schema`, #3642 constrained reasoning+tools (`abn`); #3814 stream XML tool calls; #3882 `logit_bias`; #4243 prompt controls (`benvanik`); #3815 prefix frontiers | open / drafts, Dec 2026 | Safer structured decisions and companion tool calls later; nothing to build for v0. |
| Serving scale-out / text state | #3612 `loom-router` across instances; #3956 tensor-parallel text ring; #3957 text state pool + park idle conversations; #3827 batch detokenize | open, Dec 2026 | Deployment shape on the smaller machine; not needed for single-user v0. |
| Vulkan / portability | #3692 `muse-hrx-landing` (portable Muse service programs; SPIR-V/Vulkan fixes: subgroup result types, sparse queues, fragment layouts, …); branches `loom-windows-vulkan-qualification`, `loom-windows-vulkan-observation`, `vulkan-query-copy-qualification`, `vulkan-query-copy-probe`, `vulkan-timestamp-zero`; SPIR-V fix in `fish-drama-3` | drafts/branches, Dec 2026 | Upstream is actively hardening Vulkan; track, don't fix ourselves; validate on target in M6. |
| Video / A-V | #3588 `loom-video-serving` (staged video service kind, `pwilkin`); branch `users/benvanik/amd-media-demos` (VCN 4/5 H.264/HEVC/VP9/AV1/JPEG decode/encode through libamdf, Oct 26) | open / branch | Future A/V prior only. |
| Our fork | PR #4256 "C++ target capacity, vector math, and effect contract facades" (draft, `stellarmuppet/main` → `main`) | ours, draft, Dec 23 | Keep fork deltas small; no upstream writes without permission. |

Older `users/benvanik/*` branches (`loom/id4`, `loom/kernel-anatomy`,
`loom/qwen3-30b`, `loom/qwen38-programs`, `loom-xdna`, `gfx12-*`, HAL
observability, etc.) are compiler/runtime/text/GPU work outside the speech
surface; ignore for audio decisions.

## 3b. Model library (`ROCm/hrx-loom-library`) WIP — checked 2026-12-24

`main` = `8966651c`. Open PRs: #140 `users/benvanik/library/text-speech-foundation`
(draft, "Share expert paging across sparse text and streaming speech"), #135
`fix/pocket-tts-english-2026-10` (Pocket TTS English checkpoint update, open),
#134 Octave KV cache format motif, #132 `muse-glimmer-landing` (Inkling 2 Mini /
Muse Glimmer 30B), #138 publisher tokenizers, #126 image cards. Branches include
`users/benvanik/fish-drama-3` (speech experiments). Merged audio-relevant:
#112 `[Moonshine] Specialize portable kernels for the selected GPU`.

**No Qwen3-ASR (or other new ASR) port is in flight** — the lane is ours.
Also no utility-model packages (VAD/wake word/turn/signal) in flight.

## 4. Do ourselves / hack around / wait

| Capability | Upstream plan | State | Hub call |
| --- | --- | --- | --- |
| Live microphone ASR streaming over network | Native recognition stream already in-process; `/v1/realtime` WS coordinator in #2056 split series | not landed upstream | **Active direction (ADR-0008, 2026-12-27; previous "not required / do not ship independent wire protocol" guidance is obsolete).** Build reference server `stellarmuppet/loom-serve-voice` (`sources/loom-serve-voice`) exposing candidate `loom.stream.v1` (continuing input, credits/EOF, transcript revisions, activity, `observation` scores) aligned with native recognition stream semantics and upstream `#2056`; first backend Moonshine Streaming Tiny; intended to be subsumed by upstream `loom-serve` after lead consultation. Hub keeps a narrow streaming role + finite fallback. |
| Streaming LLM text into TTS | #2132 | design-blocked | **Do hub-side phrase chunking now**; revisit only if a new PR unblocks incremental text. |
| Half-streaming ASR (stream encode + cached decoder KV, single final) | Native recognition stream already accepts continuing audio and source-owned state; no upstream PR specifically about cached-encoder half-streaming | continuing input exists in-process; WS not landed | **Active requirement (ADR-0008, `sw-aw7.5`/`.6`):** add continuing half-streaming modes to Granite 470M and Qwen3-ASR-1.7B (feed packets to encode/cache, fast final at commit). If latency hides well, Qwen3-ASR becomes default ASR (Granite fast fallback) optimizing time-to-first-token/audio. `loom-serve-voice` back-plane provides the continuing stream; cold `/v1/audio/transcriptions` stays fallback. |
| Long-form TTS, multi-voice dialogue, reusable/persistent voices, branching performances | #4234 + #4240 + #4230 + #4241 | draft stack, moving | **Wait**; stay on ABI 2 / current `/v1/audio/speech` + `/v1/audio/voices`; re-register voices after model reload until takes land; re-evaluate ABI 3 packages when published. |
| Server-side voice conversation coordination (VAD + STT + LLM + TTS + tools + interruption) | #2056 reference (assistant compositions, `server_vad` via activity, response cancel/truncate, execution budget) | closed draft, being extracted | **Align, don't duplicate final coordination:** wave keep hub turn controller/decision models/agent bridge/audio plane; `loom-serve-voice` establishes the lower-level streaming recognition/observation wire/back-end and is expected to be subsumed by upstream `loom-serve` after consultation (`sw-aw7.4`). Evaluate using upstream realtime sessions later. |
| Dedicated audio inference host (own process; Loom kernels + model packages, loom-serve decisions in spirit, hub-owned Unix protocol) | Upstream `loom-serve` audio is general-purpose and moving (ABI 3 / takes / realtime); no separate audio host planned upstream | — | **Designed-for, not decided** (design §3.5, D13): keep hub model adapter; `loom-serve` = engine A for v0; triggers: TTFS miss, Qwen3-ASR cache needs, observation outputs, ABI churn |
| Decision models / semantic turn-taking | Nothing upstream (Loom has `/v1/systemone` + deterministic fixture) | — | **Ours** (hub templates + ported decision model package). |
| Audio devices, mixing, ducking, VAD/wake-word/denoise orchestration | Nothing upstream | — | **Ours** (hub audio plane + signal crate). |
| Constrained decoding for tools/decisions | #3639–#3642, #3814, #3882 | open | Watch; use SystemOne for typed decisions. |
| Vulkan portability | #3692 + Vulkan branches | active | Track; validate in M6. |

## 5. Refresh procedure

```sh
cd sources/hrx-system
git fetch upstream '+refs/heads/*:refs/remotes/upstream/*' --prune
git log -1 --format='%h %ci %s' upstream/main
# inventory ahead/behind for every upstream head
for ref in $(git for-each-ref --format='%(refname:short)' refs/remotes/upstream | rg -v HEAD); do
  printf '%-55s ahead=%-4s behind=%-5s last=%s %s\n' "${ref#upstream/}" \
    "$(git rev-list --count upstream/main..$ref)" \
    "$(git rev-list --count $ref..upstream/main)" \
    "$(git log -1 --format=%ci $ref | cut -c1-10)" "$(git log -1 --format=%s $ref)"
done
gh pr list -R ROCm/hrx-system --state open --limit 100 \
  --json number,title,author,headRefName,baseRefName,isDraft,updatedAt
gh pr list -R ROCm/hrx-system --state all --search 'speech OR recognition OR transcription OR audio OR realtime OR voice' \
  --limit 60 --json number,title,author,state,isDraft,headRefName,updatedAt
gh pr view -R ROCm/hrx-system 2056 --json comments,body   # replacement-PR links live here
```

Update this file with the snapshot date, upstream `main` sha, and changed
rows. For a candidate PR, inspect with
`git diff $(git merge-base upstream/main upstream/<branch>)..upstream/<branch> --stat`
and `gh pr view <n> --json body,files`.
