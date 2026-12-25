#!/bin/sh
# Offline CI checks for the media-hub Rust workspace.
# Needs no GPU, no model weights, no PipeWire, no running loom-serve.
set -eu
cd "$(dirname "$0")/.."

# Use the workspace-local Rust toolchain wrappers when present.
if [ -d "$(pwd)/../../programs/bin" ]; then
    PATH="$(cd ../.. && pwd)/programs/bin:$PATH"
    export PATH
fi
: "${CARGO_TARGET_DIR:=$(cd ../.. && pwd)/build/media-hub}"
export CARGO_TARGET_DIR

cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
