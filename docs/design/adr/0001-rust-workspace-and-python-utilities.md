# ADR-0001: Rust workspace; Python only for utility scripts; inference-host language deferred

- Status: accepted (2026-12-25)
- Decision: D1 (amended)

## Context

Review question 1 asked whether media-hub should be a Rust workspace with one
binary (serve + RPC CLI) or a Python monolith. Separately, if the optional
dedicated audio inference host (§3.5, D13) is ever built, it could be written
in C++ with Loom's C++ facades or in Bazel-style Rust.

## Decision

- The hub is a **Rust Cargo workspace** producing one `media-hub` binary:
  `media-hub serve` is the daemon; other subcommands are RPC clients or
  in-process offline tools.
- **Python is used only for utility/scripting** (model prefetch, benchmarks,
  test runners, archive helpers), never for the daemon or the control path.
- The **implementation language of the optional inference host is deferred**
  until a §3.5 trigger fires; then choose **C++ or Bazel-style Rust,
  whichever fits the rest of the project at that time**. The Unix-socket
  boundary keeps the choice out of the hub either way.

## Consequences

- The M0 workspace is Rust-only; Python tools live outside the Cargo build.
- `media-hub-infer` has no language commitment in v0 docs; it remains a
  designed-for seam only.
