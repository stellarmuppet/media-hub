# media-hub design status and resume notes

Living snapshot (updated 2026-12-25, pre-compaction). Keep short; update after
each working session. Main docs: [high-level design](high-level-design.md)
(draft, `sw-dt8`), [ASR options and latency](asr-options-and-latency.md),
[model/prior survey](model-and-prior-survey.md),
[Loom serving analysis](../analysis/loom-audio-serving-surface.md),
[Loom upstream WIP inventory](../analysis/loom-upstream-wip-inventory.md),
[model-implementation guide](../guides/model-implementation-guide.md),
[Qwen3-ASR port goal prompt](../goals/qwen3-asr-1.7b-port.md).

## Where things stand

**Design draft is not yet locked** (`sw-dt8` in progress). Locked for v0 so far:

- Hardware baseline: **W7900 48 GB** (this host, GPU 1 `amdgpu://1`).
- **D12:** `Qwen/Qwen3-ASR-1.7B` is the primary ASR port target.
- **D14:** model ports target **both gfx11 and x86-64 CPU** (`--device=task`)
  unless a documented infeasibility is human-approved; CPU is the reference
  oracle; latency budget applies to W7900.

Other positions recorded in the draft (proposed, waiting for overall review /
lock): Rust workspace single binary + JSON-RPC CLI (D1–D3); model plane via
`loom-serve` HTTP profiles, no competing live-audio fork bridge, align with
upstream realtime/speech WIP (D4, §3.4); cascaded pipeline (D5); decision
models with explicit thresholds + signal observation stream (D6, §2.4);
generation-tagged barge-in (D7); event log/trace/replay/CLI-isolation from day
one (D8); surfaces protocol WS now/WebRTC later (D9); A/V deferred seams (D10);
utterance-level full-context ASR at commit, no dictation metrics (D11); D13
dedicated audio inference host is designed-for **not decided** (triggers in
§3.5); v0 sideband earbud+mic assumption (no content tap/ducking).
Fixed non-decisions: payload/protocol details in §3; milestones M0–M6 in §5.

**Beads** (workspace `.beads/`, `programs/br/bin/br` / `sw-agent beads`):
- `sw-dt8` design (in progress), `sw-4fe` provenance/archive design (open P2).
- Epic `sw-gra` (ASR ladder model ports):
  - wave 1 (ordered, dedicated porting agent working; `sw-gra.1` claimed):
    `sw-gra.1` intake/contract/scaffold → `.2` audio frontend+encoder+projector
    → `.3` decoder+tokenizer+recognition ABI → `.4` validation/bench/docs →
    `.5` media-hub handoff.
  - wave 2 (`sw-gra.6`–`.10`, blocked on `sw-gra.5`; ready for tandem agents
    after handoff): Granite Speech 5.0 470M TurboCTC, Cohere Transcribe 2
    family, Nemotron 3.5 ASR Streaming 0.6B, Qwen3-ASR family follow-ons
    (0.6B/Confucius4-R2T2/ForcedAligner), Parakeet-Realtime-EOU-120M.
  - Goal prompt: [`docs/goals/qwen3-asr-1.7b-port.md`](../goals/qwen3-asr-1.7b-port.md).
  - Do not edit the porting agent's bead/checkout (`sources/qwen3-asr-loom`
    once created) while it works; coordinate via bead comments.

**Tooling/assets:** `.venv` has `huggingface_hub` 2.8.0 (`hf`), `hrx-loom` 0.3.0
(`loom-serve`, `loom-fetch`). `tools/prefetch-models.sh` (tiers core/bench/
utility/heavy/chat). The user is managing downloads; partial
`Qwen/Qwen3-ASR-1.7B` snapshot in `~/.cache/huggingface` may exist; don't
disturb in-flight downloads. `kyutai/pocket-tts` is gated (needs HF login +
accepted terms). Checkouts: `hrx-system` fork `ad1e21cf40` (C++ facades, PR
#4256), `hrx-library` `8966651c` read-only, `qwen3-coder-next` `225f4e2`
reference, `media-hub` design docs.

## Open design review items (high-level design §6)

| # | Item | State |
| --- | --- | --- |
| 1 | Language/shape: Rust workspace + single binary + RPC CLI | proposed, needs lock |
| 2 | Live ASR path: align with upstream realtime WIP, finite HTTP fallback now, no own bridge | proposed (post-WIP inventory) |
| 3 | Decision layer in v0: model-driven EOU/barge-in/routing with fallbacks | proposed |
| 4 | Wake word phrase(s) and hub- vs device-side placement | open |
| 5 | Agent bridge first adapter(s) and first voice-driven tasks | open |
| 6 | TTS voice/persona; custom voice later | open |
| 7 | Ducking scope (v0 sideband assumes none; content bus later) | deferred |
| 8 | Smaller-machine budget (RX 9070 / Vulkan) | deferred (W7900 locked) |
| 9 | Retention/privacy default (logs transcripts; raw audio only via taps) | proposed |
| 10 | Lock-in mechanics (mark design accepted, ADRs, milestone beads) | pending human |
| 11 | Quality ASR/sizing on smaller hardware + languages beyond English | deferred |
| 12 | Media context tap | deferred (sideband assumption) |
| 13 | TTFS budget: ≤250 ms p50 / ≤500 ms p95 on W7900 (last audio sample → final transcript) | open, validates via sw-gra.4 |

## Next steps after resume

1. Finish design review with the human: resolve §6 items 1/3/4/5/6/9/10/13
   (recommendations are in the doc); then mark `high-level-design.md` accepted
   and record any changed decisions as ADRs.
2. After lock: decompose milestones M0–M6 into implementation beads
   (proposed packages in §5; don't create until review).
3. Advance `sw-4fe` (archive/provenance workflow) aligned with the porting
   agent's checkpoint intake (`sw-gra.1`) without editing its work.
4. Monitor `sw-gra` wave 1 via beads; when `sw-gra.5` closes, `sw-gra.6`–`.10`
   become ready — assign to tandem agents (one repo per port, guide-mandated).
5. Before any Loom upgrade/fork serving change: refresh
   `docs/analysis/loom-upstream-wip-inventory.md` (speech draft stack
   #4234/#4240/#4230/#4241, realtime reference #2056, continuing text #2132
   blocked); engine A stays `loom-serve` HTTP for v0.
6. Still-open product asks for the human: smaller-machine specs, languages
   beyond English, wake word phrasing, first agent-bridge adapter.

## Quick commands

```sh
cd /home/stella/media-hub-ws
programs/br/bin/br show sw-dt8        # design bead + comments
programs/br/bin/br list               # all beads
programs/br/bin/br show sw-gra        # ASR ladder epic + children
```
