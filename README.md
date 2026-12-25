# media-hub

Agent media hub for managing audio, ASR, and TTS streams, built on top of
[HRX / Loom](https://github.com/ROCm/hrx-system) (via the `stellarmuppet/hrx-system`
fork).

Status: v0 design accepted (2026-12-25); implementation milestones are beads
under epic `sw-fr2` (M0–M6). **M0 Foundations landed**: Rust workspace,
protocol types, Unix-socket JSON-RPC daemon/CLI, config, event log, doctor
(audio/signal/models/session/agents subsystems are stubs). The repository is
intentionally light on dependencies (`tokio`, `serde`, `toml`, `clap`,
`tracing`, `thiserror`; no HTTP/audio crates yet).

## Quick start (M0)

```sh
# from the workspace root; uses the workspace-local Rust toolchain wrappers
cd sources/media-hub
./scripts/ci.sh                       # fmt + clippy -D warnings + tests (offline)

# run the daemon against a throwaway config
export PATH=/home/stella/media-hub-ws/programs/bin:$PATH
export CARGO_TARGET_DIR=/home/stella/media-hub-ws/build/media-hub
cargo build
target_bin=$CARGO_TARGET_DIR/debug/media-hub
$target_bin serve &                   # uses $XDG_CONFIG_HOME/media-hub/config.toml or defaults
$target_bin system status
$target_bin doctor
$target_bin system shutdown
```

M1 audio plane (PipeWire if reachable, otherwise the deterministic simulated
backend; `[audio] backend = "auto"|"pipewire"|"simulated"`):

```sh
media-hub audio status --json            # backend, timeline, devices, graph summary, monitor, content
media-hub audio devices                  # local.default + discovered PipeWire sources/sinks
media-hub audio graph --json             # stable logical graph snapshot (buses/streams/links/taps/duck rules)
media-hub audio play take.wav --stream sfx.chime
media-hub audio record --source local.default --seconds 10 --out take.wav
media-hub audio tap add local.default --ring 10s --name mic.tap
media-hub audio monitor start | monitor stop
media-hub audio duck list
media-hub audio content status
```

See [docs/implementation-notes.md](docs/implementation-notes.md) for layout,
wire details, dependency justifications, toolchain setup and CLI reference,
and [config.example.toml](config.example.toml) for the config shape.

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
