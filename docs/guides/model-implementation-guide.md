# media-hub model-implementation guide (Loom audio/speech ports)

Status: **required reading** for any agent porting or adapting a model for
media-hub (v0: **Qwen3-ASR-1.7B** on the W7900). This guide is normative:
**MUST / MUST NOT / SHOULD / MAY** are used deliberately. It distills the
[Qwen3-Coder-Next port](https://github.com/stellarmuppet/qwen3-coder-next)
(our last port on this system), the porting notes in `~/workspace/docs/porting/`,
and Loom's own authoring/serving documentation. When this guide and the Loom
serving contracts disagree, the Loom contract wins; when it and media-hub
design decisions disagree, the design docs win — and you update this guide.

## 1. Read first

| What | Where |
| --- | --- |
| media-hub design, decisions D11–D13, §2.4, §3.4–3.5, §4, §5 | [`../design/high-level-design.md`](../design/high-level-design.md) |
| ASR decision, TTFS budget, W7900 estimates | [`../design/asr-options-and-latency.md`](../design/asr-options-and-latency.md) |
| What `loom-serve` exposes; upstream WIP inventory (refresh before touching Loom) | [`../analysis/loom-audio-serving-surface.md`](../analysis/loom-audio-serving-surface.md), [`../analysis/loom-upstream-wip-inventory.md`](../analysis/loom-upstream-wip-inventory.md) |
| The worked precedent (repo) | `sources/qwen3-coder-next/README.md`, `docs/porting-notes.md`, `docs/cxx-authoring-notes.md`, `model.json`, `program/`, `motif/`, `test/` |
| Cross-session lessons (workspace) | `~/workspace/docs/porting/qwen3-coder-next-bringup.md`, `…-implementation-notes.md`, `…-cxx-type-disjoint-findings.md`; `~/workspace/gpus.md`, `loom-serving.md`, `models.md`, `live.md` |
| Loom model/serving contract | `sources/hrx-system/loom/docs/src/serving/model-documents.md`, `model-programs.md` (§"Stream speech with independent requests", §"Recognize continuing audio"), `http-profiles.md` (§"Audio transcription"), `workflows/fetch-and-serve.md`, `workflows/live-model-development.md`, `workflows/observe-model-server.md` |
| Loom authoring rules | `sources/hrx-library/docs/model-authoring.md`, `component-authoring.md`, `CONTRIBUTING.md`; `sources/hrx-system/loom/AGENTS.md`, `loom/docs/src/guide/*` |
| Audio service references | `sources/hrx-system/loom/src/loom/serve/service/recognition/{README.md,model.h}`, `…/speech/{README.md,model.h}`; fixtures `loom/src/loom/serve/fixture/{recognition,speech,decision}`; `sources/hrx-library/model/{moonshine-ai/moonshine-streaming-tiny,kyutai/pocket-tts}/{OVERVIEW.md,model.json,README.md}` |
| Workspace policy | `AGENTS.md` (archive, GPU allocation, beads, upstream permission), `skills/add-repository/SKILL.md` |

## 2. Scope and target for v0

- **Port target (locked, D12):** `Qwen/Qwen3-ASR-1.7B` (Apache-2.0) — Qwen3-1.7B
  decoder + 300M AuT audio encoder + projector; 52 languages/dialects, language
  ID; 128-dim Fbank downsampled 8× to 12.5 Hz; dynamic 1–8 s attention windows.
  Confirm every fact against the checkpoint `config.json`, tokenizer,
  preprocessor config, and upstream modeling code before writing code (see §5).
- **Path:** "engine A" — `loom-serve`'s **recognition** service, driven by the
  hub through finite `POST /v1/audio/transcriptions` (one utterance at a time,
  full-context decode at commit). The model package itself MUST stay
  host-agnostic and upstream-compatible so a dedicated audio inference host
  (design §3.5, D13) or upstream continuing/realtime transport can host the
  same package later.
- **Targets (D14): both gfx11 and x86-64 CPU.** The port MUST compile and pass
  correctness on **gfx11 (W7900 media card, `amdgpu://0`, compile
  `--target=amdgpu:gfx11-generic`) AND x86-64 CPU (`--device=task`,
  `--pool_backing=fixed`, compile `--target=x86:avx2`; scalar baseline
  `x86:scalar`)** unless a specific infeasibility is documented and approved
  (§6.4). Write portable Loom code first; isolate architecture-specific
  templates/paths only where measurements require them, and keep the CPU path
  as the scalar/reference oracle. Performance budgets (§2) apply to the
  W7900; CPU correctness is required and its RTF/latency is reported, not
  held to the TTFS target.
- **Metrics that matter:** WER on our fixture set and **TTFS** = last audio
  sample → final transcript text available. Budget target on the W7900:
  **≤ 250 ms p50 / ≤ 500 ms p95** at concurrency 1 (validate; see
  `asr-options-and-latency.md`). No user-visible partial transcripts, no
  dictation flicker metrics.
- **Deferred:** half-streaming (cached encoder blocks + decoder KV via a
  continuing-audio path; keep the model able to support it later, don't spend
  v0 on it), Confucius4-R2T2 checkpoint variant, Qwen3-ForcedAligner-0.6B,
  turn-aware LoRA, other ASR/TTS candidates, Vulkan/SPIR-V and RX 9070.
- **Do not build** competing Loom voice transports or depend on unlanded
  upstream audio ABI 3 / takes / realtime drafts (`#4230/#4240/#4241/#2056`;
  `#2132` is design-blocked). Refresh the WIP inventory first.

## 3. Hardware, workspace, and access rules

- **Device allocation (2026-12-27, user):**
  - **GPU 1** (`amdgpu://1` / `rdna://1`, PCI `0000:4c:00.0`, DRM `card0`;
    "Card1") is the primary compute card, dedicated to the **primary LLM
    (Qwen4)**. LLM ports/serving use `--device=amdgpu://1`, constrained to that
    card, under `gpu-lock`.
  - **GPU 0** (`amdgpu://0` / `rdna://0`, PCI `0000:23:00.0`, DRM `card1`;
    "Card0"/display card) hosts the desktop and **media models** (ASR, TTS,
    speech, etc.). **Media model ports, tests, and serving target
    `--device=amdgpu://0`** and do **not** take `gpu-lock`; never run media
    workloads on GPU 1. Target string is still `amdgpu:gfx11-generic`.
  - Numbering trap: the Loom/amdgpu index and the Linux DRM card index are
    reversed on this host. Verify via `tools/gpu-lock status` and
    `~/workspace/gpus.md`; read/ack `sw-agent motd` before GPU work and check
    running processes/VRAM.
- **Exclusive access:** media models share GPU 0 with the desktop, so treat
  GPU 0 timings as display-noisy and avoid running multiple media GPU servers
  or benchmark sweeps at once on the same card. Do not run microbenchmarks
  while a model server or other GPU work is loaded — results are invalid.
  Extended porting/optimization likely needs the machine to yourself: ask the
  human before stopping/contending with live serving. Do not re-enable
  `loom-serve-live.service` from this workspace.
- **GPU 1 lock (primary LLM only):** wrap every functional or performance
  activity that uses **GPU 1** (`amdgpu://1`, the primary LLM card) in
  `tools/gpu-lock run --owner <agent> --bead <id> --mode functional|benchmark -- <CMD...>`
  (on `PATH` as `gpu-lock`; see `/home/stella/media-hub-ws/docs/gpu-lock.md`).
  Wrap the entire GPU lifecycle (server start + wait ready + tests/bench +
  cleanup) in one invocation; the lock is a kernel `flock` inherited by the
  wrapped process and releases automatically on exit, crash, or `kill -9`
  (no manual unlock). `gpu-lock status` / `preflight` show holder, GPU 1
  VRAM/busy, GPU 0 display/media state, and Loom processes; `--mode benchmark`
  refuses a busy GPU 1 unless `--allow-busy`. **Media work on GPU 0 does not
  use `gpu-lock`** and is ignored by GPU 1 preflight when it explicitly passes
  `--device=amdgpu://0`. CPU-only `--device=task` work, compiles, and docs do
  not take the GPU lock; keep CPU work outside so agents can overlap. Never
  bypass the lock or point it elsewhere.
- **Board limits:** keep whatever power cap and kernel parameters are in effect
  on the dev host (the qwen port ran under an intentional 204 W per-card cap,
  `amdgpu.gttsize=92160 ttm.pages_limit=23592960`, `amdgpu.runpm=0`) and
  restore anything you change. Raised GTT and TTM are only needed when a
  model's host bank requires it; get explicit approval.
- **Repos:** put a model port in its own owned repo `stellarmuppet/<name>`
  cloned under `sources/<name>` (register it in `workspace.toml` with
  `skills/add-repository`). `sources/hrx-system` is our fork (C++ facades):
  edit only when needed, keep fork deltas small. `sources/hrx-library` and all
  `ROCm/*` remotes are read-only: issues/branches/PRs/pushes upstream require
  explicit human permission. Never touch another agent's checkout/worktree.
- **Beads:** create/claim a bead in the workspace tracker (`.beads/`, use
  `sw-agent beads …` / `programs/br/bin/br`); comment progress and evidence;
  never hand-edit `issues.jsonl`. Do not commit other dirty work.
- **Weights:** MUST NOT be committed or put in Bazel inputs/build cache. Keep
  them in git-ignored dirs (`cache/`, `checkpoints/`, `scratch/`) linked to the
  read-only archive origin.

## 4. Assets, provenance, and licensing

1. **Pin and record identity.** Checkpoint repo + revision + config summary +
   shard count/bytes go into the package's `docs/porting-notes.md`
   ("Checkpoint identity"). Do not disturb an in-flight download or delete/
   reset an HF cache (qwen lesson).
2. **Fetch:** `hf download <repo> --revision <sha>` (cache-only; verify with
   `hf cache verify … --fail-on-missing-files` or checksums). Keep a `refs/main`
   snapshot entry if pruning. Model card origins use `kind: "hf"` plus the
   pinned revision.
3. **Archive (machine policy — follow `/archive/README.md` + `AGENTS.md`):**
   stage under `/archive/staging/` → verify checksums → promote to
   `/archive/checkpoints/<source>/<owner>/<repo>/<revision>/` → `chmod -R a-w`
   + verify no write bits → append a record to `/archive/manifests/assets.jsonl`
   + checksums under `/archive/manifests/checksums/`. `/archive` is the durable
   read-only origin; copy/symlink a verified local copy (NVMe) into
   `checkpoints/` for serving (warmup is disk-bound otherwise). Never
   substitute third-party quants for the archived originals.
4. **Card and lock:** `model.json` carries origins/programs/services/variants/
   presets; no placement, no weights. Asset lock (`model.json.lock`, v2,
   `scope: assets`) is refreshed with `loom-fetch --update-lock --all-variants`
   (or variant subset). Program/source edits are versioned by Git and do not
   need lock updates. Development experiments may use `--no-lock`/`--origin`.
5. **License/NOTICE:** keep upstream license texts and `NOTICE`; files adapted
   from `hrx-library` retain their upstream SPDX headers (MIT) while new files
   use the package's Apache-2.0 header. README states upstream checkpoint
   license and attribution. Record license/provenance in workspace docs and
   the bead.
6. **Local serving card:** `loom-fetch <model-card-url-or-path> --preset <p>
   --output <dir>` materializes a relocatable card + weights; `--dry-run`
   previews. Serving materializes on first load if the card is direct.

## 5. Phase 1 — understand the model, write the numerical contract

Before writing kernels, read the checkpoint's `config.json`, shard index,
preprocessor/tokenizer files, and upstream modeling code (HF Transformers,
vLLM, llama.cpp, etc.). Write `docs/porting-notes.md` with:

- **Checkpoint identity** (repo, revision, architecture, layers, hidden size,
  vocab, shard count/bytes, base model).
- **Numerical contract per component** — every convention pinned down and
  checked, never inherited from a sibling port:
  - audio front end: sample rate, channels, window/hop, Fbank/mel bins,
    normalization, padding/frame count rounding, feature dtype;
  - audio encoder: conv/downsample geometry, attention windows (and whether
    streaming/offline differ), normalization convention (`+1` centered vs
    plain), positional encoding, layer order, residual scaling;
  - projector and decoder prompt: token layout, audio token rate,
    language-ID/timestamps, prompt template, EOS, greedy vs temperature;
  - decoder: layer types, attention/RoPE (full vs partial, pairing, theta),
    gating, MLP/MoE routing/top-k normalization, norm convention;
  - weight/activation dtypes and quantization: block sizes, scale granularity
    and multiplier vs divisor, BF16 exclusions matching checkpoint
    `modules_to_not_convert`, accumulation order and output rounding;
  - tokenizer/template: exact tokenizer files, special tokens, how the chat
    template is realized (direct C++ is preferred over generated IR; verify
    byte-for-byte against the publisher template with a Python oracle).
- **Deviations / unsupported behavior** (e.g. non-thinking only, no
  diarization, max audio length, no word timestamps unless implemented).
- **Remaining limits** (hardware requirements, memory, warmup, known numeric
  tradeoffs).

Rule from the qwen port: *"Do not silently treat dense projections as BF16;
changing weight/activation precision changes outputs."* Keep native checkpoint
precision unless a validated, documented decision says otherwise (see §6,
quantization).

## 6. Phase 2 — package design and authoring

### 6.1 Layout (independent owned repo; mirror the qwen port)

```text
model.json                  portable card (schema v1): origins, programs, services, variants, presets
model.json.lock             asset lock (v2 scope assets), generated; not for program edits
README.md                   overview, layout, requirements/toolchain baseline, serving, tests,
                            benchmarks + caveats, known limits, attribution/license
NOTICE, LICENSE
docs/porting-notes.md       canonical numerical contract, kernel design, validation record, limits
docs/cxx-authoring-notes.md (if C++ authoring is used) tooling findings, A/B, legibility notes
program/model/              model kernels: config, layout, weights(.loom), model.h, model_math.h, prepare, ...
program/service/<name>/     service-ABI glue for the chosen kind (for ASR: recognition)
motif/                      shared target-neutral patterns adapted from hrx-library, with headers/provenance
test/loom/*.loom            check.case kernel unit tests
test/run_loom_unit.py       import/link/run unit suite, one GPU process at a time
test/smoke_*.py             stdlib-only live-server smoke checks
test/*_boundary.py          live-server boundary/edge regression checks
.gitignore                  weights, tokenizer files, scratch/, served/, *.loombc, ...
```

- **Model card:** service kind/version MUST be explicit; for the ASR port use
  the `recognition` service kind (see `model-documents.md#recognition-and-activity-definitions`
  and `model-programs.md#recognize-continuing-audio`; reference fixture
  `loom/src/loom/serve/fixture/recognition` and `service/recognition/model.h`).
  Recognition declares input sample rate/channels, bounded input credit,
  maximum recording length, supported event types, event count/byte bounds,
  persistent request storage and numerical batch capacity. Native requests
  select `transcript` and/or `activity`; HTTP transcription selects
  transcripts. No placement in the card (deployment chooses device/pool);
  presets carry `execution` capacities + an example `request`.
- **If publishing into `hrx-library` later:** follow its model-authoring
  conventions (`model/<publisher>/<model>/`, `OVERVIEW.md`, Bazel
  `loom_library`/`loom_model`, `dev.py model-card --check|--fix`); an
  independent package may use the SDK format and public build rules without
  that layout.

### 6.2 Author in Loom C++ by default; Loom IR where it is the right tool

Follow `qwen3-coder-next/docs/cxx-authoring-notes.md`. The toolchain baseline
is our `stellarmuppet/hrx-system` fork (`main` @ `ad1e21cf40`, upstream
`ca2bea57ff` + C++ facades; upstream draft PR #4256 / issue #4255). Rebuild the
SDK wheel/venv/staged server after any compiler-facing fork commit.

**C++ authoring rules (MUST/SHOULD):**

- Use typed C++ programs (`*.cxx`) imported through `loom-import-cxx`; keep
  model contracts in headers (`model.h`, `model_math.h`, `service.h`), use
  template families instead of copy-pasted shape kernels, and record structs
  instead of SSA tuples.
- C++ ordinary typed loads/stores automatically carry `type_disjoint`; use
  `may_alias` only when aliasing is real. Hand-authored Loom has no automatic
  promise — add `<type_disjoint>` to hot typed loads/stores (see
  `qwen3-coder-next-cxx-type-disjoint-findings.md`; toggling it reproduced the
  full occupancy delta: `expert_gate_up` 62%→100%, `expert_down` 75%→100%).
- **Keep config definitions and config-reading providers in separate
  translation units.** In qwen, a same-TU provider constant-folded the default
  `retained=128`, ignoring the card override (`256`) and causing a device
  fault. Test every card-overridable config value at runtime.
- Declare effects explicitly: `[[loom::pure]]`, `[[loom::readonly]]` on
  declarations and definitions/template families; use
  `loom::target::execution::unit_count()` for grid sizing; use
  `[[loom::symbol("…")]]` for deliberate Loom-name bindings.
- **Runtime-count dispatch goes inside kernels**, not as `scf.if` around
  `kernel.launch` in the command graph (`view.load is not representable in a
  portable command schedule`). Static/unrolled layer-dependent branches work.
- **`index.assume`/`loom::assume` ranges must hold even on inactive
  branches** — select a safe index (`tok0`) before the `assume`.
- Explicit scheduling (`unroll`/`recurrence`) is accepted only on nonwrapping
  counted loops; express runtime-step loops as unit-step iteration counts with
  literal bounds. A plain runtime-step `for` becomes `scf.while`; check hot
  kernels individually for any regression.
- `loom-export-cxx` is **not** a one-shot converter (it rejects attributes such
  as `effect_contract` and template declarations); transliterate manually at
  source level. C++ is still verbose around casts/buffer views; Loom IR remains
  clearer for packed/bit-level work and exact target-low instruction work.
- Keep `weights.loom` (runtime parameter-policy loader consumes Loom
  source/bytecode, not C++) and a large `decode.loom`-style command program in
  IR until a shared kernel/config declaration pattern exists. Prefer direct
  template-specific C++ for large generated prompt/control IR with byte-for-
  byte tests.
- Preserve numeric contract: same accumulation order (per-token F32 over K
  blocks × scales), same rounding, same scale granularity. Keep reference
  kernels (e.g. original BF16/1-token) in-tree as differential oracles.
- Weight layout: bind immutable checkpoint banks with `prepare.host_parameter`
  if host paging is needed; widen scales once at bank build only when needed;
  never repack per token. For dense audio models, bind resident weights
  directly; verify peak pool/committed bytes.
- **Quantization is a measured decision, not a default:** validate on synthetic
  AND real activations (qwen found static K scales failed on real prefixes;
  online per-page affine K cut output L2 ~30% / logit RMSE ~50%). Keep old
  precision as oracle, compare metrics, and record the chosen scheme and its
  error numbers in `docs/porting-notes.md`. Don't quantize output/head layers
  without numeric validation.

### 6.3 Recognition-service implementation notes

- Read `model-programs.md#recognize-continuing-audio` and `recognition/model.h`.
  The recognition contract is **continuing normalized F32 PCM + explicit
  EOF**; packet boundaries never pad, finalize, or imply endpointing. Even
  though v0 drives the finite HTTP upload (whole utterance, commit at EOF),
  implement the source against the continuing-input contract so half-streaming
  and live transports can reuse the same package.
- Cold `prepare` declares stages, parameter domains, sample geometry, bounded
  input/event storage, recording limits, resident rows and batch capacity.
  Warm operations: `prepare_request` (language/prompt/temperature/selected
  outputs/immutable conditioning), `prepare_work` (bounded PCM snapshot +
  absolute sample position + EOF → compatible work or zero units), `prepare_batch`,
  `generate`, `complete` (publishes a bounded ordered packet of typed events;
  every finalized segment). Input credit returns only after execution
  retirement; slow event consumers exclude only their own request.
- Transcript events: stable request-local segment identity, increasing
  revision, covered sample interval, replacement UTF-8 text, `final` flag.
  Request completion requires all published segments finalized. Optional
  `activity` events cover positive intervals with `[0,1]` probabilities and
  must partition the acknowledged prefix without gaps/overlap. Don't invent
  diarization/alignment that the model doesn't provide.
- Model-owned state: Fbank/convolution history, encoder state, decoder cache,
  tokenizer state, sample clock. v0 is full-context at commit; keep the audio
  encoder output cacheable (prefix of encoded blocks) and the decoder KV
  prefillable per audio blocks so half-streaming is a later host/source
  optimization rather than a rewrite (do not claim it now).
- Tokenizer: output decoding follows the card's tokenizer role
  (`huggingface-json`), not filenames; `prepare_request` validates
  language/prompt/temperature and rejects what it can't implement.

### 6.4 Architecture portability: gfx11 + CPU by default

The dual-target requirement is deliberate: it keeps the model generic and
makes the CPU path a living reference oracle for GPU numerics.

- **Generic first.** Express model math in portable Loom C++ (vector ops,
  loops, views, templates) and query target facts where behavior depends on
  the device (`loom::target::execution::unit_count()`, target profiles) rather
  than assuming gfx11 thread/wave/occupancy properties. Shared paths MUST NOT
  contain inline target-low assembly or AMDGPU-only descriptor tricks.
- **Architecture-specific only where needed.** When a kernel needs gfx11 tuning
  (workgroup shape, occupancy cliffs, subgroup reductions, vector width), put
  it behind a clearly named template/helper/profile and keep a portable
  fallback. x86-64 CPU paths (`x86:avx2`/`x86:scalar`) may use vector
  templates for speed, but the scalar/portable path MUST remain buildable and
  correct so it can serve as the differential oracle.
- **Same contract everywhere.** Both targets preserve the numerical contract
  (§5): precision, accumulation order, rounding, layout. Tests assert the same
  exact/reference values on both devices; GPU vectorized/tiled paths are
  validated differentially against the portable/scalar reference.
- **CPU build/run basics.** Compile kernels with `--target=x86:avx2` (and
  `x86:scalar` for the baseline); run kernel tests with `--device=task`; serve
  with `loom-serve --device=task --pool_backing=fixed --model=model.json
  --preset=<preset>` (CPU kernels share the task executor; `--workers` sizes
  it). CPU timing/RTF and memory are recorded; do not assume GPU pool/kernel
  settings carry over (use whatever pool/memory budget is appropriate, e.g.
  `--pool_backing=fixed`).
- **Feasibility escape hatch (MUST be explicit).** If a kernel or modality
  genuinely cannot be supported on CPU within reasonable effort (missing Loom
  lowering, unsupported op, impractical runtime), do NOT silently drop it:
  record what fails (compiler error/measurement), which kernels are affected,
  the proposed alternative, and your estimate in `docs/porting-notes.md`, and
  comment on the bead for a human decision. A control-only CPU path is not
  "CPU supported" unless approved. Decided exceptions are recorded in the
  porting notes and README (known limits).
- **CI utility.** CPU kernel tests and CPU `loom-serve` smoke checks can run
  without the GPU; keep them scripted (`test/run_loom_unit.py --device=task`,
  smoke scripts against a `--device=task` server) so regressions are caught
  early. media-hub's CI conformance uses Loom's deterministic CPU fixtures
  (`loom/src/loom/serve/fixture/{recognition,speech,decision}`) and does not
  require the ported weights.

## 7. Validation ladder (MUST run in order; evidence in porting-notes)

The qwen lesson: "test exact expected values and guard rows, not just runs".

1. **Static/compile:** every root compiles for `amdgpu:gfx11-generic` **and**
   the x86-64 CPU target (`x86:avx2`, plus `x86:scalar` baseline where
   feasible); control roots compile for `vm:core`; card imports cleanly;
   compile reports show **0 warnings / 0 errors** for both targets. Inspect
   compile reports (VGPR/SGPR/occupancy/code size) before/after changes.
2. **Kernel unit suite (both targets):** run the suite on `amdgpu://0` **and**
   `--device=task`. `check.case` tests per kernel group:
   exact numerics (`check.expect.bitwise`) against reference/oracle, fused vs
   sequential bitwise equality, differential tests vs original kernels,
   layout/cache/sealing roundtrips, full-capacity + guard rows + tail guards
   (one-past-end), boundary/degenerate shapes, config overrides honored.
   Self-contained harness (`test/run_loom_unit.py`-style) with per-test config
   overrides (small pools), one GPU process at a time, pause between processes.
   Run `--sanitizer=access` on changed suites. CPU `task`-device fixtures for
   host/control logic where practical.
3. **Isolated kernel benchmarks:** `loom-benchmark --measure=dispatch_complete`
   with production-shape configs on an idle GPU (batch-32, ≥50 samples),
   median/p50 before/after; verify no occupancy regression; don't benchmark
   while any server is resident.
4. **Full model on a test server (GPU and CPU):** serve `model.json
   --preset=…` with `amdgpu://0`, record warmup time (disk-bound; minutes are
   normal for big host banks), check `/v1/status` (`registration: ready`,
   `parameters.primary.phase: ready`, `host_bytes`/`reserved_bytes`/pool
   committed+peak). Run a stdlib-only `smoke_*.py` (correct outputs on known
   audio fixtures; negative/edge cases; concurrency rows if supported) and
   `*_boundary.py` (just-below/at/above capacity + post-request health; a
   wrong reduction stride once produced a `'!'` completion at capacity and
   poisoned later requests). Include a long-input/chunked case. For v0 ASR:
   known transcripts, empty/silence, max-length and over-limit rejection.
   **Repeat smoke on the CPU engine** (`loom-serve --device=task
   --pool_backing=fixed --model=model.json --preset=<preset>`); outputs must
   match gfx11 within the documented tolerance; record CPU latency/RTF and
   memory.
5. **Quality + latency on W7900 (concurrency 1), plus CPU RTF:** WER against
   reference transcripts on a fixture set covering short quips (2 s), typical
   questions (5–10 s), long utterances (20 s), sideband-mic audio and
   distractors — evaluated on both targets (quality must match); TTFS p50/p95
   per length bucket (last audio sample → final transcript) on the W7900, cold
   and warm; record peak host/device memory and CPU RTF/latency. The media-hub bench lives in the hub
   (`models bench asr` when available); until then commit the script in the
   model repo and note the command. Compare against the Moonshine bring-up
   baseline and the `asr-options-and-latency.md` budget.
6. **Record:** append a dated validation section to `docs/porting-notes.md`
   with commits, targets (gfx11 + CPU), pool, kernel params, power cap, kernel
   counts/tests, smoke/boundary results for both targets, WER/TTFS numbers, CPU
   RTF, memory, warmup, and caveats (including any approved target exception).
   Re-run smoke/boundary on the promoted/live deployment. "Ran without error"
   is not correctness evidence.

Templates (adapt names to the package; qwen uses `smoke_chat.py` /
`prefill_boundary.py`):

```sh
# compile check + report (per root; qwen example)
loom-compile <module> --target=amdgpu:gfx11-generic --root=@<kernel> \
  --config=... --format=amdgpu-hsaco --compile-report=summary --compile-report-output=report.json
loom-compile <module> --target=x86:avx2 --root=@<kernel> \
  --config=... --compile-report=summary --compile-report-output=report-cpu.json
# kernel unit suite (links sources -> ignored bytecode libs; one GPU process at a time)
python3 test/run_loom_unit.py --device=amdgpu://0
python3 test/run_loom_unit.py --device=task          # CPU target (same tests)
# isolated kernel benchmark
loom-benchmark --device=amdgpu://0 --measure=dispatch_complete --benchmark=@<bench> --batch-size=32 --max-batches=50
# test server
loom-serve --device=amdgpu://0 --pool_backing=elastic --memory_bytes=<N>gib \
  --model=model.json --preset=<preset> --listen=127.0.0.1:18080
# live checks
python3 test/smoke_<kind>.py --url http://127.0.0.1:18080
python3 test/<kind>_boundary.py --url http://127.0.0.1:18080
# CPU engine smoke
loom-serve --device=task --pool_backing=fixed --model=model.json --preset=<preset> --listen=127.0.0.1:18081
python3 test/smoke_<kind>.py --url http://127.0.0.1:18081
```

For an official-library-style package (Bazel), use the hrx-library flow
instead: `python dev.py setup --sdk`; `bazelisk build //model/...:source
//model/...:archive`; `bazelisk test --config=asan --config=amdgpu
//model/.../program/... //model/.../test/...`; `python dev.py model-card
--check|--fix`; full-model checks with `loom-fetch`-provisioned assets.

## 8. Performance and benchmark protocol

- No benchmark while the GPU is loaded (server, training, another agent);
  confirm machine availability with the human; restore caps/settings after
  tests. Media benchmarks run on GPU 0 (`amdgpu://0`, display card) without
  `gpu-lock` (note desktop/display timing noise); primary-LLM benchmarks on
  GPU 1 use `gpu-lock --mode benchmark` (see §3 and
  `/home/stella/media-hub-ws/docs/gpu-lock.md`). Record device, lock usage (if
  any), and preflight/caveats in the validation record.
- Always report: hardware (W7900, 2 cards, 204 W cap if active), checkout
  commits (model + hrx-system), pool size/backing, preset capacities, warmup
  state, client-side vs server telemetry timing (~10% apart in qwen; use
  client-measured for user-visible claims), repeats (median/mean/max), p50 and
  p95 for latency, and WER for ASR (never a single accuracy number without
  its set).
- Measure at **concurrency 1** (our use case). Higher-stream sweeps are only
  informative if `max_sessions` allows them — qwen's 16-stream results were
  waves and explicitly excluded from published numbers.
- Isolated kernel numbers are single-dispatch, not serving numbers. Kernel
  numbers include setup+launches where stated. Any ±1–2% delta needs A/B
  repetition before you claim a win.
- Keep old (oracle) kernels for differential comparisons; record memory before
  and after optimization to prove no regressions.
- **Report gfx11 and CPU separately.** W7900 numbers are the latency target;
  CPU results (RTF, latency at concurrency 1, memory) are recorded in their
  own rows. Never blend them or trade away CPU correctness/reference-path
  availability for GPU speed.
- GPU-specific tradeoffs (register pressure, branch placement, occupancy) MUST
  be verified on the actual target card — do not generalize from another GPU
  or from synthetic data alone.

## 9. Integration with media-hub and upstream coordination

- **Role binding:** `loom-serve` exposes the deployment via `/v1/models`
  (modality/interface/limits/loom.kind); media-hub's `models` role registry maps
  `asr`/`transcribe` to it. Config lives in media-hub, not the model repo.
  `doctor` validates health/status.
- **Serving path (amended ADR-0008, 2026-12-27):** engine A — `loom-serve`
  HTTP profiles; finite ASR via `POST /v1/audio/transcriptions` (raw PCM or
  WAV; optional `language`, `prompt`, `response_format` json/text), cold
  decode at commit, remains the fallback. **Streaming audio back-plane is now
  active:** `loom-serve-voice` (`sources/loom-serve-voice`, reference server
  expected to be subsumed by upstream `loom-serve`) exposes continuing audio
  and typed transcript/activity/observation events (`loom.stream.v1` candidate,
  aligned with Loom native continuing recognition stream semantics). Earlier
  "don't ship an independent wire protocol / streaming not required" guidance
  is obsolete. Granite 470M and Qwen3-ASR-1.7B must implement **half-streaming**
  modes (continuing packets -> encoder/cached decoder state -> fast final at
  commit) while keeping the cold path; no upstream runtime fork without lead
  approval.
- **Keep packages host-agnostic and upstream-usable:** model cards and Loom
  programs are the asset; hosts (loom-serve or later a dedicated host) are
  engines. If the package needs an ABI change, check the WIP inventory first
  and keep the change additive/minimal.
- **C++ facades:** depend on the fork baseline `ad1e21cf40` (PR #4256 /
  issue #4255); if you change the fork, rebuild SDK wheel + venv + staged
  server and tell hub owners; no upstream writes without permission.
- **Observability:** expose per-request stats/timings through the service
  contract; media-hub traces attach Loom `timings` / `Loom-Request-Metrics`
  and record TTFS per turn. Don't hide state in logs; use structured statuses.
- **Handoff:** record the model repo URL, commit, preset, expected memory and
  pool settings, bench command, and known limits in the bead comment and
  `docs/porting-notes.md`; link it from the media-hub model/asset docs.

## 10. Rules distilled from the Qwen3-Coder-Next port (quick traps)

- Config definition and config-reading providers in separate TUs (constant-fold
  bug ignored card override → device fault).
- `[[loom::pure]]`/`[[loom::readonly]]` explicit on declarations and template
  families; `unit_count()` for grids; `[[loom::symbol]]` for collisions.
- Runtime-count dispatch inside kernels; `index.assume` valid even on inactive
  branches; explicit scheduling only on nonwrapping counted loops.
- `type_disjoint` is automatic in C++ typed C++, absent in hand Loom (add
  explicitly where alias stability matters); byte/char/C accesses stay
  type-universal; `may_alias` is the opt-out.
- No silent precision changes; keep F32 accumulation order/BF16 rounding;
  keep reference kernels as oracles; guard rows catch one-past-end bugs.
- Validate quantization on real activations, not only synthetic data.
- GTT **and** TTM limits are both required for large host banks; warmup from
  `/archive` is disk-bound (use a verified local copy).
- Benchmark only on an idle GPU; client-observed vs telemetry timings differ;
  don't publish wave-loaded concurrency; record power cap; restore settings.
- `loom-export-cxx` is not a converter; `weights.loom` stays IR; giant
  generated Jinja control IR should be hand-lowered direct C++ with a
  byte-for-byte oracle test.
- Never commit weights; never disturb active HF downloads; never substitute
  third-party quants; never reset/replace a checkout.
- Don't run microbenchmarks next to a live server; don't re-enable
  `loom-serve-live.service`; don't touch other agents' checkouts.
- Arch-specific paths stay isolated behind templates/profiles; portable/CPU
  reference path stays buildable and tested; no inline target-low asm in shared
  code; an infeasible CPU target is an explicit documented decision, never a
  silent omission.

## 11. Definition of done (MUST checklist)

- [ ] Bead exists, claimed, commented with evidence; no forbidden actions.
- [ ] Checkpoint pinned/verified/archived (`/archive`, read-only + manifest +
      checksums); provenance docs and `docs/porting-notes.md` checkpoint
      identity updated; license/NOTICE in place.
- [ ] Numerical contract written first (front end, encoder, projector, decoder,
      norms, positions, weight formats/precision, tokenizer/prompt) and
      verified against upstream code/checkpoint.
- [ ] Package layout + `model.json` (origins, service kind/version + interface/
      constraints, variants, presets, example request); no weights/placement;
      lock refreshed; card overrides tested at runtime.
- [ ] Programs implement the recognition contract (continuing F32 PCM, EOF,
      typed transcript/activity events, input credit, retirement); C++ authoring
      rules followed; any Loom IR kept for stated reasons.
- [ ] Compile reports 0 warnings/errors for **both** `amdgpu:gfx11-generic`
      and x86-64 CPU (`x86:avx2`, scalar baseline where feasible; control
      roots for `vm:core`); unit suite passes (exact/boundary/guard/
      differential) on `amdgpu://0` **and** `--device=task`;
      `--sanitizer=access` on changed suites.
- [ ] Architecture-specific paths isolated behind templates/profiles; CPU or
      portable reference path present and tested; any infeasibility documented
      and human-approved in `docs/porting-notes.md` + bead.
- [ ] Isolated kernel benchmarks + compile-report comparison recorded.
- [ ] Test-server smoke, boundary ±capacity, long-input, cancel/disconnect
      pass on gfx11, and smoke passes on CPU (`--device=task
      --pool_backing=fixed`) with matching outputs; `/v1/status` ready +
      memory/warmup recorded.
- [ ] WER on fixture set (short/long/sideband/distractor) on both targets,
      TTFS p50/p95 at concurrency 1 on W7900 (vs budget and Moonshine
      baseline), and CPU RTF/latency recorded.
- [ ] `docs/porting-notes.md` Validation record dated with commits, device,
      pool, config, numbers, caveats; README requirements/serving/tests/
      benchmarks/known limits/attribution complete.
- [ ] media-hub integration: role binding/config documented, request path
      verified via `/v1/audio/transcriptions`, trace/metrics attached; bead
      handoff comment includes model repo, commit, preset, memory, bench cmd.

## 12. Templates

### 12.1 `docs/porting-notes.md` skeleton

```markdown
# <Model> porting notes

## Checkpoint identity
- repo, revision, architecture, layers/hidden/vocab, shard count/bytes, base model

## Numerical contract
### Audio front end
### Audio encoder
### Projector / prompt / tokenizer
### Decoder (attention, RoPE, norms, MLP/MoE, precision/quantization)
### Optional activity / auxiliary outputs

## Package architecture
- program/motif/service layout, memory/weight placement, state layout, presets

## Optimization / quantization decisions (with A/B numbers and caveats)

## Validation record
### <date>, <commit>, <device>, <pool>, <config>
- compile report, unit checks (count), sanitizer suites
- smoke/boundary/long-input results
- WER + TTFS p50/p95 (fixture set), memory, warmup
- known caveats

## Remaining limits
```

### 12.2 Validation-record entry

```markdown
### <YYYY-MM-DD>, model @ <sha>, hrx-system @ <sha>, <device/pool/limits>
- targets: amdgpu:gfx11-generic OK (<N> kernels, 0 warn/err); x86:avx2 OK; control roots vm:core OK
- unit: <N> check.case checks pass on amdgpu://0 and task; sanitizer: <suites>
- server: registration=ready, parameters=ready; host_bytes=…; reserved=…;
  pool committed/peak=…; warmup=…
- smoke/boundary: <commands> pass; <cases>
- WER: <x%> on <fixture set>; TTFS p50/p95: <ms>/<ms> (2s/5–10s/20s buckets)
- caveats: <power cap, client timing, concurrency 1, ...>
```

### 12.3 Handoff comment (bead / PR)

```text
Model: <repo> @ <sha>; checkpoint <HF repo> @ <rev> archived <path>
Preset: <name> (<rows/context/…>), memory <N> GiB pool, host_bytes <…>
Serve: <command>
Evidence: compile <…>; unit <…>; sanitizer <…>; smoke/boundary <…>;
          WER <…>; TTFS p50/p95 <…> on W7900 concurrency 1
Known limits: <…>; docs: <links>
```
