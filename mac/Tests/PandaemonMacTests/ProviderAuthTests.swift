import Darwin
import Foundation
import XCTest
@testable import PandaemonMac

final class ProviderAuthTests: XCTestCase {
    func testStatusDecodesReadinessAndIgnoresUnknownFields() async throws {
        let fake = try FakePanda(#"""
        [ "$#" -eq 2 ] && [ "$1 $2" = 'auth status' ] || exit 5
        cat <<'JSON'
        {"openai":{"storage_healthy":true,"has_token":true,"scope_ok":false,"unexpired":true,"ready":false},
         "jev":{"storage_healthy":true,"has_key":true,"enabled":true,"ready":true},
         "deepseek":{"storage_healthy":false,"has_key":false,"ready":false},"extra":42}
        JSON
        """#)
        let status = try await fake.auth.status()
        XCTAssertTrue(status.openai.hasToken)
        XCTAssertTrue(status.openai.unexpired)
        XCTAssertFalse(status.openai.scopeOk)
        XCTAssertFalse(status.openai.ready)
        XCTAssertTrue(status.jev.hasKey)
        XCTAssertTrue(status.jev.enabled)
        XCTAssertTrue(status.jev.ready)
        XCTAssertFalse(status.deepseek.storageHealthy)
    }

    func testSavesExactRawStdinAndLogsOutEachProvider() async throws {
        let fake = try FakePanda(#"""
        [ "$#" -eq 3 ] && [ "$1" = auth ] || exit 5
        exec 3<&0
        case "$2 $3" in
            'set jev'|'set deepseek') printf '%s' 'fake$&=/key' | cmp -s - /dev/fd/3 ;;
            'logout openai'|'logout jev'|'logout deepseek') exit 0 ;;
            *) exit 5 ;;
        esac
        """#)
        try await fake.auth.set(.jev, key: "fake$&=/key")
        try await fake.auth.set(.deepseek, key: "fake$&=/key")
        try await fake.auth.logout(.openai)
        try await fake.auth.logout(.jev)
        try await fake.auth.logout(.deepseek)
    }

    func testBrowserAuthorizationDeliveredWhileCLIStillWaiting() async throws {
        let fake = try FakePanda(#"""
        [ "$#" -eq 3 ] && [ "$1 $2 $3" = 'auth login openai' ] || exit 5
        printf '%s' '{"url":"https://auth.openai.com/oauth/authorize?client_id=fake'
        sleep 0.05
        printf '%s\n' '","code":null}'
        while [ ! -e "$HOME/authorize" ]; do sleep 0.02; done
        printf '%s\n' 'ignored after authorization record'
        """#)
        let authorize = fake.directory.appendingPathComponent("authorize")
        let received = expectation(description: "Browser URL arrives before login exits")
        try await fake.auth.loginOpenAI { action in
            XCTAssertEqual(action.url.absoluteString, "https://auth.openai.com/oauth/authorize?client_id=fake")
            // The CLI cannot exit successfully until the streamed URL reaches us.
            XCTAssertTrue(FileManager.default.createFile(atPath: authorize.path, contents: Data()))
            received.fulfill()
        }
        await fulfillment(of: [received], timeout: 1)
    }

    func testRejectsUntrustedBrowserURLAndMissingHandshake() async throws {
        for output in [
            "https://auth.openai.com.example.test/oauth",
            "http://auth.openai.com/oauth",
            "https://user@auth.openai.com/oauth"
        ] {
            let fake = try FakePanda("""
            printf '%s\\n' '{"url":"\(output)","code":null}'
            """)
            await expectError(.invalidResponse) {
                try await fake.auth.loginOpenAI { _ in XCTFail("Unexpected browser authorization") }
            }
        }
        let fake = try FakePanda("exit 0")
        await expectError(.invalidResponse) {
            try await fake.auth.loginOpenAI { _ in XCTFail("Unexpected browser authorization") }
        }
    }

    func testCancellationKillsCLIWaitingForBrowser() async throws {
        let fake = try FakePanda(#"""
        trap '' TERM
        printf '%s' "$$" > "$HOME/pid"
        printf '%s\n' '{"url":"https://auth.openai.com/oauth/authorize","code":null}'
        exec sleep 30
        """#)
        let received = expectation(description: "Browser URL arrives")
        let task = Task { try await fake.auth.loginOpenAI { _ in received.fulfill() } }
        await fulfillment(of: [received], timeout: 2)
        task.cancel()
        do {
            try await task.value
            XCTFail("Expected cancellation")
        } catch is CancellationError {
            try assertProcessGone(fake)
        } catch { XCTFail("Expected cancellation") }
    }

    func testTimeoutBeforeAndAfterBrowserURL() async throws {
        for sendsURL in [false, true] {
            let fake = try FakePanda(#"printf '%s' "$$" > "$HOME/pid""# + "\n" +
                (sendsURL ? #"printf '%s\n' '{"url":"https://auth.openai.com/oauth/authorize","code":null}'"# : "") +
                "\nexec sleep 30", commandTimeout: 0.3, loginTimeout: 0.15)
            await expectError(.timedOut) { try await fake.auth.loginOpenAI { _ in XCTAssertTrue(sendsURL) } }
            try assertProcessGone(fake)
        }
    }

    func testFailureNeverSurfacesSecretCLIOutputAndEarlyExitIsSafe() async throws {
        let fake = try FakePanda(#"""
        printf '%s\n' 'fake-secret-from-child' >&2
        printf '%s\n' 'fake-secret-from-child'
        exit 9
        """#)
        await expectError(.failed) { _ = try await fake.auth.status() }
        await expectError(.failed) { try await fake.auth.set(.deepseek, key: String(repeating: "x", count: 16_384)) }
        await expectError(.invalidKey) { try await fake.auth.set(.jev, key: "not\nan-api-key") }
    }

    private func expectError(_ expected: AuthError, action: () async throws -> Void, file: StaticString = #filePath, line: UInt = #line) async {
        do {
            try await action()
            XCTFail("Expected \(expected)", file: file, line: line)
        } catch {
            XCTAssertEqual(error as? AuthError, expected, file: file, line: line)
            XCTAssertFalse(error.localizedDescription.contains("fake-secret-from-child"), file: file, line: line)
        }
    }

    private func assertProcessGone(_ fake: FakePanda, file: StaticString = #filePath, line: UInt = #line) throws {
        let pid = try XCTUnwrap(Int32(String(contentsOf: fake.directory.appendingPathComponent("pid"), encoding: .utf8)))
        XCTAssertEqual(kill(pid, 0), -1, file: file, line: line)
        XCTAssertEqual(errno, ESRCH, file: file, line: line)
    }
}

private final class FakePanda {
    let directory: URL
    let auth: ProviderAuth

    init(_ script: String, commandTimeout: TimeInterval = 2, loginTimeout: TimeInterval = 3) throws {
        directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false, attributes: [.posixPermissions: 0o700])
        let executable = directory.appendingPathComponent("panda")
        auth = ProviderAuth(cli: CLI(environment: ["PANDAEMON_CLI": executable.path, "HOME": directory.path,
                                                   "PATH": "/usr/bin:/bin"]),
                            commandTimeout: commandTimeout, loginTimeout: loginTimeout)
        try ("#!/bin/sh\nset -eu\n" + script + "\n").write(to: executable, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: executable.path)
    }

    deinit { try? FileManager.default.removeItem(at: directory) }
}
