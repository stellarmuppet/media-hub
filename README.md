# media-hub

Agent media hub for managing audio, ASR, and TTS streams, built on top of
[HRX / Loom](https://github.com/ROCm/hrx-system) (via the `stellarmuppet/hrx-system`
fork).

Status: early setup and design. The repository is intentionally light on
dependencies and is being developed analysis/design first.

## Workspace

Development happens in the `media-hub-ws` workspace:

- `sources/hrx-system` — HRX/Loom checkout (our fork; upstream stays read-only)
- `sources/hrx-library` — Loom model library reference (speech/recognition packages)
- This repository — the media hub software itself

See the workspace `docs/` and `AGENTS.md` for setup, GPU allocation, asset
archiving, and beads workflow.
