# Pandaemon

Pandaemon is a local agent harness built around nested boards. A worker claims a card, receives its exact inputs and skill, and publishes a revision other cards can consume. The first project is Pandaemon itself. [SPEC.md](SPEC.md) describes the full design and handover criteria.

## Start a development board

Use macOS, Rust with Cargo, Git, Python 3 for process tests, and Xcode for the SwiftUI client. Start from this checkout.

```sh
./scripts/dev.sh start
./scripts/dev.sh board
./scripts/dev.sh app
```

The first start builds the binaries, starts a background supervisor and stages the first server. Repeating it reconnects to the same board. The development home defaults to `.pandaemon/host`. It is ignored by Git and contains the actual database, transcripts, workspaces, operation records, logs, retained builds and recovery journal. Preserve it across builds. A normal installation uses the [per-user installer](scripts/README.md) and a separate durable home outside the checkout. The app can quit without stopping the service.

The development wrapper forwards other commands to the local `panda` executable. The following commands work without a model. Replace the example IDs with the ones on your board.

```sh
./scripts/dev.sh status
./scripts/dev.sh history 3
./scripts/dev.sh ask 3 --message 'Which definition was reviewed?'
./scripts/dev.sh add 1 --title 'An optional improvement' --column ideas --actor Sera
./scripts/dev.sh update 2 --revision 1 --pause paused --actor Sera
```

Questions start a separate evidence thread. The current client retrieves linked source material and verification records. It does not yet run a full conversational agent. A missed question remains available in the card's history.

### Open the board in a browser

On a Mac with the [web LaunchAgent](docs/web-service.md) installed, bookmark **http://127.0.0.1:17451/**. Pair your browser once by comparing the code on the page with the macOS prompt. Only approve a matching request you just started. This is a local operator interface: a paired browser can use **every** project, not just the current one.

For a temporary session instead, launch the browser client from this checkout:

```sh
cargo run --locked --bin panda -- --home "$PWD/.pandaemon/host" web
```

Open the printed local URL in a private browser window. **Keep the launch URL private**: it contains a session credential that grants operator access, including history, editing, chat and proposal confirmation. Don't share or log it. The listener is local to this machine; stop it with Control-C. This stops the web client, not the supervisor.

The browser uses the same cards as the CLI and Mac app. Use a current server for editing; rebuilding the CLI alone does not upgrade the running server. The browser does not start development or deploy code.

### Start a project by talking to the board

At **Top level**, try “Help me start a garden planner. What should we decide first?” Ask the agent to propose a project, review the title, then confirm to create a paused board. Open that board and ask for the first task. A confirmed task starts in **Ideas**, with its own conversation. Each new turn replaces the previous unconfirmed suggestion. Confirmation never starts a worker.

Sending a message uses Pandaemon’s OpenAI subscription sign-in and can consume usage even on a paused board. The agent sees a bounded excerpt of that conversation plus project titles and IDs at Top level, or the selected card’s details and immediate child summaries elsewhere. It does not inspect repositories or run commands. Conversations are stored locally with the board and visible to other operators. Don’t put credentials in messages or cards.

### Move a card or start work

On an ordinary project board, drag a card to an available column or use **Move to**. Moving a card organizes the board; it does not send a model request. In Progress and Done are not manual drop targets. Project roots, spec operations and the built-in development queue have separate controls.

To act on an Idea, choose **Start Work** on the card, or ask its board agent “Start work on the calendar idea.” Check the exact card and confirm. If the project is paused, authorizing one turn leaves it paused. A pause lower in the tree or an unmet dependency still prevents work.

One turn sends the selected card’s details to OpenAI. It can produce a written result, ask for clarification or create up to twelve child Ideas. It cannot browse, run commands, edit a repository, or automatically start those children. Review the result on the card. A result is not a verified completion. If a request is interrupted, refresh and check the attempt before starting another turn.

To prepare a board review from a pinned local Markdown spec, see [offline spec intake](docs/spec-intake.md). Generating the inputs does not write to the board.

### Ordinary card content

`add` and `update` accept `--description VALUE` and repeatable `--acceptance-check VALUE`. Quote shell arguments to preserve spaces and newlines; use `--description=VALUE` or `--acceptance-check=VALUE` for a value that starts with `-`. For example:

```sh
./scripts/dev.sh add 1 --title 'Prepare release' --actor Sera \
  --description 'First line
Second line' --acceptance-check '  check one  ' --acceptance-check ''
./scripts/dev.sh update 2 --revision 1 --actor Sera --acceptance-check 'replacement'
./scripts/dev.sh update 2 --revision 2 --actor Sera --clear-acceptance-checks --clear-description
```

On update each supplied field replaces its entire previous value; repeated checks form an ordered list, not an append. Omitted fields stay unchanged; on creation they start empty. An empty check is one empty string, whereas `--clear-acceptance-checks` removes all checks. `--clear-description` sets the description to empty. A set flag conflicts with its clear flag. Project roots cannot have content edits. Ordinary content is independent of reviewed feature inputs and plan products.

Board cards and the `history` card expose `ordinary_content` with `description` and `acceptance_checks`; the existing runtime description remains separate. Each supplied description's JSON-encoded string and supplied checks' JSON-encoded array is limited independently to 128,000 UTF-8 bytes, including JSON escaping. Omitted oversized existing fields can still be kept, and clearing is allowed. Board responses contain a bounded prefix of complete cards; an individually oversized card or an irreducibly oversized history returns an error instead of clipping content. Content writes return only an ID and committed revision receipt; use board or history to read content. An expected-revision conflict rejects the entire update. A timeout or downstream failure after a request may mean it committed: check card state and revision before retrying, rather than replaying blindly. Older servers do not support content writes; upgrade the server before using these flags.

The private supervised protocol uses `Agent` operations `ordinary-card-add-v1` and `ordinary-card-update-v1` for content writes. These take the ordinary add or update parameters plus a `content` object: omit a key to keep it, use `null` to clear it, or supply its exact string or string-list value. Legacy `Add` and `Update` requests and their reply shapes stay unchanged. The CLI does not retry a content operation as a legacy request.

## Plan the next feature

Use a stable ID to give the planner a request. Repeating an identical request returns the same cards. A different brief needs a different ID.

```sh
./scripts/dev.sh feature --id retry-ui --actor Sera --title 'Show the reason and next retry time for waiting work on Mac'
./scripts/dev.sh work --once
```

This creates a parent and planning card. The planning result creates a specification and review. A request for changes creates a revision card and a fresh review. Approval creates implementation, integration and verification cards linked to that specification. Each reviewer runs in a separate attempt. New features stop at verification by default. Add `--release` to `feature` to include a server release card, then use `work --self-deploy` to authorize supervised deployment. Use release cards only for server changes. A binary that matches the confirmed digest is rejected as already running. The worker never advances your main branch. Select the next base explicitly if you want another change to build on a verified commit.

`work` starts or reconnects the development host and runs the foreground worker. It uses the local development repository if present, otherwise the current checkout. Omit `--once` to continue polling. If the process stops, the server keeps the board. Wait for outstanding work to finish before stopping a worker. Check `board` and `history` for waiting reasons and delivery evidence even when a one-shot worker exits successfully.

### Model selection for scoped native development

`panda develop` (including the scoped worker service that invokes it) and `panda run --once --feature-card ID` default to `gpt-6.3-astra` at `xhigh` for new native attempts. Override with `--model gpt-6.1-terra` to select Terra at the same effort for one invocation:

```sh
panda run --once --feature-card ID --repo PATH --base SHA --model gpt-6.1-terra
panda develop --feature-card ID --repo PATH --base SHA --model gpt-6.1-terra
```

Use `--home` to point `panda` at the intended development board. The first command only drains eligible native children of the feature; it cannot run verification or release. `develop` can also dispatch hosted verification as before; model selection applies only to its native phase and does not authorize promotion. Only the two exact model IDs are accepted. `--model` is not supported with unscoped `run`, `--codex`, or `--self-deploy`.

Use an updated CLI and server for Astra. Older servers reject the versioned claim rather than assigning Terra; an explicit Terra override uses the existing claim protocol. There is no automatic fallback to Terra, Codex, or another provider. History records the requested model and effort in the pinned assignment and attributes Astra attempts to `astra-local`. This is not independent confirmation of which model the provider served. Unscoped workers, the legacy Codex adapter, direct prompts, and recovery commands retain their defaults. Existing attempts and history are not rewritten.

## Connect a model and open the Mac client

Open **Pandaemon → Settings** (⌘,) and sign in with ChatGPT. Finish authorization in a browser on the same Mac: the callback uses loopback and PKCE. Pandaemon manages its own credentials, not the Codex CLI or Marten login. Settings also lets you save and remove optional Jev and DeepSeek keys. `./scripts/dev.sh providers` reports local readiness, not network access or provider acceptance. Use a matching build of the app and CLI: `dev.sh start` does not replace existing installed binaries.

`./scripts/dev.sh app` starts the development host and opens the installed development client, building from SwiftPM if absent. To package a standalone app for a running development host, run the following from the checkout. Choose a new output path if that destination already exists.

```sh
./scripts/package-mac.sh --home "$PWD/.pandaemon/host" --output "$PWD/.pandaemon/Pandaemon.app"
```

The development app points to this checkout's CLI and board using absolute paths. It does not register a login job. Use the installer for a persistent installation.

## Work the first project

`panda bootstrap` is idempotent. It creates a feature, a planning assignment and seven optional Ideas. Delivering the plan creates the specification, revision request, new definition, approval, implementation, integration, verification and release cards. The starter graph exercises completed-child counts. Implementation waits for the revised definition and an independent affirmative review. A failed verification cannot enable release. The initial graph is a fixture for exercising the whole pipeline. On a checkout that already contains the feature, choose a fresh assignment for further development.

Only use trusted local projects and a private home. Project scripts have the local user's authority. Worker session credentials and private directories do not isolate hostile shell code or different processes running under the same user.

### Autonomous worker

Point the worker at a Git repository containing the intended base commit. Uncommitted checkout edits are absent from newly allocated worktrees. The development run on this Mac uses a separate local repository under `.pandaemon/source` to leave the original branch untouched. On a fresh clone use the committed repository path instead.

```sh
./scripts/dev.sh providers
./scripts/dev.sh run --repo "$PWD/.pandaemon/source" --once
```

Omit `--once` to keep polling. The worker can dispatch independent eligible cards concurrently. Pauses are checked at claim and heartbeat boundaries. The runner is a separate process from the server and must be running for autonomous dispatch. Review waiting reasons and retained work before clearing any interrupted operation. A worker with an ambiguous execution marker stops for reconciliation.

For a reviewed feature, write the original outcome in `panda feature --title` and optionally supply repeatable `--acceptance-check` arguments for observable conditions. The submitted brief is immutable for that feature ID. Planning adds nonempty `acceptance_checks`; subsequent assignments carry the original goal, original checks and the exact plan's checks in `feature_criteria`. Drafts, revisions and independent reviews each deliver `scope_checks` (one `id`, `status` of `covered` or `gap`, and `evidence` per criterion). Approval requires complete coverage from both the proposal and independent review. Addressing the last review alone is not enough.

Integration independently assesses the combined commit against the same criteria. Each covered row needs distinct `behavior` and `verification` objects (`path`, 1-based `line`, exact `excerpt`), citing the implementation and a targeted test or other committed verification evidence. The native worker and `panda develop` check those citations against Git objects for the exact integration commit. A gap blocks integration delivery; general hosted CI cannot substitute for the audit. This validates the coverage record and citations, not that the cited lines prove the stated outcome or that a specific test ran. A trusted reviewer can still be wrong, and native integration can inspect tests but cannot execute them.

If an original criterion explicitly requires a hosted test pass, the audit can cite the implemented behavior and committed verification while recording **execution pending** in a separate `hosted_ci_dependencies` array. For example: `[{"criterion_id":"plan-9","required_check":"pandaemon_macos_rust_swift_v1"}]`. `covered` describes audited source coverage, not a test result. The named profile requires the pinned macOS 15 workflow's locked serial Rust workspace tests, Swift Mac client tests, and trusted receipt for the exact integration commit. `panda develop` checks the binding and revalidates that hosted pass before promotion. Missing behavior, missing citations, or a required check not exercised by this exact profile still blocks as a gap. Only this profile is supported; it cannot defer checks outside those suites (for example manual UI validation, a different OS, or a custom workflow). A failed, skipped, absent, differently correlated, or wrong-revision run cannot satisfy it, even if a diagnostic run or local rerun passes separately.

If a final integration audit is malformed or its citations fail validation, the worker allows one corrective read-only audit on the same clean commit under the same lease. It reports canonical criterion IDs for missing rows and explicit gaps, or which row and citation field to correct, without replaying the rejected answer or cherry-picking again. An explicit scope gap, lease loss, changed checkout, or uncertain delivery is not retried by this loop.

### Recovering an interrupted implementation

`resume-implementation` can finish a **first-attempt native feature implementation** after the supervisor restarts and fences the original lease. Both the original native runner and the recovery CLI/server must support this path. Use an explicit full `--base` SHA when starting the worker; legacy markers, symbolic bases such as `HEAD`, other workers, preexisting blocks, intervening card edits or attempts, and unresolved operations are not recoverable this way. Never convert an old marker to the new format.

1. Stop the dispatchers and any controller using this board. Confirm the original worker has stopped before inspecting or editing its retained worktree. Keep other operators/tools out of it. Review `panda history CARD` for the supervised interruption and the exact approved inputs. The recovery command independently checks interruption evidence and acquires the marker lock held by the original native writer; a restart alone does not prove the writer is gone.
2. Review all retained tracked, staged, untracked and ignored changes in the **registered detached** checkout (`$PANDAEMON_HOME/workspaces/card-$IMPLEMENTATION_CARD/worktree`), against the exact approved specification and base. Review or run checks as appropriate, then manually commit only the intended changes as one nonempty commit directly on the original base. Preserve anything unreviewed separately; the checkout must be clean, including ignored files. Do not reset or clean it blindly.
3. Read `git_ref` from the same card workspace's `registration.json`. If that protective ref is still at the base after your manual commit, pin the reviewed commit with `git -C "$WORKTREE" update-ref "$RETAINED_REF" "$COMMIT_SHA" "$BASE_SHA"`. If the ref differs from both the base and reviewed commit, stop and reconcile manually. Do not edit the registration or pending marker. Confirm the exact commit/diff, then explicitly consent to delivery:

```sh
panda --home "$PANDAEMON_HOME" resume-implementation --card "$IMPLEMENTATION_CARD" \
  --feature-card "$FEATURE_CARD" --repo "$REPO" --base "$BASE_SHA" --commit "$COMMIT_SHA" \
  --summary 'Describe what was reviewed, what checks ran, and any limitations' --confirm-reviewed
```

Recovery does not change the checkout, replay model turns, run tests, or contact a remote. It claims the unchanged card revision and previous attempt generation and compares the exact pinned inputs before delivering. The result records manual review, not automatic verification; independent integration and verification are still required. Only a confirmed matching delivery archives the marker. For any refusal or uncertain result, leave the marker and inspect history and the worktree; do not blindly reclaim or retry. A failure after acquiring the new claim may need manual reconciliation. This is an operator-assisted path, not transparent failover.

### Recovering an interrupted integration

To recover one blocked native feature integration, first stop feature workers/controllers and confirm the interrupted worker is no longer running. Use the exact full base and retained integration commit SHAs:

```sh
panda --home "$PANDAEMON_HOME" resume-integration --card "$INTEGRATION_CARD" \
  --feature-card "$FEATURE_CARD" --repo "$REPO" --base "$BASE_SHA" --commit "$INTEGRATION_SHA"
```

The command requires the original interruption marker, ended attempt, unchanged input pins, and registered clean integration checkout. It compares both commits' sole parent and resulting tree, then uses the native model for a read-only audit. It never cherry-picks, runs tests, pushes, promotes, or deploys. It archives the marker in `runner-pending-archive` only after the board confirms exact delivery. If a worker wins the claim or a delivery outcome is uncertain, inspect board history; do not clear the marker or retry blindly.

A native audit that finds a gap blocks delivery and reports the exact affected IDs (including `goal`) grouped by one reason per criterion: `missing_behavior`, `missing_test`, `unverifiable_scope`, or `unsupported_execution`. The diagnostic gives a fixed next step rather than quoting the model's response. These reason codes do not relax coverage or change the successful audit payload. The audit prompt includes as many whole changed-path rows as fit its advisory budget; an incomplete or omitted list is not evidence that a path was unchanged.

When recovering an integration with a known hosted prerequisite, add `--require-hosted-ci CRITERION_ID` (repeatable; for example, `--require-hosted-ci plan-9`). This requires the audit to include that binding; it does not create the binding, waive citations, or authorize CI dispatch. The requirement text is unchanged. The CLI cannot infer all required runs mechanically from free-form criteria; the auditor must identify them, and the recovery flag makes known requirements explicit and non-optional.

Optionally add `--evidence-run RUN_ID` for a completed diagnostic run of the pinned workflow. Using the controller's existing `gh` authentication, the command makes read-only GitHub API requests before reopening the card. It requires exact pinned workflow bytes at `--base`, a dispatch from `main` at that SHA, the exact `--commit` and correlation format, and successful Rust, Swift and trusted receipt steps on the current first attempt. A mismatch, rerun, unsuccessful result, or unavailable API stops recovery before reclaiming the card. Only verified suite-pass facts go into the read-only audit prompt, not logs or artifacts. They do not prove criterion coverage, including test conditions the workflow does not verify. Criteria, committed citations, and explicit hosted bindings still apply. The diagnostic run is never adopted as a pipeline receipt; `panda develop` must still verify separately through its normal pipeline.

The optional dependency lives in the existing opaque result payload. Guarded server `827883f` preserves it unchanged and still validates and stamps the normal v1 scope audit, so this recovery does not require a server upgrade. Use the updated CLI for both audit and `develop`: the original v1 controller can read these audit products because the stamp and `scope_checks` are unchanged, but it ignores the new field (including malformed or unknown bindings). Its existing promotion gate still requires the same exact hosted suites and receipt, but it cannot enforce the typed contract or the recovery flag; do not use it for conditional recovery or promotion. No board protocol, receipt, workflow, or storage format was changed.

**Upgrade and rollback:** Stop feature workers/controllers and reconcile in-flight work before upgrading both `panda-server` and `panda` (including worker and `develop` invocations). Guarded creation uses the versioned `feature-guarded-v1` operation; an older server rejects it without creating cards, and the new CLI never falls back. The new server rejects unversioned creation by old CLIs. Read-only board/history commands use the existing wire format. No storage migration or history rewrite is required. Already delivered results remain in history; audited passes can be retried by read-only hosted revalidation without claiming or dispatching again. An unaudited historical pass is not eligible for a new promotion; if additional work is needed, start a new ID with the complete brief. On binary rollback, keep feature creation, workers, and `develop`/promotion disabled until matching guarded versions are restored: older binaries cannot enforce these gates on retained state. Do not clear receipts, leases, or recovery markers to make a rollback retryable.

To drain just one feature on an already-running server, use the numeric parent card ID returned in `feature` by `panda feature`:

```sh
panda --home "$PANDAEMON_HOME" run --repo "$REPO" --feature-card "$FEATURE_CARD" --once
```

This native-only mode claims eligible direct children by ID and refreshes the board as the feature expands. It leaves pending reconciliation markers and future retries alone, does not claim verification or release cards, and exits when it cannot make progress. It cannot be combined with `--codex` or `--self-deploy`. Use the matching guarded CLI and server for reviewed features.

The native worker uses Pandaemon’s OpenAI subscription login and bounded worktree file tools. Only implementation can write files. It has no shell or test execution tool. **Native verification blocks rather than accepting a model verdict for unrun tests.** Use a trusted external verifier on the exact integration revision. The isolated verification prototype is unavailable and has no host fallback. The explicit `--codex PATH` legacy adapter is separate and is never selected automatically.

`panda invoke openai` and `panda invoke deepseek` take a JSON object with a `prompt` string on stdin. `panda invoke jev` takes `state` and `question` strings. DeepSeek and Jev require explicit requests and can incur charges. Keep credentials out of card text, prompts, scripts, logs and deliverables.

For direct OpenAI requests, set `model` to `gpt-6.3-astra` or `gpt-6.1-terra`. Omitting it keeps Terra; unknown names are rejected. This selection applies only to that direct invocation; native feature work has a separate default and CLI override described above. DeepSeek uses `deepseek-flash`, the provider’s [current Flash alias](https://api-docs.deepseek.com/updates/).

```sh
printf '%s\n' '{"model":"gpt-6.3-astra","prompt":"Reply with OK."}' | panda invoke openai
```

### External workers

The same board can be worked from an existing agent session without handing it provider keys. A trusted operator can claim one assignment, keep its opaque ticket outside the worktree, and send the returned public JSON to that worker.

```sh
private=$(mktemp -d)
./scripts/dev.sh next --worker terra-local --ticket "$private/session"
./scripts/dev.sh tools --ticket "$private/session"
./scripts/dev.sh call assignment --ticket "$private/session"
./scripts/dev.sh heartbeat --ticket "$private/session"
```

A null claim means no eligible work. Tickets expire after ten minutes without renewal. `workspace --ticket FILE --repo PATH` opens or recovers the card's worktree. Its `bash --operation ID` subcommand reads trusted Bash from stdin. The nested `panda call card` command resolves identity from the session. A repeated operation ID returns its saved result or an explicit reconciliation error. `commit --message TEXT` retains an implementation revision. `integrate` cherry-picks the precise implementation input on the separate integration card.

Deliver with `panda deliver --ticket FILE --file RESULT.json`. The result includes a nonempty `summary` string and a `verdict` such as `delivered`, `changes_requested`, `approved`, `passed` or `failed` as the assignment requires. Include the full `commit` hash for code, integration and verification. Use `panda release --ticket FILE --reason TEXT` to return an unfinished assignment or add `--blocked` if it needs intervention. Delete local tickets when done.

## Release and recovery

`panda ship --repo PATH --card ID --wait` builds from a clean worktree at the exact integration revision consumed by a passing verification. To opt into this step in the worker loop, add `--self-deploy` to `panda run`. The lower-level `panda deploy EXECUTABLE --source REV --id ID [--card ID] [--sha256 HASH]` stages a trusted build. It returns a durable receipt. Reusing the ID returns the same record. A quarantined digest requires an explicit `--retry` and a new ID.

`panda status` reads the local journal even when the API is down. A live supervisor rehearses on a disposable state copy, tests the preceding binary against it, drains, captures a SQLite backup, starts a fenced generation and watches scheduler progress before promotion. Defaults are 30 seconds for startup, five minutes of live trial and five seconds between probes. An interrupted trial is rejected at restart. After admission, recovery reopens current state to preserve acknowledged edits. `panda rollback --id ID` requests the retained compatible release through the same path.

An uncertain writer lock stops dispatch. Inspect the recovery journal and logs before deciding how to repair ownership. Never delete a lock to force a second writer. Retention and cleanup of old backups, workspace refs and logs are manual in this build.

## Verification and boundaries

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --locked
swift test --package-path mac
./scripts/tests/installer-test.sh
./scripts/tests/openai-test.sh
./scripts/tests/package-mac-test.sh
```

The process suite injects failed builds, stale scheduler responses, interrupted trials, unavailable backups, locked writers and crash loops. It also drives a model-free worker through a real Git integration using a synthetic CLI. Installer tests use a temporary home, real plist validation and a simulated launch controller.

This is a local development build. Its private file-based CLI transport, synthetic health job and trusted-shell boundary are interim implementations. Rehearsals clear the environment and use disposable paths, but do not OS-sandbox an adversarial binary. Do not deploy incompatible migrations. The authenticated HTTP service, remote workers, independent decision inbox, advanced context recovery, iOS and the remaining features in the spec are still open.
