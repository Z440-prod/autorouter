#!/usr/bin/env bash
# The one verification procedure. Developers and CI run this same script.
# Usage: scripts/verify.sh [all|static|rust|python|portable|install|secrets]...
# Tools: pip install -r scripts/ci/requirements.txt; rustup toolchain install 1.99.1 -c clippy,rustfmt; bubblewrap.
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
export PYTHONDONTWRITEBYTECODE=1
export RUSTUP_TOOLCHAIN=${RUSTUP_TOOLCHAIN:-1.99.1}
PY=${PYTHON:-python3}
GITLEAKS_VERSION=8.30.1
GITLEAKS_SHA=551f6fc83ea457d62a0d98237cbad105af8d557003051f41f3e7ca7b3f2470eb
step() { printf '\n== verify: %s\n' "$*"; }

stage_static() {
  step "static analysis"
  "$PY" -m ruff --version
  "$PY" -m ruff check src tests scripts --select F --no-cache
  for script in install.sh scripts/*.sh config/completion.bash; do bash -n "$script"; done
  "$PY" - <<'PY'
import ast, pathlib, tomllib
for path in pathlib.Path("src").rglob("*.py"):
    ast.parse(path.read_bytes(), str(path))
project = tomllib.loads(pathlib.Path("pyproject.toml").read_text())["project"]
assert project["dependencies"] == [], "the package must not gain undeclared runtime dependencies"
PY
}

stage_rust() {
  step "rust (toolchain $RUSTUP_TOOLCHAIN)"
  cargo fmt --manifest-path tui/Cargo.toml --check
  cargo clippy --release --locked --manifest-path tui/Cargo.toml --all-targets -- -D warnings
  cargo test --release --locked --manifest-path tui/Cargo.toml
  cargo build --release --locked --manifest-path tui/Cargo.toml
  cargo fmt --manifest-path runtime/Cargo.toml --all --check
  cargo clippy --locked --manifest-path runtime/Cargo.toml --workspace --all-targets -- -D warnings
  cargo test --locked --manifest-path runtime/Cargo.toml --workspace
  # The Python tests drive both builds of the runtime.
  cargo build --locked --manifest-path runtime/Cargo.toml
  cargo build --release --locked --manifest-path runtime/Cargo.toml
}

stage_python() {
  step "python regression, integration and terminal tests"
  local tui="${CARGO_TARGET_DIR:-$PWD/tui/target}/release/autorouter-tui"
  [[ -x $tui ]] || { echo "verify: build the interface first (verify.sh rust)" >&2; return 1; }
  command -v bwrap >/dev/null || { echo "verify: bubblewrap is required" >&2; return 1; }
  AUTOROUTER_TUI="$tui" PYTHONPATH="$PWD/src" "$PY" scripts/ci/run_tests.py
  (cd examples/ledger && "$PY" -m unittest)
}

stage_portable() {
  step "portable package install"
  local venv; venv=$(mktemp -d)
  "$PY" -m venv "$venv"
  local bin="$venv/bin"; [[ -d $bin ]] || bin="$venv/Scripts"
  "$bin/python" -m pip install --quiet .
  "$bin/autorouter" hosts
  "$bin/python" -m unittest discover -s tests -p test_universal.py
  (cd examples/ledger && "$bin/python" -m unittest)
}

stage_install() {
  step "fresh install, upgrade from the previous release, rollback"
  local previous home old
  export RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}" CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}"
  home=$(mktemp -d)
  # Fresh machine: install, use, roll back to nothing.
  HOME="$home" ./install.sh
  HOME="$home" "$home/.local/bin/autorouter" toolchain list
  HOME="$home" "$home"/.local/lib/autorouter/releases/*/rollback.sh
  [[ ! -e "$home/.local/bin/autorouter" ]]
  # Upgrade: the newest release tag that is not this commit, then this commit, then roll back to it.
  previous=$(git tag --list 'v[0-9]*' --sort=-creatordate --no-contains HEAD | head -n1)
  [[ -n $previous ]] || { echo "verify: no previous release tag; fetch tags" >&2; return 1; }
  home=$(mktemp -d); old=$(mktemp -d)/previous
  git clone --quiet --shared --branch "$previous" . "$old"
  HOME="$home" "$old/install.sh"
  local before; before=$(readlink "$home/.local/bin/autorouter")
  HOME="$home" ./install.sh
  [[ $(readlink "$home/.local/bin/autorouter") != "$before" ]]
  HOME="$home" "$(dirname -- "$(dirname -- "$(readlink "$home/.local/bin/autorouter")")")/rollback.sh"
  [[ $(readlink "$home/.local/bin/autorouter") == "$before" ]]
  echo "upgrade from $previous and rollback verified"
}

stage_secrets() {
  step "secret scan of the complete history"
  local gitleaks dir
  gitleaks=$(command -v gitleaks || true)
  if [[ -z $gitleaks ]]; then
    [[ $(uname -s)-$(uname -m) == Linux-x86_64 ]] || { echo "verify: install gitleaks $GITLEAKS_VERSION" >&2; return 1; }
    dir=$(mktemp -d)
    curl --fail --location --silent --show-error --retry 3 -o "$dir/gitleaks.tar.gz" \
      "https://github.com/gitleaks/gitleaks/releases/download/v$GITLEAKS_VERSION/gitleaks_${GITLEAKS_VERSION}_linux_x64.tar.gz"
    echo "$GITLEAKS_SHA  $dir/gitleaks.tar.gz" | sha256sum -c -
    tar xf "$dir/gitleaks.tar.gz" -C "$dir" gitleaks
    gitleaks="$dir/gitleaks"
  fi
  "$gitleaks" git --redact=100 --no-banner --log-opts=--all
}

[[ $# -gt 0 ]] || set -- all
for stage in "$@"; do
  case $stage in
    all) for s in static rust python portable install secrets; do "stage_$s"; done ;;
    static|rust|python|portable|install|secrets) "stage_$stage" ;;
    *) echo "verify: unknown stage $stage" >&2; exit 2 ;;
  esac
done
printf '\nverify: passed (%s)\n' "$*"
