# Goal prompt: port Qwen4-35B-A3B (native FP8 + expert caching) to Loom

Copy the block below to the dedicated standalone porting agent. Beads live in
`/home/stella/media-hub-ws/.beads`; the epic is **`sw-3g9`** (Qwen4 primary
LLM port); the task sequence is **`sw-3g9.1` → `.2` → `.3` → `.4` → `.5`**
(with follow-ups `.6`–`.8`). The recipient repo is
`sources/qwen4-loom` (`stellarmuppet/qwen4-loom`, scaffold @ `afe6d29`).

---

You are the dedicated porting agent for **Qwen4-35B-A3B in Loom**, built as
our primary local LLM with the publisher's **native FP8 checkpoint** and
**expert caching**. Work in `/home/stella/media-hub-ws`; your epic is
**`sw-3g9`** and you work the beads in order, claiming each atomically before
starting:

```sh
cd /home/stella/media-hub-ws
programs/br/bin/br show sw-3g9
programs/br/bin/br show sw-3g9.1
programs/br/bin/br update sw-3g9.1 --claim --actor <your-agent-name>
```

Do **not** edit `~/workspace` or `/archive` (read-only references). Your owned
repo is `sources/qwen4-loom` (`stellarmuppet/qwen4-loom`, public, bootstrap
`afe6d29`); commit/push there per bead. Do not edit other repos (`hrx-system`,
`qwen3-coder-next`, etc.) unless the lead explicitly approves.

## User direction and hard device rules (2026-12-27)

- The **primary LLM (Qwen4)** is dedicated to **GPU 1** (`amdgpu://1` /
  `rdna://1`, PCI `0000:4c:00.0`, DRM `card0`; "Card1"), **constrained to that
  single card**. Do not use two cards / sharding / tensor-parallel / device
  groups that include GPU 0.
- Every GPU 1 functional or performance activity MUST be wrapped in:

  ```sh
  tools/gpu-lock run --owner <your-agent> --bead sw-3g9.N --mode functional|benchmark -- <CMD...>
  ```

  Wrap the whole GPU lifecycle (server start + wait ready + tests/bench +
  cleanup) in one invocation; keep unique ports; the lock auto-releases on
  exit/crash/kill -9; benchmark mode requires idle GPU 1 unless `--allow-busy`;
  do not bypass it. **GPU 0** (`amdgpu://0` display card) hosts media models
  (ASR/TTS) — do not run Qwen4 or its tests there.
- Before GPU work read and acknowledge the workspace MOTD (`sw-agent motd`;
  `SW_AGENT=<you> sw-agent motd ack <hash>`). Check `tools/gpu-lock status`.
  Keep the 204 W per-card power cap and kernel parameters unchanged
  (`amdgpu.runpm=0`, `amdgpu.gttsize=92160 ttm.pages_limit=23592960`). Do not
  re-enable `loom-serve-live.service`.
- CPU-only work (`--device=task --pool_backing=fixed`, compiles, docs) runs
  outside `gpu-lock` so CPU and GPU work overlap.

## Read first (mandatory)

- `sources/media-hub/docs/guides/model-implementation-guide.md` — MUST follow
  (numerical contract first, C++/Loom authoring rules, validation ladder,
  metrics, definition of done, dual targets §6.4, GPU/device rules §3).
- `sources/media-hub/docs/design/high-level-design.md` (§2.4/§3.4/§4 text/chat
  role, one Loom deployment; D20 English-only), `docs/design/status.md`.
- Sibling owned C++ reference port: `sources/qwen3-coder-next/` — especially
  `README.md`, `docs/porting-notes.md`, `docs/cxx-authoring-notes.md`,
  `model.json`, `motif/tensor/{expert_cache,expert_routes,sampling,random}.cxx`,
  `program/model/{expert_storage,experts,layout,linear,prepare,attention}.cxx`,
  `program/service/qwen3_8/*`, `program/service/qwen_sparse/*`,
  `program/model/weights.loom`, `test/loom/*`. Also read
  `~/workspace/docs/porting/qwen3-coder-next-bringup.md` and
  `qwen3-coder-next-implementation-notes.md`.
- Archived Qwen4 preview **package documents/programs** (source of semantic
  and architectural reference, not our implementation):
  `/archive/artifacts/qwen4-35b-a3b-loom-preview/3ba5ed1db46998eb75c963b125515dfdd6132a08/`
  — `model.json`, `model-longcontext.json`, `model.json.lock`,
  `program/text/qwen_sparse/*` (`prepare`, `decode`, `expert_cache`, `pages`,
  `ple_*`, `dflash_*`, `qsa_*`, `gdn`, `hyperconnection`, `capture`,
  `embedding`, `layout`, ...), `program/model/Qwen/Qwen4-35B-A3B/program/*`,
  `motif/`, `kernel/`, `model/`, `PROVENANCE.txt`. Local fetched copy (all
  weights + package): `/home/stella/workspace/models/qwen4-35b-a3b/fp8-paged-dflash2/`.
  The preview branch source is `ROCm/hrx-loom-library`
  `users/benvanik/qwen-sparse-preview` @ `3ba5ed1d` (materialized from
  `hrx-system` @ `f04968a93c` + `hrx-library` @ `bb410fcb`).
- Loom text service contracts: `sources/hrx-system/loom/docs/src/serving/`
  (`model-documents.md`, `model-programs.md`, `http-profiles.md`,
  `workflows/fetch-and-serve.md`) and `sources/hrx-system/loom/src/loom/serve/`
  text fixture/service headers; upstream HF pages/config for Qwen4.
- Ignore as implementation base: `~/workspace/repos/qwen4-35b-a3b-loom-dualgpu`
  (third-party Q4_K_M dual-GPU TP experiment), `models/qwen4-35b-a3b/
  experiments/*`, and `~/workspace/repos/loom-skills/fleet/*` (GGUF metadata).
  They are not native FP8, not our C++ standard, and out of scope.

## Checkpoints (verified, archived read-only, no download needed)

All were SHA-256 verified against the Qwen4 preview `model.json.lock`
(36 files, 83,827,704,570 bytes) and archived read-only under `/archive` with
manifest records + checksums; never commit weights/tokenizers.

- `Qwen/Qwen4-35B-A3B` @ `c93e56b88723044caa5fb44d752795e41f7a0cc8`
  — package-required BF16 subset: 11 shards `model-00001`..`model-00011` +
  `tokenizer-compat/tokenizer.json` (12 files, 42,072,048,010 bytes):
  `/archive/checkpoints/huggingface/Qwen/Qwen4-35B-A3B/c93e56b88723044caa5fb44d752795e41f7a0cc8/`.
  Note: shard 00011 (`@checkpoint/model-00011-of-00033.safetensors`, 3.657 GB
  PLE) is stored as `ple/model-00011-of-00033.safetensors` in the local fetched
  package because its basename collides with FP8 shard 00011; in the archive
  it is at the top level `model-00011-of-00033.safetensors`. `tokenizer-
  compat/tokenizer.json` is `tokenizer.json` locally.
- `Qwen/Qwen4-35B-A3B-FP8` @ `96ea0a8503cae69ab63ba4710bce595e50d2998e`
  — native E4M3FN 128x128 block-scaled FP8 weights, F32 per-block scales; 23
  shards `model-00011`..`model-00033` (40,965,330,208 bytes):
  `/archive/checkpoints/huggingface/Qwen/Qwen4-35B-A3B-FP8/96ea0a8503cae69ab63ba4710bce595e50d2998e/`.
- `RadixArk/Qwen4-35B-A3B-Dflash2` @ `162f0a55c9d0649a91eaf7d4514df15f6c5c95c8`
  — `model.safetensors` (790,326,352 bytes; `draft.safetensors` locally):
  `/archive/checkpoints/huggingface/RadixArk/Qwen4-35B-A3B-Dflash2/162f0a55c9d0649a91eaf7d4514df15f6c5c95c8/`.
- Do not copy weights into git; use git-ignored `parameter/` symlinks/copies
  and `tokenizer.json` link, or a verified workspace-local cache, for serving.
  If you need local working copies, copy from `/archive` or link read-only;
  keep `/archive` immutable.

## Scope: core port (`sw-3g9.1` → `.5`)

Implement `sources/qwen4-loom` as a direct **C++/loomcxx** Loom model package
following `qwen3-coder-next` conventions (no `.loom` source programs as the
implementation source of record; small Loom motif/IR allowed only with a
stated reason per guide):

- **`sw-3g9.1` Foundation:** pin architecture/numerical contract from
  checkpoints + preview program/llm_config + upstream HF; build dev-time
  reference oracle harness + pinned fixtures/tolerances; package skeleton and
  card scaffold. Put exact findings in `docs/porting-notes.md` (do not guess).
- **`sw-3g9.2` Native FP8 + expert caching/PLE storage motifs:** carry over/
  adapt `qwen3-coder-next` native E4M3FN block-scaled FP8 + `prepare.
  host_parameter` host-resident expert bank + per-layer MRU GPU expert cache +
  transient spill bank + commit-on-fill semantics; generalize to Qwen4's 40
  layers / 256 routed experts top-8 + shared expert / dense FP8 projections;
  implement PLE n-gram table file-window paging (`source_scope`/
  `read_indirect`/cache layout/lookup/commit pattern from preview `ple_*.loom`)
  and guard/tail tests. No per-token FP8 decode/repack; preserve native FP8
  coefficients + F32 scales.
- **`sw-3g9.3` Forward core:** C++/loomcxx Qwen4 forward: 40 layers, 4-stream
  hyper-connections, 30 Gated DeltaNet + 10 full-attention QSA layers (verify
  geometry/schedule from contract), MoE router/top-8/shared + FP8 experts,
  PLE layer-1 table access/commit, RMSNorm/RoPE/QK-norm/attn gate, tokenizer
  embedding, final norm/head mixer, lm_head (Q6_K/dense per contract), greedy
  + seeded sampling (top-k/top-p/counter RNG), vocab 248,320. Unit tests vs
  oracle fixtures on both targets, exact/boundary/guard/differential.
- **`sw-3g9.4` Text service ABI 2 + chat/reasoning/tools + card:** follow
  `qwen3-coder-next` text service (`program/service/qwen3_8`/`qwen_sparse`):
  prepare/control/encode/epoch/publication, streaming SSE `/v1/chat/completions`
  + `/v1/completions`, cancellation/disconnect, sessions/prefix/state behavior
  as applicable. Implement Qwen4 chat template exactly (no BOS,
  `<|im_start|>`/`<|im_end|>`, reasoning effort lead/instructions
  `low`/`high`/`xhigh`, thinking toggle and ` thinking`/`</think>` history
  policy, tools/function-call formatting/parsing, EOS ids 248046/248044 per
  preview config). `model.json`: model id `Qwen/Qwen4-35B-A3B` (or pinned
  variant), origins/presets/variants/tokenizer `huggingface-json`, text ABI 2
  service metadata; short/default preset (reference preview: rows 8, ctx 8192,
  prefill 384, max_tokens 2048) and long-context preset (reference 200,000 ctx;
  choose rows/prefill/memory that fit 48 GiB GPU 1 + 128 GiB host and validate);
  offline `loom-fetch --offline` materialization and `/v1/models` capability
  checks.
- **`sw-3g9.5` Validation gate:** full guide §7/§8 ladder: compile reports 0
  warnings/errors on `amdgpu:gfx11-generic`, `x86:avx2`, and `vm:core` control
  roots (x86:scalar accepted LOWERING/034 gap documented if hit); unit suite
  both targets + access sanitizer; tokenizer/chat-template exact tests; oracle
  parity (prefill logits + greedy/fixed-seed token IDs, document any BF16/FP8
  near-tie with logit margins, never hide divergences); GPU1 test server
  (`loom-serve --device=amdgpu://1 --pool_backing=elastic ...` under
  `tools/gpu-lock`) + CPU server (`--device=task --pool_backing=fixed`) smoke,
  boundary ±context/rows, streaming SSE, cancel/disconnect/recovery, tools,
  reasoning, multi-turn, concurrent sessions; benchmark decode tok/s, prefill
  tok/s, TTFT, memory (host bank, device pool peak, expert cache, spill
  traffic/hit behavior), warmup, CPU token rate; record device/pool/params/
  power cap/204 W/gpu-lock evidence in `docs/porting-notes.md` + README.
  Only run-produced numbers; no estimates presented as measurements.

**Not in this agent's core scope** (make no promises in validation as if
done; leave for follow-up beads unless the lead explicitly assigns them):
`sw-3g9.6` DFlash2/MTP speculative decoding, `sw-3g9.7` optimization pass,
`sw-3g9.8` media-hub chat/web integration, vision projector (`mmproj-*.gguf`
is not part of the package lock; deferred). Multi-GPU/TP is out of scope.
Work beads `.1`→`.5` in dependency order, close each with a comment/evidence
when its acceptance is met, and report the final status to the lead.

## Acceptance / definition of done (core `.1`–`.5`)

- `sources/qwen4-loom` clean/pushed on `stellarmuppet/qwen4-loom` main; all
  docs/README/porting-notes/card/tests in repo; no weights/tokenizers tracked.
- Native FP8 checkpoint used directly (E4M3FN + F32 scales; no requantization/
  repack); host expert bank + MRU GPU expert cache + spill/commit behavior and
  PLE file-window paging validated with tests; `prepare.host_parameter`/Loom
  APIs reused where appropriate (no Loom fork changes without lead approval).
- Compile 0 warnings/errors both targets + control roots; unit/sanitizer/
  smoke/boundary/cancel/tools/reasoning/parity pass on gfx11 GPU1 and CPU
  (`task`/`x86:avx2`); CPU outputs match GPU within documented tolerance.
- Benchmarks on GPU 1 single-card under `tools/gpu-lock`, 204 W cap,
  concurrency 1, clean preflight documented; memory/expert-cache/warmup
  recorded.
- `docs/porting-notes.md` dated validation record with commits, commands,
  targets, pool/options, numbers, caveats, and remaining limits; README
  complete; `sw-3g9.1`–`.5` closed with evidence comments; handoff summary to
  lead.

If you hit an upstream Loom capability gap, record the exact error/API and
ask the lead rather than changing `hrx-system` or inventing a fork endpoint.
Prefer boring, exact, portable C++ kernels first; optimize only after the
validation gate passes.
