#!/bin/bash
set -eu
SCRIPT_DIR=$(cd "$(dirname "$0")" && pwd -P)
# shellcheck source=scripts/common.sh
. "$SCRIPT_DIR/common.sh"
while [ "$#" -gt 0 ]; do
  case "$1" in
    --home) [ "$#" -ge 2 ] || fail '--home requires a path'; HOME_DIR=$2; shift 2;;
    -h|--help) printf 'Usage: %s [--home ABSOLUTE_PATH]\n' "$0"; exit 0;;
    *) fail "Unknown argument: $1";;
  esac
done
init_paths
check_domain
if [ -d "$AGENTS_DIR" ]; then AGENTS_DIR=$(cd "$AGENTS_DIR" && pwd -P); PLIST="$AGENTS_DIR/$LABEL.plist"; fi
# Confirm the plist belongs to this home before touching either the job or binaries.
[ -f "$PLIST" ] && [ ! -L "$PLIST" ] || fail "Expected installed plist not found: $PLIST"
[ -d "$HOME_DIR" ] || fail "Installation home not found: $HOME_DIR"
HOME_DIR=$(cd "$HOME_DIR" && pwd -P)
expected=$(xml_escape "$HOME_DIR/bin/panda-supervisor")
grep -F "<string>$expected</string>" "$PLIST" >/dev/null || fail 'Plist does not point to the specified installation home; refusing removal.'
if job_is_ours; then
  "$LAUNCHCTL" bootout "$DOMAIN" "$PLIST" || fail 'Could not stop login job; no files removed.'
  if "$LAUNCHCTL" print "$SERVICE" >/dev/null 2>&1; then fail 'Job still registered after bootout; no files removed.'; fi
fi
rm "$PLIST"
rm -f "$HOME_DIR/bin/panda" "$HOME_DIR/bin/panda-supervisor"
printf 'Removed login job and installed binaries. Preserved state and logs in %s\n' "$HOME_DIR"
