# Offline previous-client continuity rehearsal (SPEC §2)

This is the cross-version CLI case, not the [real self-build rehearsal](self-build.md) or the same-build CLI regression in `tests/recovery.rs`. It pins the historical **CLI, server and supervisor** to `827883fe605c9f1c77a43661048d00d2fe917f80`. No installed binary is used.

On macOS with Xcode command-line tools, an installed Rust toolchain (not the rustup shims) and a warm Cargo registry, run from the checkout:

```sh
bash scripts/tests/offline-previous-client-rehearsal.sh \
  "$(dirname "$(rustup which rustc)")" "$HOME/.cargo/registry" \
  > /private/tmp/panda-previous-client-evidence.json
```

The optional third argument is a **trusted local Git revision** for the current candidate base (default `HEAD`). The wrapper exports only `Cargo.toml`, `Cargo.lock`, `src`, `crates`, `skills` and the compile-time embedded `.github/workflows/verify-integration.yml` from each revision, with no checkout, hooks or remote access. It copies only Cargo registry index/cache data and the Python fixture driver. The sandbox denies network and writes outside the scratch root except `/dev/null`. The build/run stage cannot read either original checkout, its Git metadata or the operator home apart from the toolchain. Both builds use separate target directories and locked, offline Cargo. Each Pandaemon process uses disposable state. No installer, login agent, auth, provider or installed app is invoked. Use the wrapper: the Python fixture does not install a sandbox by itself. Preserve stdout for the receipts, exact board and history rows, digests, generations, fault diff and diagnostic text; the wrapper deletes the temporary state and log files on exit. Progress and failure diagnostics go to stderr.

## What a pass proves

1. Confirm the untouched historical server under the historical supervisor. Use the historical CLI to pause the root and seed a Backlog child that inherits the pause, plus a separate diagnostics card.
2. Stage a real server built from the current archive with **only** a disposable probe fault. Its reported scheduler tick stops advancing only after admission and only after the driver creates a marker. Require the old CLI to refresh the board, submit a revision-checked edit during `trial`, and read back the acknowledged revision and its attribution before creating the marker. The candidate's synthetic source commit is distinct from the archived current revision and its one-file diff is in the evidence.
3. Require three stale probes to trigger automatic revert, not a CLI rollback command. Check the historical release identity, a new generation and PID, candidate quarantine, and exactly one failed deployment event matching the supervisor receipt and its on-disk diagnostic log.
4. With the **same historical CLI executable**, issue fresh requests in the recovered generation. Require unchanged root pause, inherited pause reason, and the exact trial edit and revision history, including attribution. Use the refreshed revision for another edit and read it back with its own attribution. The CLI opens a new local request on every invocation; this does not test survival of a persistent connection or replay of an in-flight request.

## Recorded run

Passed on macOS arm64 with `rustc 1.99.1` against current base `e8bb8469c143c4424b6eac55eba9eeef4ccfb1ef` (disposable fault commit `834ae26de51f293fb3aaacb883a5771f9cd4db3a`). Generations were **1 → 2 (trial) → 3 (reverted)**. The previous server digest `15d093f64fe2b764477848d3f96195ea6fc466ad5e68ea49de9bea1f598c87b0` was confirmed again after candidate digest `a336dcb8962b77b97bdb1fa170880e0f072c0797cff4492ebc99e96de557ac7b` was quarantined. Card #2 moved from revision 1 to 2 (`previous-cli/trial`), was unchanged on reconnect, then advanced to revision 3 (`previous-cli/reconnected`). The root stayed `Paused`, and the child stayed blocked by that pause. Card #3 received one event for `previous-client-trial`; `logs/deploy-previous-client-trial.log` contained the three held ticks and the exact reason `scheduler failed to advance for three probes`. The stdout evidence JSON for this run had SHA-256 `1a78fec60e714991ea79cf0bd32e372609fd23cc751139062b721c088c18ed4b`.

## Compatibility limits

No CLI/server compatibility blocker was observed. The local transport, request protocol and supervisor sources are unchanged between the two archived revisions; this checks the exercised CLI requests and real board/history state across actual releases, not a protocol migration. It does not cover the previous SwiftUI client, new-command availability in the old CLI, a deliberately incompatible migration or arbitrary configuration/tool changes, login, or a production deployment. Stale health replies exercise supervisor recovery, not an independently wedged real scheduler.
