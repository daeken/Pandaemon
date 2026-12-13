import Foundation
import XCTest
@testable import PandaemonMac

final class FeatureProgressTests: XCTestCase {
    func testSixDoneChildrenShowRecordedPassWithoutChangingBacklog() throws {
        let children = otherChildren + [verification("passed"), child(83, "Ideas")]
        let (parent, progress) = try snapshot(children: children, done: 6, total: 6)
        XCTAssertEqual(parent.column, "Backlog")
        XCTAssertEqual(parent.childProgressText, "6 of 6 children complete")
        XCTAssertEqual(progress, "Development verification passed")
    }

    func testReleaseFeatureShowsVerificationSeparatelyFromUnfinishedRelease() throws {
        let children = otherChildren + [verification("passed"), child(83, "Backlog")]
        let (parent, progress) = try snapshot(children: children, done: 6, total: 7, release: true)
        XCTAssertEqual(parent.column, "Backlog")
        XCTAssertEqual(parent.childProgressText, "6 of 7 children complete")
        XCTAssertEqual(progress, "Development verification passed. See the release card for supervised release status.")
    }

    func testDoneVerificationCanBeAdverse() throws {
        let (_, progress) = try snapshot(children: otherChildren + [verification("failed")], done: 6, total: 6)
        XCTAssertEqual(progress, "Development verification failed")
    }

    func testTruncationFallsBackToAuthoritativeCountsUnlessFeatureIsFullyVisible() throws {
        let children = otherChildren + [verification("passed")]
        let (_, complete) = try snapshot(children: children, done: 6, total: 6, truncated: 5)
        XCTAssertEqual(complete, "Development verification passed")
        let (_, partial) = try snapshot(children: Array(children.dropFirst()), done: 6, total: 6, truncated: 5)
        XCTAssertEqual(partial, "All committed children are Done; check their outcomes")
        let (_, pending) = try snapshot(children: children, done: 6, total: 7, release: true, truncated: 5)
        XCTAssertNil(pending)
    }

    func testOldServerAndUnrecognizedOutcomesDoNotImplySuccess() throws {
        for outcome in [nil, "unknown", "promoted"] {
            let (_, progress) = try snapshot(children: otherChildren + [verification(outcome)], done: 6, total: 6)
            XCTAssertEqual(progress, "All committed children are Done; check their outcomes")
        }
        let (_, noCounts) = try snapshot(children: otherChildren + [verification("passed")], done: nil, total: nil)
        XCTAssertNil(noCounts)
        let (_, empty) = try snapshot(children: [], done: 0, total: 0)
        XCTAssertNil(empty)
    }

    func testForeignOrAmbiguousVerificationDoesNotEstablishOutcome() throws {
        let (_, foreign) = try snapshot(children: otherChildren + [verification("passed", feature: "other")], done: 6, total: 6)
        XCTAssertEqual(foreign, "All committed children are Done; check their outcomes")
        let (_, duplicate) = try snapshot(children: otherChildren + [verification("passed"), verification("failed", id: 84)], done: 7, total: 7)
        XCTAssertEqual(duplicate, "All committed children are Done; check their outcomes")
    }

    private var otherChildren: [[String: Any]] { (77...81).map { child($0, "Done") } }

    private func child(_ id: Int, _ column: String) -> [String: Any] {
        ["id": id, "parent_id": 76, "title": "Child", "column": column]
    }

    private func verification(_ outcome: String?, feature: String = "fixture", id: Int = 82) -> [String: Any] {
        var row = child(id, "Done")
        row["kind"] = "verification"
        row["key"] = "verify"
        row["feature"] = ["id": feature]
        row["verification_outcome"] = outcome
        return row
    }

    private func snapshot(children: [[String: Any]], done: Int?, total: Int?, release: Bool? = nil,
                          truncated: Int = 0) throws -> (Card, String?) {
        var brief: [String: Any] = ["id": "fixture"]
        brief["release"] = release
        var parent: [String: Any] = ["id": 76, "title": "Feature", "column": "Backlog", "kind": "project",
                                     "key": "feature", "feature": brief]
        parent["completed_children"] = done
        parent["total_children"] = total
        let cards = [parent] + children.map { row in
            var row = row
            if var childBrief = row["feature"] as? [String: Any] {
                childBrief["release"] = release
                row["feature"] = childBrief
            }
            return row
        }
        let data = try JSONSerialization.data(withJSONObject: ["cards": cards, "truncated": truncated])
        let board = try JSONDecoder().decode(Board.self, from: data)
        let card = try XCTUnwrap(board.cards.first)
        return (card, BoardTree(cards: board.cards).featureProgress(card))
    }
}
