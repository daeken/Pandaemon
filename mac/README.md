# Pandaemon for macOS

Build and run the SwiftUI client on macOS 13 or newer:

```sh
swift run --package-path mac PandaemonMac
```

The app calls the installed CLI at `~/Library/Application Support/Pandaemon/bin/panda`. Set `PANDAEMON_CLI` to an absolute executable path to use a different build, and `PANDAEMON_HOME` to select a non-default durable home. The CLI's status, board, history and ask commands must return JSON. Run tests with `swift test --package-path mac`.

For the opt-in real CLI content integration test, provision a disposable running server with a private home (`chmod 700`) and a parent card. Create an empty `.pandaemon-mac-content-test` marker in that home, then set `PANDAEMON_CONTENT_TEST_CLI` to the absolute CLI path, `PANDAEMON_CONTENT_TEST_HOME` to the absolute disposable home path, and `PANDAEMON_CONTENT_TEST_PARENT` to the parent ID. Run `swift test --package-path mac --filter OrdinaryContentIntegrationTests`. Use the current CLI with the current server for the normal round trip, or set `PANDAEMON_CONTENT_TEST_PREVIOUS_SERVER=1` with a pre-content server to check that title-only Add works and rich writes fail without falling back. The tests write to the supplied board and do not start or deploy a server. Never point them at a real board. Without these variables both are skipped.

## Provider accounts

Open **Pandaemon → Settings** (⌘,) to check provider readiness. To connect a ChatGPT subscription, choose **Sign In…** under OpenAI, then **Open Browser**. Complete the sign-in in a browser **on this Mac** so the browser can reach the CLI’s local callback. No code is needed. You can cancel in Settings or close the window to stop the pending sign-in. **Sign Out…** removes the local connection without changing your ChatGPT account.

Jev and DeepSeek are optional. Paste a key into its masked field and choose **Save Key**. To replace a key, enter a new one; to disconnect, choose **Remove…**. Settings sends new keys over CLI stdin, and never reads saved keys back. Provider account controls require a CLI that supports `panda auth`.

## Using the board

Select a project from the Pandaemon menu, open cards to explore their boards, and use the breadcrumb to return. Select a card title to edit its title, pause level and eligible column, inspect its history or ask about its work. Board details make those controls available on the current board itself. Add creates Ideas or Backlog cards under the current board. Refresh is automatic every 15 seconds and also available in the toolbar. If the CLI or service is unavailable, the last successfully loaded board remains visible with an error.

Add and card details offer a multiline ordinary description and individually ordered acceptance-check rows. Blank and duplicate rows are meaningful; remove all rows to clear the list, or use Clear checks. Save content separately from the title. Drafts remain in memory while navigating cards; if a revision changes or a save fails, inspect the refreshed content and choose whether to discard or explicitly reapply before saving again. If Add has an uncertain outcome, inspect the board before another attempt. Acknowledged content-bearing Adds keep the sheet and draft open until a refresh verifies the saved content; do not repeat an acknowledged Add. Title-only Adds continue to work with older servers. Drafts are not persisted when the app exits. Content writes require a compatible CLI and server; project roots reject them. The server limits each content field to 128,000 JSON-encoded bytes and bounded board reads may omit cards.

Reviewed features keep their saved column. On the tile, board header and in details, the app reports the recorded development verification outcome when the matching verification card and all committed direct children are present in the board response. Otherwise, if server counts show all committed children are Done, it reports that fact without treating Done as a pass. Older servers without the verdict field use this same fallback. Neither message establishes Git promotion or deployment. For a feature that requests a supervised release, consult the separate release card and its receipt.

A complete current board containing only the built-in root can offer optional **Bootstrap Pandaemon**, which creates the built-in development graph under that root; it does not start the service. The action is unavailable when the board read fails, while a refresh is pending, or when completeness cannot be established (including older responses without sufficient count metadata). A failed or uncertain Bootstrap may have taken effect; inspect the board and do not automatically repeat it. History, answers and deployment status show summaries, with full JSON available in a disclosure. If an older CLI does not support a command, the app displays its error. The client is a local, single-user development build. It does not install a login job.

## Safe board recovery

First identify the CLI executable and existing durable home actually selected by the app. Inspect its launch environment, including `PANDAEMON_CLI`, `PANDAEMON_HOME`, `PANDA_SOCKET` and `HOME`; despite its name, this CLI treats `PANDA_SOCKET` as a durable-home override that takes precedence over `PANDAEMON_HOME`. If uncertain, stop and ask the installation owner rather than guessing or creating another home. CLI `status` opens the selected home and may create the home or a lock file; use it only after confirming the existing home, never to guess one.

For an existing development host, inspect the selected home's `logs/supervisor.log` and verify whether its supervisor is running. If the owner has verified a previously working home with a confirmed release and no unresolved deployment or recovery, they can restart the existing supervisor binary with its original options and `--home` set to that exact home. Otherwise ask the owner to diagnose rather than guessing. **Do not use `./scripts/dev.sh start`, `app`, or `work` as offline recovery shortcuts**: they can build, deploy and run graph Bootstrap.

For an existing per-user installation, inspect `launchctl print gui/$(id -u)/local.pandaemon.supervisor`, confirm that the registered agent's `--home` matches the selected home, and inspect that home's `logs/supervisor.stderr.log`. If the matching job is registered but stopped and the home is known ready, use `launchctl kickstart gui/$(id -u)/local.pandaemon.supervisor` (without `-k`). If that existing matching agent was intentionally disabled, the `launchctl enable` and `launchctl bootstrap` procedure in [scripts/README.md](../scripts/README.md) can re-enable that same agent. Launchctl bootstrap registers a LaunchAgent; it is not Pandaemon graph Bootstrap. If registration, identity, release readiness or recovery state is unclear, stop and seek operator diagnosis. A running supervisor alone does not prove a board server is ready. Retry after restoring service; preserve and inspect any remaining error. Do not reset, overwrite, reinstall, stage, deploy or bootstrap a graph as an offline recovery step.

### Recovery regression tests

`swift test --package-path mac --filter BoardRecoveryTests` exercises the mounted app with local fixtures. For an optional real CLI/server round trip, build `panda` and `panda-server` with `cargo build --locked --offline --bin panda --bin panda-server` (requires cached dependencies), then set `PANDAEMON_RECOVERY_TEST_CLI`, `PANDAEMON_RECOVERY_TEST_SERVER`, and `PANDAEMON_RECOVERY_TEST_PYTHON` to the absolute paths of those two binaries and Python 3.8 or later. Run the same filter. This test creates and removes its own private home and uses a test-only filesystem mailbox relay instead of launching a supervisor or deploying a release. It does not use providers, a worker, or the network.

## Inspect recorded history

In **History**, review and verification outcomes are read from the returned products, not inferred from a card’s Done column. Each input and output has its own disclosure and provenance. Expand a row to select and copy the complete available content. When structured JSON has been reformatted, **Original payload** retains the recorded text; **Full product record** includes other fields such as criteria and pinned inputs. **Full JSON** shows the CLI response. The input section is a deduplicated collection of transitive inputs; its order does not imply a link to any one output.

History distinguishes a failed read, unsupported or missing data, and server-reported omissions from an empty result. **Refresh history** retries the read; it cannot recover entries omitted from a bounded response.

The offline `HistoryEvidenceTests` host the production history views and exercise native selection and copy serialization. For a manual end-to-end check on macOS, use a disposable fixture with multiple inputs and outputs and long successful and adverse results. Expand just one entry at a time, select the text and press Command-C, and compare the pasted content, original payload and provenance with the raw response. Confirm the other entries can still be expanded independently and that activity, attempts, revisions, recorded answers and release receipts remain accessible.

## Prepare reviewed development from a request

From an ordinary card’s details, open **Reviewed development guide…**. The guide uses the saved revision, not unsaved drafts, and prepares literal commands for macOS Terminal (zsh or Bash). It never runs them. This path supports only the authoritative public `daeken/Pandaemon` checkout on `main`; do not use it for a fork or another project. Follow the in-app prerequisite checks for the matching CLI/server, credentials, checkout and pinned base.

Enter your own name or handle in **Feature actor**, then run the **feature** command first. The actor is a required attribution label, not a sign-in; use the same actor if retrieving the same feature. The command creates a separate guarded feature and a planning card that other running workers may claim, so stop competing workers before creation. The title and any description become the feature’s `--title` (the original goal); checks keep their order as repeated `--acceptance-check` flags. The ordinary card is unchanged. Take the numeric `feature` value from the reply and use it in the separately copied **develop** command. That step uses OpenAI subscription usage and can publish a public candidate and dispatch GitHub Actions even without `--promote`. Opting in to promotion can advance Git `main` after a verified pass; neither command deploys the app. Closing the guide does not undo steps run in Terminal.

The guide tests use synthetic text and local shell argument capture. To additionally check the generated commands against the real CLI parser, set `PANDAEMON_GUIDE_TEST_CLI` to the absolute path of a trusted locally built `panda`, then run `swift test --package-path mac --filter ReviewedRequestTests`. This test uses an offline temporary home and a nonexistent checkout, and does not start a server.

## Ask about closed work

On a completed implementation card, open **Ask** and submit a question, or run `panda ask CARD --message 'Why did that descendant count?'`. This uses the selected local Pandaemon home and needs an active server with citation support. No provider login, network access, or new worker attempt is needed. The CLI returns JSON with `question` and `answer` transcript events; `answer.payload.answer` is readable text and `answer.payload.trace` (version 1) contains the exact product IDs, revisions, input links, and published results used in the answer.

In the app, follow a citation to see the saved result and the source card’s history, even if that card wasn't in the board snapshot. Find saved replies under **History → Recorded answer**. The question and citation trail are saved as a separate local fork; older activity can be omitted from the bounded History view. Older servers can still show a text answer without navigable citations.

Ask reports the rule and verification that were actually published. It does not open external report URLs, rerun checks, or reconstruct the historical board. If the evidence doesn't document the named descendant, the answer cannot establish why it counted. Missing or omitted evidence is labeled; a failed check is not a pass.
