#!/bin/bash
# Run only with locally built binaries; no build, installer, worker, or downloads.
set -euo pipefail
if [[ $(/usr/bin/uname -s) != Darwin || ! -x /usr/bin/sandbox-exec ]] ||
    ! { [[ $# == 1 ]] || [[ $# == 4 && ( $2 == --ordinary || $2 == --spec ) ]] || [[ $# == 5 && $2 == --mac-parity ]]; }; then
    echo 'usage (macOS): bash scripts/tests/web-smoke.sh BIN_DIRECTORY [{--ordinary|--spec} PLAYWRIGHT_MODULES HEADLESS_SHELL | --mac-parity PLAYWRIGHT_MODULES HEADLESS_SHELL XCTEST_BUNDLE]' >&2
    exit 2
fi
node=${WEB_SMOKE_NODE:-$(command -v node || true)}
chrome=${WEB_SMOKE_CHROME:-/Applications/Google Chrome.app/Contents/MacOS/Google Chrome}
mode=cdp
xctest=
test_bundle=
if [[ $# -ge 4 ]]; then
    mode=${2#--}
    modules=$(cd "$3" && pwd -P)
    shell_binary=$4
    if [[ $shell_binary != /* || ! -x $shell_binary || ! -f $modules/playwright/package.json || ! -f $modules/playwright-core/package.json ]]; then
        echo 'Supply existing Playwright modules and an absolute Chromium headless-shell path.' >&2
        exit 2
    fi
    chrome=$shell_binary
fi
if [[ $mode == mac-parity ]]; then
    bundle=$(cd "$5" && pwd -P)
    xctest=$(/usr/bin/xcrun --find xctest)
    test_bundle=${bundle##*/}
    if [[ ! -x $xctest || ( $test_bundle != PandaemonMacPackageTests.xctest && $test_bundle != PandaemonMacTests.xctest ) ||
          ! -x "$bundle/Contents/MacOS/${test_bundle%.xctest}" ]]; then
        echo 'Supply the locally built PandaemonMac[Package]Tests.xctest bundle and an existing Xcode xctest runner.' >&2
        exit 2
    fi
fi
if [[ $node != /* || $chrome != /* || ! -x $node || ! -x $chrome ]]; then
    echo 'Install nothing: supply absolute paths to existing Node and browser binaries.' >&2
    exit 2
fi
bin=$(cd "$1" && pwd -P)
for name in panda panda-server panda-supervisor; do
    if [[ ! -x "$bin/$name" ]]; then
        echo "Missing locally built executable: $name" >&2
        exit 2
    fi
done
scripts=$(cd "$(dirname "$0")" && pwd -P)
operator_home=$(cd "$HOME" && pwd -P)
user_tmp=$(cd "$(/usr/bin/getconf DARWIN_USER_TEMP_DIR)" && pwd -P)
umask 077
root=$(/usr/bin/mktemp -d /private/tmp/panda-web.XXXXXXXX)
driver=
trap '/bin/rm -rf -- "$root"' EXIT
interrupt() {
    if [[ -n $driver ]]; then
        kill -TERM "$driver" 2>/dev/null || true
        wait "$driver" || true
    fi
    exit "$1"
}
trap 'interrupt 130' INT
trap 'interrupt 143' TERM
mkdir "$root"/{bin,home,tmp}
for name in panda panda-server panda-supervisor; do
    /bin/cp -L "$bin/$name" "$root/bin/$name"
done
/bin/cp "$scripts"/web-smoke{,-chrome}.mjs "$root/"
if [[ $mode != cdp ]]; then
    mkdir "$root/node_modules"
    /bin/cp -RL "$modules"/{playwright,playwright-core} "$root/node_modules/"
    /bin/cp -RL "$(dirname "$shell_binary")" "$root/chromium"
    chrome="$root/chromium/${shell_binary##*/}"
    /bin/cp "$scripts/web-smoke-playwright.mjs" "$root/"
    if [[ $mode == spec ]]; then
        /bin/cp "$scripts/web-smoke-spec.mjs" "$root/"
    fi
fi
if [[ $mode == mac-parity ]]; then
    /bin/cp -RL "$bundle" "$root/$test_bundle"
fi
cd "$root"
# Chrome needs its private profile plus a filesystem-only singleton socket in
# the macOS per-user temp directory. No background network or remote peer can
# bypass the inherited loopback-only OS policy, including non-CDP traffic.
# The intake reader uses a mode-0700 tempfile directory in fixed /tmp,
# deliberately ignoring TMPDIR. Allow only that temporary name shape.
intake_scratch=
if [[ $mode == spec ]]; then
    intake_scratch='(require-not (regex #"^(/private)?/tmp/[.]tmp[A-Za-z0-9][A-Za-z0-9][A-Za-z0-9][A-Za-z0-9][A-Za-z0-9][A-Za-z0-9](/|$)"))'
fi
policy='(version 1)
    (allow default)
    (deny network*)
    (allow network-bind (local ip "localhost:*"))
    (allow network-inbound (local ip "localhost:*"))
    (allow network-outbound (remote ip "localhost:*"))
    (allow network-bind (local unix-socket (subpath (param "USER_TMP"))))
    (deny file-read* (subpath (param "REAL_HOME")))
    (deny file-write* (require-all (require-not (subpath (param "RUN")))
        (require-not (subpath (param "USER_TMP"))) (require-not (literal "/dev/null")) '
policy+="$intake_scratch))"
/usr/bin/env -i HOME="$root/home" CFFIXED_USER_HOME="$root/home" TMPDIR="$root/tmp/" \
    PATH=/usr/bin:/bin:/usr/sbin:/sbin LC_ALL=C \
    /usr/bin/sandbox-exec -D "RUN=$root" -D "REAL_HOME=$operator_home" -D "USER_TMP=$user_tmp" \
    -p "$policy" "$node" "$root/web-smoke.mjs" "$root" "$chrome" "$mode" "$xctest" "$test_bundle" &
driver=$!
wait "$driver"
