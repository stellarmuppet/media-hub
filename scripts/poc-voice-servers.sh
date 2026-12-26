#!/usr/bin/env bash
# Start ONE local loom-serve for the voice POC spike:
#   Granite Speech ASR + Qwen3-TTS 1.7B CustomVoice on GPU 1, port 18084.
#
# Manual/demo serving does not use tools/gpu-lock (that lock is only for
# automation agents so they don't step on each other). Automation that needs
# the exclusive lock can wrap this script itself:
#   tools/gpu-lock run --owner <agent> --bead <id> --mode functional -- \
#       sources/media-hub/scripts/poc-voice-servers.sh
#
# Ctrl-C stops the server. Logs and generated deployment documents live in
# <workspace>/.tmp/poc-voice/.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../../.." && pwd)"
PORT="${POC_VOICE_PORT:-18084}"
BIN="${LOOM_BIN_DIR:-/home/stella/workspace/venvs/hrx-serve/bin}"
TTS_DIR="$ROOT/sources/qwen3-tts-loom"
ASR_DIR="$ROOT/sources/granite-speech-loom"
LOG_DIR="$ROOT/.tmp/poc-voice"

while [ $# -gt 0 ]; do
    case "$1" in
        --port) PORT="$2"; shift 2 ;;
        *) echo "unknown argument: $1 (try --port N)" >&2; exit 2 ;;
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
if curl -fsS -m 2 "http://127.0.0.1:$PORT/v1/status" >/dev/null 2>&1; then
    echo "a Loom server is already listening on 127.0.0.1:$PORT; stop it or pass --port" >&2
    exit 1
fi
mkdir -p "$LOG_DIR"

# One loom-serve hosts both deployments (one card per preset via deployment
# documents). The deployment names match the model ids the hub sends.
cat >"$LOG_DIR/deploy-granite.json" <<EOF
{
  "name": "ibm-granite/granite-speech-5.0-470m-turboctc",
  "model": {
    "path": "$ASR_DIR/model.json",
    "preset": "default"
  },
  "definition": {"kind": "recognition"}
}
EOF
cat >"$LOG_DIR/deploy-tts.json" <<EOF
{
  "name": "Qwen/Qwen3-TTS-12Hz-1.7B",
  "model": {
    "path": "$TTS_DIR/model.json",
    "preset": "custom"
  },
  "definition": {"kind": "speech"}
}
EOF

PID=""
cleanup() {
    trap - EXIT INT TERM
    [ -n "$PID" ] && kill "$PID" 2>/dev/null || true
    wait 2>/dev/null || true
}
trap cleanup EXIT INT TERM

echo "starting one loom-serve on 127.0.0.1:$PORT (Granite ASR + Qwen3-TTS CustomVoice)"
echo "  log: $LOG_DIR/serve.log"
"$BIN/loom-serve" --device=amdgpu://1 --pool_backing=elastic --memory_bytes=12gib \
    --workers=8 \
    --model="$LOG_DIR/deploy-granite.json" \
    --model="$LOG_DIR/deploy-tts.json" \
    --listen="127.0.0.1:$PORT" >"$LOG_DIR/serve.log" 2>&1 &
PID=$!

for i in $(seq 1 300); do
    if ! kill -0 "$PID" 2>/dev/null; then
        echo "loom-serve exited before becoming ready; last log lines:" >&2
        tail -n 30 "$LOG_DIR/serve.log" >&2 || true
        exit 1
    fi
    STATUS="$(curl -fsS -m 2 "http://127.0.0.1:$PORT/v1/status" 2>/dev/null || true)"
    if echo "$STATUS" | grep -q '"registration":"failed"'; then
        echo "model registration failed; last log lines:" >&2
        tail -n 40 "$LOG_DIR/serve.log" >&2 || true
        exit 1
    fi
    READY_COUNT="$(echo "$STATUS" | grep -o '"registration":"ready"' | wc -l || true)"
    if [ "${READY_COUNT:-0}" -ge 2 ]; then
        echo "loom-serve ready at http://127.0.0.1:$PORT (Granite ASR, Qwen3-TTS CustomVoice); Ctrl-C to stop"
        break
    fi
    if [ "$i" -eq 300 ]; then
        echo "timed out waiting for loom-serve; last log lines:" >&2
        tail -n 30 "$LOG_DIR/serve.log" >&2 || true
        exit 1
    fi
    sleep 0.5
done

wait "$PID"
