#!/bin/bash
# Real Pandaemon server builds. See tests/release_rehearsal/self-build.md.
set -euo pipefail
with_mac=0
with_recovery=0
while [[ $# -gt 0 ]]; do
    case "$1" in
        --with-mac) with_mac=1 ;;
        --with-recovery) with_recovery=1; with_mac=1 ;;
        *) break ;;
    esac
    shift
done
if [[ $# -lt 2 || $# -gt 3 || $(/usr/bin/uname -s) != Darwin || ! -x /usr/bin/sandbox-exec ]]; then
    echo 'usage (macOS): bash scripts/tests/offline-self-build-rehearsal.sh [--with-mac | --with-recovery] TOOLCHAIN_BIN CARGO_REGISTRY [REV]' >&2
    exit 2
fi
operator_home=$(cd "$HOME" && pwd -P)
source_root=$(cd "$(dirname "$0")/../.." && pwd -P)
toolchain_bin=$(cd "$1" && pwd -P)
registry=$(cd "$2" && pwd -P)
[[ -x "$toolchain_bin/cargo" && -x "$toolchain_bin/rustc" && ${toolchain_bin##*/} == bin ]]
toolchain=${toolchain_bin%/bin}
# Do not exempt an entire operator home from the read rules.
[[ -n "$toolchain" && "$operator_home/" != "$toolchain/"* ]]
umask 077
root=$(mktemp -d /private/tmp/panda-self-build.XXXXXXXX)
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
# Dependency data only: no Cargo config, Git cache, source, or credentials.
cp -R "$registry/index" "$registry/cache" "$root/cargo/registry/"
cp "$source_root/tests/release_rehearsal/"{self_build.py,self_build_worker.py} "$root/"
cd "$root"
clean=(/usr/bin/env -i HOME="$root/home" TMPDIR="$root/tmp"
    PATH="$toolchain_bin:/usr/bin:/bin:/usr/sbin:/sbin" LC_ALL=C
    CARGO_HOME="$root/cargo" CARGO_TARGET_DIR="$root/target" CARGO_NET_OFFLINE=true CARGO_BUILD_JOBS=4
    GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null GIT_ATTR_NOSYSTEM=1
    GIT_TERMINAL_PROMPT=0 GIT_ALLOW_PROTOCOL=)
common='(version 1)
    (allow default)
    (deny network*)
    (deny file-write* (require-all (require-not (subpath (param "RUN"))) (require-not (literal "/dev/null"))))'
# A separate read-only Git invocation can see object data for this archive.
# No checkout hooks, filter drivers, working-tree changes, Git metadata or
# untracked files are included. Only paths needed to build and verify are exported.
archive_git=("${clean[@]}" /usr/bin/sandbox-exec -D "RUN=$root" -p "$common"
    /usr/bin/git --no-replace-objects -c core.attributesFile=/dev/null -C "$source_root")
revision=$("${archive_git[@]}" rev-parse --verify --end-of-options "${3:-HEAD}^{commit}")
source_paths=(Cargo.toml Cargo.lock .gitignore src crates skills
    .github/workflows/verify-integration.yml tests/completed_children.rs
    tests/release_rehearsal/historical_counts.rs tests/scheduler_stall.rs
    tests/fixtures/scheduler_stop.rs)
# Historical revisions do not contain these compile-time assets.
if "${archive_git[@]}" cat-file -e "$revision:web" 2>/dev/null; then
    source_paths+=(web/index.html web/app.js web/style.css)
fi
if (( with_recovery )); then
    # The native writer is built as a lib test; this is a cfg(test) module input.
    source_paths+=(tests/fixtures/transition_fault_hook.rs)
fi
"${archive_git[@]}" archive --format=tar "$revision" -- "${source_paths[@]}" > "$root/source.tar"
mac_policy=
if (( with_mac )); then
    "${archive_git[@]}" archive --format=tar "$revision" -- mac/Sources tests/release_rehearsal/mac_offscreen.swift > "$root/mac.tar"
    mac_policy='(deny mach-lookup (global-name "com.apple.coreservices.launchservicesd"))'
fi
# From here on, even the original checkout and its Git objects are off limits.
"${clean[@]}" /usr/bin/sandbox-exec -D "RUN=$root" -D "OPERATOR_HOME=$operator_home" \
    -D "SOURCE=$source_root" -D "TOOLCHAIN=$toolchain" -p "$common
    (deny file-read* (require-all (subpath (param \"OPERATOR_HOME\"))
        (require-not (subpath (param \"TOOLCHAIN\")))))
    (deny file-read* (subpath (param \"SOURCE\")))
    $mac_policy" \
    /usr/bin/python3 -I "$root/self_build.py" "$root" "$revision" "$with_mac" "$with_recovery" &
driver=$!
wait "$driver"
