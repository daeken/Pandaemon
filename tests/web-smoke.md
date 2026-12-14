# Mac browser smoke: `panda web`

Run from the repository root on macOS with existing Google Chrome, Node.js 22+, a Rust toolchain and a populated Cargo cache. Build the three binaries from the **same combined revision** as the web UI you want to test. No npm dependencies or package downloads:

```sh
/usr/bin/sandbox-exec -p '(version 1)(allow default)(deny network*)' \
  cargo build --locked --offline --bins
bash scripts/tests/web-smoke.sh target/debug
```

Use an existing toolchain's `bin` in `PATH` if the Rust version manager would otherwise try to download a toolchain. The smoke script takes prebuilt binaries; it does not invoke Cargo. `WEB_SMOKE_NODE` and `WEB_SMOKE_CHROME` can point to existing executables by absolute path (outside the operator's protected home directory). The Chrome default is the binary in `/Applications/Google Chrome.app`.

The wrapper starts a private supervisor and server, imports only the supplied server into their temporary release store, explicitly pauses the disposable project, and seeds nested cards. It never uses a running Pandaemon installation, starts a worker, calls a provider, or connects to a remote service. It starts Chrome with a new profile and DevTools **pipes** (no remote debugging TCP port). All child processes inherit a clean environment and a macOS sandbox that denies non-loopback IP networking; a DevTools request gate limits app traffic further to the exact disposable origin. Chrome's own nested sandbox cannot start under this wrapper, so `--no-sandbox` is used **only inside** the inherited macOS policy. The policy denies reading the operator's home and limits writes to the private run directory and the macOS per-user temp area needed by Chrome's local profile singleton. Do not run the Node driver directly or use it with untrusted executables. Runs clean up their processes and disposable data on exit; stdout contains only sanitized milestone or failure descriptions, not credentials, browser links, or raw browser/server output.

The driver first checks the unauthenticated stylesheet over bounded HTTP, then loads that same harmless resource in Chrome before enabling request interception and opening the authenticated board. These stages distinguish bridge-readiness failures from Chrome startup failures. There are no automatic browser retries. On the verification host (arm64 macOS 27.0.1, Chrome 158, Node 22), the full authenticated workflow passed against `fb954a4`, but repeat cold starts sometimes stalled before the authenticated workflow with a healthy HTTP bridge. The same symptom reproduced on a separate loopback fixture without Pandaemon, even with CDP interception disabled. A browser preflight timeout is a failed run, not a pass or a board regression verdict.

A passing run proves:

- Real pointer/text input through Chrome exercises project/column and nested board navigation, details, and history. The canonical card link contains only project/card identifiers; loading a new document on reload retains the selection and authentication.
- Browser add/edit persist exact title, multiline description, and ordered checks. An inert markup-shaped fixture stays literal and never appears as a DOM element. CLI board/history verify the same fields and revisions independently.
- A CLI update against an open browser draft causes a real HTTP 409, not an overwrite. The draft remains editable after explicit review/rebase; saving changes only the intended field. The CLI verifies exact content and attribution including the competing write.
- No Actor is supplied on fresh authentication in an independent tab. The last successful author survives reload in the same tab, unsaved author edits do not replace it, and changing the field results in the new CLI attribution.

This is a disposable workflow smoke test, not a complete browser compatibility, accessibility, or security audit.

## Spec intake and approval in Playwright

With the same offline-built binaries, an **existing** Playwright installation and its Chromium headless shell, run:

```sh
bash scripts/tests/web-smoke.sh target/debug --spec \
  /absolute/path/to/node_modules \
  /absolute/path/to/chromium_headless_shell-*/chrome-headless-shell-mac-arm64/chrome-headless-shell
```

Substitute the path to one specific executable. The modules directory must contain `playwright` and `playwright-core`. The wrapper copies only those tooling packages and the shell's executable directory to the private run; it does not install or download anything. This mode uses the same disposable supervisor, loopback bridge and inherited OS sandbox. Playwright additionally restricts requests to the exact bridge origin. The platform's intake reader creates its own mode-0700 scratch directory in `/tmp`, so the spec mode allows writes under that temporary filename pattern as well as under the normal run paths.

The smoke test builds a synthetic packed repository with no remote, changes its working tree after each pin, runs the real `panda spec-intake outline` and `prepare`, and imports the unmodified preparation output through the browser file chooser. It checks wrong-project and wrong-kind rejection without a request, nested rows and unverified evidence before approval, independent CLI readback, stale bound-card revision (HTTP 409 with no changes), a fresh incremental approval with preserved local edits and removed work, an identical rerun with no requirement-card writes, and a visible three-way conflict with no approval button. It also intentionally drops one genuine successful prepare reply: CLI readback finds one pending review, while the browser disables resubmission until the operator checks the board.

End-to-end spec smoke passed on `b96a069`. The earlier `3d81ce7` returned a generic 503 for a stale approval even though the server rejected it atomically; `b96a069` returned the actionable 409. This proof does not exercise optional citation discovery or live data.
