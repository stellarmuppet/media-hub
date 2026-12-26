#!/usr/bin/env bash
# Start the local GPU 1 model servers for the voice POC spike:
#   Qwen3-TTS (CustomVoice preset, :18084) and Granite Speech (ASR, :18085).
# Runs under the workspace GPU 1 exclusive lock (tools/gpu-lock); Ctrl-C stops
# both servers and releases the lock. Run from anywhere.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../../.." && pwd)"
SELF="$0"

if [ "${1:-}" != "--inner" ]; then
    exec "$ROOT/tools/gpu-lock" run \
        --owner "${GPU_LOCK_OWNER:-human}" \
        --bead "${GPU_LOCK_BEAD:-sw-fr2.3.1}" \
        --mode functional \
        -- "$SELF" --inner "$@"
fi
shift

TTS_PORT="${TTS_PORT:-18084}"
ASR_PORT="${ASR_PORT:-18085}"
BIN="${LOOM_BIN_DIR:-/home/stella/workspace/venvs/hrx-serve/bin}"
TTS_DIR="$ROOT/sources/qwen3-tts-loom"
ASR_DIR="$ROOT/sources/granite-speech-loom"
LOG_DIR="$ROOT/.tmp/poc-voice"

while [ $# -gt 0 ]; do
    case "$1" in
        --tts-port) TTS_PORT="$2"; shift 2 ;;
        --asr-port) ASR_PORT="$2"; shift 2 ;;
        *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
done

if [ ! -x "$BIN/loom-serve" ]; then
    echo "loom-serve not found at $BIN/loom-serve (set LOOM_BIN_DIR)" >&2
    exit 1
fi
if [ ! -e "$TTS_DIR/parameter/model.safetensors" ]; then
    echo "missing $TTS_DIR/parameter/model.safetensors (TTS checkpoint symlink)" >&2
    exit 1
fi
if [ ! -e "$ASR_DIR/model.safetensors" ]; then
    echo "missing $ASR_DIR/model.safetensors (Granite checkpoint symlink)" >&2
    exit 1
fi
if [ ! -e "$ROOT/tools/gpu-lock" ]; then
    echo "missing $ROOT/tools/gpu-lock" >&2
    exit 1
fi
mkdir -p "$LOG_DIR"

TTS_PID=""
ASR_PID=""
cleanup() {
    trap - EXIT INT TERM
    [ -n "$TTS_PID" ] && kill "$TTS_PID" 2>/dev/null || true
    [ -n "$ASR_PID" ] && kill "$ASR_PID" 2>/dev/null || true
    wait 2>/dev/null || true
}
trap cleanup EXIT INT TERM

echo "starting Qwen3-TTS on 127.0.0.1:$TTS_PORT (log $LOG_DIR/tts.log)"
(
    cd "$TTS_DIR"
    exec "$BIN/loom-serve" --device=amdgpu://1 --pool_backing=elastic \
        --memory_bytes=10gib --workers=8 --model=model.json --preset=custom \
        --listen="127.0.0.1:$TTS_PORT"
) >"$LOG_DIR/tts.log" 2>&1 &
TTS_PID=$!

echo "starting Granite Speech ASR on 127.0.0.1:$ASR_PORT (log $LOG_DIR/asr.log)"
(
    cd "$ASR_DIR"
    exec "$BIN/loom-serve" --device=amdgpu://1 --pool_backing=elastic \
        --memory_bytes=2gib --workers=8 --model=model.json --preset=default \
        --listen="127.0.0.1:$ASR_PORT"
) >"$LOG_DIR/asr.log" 2>&1 &
ASR_PID=$!

wait_ready() {
    local name="$1" url="$2" pid="$3" log="$LOG_DIR/$4.log"
    local i
    for i in $(seq 1 300); do
        if ! kill -0 "$pid" 2>/dev/null; then
            echo "$name exited before becoming ready; last log lines:" >&2
            tail -n 30 "$log" >&2 || true
            exit 1
        fi
        if curl -fsS -m 2 "$url/v1/status" 2>/dev/null | grep -q '"registration":"ready"'; then
            echo "$name ready at $url"
            return 0
        fi
        sleep 0.5
    done
    echo "$name did not become ready within 150 s; last log lines:" >&2
    tail -n 30 "$log" >&2 || true
    exit 1
}

wait_ready "Qwen3-TTS" "http://127.0.0.1:$TTS_PORT" "$TTS_PID" "tts"
wait_ready "Granite ASR" "http://127.0.0.1:$ASR_PORT" "$ASR_PID" "asr"

echo "model servers ready (GPU 1 lock held by this script); Ctrl-C to stop"
wait
