#!/bin/bash
# Isolated packaging checks: no GUI, live CLI calls, or host data changes.
set -eu
ROOT=$(cd "$(dirname "$0")/../.." && pwd -P)
TEST_ROOT=$(mktemp -d "${TMPDIR:-/tmp}/pandaemon-package-test.XXXXXX")
trap 'rm -rf "$TEST_ROOT"' EXIT
PACKAGER="$ROOT/scripts/package-mac.sh"
APP_HOME="$TEST_ROOT/Home & <Test>"
APP_CLI="$TEST_ROOT/CLI & <Test>/panda"
APP="$TEST_ROOT/Output & <Test>/Pandaemon.app"
mkdir -p "$APP_HOME" "$(dirname "$APP_CLI")"
printf 'keep home data' > "$APP_HOME/sentinel"
printf '#!/bin/sh\nexit 42\n' > "$APP_CLI"
chmod +x "$APP_CLI"
PANDAEMON_CLI= "$PACKAGER" --home "$APP_HOME" --cli "$APP_CLI" --binary /usr/bin/true --output "$APP" >/dev/null
PLIST="$APP/Contents/Info.plist"
/usr/bin/plutil -lint "$PLIST" >/dev/null
[ "$(/usr/bin/plutil -extract CFBundleIdentifier raw -o - "$PLIST")" = 'local.pandaemon.development' ]
[ "$(/usr/bin/plutil -extract CFBundleExecutable raw -o - "$PLIST")" = 'PandaemonMac' ]
[ "$(/usr/bin/plutil -extract LSEnvironment.PANDAEMON_HOME raw -o - "$PLIST")" = "$APP_HOME" ]
[ "$(/usr/bin/plutil -extract LSEnvironment.PANDAEMON_CLI raw -o - "$PLIST")" = "$APP_CLI" ]
[ -x "$APP/Contents/MacOS/PandaemonMac" ]
/usr/bin/codesign --verify --strict "$APP"
/usr/bin/codesign -dv --verbose=2 "$APP" 2>&1 | grep -q 'Signature=adhoc'
[ "$(cat "$APP_HOME/sentinel")" = 'keep home data' ]
# Never replace even our own output, an unrelated directory, a file, or a symlink.
if PANDAEMON_CLI= "$PACKAGER" --home "$APP_HOME" --binary /usr/bin/true --output "$APP" >/dev/null 2>&1; then echo 'Existing app was replaced' >&2; exit 1; fi
OTHER="$TEST_ROOT/other.app"
mkdir "$OTHER"
printf 'keep unrelated data' > "$OTHER/sentinel"
if PANDAEMON_CLI= "$PACKAGER" --home "$APP_HOME" --binary /usr/bin/true --output "$OTHER" >/dev/null 2>&1; then echo 'Existing directory was replaced' >&2; exit 1; fi
[ "$(cat "$OTHER/sentinel")" = 'keep unrelated data' ]
printf 'file sentinel' > "$TEST_ROOT/file.app"
if PANDAEMON_CLI= "$PACKAGER" --home "$APP_HOME" --binary /usr/bin/true --output "$TEST_ROOT/file.app" >/dev/null 2>&1; then echo 'Existing file was replaced' >&2; exit 1; fi
[ "$(cat "$TEST_ROOT/file.app")" = 'file sentinel' ]
ln -s "$TEST_ROOT/missing" "$TEST_ROOT/link.app"
if PANDAEMON_CLI= "$PACKAGER" --home "$APP_HOME" --binary /usr/bin/true --output "$TEST_ROOT/link.app" >/dev/null 2>&1; then echo 'Existing symlink was replaced' >&2; exit 1; fi
[ -L "$TEST_ROOT/link.app" ]
if PANDAEMON_CLI= "$PACKAGER" --home relative --binary /usr/bin/true --output "$TEST_ROOT/bad.app" >/dev/null 2>&1; then echo 'Relative home accepted' >&2; exit 1; fi
if PANDAEMON_CLI= "$PACKAGER" --home "$APP_HOME" --binary relative --output "$TEST_ROOT/bad.app" >/dev/null 2>&1; then echo 'Relative binary accepted' >&2; exit 1; fi
if PANDAEMON_CLI= "$PACKAGER" --home "$APP_HOME" --cli relative --binary /usr/bin/true --output "$TEST_ROOT/bad.app" >/dev/null 2>&1; then echo 'Relative CLI accepted' >&2; exit 1; fi
[ ! -e "$TEST_ROOT/bad.app" ]
# If no CLI is supplied, derive it from the explicit home.
DEFAULT_APP="$TEST_ROOT/Default.app"
PANDAEMON_CLI= "$PACKAGER" --home "$APP_HOME" --binary /usr/bin/true --output "$DEFAULT_APP" >/dev/null
[ "$(/usr/bin/plutil -extract LSEnvironment.PANDAEMON_CLI raw -o - "$DEFAULT_APP/Contents/Info.plist")" = "$APP_HOME/bin/panda" ]
printf 'Packaging tests passed.\n'
