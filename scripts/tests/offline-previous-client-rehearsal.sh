#!/bin/bash
# Real previous CLI and server continuity. See tests/release_rehearsal/previous-client.md.
set -euo pipefail
if [[ $# -lt 2 || $# -gt 3 || $(/usr/bin/uname -s) != Darwin || ! -x /usr/bin/sandbox-exec ]]; then
    echo 'usage (macOS): bash scripts/tests/offline-previous-client-rehearsal.sh TOOLCHAIN_BIN CARGO_REGISTRY [CURRENT_REV]' >&2
    exit 2
fi
previous=827883fe605c9f1c77a43661048d00d2fe917f80
operator_home=$(cd "$HOME" && pwd -P)
source_root=$(cd "$(dirname "$0")/../.." && pwd -P)
toolchain_bin=$(cd "$1" && pwd -P)
registry=$(cd "$2" && pwd -P)
[[ -x "$toolchain_bin/cargo" && -x "$toolchain_bin/rustc" && ${toolchain_bin##*/} == bin ]]
toolchain=${toolchain_bin%/bin}
[[ -n "$toolchain" && "$operator_home/" != "$toolchain/"* ]]

umask 077
root=$(mktemp -d /private/tmp/panda-prev-client.XXXXXXXX)
trap 'rm -rf -- "$root"' EXIT
driver=
interrupt() {
    if [[ -n "$driver" ]]; then
        kill -TERM "$driver" 2>/dev/null || true
        wait "$driver" || true
    fi
    exit "$1"
}
trap 'interrupt 130' INT
trap 'interrupt 143' TERM
mkdir -p "$root"/{home,tmp,cargo/registry}
# Only registry dependency data, never Cargo config, Git cache or credentials.
cp -R "$registry/index" "$registry/cache" "$root/cargo/registry/"
cp "$source_root/tests/release_rehearsal/previous_client.py" "$root/"
cd "$root"
clean=(/usr/bin/env -i HOME="$root/home" TMPDIR="$root/tmp"
    PATH="$toolchain_bin:/usr/bin:/bin:/usr/sbin:/sbin" LC_ALL=C PYTHONDONTWRITEBYTECODE=1
    CARGO_HOME="$root/cargo" CARGO_NET_OFFLINE=true CARGO_BUILD_JOBS=4
    GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null GIT_ATTR_NOSYSTEM=1
    GIT_TERMINAL_PROMPT=0 GIT_ALLOW_PROTOCOL= GIT_NO_LAZY_FETCH=1 XCRUN_NO_CACHE=1)
common='(version 1)
    (allow default)
    (deny network*)
    (deny file-write* (require-all (require-not (subpath (param "RUN"))) (require-not (literal "/dev/null"))))'
# Read only local repository metadata and objects; never run a checkout or build here.
metadata=("${clean[@]}" /usr/bin/sandbox-exec -D "RUN=$root" -p "$common"
    /usr/bin/git --no-replace-objects -C "$source_root")
git_dir=$("${metadata[@]}" rev-parse --absolute-git-dir)
common_dir=$("${metadata[@]}" rev-parse --path-format=absolute --git-common-dir)
git_dir=$(cd "$git_dir" && pwd -P)
common_dir=$(cd "$common_dir" && pwd -P)
archive_git=("${clean[@]}" /usr/bin/sandbox-exec -D "RUN=$root" -D "OPERATOR_HOME=$operator_home"
    -D "SOURCE=$source_root" -D "GIT_COMMON=$common_dir" -D "GIT_PARENT=${common_dir%/*}" -p "$common
    (deny file-read-data (require-all
        (require-any (subpath (param \"OPERATOR_HOME\")) (subpath (param \"SOURCE\"))
            (subpath (param \"GIT_PARENT\")))
        (require-not (subpath (param \"GIT_COMMON\")))
        (require-not (subpath (param \"RUN\")))))"
    /usr/bin/git --no-replace-objects --git-dir="$git_dir" -c core.attributesFile=/dev/null)
current=$("${archive_git[@]}" rev-parse --verify --end-of-options "${3:-HEAD}^{commit}")
[[ $current != "$previous" ]]
for pair in "previous:$previous" "current:$current"; do
    revision=${pair#*:}
    source_paths=(Cargo.toml Cargo.lock src crates skills .github/workflows/verify-integration.yml)
    # Historical clients predate the embedded web UI.
    if "${archive_git[@]}" cat-file -e "$revision:web" 2>/dev/null; then
        source_paths+=(web/index.html web/app.js web/style.css)
    fi
    "${archive_git[@]}" archive --format=tar "$revision" -- "${source_paths[@]}" \
        > "$root/${pair%%:*}.tar"
done

# Neither original checkout, Git metadata, nor the real user home is readable here.
"${clean[@]}" /usr/bin/sandbox-exec -D "RUN=$root" -D "OPERATOR_HOME=$operator_home" \
    -D "SOURCE=$source_root" -D "GIT_PARENT=${common_dir%/*}" -D "TOOLCHAIN=$toolchain" -p "$common
    (deny file-read* (require-all (subpath (param \"OPERATOR_HOME\"))
        (require-not (subpath (param \"TOOLCHAIN\")))))
    (deny file-read* (subpath (param \"SOURCE\")) (subpath (param \"GIT_PARENT\")))" \
    /usr/bin/python3 -I "$root/previous_client.py" "$root" "$previous" "$current" &
driver=$!
wait "$driver"
