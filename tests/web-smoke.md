# Mac browser smoke: `panda web`

Run from the repository root on macOS with existing Node.js 22+, a Rust toolchain and a populated Cargo cache. Build the three binaries from the **same combined revision** as the web UI you want to test. Use existing tools only; no installer, package download or browser download:

```sh
/usr/bin/sandbox-exec -p '(version 1)(allow default)(deny network*)' \
  cargo build --locked --offline --bins
```

Use an existing toolchain's `bin` in `PATH` if the Rust version manager would otherwise try to download a toolchain. The smoke script takes prebuilt binaries; it does not invoke Cargo. `WEB_SMOKE_NODE` can point to an existing Node executable by absolute path outside the operator's protected home directory.

Each invocation starts a private supervisor and server, imports only the supplied server into its temporary release store, explicitly pauses the disposable project, and seeds nested cards. It never uses a running Pandaemon installation, starts a worker, calls a provider, or connects to a remote service. All child processes inherit a clean environment and a macOS sandbox that denies non-loopback IP networking and reads of the operator's home. Writes are limited to the private run directory and the macOS per-user temp area needed by Chrome's local profile singleton (plus a narrowly scoped intake scratch exception for `--spec`). The browser runs without its own nested Chromium sandbox **only inside** that inherited macOS policy. Do not run the Node driver directly or use it with untrusted executables. Runs clean up their processes and disposable data on exit and report sanitized milestones or failures, not credentials, browser links, or raw browser/server output.

## Ordinary board authoring in Playwright

Use the same existing Playwright installation and Chromium headless shell as spec review:

```sh
bash scripts/tests/web-smoke.sh target/debug --ordinary \
  /absolute/path/to/node_modules \
  /absolute/path/to/chrome-headless-shell
```

Point to one specific executable and a modules directory containing `playwright` and `playwright-core`. The wrapper copies those packages and the executable's directory into the private run before entering the sandbox. After the driver's bounded unauthenticated stylesheet check, both Playwright modes use a fresh Chromium context, block service workers and gate browser requests to the exact disposable bridge origin. Authentication delivers the fragment locally, not as a Playwright navigation URL. For repeatability, invoke the command twice; each invocation has a separate temporary home, board and browser profile. No automatic browser retries.

A passing run proves:

- Real browser clicks and text input use role/name selectors for controls and stable IDs for card routes. Project, column and nested navigation, detail, and visible revision history are checked. Canonical card links contain only project/card IDs; reloading a nested detail retains the selection and authentication.
- Browser add/edit persist exact title, multiline description, and ordered checks. An inert markup-shaped fixture stays literal and never appears as a DOM element. CLI board/history verify the same fields and revisions independently.
- A CLI update against an open browser draft causes a real HTTP 409, not an overwrite. The draft remains editable after explicit review/rebase; saving changes only the intended field. The CLI verifies exact content and attribution including the competing write.
- No Actor is supplied on fresh authentication in an independent tab. The last successful author survives reload in the same tab, unsaved author edits do not replace it, and changing the field results in the new CLI attribution.

This is a disposable workflow smoke test, not a complete browser compatibility, accessibility, or security audit.

Verification: two independent `--ordinary` invocations passed against binaries built from `efef43d` (arm64 macOS 27.0.1, Node 22.23.4, Playwright 1.66.0-alpha-2026-12-10 and Chromium headless shell build 1255). The `--spec` regression passed with the shared harness as well.

## Local browser session boundary (c-e874b3b2 / ac-4)

This is a loopback **bearer** boundary, not a user identity or read-only sharing feature. `src/bin/panda/web.rs` binds `127.0.0.1` on an OS-assigned port, accepts only loopback peers, and requires the exact numeric host and port. This is a source review plus positive loopback testing, not a scan of other interfaces. Anyone local can fetch the static shell, script, and stylesheet; board data, including card history, requires the listener's random per-launch bearer in `Authorization`. When present, `Origin` must match the exact bridge origin; writes additionally require it and a bounded JSON body. There is no CORS grant, cookie session, or query-token authentication.

- **Allowlist:** unauthenticated `GET /`, `/app.js`, `/style.css`; authenticated `GET /api/board`, `/api/history/{id}`, `/api/spec-operations/{id}`; `POST /api/cards`, `/api/spec-operations`, `/api/spec-operations/{id}/approve`; and `PATCH /api/cards/{id}`. There is no generic CLI/RPC forwarding, worker start or claim, deploy, provider/settings, or filesystem endpoint. The ordinary writes create Ideas/Backlog requests or apply revision-checked title/content changes; they cannot set pause, move a card, or forward an operation name. Spec preparation uses supplied, unverified observations and creates a paused review; explicit matching approval applies the reviewed board changes, not code or a release. The review token binds the proposal, not a distinct human approver. New ordinary cards inherit scheduling from their parent: the bridge does not start work, but it is **not** a pause switch for an independently running worker. The fixtures have a paused project and no worker.
- **Browser and bearer scope:** the UI consumes the launch fragment, replaces the current URL entry with the credential removed, and retains the credential in memory and (when available) same-origin `sessionStorage` for reload; not in `localStorage` or cookies. Canonical links carry only route IDs. A fresh no-opener tab with only a card link gets no board or history. Distinct bridge processes have distinct bearers, even with the same board home; an authenticated client on either bridge sees the same underlying board. The bearer is reusable by any client that obtains it and grants the entire bridge allowlist for that home, not a specific tab, card, user, or read-only view. The editable Actor is attribution, not authentication. There is no token TTL or per-tab revocation while the bridge runs; stop the bridge to end new API access. A new tab with an opener may inherit session storage; do not assume duplicated/restored tabs, devtools/extensions, clipboard or launch output are private. URL replacement and no-store/referrer headers do not erase browser/global history, session recovery data, a copied launch link, or information already shown. Use a private window and keep the launch link private; do not forward the listener through another service.
- **Board history and secrets:** the history API forwards the CLI's bounded history response, including card data, revisions, transcript events, attempts, products, input provenance and dependencies. The server caps lists at 24 entries and serialized history at 384,000 bytes and reports omitted counts. The UI loads history on a card link, renders text and offers a Full JSON disclosure; collapsed records are already in the authenticated HTTP response. This is **not** secret redaction. The reviewed bridge does not fetch provider credentials or expose provider configuration; if a card, transcript, evidence payload or earlier revision itself contains sensitive data, a bearer holder can read it when returned. Editing current text is not history deletion. No credentials, provider calls, or live data were used to verify these claims.

Coverage: the `web_cli::` recovery tests exercise the real TCP bridge, disposable server and CLI. The session regression uses two listeners on one disposable home, rejects missing/foreign credentials for board, history and PATCH, rejects off-allowlist methods without changing board/history, confirms independent authenticated access and CLI parity including the earlier title, and checks that title edits preserve pause/column without adding attempts, products, events or release records on the fixture. Existing HTTP tests check the public assets, Host/Origin, response headers, body constraints, and denied execution/deploy/provider routes. Existing spec tests check explicit approval and stale/mismatched rejection. The `--ordinary` Playwright run also checks an independent no-opener deep link before and after explicit authentication. This is bounded regression evidence, not a general browser security audit or proof about data on any live installation.

**Recorded result (reviewed production tree `fbc77ae`):** On arm64 macOS, an offline build with networking denied followed by `cargo test --locked --offline --test recovery web_cli:: -- --test-threads=1` under loopback-only IP networking reported **5 passed**. The sandboxed `--ordinary` Playwright run reported `PASS fresh no-opener tab: no board history without bearer; authenticated deep link strips launch fragment` and passed the full ordinary workflow. `--spec` also passed with the same browser helper. No production code was changed.

## Same-server Mac Store and browser parity (c-e874b3b2)

Build the Rust binaries as above. Build the local Mac test bundle from the same checkout; `--disable-sandbox` here disables SwiftPM's **nested** manifest sandbox because the outer network-denial sandbox is already active:

```sh
/usr/bin/sandbox-exec -p '(version 1)(allow default)(deny network*)' \
  swift test --disable-sandbox --package-path mac --scratch-path target/mac-parity \
  --filter WebBoardParityTests

bash scripts/tests/web-smoke.sh target/debug --mac-parity \
  /absolute/path/to/node_modules \
  /absolute/path/to/chrome-headless-shell \
  target/mac-parity/out/Products/Debug/PandaemonMacTests.xctest
```

Use the bundle produced by your SwiftPM (`PandaemonMacPackageTests.xctest` under the scratch directory's `debug/` on older toolchains). The first command builds the test and should **skip** it without opt-in. The smoke wrapper copies the bundle and tools into its disposable run and alone enables the case. It passes the private bridge launch link to XCTest over stdin, not through argv, environment, files, or logs. Chromium authenticates independently against that same bridge. No worker is started.

- The unmodified Mac `Store()` uses the real CLI and production `Board`/`Card` decoding. Its root, nested child membership, breadcrumb, column, scheduling status, and revision match the authenticated board. Its selected-card history matches the HTTP history as JSON, including after writes and stale attempts.
- A web PATCH changes the nested card's title, multiline prose, and ordered checks; a Mac refresh returns them. A Mac scheduling edit becomes visible over HTTP; a stale web PATCH receives HTTP 409 and changes neither the card nor its history. The Mac then rejects an old draft after a second web write, retains the draft, and explicitly reapplies only its changed prose while preserving the web winner's title and checks. History contains exactly five attributed revisions under one ID.
- Playwright reads the same edited card from the same server, checks the root and nested status, reloads the stable project/card link, and verifies both writers' content and all five revision rows. This is native Store coverage, not a screen-driven SwiftUI test. Mac labels the setting “Scheduling”; the web detail labels the same value “Priority.”

**Recorded result:** On server/CLI/browser assets from `f0ca22d` (arm64 macOS 27.0.1, Swift 6.4.2, Node 22.23.4, Playwright 1.66.0-alpha-2026-12-10, Chromium headless shell build 1255), the opt-in smoke reported:

```text
PASS production Mac Store and web API: nested board, status, exact history, both writers and stale rejection
PASS same-server Chromium readback: stable nested link and reload, status, final content and revision attribution
PASS disposable Pandaemon web smoke
```

The default Mac suite reported 98 tests, 4 opt-in skips, 0 failures. The existing offline `cargo test --locked --offline --test recovery web_cli:: -- --test-threads=1` reported 4 passed under loopback-only networking. No production code, live board or service, real credential, or Keruba was used for this proof.

## Shared-board project switching without a server

```sh
bash scripts/tests/web-project-switching.sh /absolute/path/to/node_modules \
  /absolute/path/to/chromium_headless_shell-*/chrome-headless-shell-mac-arm64/chrome-headless-shell
swift test --package-path mac --filter 'ProjectSwitchingTests|ReviewedRequestTests'
```

The browser runs production UI assets under a deny-all-network sandbox with intercepted, synthetic API responses. No Pandaemon CLI, server, deployment, worker, or credentials are used. A single board response contains two top-level roots. The test checks an empty secondary root, stable links and rejection of cross-project card links, separated Add and Edit drafts (including a save that completes after switching), and the secondary root’s prepared and reopened spec review. An inconsistent stored review never shows approval controls.

The Mac tests exercise the real board decoder and Store with synthetic data, including switching to and refreshing an empty secondary root, preserving primary drafts and clearing stale selection, plus preventing reviewed-development commands for secondary and unproven roots. They do not launch the Mac app or start a Pandaemon server.

## Google Chrome / CDP diagnostics

The original invocation, `bash scripts/tests/web-smoke.sh target/debug`, still runs the ordinary board workflow using the installed Google Chrome and DevTools **pipes** (no remote debugging TCP port). `WEB_SMOKE_CHROME` can select a different existing binary outside the protected home; the default is `/Applications/Google Chrome.app/Contents/MacOS/Google Chrome`. After bounded HTTP readiness, Chrome separately loads the unauthenticated stylesheet before enabling the DevTools request gate and authenticating. This distinguishes bridge readiness from browser startup.

The full Chrome workflow previously passed on `fb954a4` but cold starts also stalled on a separate loopback fixture without Pandaemon. The diagnostic invocation against `efef43d` timed out at the Chrome stylesheet preflight with a healthy HTTP bridge (one request, zero responses). That invocation failed before board checks; it is not evidence of a board regression.

## Spec intake and approval in Playwright

With the same offline-built binaries, an **existing** Playwright installation and its Chromium headless shell, run:

```sh
bash scripts/tests/web-smoke.sh target/debug --spec \
  /absolute/path/to/node_modules \
  /absolute/path/to/chromium_headless_shell-*/chrome-headless-shell-mac-arm64/chrome-headless-shell
```

This mode uses the same tool prerequisites, disposable supervisor, loopback bridge and browser gate as `--ordinary`. The platform's intake reader creates its own mode-0700 scratch directory in `/tmp`, so only the spec mode allows writes under that temporary filename pattern as well as under the normal run paths.

The smoke test builds a synthetic packed repository with no remote, changes its working tree after each pin, runs the real `panda spec-intake outline` and `prepare`, and imports the unmodified preparation output through the browser file chooser. It checks wrong-project and wrong-kind rejection without a request, nested rows and unverified evidence before approval, independent CLI readback, stale bound-card revision (HTTP 409 with no changes), a fresh incremental approval with preserved local edits and removed work, an identical rerun with no requirement-card writes, and a visible three-way conflict with no approval button. It also intentionally drops one genuine successful prepare reply: CLI readback finds one pending review, while the browser disables resubmission until the operator checks the board.

End-to-end spec smoke passed on `b96a069`. The earlier `3d81ce7` returned a generic 503 for a stale approval even though the server rejected it atomically; `b96a069` returned the actionable 409. This proof does not exercise optional citation discovery or live data.
