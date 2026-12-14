# Offline real self-build rehearsal (gap 1)

This is separate from the [launcher regression](README.md). Run on macOS with Xcode command-line tools (`git`, `python3`), an installed Rust toolchain (not rustup shims), and a warm Cargo registry:

```sh
bash scripts/tests/offline-self-build-rehearsal.sh \
  "$(dirname "$(rustup which rustc)")" \
  "$HOME/.cargo/registry" > /private/tmp/panda-self-build-evidence.json
```

Optional third positional argument: a **trusted** local Git revision to archive (default `HEAD`). The Rust-only runner exports only the tracked Rust build inputs, bundled skills/workflow, and focused board tests. Git metadata, untracked files, `.pandaemon`, settings, the app, and Cargo configuration/credentials are not copied. It starts fresh Git history with no remote and passes a different explicit `--home` to every Pandaemon process. The macOS sandbox denies network and writes outside the temporary root (except `/dev/null`); the build/run phase cannot read the original checkout or the operator's home apart from the toolchain. All builds use locked, offline Cargo and fail on a cache miss. Run only through the wrapper; the Python driver does not install a sandbox by itself. No installer, service registration, real settings, or provider is used. The wrapper removes the temporary root on exit, so save stdout if you want the receipts and exact board rows. Progress and failure diagnostics go to stderr.

## What it exercises

1. In the archive, introduce an intentional pre-fix count bug: direct Ideas are included in the denominator. Build and supervise the real old-count `panda-server` with the real CLI and supervisor. Create a guarded `panda feature --release` and use a model-free worker to publish a plan, a specification, a review finding an omitted case, a revision, and a final approval for the corrected board and single-card reads. The integration audit cites the exact source and test lines. A separate verifier claims the verification with a real CLI ticket and tests the exact integrated SHA with the focused real wire/DB suites before delivering `passed`.
2. Build a second real `panda-server` from a separate pinned commit off the pre-fix source. Its health tick advances normally in isolated rehearsal and freezes only after live admission. `panda deploy --card` stages the fault explicitly; it is **not** passed off as a verified build or selected by `ship`. Require an observed live trial, rejection for three stale probes, and automatic recovery of the exact prior release in a new generation. The board must read back unchanged, and the failure must be imported once with an exact receipt and a resolvable log.
3. `panda ship --card --wait` builds the actual corrected Rust server from the pinned verified revision. Require the real artifact digest, the deployment ID bound to the exact plan/integration/verification revisions, confirmation pinned to the same inputs, idempotent re-ship, retained prior fallback, preserved failure receipt/log, and both exact events on the same release card. Read the actual board and single-card responses. Ask the closed implementation card and check that its answer cites the exact reviewed and verified products, not a successor.
4. Acknowledge an edit through the corrected server. Open a SQLite backup of that same post-promotion board with the retained old executable and require it to read the new edit and closed release card. This is a compatibility read-back on a copy, not a second rollback or a replacement of the confirmed server.

| Live board row | Before / after automatic rollback | After corrected build |
|---|---:|---:|
| Root: one open direct child, seven direct Ideas, completed grandchildren | 0/8 | 0/1 |
| Guarded feature: completed direct cards (including adverse review), one direct Idea, a nested backlog child, and the release | 8/10 | 9/9 |
| Adverse review (Done with `changes_requested`): one open direct child | 0/1 | 0/1 |
| Idea leaf | 0/0 | 0/0 |
| Nested Backlog leaf | 0/0 | 0/0 |

The root row has the same ID, revision, and non-count fields: its `0/8 → 0/1` change cannot be explained by the release card closing. The feature row's numerator does change when the release closes; its denominator change is the count fix. `panda board`, `show`, and `history` exercise real CLI read-back. The recovery half deliberately uses low-level deployment for fault injection; a failed *guarded* `ship` would instead need its own reviewed and verified fault commit before a successor repair could be selected. Hosted verification, unattended development with a real model, and a release on the live host are outside this run. The count regression and injected fault exist only in temporary Git commits, not production code. Output IDs, timestamps, synthetic commits, and digests need not be identical between runs.

## Historical count evidence

The approved `revised-work` declares `direct_committed_children`. Before delivering a passing result, the verifier runs the real server built by Cargo in the clean checkout of the exact integration SHA. In a fresh temporary database (not the supervised rehearsal board), it creates two project parents with one child apiece. It checks an untruncated `Board` response against `Show` for the Ideas parent and `History.card` for the Done parent; the verifier confirms IDs, parent links, subject columns and isolation, and requires both reads to report `0/0` for Ideas and `1/1` for Done. It converts the two measured counters to the observed contributions only after these checks pass. The result uses the definition and approval pins from the verification assignment, as in [historical count evidence](../historical-count-evidence.md). The driver uses `panda next` and `panda deliver` for the definition and verification. Raw model responses do not have authority to assert these observations: the generic model result parser does not pass through the typed evidence keys. The driver pauses just the verification card while the normal runner integrates, then unpauses it for an independent verifier. Verification builds in its own target directory from a clean detached checkout; the verifier receives the pinned assignment but not the ticket. Only the driver submits the measured result under that attempt's ticket.

The verifier and its isolated server exit before the driver delivers the result, starts the fault trial, or ships the corrected build. The post-deployment board therefore does not exist while the verifier runs; its sole board input is the temporary fixture. The outer sandbox also denies the live checkout/home and network. This is a guarantee about the rehearsal's order and inputs, not a claim that the delivery protocol sandboxes arbitrary verifiers.

The JSON report preserves the commit and raw rows in `historical_count_reads`, the delivered cases in the verification product, and the corresponding `verifier_attested` envelope under the exact integration/verification pair in `closed_card_answer`. The separately reported `count_cases` matrix concerns the supervised deployment board and is **not** a source for historical observations. The answer still states its limit: recorded evidence does not replay a board and only explains cases documented in that evidence.

## Combined server and Mac offscreen proof

On a Mac with a working graphical login session and an Xcode/CLT Swift compiler and macOS SDK, run from the rehearsal checkout (replace the toolchain path if not using rustup):

```sh
set -e
rust_bin=$(dirname "$(rustup which rustc)")
registry="$HOME/.cargo/registry"
bash -n scripts/tests/offline-self-build-rehearsal.sh
bash scripts/tests/offline-self-build-rehearsal.sh --with-mac \
  "$rust_bin" "$registry" > /private/tmp/panda-self-build-mac-evidence.json
python3 -c 'import json,sys; assert json.load(open(sys.argv[1]))["mac_offscreen"] == {"test": "mac_offscreen.swift", "result": "passed"}' \
  /private/tmp/panda-self-build-mac-evidence.json
```

Omit `--with-mac` to repeat the Rust-only test; it does not archive or compile Swift, and its JSON has no `mac_offscreen` key. The combined test exits nonzero if the harness cannot compile, a required snapshot is missing, or an expected view does not paint. Use current `HEAD` or a trusted revision that includes the corresponding rehearsal sources (including the historical fixture for all modes, and the Swift harness for combined runs).

The combined wrapper separately archives the production Mac sources and the test from the same Git revision. Inside the sandbox it compiles a test library and a standalone Swift harness, not an app bundle. After the disposable supervisor stops, the harness receives the complete board responses from before the fault, after automatic rollback and after promotion, the closed `ask` response, and both actual release-card history responses. It points the production log preview at the real fault log still in the temporary rehearsal home. The test requires the production views to paint:

- **Board:** `0 of 8` before the fault and after rollback, then `0 of 1` after promotion; the feature header changes from `8 of 10` to `9 of 9`.
- **Closed answer:** the answer's limit on what it can establish, the five exact card/product/revision addresses, and both historical fixture paths, subject columns, and expected and observed contribution labels. The Mac harness loads the saved `ask` response, with expected labels derived separately from the measured fixture and checked product pins, not from the renderer or the saved answer.
- **Release history and log:** the failed deployment and stale-probe reason after rollback, both failed and confirmed deployments after promotion, and the reason in the retained on-disk log rendered by the production preview after promotion.

The harness uses never-ordered AppKit windows. It checks exact native label strings and requires the visible labels to change their own offscreen pixels when cleared; a JSON-only assertion or a mounted but clipped label is not enough. The harness injects board snapshots instead of driving the installed CLI or a live refresh, and hosts the log sheet body directly. It does not verify clicking the log/citation buttons, citation-sheet fetching, window-server compositing, installation, or a human's response. The outer sandbox remains in effect for Swift, its compiler subprocesses, and the harness and denies the LaunchServices daemon lookup in combined mode. The harness never activates the app, registers a service, or uses a live home or network. This is an integration check, not a pixel baseline across all OS versions, styles, or window sizes.

## Combined supervised interruption and self-build proof

Use `--with-recovery` in place of `--with-mac` to require both the interruption and the Mac proof:

```sh
bash scripts/tests/offline-self-build-rehearsal.sh --with-recovery \
  "$(dirname "$(rustup which rustc)")" "$HOME/.cargo/registry" \
  > /private/tmp/panda-self-build-recovery-evidence.json
```

The driver prepares the same guarded graph with deterministic planning and review answers over real CLI tickets. A separate Rust **test executable** takes the original implementation assignment and runs the production claim handling and native file tools with scripted provider replies. The test provider is compiled only into the macOS library test; it neither opens a credential store nor returns a final implementation result. The native worker itself creates and locks the pending marker and applies both edits. If that subprocess cannot run or acknowledge the edits, the rehearsal fails; it never writes a substitute marker.

The driver crashes and restarts only the disposable supervisor group. It requires a new server generation on the exact prior release and a recorded `interrupted` attempt. While the original writer is still alive, the stale delivery must be denied and the real `resume-implementation` CLI must reject the held marker lock. The driver then kills and reaps its writer group, checks the exact retained diff against the reviewed fixture, commits only those files, and advances the registered protective ref with a compare-and-swap. Real `resume-implementation --confirm-reviewed` must deliver generation two with the same original input pins, archive the genuine marker unchanged, and leave the stale ticket fenced.

On that same board, a separate guarded integration cherry-picks the recovered commit into its own checkout and audits concrete source and test lines. Verification runs the two offline Rust suites in a checkout pinned to that independent integration SHA. The same real fault trial, rollback, `ship --card --wait` promotion, fallback compatibility, closed-answer citations, and native Mac offscreen renders described above must then pass; the answer cites the recovered implementation product. JSON adds `implementation_recovery` with the fenced and resumed histories, resume receipt, writer exit and lock/stale denial evidence, and readmitted generation. A successful run also has `mac_offscreen.result == "passed"`.

This is not unattended recovery or a live deployment: the driver performs the reviewed Git operations and terminates the independent writer, not the supervisor. Integration uses the deterministic external runner worker; verification uses the separate CLI ticket flow described above. Neither uses a live model. The failing binary is explicitly staged with `deploy --card`; only the corrected pinned build is shipped. The Mac harness renders the post-recovery release-path snapshots and recovered-product citations, not the interruption screen or a live refresh. The default and `--with-mac` modes retain their ordinary, uninterrupted implementation flow.
