# Pandaemon for macOS

Build and run the SwiftUI client on macOS 13 or newer:

```sh
swift run --package-path mac PandaemonMac
```

The app calls the installed CLI at `~/Library/Application Support/Pandaemon/bin/panda`. Set `PANDAEMON_CLI` to an absolute executable path to use a different build, and `PANDAEMON_HOME` to select a non-default durable home. The CLI's status, board, history and ask commands must return JSON. Run tests with `swift test --package-path mac`.

## Provider accounts

Open **Pandaemon → Settings** (⌘,) to check provider readiness. To connect a ChatGPT subscription, choose **Sign In…** under OpenAI, then **Open Browser**. Complete the sign-in in a browser **on this Mac** so the browser can reach the CLI’s local callback. No code is needed. You can cancel in Settings or close the window to stop the pending sign-in. **Sign Out…** removes the local connection without changing your ChatGPT account.

Jev and DeepSeek are optional. Paste a key into its masked field and choose **Save Key**. To replace a key, enter a new one; to disconnect, choose **Remove…**. Settings sends new keys over CLI stdin, and never reads saved keys back. Provider account controls require a CLI that supports `panda auth`.

## Using the board

Select a project from the Pandaemon menu, open cards to explore their boards, and use the breadcrumb to return. Select a card title to edit its title, pause level and eligible column, inspect its history or ask about its work. Board details make those controls available on the current board itself. Add creates Ideas or Backlog cards under the current board. Refresh is automatic every 15 seconds and also available in the toolbar. If the CLI or service is unavailable, the last successfully loaded board remains visible with an error.

The empty state offers **Bootstrap Pandaemon** when the local CLI supports `bootstrap`; the board continues to poll while the initial release starts. History, answers and deployment status show summaries, with full JSON available in a disclosure. If an older CLI does not support a command, the app displays its error. The client is a local, single-user development build. It does not install a login job.
