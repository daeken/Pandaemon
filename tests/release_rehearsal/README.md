# Offline handover rehearsal — SPEC §1.3–5

Run from the checkout on macOS with Xcode command-line tools (including `git` and `python3`), a Rust toolchain matching the checkout, and an already populated Cargo registry. Pass the real toolchain `bin` directory, not rustup shims:

```sh
bash scripts/tests/offline-release-rehearsal.sh \
  "$HOME/.rustup/toolchains/stable-$(uname -m)-apple-darwin/bin" \
  "$HOME/.cargo/registry"
```

The runner uses a fresh mode-0700 temporary root, copies only cached crates and index, and clears the inherited environment. The macOS sandbox denies network access, writes outside the temporary root (except `/dev/null`), and reads from the operator's home other than the checkout and toolchain. Cargo is locked and offline; a missing dependency fails rather than fetching. The sandbox is required, not an optional fallback. All processes, Git commits/worktrees, board state, releases and logs belong to the rehearsal. The temporary root is removed on exit. There is no installer, LaunchAgent, app, real provider, or Git remote involved. Invoke via this wrapper for those isolation guarantees; the ordinary Cargo test harness does not install an OS sandbox.

## What this adds to the existing fixtures

- `tests/recovery.rs` already covers failures at individual supervisor boundaries; e.g. `healthy_responses_with_stale_scheduler_trigger_recovery` detects stale ticks, and `unattended_worker_drains_bootstrap_graph_through_verified_git_revision` reaches verification but stops with the release still in Backlog. Some deployment receipts use a placeholder card string, not an addressable card. `tests/runtime.rs::closed_card_ask_uses_pinned_review_and_exact_downstream_check` exercises wrong/successor/unrelated evidence isolation, but does not deploy.
- The new process regression links those flows on **one board and one actual bootstrap release card**. A local model-free worker drives the real graph and real Git worktrees. Its verification checks `HEAD` against the exact integration input and reads the committed fixture note. The bad artifact is attached via the normal low-level `panda deploy --card` path. It passes isolated startup but stops updating the scheduler tick after live admission. The test only observes; it does not restart or roll back the server. The previous digest resumes in a new generation with the same board. That server imports the failure, reason and home-relative log reference into the release card's history once, and the log resolves and contains the reason.
- `panda ship --card` then builds a dependency-free **test launcher** from the pinned verified worktree and hands it to the same supervisor. The launcher delegates to the real test server via the existing transparent protocol proxy fixture, which reports the staged launcher's digest. The test requires promotion, the original fallback, the same release card in Done with a verified release product, both history events, and the unchanged failure log. The original feature's board count moves from 8/9 to 9/9 as the release closes. Asking the closed implementation card checks exact definition, approval, integration and verification product IDs, revisions, inputs and payloads, plus the integrated SHA in the answer. No production code or admission check is changed.

## Recorded run

2026-12-13, macOS arm64, `rustc 1.99.1 (58cf8f9c3 2026-10-13)`, via the sandboxed wrapper above. One test passed (23.82 s); cleanup removed the temporary root. The SDK tooling emitted cache-write warnings under the sandbox, but the build succeeded. The output below is from that run; fixture IDs and SHAs are not production IDs and may change on repetition.

```text
release card #18: rehearsal-bad failed (scheduler failed to advance for three probes); prior generation recovered; log "logs/deploy-rehearsal-bad.log" retained; card-18-b5da6ff0432fe436671109ea4f5868d33c4cc38e confirmed; feature 8/9 → 9/9; review 5 and verification 8 cited for b5da6ff0432fe436671109ea4f5868d33c4cc38e
test release_rehearsal::handover_bad_trial_then_verified_ship_on_same_board ... ok
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 18 filtered out; finished in 23.82s
```

## Gap 2 follow-up: guarded release graph

The wrapper also creates a separate disposable board with `feature --release`. It rejects wrong build and approval pins, the wrong verification kind/commit/verdict, and an approval that did not create the release graph. A low-level deployment of the same source SHA may be promoted, but it cannot close the guarded release card without the evidence-bound deployment ID from `ship`. The subsequent verified `ship` promotes the pinned fixture build, imports the confirmation, and records the exact integration, verification and `work-graph` product IDs and revisions on the release result. This remains a fixture build, not the real self-build in gap 1.

2026-12-13 follow-up: both sandboxed tests passed (25.69 s). Guarded fixture card #9 confirmed `d4ac8cd2b8c08dd363137ae06990858aba81e7f5` with plan product 1, approval product 3 and verification product 6. The disposable bootstrap failure/recovery test also passed unchanged.

`ship` and the imported result now use the same board-side evidence resolver. `ship` requires a server that supports the evidence query, and guarded confirmation requires the updated receiving server. The supervisor protocol and journal format are unchanged.

## Gaps before treating this as a handover pass

1. **A real self-build:** The bad artifact is a test fault on the manual staging path, not an output of verified `ship`. The good verified revision builds a launcher, not a changed Rust server or Mac client. The observed count changes because a card closes, not because the new deployment introduced the count feature. Repeat with two pinned builds of Pandaemon itself in a disposable checkout: a controlled trial-only failure and a verified count change with a checked truth table. Record candidate digests, source SHAs, review/verification product IDs and the exact before/after board row. Keep end-to-end fixture evidence distinct from the real self-build gate.
2. **General release graph:** Covered in the disposable guarded regression above.
3. **Visible diagnostics link:** The release history carries a working local log reference, not proof of a clickable Mac link. `EventRow` renders the deployment ID but not its receipt details; `StatusSummary` renders a log path as selectable text. Add a receipt view to card history with outcome, reason, digest and an open-log action resolved under the configured home. Verify that the failed receipt and log remain visible and openable after a good promotion. Test path containment before opening a receipt-supplied path.
4. **Mac rendering and the specific descendant:** The test reads the same CLI board data the client consumes; it does not open a window. The closed-card answer correctly cites saved evidence but explicitly cannot reconstruct a specific historical case without evidence for that case. Add an unsigned, private-home Mac client test of the same board after promotion, and include a stable case ID/board revision with the descendant, result and rule in the verification evidence if a case-specific answer is required.

Login/logout, installer registration, the production service, external verification and the full SPEC §2 fault matrix are not part of this run.
