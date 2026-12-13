#!/bin/bash
# macOS Bash 3.2. Copy this file outside the checkout before registering it.
set -eu
umask 077
export PATH=/usr/bin:/bin:/usr/sbin:/sbin LC_ALL=C
unset CDPATH
LABEL=local.pandaemon.worker
LAUNCHCTL=${PANDAEMON_LAUNCHCTL:-/bin/launchctl}

fail() { printf 'Pandaemon worker: %s\n' "$*" >&2; exit 1; }
path_ok() { [[ $1 = /* && $1 != *[[:cntrl:]]* ]]; }
private() { [ ! -L "$1" ] && [ "$(stat -f '%u %OLp' "$1" 2>/dev/null)" = "$UID $2" ]; }
physical() { (cd -P -- "$1" && pwd -P); }
# Ignore inherited routing, git overrides, shell helpers, and provider credentials.
clean() {
  /usr/bin/env -i HOME="$HOME" PATH="$PATH:/opt/homebrew/bin:/usr/local/bin" LC_ALL=C \
    GIT_TERMINAL_PROMPT=0 GH_PROMPT_DISABLED=1 "$@"
}
git_at() { clean /usr/bin/git -C "$1" "${@:2}"; }
xml() { printf '%s' "$1" | sed -e 's/\&/\&amp;/g' -e 's/</\&lt;/g' -e 's/>/\&gt;/g' -e 's/"/\&quot;/g' -e "s/'/\&apos;/g"; }

if [ "$#" = 1 ]; then ACTION=$1; else ACTION=help; fi
case "$ACTION" in
  install|enable|disable|status|run) ;;
  *) printf 'Usage: %s {install|enable|disable|status}\n' "$0" >&2; exit 2;;
esac
path_ok "$HOME" && [ -d "$HOME" ] && [ "$UID" != 0 ] || fail 'Run as the logged-in user, without sudo.'
HOME=$(physical "$HOME")
REQUESTED="$HOME/Library/Application Support/Pandaemon Worker"
if [ "$ACTION" = install ]; then
  mkdir -p -- "${REQUESTED%/*}"
  parent=$(physical "${REQUESTED%/*}")
  if git_at "$parent" rev-parse --git-dir >/dev/null 2>&1; then fail 'Worker directory must be outside Git checkouts.'; fi
  mkdir -- "$REQUESTED" || fail 'Worker directory already exists; no files were replaced.'
  install -m 700 -- "$0" "$REQUESTED/worker-service.sh"
  : > "$REQUESTED/paused"
  printf 'Worker installed paused. Create worker.conf, then explicitly enable.\n'
  exit
fi
[ -d "$REQUESTED" ] && private "$REQUESTED" 700 || fail 'Expected an owned, non-symlink worker directory with mode 700.'
ROOT=$(physical "$REQUESTED")
path_ok "$ROOT" || fail 'Invalid worker directory.'
cd -- "$ROOT"
if git_at "$ROOT" rev-parse --git-dir >/dev/null 2>&1; then fail 'Worker directory must be outside Git checkouts.'; fi
RUNNER="$ROOT/worker-service.sh"
CONF="$ROOT/worker.conf"
ARMED="$ROOT/armed.conf"
PAUSED="$ROOT/paused"
STATE="$ROOT/state"
LOCK="$ROOT/lock"
CONTROL="$ROOT/control"

# The progress pointer and its pinned input move together, or not at all.
set_state() { printf '%s %s %s\n' "$1" "$entry" "$input" > "$LOCK/state" && mv -f -- "$LOCK/state" "$STATE"; }
get_state() {
  local line extra
  phase=unarmed entry=0 input=
  if [ ! -e "$STATE" ] && [ ! -L "$STATE" ]; then return 0; fi
  if [ -f "$STATE" ] && private "$STATE" 600 && IFS= read -r line < "$STATE"; then
    IFS=' ' read -r phase entry input extra <<< "$line"
    case "$phase" in
      ready|probe-1|probe-2|probe-3|unavailable|in-flight|completed|needs-review)
        if [[ $entry =~ ^[0-7]$ && $input =~ ^[0-9a-f]{40}$ && -z $extra ]]; then return 0; fi;;
    esac
  fi
  phase=invalid entry=0 input=
}
cleanup() {
  if [ "${have_run_lock:-no}" = yes ]; then
    rm -f -- "$LOCK/state" "$LOCK/config" "$LOCK/plist"
    rmdir -- "$LOCK"
  fi
  if [ "${have_control_lock:-no}" = yes ]; then rmdir -- "$CONTROL"; fi
}
trap cleanup EXIT
# A signal is not proof that the CLI and its children have stopped. Leave
# the locks for manual recovery rather than admitting a second invocation.
trap 'trap - EXIT; exit 1' HUP INT TERM
lock() {
  mkdir -- "$LOCK" 2>/dev/null || return 1
  have_run_lock=yes
}
commit_exists() { [ "$(git_at "$repo" rev-parse --verify "$1^{commit}")" = "$1" ]; }
# Extract typed fields from the CLI's machine report without evaluating it or
# passing the raw report (which may contain arbitrary text) in an argv.
receipt_field() { /usr/bin/plutil -extract "$1" raw -expect "$2" -o - - <<< "$result"; }

# Data only: no shell evaluation, defaults for scope, or arbitrary arguments.
load_config() {
  local file=$1 line key val real_repo top mode ids id seen= trusted
  ids= repo= base= home= promote=
  cards=()
  [ -f "$file" ] && private "$file" 600 || return 1
  while IFS= read -r line || [ -n "$line" ]; do
    [[ $line = *=* && $line != *[[:cntrl:]]* ]] || return 1
    key=${line%%=*} val=${line#*=}
    [ -n "$val" ] || return 1
    case "$key" in
      feature_card) [ -z "$ids" ] && [[ $val != *,* ]] || return 1; ids=$val;;
      feature_cards) [ -z "$ids" ] || return 1; ids=$val;;
      repo) [ -z "$repo" ] || return 1; repo=$val;;
      base) [ -z "$base" ] || return 1; base=$val;;
      home) [ -z "$home" ] || return 1; home=$val;;
      promote) [ -z "$promote" ] || return 1; promote=$val;;
      *) return 1;;
    esac
  done < "$file"
  [[ $ids =~ ^[1-9][0-9]{0,17}(,[1-9][0-9]{0,17}){0,7}$ && $base =~ ^[0-9a-f]{40}$ ]] || return 1
  [[ -z $promote || $promote = no || $promote = yes ]] || return 1
  IFS=, read -r -a cards <<< "$ids"
  [ "${#cards[@]}" = 1 ] || [ "$promote" = yes ] || return 1
  for id in "${cards[@]}"; do
    [[ ,$seen, != *,$id,* ]] || return 1
    seen="$seen,$id"
  done
  path_ok "$repo" && path_ok "$home" || return 1
  real_repo=$(physical "$repo") && [ "$real_repo" = "$repo" ] || return 1
  [ "$(physical "$home")" = "$home" ] || return 1
  top=$(git_at "$repo" rev-parse --show-toplevel) && [ "$top" = "$repo" ] || return 1
  case "$ROOT/" in "$repo/"*) return 1;; esac
  commit_exists "$base" || return 1
  cli="$home/bin/panda"
  [ ! -L "$home/bin" ] && [ ! -L "$cli" ] && [ -f "$cli" ] && [ -x "$cli" ] || return 1
  for trusted in "$home" "$home/bin" "$cli"; do
    mode=$(stat -f '%u %OLp' "$trusted") || return 1
    [[ $mode = "$UID "* && ${mode#* } =~ ^[0-7]{3,4}$ ]] || return 1
    (( (8#${mode#* } & 022) == 0 )) || return 1
  done
}

run_worker() {
  local next result reported_card verdict promoted commit
  [ ! -e "$PAUSED" ] && [ ! -L "$PAUSED" ] || return 0
  lock || return 0
  get_state
  case "$phase" in
    ready) next=1;;
    probe-1) next=2;;
    probe-2) next=3;;
    probe-3) set_state unavailable; return;;
    *) return 0;;
  esac
  if ! load_config "$ARMED" || ! private "$CONF" 600 || ! cmp -s -- "$CONF" "$ARMED" ||
    [ "$entry" -ge "${#cards[@]}" ] || ! commit_exists "$input"; then
    set_state needs-review
    return
  fi
  set_state "probe-$next"
  if ! clean "$cli" --home "$home" show </dev/null || ! clean "$cli" --home "$home" develop --help </dev/null; then
    if [ "$next" = 3 ]; then set_state unavailable; fi
    return 0
  fi
  [ ! -e "$PAUSED" ] && [ ! -L "$PAUSED" ] || return 0
  if ! private "$CONF" 600 || ! cmp -s -- "$CONF" "$ARMED"; then set_state needs-review; return; fi
  # Record intent before dispatch. A crash is ambiguous; never retry work here.
  set_state in-flight
  [ ! -e "$PAUSED" ] && [ ! -L "$PAUSED" ] || return 0
  set -- develop --feature-card "${cards[$entry]}" --repo "$repo" --base "$input"
  if [ "$promote" = yes ]; then set -- "$@" --promote; fi
  if ! result=$(clean "$cli" --home "$home" "$@" </dev/null); then
    set_state needs-review
    return
  fi
  if ! reported_card=$(receipt_field feature_card integer) ||
    [ "$reported_card" != "${cards[$entry]}" ] ||
    ! verdict=$(receipt_field verdict string) || [ "$verdict" != passed ] ||
    ! promoted=$(receipt_field promoted bool) ||
    ! commit=$(receipt_field commit string) ||
    [[ ! $commit =~ ^[0-9a-f]{40}$ || $commit = "$input" ]] ||
    ! commit_exists "$commit" || ! git_at "$repo" merge-base --is-ancestor "$input" "$commit"; then
    set_state needs-review
    return
  fi
  if [ "$promote" = yes ]; then
    # Pipeline confirms authoritative main; also require its promised local
    # main update before treating this receipt as a base for the next entry.
    if [ "$promoted" != true ] || [ "$(git_at "$repo" rev-parse --verify refs/heads/main)" != "$commit" ]; then
      set_state needs-review
      return
    fi
    if [ "$((entry + 1))" -lt "${#cards[@]}" ]; then
      entry=$((entry + 1)) input=$commit
      set_state ready
      return
    fi
  elif [ "$promoted" != false ]; then
    set_state needs-review
    return
  fi
  set_state completed
}

if [ "$ACTION" = run ]; then
  [ "$0" = "$RUNNER" ] || fail 'Run only from the installed worker path.'
  # Do not persist CLI or model output (which may contain credentials).
  run_worker >/dev/null 2>&1
  exit
fi
if [ "$ACTION" = status ]; then
  paused=no; if [ -e "$PAUSED" ] || [ -L "$PAUSED" ]; then paused=yes; fi
  locked=no; if [ -d "$LOCK" ]; then locked=yes; fi
  get_state
  printf 'paused=%s state=%s locked=%s entry=%s base=%s\n' "$paused" "$phase" "$locked" "$((entry + 1))" "${input:--}"
  exit
fi

DOMAIN="gui/$UID"
SERVICE="$DOMAIN/$LABEL"
AGENTS="$HOME/Library/LaunchAgents"
PLIST="$AGENTS/$LABEL.plist"
# Validate loaded-job ownership before changing launchd state.
loaded() {
  local output
  output=$("$LAUNCHCTL" print "$SERVICE" 2>/dev/null) || return 1
  if ! printf '%s\n' "$output" | grep -F -x -e "$(printf '\tpath = %s' "$PLIST")" -e "    path = $PLIST" >/dev/null; then
    fail 'A different or unidentifiable job owns the worker label.'
  fi
}

mkdir -- "$CONTROL" 2>/dev/null || fail 'Another control operation is active or interrupted; see recovery instructions.'
have_control_lock=yes
if [ "$ACTION" = disable ]; then
  # Pause even if launchctl fails, and do not wait for the running worker lock.
  (set -C; : > "$PAUSED") 2>/dev/null || { [ -f "$PAUSED" ] && private "$PAUSED" 600 || fail 'Cannot record pause.'; }
  "$LAUNCHCTL" print "$DOMAIN" >/dev/null 2>&1 || fail 'Paused on disk; cannot reach the GUI domain to stop the job.'
  if loaded; then
    "$LAUNCHCTL" disable "$SERVICE" >/dev/null 2>&1 || fail 'Paused on disk; launchd disable failed.'
    "$LAUNCHCTL" bootout "$SERVICE" >/dev/null 2>&1 || fail 'Paused on disk; launchd bootout failed.'
    if loaded; then fail 'Paused on disk; launchd still reports the job loaded.'; fi
  elif [ -f "$PLIST" ]; then
    "$LAUNCHCTL" disable "$SERVICE" >/dev/null 2>&1 || fail 'Paused on disk; launchd disable failed.'
  fi
  printf 'Worker paused; home and work retained.\n'
  exit
fi

# Enable is explicit and approves exactly one snapshot. Require a prior pause
# and unload, including after a terminal state, before any new approval.
[ -f "$PAUSED" ] && private "$PAUSED" 600 || fail 'Disable the previous approval before enabling.'
lock || fail 'Worker busy or interrupted; see the recovery instructions.'
[ -x "$RUNNER" ] && private "$RUNNER" 700 || fail 'Missing trusted installed worker.'
# Snapshot first, then validate the exact bytes that will be used.
[ -f "$CONF" ] && private "$CONF" 600 || fail 'Create the private worker.conf first.'
cat -- "$CONF" > "$LOCK/config"
load_config "$LOCK/config" >/dev/null 2>&1 || fail 'Invalid scope, paths, or CLI.'
clean "$cli" --home "$home" develop --help </dev/null >/dev/null 2>&1 || fail 'Install a panda CLI that supports develop.'
"$LAUNCHCTL" print "$DOMAIN" >/dev/null 2>&1 || fail 'Cannot reach the logged-in user GUI domain.'
if loaded; then fail 'Disable and unload the existing job before enabling.'; fi
mkdir -p -- "$AGENTS"
[ ! -L "$AGENTS" ] && [ "$(physical "$AGENTS")" = "$AGENTS" ] || fail 'LaunchAgents must not be redirected.'
cat > "$LOCK/plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>$LABEL</string>
  <key>ProgramArguments</key><array><string>$(xml "$RUNNER")</string><string>run</string></array>
  <key>RunAtLoad</key><true/>
  <key>StartInterval</key><integer>60</integer>
  <key>StandardOutPath</key><string>/dev/null</string>
  <key>StandardErrorPath</key><string>/dev/null</string>
</dict></plist>
PLIST
/usr/bin/plutil -lint "$LOCK/plist" >/dev/null || fail 'Could not validate the worker plist.'
if [ -e "$PLIST" ] || [ -L "$PLIST" ]; then
  [ -f "$PLIST" ] && private "$PLIST" 600 && cmp -s -- "$PLIST" "$LOCK/plist" || fail 'Refusing to replace a different worker plist.'
else
  (set -C; cat -- "$LOCK/plist" > "$PLIST") || fail 'Could not create the worker plist.'
fi
mv -f -- "$LOCK/config" "$ARMED"
entry=0 input=$base
set_state ready
"$LAUNCHCTL" enable "$SERVICE" >/dev/null 2>&1 || fail 'Launchd enable failed; worker still paused.'
"$LAUNCHCTL" bootstrap "$DOMAIN" "$PLIST" >/dev/null 2>&1 || fail 'Launchd bootstrap failed; worker still paused.'
loaded || fail 'Launchd did not report the worker loaded; worker still paused.'
rm -- "$PAUSED"
printf 'Worker enabled; the next launchd tick can run the approved scope.\n'
