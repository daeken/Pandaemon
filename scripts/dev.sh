#!/bin/bash
# Development host for a checkout. No login registration or global configuration.
set -euo pipefail
umask 077
root=$(cd "$(dirname "$0")/.." && pwd -P)
cd "$root"
export PATH="$HOME/.cargo/bin:$PATH"
export PANDAEMON_HOME="${PANDAEMON_HOME:-$root/.pandaemon/host}"
export PANDAEMON_CLI="$PANDAEMON_HOME/bin/panda"
supervisor="$PANDAEMON_HOME/bin/panda-supervisor"
action=${1:-status}
if [ "$#" -gt 0 ]; then shift; fi

running() {
  grep -q '"supervisor_running": true' <<< "$("$PANDAEMON_CLI" status)"
}

case "$action" in
  start)
    mkdir -p "$PANDAEMON_HOME/bin" "$PANDAEMON_HOME/logs"
    if [ ! -x "$PANDAEMON_CLI" ] || [ ! -x "$supervisor" ]; then
      cargo build --locked --bins
      for name in panda panda-supervisor; do
        if [ ! -e "$PANDAEMON_HOME/bin/$name" ]; then
          install -m 700 "target/debug/$name" "$PANDAEMON_HOME/bin/$name"
        fi
      done
    fi
    if ! running; then
      nohup "$supervisor" --home "$PANDAEMON_HOME" "$@" </dev/null >>"$PANDAEMON_HOME/logs/supervisor.log" 2>&1 &
      for _ in {1..100}; do running && break; sleep .1; done
      running || { echo "Inspect $PANDAEMON_HOME/logs/supervisor.log" >&2; exit 1; }
    fi
    if [ ! -e "$PANDAEMON_HOME/bootstrapped" ]; then
      status=$("$PANDAEMON_CLI" status)
      if grep -q '"confirmed": null' <<< "$status" && grep -q '"pending": null' <<< "$status"; then
        cargo build --locked --bin panda-server
        source=$(git rev-parse --verify HEAD)
        if [ -n "$(git status --porcelain)" ]; then source="$source-dirty"; fi
        "$PANDAEMON_CLI" deploy target/debug/panda-server --source "$source" --id "first-$(date +%s)"
      fi
      for _ in {1..150}; do
        "$PANDAEMON_CLI" show >/dev/null 2>&1 && break
        sleep .2
      done
      "$PANDAEMON_CLI" bootstrap
      touch "$PANDAEMON_HOME/bootstrapped"
    fi
    "$PANDAEMON_CLI" status
    ;;
  work)
    repo="$root"
    if [ -d "$root/.pandaemon/source/.git" ]; then repo="$root/.pandaemon/source"; fi
    "$root/scripts/dev.sh" start >/dev/null
    exec "$PANDAEMON_CLI" run --repo "$repo" "$@"
    ;;
  app)
    "$root/scripts/dev.sh" start >/dev/null
    if [ -x "$PANDAEMON_HOME/bin/PandaemonMac" ]; then
      exec "$PANDAEMON_HOME/bin/PandaemonMac"
    fi
    exec swift run --package-path mac PandaemonMac
    ;;
  *)
    if [ ! -x "$PANDAEMON_CLI" ]; then echo "Start the development host with ./scripts/dev.sh start" >&2; exit 1; fi
    exec "$PANDAEMON_CLI" "$action" "$@"
    ;;
esac
