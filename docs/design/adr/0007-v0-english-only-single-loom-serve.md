# ADR-0007: v0 is English-only; one `loom-serve` hosts all roles

- Status: accepted (2026-12-25)
- Decisions: D20 (new); serving topology clarified (D13, §2.4)

## Context

Review Part B: English-only interaction is fine for now; everything should
fit in one `loom-serve`, give or take whether a separate inference server is
needed for streaming ASR later.

## Decision

- **v0 product scope is English-only** (prompts, evaluation, conversations).
  ASR models may be multilingual internally; multilingual interaction is a
  v1 target.
- **One `loom-serve` instance on GPU 1** hosts all Loom roles (chat, TTS, ASR,
  decision, signal) on the 48 GB W7900. The static budget is comfortable
  (ASR ~4 GB, TTS ~1 GB, signal/decision ~1 GB, chat the rest). Role →
  deployment mapping lives in hub config and is validated by `doctor`.
- A separate `media-hub-infer` process is only added if a §3.5 trigger fires
  (e.g. the streaming-ASR path), and then runs alongside `loom-serve`.

## Consequences

- M2 verifies the role→deployment map and `doctor`; no multi-server
  deployment complexity in v0.
- Language work (v1) stays deferred with the smaller-machine item.
