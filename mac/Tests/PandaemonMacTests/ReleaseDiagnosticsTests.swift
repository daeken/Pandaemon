import Darwin
import Foundation
import XCTest
@testable import PandaemonMac

final class ReleaseDiagnosticsTests: XCTestCase {
    private let failure = #"{"kind":"release_result","actor":"supervisor","payload":{"deployment":"rehearsal-bad","evidence":{"id":"rehearsal-bad","outcome":"failed","reason":"scheduler failed to advance for three probes","release":{"sha256":"bad-digest"},"log":"logs/deploy-rehearsal-bad.log"}}}"#
    private let success = #"{"kind":"release_result","actor":"supervisor","payload":{"deployment":"card-18-good","evidence":{"id":"card-18-good","outcome":"confirmed","reason":null,"release":{"sha256":"good-digest"},"log":"logs/deploy-card-18-good.log"}}}"#
    private let fixtureLog = "scheduler failed to advance for three probes\n[not a link](https://example.invalid/)\n"

    func testHistoryKeepsFailedReceiptAndReadableLogAfterPromotion() throws {
        let root = try temporaryDirectory()
        let logURL = root.appendingPathComponent("logs/deploy-rehearsal-bad.log")
        try fixtureLog.write(to: logURL, atomically: true, encoding: .utf8)
        let before = try XCTUnwrap(receipts(in: "{\"events\":[\(failure)]}").first)
        XCTAssertEqual(try ReleaseLog.read(XCTUnwrap(before.log), home: root.path).text, fixtureLog)
        let after = receipts(in: "{\"events\":[\(failure),\(success)]}")

        XCTAssertEqual(after.map(\.deployment), ["card-18-good", "rehearsal-bad"])
        XCTAssertEqual(after.map(\.outcome), ["confirmed", "failed"])
        XCTAssertEqual(after.map(\.digest), ["good-digest", "bad-digest"])
        XCTAssertNil(after.first?.reason)
        let retained = try XCTUnwrap(after.last)
        XCTAssertEqual(retained.reason, "scheduler failed to advance for three probes")
        XCTAssertEqual(retained.reason, before.reason)
        XCTAssertEqual(retained.log, before.log)
        let log = try ReleaseLog.read(XCTUnwrap(retained.log), home: root.path)
        XCTAssertEqual(log.text, fixtureLog)
        XCTAssertFalse(log.truncated)
    }

    func testOlderHistoryAndPartialReceipts() throws {
        XCTAssertTrue(receipts(in: "{}").isEmpty)
        XCTAssertTrue(receipts(in: #"{"events":[{"kind":"message","payload":{"deployment":"x","evidence":{"log":"logs/deploy-x.log"}}}]}"#).isEmpty)
        let legacy = #"{"events":[{"input":{"kind":"release_result","payload":{"deployment":"legacy"}}}]}"#
        let receipt = try XCTUnwrap(receipts(in: legacy).first)
        XCTAssertEqual(receipt.deployment, "legacy")
        XCTAssertNil(receipt.outcome)
        XCTAssertNil(receipt.digest)
        XCTAssertNil(receipt.reason)
        XCTAssertNil(receipt.log)
        let nullLog = #"{"events":[{"kind":"release_result","payload":{"deployment":"old","evidence":{"outcome":"failed","log":null}}}]}"#
        XCTAssertEqual(receipts(in: nullLog).first?.outcome, "failed")
        XCTAssertNil(receipts(in: nullLog).first?.log)
    }

    func testLogReferenceRejectsTraversalAndUnrelatedPaths() {
        for path in ["/logs/deploy-test.log", "/etc/passwd", "logs/../logs/deploy-test.log",
                     "logs/./deploy-test.log", "logs//deploy-test.log", "logs/%2e%2e/deploy-test.log",
                     "logs/deploy-other.log", "logs-other/deploy-test.log", "logs/notes.txt",
                     "logs/deploy-test.log\0ignored", "file:///logs/deploy-test.log", "logs\\deploy-test.log"] {
            XCTAssertNil(ReleaseLogReference(deployment: "test", path: path), path)
        }
        for deployment in ["", "../x", "hello/world", "café", String(repeating: "a", count: 101)] {
            XCTAssertNil(ReleaseLogReference(deployment: deployment, path: "logs/deploy-\(deployment).log"), deployment)
        }
        XCTAssertNotNil(ReleaseLogReference(deployment: "Test-1_2", path: "logs/deploy-Test-1_2.log"))
    }

    func testRejectsSymlinksAtHomeLogsAndFileEvenWhenTargetStaysInside() throws {
        let home = try temporaryDirectory()
        let other = try temporaryDirectory()
        let target = other.appendingPathComponent("logs/deploy-test.log")
        try fixtureLog.write(to: target, atomically: true, encoding: .utf8)
        let reference = try reference()
        let manager = FileManager.default
        let homeLink = home.appendingPathComponent("home-link")
        try manager.createSymbolicLink(at: homeLink, withDestinationURL: other)
        XCTAssertThrowsError(try ReleaseLog.read(reference, home: homeLink.path))

        let logs = home.appendingPathComponent("logs")
        let file = logs.appendingPathComponent("deploy-test.log")
        try manager.createSymbolicLink(at: file, withDestinationURL: target)
        XCTAssertThrowsError(try ReleaseLog.read(reference, home: home.path))
        try manager.removeItem(at: file)
        let insideTarget = logs.appendingPathComponent("actual.log")
        try fixtureLog.write(to: insideTarget, atomically: true, encoding: .utf8)
        try manager.createSymbolicLink(at: file, withDestinationURL: insideTarget)
        XCTAssertThrowsError(try ReleaseLog.read(reference, home: home.path))

        try manager.removeItem(at: logs)
        try manager.createSymbolicLink(at: logs, withDestinationURL: other.appendingPathComponent("logs"))
        XCTAssertThrowsError(try ReleaseLog.read(reference, home: home.path))
        XCTAssertEqual(try ReleaseLog.read(reference, home: other.path).text, fixtureLog)
    }

    func testMissingOrNonRegularFileIsUnavailable() throws {
        let home = try temporaryDirectory()
        let file = home.appendingPathComponent("logs/deploy-test.log")
        let reference = try reference()
        XCTAssertThrowsError(try ReleaseLog.read(reference, home: home.path))
        XCTAssertThrowsError(try ReleaseLog.read(reference, home: nil))
        XCTAssertThrowsError(try ReleaseLog.read(reference, home: home.path + "/../" + home.lastPathComponent))
        try FileManager.default.createDirectory(at: file, withIntermediateDirectories: false)
        XCTAssertThrowsError(try ReleaseLog.read(reference, home: home.path))
        try FileManager.default.removeItem(at: file)
        XCTAssertEqual(mkfifo(file.path, 0o600), 0)
        XCTAssertThrowsError(try ReleaseLog.read(reference, home: home.path))
        try FileManager.default.removeItem(at: file)
        let outside = home.appendingPathComponent("not-a-log")
        try fixtureLog.write(to: outside, atomically: true, encoding: .utf8)
        try FileManager.default.linkItem(at: outside, to: file)
        XCTAssertThrowsError(try ReleaseLog.read(reference, home: home.path))
    }

    func testPreviewBoundsBytesAndToleratesNonUTF8() throws {
        let home = try temporaryDirectory()
        let file = home.appendingPathComponent("logs/deploy-test.log")
        let reference = try reference()
        let limit = ReleaseLog.byteLimit
        var bytes = Data(repeating: 65, count: limit)
        bytes[0] = 0xFF
        try bytes.write(to: file)
        let exact = try ReleaseLog.read(reference, home: home.path)
        XCTAssertFalse(exact.truncated)
        XCTAssertEqual(exact.text.count, limit)
        XCTAssertEqual(exact.text.first, "\u{FFFD}")
        bytes.append(contentsOf: "never shown".utf8)
        try bytes.write(to: file)
        let capped = try ReleaseLog.read(reference, home: home.path)
        XCTAssertTrue(capped.truncated)
        XCTAssertEqual(capped.text, exact.text)
    }

    func testCLIHomeOverrideAndDefault() {
        XCTAssertEqual(CLI(environment: ["HOME": "/Users/example", "PANDAEMON_HOME": "/custom home"]).durableHome, "/custom home")
        XCTAssertEqual(CLI(environment: ["HOME": "/Users/example", "PANDAEMON_CLI": "/other/panda"]).durableHome,
                       "/Users/example/Library/Application Support/Pandaemon")
        XCTAssertNil(CLI(environment: [:]).durableHome)
    }

    private func reference() throws -> ReleaseLogReference {
        try XCTUnwrap(ReleaseLogReference(deployment: "test", path: "logs/deploy-test.log"))
    }

    private func receipts(in raw: String) -> [ReleaseReceipt] {
        JSONSnapshot(raw).array("events").reversed().compactMap(ReleaseReceipt.init(event:))
    }

    private func temporaryDirectory() throws -> URL {
        // Foundation may preserve the /var alias even when resolving symlinks.
        let physicalPath = try XCTUnwrap(realpath(FileManager.default.temporaryDirectory.path, nil))
        defer { free(physicalPath) }
        let root = URL(fileURLWithPath: String(cString: physicalPath), isDirectory: true)
            .appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: root.appendingPathComponent("logs"), withIntermediateDirectories: true)
        addTeardownBlock { try FileManager.default.removeItem(at: root) }
        return root
    }
}
