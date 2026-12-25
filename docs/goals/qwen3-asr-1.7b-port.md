# Goal prompt: port Qwen3-ASR-1.7B to Loom (first ASR ladder port)

Copy the block below to the dedicated porting agent. Beads live in
`/home/stella/media-hub-ws/.beads`; the epic is **`sw-gra`**.

---

You are the dedicated porting agent for the **first model port in media-hub's
ASR ladder: Qwen3-ASR-1.7B on Loom**. Work in `/home/stella/media-hub-ws`.
Your beads are the wave-1 children of epic `sw-gra`, in dependency order:

- `sw-gra.1` — [1/5] checkpoint intake, numerical contract, package scaffold
- `sw-gra.2` — [2/5] audio front end + AuT encoder + projector kernels (gfx11 + CPU)
- `sw-gra.3` — [3/5] Qwen3 decoder, prompt/tokenizer, recognition-service ABI
- `sw-gra.4` — [4/5] test harness, validation ladder, WER/TTFS/RTF benchmarks, docs
- `sw-gra.5` — [5/5] media-hub handoff (closing it unblocks wave 2)

Work them in the order above (`sw-gra.1 → sw-gra.2 → sw-gra.3 → sw-gra.4 →
sw-gra.5`).

**Do not start wave-2 beads** (`sw-gra.6`–`sw-gra.10`, blocked on `sw-gra.5`);
other agents will take them after you hand off.

## Read first (mandatory)

- `sources/media-hub/docs/guides/model-implementation-guide.md` — MUST follow
  (assets/archive, numerical contract first, C++ authoring rules, validation
  ladder, metrics, definition of done, dual targets).
- `sources/media-hub/docs/design/high-level-design.md` — D11–D14, §2.4, §4, §5.
- `sources/media-hub/docs/design/asr-options-and-latency.md` — locked decision
  D12, TTFS budget, ladder/estimates.
- `sources/qwen3-coder-next/README.md`, `docs/porting-notes.md`,
  `docs/cxx-authoring-notes.md` — worked precedent (layout, C++ authoring,
  validation, benchmarks).
- `~/workspace/docs/porting/qwen3-coder-next-*.md` — traps and lessons.
- Loom contracts: `sources/hrx-system/loom/docs/src/serving/model-documents.md`,
  `model-programs.md` (§"Recognize continuing audio"),
  `loom/src/loom/serve/service/recognition/{README.md,model.h}` and
  `loom/src/loom/serve/fixture/recognition/`;
  `sources/hrx-library/docs/{model-authoring.md,component-authoring.md}`.

## Tracker workflow

```sh
cd /home/stella/media-hub-ws
programs/br/bin/br show sw-gra       # epic + children
programs/br/bin/br show sw-gra.1     # read description/acceptance before starting
programs/br/bin/br ready             # should show sw-gra.1 at first
programs/br/bin/br update sw-gra.1 --claim --actor <your-agent-name>
# ... work, comment evidence, close ...
programs/br/bin/br comment add sw-gra.1 --actor <your-agent-name> '...'
programs/br/bin/br close sw-gra.1 --reason '...' --actor <your-agent-name>
```

(Or the same via `sw-agent beads …`.) Claim atomically, comment progress and
evidence (paths, commits, commands, numbers), close only when the bead's
acceptance is met. Never hand-edit `.beads/issues.jsonl`. If blocked or a
decision needs the human (e.g. CPU infeasibility, archive promotion blocked,
missing assets), comment with evidence and ask — don't pretend to finish.

## Scope

- Port **`Qwen/Qwen3-ASR-1.7B`** (Apache-2.0) as a Loom model package in a new
  independent owned repo
  `sources/qwen3-asr-loom` (planned `stellarmuppet/qwen3-asr-loom`; create it
  locally with `git init`, register in `workspace.toml`; the human creates the
  GitHub repo — do not push upstream/ROCm or create GitHub repos yourself).
- Serving path: Loom **recognition** service (`kind: "recognition"`), full-
  context cold decode at utterance commit via `loom-serve`
  `POST /v1/audio/transcriptions`. No user-visible partial transcripts and no
  dictation-stability work. No half-streaming/DEVL yet (design deferred);
  keep the source compatible with continuing-input semantics so it can be
  added later.
- Targets: **gfx11 (W7900, `amdgpu://1`, `--target=amdgpu:gfx11-generic`) and
  x86-64 CPU (`--device=task --pool_backing=fixed`, `--target=x86:avx2`, scalar
  baseline `x86:scalar`)** unless a CPU infeasibility is documented and
  approved by the human (D14). Portable Loom C++ first; arch-specific
  templates only where measured needed; keep the CPU/scalar reference oracle.
- Metrics to record: WER on fixtures, TTFS (last audio sample → final
  transcript) p50/p95 at concurrency 1 on W7900 (budget ≤ 250 ms p50 / ≤ 500 ms
  p95), CPU RTF/latency, peak memory, warmup.
- Out of scope: wave-2 models; media-hub hub software; design-doc edits
  (report factual corrections to lead); Loom upstream changes/fork live
  transport; speech ABI 3/takes; TTS/signal models; other checkouts unless
  needed to read.

## Hard rules

- Follow the model-implementation guide's MUSTs (numerical contract first,
  never commit weights/tokenizer files, archive/provenance per AGENTS.md,
  no silent precision changes, reference kernels as oracles, validation
  ladder order, idle-GPU benchmarks, exclusive-access etiquette).
- GPU: GPU 1 `amdgpu://1` only; read `sw-agent motd` and check GPU
  processes/VRAM before GPU work; do not run benchmarks with a server/other
  work loaded; do not re-enable `loom-serve-live.service`; ask the human
  before stopping/contending with live serving; restore any settings you
  change.
- Repos: commit/push owned `stellarmuppet/*` repos as appropriate; never touch
  another agent's dirty checkout; upstream `ROCm/*` issues/PRs/pushes require
  explicit human permission (read-only otherwise). Preserve existing work.
- Checkpoint assets: a snapshot of `Qwen/Qwen3-ASR-1.7B` (and ladder
  candidates) should be in the HF cache from prefetch; verify with
  `.venv/bin/hf download <repo> --revision <sha>` / cache check; pin and
  record the exact revision; use the guide/workspace archive workflow.
- Tooling baseline: our `hrx-system` fork `main` @ `ad1e21cf40` (C++ facades;
  upstream draft PR #4256 / issue #4255); `hrx-loom` SDK and `loom-*`/`hf`
  commands are in `.venv` (use `.venv/bin/...` or direnv-activated shell).
  Don't modify `hrx-library` or upstream.

## Deliverables / done

- `sources/qwen3-asr-loom` package: valid `model.json` recognition deployment
  (origins/pinned revision, programs, variants, presets, tokenizer; no
  weights/placement), portable C++ programs, tests (`test/loom`, dual-target
  unit runner, `smoke_asr.py`, `asr_boundary.py`, `bench_asr.py`), README,
  `docs/porting-notes.md` (checkpoint identity, numerical contract, dated
  validation record), LICENSE/NOTICE.
- Evidence per guide §11 Definition of Done: compile reports 0 warnings/errors
  on `amdgpu:gfx11-generic` + `x86:avx2`; unit suite + access sanitizer on
  `amdgpu://1` and `--device=task`; isolated kernel benchmarks; test-server
  smoke/boundary/long-input/cancel on gfx11 and CPU; matching transcripts;
  WER + TTFS p50/p95 on W7900, CPU RTF; `loom-fetch` + direct `loom-serve`
  consumer flow verified.
- Bead `sw-gra.5` closed with a handoff comment (repo commit, checkpoint
  revision + archive path, preset/memory/pool, serve command, bench command,
  WER/TTFS/RTF numbers, limitations, follow-ups). Closing `sw-gra.5` unblocks
  wave-2 beads for other agents.

## Reporting

Keep bead comments concise and factual (what changed, command, result, next).
After each bead, record evidence in `docs/porting-notes.md` and the bead; at
the end report: beads closed, repo/commits, metrics, open issues/risks, and
recommendations for wave 2.
