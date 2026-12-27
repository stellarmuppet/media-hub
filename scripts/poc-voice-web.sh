#!/usr/bin/env bash
# Start the voice POC web surface for manual/desktop/phone use:
#   1. one loom-serve on GPU 0 (amdgpu://0, display/media card) with Granite
#      ASR + Qwen3-TTS :18084 (via scripts/poc-voice-servers.sh; no gpu-lock),
#   2. media-hub serve with examples/poc-voice.toml (RPC + audio + web surface
#      on 127.0.0.1:8787),
#   3. wait for /healthz and print the local/Tailscale URLs.
#
# Manual/demo use: media models run on GPU 0 without tools/gpu-lock; GPU 1 is
# reserved for the primary LLM. TLS is terminated by Tailscale Serve, not the
# hub. Ctrl-C stops both child processes.
#
# Options:
#   --port N         Loom port (default 18084)
#   --tailscale      also run `tailscale serve --bg --https=443 http://127.0.0.1:8787`
#   --no-servers     use already-running loom-serve + media-hub (only print URLs)
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../../.." && pwd)"
REPO="$ROOT/sources/media-hub"
BIN="${MEDIA_HUB_BIN:-$ROOT/build/media-hub/debug/media-hub}"
CONFIG="$REPO/examples/poc-voice.toml"
LOOM_PORT="${POC_VOICE_PORT:-18084}"
WEB_URL="http://127.0.0.1:8787"
LOG_DIR="$ROOT/.tmp/poc-voice-web"
TAILSCALE=0
NO_SERVERS=0

while [ $# -gt 0 ]; do
    case "$1" in
        --port) LOOM_PORT="$2"; shift 2 ;;
        --tailscale) TAILSCALE=1; shift ;;
        --no-servers) NO_SERVERS=1; shift ;;
        *) echo "unknown argument: $1 (try --port N | --tailscale | --no-servers)" >&2; exit 2 ;;
    esac
done

if [ "$NO_SERVERS" -eq 1 ]; then
    echo "local web surface: $WEB_URL/"
    echo "tailscale serve --bg --https=443 http://127.0.0.1:8787"
    exit 0
fi

if [ ! -x "$BIN" ]; then
    echo "media-hub binary not found at $BIN" >&2
    echo "build it with: (cd $REPO && CARGO_TARGET_DIR=$ROOT/build/media-hub cargo build)" >&2
    exit 1
fi
mkdir -p "$LOG_DIR"

PIDS=()
cleanup() {
    trap - EXIT INT TERM
    for pid in "${PIDS[@]:-}"; do
        kill "$pid" 2>/dev/null || true
    done
    wait 2>/dev/null || true
}
trap cleanup EXIT INT TERM

if ! curl -fsS -m 2 "http://127.0.0.1:$LOOM_PORT/v1/status" >/dev/null 2>&1; then
    echo "starting GPU 0 Granite + Qwen3-TTS loom-serve on :$LOOM_PORT (media card, no gpu-lock)"
    "$REPO/scripts/poc-voice-servers.sh" --port "$LOOM_PORT" >"$LOG_DIR/loom.log" 2>&1 &
    PIDS+=("$!")
else
    echo "using existing loom-serve on :$LOOM_PORT"
fi

if curl -fsS -m 2 "$WEB_URL/healthz" >/dev/null 2>&1; then
    echo "a web surface is already listening on $WEB_URL; stopping script (use --no-servers)" >&2
    exit 1
fi

echo "starting media-hub serve (RPC + audio + web surface on $WEB_URL)"
"$BIN" --config "$CONFIG" serve >"$LOG_DIR/hub.log" 2>&1 &
PIDS+=("$!")

READY=0
for _ in $(seq 1 360); do
    if curl -fsS -m 2 "$WEB_URL/healthz" >/dev/null 2>&1 && curl -fsS -m 2 "http://127.0.0.1:$LOOM_PORT/v1/status" >/dev/null 2>&1; then
        READY=1
        break
    fi
    for pid in "${PIDS[@]}"; do
        if ! kill -0 "$pid" 2>/dev/null; then
            echo "child exited before becoming ready; see $LOG_DIR" >&2
            tail -n 30 "$LOG_DIR/loom.log" "$LOG_DIR/hub.log" >&2 || true
            exit 1
        fi
    done
    sleep 0.5
done
if [ "$READY" -ne 1 ]; then
    echo "timed out waiting for the web surface; see $LOG_DIR" >&2
    exit 1
fi

if [ "$TAILSCALE" -eq 1 ]; then
    if command -v tailscale >/dev/null 2>&1; then
        OUT="$(tailscale serve --bg --https=443 http://127.0.0.1:8787 2>&1 || true)"
        if echo "$OUT" | grep -qiE "access denied|serve config denied|not enabled"; then
            if sudo -n true 2>/dev/null; then
                echo "tailscale serve needs root/operator; using sudo -n"
                sudo -n tailscale serve --bg --https=443 http://127.0.0.1:8787 || true
            else
                echo "$OUT"
                echo "Run: sudo tailscale serve --bg --https=443 http://127.0.0.1:8787"
                echo "  (or once: sudo tailscale set --operator=\$USER)"
            fi
        elif [ -n "$OUT" ]; then
            echo "$OUT"
        fi
        if ! tailscale serve status 2>/dev/null | grep -q "https://"; then
            echo "Tailscale Serve is not active yet: enable Serve + HTTPS certificates in the tailnet admin console,"
            echo "  then rerun with --tailscale (or run the sudo command above)."
        fi
    else
        echo "tailscale not found in PATH; skipping serve setup" >&2
    fi
fi

HOST="$(tailscale status --json 2>/dev/null | sed -n 's/.*"DNSName": "\([^"]*\)".*/\1/p' | head -1 | sed 's/\.$//' || true)"
echo
echo "web surface ready:"
echo "  local:     $WEB_URL/"
echo "  ui demo:   $WEB_URL/?demo=1"
echo "  tailscale: tailscale serve --bg --https=443 http://127.0.0.1:8787"
if [ -n "${HOST:-}" ]; then
    echo "             https://$HOST/"
fi
echo "logs: $LOG_DIR/{loom,hub}.log"
echo "Ctrl-C to stop"
wait
