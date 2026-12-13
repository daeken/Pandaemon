#!/bin/bash
set -eu
umask 077
export PATH=/usr/bin:/bin:/usr/sbin:/sbin
export GIT_CONFIG_NOSYSTEM=1
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE
SOURCE=$(cd "$(dirname "$0")/.." && pwd -P)/worker-service.sh
TEST_ROOT=$(mktemp -d)
trap 'rm -rf -- "$TEST_ROOT"' EXIT
TEST_ROOT=$(cd "$TEST_ROOT" && pwd -P)
export HOME="$TEST_ROOT/Home & Co"
mkdir -p "$HOME"
worker="$HOME/Library/Application Support/Pandaemon Worker"
service="$worker/worker-service.sh"
plist="$HOME/Library/LaunchAgents/local.pandaemon.worker.plist"
app="$HOME/Persistent State"
repo="$HOME/Repo Space"
fail() { echo "worker test: $*" >&2; exit 1; }
reject() { if "$@" >"$TEST_ROOT/out" 2>&1; then fail 'expected failure'; fi; }
expect_state() { "$service" status | grep -F "state=$1 " >/dev/null || fail "expected state $1"; }
expected_ticks() { [ "$(wc -l < "$app/starts" | tr -d ' ')" = "$1" ] || fail "expected $1 scoped invocations"; }

export PANDAEMON_LAUNCHCTL="$TEST_ROOT/launchctl"
cat > "$PANDAEMON_LAUNCHCTL" <<'SH'
#!/bin/bash
set -eu
label=local.pandaemon.worker
domain=gui/$UID
loaded="$HOME/loaded"
case "$1:$2" in
  "print:$domain") [ ! -e "$HOME/no-domain" ];;
  "print:$domain/$label") [ -f "$loaded" ] && printf '\tpath = %s\n' "$(cat "$loaded")";;
  "enable:$domain/$label"|"disable:$domain/$label") ;;
  "bootstrap:$domain") [ ! -e "$HOME/no-bootstrap" ] && printf '%s\n' "$3" > "$loaded";;
  "bootout:$domain/$label") [ ! -e "$HOME/no-bootout" ] && rm -f "$loaded";;
  *) exit 98;;
esac
SH
chmod 700 "$PANDAEMON_LAUNCHCTL"
mkdir -p "$app/bin" "$repo"
git -C "$repo" init -q
new_commit() { git -C "$repo" -c user.name=Worker -c user.email=worker@example.test commit -qm "$1" --allow-empty; git -C "$repo" rev-parse HEAD; }
base=$(new_commit base)
second=$(new_commit second)
third=$(new_commit third)
printf '%s\n' "$second" > "$app/second"
printf '%s\n' "$third" > "$app/third"
printf '%s\n' 'persistent sentinel' > "$app/state.sqlite"
: > "$app/starts"
: > "$app/probes"
cat > "$app/bin/panda" <<'SH'
#!/bin/bash
set -eu
[ "${OPENAI_API_KEY:-}${PANDA_SOCKET:-}${PANDAEMON_HOME:-}" = '' ] || exit 99
[ "$1" = --home ]
app=$2; shift 2
case "$1" in
  show) printf '.\n' >> "$app/probes"; [ ! -e "$app/offline" ]; exit;;
  develop) if [ "$2" = --help ]; then exit 0; fi;;
  *) exit 98;;
esac
[ "$2" = --feature-card ] && [ "$4" = --repo ] && [ "$6" = --base ]
[ "$5" = "$HOME/Repo Space" ]
[ "$#" = 7 ] || { [ "$#" = 8 ] && [ "$8" = --promote ]; }
printf '%s %s %s\n' "$3" "$7" "${8:-local}" >> "$app/starts"
if [ -f "$app/block" ]; then
  echo "$$" > "$app/child"
  while [ -e "$app/block" ]; do sleep 0.05; done
fi
# Non-feature parent and unresolved pending execution supplied by the fake policy.
if [ "$3" = 36 ] || [ "$3" = 73 ]; then echo 'FAKE_SECRET_DO_NOT_PERSIST' >&2; exit 75; fi
if [ -f "$app/waiting" ]; then echo 'waiting'; exit 0; fi
promoted=false
if [ "$#" = 8 ]; then promoted=true; fi
case "$3" in
  42) commit=$(cat "$app/second");;
  43) commit=$(cat "$app/third");;
  *) exit 97;;
esac
card=$3
if [ -f "$app/wrong-card" ]; then card=58; fi
if [ "$promoted" = true ] && [ ! -f "$app/stale-main" ]; then git -C "$5" update-ref refs/heads/main "$commit"; fi
printf '{"feature_card":%s,"verification_card":99,"commit":"%s","verdict":"passed","run_url":"https://example.test","promoted":%s}\n' "$card" "$commit" "$promoted"
SH
chmod 700 "$app/bin/panda"
export OPENAI_API_KEY=FAKE_SECRET_DO_NOT_PERSIST PANDA_SOCKET=/does/not/exist PANDAEMON_HOME=/does/not/exist
config() {
  (umask 077; printf '%s\n' "$1" "home=$app" "repo=$repo" "base=$base" "promote=$2" > "$worker/worker.conf")
}

# Refuse to place the approval in a checkout, even at the fixed Home-relative path.
mkdir -p "$repo/Fake Home"
reject env HOME="$repo/Fake Home" "$SOURCE" install
[ ! -e "$repo/Fake Home/Library/Application Support/Pandaemon Worker" ]
"$SOURCE" install >/dev/null
[ ! -e "$plist" ] && [ ! -e "$HOME/loaded" ] || fail 'install registered the worker'
"$service" run
expected_ticks 0
reject "$service" enable
config 'feature_cards=42,43' no
reject "$service" enable
config 'feature_cards=42,42' yes
reject "$service" enable
config 'feature_cards=42,43,44,45,46,47,48,49,50' yes
reject "$service" enable
config 'feature_card=42' no
printf '%s\n' 'token=$(touch SHOULD_NOT_EXECUTE)' >> "$worker/worker.conf"
reject "$service" enable
[ ! -e "$worker/SHOULD_NOT_EXECUTE" ] || fail 'config was evaluated'
config 'feature_cards=42,43' yes
chmod 644 "$worker/worker.conf"
reject "$service" enable
chmod 600 "$worker/worker.conf"
ln -s "$worker/worker.conf" "$worker/symlink.conf"
mv "$worker/worker.conf" "$worker/real.conf"
ln -s "$worker/real.conf" "$worker/worker.conf"
reject "$service" enable
rm "$worker/worker.conf"
mv "$worker/real.conf" "$worker/worker.conf"
rm "$worker/symlink.conf"
: > "$HOME/no-domain"
reject "$service" enable
rm "$HOME/no-domain"
printf 'wrong worker plist\n' > "$HOME/loaded"
reject "$service" enable
reject "$service" disable
[ "$(cat "$HOME/loaded")" = 'wrong worker plist' ]
rm "$HOME/loaded"
: > "$HOME/no-bootstrap"
reject "$service" enable
"$service" run
expected_ticks 0
rm "$HOME/no-bootstrap"
"$service" enable >/dev/null
reject "$service" enable
[ "$(/usr/bin/plutil -extract ProgramArguments.0 raw -o - "$plist")" = "$service" ]
[ "$(/usr/bin/plutil -extract ProgramArguments.1 raw -o - "$plist")" = run ]
! grep -Eq 'KeepAlive|Persistent State|Repo Space|FAKE_SECRET' "$plist" || fail 'unexpected plist contents'
"$service" run
expect_state ready
"$service" status | grep -F "entry=2 base=$second" >/dev/null
"$service" run
expect_state completed
"$service" run
expected_ticks 2
[ "$(cat "$app/starts")" = "$(printf '%s\n' "42 $base --promote" "43 $second --promote")" ]
"$service" disable >/dev/null
[ ! -f "$HOME/loaded" ] && [ "$(cat "$app/state.sqlite")" = 'persistent sentinel' ]

# Config drift cannot redirect an approval; retries survive distinct invocations.
config 'feature_card=42' no
"$service" enable >/dev/null
config 'feature_card=43' no
"$service" run
expect_state needs-review
expected_ticks 2
"$service" disable >/dev/null
"$service" enable >/dev/null
: > "$app/offline"
: > "$app/probes"
for tick in 1 2 3 4 5; do "$service" run; done
expect_state unavailable
[ "$(wc -l < "$app/probes" | tr -d ' ')" = 3 ]
rm "$app/offline"
"$service" run
expected_ticks 2
"$service" disable >/dev/null

# #36 and #73 are regression fixtures for pipeline policy, not runner denylist entries.
for fixture in 36 73; do
  config "feature_cards=$fixture,43" yes
  "$service" enable >/dev/null
  "$service" run
  expect_state needs-review
  "$service" run
  "$service" disable >/dev/null
done
expected_ticks 4
config 'feature_cards=42,43' yes
"$service" enable >/dev/null
: > "$app/waiting"
"$service" run
expect_state needs-review
"$service" run
expected_ticks 5
rm "$app/waiting"
"$service" disable >/dev/null
"$service" enable >/dev/null
: > "$app/wrong-card"
"$service" run
expect_state needs-review
"$service" run
expected_ticks 6
rm "$app/wrong-card"
"$service" disable >/dev/null
config 'feature_card=42' no
"$service" enable >/dev/null
"$service" run
expect_state completed
expected_ticks 7
"$service" disable >/dev/null

# The overlapping invocation must not reach the CLI; pause also survives bootout failure.
config 'feature_card=42' no
"$service" enable >/dev/null
: > "$app/block"
"$service" run > "$TEST_ROOT/run-output" 2>&1 &
runner=$!
for i in {1..100}; do [ ! -e "$app/child" ] || break; sleep 0.05; done
[ -e "$app/child" ] || fail 'worker did not start'
"$service" run
expected_ticks 8
expect_state in-flight
: > "$HOME/no-bootout"
reject "$service" disable
[ -f "$worker/paused" ]
rm "$HOME/no-bootout"
"$service" disable >/dev/null
# Simulate loss of the launcher while its child is still active (no launchd involved).
kill -KILL "$runner"
wait "$runner" 2>/dev/null || :
reject "$service" enable
rm "$app/block"
for i in {1..100}; do if ! kill -0 "$(cat "$app/child")" 2>/dev/null; then break; fi; sleep 0.05; done
if kill -0 "$(cat "$app/child")" 2>/dev/null; then fail 'fake child did not exit'; fi
"$service" run
expected_ticks 8
expect_state in-flight
[ -d "$worker/lock" ]
! grep -R -q 'FAKE_SECRET_DO_NOT_PERSIST' "$worker" "$TEST_ROOT/run-output" "$TEST_ROOT/out" || fail 'secret leaked'
printf 'Worker service tests passed.\n'
