import AppKit
import SwiftUI

@MainActor
struct ProviderSettings: View {
    @StateObject private var model = ProviderSettingsModel()
    @Environment(\.openURL) private var openURL
    @State private var jevKey = ""
    @State private var deepseekKey = ""
    @State private var removal: AuthProvider?
    @AccessibilityFocusState private var authorizationFocused: Bool

    var body: some View {
        Form {
            Section {
                HStack(alignment: .top) {
                    VStack(alignment: .leading, spacing: 4) {
                        Text("Provider Accounts").font(.title2.weight(.semibold))
                        Text("Connect Pandaemon to your own providers.").foregroundStyle(.secondary)
                    }
                    Spacer()
                    if model.operation != nil {
                        ProgressView().controlSize(.small).accessibilityLabel("Provider request in progress")
                    }
                    Button { model.refresh() } label: {
                        Label("Refresh status", systemImage: "arrow.clockwise")
                    }
                    .labelStyle(.iconOnly)
                    .help("Refresh provider status")
                    .disabled(model.operation != nil)
                }
                if let notice = model.notice {
                    Label(notice.message, systemImage: notice.isError ? "exclamationmark.circle" : "checkmark.circle")
                        .foregroundStyle(notice.isError ? Color.orange : Color.green)
                }
                if let error = model.statusError {
                    Label(error, systemImage: "exclamationmark.triangle").foregroundStyle(.orange)
                }
            }

            Section {
                providerHeader("ChatGPT subscription", status: openAIStatus)
                if model.operation == .login || model.operation == .cancelling {
                    VStack(alignment: .leading, spacing: 10) {
                        if let url = model.authorizationURL {
                            Text("Complete sign-in in a browser on this Mac. Pandaemon will update automatically when you’re done.")
                                .foregroundStyle(.secondary)
                            HStack {
                                Button {
                                    openURL(url) { accepted in
                                        if accepted { model.browserOpened(for: url) }
                                        else { model.browserOpenFailed(for: url) }
                                    }
                                } label: {
                                    Label("Open Browser", systemImage: "arrow.up.right.square")
                                }
                                .buttonStyle(.borderedProminent)
                                .accessibilityFocused($authorizationFocused)
                                Button("Cancel Sign-In") { model.cancelLogin() }
                            }
                        } else if model.operation == .cancelling {
                            Text("Cancelling sign-in…").foregroundStyle(.secondary)
                        } else {
                            Text("Preparing browser sign-in…").foregroundStyle(.secondary)
                            Button("Cancel Sign-In") { model.cancelLogin() }
                        }
                    }
                } else {
                    HStack {
                        if model.readiness?.openai.ready != true {
                            Button(model.readiness?.openai.hasToken == true ? "Sign In Again…" : "Sign In…") { model.login() }
                                .buttonStyle(.borderedProminent)
                        }
                        if let state = model.readiness?.openai, state.hasToken || !state.storageHealthy {
                            Button("Sign Out…") { removal = .openai }
                        }
                    }
                    .disabled(model.operation != nil)
                }
            } header: {
                Label("OpenAI", systemImage: "person.crop.circle")
            }

            Section {
                keyEditor(.jev, key: $jevKey, subtitle: "Second opinions and evaluations", status: jevStatus,
                          canRemove: model.readiness.map { $0.jev.hasKey || !$0.jev.storageHealthy } ?? false)
            } header: {
                Label("Jev · Optional", systemImage: "checkmark.bubble")
            }

            Section {
                keyEditor(.deepseek, key: $deepseekKey, subtitle: "DeepSeek models", status: deepSeekStatus,
                          canRemove: model.readiness.map { $0.deepseek.hasKey || !$0.deepseek.storageHealthy } ?? false)
            } header: {
                Label("DeepSeek · Optional", systemImage: "sparkles")
            } footer: {
                Text("Pandaemon’s CLI manages credentials on this Mac. Saved keys are never displayed here.")
            }
        }
        .formStyle(.grouped)
        .frame(width: 570, height: 585)
        .background(SettingsWindowLifecycle(show: model.show, hide: closeSettings))
        .onAppear { model.show() }
        .onDisappear { closeSettings() }
        .onChange(of: model.authorizationURL) { authorizationFocused = $0 != nil }
        .confirmationDialog(removal == .openai ? "Sign out of OpenAI?" : "Remove the \(removal?.name ?? "provider") key?",
                            isPresented: Binding(get: { removal != nil }, set: { if !$0 { removal = nil } }),
                            titleVisibility: .visible, presenting: removal) { provider in
            Button(provider == .openai ? "Sign Out" : "Remove Key", role: .destructive) {
                if provider == .jev { jevKey = "" }
                if provider == .deepseek { deepseekKey = "" }
                model.logout(provider)
                removal = nil
            }
        } message: { provider in
            Text(provider == .openai ? "Pandaemon will remove its local sign-in. Your ChatGPT account won’t be changed."
                 : "Pandaemon will stop using this key. The key itself won’t be revoked at the provider.")
        }
    }

    private func closeSettings() {
        jevKey = ""
        deepseekKey = ""
        removal = nil
        model.hide()
    }

    private func providerHeader(_ title: String, status: ReadinessBadge) -> some View {
        HStack(alignment: .firstTextBaseline) {
            Text(title)
            Spacer(minLength: 12)
            Label(status.title, systemImage: status.symbol)
                .font(.callout)
                .foregroundStyle(status.color)
        }
    }

    private func keyEditor(_ provider: KeyProvider, key: Binding<String>, subtitle: String,
                           status: ReadinessBadge, canRemove: Bool) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            providerHeader(subtitle, status: status)
            HStack {
                SecureField("Enter API key", text: key)
                    .accessibilityLabel("\(provider.authProvider.name) API key")
                    .onSubmit { save(provider, key: key) }
                Button(canRemove ? "Replace Key" : "Save Key") { save(provider, key: key) }
                    .disabled(key.wrappedValue.isEmpty)
                if canRemove {
                    Button("Remove…") { removal = provider.authProvider }
                }
            }
            .disabled(model.operation != nil)
        }
    }

    private func save(_ provider: KeyProvider, key: Binding<String>) {
        guard model.operation == nil, !key.wrappedValue.isEmpty else { return }
        model.save(provider, key: key.wrappedValue)
        key.wrappedValue = ""
    }

    private var unknownStatus: ReadinessBadge {
        .init(model.operation == .refresh ? "Checking…" : "Status unavailable")
    }

    private var openAIStatus: ReadinessBadge {
        guard let state = model.readiness?.openai else { return unknownStatus }
        if !state.storageHealthy { return .warning("Storage unavailable") }
        if state.ready { return .ready("Signed in") }
        if !state.hasToken { return .init("Not signed in") }
        if !state.unexpired { return .warning("Sign-in expired") }
        if !state.scopeOk { return .warning("Permissions missing") }
        return .warning("Sign-in required")
    }

    private var jevStatus: ReadinessBadge {
        guard let state = model.readiness?.jev else { return unknownStatus }
        if !state.storageHealthy { return .warning("Storage unavailable") }
        if state.ready { return .ready("Ready") }
        return state.hasKey ? .warning(state.enabled ? "Not ready" : "Disabled") : .init("No key")
    }

    private var deepSeekStatus: ReadinessBadge {
        guard let state = model.readiness?.deepseek else { return unknownStatus }
        if !state.storageHealthy { return .warning("Storage unavailable") }
        if state.ready { return .ready("Ready") }
        return state.hasKey ? .warning("Not ready") : .init("No key")
    }
}

private struct ReadinessBadge {
    let title: String
    let symbol: String
    let color: Color

    init(_ title: String, symbol: String = "circle", color: Color = .secondary) {
        self.title = title
        self.symbol = symbol
        self.color = color
    }

    static func ready(_ title: String) -> Self { .init(title, symbol: "checkmark.circle.fill", color: .green) }
    static func warning(_ title: String) -> Self { .init(title, symbol: "exclamationmark.circle", color: .orange) }
}

// SwiftUI may retain a Settings scene after its NSWindow closes. Observe this
// window specifically so closing it still drops drafts and cancels the CLI.
private struct SettingsWindowLifecycle: NSViewRepresentable {
    let show: () -> Void
    let hide: () -> Void

    func makeNSView(context: Context) -> ObserverView { ObserverView() }
    func updateNSView(_ view: ObserverView, context: Context) {
        view.show = show
        view.hide = hide
    }

    final class ObserverView: NSView {
        var show: () -> Void = {}
        var hide: () -> Void = {}

        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            let center = NotificationCenter.default
            center.removeObserver(self)
            guard let window else { return }
            center.addObserver(self, selector: #selector(didBecomeKey), name: NSWindow.didBecomeKeyNotification, object: window)
            center.addObserver(self, selector: #selector(willClose), name: NSWindow.willCloseNotification, object: window)
        }

        @objc private func didBecomeKey() { show() }
        @objc private func willClose() { hide() }
    }
}
