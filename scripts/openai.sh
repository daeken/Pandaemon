#!/bin/bash
# Inspect the same Codex login used by Pandaemon, or explicitly start device login.
# Login status is displayed verbatim: confirm it says "Logged in using ChatGPT".
# Never capture, copy, parse, or store authentication output or credentials.
set -e

usage() {
    cat <<'USAGE'
Usage: openai.sh [status|login] [--codex PATH]

status (default) displays Codex login status. Pandaemon requires the status
"Logged in using ChatGPT"; another login method is not ready for its provider.
login starts the official interactive Codex device authorization flow.

--codex takes precedence over PANDAEMON_CODEX, then the bundled ChatGPT Codex
CLI, then codex on PATH. No alternate provider or automatic login is attempted.
USAGE
}

operation=status
codex_override=
seen_operation=
while [ "$#" -gt 0 ]; do
    case "$1" in
        status|login)
            if [ -n "$seen_operation" ]; then echo "Specify one operation." >&2; exit 2; fi
            operation=$1
            seen_operation=1
            shift
            ;;
        --codex)
            if [ "$#" -lt 2 ] || [ -z "$2" ]; then echo "--codex requires a path." >&2; exit 2; fi
            codex_override=$2
            shift 2
            ;;
        -h|--help) usage; exit 0 ;;
        *) echo "Unknown argument: $1" >&2; usage >&2; exit 2 ;;
    esac
done

if [ -n "$codex_override" ]; then
    codex=$codex_override
elif [ -n "${PANDAEMON_CODEX:-}" ]; then
    codex=$PANDAEMON_CODEX
elif [ -f '/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex' ]; then
    codex='/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex'
else
    codex=codex
fi

# Resolve a single-component executable using the caller's PATH, as panda run
# does. A specified executable that is missing does not trigger another route.
case "$codex" in
    */*) ;;
    *) codex=$(type -P -- "$codex") || { echo "Codex executable not found." >&2; exit 1; } ;;
esac
if [ ! -f "$codex" ] || [ ! -x "$codex" ]; then
    echo "Codex executable is unavailable." >&2
    exit 1
fi

# Match provider.rs: use the ordinary HOME-based Codex login and exclude
# provider keys, alternate CODEX_HOME, inherited tool settings, and tokens.
environment=()
[ "${HOME+x}" ] && environment+=("HOME=$HOME")
[ "${USER+x}" ] && environment+=("USER=$USER")
[ "${LOGNAME+x}" ] && environment+=("LOGNAME=$LOGNAME")
[ "${TMPDIR+x}" ] && environment+=("TMPDIR=$TMPDIR")
[ "${LANG+x}" ] && environment+=("LANG=$LANG")
[ "${LC_ALL+x}" ] && environment+=("LC_ALL=$LC_ALL")
provider_path='/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin'
[ "${HOME+x}" ] && provider_path="$provider_path:$HOME/.cargo/bin"
environment+=("PATH=$provider_path")

if [ "$operation" = login ]; then
    if ! [ -t 0 ] || ! [ -t 1 ] || ! [ -t 2 ]; then
        echo "Device login requires an interactive terminal for input and output." >&2
        exit 1
    fi
    exec /usr/bin/env -i "${environment[@]}" "$codex" login --device-auth
fi
exec /usr/bin/env -i "${environment[@]}" "$codex" login status
