#!/usr/bin/env bash
# Per-user install of the checked-out revision of AutoRouter on Linux. No root, no provider sign-in.
# Installs to ~/.local/lib/autorouter/releases/fusion-<rev> with launchers in ~/.local/bin.
set -euo pipefail
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
fail() { echo "install: $*" >&2; exit 1; }
[[ $(uname -s) == Linux ]] || fail "Fusion needs Linux. On other systems use: pip install ."
command -v git >/dev/null || fail "git is required"
python3 -c 'import sys; sys.exit(sys.version_info < (3, 11))' 2>/dev/null || fail "Python 3.11 or later is required"
git -C "$here" rev-parse HEAD >/dev/null 2>&1 || fail "run this from a git clone of the repository"
command -v bwrap >/dev/null || echo "install: warning: bubblewrap is missing; verification will refuse to run (e.g. sudo apt install bubblewrap)" >&2
command -v cargo >/dev/null || echo "install: warning: cargo is missing; the full-screen interface will not be built (https://rustup.rs)" >&2
"$here/scripts/activate-fusion-release.sh" HEAD
case ":$PATH:" in *":$HOME/.local/bin:"*) ;; *) echo "install: add ~/.local/bin to your PATH" ;; esac
echo "Next: autorouter doctor; autorouter connect openai; autorouter claude install (optional)"
