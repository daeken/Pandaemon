#!/bin/bash
set -eu
SCRIPT_DIR=$(cd "$(dirname "$0")" && pwd -P)
# shellcheck source=scripts/common.sh
. "$SCRIPT_DIR/common.sh"
[ "$#" -eq 0 ] || fail 'Usage: disable.sh (uses the current user login domain)'
init_paths
check_domain
# Resolve an existing LaunchAgents directory as launchctl reports a physical path.
if [ -d "$AGENTS_DIR" ]; then AGENTS_DIR=$(cd "$AGENTS_DIR" && pwd -P); PLIST="$AGENTS_DIR/$LABEL.plist"; fi
if job_is_ours; then
  "$LAUNCHCTL" disable "$SERVICE" || fail 'Could not disable login job; it remains registered.'
  "$LAUNCHCTL" bootout "$DOMAIN" "$PLIST" || fail 'Job disabled but could not be stopped; inspect launchctl.'
else
  [ -f "$PLIST" ] || fail "No installed LaunchAgent found at $PLIST"
  "$LAUNCHCTL" disable "$SERVICE" || fail 'Could not disable login job.'
fi
printf 'Disabled %s. Files and data remain in place.\n' "$SERVICE"
