#!/usr/bin/env bash
# Install the pinned official package beside other Codex installations.
set -euo pipefail
version=0.177.4
runtime="$HOME/.local/lib/autorouter"
target="$runtime/runtime-codex-$version"
asset=codex-package-x86_64-unknown-linux-musl.tar.zst
checksum=dae7ca47f9cd2835c4e6d7c8f84d8f9dcf3633b4e2f55f77297c40d7708cd65b
[[ $(uname -s) == Linux && $(uname -m) == x86_64 ]] || {
    echo 'The pinned Velocity distribution targets x86_64 Linux.' >&2
    exit 1
}
install -d -m 755 "$runtime"
exec 9>"$runtime/.velocity-codex.lock"
flock 9
verify_package() {
    local package=$1
    [[ -x "$package/bin/codex" && -x "$package/bin/codex-code-mode-host" && \
        -x "$package/bin/codex-exec-server" && -x "$package/codex-resources/bwrap" && \
        -x "$package/codex-path/rg" && $("$package/bin/codex" --version) == "codex-cli $version" ]]
}
if [[ -e "$target" || -L "$target" ]]; then
    [[ -d "$target" && ! -L "$target" && -f "$target/.archive-sha256" && \
        $(cat "$target/.archive-sha256") == "$checksum" ]] && verify_package "$target" || {
        echo "Existing package differs from the pinned release at $target" >&2
        exit 1
    }
    printf '%s\n' "$target"
    exit
fi
stage=$(mktemp -d "$runtime/.velocity-install.XXXXXXXX")
trap 'rm -rf -- "$stage"' EXIT
source_archive=${1:-"$stage/$asset"}
if [[ $# == 0 ]]; then
    curl --fail --silent --show-error --location --retry 2 --max-time 180 \
        "https://github.com/openai/codex/releases/download/rust-v$version/$asset" -o "$source_archive"
fi
printf '%s  %s\n' "$checksum" "$source_archive" | sha256sum --status --check
mkdir "$stage/package"
tar --zstd --extract --file "$source_archive" --directory "$stage/package" --no-same-owner
verify_package "$stage/package"
printf '%s\n' "$checksum" > "$stage/package/.archive-sha256"
mv -T -- "$stage/package" "$target"
printf '%s\n' "$target"
