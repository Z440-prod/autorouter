#!/usr/bin/env bash
# Install an immutable snapshot of a committed revision and switch the user launchers to it.
# Usage: scripts/activate-fusion-release.sh [REV]   (default HEAD)   Rollback: <release>/rollback.sh
set -euo pipefail
project=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
rev=$(git -C "$project" rev-parse --short=7 "${1:-HEAD}")
runtime="$HOME/.local/lib/autorouter"
release="$runtime/releases/fusion-$rev"
[[ -e "$release" ]] && { echo "Release $release already exists" >&2; exit 1; }
apps=(autorouter autorouter-admin autorouter-memory-mcp)
modules=(native cli mcp)
mkdir -p "$release/src" "$release/launchers" "$release/rollback" "$release/bin" "$HOME/.local/bin"
git -C "$project" archive "$rev" src | tar -x -C "$release"
# Terminal frontend: built from the committed tui/ sources (reusing the project's dependency cache).
if git -C "$project" cat-file -e "$rev:tui/Cargo.toml" 2>/dev/null && command -v cargo >/dev/null; then
  build=$(mktemp -d); trap 'rm -rf "$build"' EXIT
  git -C "$project" archive "$rev" tui | tar -x -C "$build"
  CARGO_TARGET_DIR="$project/tui/target" cargo build --release --locked --manifest-path "$build/tui/Cargo.toml" >&2
  install -m 755 "$project/tui/target/release/autorouter-tui" "$release/bin/autorouter-tui"
else
  echo "Note: no terminal frontend built; autorouter will use the plain interface" >&2
fi
for i in 0 1 2; do
  printf '#!/bin/sh\nexport PYTHONPATH="%s/src${PYTHONPATH:+:$PYTHONPATH}"\nexport AUTOROUTER_RELEASE="%s"\nexec python3 -m autorouter.%s "$@"\n' \
    "$release" "$release" "${modules[$i]}" > "$release/launchers/${apps[$i]}"
  chmod 755 "$release/launchers/${apps[$i]}"
  # A first install has nothing to back up; rollback then removes the launcher.
  [[ -e "$HOME/.local/bin/${apps[$i]}" || -L "$HOME/.local/bin/${apps[$i]}" ]] &&
    cp -a "$HOME/.local/bin/${apps[$i]}" "$release/rollback/${apps[$i]}" || true
done
printf '%s\n' "$(git -C "$project" rev-parse "$rev")" > "$release/source-commit"
{
  echo '#!/usr/bin/env bash'; echo 'set -euo pipefail'
  echo 'here=$(cd -- "$(dirname -- "$0")" && pwd)'
  echo "for a in ${apps[*]}; do"
  echo '  if [[ ! -e "$here/rollback/$a" && ! -L "$here/rollback/$a" ]]; then rm -f "$HOME/.local/bin/$a"; continue; fi'
  echo '  tmp=$(mktemp -d "$HOME/.local/bin/.ar-restore.XXXXXX"); cp -a "$here/rollback/$a" "$tmp/l"; mv -Tf "$tmp/l" "$HOME/.local/bin/$a"; rmdir "$tmp"'
  echo 'done'; echo 'echo "Restored previous launchers"'
} > "$release/rollback.sh"
chmod 755 "$release/rollback.sh"
for a in "${apps[@]}"; do
  tmp=$(mktemp -d "$HOME/.local/bin/.ar-switch.XXXXXX")
  ln -s "$release/launchers/$a" "$tmp/l"
  mv -Tf "$tmp/l" "$HOME/.local/bin/$a"; rmdir "$tmp"
done
echo "Activated $release (rollback: $release/rollback.sh)"
