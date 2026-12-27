# media-hub

Agent media hub for managing audio, ASR, and TTS streams, built on top of
[HRX / Loom](https://github.com/ROCm/hrx-system) (via the `stellarmuppet/hrx-system`
fork).

Status: v0 design accepted (2026-12-25); implementation milestones are beads
under epic `sw-fr2` (M0–M6). **M0 Foundations + M1 Audio plane landed**:
Rust workspace, protocol types, Unix-socket JSON-RPC daemon/CLI, config,
event log, doctor, PipeWire/simulated audio plane. **M2 Model plane in
progress**: Loom HTTP clients, role registry, `models.*` RPC, and the voice
POC spike (`media-hub talk`) are available. The repository stays light on
dependencies (`tokio`, `serde`, `toml`, `clap`, `tracing`, `thiserror`,
`pipewire`; the Loom HTTP client is implemented in-tree).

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

M2 model plane + voice POC spike (2026-12-26):

```sh
# terminal 1: one loom-serve on GPU 0 (display/media card) with Granite ASR + Qwen3-TTS (no gpu-lock)
sources/media-hub/scripts/poc-voice-servers.sh
# terminal 2: audio plane + RPC daemon (PipeWire or simulated)
CARGO_TARGET_DIR=/home/stella/media-hub-ws/build/media-hub cargo build
/home/stella/media-hub-ws/build/media-hub/debug/media-hub --config examples/poc-voice.toml serve
# terminal 3: check roles / debug CLIs / push-to-talk TUI
BIN=/home/stella/media-hub-ws/build/media-hub/debug/media-hub
$BIN --config examples/poc-voice.toml models status
$BIN --config examples/poc-voice.toml asr listen --file take.wav
$BIN --config examples/poc-voice.toml tts say "Nice try." --out reply.wav
$BIN --config examples/poc-voice.toml talk              # Space/Enter PTT, Esc cancel, q quit
$BIN --config examples/poc-voice.toml --json talk --once-text "Say something dry."
```

The POC uses an OpenRouter model through an OpenCode session
(`[models.roles.chat]` options in `examples/poc-voice.toml`), Granite speech as
live ASR, and Qwen3-TTS 1.7B CustomVoice (`ryan` / "Dry and sarcastic." /
seed 0). It is a stopgap before wake-word/hot-mic (M4); see
[docs/implementation-notes.md](docs/implementation-notes.md) for layout, wire
details, dependency justifications, toolchain setup, CLI reference, and POC
metrics, and [config.example.toml](config.example.toml) for the config shape.

### Primary web surface (epic `sw-0jb`)

`media-hub serve` also serves the phone/desktop SPA/PWA and WebSocket
`mh.surface.v1` subset on loopback when `[web] enabled = true` (see
`examples/poc-voice.toml`). For manual use (GPU 0 media models, no `gpu-lock`):

```sh
# builds: see below; starts GPU 0 Granite + Qwen3-TTS and media-hub serve
sources/media-hub/scripts/poc-voice-web.sh
# open http://127.0.0.1:8787/ locally, or expose via Tailscale Serve:
tailscale serve --bg --https=443 http://127.0.0.1:8787
# phone on tailnet: https://muppet1.<tailnet>.ts.net/
# UI preview with sample multimodal messages (no server needed): /?demo=1
```

Runbook (Tailscale Serve HTTPS setup, phone/desktop validation matrix,
troubleshooting): [docs/runbook-web.md](docs/runbook-web.md).

The SPA has toggle push-to-talk with mic/playback waveforms, chat transcript
with audio/image/video content blocks, held-reply offer card, compact timings,
settings (mic/speaker/volume/mute/echo-NS-AGC/PTT mode), PWA manifest/icons,
typed-text fallback, and a multimodal attachment drawer (camera/gallery
photo, short video, audio/file) that uploads to the hub's local
content-addressed store and attaches media to the next PTT or typed turn.
WebSocket + 24 kHz mono PCM16 via Web Audio is v0; Opus-over-WS and the
deferred WebRTC spike follow. Attachment bytes are stored and referenced but
not yet forwarded to chat/vision models.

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
- [Primary web surface plan](docs/design/web-surface.md) — phone/desktop SPA plan (epic `sw-0jb`)
- [v0 design ADRs](docs/design/adr/README.md) — decisions changed/added at design lock
- [Models and prior art survey](docs/design/model-and-prior-survey.md)
- [HRX / Loom audio serving surface analysis](docs/analysis/loom-audio-serving-surface.md)
- [Loom upstream WIP inventory (speech, realtime, media, serving)](docs/analysis/loom-upstream-wip-inventory.md)
- [ASR options and latency estimates (half-streaming, W7900 / RX 9070)](docs/design/asr-options-and-latency.md)

## Guides

- [Model-implementation guide](docs/guides/model-implementation-guide.md) — required process for agents porting audio/speech models (v0: Qwen3-ASR-1.7B on W7900)
- [Goal prompt: port Qwen3-ASR-1.7B to Loom](docs/goals/qwen3-asr-1.7b-port.md) — first ASR ladder port (beads `sw-gra.1`–`sw-gra.5`)
