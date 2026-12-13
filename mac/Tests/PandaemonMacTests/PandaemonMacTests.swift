import XCTest
@testable import PandaemonMac

final class PandaemonMacTests: XCTestCase {
    let sample = """
    {"cards":[{"id":1,"parent_id":null,"title":"Pandaemon","column":"Backlog","pause":"Normal","revision":1,"blocked_descendants":2,"reasons":[],"kind":"project","description":"Root"},{"id":2,"parent_id":1,"title":"Work","column":"Ideas","pause":"Inherit","revision":3,"blocked_descendants":0,"reasons":["waiting"],"kind":"task","description":""}]}
    """

    func testBoardDecodingAndNavigation() throws {
        let board = try JSONDecoder().decode(Board.self, from: Data(sample.utf8))
        let tree = BoardTree(cards: board.cards)
        XCTAssertEqual(tree.children(of: 1).map(\.id), [2])
        XCTAssertEqual(tree.breadcrumb(2).map(\.title), ["Pandaemon", "Work"])
        XCTAssertEqual(tree.card(1)?.blockedDescendants, 2)
        XCTAssertEqual(tree.card(2)?.reasons, ["waiting"])
    }

    func testRecordedCitationPreservesExactSourceAddressAndResult() throws {
        let raw = #"{"card_id":543,"product_id":1234,"revision":2,"name":"verification-result","result":{"summary":"Fixture passed","commit":"bbbb","verdict":"passed","evidence":{"command":"cargo test"}}}"#
        let citation = try XCTUnwrap(EvidenceCitation(JSONSnapshot(raw).object))
        XCTAssertEqual(citation.cardID, 543)
        XCTAssertEqual(citation.id, 1234)
        XCTAssertEqual(citation.revision, 2)
        XCTAssertEqual(citation.address, "Card #543 · product 1234 · revision 2")
        XCTAssertEqual(citation.result["commit"] as? String, "bbbb")
        XCTAssertEqual(JSONSnapshot.fields(citation.result["evidence"])["command"] as? String, "cargo test")
        XCTAssertNil(EvidenceCitation(["card_id": 543, "product_id": 1234]))
    }

    func testCLIUsesArgumentsWithoutShellAndForwardsHome() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let script = root.appendingPathComponent("panda")
        try "#!/bin/sh\nprintf '%s\\n' \"$PANDAEMON_HOME\" \"$@\"\n".write(to: script, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: script.path)
        let cli = CLI(environment: ["PANDAEMON_CLI": script.path, "PANDAEMON_HOME": "/tmp/My Home"])
        let output = String(decoding: try cli.run(["ask", "7", "--message", "hello; echo unsafe"]), as: UTF8.self)
        XCTAssertEqual(output, "/tmp/My Home\nask\n7\n--message\nhello; echo unsafe\n")
    }

    func testOlderBoardDefaultsOptionalPresentationFields() throws {
        let old = #"{"cards":[{"id":1,"parent_id":null,"title":"Old project"}]}"#
        let card = try JSONDecoder().decode(Board.self, from: Data(old.utf8)).cards[0]
        XCTAssertEqual(card.kind, "card")
        XCTAssertEqual(card.blockedDescendants, 0)
        XCTAssertEqual(card.pause, "Normal")
        XCTAssertNil(card.completedChildren)
        XCTAssertNil(card.totalChildren)
        XCTAssertEqual(card.childProgressText, "Child progress unavailable")
    }

    func testServerCountsRemainAuthoritativeWhenBoardIsTruncated() throws {
        let fixture = #"{"truncated":7,"cards":[{"id":1,"parent_id":null,"title":"Project","blocked_descendants":2,"completed_children":2,"total_children":3},{"id":2,"parent_id":1,"title":"Visible","column":"Done","completed_children":0,"total_children":0}]}"#
        let board = try JSONDecoder().decode(Board.self, from: Data(fixture.utf8))
        XCTAssertEqual(board.truncated, 7)
        XCTAssertEqual(BoardTree(cards: board.cards).children(of: 1).count, 1)
        XCTAssertEqual(board.cards[0].childProgressText, "2 of 3 children complete")
        XCTAssertEqual(board.cards[0].blockedDescendants, 2)
        XCTAssertEqual(board.cards[1].childProgressText, "0 of 0 children complete")
    }

    func testPartialAndInvalidCounts() throws {
        let partial = #"{"cards":[{"id":1,"title":"Old","completed_children":0}]}"#
        let board = try JSONDecoder().decode(Board.self, from: Data(partial.utf8))
        XCTAssertEqual(board.truncated, 0)
        XCTAssertEqual(board.cards[0].childProgressText, "Child progress unavailable")
        for counts in [#""completed_children":-1,"total_children":2"#, #""completed_children":3,"total_children":2"#, #""completed_children":"2","total_children":2"#] {
            let json = "{\"cards\":[{\"id\":1,\"title\":\"Bad\",\(counts)}]}"
            XCTAssertThrowsError(try JSONDecoder().decode(Board.self, from: Data(json.utf8)))
        }
    }

    func testProgressUsesServerPairIndependentlyOfPauseAndColumn() throws {
        let fixture = #"{"cards":[{"id":1,"title":"Empty","completed_children":0,"total_children":0},{"id":2,"title":"Waiting","completed_children":0,"total_children":1},{"id":3,"title":"Paused","pause":"Paused","column":"Done","completed_children":1,"total_children":1}]}"#
        let cards = try JSONDecoder().decode(Board.self, from: Data(fixture.utf8)).cards
        XCTAssertEqual(cards.map(\.childProgressText), ["0 of 0 children complete", "0 of 1 children complete", "1 of 1 children complete"])
    }

    func testOldClientIgnoresNewFields() throws {
        struct OldCard: Decodable { let id: Int; let title: String }
        struct OldBoard: Decodable { let cards: [OldCard] }
        let fixture = #"{"cards":[{"id":1,"title":"Project","completed_children":2,"total_children":3}]}"#
        let board = try JSONDecoder().decode(OldBoard.self, from: Data(fixture.utf8))
        XCTAssertEqual(board.cards[0].id, 1)
        XCTAssertEqual(board.cards[0].title, "Project")
    }

    func testHistorySnapshotToleratesUnknownAndMissingFields() {
        let snapshot = JSONSnapshot(#"{"events":[{"actor":"Sera","payload":{"question":"Why?"}}],"extra":true}"#)
        XCTAssertEqual(snapshot.array("events").count, 1)
        XCTAssertTrue(snapshot.array("products").isEmpty)
        XCTAssertEqual(JSONSnapshot.string(snapshot.array("events")[0]["actor"]), "Sera")
    }

    func testRejectsRelativeExecutable() {
        let cli = CLI(environment: ["PANDAEMON_CLI": "relative/panda"])
        XCTAssertThrowsError(try cli.run(["board"]))
    }
}

extension PandaemonMacTests {
    private func decodeWaiting(column: String = "Backlog", pause: String = "Inherit",
                               reasons: [String] = [], waiting: Any? = nil) throws -> Card {
        var object: [String: Any] = ["id": 1, "title": "Check", "column": column, "pause": pause,
                                      "reasons": reasons, "completed_children": 2, "total_children": 3]
        object["waiting"] = waiting
        return try JSONDecoder().decode(Card.self, from: JSONSerialization.data(withJSONObject: object))
    }

    func testWaitingIsOptionalAndReasonSurvivesMissingRetryTime() throws {
        XCTAssertNil(try decodeWaiting().waiting)
        XCTAssertNil(try decodeWaiting(waiting: NSNull()).waitingReason)
        let reason = "**literal** retry reason"
        for record: [String: Any] in [["reason": reason], ["reason": reason, "retry_at": NSNull()]] {
            let card = try decodeWaiting(waiting: record)
            XCTAssertEqual(card.waitingReason, reason)
            XCTAssertNil(card.retryEligibility)
            XCTAssertEqual(card.childProgressText, "2 of 3 children complete")
        }
    }

    func testUnixTimeIsEligibilityOnly() throws {
        for column in ["Ready", "Backlog"] {
            for seconds in [1_797_152_542, 4_102_444_800, 1] {
                let card = try decodeWaiting(column: column, waiting: ["reason": "Delayed", "retry_at": seconds])
                XCTAssertEqual(card.retryEligibility, Date(timeIntervalSince1970: Double(seconds)))
            }
        }
    }

    func testManualWorkOwnPauseAndInheritedPauseKeepReasonOnly() throws {
        let record: [String: Any] = ["reason": "Check worktree", "retry_at": 1_797_152_542]
        for card in [try decodeWaiting(column: "Blocked", waiting: record),
                     try decodeWaiting(pause: "Paused", waiting: record),
                     try decodeWaiting(pause: "Inherit", reasons: ["paused by card 1"], waiting: record),
                     try decodeWaiting(reasons: ["missing input"], waiting: record)] {
            XCTAssertNil(card.retryEligibility)
            XCTAssertEqual(card.waitingReason, "Check worktree")
        }
    }
}
