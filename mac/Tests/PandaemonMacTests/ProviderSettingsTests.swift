import Foundation
import XCTest
@testable import PandaemonMac

@MainActor
final class ProviderSettingsTests: XCTestCase {
    func testSignInAndSignOutRefreshProviderReadiness() async throws {
        let fake = try FakeAuth()
        let model = ProviderSettingsModel(auth: fake)
        model.show()
        try await waitUntil { model.readiness?.openai.ready == false && model.operation == nil }
        model.login()
        try await waitUntil { model.authorizationURL != nil && model.operation == .login }
        await fake.authorize()
        try await waitUntil { model.operation == nil }
        XCTAssertNil(model.authorizationURL)
        XCTAssertEqual(model.readiness?.openai.ready, true)
        XCTAssertEqual(model.notice?.isError, false)

        model.logout(.openai)
        try await waitUntil { model.operation == nil }
        XCTAssertEqual(model.readiness?.openai.ready, false)
    }

    func testCancelAndCloseDropURLAndPermitNewSignIn() async throws {
        let fake = try FakeAuth()
        let model = ProviderSettingsModel(auth: fake)
        model.show()
        try await waitUntil { model.operation == nil }
        model.login()
        try await waitUntil { model.authorizationURL != nil }
        model.cancelLogin()
        XCTAssertNil(model.authorizationURL)
        try await waitUntil { model.operation == nil }
        XCTAssertEqual(model.readiness?.openai.ready, false)
        XCTAssertNil(model.notice)

        model.login()
        try await waitUntil { model.authorizationURL != nil }
        model.hide()
        XCTAssertNil(model.authorizationURL)
        model.show()
        try await waitUntil { model.operation == nil }
        let cancellations = await fake.cancellations
        XCTAssertEqual(cancellations, 2)
        XCTAssertEqual(model.readiness?.openai.ready, false)
    }

    private struct ConditionTimedOut: Error {}

    private func waitUntil(_ condition: () -> Bool) async throws {
        let clock = ContinuousClock()
        let deadline = clock.now + .seconds(2)
        while !condition() {
            guard clock.now < deadline else { throw ConditionTimedOut() }
            try await Task.sleep(for: .milliseconds(10))
        }
    }
}

private actor FakeAuth: ProviderAuthenticating {
    private let authorization: BrowserAuthorization
    private var authorized = false
    private(set) var cancellations = 0

    init() throws {
        authorization = try JSONDecoder().decode(BrowserAuthorization.self,
            from: Data(#"{"url":"https://auth.openai.com/oauth/authorize","code":null}"#.utf8))
    }

    func status() -> ProviderReadiness {
        .init(openai: .init(storageHealthy: true, hasToken: authorized, scopeOk: authorized,
                            unexpired: authorized, ready: authorized),
              jev: .init(storageHealthy: true, hasKey: false, enabled: false, ready: false),
              deepseek: .init(storageHealthy: true, hasKey: false, ready: false))
    }

    func authorize() { authorized = true }
    func set(_ provider: KeyProvider, key: String) { }
    func logout(_ provider: AuthProvider) { if provider == .openai { authorized = false } }

    func loginOpenAI(onAuthorization: @escaping @Sendable (BrowserAuthorization) -> Void) async throws {
        onAuthorization(authorization)
        do {
            while !authorized { try await Task.sleep(for: .milliseconds(10)) }
        } catch {
            cancellations += 1
            throw error
        }
    }
}
