# media-hub v0 design ADRs

Decision records for changes/additions made while resolving the v0 design
review (`sw-dt8`, accepted 2026-12-25). The main document is
[`../high-level-design.md`](../high-level-design.md); §6 there is the full
resolution log.

| ADR | Subject | Decisions |
| --- | --- | --- |
| [0001](0001-rust-workspace-and-python-utilities.md) | Language and shape: Rust hub, Python only for utilities | D1 |
| [0002](0002-deterministic-gates-and-no-hot-mic.md) | Deterministic preprocessing gates/fallbacks first; no hot-mic streaming to models | D6, D15 |
| [0003](0003-wake-word-muppet-and-conversation-windows.md) | Wake word "muppet", segmented wake, PTT first then conversation windows | D16 |
| [0004](0004-companion-persona-and-opencode-agent-adapter.md) | "Shit-talking friend" companion; first external adapter = OpenCode session with per-topic workspace | D18 |
| [0005](0005-bounded-spoken-replies-gate.md) | Bounded spoken replies: speakability/length gate + gist-or-whole offer | D17 |
| [0006](0006-tts-provider-open.md) | TTS provider selection left open, treated like the ASR ladder | D19 |
| [0007](0007-v0-english-only-single-loom-serve.md) | v0 English-only; one loom-serve for all roles | D20, D13/§2.4 |
| [0008](0008-streaming-audio-backplane.md) | Streaming audio back-plane: reference `loom-serve-voice` server + half-streaming ASR; amends D4/D15 (streaming guidance no longer obsolete) | D4, D11, D15 |
