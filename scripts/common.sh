#!/bin/bash
# Shared by the per-user installer and removal commands. Requires Bash 3.2.
set -eu
LABEL=local.pandaemon.supervisor
LAUNCHCTL=${PANDAEMON_LAUNCHCTL:-/bin/launchctl}
HOME_DIR=${PANDAEMON_HOME:-"$HOME/Library/Application Support/Pandaemon"}
AGENTS_DIR="$HOME/Library/LaunchAgents"

fail() { printf 'Pandaemon: %s\n' "$*" >&2; exit 1; }
absolute() { case "$1" in /*) ;; *) fail "Path must be absolute: $1";; esac; }
valid_path() {
  absolute "$1"
  if printf '%s' "$1" | LC_ALL=C grep -q '[[:cntrl:]]'; then fail 'Paths must not contain control characters.'; fi
}
xml_escape() {
  # Order matters: escape ampersands before introducing entity references.
  printf '%s' "$1" | sed -e 's/\&/\&amp;/g' -e 's/</\&lt;/g' -e 's/>/\&gt;/g' -e 's/"/\&quot;/g' -e "s/'/\&apos;/g"
}
init_paths() {
  valid_path "$HOME_DIR"
  valid_path "$AGENTS_DIR"
  [ -d "$HOME" ] || fail "Home directory does not exist: $HOME"
  DOMAIN="gui/$(id -u)"
  PLIST="$AGENTS_DIR/$LABEL.plist"
  SERVICE="$DOMAIN/$LABEL"
}
check_domain() {
  "$LAUNCHCTL" print "$DOMAIN" >/dev/null 2>&1 || fail "Cannot access launchd domain $DOMAIN. Run in the logged-in user's GUI session."
}
# If present, only touch a job launchd associates with our expected plist.
job_is_ours() {
  job_output=$("$LAUNCHCTL" print "$SERVICE" 2>/dev/null) || return 1
  printf '%s\n' "$job_output" | grep -F -x "    path = $PLIST" >/dev/null 2>&1 && return 0
  # launchctl output normally uses a literal tab, not the two characters backslash-t.
  expected_path=$(printf '\tpath = %s' "$PLIST")
  printf '%s\n' "$job_output" | grep -F -x "$expected_path" >/dev/null 2>&1 || fail "A different or unidentifiable job owns $SERVICE; refusing to change it."
}
