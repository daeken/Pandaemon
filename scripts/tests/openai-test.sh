#!/bin/bash
# Offline tests only: all invocations target the temporary fake CLI below.
set -eu
root=$(cd "$(dirname "$0")/../.." && pwd -P)
wrapper="$root/scripts/openai.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/fake cli"
fake="$tmp/fake cli/codex"
cat > "$fake" <<'FAKE'
#!/bin/bash
set -eu
trace="$(dirname "$0")/trace"
if [ "${OPENAI_API_KEY+x}" ] || [ "${CODEX_HOME+x}" ] || [ "${PANDA_SESSION+x}" ]; then
    echo 'unexpected secret-bearing environment' >&2
    exit 19
fi
printf '%s\n' "$*" >> "$trace"
case "$*" in
    'login status') echo 'Logged in using ChatGPT'; exit 0 ;;
    'login --device-auth') [ -t 0 ] && [ -t 1 ] && [ -t 2 ]; echo 'fake device authorization'; exit 0 ;;
    *) exit 18 ;;
esac
FAKE
chmod +x "$fake"
trace="$tmp/fake cli/trace"
export PANDAEMON_CODEX="$fake" OPENAI_API_KEY=forbidden CODEX_HOME=forbidden PANDA_SESSION=forbidden
"$wrapper"
[ "$(cat "$trace")" = 'login status' ]
"$wrapper" status --codex "$fake"
[ "$(wc -l < "$trace" | tr -d ' ')" = 2 ]
PATH="$tmp/fake cli:$PATH" "$wrapper" status --codex codex
[ "$(wc -l < "$trace" | tr -d ' ')" = 3 ]
cat > "$tmp/fake cli/failing" <<'FAIL'
#!/bin/bash
exit 37
FAIL
chmod +x "$tmp/fake cli/failing"
set +e
"$wrapper" status --codex "$tmp/fake cli/failing"
status=$?
set -e
[ "$status" = 37 ]
if "$wrapper" login </dev/null >/dev/null 2>&1; then echo 'non-terminal login succeeded' >&2; exit 1; fi
[ "$(wc -l < "$trace" | tr -d ' ')" = 3 ]
if "$wrapper" status --codex "$tmp/missing" >/dev/null 2>&1; then echo 'missing explicit executable succeeded' >&2; exit 1; fi
if "$wrapper" unknown >/dev/null 2>&1; then echo 'unknown argument succeeded' >&2; exit 1; fi

# Use a pseudo-terminal to verify that the device command is run directly with
# terminal streams. The fake never contacts a provider or emits credentials.
python3 - "$wrapper" <<'PY'
import os, pty, sys
pid, fd = pty.fork()
if pid == 0:
    os.execv(sys.argv[1], [sys.argv[1], 'login'])
while True:
    try:
        data = os.read(fd, 4096)
        if not data:
            break
        os.write(1, data)
    except OSError:
        break
_, status = os.waitpid(pid, 0)
if not os.WIFEXITED(status) or os.WEXITSTATUS(status):
    raise SystemExit('fake interactive login failed')
PY
[ "$(tail -n 1 "$trace")" = 'login --device-auth' ]
printf '%s\n' 'Offline Codex wrapper tests passed.'
