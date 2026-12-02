#!/usr/bin/env bash
# Serve a local GGUF model on loopback for `autorouter connect local`. CPU-only by default (-ngl 0).
# Usage: scripts/start-local-llama.sh [MODEL.gguf] [PORT]
set -euo pipefail
base=${AUTOROUTER_MODELS:-${ANC_LOCAL:-$HOME/.local/share/autorouter/local}}
model=${1:-$base/Qwen3.5-2B-Q8_0.gguf}
port=${2:-8765}
server=${LLAMA_SERVER:-$(command -v llama-server || ls "$base"/llama/*/llama-server | head -1)}
[[ -r "$model" ]] || { echo "Model not found: $model" >&2; exit 1; }
exec "$server" -m "$model" --host 127.0.0.1 --port "$port" -c 8192 -ngl "${NGL:-0}" --alias "$(basename "$model" .gguf)" --jinja
