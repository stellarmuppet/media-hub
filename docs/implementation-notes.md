# media-hub implementation notes

Running notes per milestone. M0 (foundations) landed 2026-12-25.

## Toolchain (Rust, workspace-local)

No system Rust was installed, so the workspace toolchain lives (untracked) in
`/home/stella/media-hub-ws/programs/rust` (`CARGO_HOME` = `programs/rust/cargo`,
`RUSTUP_HOME` = `programs/rust/rustup`; rustup stable + rustfmt + clippy).
`programs/bin/` holds thin wrappers (`cargo`, `rustc`, `rustfmt`,
`cargo-clippy`, `clippy-driver`, `cargo-fmt`, `rustdoc`, `rustup`) that set
those env vars and exec the real binaries; `programs/bin` is already on PATH
in the workspace (`.envrc`). Other checkouts/non-direnv shells can call
`/home/stella/media-hub-ws/programs/bin/cargo`.

Build outputs go to the workspace build dir:
`CARGO_TARGET_DIR=/home/stella/media-hub-ws/build/media-hub`.
`./scripts/ci.sh` sets both PATH and target dir automatically.

## Layout (crates locked in M0)

| Crate (dir) | Package | M0 contents |
| --- | --- | --- |
| `crates/protocol` | `media-hub-protocol` | Pure wire types: RPC envelopes/error codes, method constants + schema, event envelope + log header, decision shapes, surface frame header (encode/decode), ids, version constants. No I/O. |
| `crates/rpc` | `media-hub-rpc` | Newline-delimited JSON-RPC 2.0 transport over Unix sockets: 1 MiB line cap (`read_line_limited`), `write_json_line`, sequential `RpcClient`. Added to the §2.2 list so `protocol` stays pure and `cli` can use the client without depending on `hub`. |
| `crates/store` | `media-hub-store` | Append-only JSONL event log (`<state_dir>/sessions/<YYYY-MM-DD>/<name>.jsonl`), `log_header` first line, bounded in-memory ring (`Store`), trace queries. |
| `crates/hub` | `media-hub-hub` | `Config` + validation, XDG paths, `Service` (state/tracing ids/broadcast/shutdown), RPC server (`bind_socket`, `serve_listener`), doctor checks, `init_tracing`. |
| `crates/cli` | `media-hub-cli` → binary `media-hub` | `clap` CLI: `serve`, `rpc`, `schema`, `doctor`, `system …`, `config get`, `events …`, `trace …`; human + `--json` output; exit codes. |
| `crates/audio` | `media-hub-audio` | Stub boundary: `Backend` trait, canonical format constants (48 kHz F32, 16 kHz analysis, 10 ms quantum), `SimulatedBackend`. M1 fills it. |
| `crates/signal` | `media-hub-signal` | Stub boundary: `Analyzer` trait, `Observation` shape. M3/M4 fill it. |
| `crates/models` | `media-hub-models` | Stub boundary: `ModelClient` marker, role list. M2 adds Loom clients. |
| `crates/session` | `media-hub-session` | Stub boundary: `SessionState`, `Activation`. M3/M4 fill it. |
| `crates/agents` | `media-hub-agents` | Stub boundary: `AgentState`, `AgentEventKind`, `AgentSession` trait. M5 fills it. |

`hub` does not yet depend on the stub crates; M1–M5 add the dependency when
the subsystem is wired.

## Dependencies (justified)

Workspace-level in `Cargo.toml`:

- `tokio` (rt-multi-thread, net, io-util, sync, time, macros, signal) —
  async daemon, Unix socket server/client, broadcast events, signals.
- `serde` + `serde_json` — wire types and JSONL events (JSON-RPC and event
  schema are JSON).
- `toml` — `config.toml` parsing.
- `clap` (derive) — CLI parsing.
- `tracing` + `tracing-subscriber` (env-filter, fmt) — structured logs on stderr.
- `thiserror` — typed errors.
- `tempfile` (dev only) — temp socket/state dirs in tests.

No HTTP client, SQLite, PipeWire, or audio crates yet; those arrive with the
milestones that need them (`reqwest`/hyper in M2, `pipewire`/rubato/
`nnnoiseless` in M1/M4).

## Wire details fixed in M0

- Control socket: JSON-RPC 2.0, one object per newline-terminated line, max
  1 MiB (larger lines get an `invalid_request` error and the connection
  closes). Socket mode 0600; refuse to steal a live socket; remove stale
  socket files on bind.
- Error shape: numeric JSON-RPC `code` class plus `data.code` stable string
  (`ErrorCode::as_str`) and optional `data.hint`/`data.details`.
- Mutating methods (`system.reload`, `system.shutdown`) return a `trace_id`
  and record a traced event (`system.reload`, `system.reload_failed`,
  `system.shutdown`). `system.started` / `system.stopping` are recorded by
  `media-hub serve`.
- Events: `ts_mono_ms` (ms since hub start), `ts_wall` (Unix epoch ms),
  optional `session_id`/`turn_id`/`trace_id`, `generation`, `kind`, `payload`.
  Log file line 1 is `{"type":"log_header","schema_version":1,...}` followed
  by one event per line. Ring capacity is `hub.ring_capacity` (default 4096);
  trace/recent queries read the ring (full-log scan is a later addition).
- Config validation is strict (`deny_unknown_fields`) and semantic checks
  cover wake phrase, linger/pre-roll, speech thresholds, surface id
  uniqueness, role deployment names, content sink, ring capacity.
- `system.reload` updates the in-memory config only; socket path / state dir
  are fixed at daemon start (restart to change them).

## Exit codes (`media-hub` CLI)

`0` ok · `1` error · `2` usage/config/invalid params/method not found ·
`3` not found · `4` conflict (e.g. another daemon on the socket) ·
`5` backend unavailable (daemon not reachable / lost connection).
`doctor` always exits 0 after printing a report; inspect `overall`/`ok`.

## CLI quick reference

```sh
media-hub serve [--config PATH]
media-hub system status|describe|version|doctor|metrics|reload|shutdown [--json]
media-hub config get [--json]
media-hub events recent --limit 50 | events subscribe [--kind KIND]
media-hub trace get TRACE_ID | trace last | trace follow [TRACE_ID]
media-hub schema [--json]
media-hub rpc METHOD ['JSON params']
media-hub doctor [--json]        # uses the daemon if reachable, else offline checks
```

## M0 notes / deviations

- Added `crates/rpc` (transport) to the §2.2 indicative crate list (confirmed).
- `cli` depends on `hub` to host `serve`/`doctor` in the same binary.
- Doctor probes Loom by connect only (Unix socket or TCP host:port); HTTP
  capability checks arrive with the M2 client.
- M0 daemon performs no GPU, mic, or network work; subsystems report `stub`.

---

# M1 audio plane (landed 2026-12-25)

Bead `sw-fr2.2`. Design §2.3, §3.2, §5 M1, D2.

## Crates and modules

- `crates/audio` (`media-hub-audio`) — pure DSP + graph + deterministic engine:
  - `format` — canonical 48 kHz F32 formats, channel conversions, PCM16 helpers.
  - `resample` — self-contained streaming windowed-sinc resampler (32-tap Hann
    window, exact fractional phase, per-output weight normalization, cut-off
    band-limited for downsampling). Justified equivalent to `rubato`: edges
    only (files, 16 kHz analysis view, 24 kHz TTS), deterministic, no extra
    dependency; swap behind the same API if measured quality needs more.
  - `envelope` — `DbEnvelope` (linear-in-dB sample-accurate attack/release
    ramps; `db_to_amp`/`amp_to_db`, `SILENCE_DB = -120`), `LinearFade` for
    ≤50 ms preemption fades, `NODE_RAMP_MS = 20` for gain/mute smoothing.
  - `ring` — lock-free SPSC `SpscRing` (no alloc/lock/I/O; single producer,
    single consumer) and non-RT `AudioHistory` ring for taps / pre-roll.
  - `wav` — RIFF/WAVE reader (PCM 8/16/24/32, float 32/64, extensible, 1–8
    channels) and canonical PCM16 writer.
  - `signal_gen` — deterministic simulated source (440 Hz sine, peak 0.125
    = -18.06 dBFS), tone generator, RMS/peak dBFS meter.
  - `arbitration` — `decide(class, urgent, active)` matrix: sfx/content mix
    now; response queues behind active response; announcement queues behind
    active response/announcement unless urgent (then `PreemptThenPlay`).
  - `graph` — logical patchbay: buses (`bus:interaction`, `bus:content`,
    `bus:master`), streams (`stream:<name>`, reserved `stream:content.sink`),
    links (BTreeSet), taps, duck rules; default links `interaction→master`,
    `content→master`, `master→sink:local.default`, `content.sink→content`.
  - `engine` — `AudioEngine`: graph mutations, play queueing/arbitration,
    10 ms quantum mixer (stereo F32 48 kHz, 480 frames), per-stream/tap/
    pre-roll/monitor/record handling, content-sink feeding, snapshots.
  - `backend` — `Backend` trait, `SimulatedBackend`, `DeviceDirectory`,
    `DeviceInfo` helpers (`local.default` aliases + `local.<node.name>`).
- `crates/audio-pipewire` (`media-hub-audio-pipewire`) — PipeWire backend:
  - dedicated session thread owns `ThreadLoopRc`/`ContextRc`/`CoreRc` +
    streams (`media-hub-playback`, `media-hub-capture`, virtual `Audio/Sink`
    node named by `audio.content_sink`, default `media_hub.content`);
  - device discovery via registry globals (`Audio/Sink`, `Audio/Source`) +
    PipeWire `metadata` `default` (`default.audio.sink/source`); discovered
    devices are `local.<node.name>` and marked default; `local.default` always
    present;
  - RT callbacks call only `rt_capture_interleaved`,
    `rt_fill_playback_interleaved`, `rt_content_interleaved` over SPSC rings
    (no allocation/locks/I/O). `tests/rt_alloc.rs` installs a counting global
    allocator (thread-local arm) and asserts 0 allocations on normal and
    underrun paths. Playback fills at most 1024 frames per callback (one graph
    quantum) so PipeWire never plays a long padded buffer;
  - `PipeWireError` variants (`Connect`, `Stream`, `Config`, `Timeout`);
    `PipeWireSession::start` blocks on session readiness, `shutdown`/`Drop`
    tears down under the thread-loop lock then stops the loop.
- `crates/hub`:
  - `audio.rs` — `AudioService`: selects backend from `[audio] backend`
    (`auto` tries PipeWire with a 250 ms discovery window then falls back to
    simulated, keeping the fallback error for doctor/status; `pipewire`
    failure falls back but doctor reports an error; `simulated` never touches
    PipeWire). In PipeWire mode spawns the `media-hub-audio` 10 ms tick thread
    (drain capture/content rings, render one quantum, push to playback ring
    when it has room; resyncs if >100 ms behind). Simulated mode drives the
    engine synchronously inside RPC calls (play renders instantly; record/
    monitor synthesize the deterministic 440 Hz source).
  - `audio_rpc.rs` — dispatch for `audio.*`, error mapping to stable RPC
    codes (`not_found`/`invalid_params`/`conflict`/`backend_unavailable`),
    trace ids + event log entries for every mutation.
- `crates/cli`: `media-hub audio …` subcommands (all `--json`):
  `status`, `devices`, `graph`, `link`, `unlink`, `gain` (accepts `-6dB` or
  `-6`, `--delta`), `mute [--off]`, `duck list|add --by … --target … --db …`,
  `duck remove`, `tap add <target> --name … [--ring 10s]`, `tap remove`,
  `record --source … --seconds … --out …`, `play <file> [--stream …] [--class …]
  [--urgent]`, `monitor start [--source …]`, `monitor stop`, `content status`.

## Wire surface added in M1 (`mh.rpc.v1`)

Method constants/schemas in `protocol::{rpc,schema}`; typed params/results in
`protocol::audio` (re-exported by `protocol::*` and `media_hub_audio::*`).

| Method | Params | Result |
| --- | --- | --- |
| `audio.status` | — | `AudioStatusResult` (backend, detail, format, timeline, devices, buses, streams, links, taps, duck rules, monitor, content status, counters) |
| `audio.devices` | — | `DevicesResult` (sources, sinks, defaults, content sink name/exported) |
| `audio.graph` | — | `GraphSnapshot` (stable keys: backend, simulated, content_sink, content_exported, sources, sinks, buses, streams, links, taps, duck_rules) |
| `audio.link` / `audio.unlink` | `{from, to}` | `LinkResult` / `UnlinkResult` (+trace_id); allowed edges: stream→bus, bus→bus (DAG, cycle rejected), bus→sink, source→stream |
| `audio.gain` | `{target, db, delta?}` | `GainResult` (+trace_id); target bus or stream ref/bare name; db in -80..=24 |
| `audio.mute` | `{target, muted?=true}` | `MuteResult` (+trace_id) |
| `audio.duck.list` | — | `DuckListResult` (with `active`, `current_db`) |
| `audio.duck.add` | `{when, target, db, id?, attack_ms?=150, release_ms?=400}` | `DuckAddResult` (+trace_id); db attenuation only (-80..=0) |
| `audio.duck.remove` | `{id}` | `DuckRemoveResult` (+trace_id) |
| `audio.tap.add` | `{target, name, ring_ms?=10000}` | `TapAddResult` (+trace_id); target source/stream/bus |
| `audio.tap.remove` | `{name}` | `TapRemoveResult` (+trace_id) |
| `audio.play` | `{file, stream?, class?, urgent?}` | `PlayResult` (+trace_id; blocks until finished/cancelled; default stream `sfx.<file stem>`) |
| `audio.record` | `{source, seconds, out}` | `RecordResult` (+trace_id; mono 48 kHz PCM16 WAV; `source` may be `tap:<name>` to dump a tap ring snapshot) |
| `audio.monitor.start` | `{source?}` | `MonitorStartResult` (+trace_id) |
| `audio.monitor.stop` | — | `MonitorStopResult` (+trace_id; conflict if not running) |
| `audio.content.status` | — | `ContentStatusResult` (sink name, exported, active, queued/received frames, bus gain/mute, current `duck_db`, rules) |

Event kinds added: `audio.started` (recorded by `Service::new`),
`audio.link`, `audio.unlink`, `audio.gain`, `audio.mute`, `audio.duck.add`,
`audio.duck.remove`, `audio.tap.add`, `audio.tap.remove`, `audio.play`,
`audio.record`, `audio.monitor.start`, `audio.monitor.stop`. Mutations carry a
`trace_id` and are retrievable via `trace.get`/`trace.last`. Metrics gained
`media_hub_audio_{simulated,quanta_rendered,frames_rendered,clips_played,samples_captured,content_frames_received}`.

## Mixer / runtime semantics

- Engine renders 480-frame (10 ms) quanta; timeline frame counts from engine
  start with `ts_mono_ms = frame * 1000 / 48000` and `started_wall_ms`.
- Stream classes/routing: new streams auto-link to their class bus
  (`response`/`sfx`/`announcement` → `bus:interaction`, `content` →
  `bus:content`); buses flow topologically to `bus:master` then to
  `sink:local.default` (only the default sink is wired to the backend in M1).
- Stream/bus base gain + mute use 20 ms dB-linear envelopes; duck rules use
  their configured attack/release (defaults 150/400 ms) as sample-accurate
  dB-linear envelopes, triggered when an unmuted stream of `when` class has
  an active clip; multiple rules apply multiplicatively on the same target.
- Preemption/barge-in fade: `PreemptThenPlay` (urgent announcement) starts
  fading active response/announcement clips to zero over 50 ms (2400 frames,
  linear amplitude) while the new clip mixes in; faded clips finish as
  `cancelled`. Queued non-urgent announcements start automatically once no
  response/announcement is active. Responses queue one at a time; a busy or
  queued stream returns `conflict`.
- Taps are non-destructive copies pushed per quantum: streams (post gain/
  duck, mono downmix for 1-channel taps), buses (post gain/duck, stereo),
  `source:local.default` capture (mono). Ring length `ring_ms`; `tap:name`
  record dumps the retained ring (mono).
- Pre-roll `AudioHistory` keeps `activation.pre_roll_ms` (default 400 ms) of
  capture; record requests collect mono capture frames from the backend.
- Content sink: the `Audio/Sink` node feeds `stream:content.sink` (class
  `content`, linked to `bus:content`); engine buffers up to 2 s of stereo
  48 kHz frames (drops oldest on overflow), tracks `frames_received`, and
  ducks it via rules targeting `bus:content`/`stream:content.sink`. The
  stream only starts rendering once 8 engine quanta (80 ms, `CONTENT_PREBUFFER_FRAMES
  = 3840`) are buffered, then streams until the buffer drains: live PipeWire
  delivered the virtual sink in ~2048-frame (42.7 ms) bursts against 10 ms
  engine quanta, and a smaller cushion produced periodic zero-padded gaps.
- Playback buffering: the PipeWire playback ring holds 16 quanta (160 ms
  stereo); the hub engine tick tops the ring up to 4 quanta (40 ms,
  `PLAYBACK_TARGET_SAMPLES`) with at most 8 quanta rendered per 10 ms tick,
  so 1024-frame (21.3 ms) PipeWire callbacks never starve against 10 ms
  engine ticks. Frames silence-filled on underrun are exposed as
  `counters.playback_underruns` in `audio.status` (0 in simulated mode).
- Simulated backend: capture/record/monitor use the deterministic 440 Hz
  sine (-18.06 dBFS peak); `audio play` renders synchronously in-process;
  monitor.start feeds 100 ms (4800 frames, 10 quanta) so summaries are
  deterministic. CI/golden tests use the simulated engine directly.

## Config additions

- `[audio] backend = "auto" | "pipewire" | "simulated"` (default `auto`).
- Default `[[audio.duck_rules]]`: `duck.response-content` (response, content,
  -12 dB, 150/400 ms) and `duck.sfx-content` (sfx, content, -6 dB, 150/400 ms),
  matching design examples; specifying any rules replaces the defaults. Each
  rule has optional `id`; validation requires `when` ∈ classes, `target` a
  bus (`interaction`/`content`/`master`/`bus:…`), `db` in -80..=0, attack/
  release ≤ 60000 ms, unique ids.
- `system.reload` updates the in-memory config only; audio backend/duck rules
  are initialized at serve start (edit duck rules at runtime with
  `audio duck add/remove`, or restart to apply a new backend/rule set).
- `config.example.toml` updated; `doctor` audio check: PipeWire active → ok;
  configured simulated → ok; auto fallback → warn with fallback error;
  requested `pipewire` unavailable → error. Offline doctor checks the
  PipeWire runtime socket or configured simulated backend.

## Dependencies / toolchain notes (M1)

- Added crates.io `pipewire = "0.10"` (feature `v0_3_44`) and `libspa-sys =
  "0.10"` (for channel position constants; `pipewire` itself does not
  re-export `spa_sys`). Build needs `libpipewire-0.3` headers/pkg-config and
  libclang for bindgen. On this host `pipewire-devel` 1.6.12 was installed
  with `sudo dnf install pipewire-devel` (system package change; headers now
  `/usr/include/pipewire-0.3`, `/usr/include/spa-0.2`, pkg-config
  `libpipewire-0.3` 1.6.12); clang/libclang 23 was already present.
- No `rubato` (self-contained resampler), no `nnnoiseless` yet (M4), no
  separate SPSC crate (own `audio::ring`) — keeps the dependency set light.
- Workspace members: added `crates/audio-pipewire`; `hub` now depends on
  `media-hub-audio` + `media-hub-audio-pipewire`; `cli` dev-dep on
  `media-hub-audio` for WAV fixtures in CLI tests.

## Live check on CORSAIR VOID WIRELESS v2 (2026-12-25, PipeWire 1.6.12)

Config `.tmp/m1-final/config.toml`: `[audio] backend = "pipewire"`; daemon
`media-hub serve`; CLI `--json` calls. Generated tones under
`scratch/audio/m1/` (python `wave` utility).

- Startup: `audio.status` → backend `pipewire`, simulated false,
  detail: content sink `media_hub.content` exported; capture →
  `alsa_input.usb-Corsair_…mono-fallback`; playback →
  `alsa_output.usb-Corsair_…analog-stereo`; `doctor` audio ok (loom warn),
  overall ok. `audio devices`: 5 sources / 6 sinks including `local.default`
  aliases and the VOID nodes marked default. `audio graph --json` keys:
  backend, simulated, content_sink, content_exported, sources, sinks, buses,
  streams, links, taps, duck_rules; repeated calls identical in RPC test.
- Live tone playback: `audio play scratch/audio/m1/tone-440-2s.wav
  --stream sfx.chime` → `outcome finished`, 96000 frames, 2000 ms,
  elapsed 2.02 s; during play a `media-hub-playback` sink-input was attached
  to the VOID default sink (id 192); `counters.clips_played = 1`; idle engine
  timeline advances ~100 quanta/s (real-time).
- 10 s mic capture: `audio tap add local.default --ring 10s --name mic.tap`
  then `audio record --source local.default --seconds 10 --out
  scratch/audio/m1/mic-10s.wav` → 480000 frames, 48 kHz mono PCM16 WAV,
  960044 bytes, elapsed 10.05 s. Tap snapshot dump via `audio record
  --source tap:mic.tap --seconds 10 --out scratch/audio/m1/mic-tap-10s.wav`
  → identical 480000 frames. `audio monitor start` / 1.2 s / `monitor stop` →
  121 quanta, 58080 frames (~real-time 48 kHz capture), active_quanta 0.
  **Levels were digital silence (-120 dBFS)** because the headset RF link
  was offline during the check: only the dongle (`1b1c:2a08`) enumerated,
  `headsetcontrol --microphone-mute-status` reported "Device is offline or
  not responding"; source volume 100% / unmuted, ALSA `Headset` 100% on.
  PipeWire capture frames flowed at real-time through the VOID source node.
  Re-run after powering on the headset (unplug charging cable, hold power
  ~3 s; dongle LED white) to confirm non-silent mic/audible audio.
- Live content sink + duck demo: `audio tap add bus:content --ring 20s
  --name content.tap`; `pw-play --target=media_hub.content
  scratch/audio/m1/content-220-15s.wav` (stereo 220 Hz, amp 0.25);
  `audio content status` → exported true, frames_received rising,
  queued_frames > 0, duck_db 0. During `audio play
  scratch/audio/m1/response-660-2s.wav --stream tts.response --class
  response`: duck_db -12.0, rule `duck.response-content` active/current_db
  -12.0 (~9 ms after 150 ms attack: start 0.9 s into response); ~0.2 s after
  response finished (2.03 s elapsed, outcome finished) duck_db -4.5 (release
  ramp); after another 0.4 s duck_db 0.0. Dumped the content tap to
  `scratch/audio/m1/content-tap-duck.wav` (220320 frames, peak -12.04 dBFS):
  50 ms-window analysis: pre -15.07 dBFS RMS, ducked -27.06 dBFS RMS,
  delta -11.99 dB, post -15.05 dBFS; attack ramp visible 1.6→1.8 s, release
  3.6→4.0 s, silence after 4.3 s (pw-play stopped).
- Shutdown (`system shutdown`): socket removed, daemon exits, PipeWire
  content sink node disappears (0 `media_hub.content` sinks left), event log
  contains `audio.started`, `audio.play`, `audio.tap.add`, `audio.record`,
  `audio.monitor.start/stop`, `audio.tap.add`, `audio.play`, `audio.record`,
  `system.shutdown`, `system.stopping`.
- Fallback check (`.tmp/m1-fallback`): `backend = "pipewire"` with invalid
  `default_sink = "local.no_such_sink"` → daemon serves simulated fallback
  with detail; `doctor` reports `[error] audio: PipeWire requested but
  unavailable: …`; overall problems found.

## Known limitations / notes (M1)

- Only the default (or config-selected) capture and playback nodes are
  opened; multi-device/per-surface streams are not wired yet (M3/M6 surfaces).
- `audio.record` always writes mono 48 kHz PCM16; walls/output paths are
  passed through as given (relative to daemon cwd). `tap:` recording dumps
  the retained ring snapshot rather than capturing new live audio.
- `audio.play` blocks the RPC call until the clip finishes or is cancelled;
  long announcements queued behind responses wait in the engine (60 s extra
  wait cap in PipeWire mode).
- Playback ring/prefill (16 quanta capacity, 4-quanta target) adds ~40 ms
  playback latency; latency tuning is left for M3 live feel.
- The pre-roll history is maintained (400 ms default) but not yet exposed as
  an RPC dump (M3 utterance capture uses it).
- `audio.backend = "simulated"` in tests/CI keeps everything deterministic
  and device-free (`scripts/ci.sh` passes offline).

### Follow-up live re-check with headset powered on (2026-12-25)

After the headset was turned on (`headsetcontrol -b`: battery 52%, mic
unmuted; dongle RF link up), the M1 live check was repeated
(`.tmp/m1-online`, same `backend = "pipewire"` config):

- 10 s capture (`audio record --source local.default --seconds 10 --out
  scratch/audio/m1/mic-online-10s.wav`): 480000 frames / 48 kHz mono in
  10 s; **non-silent** levels: peak -64.73 dBFS, RMS -81.89 dBFS (quiet room
  noise floor, per-second RMS -79.7..-89.4 dBFS). `mic.tap` snapshot dump
  (`mic-online-tap-10s.wav`): 480000 frames, peak -63.86 dBFS, RMS -81.78
  dBFS (matches live capture).
- `audio monitor start` → 2 s → `stop`: 96000 frames, 200 quanta, RMS -81.35
  dBFS, peak -68.03 dBFS, active_quanta 0 (below the -45 dBFS speech
  threshold; expected for ambient noise). This confirms the full capture /
  tap / monitor signal path with a live microphone (no longer digital
  silence).
- Tone playback (`tone-440-2s.wav` on `sfx.chime`): finished in 2.02 s,
  96000 frames; VOID sink state `RUNNING` with `media-hub-playback`
  sink-input on sink 192 during playback.
- Content duck re-check (`pw-play --target=media_hub.content` +
  `tts.response` clip): `content.status` duck_db 0.0 → -12.0 during response
  (rule active/current_db -12.0) → 0.0 after release; content-bus tap
  (`scratch/audio/m1/content-tap-duck-online.wav`) steady windows -15.1 dBFS
  pre → -27.1 dBFS ducked → -15.1 dBFS post (~-12 dB).
- Shutdown clean: daemon stopped, socket removed, 0 `media_hub.content`
  sinks left; empty `serve.err`.

### Follow-up fix: clipping/static/chopping during ducking (2026-12-25)

Listening to the duck demo surfaced static/chopping. Diagnosis and fixes:

- **Content-sink gaps (main cause).** The content-bus tap WAV showed periodic
  zero runs (up to 672 samples = 14 ms) and abrupt waveform cuts (max
  adjacent sample jump 8147) while content was playing. Polling
  `content.status` showed the virtual sink delivered ~2048-frame (42.7 ms)
  bursts while the engine rendered 10 ms quanta; the 4-quanta (40 ms)
  prebuffer was too small, so the content stream periodically underflowed
  and zero-padded quanta. Fix: prebuffer is now 8 quanta (80 ms,
  `CONTENT_PREBUFFER_FRAMES = 3840`) with hysteresis (wait for prebuffer,
  then stream until drained). Content start latency is ~80 ms; response/TTS
  streams are unaffected.
- **Playback ring starvation risk.** The playback ring was 8 quanta (80 ms)
  filled one quantum per 10 ms tick; against 1024-frame PipeWire callbacks
  it could underrun. Fix: ring capacity 16 quanta (160 ms), hub tick tops it
  up to a 4-quanta (40 ms) target (≤8 quanta per tick), and the RT underrun
  counter is now exposed as `counters.playback_underruns` in
  `audio.status`/metrics.
- **Golden coverage.** Added `content_sink_prebuffer_absorbs_pipewire_chunk_mismatch`
  (2048-frame bursts vs 10 ms quanta: continuous output, no gaps) and updated
  the content-sink test for the 8-quanta prebuffer.
- **Live re-verification (headset on, `.tmp/m1-fix2`/`.tmp/m1-fix3`).**
  Content + 2 s response duck demo:
  `counters.playback_underruns = 0`; `content.status` queued_frames stayed
  864–1824 during playback (duck_db 0 → -12 → 0); content-bus tap WAV
  (`scratch/audio/m1/content-tap-fix2.wav`): longest zero run inside active
  audio = 1 sample (0.02 ms), max adjacent sample jump = 236 (sine slope
  ~236), steady levels -15.1 dBFS pre → -27.1 dBFS ducked → -15.1 dBFS post;
  response-bus tap (`response-tap-fix3.wav`): 2.000 s, longest zero run = 1
  sample, max adjacent jump = 425 (sine slope ~425). User listening check:
  "sounded clean".

### Voice loopback check (2026-12-25)

With the headset powered on, recorded 16 s of the user reading a passage
(`scratch/audio/m1/loopback-read.wav`, 768,000 frames / 48 kHz mono) and
played it back through `stream:tts.response` in the same daemon session:
speech span 4.5–16.0 s (~11.5 s), peak -7.12 dBFS, speech RMS -23..-34 dBFS
per second (max 100 ms RMS -18.0 dBFS), floor ~-85 dBFS; playback finished in
16.0 s with `counters.playback_underruns = 0`; clean shutdown. User reported
the loopback "seems fine" — end-to-end mic → tap/pre-roll/mixer → headset
voice path verified.

## M2 model plane + voice POC spike (2026-12-26)

User direction 2026-12-26: get something feelable now (pit stop before wake
word/hot mic); no new resident LLM ports for the POC — chat is an OpenRouter
model via an OpenCode session, live ASR is Granite (Qwen3-ASR remains the
fidelity pass for agent submissions, bead `sw-gra.13`), TTS is Qwen3-TTS 1.7B
CustomVoice with provisional `custom` + `ryan` + "Dry and sarcastic." + seed 0.
A separate TTS voice audition TUI is scoped as `sw-tts-nlt.3`. Loom's
half-streaming generality can later be replaced by a purpose-built server if
needed (not needed for this spike).

### Crates / modules

- `media-hub-models` (`crates/models/`): blocking, dependency-light HTTP/1.1
  client (`http.rs`) over loopback TCP (`http://host:port`) or `unix:/path`
  supporting chunked responses, SSE line reads, and streaming bodies (no new
  external crates). `loom.rs` has `LoomClient`: health (`/v1/status` +
  `/v1/models` registration/parameter summaries), finite transcription
  (`POST /v1/audio/transcriptions` multipart WAV), streaming speech
  (`POST /v1/audio/speech` PCM + first-chunk/total timing), chat SSE
  (`POST /v1/chat/completions`), voices list/register. `roles.rs` is the
  role->deployment/endpoint registry with typed role options. `opencode.rs`
  runs `opencode run --format json` in a per-topic workspace (persona =
  `AGENTS.md`) and keeps the session id across turns; OpenRouter credentials
  stay in OpenCode's own credential store. `speech.rs` has the phrase chunker
  (sentence/clause split + word wrap) and deterministic pre-TTS gate
  (code/inline code/tables/ASCII art/URL/length -> offer wording).
- Hub: `models.roles`, `models.catalog`, `models.health`,
  `models.voices.list`, `models.voices.register` RPCs (`models_rpc.rs`),
  doctor role map + live health summaries (unreachable roles warn), status
  `models` subsystem reports configured roles. Audio plane additions for the
  push-to-talk voice loop: `audio.ptt.start`/`stop`/`cancel` (variable-length
  capture from the default source, max 30 s, mono 48 kHz WAV output),
  `audio.append` (append WAV audio to the active `tts.response` clip for
  gapless streamed TTS, or start it), `audio.append_pcm` (raw PCM16LE streams
  through a persistent per-stream streaming resampler; state persists across
  chunks so chunk boundaries are seamless — used by `talk`), and
  `audio.cancel` (fade active blocking clips and drop queued clips;
  PTT-cancels-speech). Engine gains `append_or_play_samples`,
  `stream_has_active_clip`, `cancel_stream`, and `finish_record`. A cancelling
  active clip is replaced rather than appended to on the next append.
- CLI: `models status|catalog|voices list|register`, `asr listen --file WAV`,
  `tts say TEXT [--out WAV] [--play]`, and the POC `talk` TUI
  (`crates/cli/src/{models_cli,talk}.rs`). `talk` uses daemon audio RPCs for
  PTT capture, chunk append, playback cancel; ASR/chat/TTS workers run in
  background threads and report stage timings. Persona workspace defaults to
  `<state_dir>/companion` (writes default `AGENTS.md` if absent; `--persona`
  overrides; `--chat-workspace`/`--chat-session` supported). `--once-text` /
  `--once-file` run one non-interactive turn (global `--json` emits pure
  metrics JSON). POC config: `examples/poc-voice.toml`; GPU 1 model server
  launcher: `scripts/poc-voice-servers.sh` — one `loom-serve` on
  `127.0.0.1:18084` hosting both Granite ASR and Qwen3-TTS CustomVoice via
  two deployment documents that reference the cards with their presets
  (`default` / `custom`); manual/demo serving does not use `tools/gpu-lock`
  (automation agents wrap the script in `gpu-lock` themselves); logs/deploy
  docs in `.tmp/poc-voice/`.
  TUI controls: Space/Enter toggle PTT, Esc cancel, `q`/Ctrl-C quit; PTT while
  speaking cancels playback and starts listening (half-duplex, no speech-onset
  VAD barge-in yet); gate-held replies print the offer text and full reply.

### Live validation (2026-12-26, W7900 GPU 1, 204 W cap, gpu-lock owner lead)

- `models status` with `examples/poc-voice.toml`: Granite + Qwen3-TTS
  endpoints `[ready]` (registration + parameters ready), chat OpenCode adapter
  ready.
- `asr listen --file scratch/audio/asr_en.wav` (15 s English): transcript OK,
  warm `elapsed_ms = 36.5 ms` (cold first request includes elastic weight
  activation).
- `tts say "Nice try. Even your backup plan needs a backup plan."` (4.64 s
  audio, 4.64 s PCM 222,720 bytes): `ttfa_ms = 287.8`, `total_ms = 2355.1`,
  `rtf = 0.508`.
- `talk --once-text "Give me one dry, sarcastic line about Mondays."` via
  PipeWire daemon: reply spoken and played (`playback=5180 ms`): chat 1228 ms,
  TTS first chunk 276 ms, **end-to-audio 1518 ms**, OpenRouter cost $0.0003.
- `talk --once-file scratch/audio/asr_en.wav`: Granite 36.5 ms, chat 2332 ms,
  TTS first 268 ms, **end-to-audio 2654 ms**, TTS total 5501 ms for 11.1 s
  audio, playback 11.1 s, cost $0.00062 (chat via OpenCode subprocess
  dominates; session has no token streaming in this adapter).
- Fixes after first human trial (2026-12-26): (a) static burst at playback
  start was caused by HTTP reads splitting PCM16 samples across chunks (chunk
  files had odd byte lengths); `speak_stream` now carries an odd trailing byte
  to the next chunk and `talk` appends raw aligned PCM via `audio.append_pcm`
  with a persistent resampler (response-bus tap of a spoken reply: 8.57 s
  active audio, peak 21,637/32,767, max adjacent jump 4,392 — clean);
  (b) TUI newlines fell to the same column because terminal `raw` mode
  disabled OPOST/ONLCR; raw input mode now uses `-icanon -echo -isig min 1
  time 0` so output post-processing stays on; (c) one `loom-serve` now hosts
  both models on :18084 (validated `/v1/models` + `/v1/status`: two ready
  deployments; Granite 96.6 ms warm/first after load, Qwen3-TTS ttfa 271.4 ms
  / total 2333 ms / rtf 0.503 on 4.64 s; `talk --once-text` chat 1003 ms,
  end-to-audio 1293 ms, playback 7490 ms).
- Live PTT through daemon (`audio.ptt.start` → 2 s → `audio.ptt.stop`):
  captured 96,256 frames (2.005 s) from the VOID headset mic into WAV; silent
  room ambient peak -68.7 dBFS (earlier 1.2 s attempt all-zero during stream
  startup). PipeWire default capture/playback routed to the headset; TUI
  start/quit verified under a PTY; pause-button not tested beyond the
  daemon RPC flow (user is expected to test by speaking into the headset).

### Limitations / remaining M2 work

- `talk` is explicitly a POC spike (`sw-fr2.3.1`), not the M3 turn controller:
  no wake word, VAD endpointing/conversation window, learned decisions,
  transcript streaming, OpenCode agent/task bridge, surfaces, or content
  routing; no long-term memory; single session per run unless
  `--chat-session` is passed.
- OpenCode chat returns text at end of turn (no incremental deltas to the hub);
  hub-side `chat_stream` SSE client is implemented and tested against a fake
  Loom server for M3/local chat roles.
- Remaining M2 (`sw-fr2.3`) scope: optional control-sensor streaming spike
  (#2056), `models.bench` RPC, and broader fixture conformance wiring against
  Loom CPU fixtures (currently fake-server tests cover HTTP/SSE/chunked/
  multipart/opencode; Loom GPU servers validated manually above).
- TTS voice selection remains open; audition TUI is `sw-tts-nlt.3`. TTS
  optimization pass `.2.4` remains deferred P2.

### GPU allocation change (2026-12-27, user)

- Primary LLM (Qwen4) is dedicated to GPU 1 (`amdgpu://1` / `rdna://1`, PCI
  `0000:4c:00.0`, DRM `card0`) and runs constrained to that card; agent LLM
  development/benchmarks use `tools/gpu-lock`.
- Media models (ASR, TTS, speech, etc.) now run on GPU 0 (`amdgpu://0` /
  `rdna://0`, PCI `0000:23:00.0`, DRM `card1`, display card) alongside the
  desktop and do not take `gpu-lock`. `scripts/poc-voice-servers.sh` now
  serves Granite + Qwen3-TTS with `--device=amdgpu://0`. Media timing on the
  display card has desktop noise. All M1/M2 measurements above were recorded
  on GPU 1 before this split (same W7900 model card).

---

# Shared voice pipeline (`sw-0jb.1`, 2026-12-27)

Extracted the POC voice loop from `crates/cli/src/talk.rs` into the new
workspace crate `crates/voice` (`media-hub-voice`) so `media-hub talk` and the
web surface server run the same implementation:

- `VoicePipeline::from_registry(registry, SpeechSettings, VoiceOptions,
  state_dir)` builds the standard backends from the model role registry:
  `LoomAsr` (`/v1/audio/transcriptions`), `LoomTts` (streaming
  `/v1/audio/speech` with cancellation), and `OpenCodeChat` (persona
  workspace + default `AGENTS.md`, model/agent/session options). Missing roles
  and filesystem failures return typed `PipelineError::Config` messages.
- `VoicePipeline::new(asr, chat, tts, settings)` accepts injected
  `AsrEngine`/`ChatEngine`/`TtsEngine` traits for offline tests.
- Per-conversation state: the persistent OpenCode session id, in-memory
  history (`ConversationEntry` with `MessageRole`, transcript source, text,
  `TurnTimings`, and multimodal `AttachmentRef` placeholder), and
  `reset()` (new chat session + cleared history).
- Turn API: `transcribe_wav`, `chat`, `prepare_reply` (bounded-reply gate +
  phrase chunker, returning `PreparedReply { phrases, gate, held, offer,
  reason }`), `stream_tts` (shared `CancelToken`; cancels by stopping the
  Loom response read), plus event-callback `run_turn_wav` / `run_turn_text`
  emitting `Transcript`, `TranscriptEmpty`, `Reply`, `AudioChunk`, `TtsDone`,
  `Error`, `Cancelled` and returning a `TurnSummary` with stage timings
  (`asr_ms`, `chat_ms`, `tts_ttfa_ms`, `tts_total_ms`, `cost_usd`, token
  counts, gate/phrases/session id).
- `LoomClient::speak_stream_until` was added for prompt cancellation; the
  existing `speak_stream` wraps it and keeps its signature.
- `crates/cli/src/talk.rs` now uses the shared pipeline for both the TUI and
  `--once-file`/`--once-text`; the TUI keeps only local audio-plane PTT/cancel
  RPCs, chunk append/playback timing, and terminal raw-mode handling. Behavior
  and metrics JSON fields are unchanged.
- Tests: `crates/voice/tests/pipeline.rs` covers multi-turn history/session
  continuity and timings, gate offer holding, pre-cancel and mid-TTS cancel,
  empty transcript, reset/new session, and role/persona resolution.

---

# Web surface SPA shell (`sw-0jb.3`, 2026-12-27)

Static mobile-first SPA/PWA assets in `crates/web/assets/` (vanilla HTML/CSS/ES
modules, no npm/build step):

- `index.html` + `app.js` + `style.css`: header (companion, connection/state
  pill, contextual Back/Cancel, New chat, Settings), scrollable conversation
  thread with rich message blocks (text, audio clip chip with play/pause +
  waveform placeholder, image thumbnail + lightbox, inline `<video controls>`
  short-video player), pending "Thinking…" indicator, held-reply offer card
  with full text/reason, timestamps, compact per-turn timing/cost footer,
  auto-scroll, empty state, and error toasts. Composer dock has the large
  toggle PTT button, contextual Discard/Cancel/Stop button, typed-text
  fallback (Enter sends), and the attachment affordance scaffold
  (Photo/Camera, Short video, Audio clip/File; flagged off pending `.5`).
  Settings sheet has mic/speaker pickers (speaker picker feature-detected via
  `setSinkId`), volume/mute, echo/NS/AGC toggles, PTT mode (toggle; hold
  placeholder), hot-mic placeholder, and keyboard hints. Space/Esc shortcuts,
  safe-area insets, `100dvh`, reduced-motion CSS, labelled controls, and clear
  recording state.
- `manifest.webmanifest` + `icon.svg` + `icon-192.png`/`icon-512.png` (PWA
  standalone install) + `theme-color`/iOS meta; no service worker v0.
- `audio-worklet.js`: capture processor skeleton (mono mix, streaming box
  downsampler to 24 kHz, PCM16LE chunks; started/stopped by messages) ready
  for `.4` wiring.
- `demo.webm`: tiny sample clip for the `?demo=1` preview conversation.
- `app.js` includes the shared message/state model, server-event handling
  (`welcome`, `state`, `transcript`, `response.text`, `turn.timing`,
  `output.cancel`, `error`, `pong`), demo transport (`?demo=1` seeds text,
  audio, image, video, held-reply and timing card samples and simulates
  typed/PTT turns), and a reconnecting WebSocket transport skeleton wired by
  the audio-engine step.
- Validation: headless Chrome (`google-chrome --headless=new`) rendered the
  `?demo=1` preview at 390×844 and 1280×900 with all seven message shapes
  (system, user, companion, audio chip, image, video, held card), no console
  errors; screenshots kept in workspace `.tmp/` (not committed).

---

# Web surface server (`sw-0jb.2`, 2026-12-27)

The hub daemon now owns the primary web listener (`crates/web`,
`media-hub-web`); it is not a separate sidecar.

- **Config / wiring:** `[web]` in `Config` (`media_hub_web::WebConfig`):
  `enabled = false` default, `listen = "127.0.0.1:8787"`,
  `surface_id = "web"`, `max_input_bytes = 8388608` (PTT buffer cap),
  `max_attachment_bytes = 26214400` (reserved for `.5`). Validation requires a
  loopback `IP:port` (TLS is terminated by Tailscale Serve), non-empty
  surface id, and bounded limits; unknown keys are rejected. `examples/poc-voice.toml`
  enables it; `config.example.toml` documents it. `media-hub serve` binds the
  web listener before the control socket when enabled, starts it alongside
  the RPC listener, records `web.started` / `web.stopped`, and stops it on
  shutdown. `system.reload` does not restart listeners (same as audio). The
  hub supplies a `PipelineFactory` (one `VoicePipeline` per connection via
  `VoicePipeline::from_registry`) and a `Service`-backed `EventSink`.
  `scripts/poc-voice-web.sh` starts GPU 0 Loom + `media-hub serve`, waits for
  `/healthz`, prints local/Tailscale URLs, and optionally configures Tailscale
  Serve (manual use; no `gpu-lock` for media on GPU 0).
- **HTTP:** dependency-free static responder over tokio `TcpStream` (one
  request per connection, `Connection: close`, 10 s header timeout, 16 KiB
  header cap, CSP/nosniff/referrer headers). Embedded assets via
  `include_bytes!`: `/`, `/index.html`, `/app.js`, `/audio-worklet.js`,
  `/style.css`, `/manifest.webmanifest`, `/icon.svg`, `/icon-192.png`,
  `/icon-512.png`, `/demo.webm`; `GET /healthz` returns
  `{ok, service, version, protocol, surface_id}`; `POST /api/attachments`
  returns `501 not_implemented` (reserved for `.5`); `/ws` requires a
  WebSocket upgrade (`426` otherwise). WebSocket transport is
  `tokio-tungstenite 0.30` + `futures-util` (handshake feature only; no TLS
  stack in Rust); the HTTP parser is in-tree.
- **WebSocket `/ws` (`mh.surface.v1` subset):** per-connection session with
  one shared `VoicePipeline`, generation counter, turn ids, input buffer, and
  worker events funneled through one channel so the async read/write loop does
  not block on ASR/chat/TTS (`spawn_blocking` runs `run_turn_wav` /
  `run_turn_text`). Supported client events: `hello` (validates protocol,
  configured `surface_id`, `pcm16` codec, 24 kHz mono geometry),
  `ptt.down`, `ptt.up`, `text.send` (typed-text extension; skips ASR),
  `interrupt`, `playback.done`, `new` (resets OpenCode session/history and
  turn ids), `ping`. Hub events: `welcome` (`session_id`, stream ids 1=input
  / 2=output, 24 kHz mono pcm16 geometry, companion name, input limit),
  `state {idle|listening|thinking|speaking}` (`generation`, `turn_id`),
  `transcript` (`source: asr|text`, `asr_ms`, `final`), `response.text`
  (`held` boolean plus `offer`/`reason` for held replies; `text` is the full
  reply), `turn.timing` (`final:false` after chat with ASR/chat/cost/gate,
  `final:true` after TTS with TTFA/end-to-first-audio/total/playback estimate),
  `output.cancel {generation, fade_ms}`, `error {code, message, ...}`,
  `pong`. Binary frames use the 24-byte header from `protocol::surface`
  (version 1, kind 1 input / 2 output, format 1 PCM16LE, sample rate 24 kHz
  mono, stream id, generation, `start_frame` on the 48 kHz hub timeline;
  cumulative input/output frame cursors advance by `frames * 2`). Input is
  buffered only while listening for the current generation, capped by
  `max_input_bytes`, checked for odd payloads, minimum 480 frames (20 ms) and
  `-50 dBFS` silence floor before WAV assembly + ASR. Output is streamed as
  24 kHz PCM16LE chunks with generation/start_frame; generation bumps on
  every new turn/cancel and stale worker frames/events are dropped by the
  session. `ptt.down`/`text.send` while speaking cancel the active TTS
  token, send `output.cancel` for the old generation, and start the new turn
  (half-duplex PTT-cancels-speech). `interrupt` discards listening or cancels
  thinking/speaking; `new` resets conversation state. Speaking returns idle
  on client `playback.done` (or a playback-duration + 1.5 s fallback timer).
- **Event log integration:** web sessions record `web.session.open`,
  `web.turn`, `web.transcript`, `web.response`, `web.turn.timing`,
  `web.output.cancel`, `web.playback.done`, `web.playback.timeout`,
  `web.conversation.reset`, `web.error`, `web.session.close` (plus daemon
  `web.started`/`web.stopped`) with session ids; constants added in
  `protocol::event`.
- **Tests:** `crates/web/tests/web.rs` offline integration tests start the
  real web listener with injected fake ASR/chat/TTS engines and cover static
  assets/healthz/attachment stub, hello/welcome + typed turn + timing + binary
  output frame headers, PTT binary input -> WAV assembly -> ASR/chat/TTS
  streaming + playback.done, interrupt during speaking with stale-generation
  worker drop, malformed JSON/unknown events, `input_too_large`, too-short and
  silence rejection, `new` reset, and handshake surface/codec errors. Config
  validation tests added in `hub::config` and `media-hub-web`.
- **Live validation (2026-12-27, GPU 0 media server, no gpu-lock):** ad-hoc
  raw WebSocket client against `media-hub serve` + Granite/Qwen3-TTS on
  `amdgpu://0` + OpenCode/OpenRouter performed one live PTT turn (15 s
  `scratch/audio/asr_en.wav` resampled to 24 kHz mono PCM16, 143 input
  frames): transcript returned at 378 ms (ASR 334.6 ms), chat 1704.7 ms,
  TTS TTFA 274.2 ms, `end_to_first_audio_ms = 2314.8 ms`, 332,160 output
  24 kHz frames (13.84 s, TTS total 7.01 s), `playback.done` accepted and
  state returned `idle`; cost $0.00029. Browser/phone validation with the
  audio engine is recorded below.

---

# Web surface audio engine (`sw-0jb.4`, 2026-12-27)

The SPA now runs the real WebSocket audio path against the hub; `?demo=1`
keeps the mock transport for UI previews without microphone access.

- **Transport:** `WsTransport` connects `ws(s)://<host>/ws`, sends `hello`
  with `mh.surface.v1` + pcm16 24 kHz mono capabilities, handles `welcome`,
  JSON events and binary frames, reconnects with capped exponential backoff
  (400 ms → 5 s), and stops mic/playback on disconnect (`cancelLocal`) so no
  capture is left open while offline. Session/OpenCode continuity follows the
  active connection (a reconnect opens a fresh hub session).
- **Capture (`AudioEngine` + `audio-worklet.js`):** PTT gesture unlocks
  `AudioContext` and prewarms `getUserMedia({audio: {echoCancellation,
  noiseSuppression, autoGainControl, channelCount: 1, deviceId?}})` inside the
  gesture; capture begins when the hub's `state: listening` arrives. The
  AudioWorklet mixes to mono, downsamples with a streaming box filter to
  24 kHz, converts to PCM16LE in ~50 ms chunks, and posts `pcm`/`flushed`
  messages. The page writes the 24-byte `mh.surface.v1` header (input, stream
  id 1, current generation, `start_frame` cumulative on the 48 kHz timeline =
  24 kHz frames × 2) and sends binary frames over the WebSocket. Stop flushes
  the worklet (≤250 ms timeout) before `ptt.up`; cancel/interrupt/disconnect/
  error stops all tracks and disconnects nodes immediately. No mic is open
  while idle. Permission/device/AudioWorklet errors toast a clear message,
  send `interrupt` if the hub entered listening, and leave typed text usable.
- **Playback:** output binary frames are validated (24-byte header, output,
  PCM16LE, 24 kHz mono, stream id 2, generation); frames older than the
  current hub generation are dropped. PCM16 is decoded into Float32
  `AudioBuffer`s (24 kHz) and scheduled contiguously as `AudioBufferSourceNode`s
  with an ~80 ms jitter lead (gap handling from `start_frame`, re-lead on
  underrun), through per-source gains into a master `GainNode` (volume/mute)
  → `AnalyserNode` → destination. A new generation stops the previous queue;
  `output.cancel`/local interrupt fades queued sources over `fade_ms`
  (default 50 ms) and stops them. On final `turn.timing` the received chunks
  are assembled into a 24 kHz mono WAV `Blob` and attached to the companion
  message as a playable audio clip chip (duration from `playback_ms`), then
  `playback.done {generation, frames_played}` is sent once TTS is complete and
  all scheduled sources have ended (`frames_played` on the 48 kHz timeline);
  the hub returns `state: idle`.
- **Waveforms:** Canvas 2D strips driven by `requestAnimationFrame` from
  `AnalyserNode.getByteTimeDomainData` (mic red, playback violet); the loop
  runs only while capturing or playing, idle strips are static placeholders,
  and `prefers-reduced-motion` draws static active strips without animation.
  The microphone analyser feeds a silent sink (gain 0) so no mic audio reaches
  the speakers.
- **Controls/settings:** mic picker (`enumerateDevices` audioinput, refreshed
  after permission), speaker picker via `AudioContext.setSinkId` where
  supported (disabled with note otherwise; iOS Safari safe), volume slider
  and mute apply immediately to the playback gain and clip replay elements;
  echo cancellation/noise suppression/AGC constraints apply on the next
  capture; PTT mode toggle persisted; hot-mic placeholder disabled. Settings
  persist in `localStorage` (`media-hub.web.settings.v1`).
- **PTT/cancel/back:** tap PTT idle → `ptt.down` → listening/capture; tap
  again → flush → `ptt.up`; Cancel/Discard/Stop (composer or header Back) and
  Esc call `cancelLocal` + `interrupt`; PTT while speaking cancels local
  playback and sends `ptt.down` (half-duplex interrupt-and-listen); New chat
  cancels and sends `new`; typed-text fallback remains usable throughout and
  unlocks playback audio on submit. Desktop Space toggles PTT when not
  editing; Esc cancels/closes sheets.
- **Offline tests:** Rust integration tests above; JS syntax/render checked in
  headless Chrome (`?demo=1` at 390×844 and 1280×900; 7 message shapes, no
  console errors). Manual browser validation recorded below.

## Live browser validation (2026-12-27, desktop headless Chrome + fake media)

Environment: `media-hub serve` with `examples/poc-voice.toml` (web
`127.0.0.1:8787`) and one `loom-serve` on GPU 0 (`amdgpu://0`, display/media
card) at `:18084` with Granite Speech + Qwen3-TTS CustomVoice (no `gpu-lock`;
GPU 1 untouched/free); 204 W per-card cap. Chrome
`--headless=new --use-fake-device-for-media-stream --use-fake-ui-for-media-stream
--use-file-for-fake-audio-capture=asr_en.wav` driven via CDP at 390×844
(deviceScaleFactor 2) and 1280×900.

- **PTT roundtrip:** Online/Idle on load; tap PTT → `Listening`, PTT
  "Tap to stop", mic canvas animated (data URL changed across 350 ms); ~2.3 s
  capture of fake microphone speech; tap stop → `Listening` → `Thinking`
  (typing indicator visible) → `Speaking` → `Idle`. Transcript:
  "Mm-hmm. Oh, yeah, yeah."; companion: "Oh good, we're really building
  momentum here. That was riveting."; timings footer: ASR 15 ms, Chat
  1.43 s, TTS 269 ms, First audio 1.71 s, Synth 2.57 s, Play 5.20 s,
  Cost $0.0003; one playable audio clip chip (5.2 s); playback canvas
  animated while speaking; zero browser exceptions/console errors.
  Screenshot: `.tmp/poc-voice-web/web-live-phone.png` (untracked).
- **Controls + half-duplex interrupt:** Settings sheet opened; speaker picker
  enabled (Chrome exposes `AudioContext.setSinkId`), volume label updated to
  40%, mute/echo toggles changed and restored/persisted. Typed turn →
  `Speaking`; PTT tapped while speaking → `Listening` with recording state;
  stop → second turn completed (`You: "Mm-hmm. Oh, yeah."` → companion
  reply) with 4 messages, one audio clip chip for the completed turn (the
  interrupted turn was not clipped), no console errors. Desktop screenshot:
  `.tmp/poc-voice-web/web-live-desktop.png` (untracked).
- **Cancel:** typed turn → `Speaking`; Cancel button (label "Stop") → `Idle`
  in <1 s; no audio clip chip added for the cancelled turn; no errors.
- **Reconnect:** killing the `media-hub serve` process flipped the pill to
  Offline and PTT to "Offline"; restarting `serve` reconnected automatically
  (`Online`/`Idle`) via backoff with no page reload and zero browser errors.
- **Not yet validated here:** Android Chrome over Tailscale HTTPS
  (`https://muppet1.<tailnet>.ts.net/`) — the phone was offline in
  `tailscale status`; this and the Tailscale Serve runbook belong to
  `sw-0jb.8`. `scripts/poc-voice-web.sh` prepares that flow. Gaplessness is
  verified structurally (aligned PCM chunks, contiguous AudioBufferSourceNode
  scheduling with 80 ms lead, single WAV clip from concatenated chunks);
  subjective listening on the physical phone/headset is still a human check.
- **Limitations:** fixed 80 ms jitter lead (no adaptive jitter buffer),
  echo/NS/AGC changes apply on next PTT, speaker selection only where
  `AudioContext.setSinkId` exists, Opus-over-WS/WebRTC and attachments are
  later beads (`.6`/`.7`/`.5`).

---

# Multimodal attachment pipeline foundation (`sw-0jb.5`, 2026-12-27)

Photos, short videos, and short audio clips can now be picked/captured in the
SPA, uploaded to the hub's local content-addressed store, shown as rich
message blocks in the conversation, and referenced by attachment id in turn
events and the event log. Actual vision/agent consumption of attachment
bytes is intentionally a follow-up; nothing is sent to external model
services.

## Hub HTTP/store

- **`POST /api/attachments`** (same origin; loopback/Tailscale only):
  `multipart/form-data` with required `file` part plus optional `thumbnail`
  file part and text fields `source`, `width`, `height`, `duration_ms`; or a
  raw body where `Content-Type` is the media MIME and `X-Filename` supplies
  the display name. `Content-Length` is required (`411 length_required`) and
  the body read is timeout/bounded; per-file size is
  `web.max_attachment_bytes` (`413 too_large`), thumbnail limit 1 MiB. Returns
  `201` with `{id, kind, mime, size, sha256, filename, source, created_at_ms,
  width?, height?, duration_ms?, url, thumbnail_url?}`.
- **Allow-list / normalization** (`attachments::classify_media`):
  - images: `image/jpeg`, `image/png`, `image/webp`, `image/heic`,
    `image/heif`;
  - video: `video/mp4`, `video/webm`, `video/quicktime`;
  - audio: `audio/wav`, `audio/mpeg`, `audio/mp4` (m4a), `audio/ogg`,
    `audio/opus`, `audio/webm`;
  - empty/`application/octet-stream` MIME falls back to filename extension;
    SVG/PDF/other types are rejected with `415 unsupported_media_type`.
    Thumbnails are `image/jpeg`/`png`/`webp` only.
- **Store** (`crates/web/src/attachments.rs`, `AttachmentStore`):
  `<state_dir>/attachments/<id>/` where `<id>` is the lowercase SHA-256 hex of
  the original bytes (content-addressed; identical bytes dedup to one id),
  containing `original`, optional `thumbnail`, and `metadata.json` (atomic
  write). Display filenames are sanitized (path components/control chars
  stripped, bounded) and are never used as filesystem paths; ids are strict
  64-hex validated so traversal ids return 404. `AttachmentStore::resolve(id)`
  returns `metadata + bytes + optional thumbnail` for future agent/vision
  resolvers; `list()` and `purge_expired(retention_days, now_ms)` implement
  retention (`web.attachment_retention_days`, default `None` = keep local
  until manual cleanup). Upload calls purge when configured.
- **Serving:** `GET /api/attachments/<id>` returns original bytes with the
  stored MIME and immutable private cache headers; `GET
  /api/attachments/<id>/metadata` returns the metadata JSON; `GET
  /api/attachments/<id>/thumbnail` returns the optional client thumbnail
  (sniffed `image/jpeg`/`png`/`webp`). Responses carry `nosniff`, CSP, and
  referrer policy; no server-side transcoding in v0.
- **Limits/privacy:** WebConfig adds `max_attachment_turn_bytes = 50 MiB`
  (>= `max_attachment_bytes`), `max_attachments_per_turn = 4` (1..=16), and
  `attachment_retention_days: Option<u64>`; payload/limits are validated in
  `WebConfig::validation_errors` and returned in the `welcome.limits` object.
  The store stays under the hub state dir; the SPA fetches same-origin URLs
  only; no cloud/upload credentials or third-party endpoints are involved.
- **Turn protocol:** `ptt.down` and `text.send` accept optional
  `attachments: [id | {id}]` (deduped, validated against the store and
  per-turn count/byte limits). Hub emits `attachment.added {turn_id,
  generation, attachments: [...]}` when a turn carries attachments and
  includes the metadata array on `transcript`; event-log records
  `attachment.added`, `web.turn`, and `web.transcript` include
  `attachment_ids` (plus metadata on `attachment.added`). Errors:
  `attachment_not_found`, `too_many_attachments`, `attachments_too_large`,
  `bad_attachments`, `attachments_unavailable`, `attachment_store_error`.
  Attachments are recorded on the user/turn metadata only; chat/vision
  forwarding is a follow-up.

## SPA

- The attachment button opens a drawer with **Camera photo** (`accept=image/*
  capture=environment`), **Gallery / Photo** (`accept=image/*` multiple),
  **Short video** (`accept=video/*`), and **Audio clip / File**
  (`accept=audio/*` multiple), backed by hidden file inputs.
- On selection the browser generates client-side previews/metadata where
  possible: image load + canvas JPEG thumbnail (320 px max side) + natural
  dimensions; video metadata + canvas poster frame + duration/dimensions;
  audio duration; then uploads via `FormData` (`file`, optional `thumbnail`,
  `source`, `width`, `height`, `duration_ms`) with a pending chip showing
  thumbnail/poster, name, size, uploading/error/ready state, and remove.
  Failed uploads show the server error and block sending until removed;
  in-flight uploads block PTT/send with a hint. Up to 4 pending attachments
  are shown at once.
- Pending ready attachments are carried on the next PTT (`ptt.down`) or
  typed send (`text.send`). `attachment.added` creates the user message with
  image thumbnail (tap -> lightbox), inline `<video controls>` player, and
  audio clip chip; `transcript` fills in the text alongside them. If a turn
  fails/discards before a transcript (e.g. no speech, silence, too short,
  interrupt while listening), attachment-only messages are removed and the
  attachments return to the composer pending tray for retry. New chat clears
  pending attachments; page history retains completed turns.
- Chat/vision models do not consume attachment bytes yet (the POC companion
  only receives the transcript text); this is documented in the UI drawer
  and is a follow-up once a vision/LLM path is chosen.

## Tests / live validation

- `crates/web/src/attachments.rs` unit tests cover MIME/extension
  classification, SHA-256/id validation, multipart parsing (file, thumbnail,
  metadata fields, oversize, missing file), store put/resolve/dedup/metadata
  persistence/path-traversal rejection/unsupported type, and retention purge.
- `crates/web/tests/web.rs` adds HTTP upload/SHA/size/415/413/411/thumbnail
  serving tests and a WebSocket test proving uploaded attachments appear in
  `attachment.added`, `transcript.attachments`, `web.turn.attachment_ids`,
  `web.transcript.attachment_ids`, and that invalid / too-many / over-budget
  attachment lists are rejected.
- Live headless Chrome (390×844, fake mic) against `media-hub serve` + GPU 0
  Granite/Qwen3-TTS/OpenCode: attachment drawer offered all four enabled
  actions; `DOM.setFileInputFiles` uploaded `sample-photo.jpg` (640×480,
  JPEG thumbnail), `sample-video.webm` (2.0 s, poster thumbnail), and
  `sample-audio.wav` (2.0 s) as pending chips (`status=ready`). Typed turn
  "Look at these attachments." showed one user bubble with image thumbnail,
  inline video, and audio chip plus text; companion replied with a held card
  (no attachment vision awareness) and TTS audio clip; 0 browser errors.
  A follow-up PTT turn with the photo attached produced `You:
  "Mm-hmm Oh."` + image thumbnail + companion audio clip. Event log showed
  `attachment.added`, `web.turn`/`web.transcript` with three/one
  `attachment_ids`; store metadata confirmed `sample-photo.jpg` image/jpeg
  21,039 B (thumbnail), `sample-video.webm` video/webm 22,070 B (thumbnail),
  `sample-audio.wav` audio/wav 96,078 B. Screenshot:
  `.tmp/poc-voice-web/web-attachments-live.png` (untracked). Android Chrome
  physical-device selection/capture remains part of `sw-0jb.8` (phone was
  offline on the tailnet).

---

# Web surface runbook / Tailscale validation (`sw-0jb.8`, closed 2026-12-27)

Runbook: `docs/runbook-web.md`. Helper: `scripts/poc-voice-web.sh`
(`--tailscale`, `--no-servers`, `--port`); tested to start GPU 0 Loom + hub
serve, wait for `/healthz`, print local/`https://muppet1.tail6888d4.ts.net/`
URLs, clean up on timeout/Ctrl-C, and fall back to `sudo -n tailscale serve`
when plain Serve config is denied.

- Tailscale Serve was enabled by the user; `sudo tailscale serve --bg
  --https=443 http://127.0.0.1:8787` installed the tailnet-only proxy
  (`tailscale serve status`: `https://muppet1.tail6888d4.ts.net (tailnet only)
  |-- / proxy http://127.0.0.1:8787`). Plain CLI as `stella` returns
  `Access denied: serve config denied` (use sudo or set operator once).
  `curl -4 -fsS https://muppet1.tail6888d4.ts.net/healthz` →
  `{"ok":true,"protocol":"mh.surface.v1","service":"media-hub","surface_id":"web","version":"0.1.0"}`.
- Full desktop headless Chrome PTT turn over HTTPS/WSS through Tailscale
  Serve (fake mic): transcript "Mm-hmm. Oh, yeah, yeah. He was."; companion
  reply; ASR 86 ms, Chat 1.75 s, TTS 279 ms, First audio 2.12 s, Synth
  4.20 s, Play 8.16 s, Cost $0.0001; 8.16 s audio clip; mic/playback waveforms
  animated; typed cancel → idle; 0 browser errors.
- **User validation (2026-12-27):** the user confirmed the web surface works
  out of the box on both desktop and mobile, direct in the browser and
  installed as a standalone PWA (via `https://muppet1.tail6888d4.ts.net/`).
  Phone/cellular-specific timings were not separately recorded. The user
  noted occasional glitchy TTS / slight mispronunciations and is deferring
  them; this is recorded as a TTS model/voice quality follow-up (existing
  voice audition TUI `sw-tts-nlt.3` and future TTS provider/voice tuning),
  not an app transport/UI bug. iOS Safari remains a manual smoke check.
- Desktop validation matrix and existing GPU0 metrics are in
  `docs/runbook-web.md`. The helper/services may be left running for use
  (GPU 0 media only, no `gpu-lock`; GPU 1 untouched).



## Streaming audio back-plane (sw-aw7.1–.3, 2026-12-27)

- **`.1`/`.2`** in `sources/loom-serve-voice` (`aaae625`, `1f2b3b1`): candidate
  `loom.stream.v1` fixture protocol server + Moonshine Streaming Tiny
  continuing-input backend over the native Loom recognition stream service on
  GPU 0 (`amdgpu://0`, no `gpu-lock`); reference CLI and stdlib smoke client
  `scripts/moonshine_smoke.py`. See `loom-serve-voice/docs/spike.md` for
  timing/transcript evidence.
- **`.3`** in `sources/media-hub`:
  - `crates/models/src/stream.rs`: `loom.stream.v1` async WebSocket client
    (open/opened geometry/limits, credits, 16-byte binary PCM frames,
    `events.ack`, `input.eof`, `cancel`, typed transcript/activity/observation
    events, completed stats/errors), `Pcm16Resampler` (24 kHz → model rate),
    deterministic `StreamPolicy` (`turn_complete_threshold`, `action_delay_ms`,
    `speech_threshold`, `fallback_timeout_ms`, `hard_max_ms`, tap_done/cancel).
  - `crates/web/src/streaming.rs` + `session.rs`: optional `StreamingAsrConfig`
    on `WebRuntime`; existing toggle PTT is the explicit Tap-to-Start/Tap-Done
    bound when `[models.roles.asr_stream]` is configured. Streaming worker
    resamples/forwards buffered 24 kHz PCM16 under credits, consumes/acks
    typed events into policy, logs `web.stream.open/commit/cancel/error`
    (counts/timing), ignores stale generations, aborts on window close; policy
    or user commit invokes the existing Granite full-context final ASR path;
    streaming failures keep buffered audio for Tap Done fallback; no partial
    captions or new UI options.
  - `crates/hub`: `[models.roles.asr_stream]` validation (explicit `ws://`
    endpoint + policy options), `doctor`/`models.health` stream role probe
    (`adapter:"stream"`, `protocol:"loom.stream.v1"`), web runtime wiring;
    commented example in `examples/poc-voice.toml`.
  - Tests: models policy/client scripted fake WebSocket server (resampling,
    credits/flow-control, events/acks, EOF/completed, open error); web
    integration tests auto-commit via `turn_complete` observation (asserts
    final Granite transcript, no partial caption, acks/credits, event counts)
    and streaming error → Tap Done fallback; `./scripts/ci.sh` passes.
  - Live GPU 0 smoke (Moonshine `loom-serve-voice` on `amdgpu://0`, existing
    Granite/TTS loom-serve `:18084`): Tap Done Moonshine → `web.stream.open`
    `moonshine`/16 kHz, commit `tap_done`, final Granite transcript exact
    reference text, ~2.43 s including 2.4 s wait; fixture auto policy →
    `web.stream.commit` `fallback_timeout` at 733 ms with 19 activity / 19
    observation / 28 transcript events acked, final Granite transcript exact
    reference text, ~0.75 s total. `doctor`/`models.health` show `asr_stream`
    ready. Findings/questions for `.4` in
    `docs/design/streaming-audio.md#findings--design-questions-for-4-upstream-consultation`.


## Half-streaming ASR models (sw-aw7.5/.6, 2026-12-27)

- **Granite Speech 470M** (`granite-speech-loom@51f683a`, code `22e2a82`):
  `streaming`/`streaming_cpu` presets (half_streaming option) encode complete
  128-token blocks/cache greedy CTC ids during speech; EOF finalizes trailing
  partial block once; cold default unchanged. GPU 0 commit-final ~17.1 ms vs
  cold ~38.7 ms (20 s), CPU ~1.72 s vs ~4.40 s; full golden/chunk/boundary/
  guard/reset/cancel tests; 10.24 s block non-causality limit documented.
- **Qwen3-ASR-1.7B** (`qwen3-asr-loom@508c5b7`): `default`/`cpu` presets use
  half-streaming cached 1 s mel/AuT windows + decoder KV prefill; `cold`
  preserves legacy full-context; fixed shared WMMA residual aliasing. 26/26
  HTTP stream==cold parity, 14/14 native stream tests; GPU 0 paced
  commit-final 51.2/235.5/395.7 ms for 2/8/20 s, active RTF 0.032–0.035.
  **Heavy CPU performance trials descoped per user direction** (quick CPU
  parity 19/19 passed prior). Recommendation: Granite fast English
  default/fallback, Qwen multilingual/quality default/fidelity fallback; not
  unconditional low-latency default yet.
- **Host follow-up** (`loom-serve-voice@7591e62`): linked upstream C++ importer
  (`--@hrx//loom/config/import:enable=cxx`) so `.cxx` cards work directly
  (Granite `streaming` WS GPU 0 `short.pcm` exact transcript, single final
  event, ~117 ms open→complete); cancel/error row retirement pumped via native
  service owner (6 sequential cancel/reopen cycles on Moonshine 4-row host).
