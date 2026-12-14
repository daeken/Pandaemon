import Foundation
import SwiftUI
import XCTest
@testable import PandaemonMac

// This is the presentation consumed directly by CardDetail and CardTile, not a
// copy of their filtering logic. Fixtures go through the board JSON decoder.
final class CardWaitingPresentationTests: XCTestCase {
    private let terminal = "column is done"
    private let seconds = 1_797_152_542

    func testNormalDoneEligibilityIsNotAWarningOrTileNotice() throws {
        let card = try decode(column: "Done", reasons: [terminal])
        XCTAssertEqual(card.reasons, [terminal]) // The wire data is not changed.
        XCTAssertNil(card.waiting)
        for surface in surfaces {
            let presentation = CardWaitingPresentation(card: card, surface: surface)
            XCTAssertNil(presentation.warning)
            XCTAssertNil(presentation.notice)
        }

        let withWaiting = try decode(column: "Done", reasons: [terminal],
                                     waiting: ["reason": terminal, "retry_at": seconds])
        XCTAssertEqual(withWaiting.waitingReason, terminal)
        XCTAssertNil(withWaiting.retryEligibility)
        for surface in surfaces {
            let presentation = CardWaitingPresentation(card: withWaiting, surface: surface)
            XCTAssertNil(presentation.warning)
            XCTAssertNil(presentation.notice)
        }
    }

    func testMixedDoneDataRetainsOtherReasonsInOrderAndLiteralWaiting() throws {
        let card = try decode(column: "Done", reasons: [terminal, "dependency #7", terminal, "paused by parent"],
                              waiting: ["reason": "  manual review  ", "retry_at": seconds])
        let detail = CardWaitingPresentation(card: card, surface: .detail)
        let warning = try XCTUnwrap(detail.warning)
        XCTAssertEqual(warning.title, "Waiting on")
        XCTAssertEqual(warning.symbol, "exclamationmark.circle")
        XCTAssertEqual(warning.color, .orange)
        XCTAssertEqual(warning.reasons, ["dependency #7", "paused by parent"])
        assertNotice(detail, reason: "  manual review  ", symbol: "clock", retry: nil)
        let tile = CardWaitingPresentation(card: card, surface: .tile)
        XCTAssertNil(tile.warning) // Tiles do not render the reasons array.
        assertNotice(tile, reason: "  manual review  ", symbol: "clock", retry: nil)

        // The optional channel is filtered independently of a retained warning.
        let mixed = try decode(column: "Done", reasons: ["dependency #7", terminal],
                               waiting: ["reason": terminal])
        let mixedDetail = CardWaitingPresentation(card: mixed, surface: .detail)
        XCTAssertEqual(mixedDetail.warning?.reasons, ["dependency #7"])
        XCTAssertNil(mixedDetail.notice)
        XCTAssertNil(CardWaitingPresentation(card: mixed, surface: .tile).notice)

        // The filter is exact, not a trim, prefix, or case-insensitive match.
        let nearMatches = ["column is done ", "Column is done", "column is done: other"]
        let near = try decode(column: "Done", reasons: nearMatches, waiting: ["reason": nearMatches[0]])
        XCTAssertEqual(CardWaitingPresentation(card: near, surface: .detail).warning?.reasons, nearMatches)
        for surface in surfaces {
            assertNotice(CardWaitingPresentation(card: near, surface: surface), reason: nearMatches[0], symbol: "clock", retry: nil)
        }
    }

    func testUnfinishedWarningAndWaitingNoticesRemainVisible() throws {
        let card = try decode(column: "Backlog", reasons: ["dependency #7", "paused by parent"],
                              waiting: ["reason": "**literal** wait", "retry_at": seconds])
        let detail = CardWaitingPresentation(card: card, surface: .detail)
        let warning = try XCTUnwrap(detail.warning)
        XCTAssertEqual(warning.title, "Waiting on")
        XCTAssertEqual(warning.symbol, "exclamationmark.circle")
        XCTAssertEqual(warning.color, .orange)
        XCTAssertEqual(warning.reasons, ["dependency #7", "paused by parent"])
        assertNotice(detail, reason: "**literal** wait", symbol: "clock", retry: nil)
        let tile = CardWaitingPresentation(card: card, surface: .tile)
        XCTAssertNil(tile.warning)
        assertNotice(tile, reason: "**literal** wait", symbol: "clock", retry: nil)

        let blocked = try decode(column: "Blocked", reasons: ["manual intervention"],
                                 waiting: ["reason": "Check worktree", "retry_at": seconds])
        let blockedDetail = CardWaitingPresentation(card: blocked, surface: .detail)
        XCTAssertEqual(blockedDetail.warning?.reasons, ["manual intervention"])
        assertNotice(blockedDetail, reason: "Check worktree", symbol: "hand.raised", retry: nil)
        let blockedTile = CardWaitingPresentation(card: blocked, surface: .tile)
        XCTAssertNil(blockedTile.warning)
        assertNotice(blockedTile, reason: "Check worktree", symbol: "hand.raised", retry: nil)
    }

    func testExactTerminalStringIsNotFilteredOutsideDoneAndRefreshRecomputes() throws {
        let unfinished = try decode(column: "Ready", reasons: [terminal], waiting: ["reason": terminal])
        let detail = CardWaitingPresentation(card: unfinished, surface: .detail)
        XCTAssertEqual(detail.warning?.title, "Waiting on")
        XCTAssertEqual(detail.warning?.reasons, [terminal])
        for surface in surfaces {
            assertNotice(CardWaitingPresentation(card: unfinished, surface: surface), reason: terminal, symbol: "clock", retry: nil)
        }
        let done = try decode(column: "Done", reasons: [terminal], waiting: ["reason": terminal])
        XCTAssertNil(CardWaitingPresentation(card: done, surface: .detail).warning)
        XCTAssertNil(CardWaitingPresentation(card: done, surface: .tile).notice)
        let reopened = try decode(column: "Backlog", reasons: ["new dependency"], waiting: ["reason": "new wait"])
        XCTAssertEqual(CardWaitingPresentation(card: reopened, surface: .detail).warning?.reasons, ["new dependency"])
        assertNotice(CardWaitingPresentation(card: reopened, surface: .tile), reason: "new wait", symbol: "clock", retry: nil)
    }

    func testRetryEligibilityIsNotScheduledDispatch() throws {
        let expected = "Retry eligible from \(Date(timeIntervalSince1970: Double(seconds)).formatted(date: .abbreviated, time: .standard))"
        for column in ["Backlog", "Ready"] {
            let card = try decode(column: column, waiting: ["reason": "Delayed", "retry_at": seconds])
            for surface in surfaces {
                let presentation = CardWaitingPresentation(card: card, surface: surface)
                XCTAssertNil(presentation.warning)
                assertNotice(presentation, reason: "Delayed", symbol: "clock", retry: expected)
                XCTAssertFalse(try XCTUnwrap(presentation.notice?.retryText).lowercased().contains("dispatch"))
                XCTAssertFalse(try XCTUnwrap(presentation.notice?.retryText).lowercased().contains("scheduled"))
            }
        }

        // A retry timestamp can be shown without a waiting reason.
        for record: [String: Any] in [["retry_at": seconds], ["reason": NSNull(), "retry_at": seconds],
                                      ["reason": " \n\t", "retry_at": seconds]] {
            let noReason = try decode(waiting: record)
            for surface in surfaces {
                assertNotice(CardWaitingPresentation(card: noReason, surface: surface), reason: nil, symbol: nil, retry: expected)
            }
        }
    }

    func testPauseBlockedAndNonemptyReasonsSuppressOnlyRetry() throws {
        let fixtures: [(String, String, [String], String)] = [
            ("Backlog", "Paused", [], "clock"),
            ("Ready", "Paused", [], "clock"),
            ("Blocked", "Normal", [], "hand.raised"),
            ("Backlog", "Inherit", ["paused by parent"], "clock"),
            ("Ready", "Normal", ["dependency #7"], "clock")
        ]
        for (column, pause, reasons, symbol) in fixtures {
            let card = try decode(column: column, pause: pause, reasons: reasons,
                                  waiting: ["reason": "Check worktree", "retry_at": seconds])
            let detail = CardWaitingPresentation(card: card, surface: .detail)
            XCTAssertEqual(detail.warning?.reasons, reasons.isEmpty ? nil : reasons)
            let tile = CardWaitingPresentation(card: card, surface: .tile)
            XCTAssertNil(tile.warning)
            for presentation in [detail, tile] {
                assertNotice(presentation, reason: "Check worktree", symbol: symbol, retry: nil)
            }
        }
    }

    func testMissingNullAndBlankWaitingFields() throws {
        let noWaiting: [Card] = [try decode(), try decode(waiting: NSNull()),
                                 try decode(reasonsValue: NSNull())]
        for card in noWaiting {
            XCTAssertEqual(card.reasons, [])
            for surface in surfaces {
                let presentation = CardWaitingPresentation(card: card, surface: surface)
                XCTAssertNil(presentation.warning)
                XCTAssertNil(presentation.notice)
            }
        }
        let noReason: [[String: Any]] = [[:], ["reason": NSNull()], ["reason": ""],
                                          ["reason": " \n\t ", "retry_at": NSNull()]]
        for record in noReason {
            let card = try decode(waiting: record)
            for surface in surfaces {
                XCTAssertNil(CardWaitingPresentation(card: card, surface: surface).notice)
            }
        }
        for record: [String: Any] in [["reason": "literal wait"],
                                       ["reason": "literal wait", "retry_at": NSNull()]] {
            let card = try decode(waiting: record)
            for surface in surfaces {
                assertNotice(CardWaitingPresentation(card: card, surface: surface), reason: "literal wait", symbol: "clock", retry: nil)
            }
        }
    }

    private var surfaces: [CardWaitingPresentation.Surface] { [.detail, .tile] }

    private func assertNotice(_ presentation: CardWaitingPresentation, reason: String?, symbol: String?, retry: String?,
                              file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertNotNil(presentation.notice, file: file, line: line)
        XCTAssertEqual(presentation.notice?.reason, reason, file: file, line: line)
        XCTAssertEqual(presentation.notice?.reasonSymbol, symbol, file: file, line: line)
        XCTAssertEqual(presentation.notice?.retryText, retry, file: file, line: line)
    }

    // nil omits a key, NSNull supplies JSON null. Decode a board just as the client does.
    private func decode(column: String = "Backlog", pause: String = "Inherit", reasons: [String]? = nil,
                        reasonsValue: Any? = nil, waiting: Any? = nil) throws -> Card {
        var card: [String: Any] = ["id": 86, "parent_id": 1, "title": "Example work", "column": column,
                                   "pause": pause, "revision": 1, "kind": "task", "blocked_descendants": 0]
        if let reasonsValue { card["reasons"] = reasonsValue }
        else if let reasons { card["reasons"] = reasons }
        if let waiting { card["waiting"] = waiting }
        let data = try JSONSerialization.data(withJSONObject: ["cards": [card], "truncated": 0])
        return try XCTUnwrap(JSONDecoder().decode(Board.self, from: data).cards.first)
    }
}
