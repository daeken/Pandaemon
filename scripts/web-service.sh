#!/bin/bash
# macOS Bash 3.2; manages only the hosted web LaunchAgent.
set -euo pipefail
umask 077
export PATH=/usr/bin:/bin:/usr/sbin:/sbin LC_ALL=C
unset CDPATH

LABEL=local.pandaemon.web
URL=http://127.0.0.1:17451/
fail() { printf 'Pandaemon web: %s\n' "$*" >&2; exit 1; }
usage() {
  printf 'Usage: %s {install|status|restart|disable|rollback} --home PATH [--dry-run (install only)]\n' "$0"
}
path_ok() { [[ $1 = /* && $1 != *[[:cntrl:]]* ]]; }
present() { [ -e "$1" ] || [ -L "$1" ]; }
physical() { (cd -P -- "$1" && pwd -P); }
owned() {
  local mode
  [ ! -L "$1" ] && mode=$(stat -f '%u %OLp' "$1" 2>/dev/null) || return 1
  [[ $mode = "$UID "* && ${mode#* } =~ ^[0-7]{3,4}$ ]] || return 1
  (( (8#${mode#* } & 022) == 0 ))
}
xml() { printf '%s' "$1" | sed -e 's/\&/\&amp;/g' -e 's/</\&lt;/g' -e 's/>/\&gt;/g' -e 's/"/\&quot;/g' -e "s/'/\&apos;/g"; }

ACTION=${1:-}
case "$ACTION" in
  install|status|restart|disable|rollback) shift ;;
  -h|--help) usage; exit 0 ;;
  *) usage >&2; exit 2 ;;
esac
shared='' dry=no
while [ "$#" -gt 0 ]; do
  case "$1" in
    --home)
      if ! { [ "$#" -ge 2 ] && [ -z "$shared" ] && path_ok "$2"; }; then fail 'Pass one absolute --home path.'; fi
      shared=$2; shift 2 ;;
    --dry-run) [ "$ACTION" = install ] && [ "$dry" = no ] || fail '--dry-run is for install only.'; dry=yes; shift ;;
    *) usage >&2; exit 2 ;;
  esac
done
[ "$(uname -s)" = Darwin ] && [ "$UID" != 0 ] && [ "$UID" = "$EUID" ] || fail 'Run on macOS, as the logged-in user without sudo.'
[ -n "$shared" ] || fail 'Pass the existing shared Pandaemon --home path.'
if ! { path_ok "${HOME:-}" && account=$(physical "$HOME") && path_ok "$account" && owned "$account"; }; then
  fail 'Expected a secure macOS account HOME.'
fi
if [ -d "$shared" ]; then
  shared=$(physical "$shared") || fail 'Cannot resolve shared Pandaemon home.'
  path_ok "$shared" || fail 'Invalid canonical Pandaemon home path.'
fi
cli="$shared/bin/panda"
DOMAIN="gui/$UID"
JOB="$DOMAIN/$LABEL"
LIBRARY="$account/Library"
AGENTS="$LIBRARY/LaunchAgents"
PLIST="$AGENTS/$LABEL.plist"
LOCK="$AGENTS/.$LABEL.lock"

plist() {
  cat <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>$LABEL</string>
  <key>ProgramArguments</key><array>
    <string>/usr/bin/env</string><string>-i</string>
    <string>HOME=$(xml "$account")</string><string>PATH=$PATH</string>
    <string>$(xml "$cli")</string><string>--home</string><string>$(xml "$shared")</string>
    <string>web</string><string>--hosted</string>
  </array>
  <key>LimitLoadToSessionType</key><string>Aqua</string>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>ThrottleInterval</key><integer>15</integer>
  <key>Umask</key><integer>63</integer>
  <key>SoftResourceLimits</key><dict><key>Core</key><integer>0</integer></dict>
  <key>StandardInPath</key><string>/dev/null</string>
  <key>StandardOutPath</key><string>/dev/null</string>
  <key>StandardErrorPath</key><string>/dev/null</string>
</dict></plist>
PLIST
}

if [ "$ACTION" = install ]; then
  # Refuse empty or new homes. Only the existing supervisor owns this state.
  if ! { [ -d "$shared" ] && owned "$shared" && [ -d "$shared/bin" ] && owned "$shared/bin" &&
    [ -f "$cli" ] && [ -x "$cli" ] && owned "$cli" &&
    [ -d "$shared/clients" ] && owned "$shared/clients" &&
    [ -f "$shared/journal.json" ] && owned "$shared/journal.json"; }; then
    fail 'Expected a secure existing Pandaemon home (clients, journal.json and executable bin/panda).'
  fi
  if [ "$dry" = yes ]; then
    rendered=$(plist)
    printf '%s\n' "$rendered" | /usr/bin/plutil -lint - >/dev/null || fail 'Invalid web plist.'
    printf '%s\n' "$rendered"
    exit
  fi
  help=$(/usr/bin/env -i HOME="$account" PATH="$PATH" "$cli" --home "$shared" web --help </dev/null 2>/dev/null) ||
    fail 'Cannot check the installed panda web command.'
  grep -Eq '^[[:space:]]+--hosted([[:space:]]|$)' <<< "$help" || fail 'Install a panda CLI with the hosted web option first.'
  if ! present "$LIBRARY"; then mkdir -- "$LIBRARY"; fi
fi

if present "$LIBRARY" && ! { [ -d "$LIBRARY" ] && owned "$LIBRARY"; }; then
  fail 'Expected a secure user Library directory.'
fi
if [ "$ACTION" = install ] && ! present "$AGENTS"; then mkdir -- "$AGENTS"; fi
if present "$AGENTS"; then
  if ! { [ -d "$AGENTS" ] && owned "$AGENTS"; }; then fail 'Expected a secure user LaunchAgents directory.'; fi
  if [ "$ACTION" != status ]; then
    mkdir -- "$LOCK" 2>/dev/null || fail 'Another operation is active or interrupted; see docs/web-service.md.'
    trap 'rm -f -- "$LOCK/plist"; rmdir -- "$LOCK"' EXIT
    trap 'exit 1' HUP INT TERM
  fi
fi
installed=no
if present "$PLIST"; then
  if ! { [ -f "$PLIST" ] && owned "$PLIST" && [ "$(stat -f %OLp "$PLIST")" = 600 ] &&
    cmp -s "$PLIST" <(plist); }; then
    fail 'Refusing to manage a different plist; check --home and the installed definition.'
  fi
  installed=yes
fi

ctl() { /usr/bin/env -i PATH="$PATH" LC_ALL=C /bin/launchctl "$@"; }
ctl print "$DOMAIN" >/dev/null 2>&1 || fail 'Cannot reach the user GUI domain. Use a logged-in macOS session.'
loaded() {
  job_info=$(ctl print "$JOB" 2>/dev/null) || return 1
  if ! { [ "$installed" = yes ] && grep -Fqx \
    -e "$(printf '\tpath = %s' "$PLIST")" -e "    path = $PLIST" <<< "$job_info"; }; then
    fail 'Another or unidentifiable job owns the web label.'
  fi
}
listening() {
  local pid
  pid=$(printf '%s\n' "$job_info" | awk '$1 == "pid" && $2 == "=" && NF == 3 { print $3 }')
  [[ $pid =~ ^[1-9][0-9]*$ ]] || return 1
  # Match the managed process, not an unrelated response from the same port.
  /usr/sbin/lsof -nP -a -p "$pid" -iTCP:17451 -sTCP:LISTEN -Fn 2>/dev/null |
    awk '/^n/ { if ($0 == "n127.0.0.1:17451") ok=1; else bad=1 } END { exit !(ok && !bad) }'
}
wait_for_listener() {
  local attempts=0
  while [ "$attempts" -lt 20 ]; do
    if loaded && listening; then return 0; fi
    sleep 1
    attempts=$((attempts+1))
  done
  return 1
}
stop_job() {
  # Check ownership again before touching the persistent override.
  loaded || :
  ctl disable "$JOB" >/dev/null 2>&1 || fail 'Could not disable login startup.'
  if loaded; then
    ctl bootout "$JOB" >/dev/null 2>&1 || fail 'Login startup disabled, but bootout failed; retry disable.'
    if loaded; then fail 'Login startup disabled, but the job is still loaded; retry disable.'; fi
  fi
}

was_loaded=no
if loaded; then was_loaded=yes; fi
case "$ACTION" in
  status)
    ready=no
    if [ "$was_loaded" = yes ] && listening; then ready=yes; fi
    printf 'installed=%s loaded=%s listening=%s url=%s\n' "$installed" "$was_loaded" "$ready" "$URL"
    [ "$ready" = yes ]
    ;;
  disable|rollback)
    if [ "$installed" = yes ]; then
      stop_job
      if [ "$ACTION" = rollback ]; then rm -- "$PLIST"; fi
    fi
    if [ "$ACTION" = rollback ]; then
      printf 'Hosted web removed; shared home and other services untouched.\n'
    else
      printf 'Hosted web disabled; shared home retained.\n'
    fi
    ;;
  restart)
    [ "$was_loaded" = yes ] || fail 'Hosted web is not loaded; use install to enable it.'
    ctl kickstart -k "$JOB" >/dev/null 2>&1 || fail 'Could not restart hosted web.'
    wait_for_listener || fail 'Restarted job did not listen on 127.0.0.1:17451; see docs/web-service.md.'
    printf '%s\n' "$URL"
    ;;
  install)
    if [ "$was_loaded" = yes ]; then
      ctl enable "$JOB" >/dev/null 2>&1 || fail 'Could not enable login startup.'
      wait_for_listener || fail 'Existing job is not listening on 127.0.0.1:17451; see docs/web-service.md.'
    else
      if /usr/sbin/lsof -nP -iTCP:17451 -sTCP:LISTEN -t >/dev/null 2>&1; then
        fail 'TCP port 17451 is occupied. Stop the other listener yourself before installing.'
      fi
      new=no
      if [ "$installed" = no ]; then
        plist > "$LOCK/plist"
        /usr/bin/plutil -lint "$LOCK/plist" >/dev/null || fail 'Invalid web plist.'
        ln -- "$LOCK/plist" "$PLIST" || fail 'Could not publish the web plist without replacing a file.'
        new=yes
        installed=yes
      fi
      if ! { ctl enable "$JOB" && ctl bootstrap "$DOMAIN" "$PLIST"; } >/dev/null 2>&1 || ! wait_for_listener; then
        stop_job
        if [ "$new" = yes ]; then rm -- "$PLIST"; fi
        fail 'Hosted web did not start; login startup disabled. See docs/web-service.md.'
      fi
    fi
    printf 'Hosted web enabled for login: %s\n' "$URL"
    ;;
esac
