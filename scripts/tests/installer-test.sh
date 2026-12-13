#!/bin/bash
# Isolated integration test. Never calls the real launchctl.
set -eu
SCRIPTS=$(cd "$(dirname "$0")/.." && pwd -P)
TEST_ROOT=$(mktemp -d "${TMPDIR:-/tmp}/pandaemon-installer.XXXXXX")
trap 'rm -rf "$TEST_ROOT"' EXIT
export HOME="$TEST_ROOT/User & Example"
export FAKE_STATE="$TEST_ROOT/launchctl-state"
export PANDAEMON_LAUNCHCTL="$TEST_ROOT/launchctl"
mkdir -p "$HOME" "$TEST_ROOT/build" "$TEST_ROOT/mockbin"
for name in panda panda-supervisor; do printf '#!/bin/bash\nexit 0\n' > "$TEST_ROOT/build/$name"; chmod +x "$TEST_ROOT/build/$name"; done
cat > "$PANDAEMON_LAUNCHCTL" <<'MOCK'
#!/bin/bash
set -eu
case "$1" in
  print-disabled) [ "${DENY_DISABLED:-0}" = 0 ] || exit 1; printf '"local.pandaemon.supervisor" => %s\n' "$(cat "$FAKE_STATE.disabled" 2>/dev/null || printf enabled)";;
  print)
    case "$2" in
      */local.pandaemon.supervisor)
        [ -f "$FAKE_STATE" ] || exit 1
        printf '\tpath = %s\n' "$(cat "$FAKE_STATE")"
        if [ "${NOT_RUNNING:-0}" = 0 ]; then printf '\tstate = running\n\tpid = 123\n'; else printf '\tstate = waiting\n'; fi;;
      *) [ "${DENY_DOMAIN:-0}" = 0 ] || exit 1;;
    esac;;
  bootstrap) [ "${DENY_BOOTSTRAP:-0}" = 0 ] || exit 1; printf '%s' "$3" > "$FAKE_STATE";;
  disable) printf disabled > "$FAKE_STATE.disabled";;
  bootout) rm -f "$FAKE_STATE";;
  *) printf 'Unexpected launchctl call: %s\n' "$*" >&2; exit 1;;
esac
MOCK
chmod +x "$PANDAEMON_LAUNCHCTL"
# Avoid the startup polling delay in the failure case.
printf '#!/bin/bash\nexit 0\n' > "$TEST_ROOT/mockbin/sleep"
chmod +x "$TEST_ROOT/mockbin/sleep"
export PATH="$TEST_ROOT/mockbin:$PATH"
INSTALL_HOME="$HOME/Library/Application Support/Pandaemon"
PLIST="$HOME/Library/LaunchAgents/local.pandaemon.supervisor.plist"
"$SCRIPTS/install.sh" --binaries "$TEST_ROOT/build"
/usr/bin/plutil -lint "$PLIST"
grep -F '<string>--home</string>' "$PLIST" >/dev/null
grep -F 'User &amp; Example/Library/Application Support/Pandaemon/bin/panda-supervisor' "$PLIST" >/dev/null
[ -x "$INSTALL_HOME/bin/panda" ]
if "$SCRIPTS/install.sh" --binaries "$TEST_ROOT/build" >/dev/null 2>&1; then echo 'Existing installation was overwritten' >&2; exit 1; fi
mkdir -p "$INSTALL_HOME/state"
printf 'keep' > "$INSTALL_HOME/state/record"
# Refuse to stop a different registered job using the same label.
printf '%s' "$TEST_ROOT/foreign.plist" > "$FAKE_STATE"
if "$SCRIPTS/disable.sh" >/dev/null 2>&1; then echo 'Foreign job was changed' >&2; exit 1; fi
[ "$(cat "$FAKE_STATE")" = "$TEST_ROOT/foreign.plist" ]
printf '%s' "$(cd "$(dirname "$PLIST")" && pwd -P)/$(basename "$PLIST")" > "$FAKE_STATE"
if "$SCRIPTS/uninstall.sh" --home "$TEST_ROOT" >/dev/null 2>&1; then echo 'Wrong home was removed' >&2; exit 1; fi
"$SCRIPTS/disable.sh"
[ ! -f "$FAKE_STATE" ] && [ -f "$PLIST" ]
"$SCRIPTS/uninstall.sh"
[ ! -e "$PLIST" ] && [ ! -e "$INSTALL_HOME/bin/panda" ] && [ "$(cat "$INSTALL_HOME/state/record")" = keep ]
if "$SCRIPTS/install.sh" --binaries "$TEST_ROOT/build" >/dev/null 2>&1; then echo 'Disabled job was not reported' >&2; exit 1; fi
rm -f "$FAKE_STATE.disabled"
if NOT_RUNNING=1 "$SCRIPTS/install.sh" --binaries "$TEST_ROOT/build" >/dev/null 2>&1; then echo 'Startup failure was not reported' >&2; exit 1; fi
[ -f "$PLIST" ] && [ -f "$FAKE_STATE" ]
"$SCRIPTS/uninstall.sh"
if DENY_DOMAIN=1 "$SCRIPTS/install.sh" --binaries "$TEST_ROOT/build" >/dev/null 2>&1; then echo 'Denied domain was not reported' >&2; exit 1; fi
[ ! -e "$PLIST" ]
CUSTOM_HOME="$TEST_ROOT/Custom & Home"
if DENY_BOOTSTRAP=1 "$SCRIPTS/install.sh" --home "$CUSTOM_HOME" --binaries "$TEST_ROOT/build" >/dev/null 2>&1; then echo 'Denied registration was not reported' >&2; exit 1; fi
[ -f "$PLIST" ] && [ -x "$CUSTOM_HOME/bin/panda" ]
"$SCRIPTS/uninstall.sh" --home "$CUSTOM_HOME"
printf 'Installer tests passed.\n'
