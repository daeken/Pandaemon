import Foundation
import XCTest
@testable import PandaemonMac

final class BoardTotalDecodingTests: XCTestCase {
    private let twoCards = #"[{"id":1,"title":"Root"},{"id":2,"parent_id":1,"title":"Child"}]"#

    private func decode(_ json: String) throws -> Board {
        try JSONDecoder().decode(Board.self, from: Data(json.utf8))
    }

    func testValidTotalsAndExplicitTruncation() throws {
        XCTAssertEqual(try decode(#"{"cards":[],"total_cards":0}"#).totalCards, 0)
        XCTAssertEqual(try decode(#"{"cards":[{"id":1,"title":"Only"}],"truncated":0,"total_cards":1}"#).totalCards, 1)
        let board = try decode("{\"cards\":\(twoCards),\"truncated\":7,\"total_cards\":9}")
        XCTAssertEqual(board.totalCards, 9)
        XCTAssertEqual(board.truncated, 7)
        XCTAssertEqual(board.cards.map(\.id), [1, 2])
        // Missing and null truncation are not an assertion that there are no omitted cards.
        for suffix in ["", #", "truncated":null"#] {
            let unknownTruncation = try decode("{\"cards\":\(twoCards),\"total_cards\":9\(suffix)}")
            XCTAssertEqual(unknownTruncation.truncated, 0)
            XCTAssertEqual(unknownTruncation.totalCards, 9)
        }
        XCTAssertEqual(try decode(#"{"cards":[],"total_cards":1.0}"#).totalCards, 1)
    }

    func testMissingAndNullTotalsLeaveCardsUsable() throws {
        for suffix in ["", #", "total_cards":null"#] {
            let board = try decode("{\"cards\":\(twoCards),\"truncated\":7\(suffix)}")
            XCTAssertNil(board.totalCards)
            XCTAssertEqual(board.cards.map(\.id), [1, 2])
            XCTAssertEqual(board.truncated, 7)
        }
    }

    func testRejectsMalformedAndInconsistentTotals() {
        for value in [#""2""#, "true", "false", "{}", "[]", "1.5", "-1", "18446744073709551616"] {
            XCTAssertThrowsError(try decode("{\"cards\":[],\"total_cards\":\(value)}"), "accepted \(value)")
        }
        for total in [1, 8, 10] {
            XCTAssertThrowsError(try decode("{\"cards\":\(twoCards),\"truncated\":7,\"total_cards\":\(total)}"), "accepted \(total)")
        }
        XCTAssertThrowsError(try decode("{\"cards\":\(twoCards),\"total_cards\":1}"))
    }

    func testIntBoundaryDoesNotOverflowValidation() throws {
        let max = Int.max
        let board = try decode("{\"cards\":\(twoCards),\"truncated\":\(max - 2),\"total_cards\":\(max)}")
        XCTAssertEqual(board.totalCards, max)
        XCTAssertThrowsError(try decode("{\"cards\":\(twoCards),\"truncated\":\(max),\"total_cards\":\(max)}"))
        XCTAssertThrowsError(try decode("{\"cards\":[],\"total_cards\":\(max)0}"))
    }
}
