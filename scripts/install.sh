#!/bin/bash
set -eu
SCRIPT_DIR=$(cd "$(dirname "$0")" && pwd -P)
# shellcheck source=scripts/common.sh
. "$SCRIPT_DIR/common.sh"
PLUTIL=${PANDAEMON_PLUTIL:-/usr/bin/plutil}
BINDIR="$SCRIPT_DIR/../target/release"
usage() { printf 'Usage: %s [--home ABSOLUTE_PATH] [--binaries DIRECTORY]\n' "$0"; }
while [ "$#" -gt 0 ]; do
  case "$1" in
    --home) [ "$#" -ge 2 ] || fail '--home requires a path'; HOME_DIR=$2; shift 2;;
    --binaries) [ "$#" -ge 2 ] || fail '--binaries requires a directory'; BINDIR=$2; shift 2;;
    -h|--help) usage; exit 0;;
    *) usage >&2; fail "Unknown argument: $1";;
  esac
done
init_paths
for name in panda panda-supervisor; do [ -f "$BINDIR/$name" ] && [ -x "$BINDIR/$name" ] || fail "Missing executable: $BINDIR/$name"; done
check_domain
if "$LAUNCHCTL" print "$SERVICE" >/dev/null 2>&1; then fail "$SERVICE is already registered; disable or uninstall it before installing."; fi
[ ! -e "$PLIST" ] && [ ! -L "$PLIST" ] || fail "LaunchAgent already exists: $PLIST"
for name in panda panda-supervisor; do [ ! -e "$HOME_DIR/bin/$name" ] && [ ! -L "$HOME_DIR/bin/$name" ] || fail "Installed binary already exists: $HOME_DIR/bin/$name"; done
disabled=$("$LAUNCHCTL" print-disabled "$DOMAIN" 2>&1) || fail "Cannot check disabled launchd jobs: $disabled"
if printf '%s\n' "$disabled" | grep -E '"?local\.pandaemon\.supervisor"?[[:space:]]*=>[[:space:]]*(disabled|true)' >/dev/null; then
  fail "Login job is disabled. If intended, enable it with: launchctl enable $SERVICE"
fi
mkdir -p "$HOME_DIR/bin" "$HOME_DIR/logs" "$AGENTS_DIR"
# Resolve symlinks and relative components so launchd receives absolute stable paths.
HOME_DIR=$(cd "$HOME_DIR" && pwd -P)
AGENTS_DIR=$(cd "$AGENTS_DIR" && pwd -P)
PLIST="$AGENTS_DIR/$LABEL.plist"
valid_path "$HOME_DIR"
valid_path "$AGENTS_DIR"
for name in panda panda-supervisor; do
  [ ! -e "$HOME_DIR/bin/$name" ] && [ ! -L "$HOME_DIR/bin/$name" ] || fail "Installed binary already exists: $HOME_DIR/bin/$name"
  cp -p "$BINDIR/$name" "$HOME_DIR/bin/$name"
done
exe=$(xml_escape "$HOME_DIR/bin/panda-supervisor")
arg=$(xml_escape "$HOME_DIR")
out=$(xml_escape "$HOME_DIR/logs/supervisor.stdout.log")
err=$(xml_escape "$HOME_DIR/logs/supervisor.stderr.log")
# Do not overwrite an existing file, including a dangling symlink.
[ ! -e "$PLIST" ] && [ ! -L "$PLIST" ] || fail "LaunchAgent already exists: $PLIST"
( set -C; cat > "$PLIST" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>$LABEL</string>
  <key>ProgramArguments</key><array><string>$exe</string><string>--home</string><string>$arg</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>StandardOutPath</key><string>$out</string>
  <key>StandardErrorPath</key><string>$err</string>
</dict></plist>
PLIST
) || fail "Could not create $PLIST"
"$PLUTIL" -lint "$PLIST" || fail "Invalid plist; files retained for inspection: $PLIST"
"$LAUNCHCTL" bootstrap "$DOMAIN" "$PLIST" || fail "Registration failed or was denied; files retained at $HOME_DIR and $PLIST. Check launchctl and logs."
tries=0
while [ "$tries" -lt 10 ]; do
  status=$("$LAUNCHCTL" print "$SERVICE" 2>&1) || status=''
  if printf '%s\n' "$status" | grep -E '^[[:space:]]*state = running[[:space:]]*$' >/dev/null && printf '%s\n' "$status" | grep -E '^[[:space:]]*pid = [1-9][0-9]*[[:space:]]*$' >/dev/null; then
    printf 'Installed and started %s\nRecovery CLI: %s/bin/panda\nState: %s\n' "$SERVICE" "$HOME_DIR" "$HOME_DIR"
    exit 0
  fi
  tries=$((tries + 1)); [ "$tries" -ge 10 ] || sleep 1
done
printf '%s\n' "$status" >&2
fail "Registered, but no running supervisor was observed. Inspect $HOME_DIR/logs and launchctl print $SERVICE; files and job retained for diagnosis."
