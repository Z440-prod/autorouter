#!/usr/bin/env bash
# Install an immutable snapshot of a committed revision and switch the user launchers to it.
# Usage: scripts/activate-fusion-release.sh [--stage|--switch] [--rollback-to REV] [REV]
set -euo pipefail
operation=install
case "${1:-}" in
  --stage|--switch) operation=${1#--}; shift ;;
esac
rollback=
if [[ ${1:-} == --rollback-to ]]; then
  [[ "$operation" != stage && $# -ge 2 && -n $2 ]] || { echo 'Pass a staged rollback revision' >&2; exit 2; }
  rollback=$2
  shift 2
fi
[[ $# -le 1 ]] || { echo 'Expected at most one revision' >&2; exit 2; }
project=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
commit=$(git -C "$project" rev-parse --verify "${1:-HEAD}^{commit}")
rev=$(git -C "$project" rev-parse --short=7 "$commit")
runtime="$HOME/.local/lib/autorouter"
release="$runtime/releases/fusion-$rev"
install -d "$runtime/releases" "$HOME/.local/bin"
exec 9>"$runtime/.fusion-release.lock"
flock 9
apps=(autorouter autorouter-admin autorouter-memory-mcp)
modules=(native cli mcp)
if [[ "$operation" != switch ]]; then
  [[ ! -e "$release" && ! -L "$release" ]] || { echo "Release $release already exists" >&2; exit 1; }
  stage=$(mktemp -d "$runtime/releases/.fusion-$rev.XXXXXXXX")
  trap 'rm -rf -- "$stage"' EXIT
  mkdir "$stage/launchers" "$stage/bin" "$stage/rollback"
  # The sources carry the compatibility modules; adapters and agent roles are read at run time.
  git -C "$project" archive "$commit" src adapters config AGENTS.md | tar -x -C "$stage"
  build="$stage/build"
  mkdir "$build"
  if git -C "$project" cat-file -e "$commit:runtime/Cargo.toml" 2>/dev/null; then
    git -C "$project" archive "$commit" runtime config/systemd scripts/stage-velocity-codex.sh | tar -x -C "$build"
    "$build/scripts/stage-velocity-codex.sh" ${AUTOROUTER_VELOCITY_CODEX_ARCHIVE:+"$AUTOROUTER_VELOCITY_CODEX_ARCHIVE"} >&2
    CARGO_TARGET_DIR="$project/runtime/target" cargo build --release --locked --jobs "${AUTOROUTER_BUILD_JOBS:-3}" --manifest-path "$build/runtime/Cargo.toml" >&2
    install -m 755 "$project/runtime/target/release/autorouter-runtime" "$stage/bin/autorouter-runtime"
    install -m 644 "$build/config/systemd/autorouter-velocity.service" "$stage/"
    for unit_file in "$build"/config/systemd/autorouter-jobs.{service,timer}; do
      if [[ -f "$unit_file" ]]; then install -m 644 "$unit_file" "$stage/"; fi
    done
  fi
  # Terminal frontend: built from the committed tui/ sources (reusing the project's dependency cache).
  if git -C "$project" cat-file -e "$rev:tui/Cargo.toml" 2>/dev/null && command -v cargo >/dev/null; then
    git -C "$project" archive "$rev" tui | tar -x -C "$build"
    CARGO_TARGET_DIR="$project/tui/target" cargo build --release --locked --jobs "${AUTOROUTER_BUILD_JOBS:-3}" --manifest-path "$build/tui/Cargo.toml" >&2
    install -m 755 "$project/tui/target/release/autorouter-tui" "$stage/bin/autorouter-tui"
  else
    echo "Note: no terminal frontend built; autorouter will use the plain interface" >&2
  fi
  for i in 0 1 2; do
    launcher="$stage/launchers/${apps[$i]}"
    printf '#!/usr/bin/env bash\nexport AUTOROUTER_RELEASE=%q\n' "$release" > "$launcher"
    if [[ $i == 0 && -x "$stage/bin/autorouter-runtime" ]]; then
      printf 'exec "$AUTOROUTER_RELEASE/bin/autorouter-runtime" "$@"\n' >> "$launcher"
    elif [[ $i == 1 && -x "$stage/bin/autorouter-runtime" ]]; then
      printf 'exec "$AUTOROUTER_RELEASE/bin/autorouter-runtime" admin "$@"\n' >> "$launcher"
    elif [[ $i == 2 && -x "$stage/bin/autorouter-runtime" ]]; then
      printf 'exec "$AUTOROUTER_RELEASE/bin/autorouter-runtime" memory-mcp\n' >> "$launcher"
    else
      printf 'export PYTHONPATH="$AUTOROUTER_RELEASE/src${PYTHONPATH:+:$PYTHONPATH}"\nexec python3 -m autorouter.%s "$@"\n' "${modules[$i]}" >> "$launcher"
    fi
    chmod 755 "$launcher"
  done
  printf '%s\n' "$commit" > "$stage/source-commit"
  rm -r -- "$build"
  mv -T -- "$stage" "$release"
  trap - EXIT
  if [[ "$operation" == stage ]]; then
    echo "Staged $release"
    exit
  fi
fi
[[ -d "$release" && ! -L "$release" && $(cat "$release/source-commit") == "$commit" ]] || {
  echo "No staged release matches $commit" >&2
  exit 1
}
[[ ! -e "$release/rollback.sh" ]] || { echo 'This release was already activated' >&2; exit 1; }
previous=$(readlink "$HOME/.local/bin/autorouter" 2>/dev/null || true)
previous=${previous%/launchers/autorouter}
if [[ -n "$rollback" ]]; then
  rollback_commit=$(git -C "$project" rev-parse --verify "$rollback^{commit}")
  rollback_rev=$(git -C "$project" rev-parse --short=7 "$rollback_commit")
  previous="$runtime/releases/fusion-$rollback_rev"
  [[ "$previous" != "$release" && -d "$previous" && ! -L "$previous" && \
     $(cat "$previous/source-commit") == "$rollback_commit" ]] || {
    echo "No independent staged rollback release matches $rollback_commit" >&2; exit 1;
  }
  for a in "${apps[@]}"; do
    [[ -x "$previous/launchers/$a" ]] || { echo "Rollback launcher $a is missing" >&2; exit 1; }
  done
fi
for a in "${apps[@]}"; do
  if [[ -n "$rollback" ]]; then
    ln -sfn -- "$previous/launchers/$a" "$release/rollback/$a"
  elif [[ -e "$HOME/.local/bin/$a" || -L "$HOME/.local/bin/$a" ]]; then
    cp -a -- "$HOME/.local/bin/$a" "$release/rollback/$a"
  fi
done
if [[ -f "$release/autorouter-velocity.service" ]]; then
  unit_root="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
  unit="$unit_root/autorouter-velocity.service"
  if [[ -e "$unit" || -L "$unit" ]]; then
    cmp -s -- "$unit" "$release/autorouter-velocity.service" || {
      echo "Another file occupies $unit" >&2
      exit 1
    }
  else
    install -d "$unit_root"
    install -m 644 "$release/autorouter-velocity.service" "$unit"
  fi
  if [[ -n ${XDG_RUNTIME_DIR:-} && -S "$XDG_RUNTIME_DIR/bus" ]]; then
    systemctl --user daemon-reload
  fi
fi
# Background jobs: install the timer. The worker starts nothing unless the user has queued a job.
jobs_timer=
if [[ -f "$release/autorouter-jobs.timer" ]]; then
  unit_root="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
  install -d "$unit_root"
  for unit_file in autorouter-jobs.service autorouter-jobs.timer; do
    if [[ -e "$unit_root/$unit_file" ]] && ! cmp -s -- "$unit_root/$unit_file" "$release/$unit_file"; then
      cp -a -- "$unit_root/$unit_file" "$release/rollback/$unit_file"
    fi
    install -m 644 "$release/$unit_file" "$unit_root/$unit_file"
  done
  jobs_timer=1
fi
{
  echo '#!/usr/bin/env bash'; echo 'set -euo pipefail'
  echo 'here=$(cd -- "$(dirname -- "$0")" && pwd)'
  echo 'exec 9>"$here/../../.fusion-release.lock"; flock 9'
  echo '[[ $(readlink "$HOME/.local/bin/autorouter") == "$here/launchers/autorouter" ]] || { echo "This release is no longer active" >&2; exit 1; }'
  if [[ -n $previous && -f "$previous/autorouter-velocity.service" ]]; then
    echo 'restart_service=1'
  else
    echo 'restart_service='
    echo 'if [[ -f "$here/autorouter-velocity.service" && -n ${XDG_RUNTIME_DIR:-} && -S "$XDG_RUNTIME_DIR/bus" ]]; then'
    echo '  systemctl --user disable --now autorouter-velocity.service'
    echo 'fi'
  fi
  if [[ -n $jobs_timer && ! ( -n $previous && -f "$previous/autorouter-jobs.timer" ) ]]; then
    # An older launcher would read "job work" as a prompt, so the timer must not outlive this release.
    echo 'if [[ -n ${XDG_RUNTIME_DIR:-} && -S "$XDG_RUNTIME_DIR/bus" ]]; then'
    echo '  systemctl --user disable --now autorouter-jobs.timer'
    echo '  systemctl --user stop autorouter-jobs.service'
    echo 'fi'
    echo 'rm -f "${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user/"autorouter-jobs.{service,timer}'
  fi
  echo "for a in ${apps[*]}; do"
  echo '  if [[ ! -e "$here/rollback/$a" && ! -L "$here/rollback/$a" ]]; then rm -f "$HOME/.local/bin/$a"; continue; fi'
  echo '  tmp=$(mktemp -d "$HOME/.local/bin/.ar-restore.XXXXXX"); cp -a "$here/rollback/$a" "$tmp/l"; mv -Tf "$tmp/l" "$HOME/.local/bin/$a"; rmdir "$tmp"'
  echo 'done'; echo 'if [[ -n $restart_service && -n ${XDG_RUNTIME_DIR:-} && -S "$XDG_RUNTIME_DIR/bus" ]]; then'
  echo '  systemctl --user try-restart autorouter-velocity.service autorouter-memory.service'
  echo 'fi'
  echo 'echo "Restored previous launchers"'
} > "$release/rollback.sh"
chmod 755 "$release/rollback.sh"
tmp=$(mktemp -d "$HOME/.local/bin/.ar-switch.XXXXXX")
trap 'rm -rf -- "$tmp"' EXIT
for a in "${apps[@]}"; do
  ln -s "$release/launchers/$a" "$tmp/$a"
done
for a in autorouter-admin autorouter-memory-mcp autorouter; do
  mv -Tf "$tmp/$a" "$HOME/.local/bin/$a"
done
rmdir "$tmp"
trap - EXIT
if [[ -n $jobs_timer && -n ${XDG_RUNTIME_DIR:-} && -S "$XDG_RUNTIME_DIR/bus" ]]; then
  systemctl --user daemon-reload
  systemctl --user enable --now autorouter-jobs.timer
fi
if [[ -f "$release/autorouter-velocity.service" && -n ${XDG_RUNTIME_DIR:-} && -S "$XDG_RUNTIME_DIR/bus" ]]; then
  systemctl --user try-restart autorouter-velocity.service
fi
echo "Activated $release (rollback: $release/rollback.sh)"
