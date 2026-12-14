#!/bin/bash
# Run only with locally built binaries; no build, installer, worker, or downloads.
set -euo pipefail
if [[ $# != 1 || $(/usr/bin/uname -s) != Darwin || ! -x /usr/bin/sandbox-exec ]]; then
    echo 'usage (macOS): bash scripts/tests/web-smoke.sh BIN_DIRECTORY' >&2
    exit 2
fi
node=${WEB_SMOKE_NODE:-$(command -v node || true)}
chrome=${WEB_SMOKE_CHROME:-/Applications/Google Chrome.app/Contents/MacOS/Google Chrome}
if [[ $node != /* || $chrome != /* || ! -x $node || ! -x $chrome ]]; then
    echo 'Install nothing: supply absolute paths to existing Node and Chrome binaries.' >&2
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
cd "$root"
# Chrome needs its private profile plus a filesystem-only singleton socket in
# the macOS per-user temp directory. No background network or remote peer can
# bypass the inherited loopback-only OS policy, including non-CDP traffic.
policy='(version 1)
    (allow default)
    (deny network*)
    (allow network-bind (local ip "localhost:*"))
    (allow network-inbound (local ip "localhost:*"))
    (allow network-outbound (remote ip "localhost:*"))
    (allow network-bind (local unix-socket (subpath (param "USER_TMP"))))
    (deny file-read* (subpath (param "REAL_HOME")))
    (deny file-write* (require-all (require-not (subpath (param "RUN")))
        (require-not (subpath (param "USER_TMP"))) (require-not (literal "/dev/null"))))'
/usr/bin/env -i HOME="$root/home" CFFIXED_USER_HOME="$root/home" TMPDIR="$root/tmp/" \
    PATH=/usr/bin:/bin:/usr/sbin:/sbin LC_ALL=C \
    /usr/bin/sandbox-exec -D "RUN=$root" -D "REAL_HOME=$operator_home" -D "USER_TMP=$user_tmp" \
    -p "$policy" "$node" "$root/web-smoke.mjs" "$root" "$chrome" &
driver=$!
wait "$driver"
