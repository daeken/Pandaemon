#!/bin/bash
# Use only an existing Playwright installation and Chromium headless shell.
set -euo pipefail
node=${WEB_SMOKE_NODE:-$(command -v node || true)}
if [[ $# != 2 || ! -x /usr/bin/sandbox-exec || $node != /* || ! -x $node || $2 != /* || ! -x $2 ]]; then
    echo 'usage (macOS): bash scripts/tests/web-project-switching.sh PLAYWRIGHT_MODULES ABSOLUTE_HEADLESS_SHELL' >&2
    exit 2
fi
modules=$(cd "$1" && pwd -P)
chrome=$2
scripts=$(cd "$(dirname "$0")" && pwd -P)
operator_home=$(cd "$HOME" && pwd -P)
umask 077
root=$(/usr/bin/mktemp -d /private/tmp/panda-projects.XXXXXXXX)
trap '/bin/rm -rf -- "$root"' EXIT
mkdir "$root"/{home,tmp,node_modules,web}
/bin/cp -RL "$modules"/{playwright,playwright-core} "$root/node_modules/"
/bin/cp -RL "$(dirname "$chrome")" "$root/chromium"
/bin/cp "$scripts/../../web"/{index.html,app.js,style.css} "$root/web/"
/bin/cp "$scripts"/{web-project-switching,web-smoke-playwright}.mjs "$root/"
cd "$root"
policy='(version 1)
    (allow default)
    (deny network*)
    (deny file-read* (subpath (param "REAL_HOME")))
    (deny file-write* (require-all (require-not (subpath (param "RUN"))) (require-not (literal "/dev/null"))))'
/usr/bin/env -i HOME="$root/home" CFFIXED_USER_HOME="$root/home" TMPDIR="$root/tmp/" PATH=/usr/bin:/bin LC_ALL=C \
    /usr/bin/sandbox-exec -D "RUN=$root" -D "REAL_HOME=$operator_home" -p "$policy" \
    "$node" "$root/web-project-switching.mjs" "$root/chromium/${chrome##*/}"
