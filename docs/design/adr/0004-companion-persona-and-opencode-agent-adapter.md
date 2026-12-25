# ADR-0004: "Shit-talking friend" companion; first external adapter is an OpenCode session per topic workspace

- Status: accepted (2026-12-25)
- Decision: D18 (new)

## Context

Review question 5: the goal is a "shit-talking friend" voice companion. The
right harness isn't settled; a custom harness will likely come eventually,
but start simple — e.g. delegate to an OpenCode session with named sessions as
dedicated workspace directories (picture an `AGENTS.md` for movie
shit-talking forked for a specific movie). This is expected to be the main
experimental area after the basics work.

## Decision

- The built-in companion session is a Loom chat role + hub-owned history + a
  persona prompt ("shit-talking friend"), iterated heavily.
- **First external adapter: OpenCode session.** A submission maps to a named
  OpenCode session bound to a per-topic workspace directory whose `AGENTS.md`
  is the persona (e.g. a movie shit-talking workspace forked per movie).
  Adapter starts/attaches, forwards task + compact context, translates events
  into the hub vocabulary, supports cancel; it never blocks the audio path.
- Keep the `AgentSession` trait small so a custom harness (or ACP/A2A or a
  tools-enabled Loom chat session) can replace the adapter later.
- No cross-session long-term memory in v0; per-session history + topic
  workspace directories are where context lives.

## Consequences

- M5 acceptance exercises a named OpenCode session in a topic workspace
  through voice, and routes its long/non-speakable output through the
  bounded-reply gate.
- Config `[agents]` holds adapter/session settings and OpenCode workspace
  roots.
