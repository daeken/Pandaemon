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
