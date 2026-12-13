#!/bin/bash
# Run the focused release rehearsal with no network and no writes outside a
# private temporary root. Inputs are an installed toolchain's bin directory
# (not rustup shims) and the registry directory of an already-warm Cargo cache.
set -euo pipefail
if [[ $# != 2 || $(uname -s) != Darwin || ! -x /usr/bin/sandbox-exec ]]; then
    echo 'usage (macOS): bash scripts/tests/offline-release-rehearsal.sh TOOLCHAIN_BIN CARGO_REGISTRY' >&2
    exit 2
fi
operator_home=$(cd "$HOME" && pwd -P)
source_root=$(cd "$(dirname "$0")/../.." && pwd -P)
toolchain_bin=$(cd "$1" && pwd -P)
registry=$(cd "$2" && pwd -P)
[[ -x "$toolchain_bin/cargo" && -x "$toolchain_bin/rustc" ]]
umask 077
root=$(mktemp -d /private/tmp/panda-release.XXXXXXXX)
trap 'rm -rf -- "$root"' EXIT
mkdir -p "$root"/{home,tmp,cargo/registry,work}
# Only copy dependency data, never config.toml, credentials, or Git state.
cp -R "$registry/index" "$registry/cache" "$root/cargo/registry/"
# Run Cargo from the private root so it doesn't discover real-home or
# checkout-ancestor Cargo configuration.
cd "$root/work"
/usr/bin/env -i HOME="$root/home" TMPDIR="$root/tmp" \
    PATH="$toolchain_bin:/usr/bin:/bin:/usr/sbin:/sbin" \
    CARGO_HOME="$root/cargo" CARGO_TARGET_DIR="$root/target" CARGO_NET_OFFLINE=true \
    CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_PROFILE_DEV_STRIP=none CARGO_PROFILE_TEST_STRIP=none \
    GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null \
    /usr/bin/sandbox-exec -D "RUN=$root" -D "OPERATOR_HOME=$operator_home" -D "SOURCE=$source_root" -D "TOOLCHAIN=${toolchain_bin%/bin}" -p '
        (version 1)
        (allow default)
        (deny network*)
        (deny file-write* (require-all (require-not (subpath (param "RUN"))) (require-not (literal "/dev/null"))))
        (deny file-read* (require-all (subpath (param "OPERATOR_HOME"))
            (require-not (subpath (param "SOURCE"))) (require-not (subpath (param "TOOLCHAIN")))))' \
    "$toolchain_bin/cargo" test --offline --locked --manifest-path "$source_root/Cargo.toml" \
    --test recovery release_rehearsal::handover_bad_trial_then_verified_ship_on_same_board -- --exact --nocapture
