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
