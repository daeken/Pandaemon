# Hosted web on macOS

The `local.pandaemon.web` user LaunchAgent serves the browser UI at
[http://127.0.0.1:17451/](http://127.0.0.1:17451/). It runs the existing
`bin/panda --home HOME web --hosted` against the **same Pandaemon home** as the
native app. It does not initialize a home, start a board server, install a CLI,
or change the supervisor, worker, or release state. The old foreground
`panda web` session is separate.

## Install and operate

Run these commands yourself from the checkout as the logged-in macOS user, not
with `sudo` or an overridden account `HOME`. Set `SHARED_HOME` to the existing
supervised home, preferably its canonical absolute path. It must already contain
a compatible installed `bin/panda`, `clients/`, and `journal.json`. Check that
port 17451 is free before first install; the installer does not stop another
listener or choose an alternate port.

```sh
SHARED_HOME='/absolute/path/to/the/existing/Pandaemon/home'
./scripts/web-service.sh install --home "$SHARED_HOME" --dry-run
./scripts/web-service.sh install --home "$SHARED_HOME"
./scripts/web-service.sh status --home "$SHARED_HOME"
```

`--dry-run` prints a linted plist. It does not write files, execute `panda`,
inspect credential files, or call `launchctl`. Only the real install checks
that the existing CLI advertises `--hosted` and registers a job.

The real install writes a mode-0600 plist at
`~/Library/LaunchAgents/local.pandaemon.web.plist`. The job starts at GUI login
and launchd restarts it after exits, with throttling. It is not a system daemon,
does not run while logged out, and does not wake a sleeping Mac. `status`
reports whether the definition is installed and loaded, and exits zero only
when the job's own PID is listening on the expected loopback address. That is
not a check of browser pairing, OpenAI readiness, or board availability.

```sh
# Restart just this web process (does not enable an unloaded job).
./scripts/web-service.sh restart --home "$SHARED_HOME"
# Stop it and prevent startup at login, retaining the plist.
./scripts/web-service.sh disable --home "$SHARED_HOME"
# Re-enable a disabled installation.
./scripts/web-service.sh install --home "$SHARED_HOME"
# Remove the service definition after disabling and unloading it.
./scripts/web-service.sh rollback --home "$SHARED_HOME"
```

Disable and rollback are not provider sign-out, browser-session revocation, or
board/application rollback. They leave the shared home, CLI, supervisor, worker,
and provider state alone. Use the hosted web CLI's local revocation controls
when access needs to be revoked. A launchd disabled entry for the web
label can remain after rollback; `install` explicitly enables it. To point the
service at a different home, first roll back with the **old** canonical path;
then install with the new existing home. The script refuses to replace or
manage an unexpected definition, including a symlink or hand-edited plist.

## Pairing and the loopback trust limit

After `status` confirms the listener, open the stable URL. To pair, compare the
code shown in the browser with the explicit macOS approval prompt. Approve only
an attempt you initiated with a matching code. The browser remembers access
in IndexedDB; use local CLI revocation for a browser that should no longer
have access. Do not publish pairing material or expose the port via a proxy,
tunnel, or port forward.

Loopback HTTP authenticates the browser to the service, **not the service to the
browser**. If another local process takes port 17451 while the agent is down, a
remembered browser origin cannot distinguish that process from Pandaemon.
Check `status` before opening the URL, close web tabs before disabling the
agent, and do not trust the page if the managed listener is down. The status
check is a point-in-time diagnostic, not server authentication.

## Privacy and troubleshooting

The launch command uses `env -i` with only the macOS account `HOME` and a fixed
system `PATH`. `--home` selects the Pandaemon state; `HOME` is separate.
`src/auth.rs` resolves Pandaemon-owned OpenAI credentials from that shared home
or, when the shared home is inside a Git checkout, from the account's existing
external authorization profile. The installer never reads, copies, refreshes,
or writes credentials. It does not pass through OpenAI API keys, Codex or
Marten settings, proxy variables, or any shell or launchd environment overrides.
The job uses a private umask, disables core dumps, and sends stdout and stderr
to `/dev/null`; there are no service log files or token URLs written by the
installer. Existing Pandaemon application state is unaffected by that log policy.

If install cannot verify the listener, it attempts to disable and unload the
job and removes a newly created plist only after successful cleanup. If cleanup
fails, retry `disable` or `rollback` with the same `--home` in the logged-in GUI
session. Check that the CLI supports hosted mode, the expected port is available,
and the same existing supervisor still serves the board. If a crash or `SIGKILL`
leaves `~/Library/LaunchAgents/.local.pandaemon.web.lock`, first verify there is
no installer operation still running. Then remove only its staged `plist` file
(if present) and the empty lock directory, and retry `status` or `rollback`.
If the current script does not recognize a definition from a previous script
revision, use the matching older script for rollback after inspecting the path
and label. Do not remove unrelated LaunchAgents.

## Disposable dry check

From the checkout, as a non-root user on macOS:

```sh
(
  set -eu
  umask 077
  d=$(mktemp -d /tmp/panda-web.XXXXXXXX)
  trap 'rm -rf "$d"' EXIT
  account="$d/Disposable & Account"
  shared="$d/Existing & Test Board"
  mkdir -p "$account" "$shared/bin" "$shared/clients"
  : > "$shared/journal.json"
  printf '#!/bin/bash\nexit 77\n' > "$shared/bin/panda"
  chmod 700 "$shared/bin/panda"
  /usr/bin/env -i HOME="$account" ./scripts/web-service.sh install \
    --home "$shared" --dry-run > "$d/web.plist"
  /usr/bin/plutil -lint "$d/web.plist"
  test ! -e "$account/Library"
)
/bin/bash -n scripts/web-service.sh
shellcheck scripts/web-service.sh
```
