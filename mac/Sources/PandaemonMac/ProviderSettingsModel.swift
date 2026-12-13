import Foundation
import Combine

@MainActor
final class ProviderSettingsModel: ObservableObject {
    enum Operation: Equatable {
        case refresh, login, cancelling, save(KeyProvider), logout(AuthProvider)
    }

    struct Notice: Equatable {
        let message: String
        let isError: Bool
    }

    @Published private(set) var readiness: ProviderReadiness?
    @Published private(set) var operation: Operation?
    @Published private(set) var authorizationURL: URL?
    @Published private(set) var notice: Notice?
    @Published private(set) var statusError: String?

    private let auth: any ProviderAuthenticating
    private var work: Task<Void, Never>?
    private var loginID: UUID?
    private var visible = false
    private var refreshOnFinish = false

    init(auth: any ProviderAuthenticating = ProviderAuth()) { self.auth = auth }

    func show() {
        guard !visible else { return }
        visible = true
        if work == nil { refresh() } else { refreshOnFinish = true }
    }

    func hide() {
        visible = false
        refreshOnFinish = false
        loginID = nil
        authorizationURL = nil
        notice = nil
        work?.cancel()
    }

    func refresh() {
        start(.refresh) { await $0.loadStatus() }
    }

    func login() {
        start(.login) { model in
            let id = UUID()
            model.loginID = id
            let success = await model.perform("OpenAI sign-in", success: "OpenAI sign-in completed.") {
                try await model.auth.loginOpenAI { [weak model] authorization in
                    Task { @MainActor in
                        guard let model, model.loginID == id, model.operation == .login else { return }
                        model.authorizationURL = authorization.url
                    }
                }
            }
            model.loginID = nil
            model.authorizationURL = nil
            // Cancellation can race a successful callback. Recheck status instead
            // of assuming whether credentials were saved.
            if model.visible {
                if success || !Task.isCancelled { await model.loadStatus() }
                else { model.refreshOnFinish = true }
            }
        }
    }

    func cancelLogin() {
        guard operation == .login else { return }
        operation = .cancelling
        authorizationURL = nil
        loginID = nil
        work?.cancel()
    }

    func save(_ provider: KeyProvider, key: String) {
        let name = provider.authProvider.name
        start(.save(provider)) { model in
            _ = await model.perform("Saving the \(name) key", success: "\(name) key saved.") {
                try await model.auth.set(provider, key: key)
            }
            await model.loadStatus()
        }
    }

    func logout(_ provider: AuthProvider) {
        let name = provider.name
        start(.logout(provider)) { model in
            _ = await model.perform("Removing \(name) credentials",
                                    success: provider == .openai ? "Signed out of OpenAI." : "\(name) key removed.") {
                try await model.auth.logout(provider)
            }
            await model.loadStatus()
        }
    }

    func browserOpenFailed(for url: URL) {
        guard authorizationURL == url else { return }
        notice = Notice(message: "Could not open the browser. Try again on this Mac.", isError: true)
    }

    func browserOpened(for url: URL) {
        guard authorizationURL == url else { return }
        notice = nil
    }

    private func start(_ operation: Operation, run: @escaping @MainActor (ProviderSettingsModel) async -> Void) {
        guard work == nil else { return }
        self.operation = operation
        notice = nil
        statusError = nil
        work = Task {
            if !Task.isCancelled { await run(self) }
            self.work = nil
            self.operation = nil
            if self.refreshOnFinish && self.visible {
                self.refreshOnFinish = false
                self.refresh()
            }
        }
    }

    private func perform(_ action: String, success: String, run: () async throws -> Void) async -> Bool {
        do {
            try await run()
            try Task.checkCancellation()
            notice = Notice(message: success, isError: false)
            return true
        } catch {
            if !Task.isCancelled {
                notice = Notice(message: "\(action) failed. \(Self.safeMessage(for: error))", isError: true)
            }
            return false
        }
    }

    private func loadStatus() async {
        guard !Task.isCancelled else { return }
        do {
            let status = try await auth.status()
            try Task.checkCancellation()
            readiness = status
        } catch {
            guard !Task.isCancelled else { return }
            readiness = nil
            statusError = "Could not refresh provider status. \(Self.safeMessage(for: error))"
        }
    }

    private static func safeMessage(for error: Error) -> String {
        (error as? AuthError ?? .failed).errorDescription ?? "Try again."
    }
}
