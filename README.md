# media-hub

Agent media hub for managing audio, ASR, and TTS streams, built on top of
[HRX / Loom](https://github.com/ROCm/hrx-system) (via the `stellarmuppet/hrx-system`
fork).

Status: v0 design accepted (2026-12-25); implementation milestones are beads
under epic `sw-fr2` (M0–M6). The repository is intentionally light on
dependencies.

## Workspace

Development happens in the `media-hub-ws` workspace:

- `sources/hrx-system` — HRX/Loom checkout (our fork; upstream stays read-only)
- `sources/hrx-library` — Loom model library reference (speech/recognition packages)
- This repository — the media hub software itself

See the workspace `docs/` and `AGENTS.md` for setup, GPU allocation, asset
archiving, and beads workflow.

## Design

- [High-level design (accepted v0)](docs/design/high-level-design.md)
- [Design status and resume notes](docs/design/status.md) — living snapshot
- [v0 design ADRs](docs/design/adr/README.md) — decisions changed/added at design lock
- [Models and prior art survey](docs/design/model-and-prior-survey.md)
- [HRX / Loom audio serving surface analysis](docs/analysis/loom-audio-serving-surface.md)
- [Loom upstream WIP inventory (speech, realtime, media, serving)](docs/analysis/loom-upstream-wip-inventory.md)
- [ASR options and latency estimates (half-streaming, W7900 / RX 9070)](docs/design/asr-options-and-latency.md)

## Guides

- [Model-implementation guide](docs/guides/model-implementation-guide.md) — required process for agents porting audio/speech models (v0: Qwen3-ASR-1.7B on W7900)
- [Goal prompt: port Qwen3-ASR-1.7B to Loom](docs/goals/qwen3-asr-1.7b-port.md) — first ASR ladder port (beads `sw-gra.1`–`sw-gra.5`)
