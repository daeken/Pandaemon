import AppKit
import SwiftUI

struct ReviewedRequestAction: View {
    @EnvironmentObject private var store: Store
    let card: Card
    let hasUnsavedEdits: Bool
    @State private var request: ReviewedRequest?

    var body: some View {
        let source = ReviewedRequest(card: card, tree: store.tree)
        if source.supportsBuiltInWorkflow {
            VStack(alignment: .leading, spacing: 4) {
                Button("Reviewed development guide…") { request = source }
                Text(hasUnsavedEdits ? "Uses the saved request only. Save your edits first if you want to include them."
                                     : "Prepare manual CLI commands. Nothing runs from the app.")
                    .font(.caption).foregroundColor(.secondary)
            }
            .sheet(item: $request) { snapshot in
                ReviewedRequestGuide(request: snapshot)
            }
        } else if ReviewedRequest.isOrdinaryRequest(card) {
            Text("The reviewed development guide is only available for requests on the built-in Pandaemon project.")
                .font(.caption).foregroundColor(.secondary)
        }
    }
}

private struct ReviewedRequestGuide: View {
    @Environment(\.dismiss) private var dismiss
    @EnvironmentObject private var store: Store
    @State private var commands: ReviewedRequestCommands
    @State private var clipboardNote = ""

    init(request: ReviewedRequest) {
        _commands = State(initialValue: ReviewedRequestCommands(request: request, cli: CLI()))
    }

    private var request: ReviewedRequest { commands.request }
    private var sourceIsCurrent: Bool {
        store.selected.map {
            $0.id == request.id && $0.revision == request.card.revision && $0.hasOrdinaryContent
                && ReviewedRequest(card: $0, tree: store.tree).supportsBuiltInWorkflow
        } == true
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Reviewed development").font(.title2.bold())
            Text("Opening, copying, or closing this guide does not run commands, change the board, spend provider usage, or dispatch CI. Run each step yourself, one at a time, in Terminal (zsh or Bash). Review before pressing Return.")
            Divider()
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    savedRequest
                    Divider()
                    prerequisites
                    Divider()
                    createFeature
                    Divider()
                    develop
                }.frame(maxWidth: .infinity, alignment: .leading)
            }
            Divider()
            HStack {
                Text(verbatim: clipboardNote).font(.caption).foregroundColor(.secondary)
                Spacer()
                Button("Close guide") { dismiss() }.keyboardShortcut(.cancelAction)
            }
        }.padding(20).frame(width: 640, height: 620)
    }

    private var savedRequest: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("Saved request #\(request.id) · revision \(request.card.revision)").font(.headline)
            Text(verbatim: request.card.title).textSelection(.enabled)
            if request.card.hasOrdinaryContent {
                DisclosureGroup("Saved description and checks (\(request.card.acceptanceChecks.count))") {
                    VStack(alignment: .leading, spacing: 6) {
                        Text(verbatim: request.card.description.isEmpty ? "(No description)" : request.card.description).textSelection(.enabled)
                        ForEach(Array(request.card.acceptanceChecks.enumerated()), id: \.offset) { index, check in
                            Text(verbatim: "\(index + 1). \(check.isEmpty ? "(Empty check)" : check)").textSelection(.enabled)
                        }
                    }.frame(maxWidth: .infinity, alignment: .leading)
                }
            }
            issues(request.briefIssues)
            if request.card.hasOrdinaryContent && !sourceIsCurrent {
                issues(["This saved request changed or is no longer available. Close the guide and reopen it from the current card before copying work commands."])
            }
            Text("The CLI has no feature description flag. The saved title and description together become the original goal (`--title`); each saved check becomes one `--acceptance-check`. Unsaved edits and job instructions are not copied.")
                .font(.callout).foregroundColor(.secondary)
        }
    }

    private var prerequisites: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("1. Check prerequisites").font(.headline)
            Text("Supported only for the public **daeken/Pandaemon** repository, not forks or other projects. Use the absolute path to its clean, primary checkout on `main` (not a linked worktree). Local `origin` must be `git@github.com:daeken/Pandaemon.git` or `ssh://git@github.com/daeken/Pandaemon.git`. Local and authoritative GitHub `main` must both match the exact base SHA. A local SHA or tracking ref alone is not proof of remote `main`.")
            Text("Use matching guarded `panda` and server builds, a running supervisor and server for this board’s home, and Pandaemon’s OpenAI subscription sign-in (Pandaemon → Settings; no Codex required). Native turns consume subscription usage and can hit limits; there’s no fixed cost estimate. DeepSeek and Jev are not required. For hosted verification, have GitHub SSH access with a trusted host key, permission to push the candidate, and authenticated `gh` on your PATH with access to dispatch and read Actions runs. Check your account’s Actions usage/billing.")
            Text("CLI: \(commands.executable)").font(.caption).textSelection(.enabled)
            Text("Board home: \(commands.home)").font(.caption).textSelection(.enabled)
            issues(commands.setupIssues)
            DisclosureGroup("Copy local checks (help, server, provider readiness)") {
                VStack(alignment: .leading, spacing: 8) {
                    Text("Run each separately. Help confirms the flags, `show` checks the running server, and `providers` checks local credentials without contacting providers. These do not prove server compatibility, prove remote access, or refresh credentials. Stop if anything is missing.")
                    ForEach(ReviewedRequestCommands.Preflight.allCases, id: \.self) { check in
                        commandRow(commands.preflight(check), label: "Copy \(check.rawValue)")
                    }
                }
            }
            TextField("Checkout path", text: $commands.repo, prompt: Text("/absolute/path/to/Pandaemon"))
            commandRow(commands.localBaseLookup, label: "Copy local HEAD lookup")
            TextField("Exact base SHA", text: $commands.base, prompt: Text("40 lowercase hex characters"))
            issues(commands.targetIssues)
            Text("Stop other workers/controllers for this board before creating the feature. Don’t run competing work against this scope. Keep secrets out of request text and the checkout. Commands can be retained in Terminal history, and native work sends task and source context to OpenAI. `develop` can push the candidate and its reachable commits to public GitHub and dispatch hosted macOS verification even without promotion. Treat Actions evidence as public.")
            Toggle("I checked the prerequisites and accept provider usage and public hosted verification.", isOn: $commands.prerequisitesConfirmed)
                .disabled(!commands.setupIssues.isEmpty || !commands.targetIssues.isEmpty || !request.briefIssues.isEmpty || !sourceIsCurrent)
        }
    }

    private var createFeature: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("2. Create a separate reviewed feature").font(.headline)
            Text("`feature` saves an immutable brief and creates a feature and planning card in Backlog. This is the first board write: planning becomes eligible subject to normal scheduling rules and a running worker could claim it. The command does not itself call a model, publish code, dispatch CI, or deploy. It does not convert or link the original card.")
            TextField("Feature actor", text: $commands.actor, prompt: Text("Your name or handle"))
            Text("Enter your own name or handle for the feature’s board history. This is an attribution label, not sign-in. It must be nonblank and at most 128 UTF-8 bytes.").font(.callout)
            if !commands.actor.isEmpty && !commands.validActor {
                issues(["Enter a nonblank feature actor of at most 128 UTF-8 bytes, without NUL characters."])
            }
            Text("Feature key: \(request.featureKey). Keep this key, the same brief, and the exact actor if retrieving the same feature. If output is missing or uncertain, inspect the board/history before retrying; don’t use a new key to work around uncertainty. Save the numeric `feature` value from the response, not `planning` or the original request ID.")
            commandRow(sourceIsCurrent ? commands.featureCommand : nil, label: "Copy feature command")
        }
    }

    private var develop: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("3. Work and verify that feature").font(.headline)
            TextField("Numeric feature card ID", text: $commands.featureCard, prompt: Text("From the feature response"))
            if !commands.featureCard.isEmpty && !commands.validFeatureCard {
                issues(["Enter the numeric feature card ID (at least 2), not the request ID or feature key."])
            }
            Text("`develop` scopes native work to this feature and binds it to this checkout and base. After reviewed integration, it can publish the exact candidate and dispatch the pinned GitHub Actions verification (macOS Rust workspace and Mac Swift tests, not manual UI or custom checks). It can stop at a review, block, or unresolved operation; inspect board/history and hosted evidence rather than blindly retrying. Native work cannot run shell commands or tests. Do not treat Done as a pass: review the reported verdict and exact commit.")
            Toggle("Also request Git promotion after a verified pass (`--promote`)", isOn: $commands.promote)
            Text("Default: no promotion. With promotion, the controller can fast-forward GitHub and local `main` after the verified pass and its safety checks. This requires permission to advance `main`. Neither choice deploys Pandaemon. No release is requested. Closing this guide cannot undo a command you already ran or cancel a hosted run.")
            commandRow(sourceIsCurrent ? commands.developCommand : nil, label: "Copy develop command")
        }
    }

    private func issues(_ messages: [String]) -> some View {
        ForEach(messages, id: \.self) { message in
            Label(message, systemImage: "exclamationmark.circle").font(.callout).foregroundColor(.orange)
        }
    }

    private func commandRow(_ command: String?, label: String) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Button(label) {
                guard let command else { return }
                let pasteboard = NSPasteboard.general
                pasteboard.clearContents()
                clipboardNote = pasteboard.setString(command, forType: .string) ? "Copied. Nothing ran." : "Could not copy the command."
            }.disabled(command == nil)
            if let command {
                DisclosureGroup("Preview command") {
                    Text(verbatim: command).font(.system(.caption, design: .monospaced)).textSelection(.enabled)
                }
            }
        }
    }
}
