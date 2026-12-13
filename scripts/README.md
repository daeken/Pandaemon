# Per-user macOS installation

Build `panda` and `panda-supervisor` first. From a logged-in macOS GUI session, run:

```sh
./scripts/install.sh --binaries "$PWD/target/release"
```

The default source is `target/release` in this checkout. The installer copies both executables to `~/Library/Application Support/Pandaemon/bin`, creates `logs` alongside them, and registers `~/Library/LaunchAgents/local.pandaemon.supervisor.plist`. The plist starts the supervisor with `--home` set to the absolute installation home. It then checks launchd for a running process; registration or startup errors return a failure. Standard output and error are saved in `logs`. An installation may start before a server release has been staged; use the installed `panda` CLI to stage and deploy releases separately.

To use a different durable home, supply `--home /absolute/path` to install and uninstall. The LaunchAgent still belongs to the current logged-in user, and its label is shared: only one Pandaemon installation can be registered per user. When using a custom home, pass the matching home option to the CLI as required by that CLI. Keep the binaries and home outside the checkout and release directories.

The installer refuses to overwrite an existing plist, installed binaries or registered job. To replace the supervisor, stop and uninstall the existing installation, then install the newly built binaries. The uninstall preserves the durable home, including releases, state, recovery journal and logs:

```sh
./scripts/uninstall.sh                         # add --home if customized
./scripts/install.sh --binaries /absolute/path/to/new/build
```

To stop the service and prevent startup at the next login without removing files, run `./scripts/disable.sh`. To re-enable that same installation, run `launchctl enable gui/$(id -u)/local.pandaemon.supervisor` and `launchctl bootstrap gui/$(id -u) "$HOME/Library/LaunchAgents/local.pandaemon.supervisor.plist"`, then inspect `launchctl print gui/$(id -u)/local.pandaemon.supervisor`. If the job was disabled before uninstall, its launchd disabled setting survives removal; explicitly enable it before reinstalling.

If registration or startup fails, inspect the reported launchd domain and `logs/supervisor.stderr.log`. Files are retained for diagnosis. `uninstall.sh` can remove a matching failed installation; it refuses to stop an unidentifiable job or remove files if stopping the job fails. The running check confirms that launchd observed a process, not application readiness or release health.

Run the isolated installer test on macOS with `./scripts/tests/installer-test.sh`. It uses a temporary home, real `plutil`, and a simulated `launchctl`; it does not modify the user's login jobs. `PANDAEMON_LAUNCHCTL` and `PANDAEMON_PLUTIL` override command paths for testing. `PANDAEMON_HOME` can set the default installation home, superseded by `--home`.

## Optional scoped development worker

This is a separate per-user LaunchAgent, `local.pandaemon.worker`. The normal installer, uninstaller and supervisor do not install, start or stop it. It can run without the Mac app open and is scheduled again after a GUI login; it is not a system daemon and does not run while logged out or wake a sleeping Mac. It needs a running Pandaemon supervisor **and a reachable server** at the same home, a `panda` build with the compatible `develop` pipeline, and Pandaemon/Git/CI authentication already configured for that user. The worker uses macOS 12+ `plutil` to read the CLI's JSON result; tools such as `gh` must be available at standard system or Homebrew paths (`/opt/homebrew/bin`, `/usr/local/bin`). The worker does not stage releases, ship, deploy, or roll back. `promote=yes` authorizes verified **source** promotion to main, not application deployment.

From a trusted checkout, in the logged-in user's GUI session (no `sudo`):

```sh
# If needed, first install the supervisor and a compatible CLI using the steps above.
# Confirm `panda --home /absolute/pandaemon/home show` works against the intended board.
./scripts/worker-service.sh install
worker="$HOME/Library/Application Support/Pandaemon Worker"
(umask 077; cat > "$worker/worker.conf" <<'EOF'
feature_card=42
repo=/absolute/physical/path/to/repo
home=/absolute/physical/path/to/pandaemon/home
base=REPLACE_WITH_EXACT_40_CHARACTER_LOWERCASE_COMMIT_SHA
promote=no
EOF
)
chmod 600 "$worker/worker.conf"
# Replace all example values with the reviewed scope before enabling.
"$worker/worker-service.sh" enable
"$worker/worker-service.sh" status
```

`install` only copies the control/runner script outside the checkout and leaves it paused. `enable` creates or reuses the per-user plist, snapshots your config and registers the agent. Supply canonical paths (e.g. `pwd -P`), an existing exact commit, and only reviewed feature parents. There is no scope discovery or unrestricted board polling. The config is data, not shell: no comments, substitutions, credentials, extra CLI arguments, or symlinks; it must be owned by the logged-in user and mode `0600` in the private, mode-`0700` worker directory outside Git checkouts. Use a trusted repo, user-owned CLI and Pandaemon home. The inherited shell environment is not passed to `panda`; use the native Pandaemon sign-in and standard system tool paths, not ambient auth tokens, shell aliases, or checkout-dependent tooling. The worker runs from its private directory, never from the repo, and uses exactly `<home>/bin/panda --home <home>` and the configured absolute `--repo`. It does not inherit `SSH_AUTH_SOCK` or source shell profiles. Git and `gh` have to work without a terminal or an agent attached to your shell; confirm that batch SSH with `-F /dev/null -o StrictHostKeyChecking=yes` and your `gh` login can access GitHub in the login session. Promotion uses the fixed GitHub SSH URL, not an HTTPS credential helper. Keychain readiness is not tested by these scripts. Pandaemon resolves its existing provider profile using the canonical Pandaemon home and user's real `HOME`; for a home inside a checkout, Pandaemon resolves the corresponding private profile under `~/Library/Application Support/Pandaemon/Profiles`. Nothing copies, migrates, or falls back to another account/profile.

For a **finite sequence**, replace `feature_card=42` with `feature_cards=42,57` (one to eight distinct IDs in order, no spaces) and explicitly set `promote=yes`. Do not list an already ambiguous or unreconciled execution. The worker only advances after a positive pipeline receipt of a verified promotion, pins the next `--base` to that receipt's commit, and checks that the commit matches local main and descends from the previous base. The pipeline is responsible for checking parent eligibility, reconciliation state, exact verification, and the authoritative main ref before accepting a promotion or starting the next feature. If main moves, review rather than automatically rebasing. With a single `feature_card` and `promote=no` (or omitted), verified work is not promoted and no further feature runs.

The first attempt may wait for the 60-second interval. Before dispatch the worker performs up to three read-only service/CLI availability checks per entry across separate launchd invocations. A completed entry requires exit zero and the compatible `develop` JSON report with matching `feature_card`, `verdict: "passed"`, the exact integration `commit`, and a `promoted` boolean that matches the operator's request. A zero exit without that receipt is not success. It records an in-flight marker before calling `develop`; a waiting or failed pipeline, unknown receipt, changed config, exhausted preflight, or interrupted attempt never advances automatically. `status` reports the pause flag, current phase, lock status, and queue position/pinned base. This is worker state, not proof the service is loaded or that changes landed. For registration status use `launchctl print "gui/$(id -u)/local.pandaemon.worker"`. CLI/model output is deliberately not retained by this runner. Use Pandaemon's board, durable execution state and CI/promotion receipts to diagnose results.

### Stop, recover or remove

```sh
"$worker/worker-service.sh" disable
"$worker/worker-service.sh" status
```

`disable` first writes the persistent pause, then disables and unloads the job. If unload fails, the pause prevents later dispatches but any in-flight work may still be running: retry disable and verify the process and its descendants actually stopped. The runner lock coordinates these worker invocations only; don't run `panda develop` manually or start another worker against the same scope while it is active.

For `in-flight` or `needs-review`, verify the board executions, worktrees, CI results and actual main. Use the CLI's reconciliation/recovery workflow for any unresolved execution; do not simply reset the state or restart the interrupted job. If `lock` or `control` is left behind by a crash, remove it **only after verifying the corresponding processes/children are gone and the job is unloaded**. Normally the directories are empty; if interrupted during enable, remove only `lock/config`, `lock/state` and `lock/plist` (private staging files) before removing `lock` with `rmdir`. A stale `control` may require verifying and booting out the exact matching job manually before `disable` can be retried. Retain the durable Pandaemon home and its worktree, release, account and recovery state. After reconciliation, edit `worker.conf` while paused to contain only the remaining approved features and the new reviewed base, then explicitly enable. Enabling starts at the beginning of the **new** approved list, not where an old list left off.

To remove the worker after successful disable/unload, remove just its matching `~/Library/LaunchAgents/local.pandaemon.worker.plist`. The worker directory can be archived privately; it holds the previous approval and progress but no application state. The normal Pandaemon home is never removed by worker controls. There is no automatic repair, arbitrary global fallback, or unattended application deployment.

`./scripts/tests/worker-service-test.sh` exercises this component on macOS using a temporary home, fake CLI and fake `launchctl` plus real `plutil`. It does not register a job, contact a provider, modify the real home, or prove live login/reboot behavior. Live launchd lifecycle, GUI-session/Keychain constraints, and the built CLI/promotion pipeline must be checked separately before relying on unattended work.
