#!/usr/bin/env bash
# Kept for compatibility: the canonical procedure is verify.sh.
exec "$(dirname -- "${BASH_SOURCE[0]}")/verify.sh" "$@"
