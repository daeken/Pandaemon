import Foundation
import XCTest
@testable import PandaemonMac

final class ReviewedRequestTests: XCTestCase {
    private let base = String(repeating: "0123456789abcdef", count: 2) + "01234567"

    private func card(title: String = "Saved request", description: String = "Saved description", checks: [String] = [],
                      parent: Int? = 1, kind: String = "implementation", key: String = "card-85",
                      feature: Bool = false, complete: Bool = true) throws -> Card {
        var input: [String: Any] = ["id": 85, "revision": 7, "title": title, "kind": kind, "key": key,
                                    "description": "Runtime job instructions that are not user content"]
        input["parent_id"] = parent
        if feature { input["feature"] = ["id": "existing"] }
        if complete { input["ordinary_content"] = ["description": description, "acceptance_checks": checks] }
        return try JSONDecoder().decode(Card.self, from: JSONSerialization.data(withJSONObject: input))
    }

    private func guide(_ card: Card, executable: String = "/tool/panda", home: String = "/private/board home",
                       installed: Bool = true, tree: BoardTree? = nil) -> ReviewedRequestCommands {
        let primary = try! JSONDecoder().decode(Card.self, from: Data(#"{"id":1,"title":"Pandaemon","parent_id":null}"#.utf8))
        return ReviewedRequestCommands(request: ReviewedRequest(card: card, tree: tree ?? BoardTree(cards: [primary, card])),
            cli: CLI(environment: ["PANDAEMON_CLI": executable, "PANDA_SOCKET": home, "PANDAEMON_HOME": "/wrong-home"]),
            isExecutable: { _ in installed })
    }

    func testGuideTargetsOrdinaryCardsNotWorkflowJobsOrRoot() throws {
        XCTAssertTrue(guide(try card()).request.supportsBuiltInWorkflow)
        XCTAssertTrue(guide(try card(kind: "card", key: "", complete: false)).request.supportsBuiltInWorkflow)
        XCTAssertFalse(guide(try card(parent: nil)).request.supportsBuiltInWorkflow)
        XCTAssertFalse(guide(try card(kind: "project", key: "feature", feature: true)).request.supportsBuiltInWorkflow)
        XCTAssertFalse(guide(try card(key: "implement", feature: true)).request.supportsBuiltInWorkflow)
        XCTAssertFalse(guide(try card(kind: "planning", key: "plan")).request.supportsBuiltInWorkflow)
    }

    func testGuideDoesNotCopyCommandsForSecondaryOrUnprovenRoots() throws {
        let primary = try JSONDecoder().decode(Card.self, from: Data(#"{"id":1,"title":"Renamed primary","parent_id":null}"#.utf8))
        let secondary = try JSONDecoder().decode(Card.self, from: Data(#"{"id":12,"title":"Pandaemon","parent_id":null}"#.utf8))
        let nested = try JSONDecoder().decode(Card.self, from: Data(#"{"id":13,"title":"Nested","parent_id":12}"#.utf8))
        for parent in [12, 13, 14] {
            let source = try card(parent: parent)
            var commands = guide(source, tree: BoardTree(cards: [primary, secondary, nested, source]))
            XCTAssertEqual(commands.request.rootID, parent == 14 ? nil : 12)
            XCTAssertFalse(commands.request.supportsBuiltInWorkflow)
            commands.repo = "/checkout"
            commands.base = base
            commands.prerequisitesConfirmed = true
            commands.actor = "Example Author"
            commands.featureCard = "90"
            commands.promote = true
            XCTAssertNil(commands.preflight(.show))
            XCTAssertNil(commands.localBaseLookup)
            XCTAssertNil(commands.featureCommand)
            XCTAssertNil(commands.developCommand)
        }
    }

    func testMissingPrerequisitesAndIndependentDevelopmentStep() throws {
        let source = try card()
        var commands = guide(source)
        XCTAssertEqual(commands.home, "/private/board home")
        XCTAssertNotNil(commands.preflight(.featureHelp))
        XCTAssertNil(commands.featureCommand)
        XCTAssertNil(commands.developCommand)
        commands.repo = "../Pandaemon"
        commands.base = base.uppercased()
        commands.prerequisitesConfirmed = true
        XCTAssertEqual(commands.targetIssues.count, 2)
        XCTAssertNil(commands.featureCommand)
        commands.repo = "/checkout"
        commands.base = base
        XCTAssertTrue(commands.targetIssues.isEmpty)
        XCTAssertNil(commands.featureCommand)
        commands.prerequisitesConfirmed = true
        XCTAssertNil(commands.featureCommand, "No implicit actor")
        commands.actor = "Example Author"
        XCTAssertNotNil(commands.featureCommand)
        commands.actor = ""
        for invalid in ["", "1", "85", "-90", "09", "９０", "90 --promote", "9223372036854775808"] {
            commands.featureCard = invalid
            XCTAssertNil(commands.developCommand, invalid)
        }
        commands.featureCard = "90"
        XCTAssertNotNil(commands.developCommand)
        commands.base = String(repeating: "a", count: 40)
        XCTAssertNil(commands.developCommand, "A changed target requires new confirmation")

        for unavailable in [guide(source, installed: false), guide(source, executable: "panda"), guide(source, home: "") ] {
            XCTAssertFalse(unavailable.setupIssues.isEmpty)
            XCTAssertNil(unavailable.preflight(.show))
        }
    }

    func testFeatureRequiresAnExplicitValidActorAndReflectsEdits() throws {
        var commands = guide(try card())
        commands.repo = "/checkout"
        commands.base = base
        commands.prerequisitesConfirmed = true
        for invalid in ["", " \t\r\n", "\u{0085}\u{3000}", "Example\0Author", String(repeating: "é", count: 65)] {
            commands.actor = invalid
            XCTAssertFalse(commands.validActor)
            XCTAssertNil(commands.featureCommand)
        }
        commands.actor = String(repeating: "é", count: 64)
        XCTAssertTrue(commands.validActor)
        XCTAssertNotNil(commands.featureCommand)
        commands.actor = "first-handle"
        XCTAssertTrue(try XCTUnwrap(commands.featureCommand).hasSuffix("--actor=first-handle"))
        commands.actor = "second-handle"
        XCTAssertTrue(try XCTUnwrap(commands.featureCommand).hasSuffix("--actor=second-handle"))
        commands.actor = ""
        XCTAssertNil(commands.featureCommand)
    }

    func testDiscardingGuideStateDoesNotCarryConsentOrChangeSavedBrief() throws {
        let source = try card()
        var closing = guide(source)
        closing.repo = "/checkout"
        closing.base = base
        closing.featureCard = "90"
        closing.prerequisitesConfirmed = true
        closing.promote = true
        closing.actor = "Example Author"
        XCTAssertNotNil(closing.featureCommand)
        XCTAssertNotNil(closing.developCommand)
        // The sheet owns this transient value. Dismissing it drops the inputs;
        // reopening has the same saved request, but no actor, consent, ID or promotion.
        let reopened = guide(source)
        XCTAssertEqual(reopened.request.card, closing.request.card)
        XCTAssertEqual(reopened.request.featureKey, "mac-request-85-r7")
        XCTAssertTrue(reopened.featureCard.isEmpty)
        XCTAssertTrue(reopened.actor.isEmpty)
        XCTAssertFalse(reopened.prerequisitesConfirmed)
        XCTAssertFalse(reopened.promote)
        XCTAssertNil(reopened.featureCommand)
        XCTAssertNil(reopened.developCommand)
    }

    func testCopiesNoBriefThatTheServerWouldReject() throws {
        let invalid = try [card(complete: false), card(title: "\u{3000}"), card(description: String(repeating: "🐼", count: 1024)),
                           card(checks: ["kept", "  "]), card(checks: ["duplicate", " duplicate "]),
                           card(checks: (1...17).map(String.init)), card(checks: [String(repeating: "é", count: 513)]),
                           card(description: "NUL\0here")]
        for source in invalid {
            var commands = guide(source)
            commands.repo = "/checkout"
            commands.base = base
            commands.prerequisitesConfirmed = true
            commands.actor = "Example Author"
            XCTAssertFalse(commands.request.briefIssues.isEmpty)
            XCTAssertNil(commands.featureCommand)
        }
        let exact = try card(checks: ["é", "e\u{301}", String(repeating: "é", count: 512)])
        XCTAssertTrue(guide(exact).request.briefIssues.isEmpty)
        let titleOnly = try card(description: "")
        XCTAssertEqual(guide(titleOnly).request.goal, titleOnly.title)
        XCTAssertNil(ReviewedRequestCommands.literalCommand(["bad\0arg"]))
    }

    private func scratch() throws -> URL {
        let path = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: path, withIntermediateDirectories: false,
                                                attributes: [.posixPermissions: 0o700])
        return path
    }

    private func shell(_ executable: String, run line: String, in home: URL) throws -> (Int32, Data) {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: executable)
        process.currentDirectoryURL = home
        process.environment = ["HOME": home.path, "PANDA_SOCKET": home.appendingPathComponent("wrong").path,
                               "PATH": "/usr/bin:/bin", "LC_ALL": "C"]
        process.arguments = [executable == "/bin/zsh" ? "-f" : "--noprofile", "-c", line]
        let output = Pipe()
        process.standardOutput = output
        process.standardError = output
        try process.run()
        let data = output.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        return (process.terminationStatus, data)
    }

    func testZshAndBashReceiveExactLiteralArgumentsWithoutExecutingCardText() throws {
        let home = try scratch()
        defer { try? FileManager.default.removeItem(at: home) }
        let stub = home.appendingPathComponent("fake CLI '🐼' !")
        try Data("#!/bin/sh\nprintf '%s\\0' \"$@\"\n".utf8).write(to: stub)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: stub.path)

        let title = "--release ' \" \\ $(touch LEAK) `touch LEAK` ; touch LEAK; # \nlast"
        let actor = "--promote Zoë O’Neil '$(touch LEAK)' `touch LEAK` !"
        let description = "  🐼\n!\t\r\u{1b}[201~\u{202e}  \n"
        let checks = ["--help", "'$(touch LEAK)'\n\" !history & *", "e\u{301}", " é "]
        // Trimmed Rust keys distinguish the decomposed and precomposed strings.
        let source = try card(title: title, description: description, checks: checks)
        let boardHome = home.appendingPathComponent("board with ' and !").path
        var commands = guide(source, executable: stub.path, home: boardHome)
        commands.repo = "/some path/$(touch LEAK)/🧪"
        commands.base = base
        commands.prerequisitesConfirmed = true
        commands.featureCard = "90"
        commands.actor = actor
        let feature = try XCTUnwrap(commands.featureCommand)
        let develop = try XCTUnwrap(commands.developCommand)
        commands.promote = true
        let promoted = try XCTUnwrap(commands.developCommand)
        let prefix = ["--home=\(boardHome)"]
        let featureArgs = prefix + ["feature", "--id=mac-request-85-r7", "--title=\(title)\n\nRequest description:\n\(description)", "--actor=\(actor)"]
            + checks.map { "--acceptance-check=\($0)" }
        let developArgs = prefix + ["develop", "--feature-card=90", "--repo=\(commands.repo)", "--base=\(base)"]
        for executable in ["/bin/zsh", "/bin/bash"] {
            for (line, arguments) in [(feature, featureArgs), (develop, developArgs), (promoted, developArgs + ["--promote"])] {
                XCTAssertTrue(line.utf8.allSatisfy { (32...126).contains($0) }, "Copy is a printable single line")
                let (status, data) = try shell(executable, run: line, in: home)
                XCTAssertEqual(status, 0, String(decoding: data, as: UTF8.self))
                XCTAssertEqual(data, Data((arguments.joined(separator: "\0") + "\0").utf8))
            }
        }
        XCTAssertFalse(FileManager.default.fileExists(atPath: home.appendingPathComponent("LEAK").path))
    }

    func testGeneratedCommandsReachRealCLIValidationWithoutABoard() throws {
        guard let panda = ProcessInfo.processInfo.environment["PANDAEMON_GUIDE_TEST_CLI"],
              panda.hasPrefix("/"), FileManager.default.isExecutableFile(atPath: panda) else {
            throw XCTSkip("Set PANDAEMON_GUIDE_TEST_CLI to the absolute path of a trusted locally built panda")
        }
        let home = try scratch()
        defer { try? FileManager.default.removeItem(at: home) }
        let boardHome = home.appendingPathComponent("no supervisor").path
        var commands = guide(try card(title: "--release", description: "' quotes\n🐼", checks: ["--help", "--promote", "a\nb"]),
                             executable: panda, home: boardHome)
        commands.repo = home.appendingPathComponent("nonexistent checkout").path
        commands.base = base
        commands.featureCard = "90"
        commands.prerequisitesConfirmed = true
        commands.actor = "--help Zoë 'Author'"
        for (line, expected) in [(commands.featureCommand, "supervisor is offline"),
                                 (commands.developCommand, "resolve develop repository")] {
            let (status, result) = try shell("/bin/zsh", run: XCTUnwrap(line), in: home)
            let output = String(decoding: result, as: UTF8.self)
            XCTAssertEqual(status, 1, output)
            XCTAssertTrue(output.contains(expected), output)
        }
        XCTAssertFalse(FileManager.default.fileExists(atPath: home.appendingPathComponent("wrong").path))
    }
}
