import Foundation
import XCTest
@testable import PandaemonMac

final class BoardReturnedCardsDecodingTests: XCTestCase {
    private let twoCards = #"[{"id":1,"title":"Root"},{"id":2,"parent_id":1,"title":"Child"}]"#

    private func decode(_ json: String) throws -> Board {
        try JSONDecoder().decode(Board.self, from: Data(json.utf8))
    }

    private func assertTwoCards(_ board: Board, file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertEqual(board.cards.map(\.id), [1, 2], file: file, line: line)
        XCTAssertEqual(board.cards.map(\.title), ["Root", "Child"], file: file, line: line)
        XCTAssertEqual(board.cards.map(\.parentID), [nil, 1], file: file, line: line)
    }

    func testMatchingReturnedCountsPreserveCards() throws {
        let empty = try decode(#"{"cards":[],"returned_cards":0}"#)
        XCTAssertTrue(empty.cards.isEmpty)
        XCTAssertEqual(empty.truncated, 0)
        XCTAssertNil(empty.totalCards)

        // Integer-valued JSON numbers use JSONDecoder's existing Int semantics.
        for count in ["2", "2.0"] {
            let board = try decode("{\"cards\":\(twoCards),\"returned_cards\":\(count)}")
            assertTwoCards(board)
            XCTAssertEqual(board.truncated, 0)
            XCTAssertNil(board.totalCards)
        }
    }

    func testMissingAndNullReturnedCountRemainCompatible() throws {
        let missing = try decode("{\"cards\":\(twoCards)}")
        assertTwoCards(missing)
        XCTAssertEqual(missing.truncated, 0)
        XCTAssertNil(missing.totalCards)

        let null = try decode("{\"cards\":\(twoCards),\"returned_cards\":null,\"total_cards\":9,\"truncated\":7}")
        assertTwoCards(null)
        XCTAssertEqual(null.totalCards, 9)
        XCTAssertEqual(null.truncated, 7)
    }

    func testRejectsMismatchedNegativeAndMalformedReturnedCounts() {
        // Each payload is otherwise valid, so failure identifies the returned count.
        for value in ["1", "3", "-1", #""2""#, "true", "false", "[]", "{}", "1.5", "18446744073709551616"] {
            XCTAssertThrowsError(try decode("{\"cards\":\(twoCards),\"returned_cards\":\(value)}"), "accepted returned_cards: \(value)")
        }
    }

    func testMatchingReturnedCountWithConsistentMetadata() throws {
        let empty = try decode(#"{"cards":[],"returned_cards":0,"total_cards":0,"truncated":0}"#)
        XCTAssertTrue(empty.cards.isEmpty)
        XCTAssertEqual(empty.totalCards, 0)
        XCTAssertEqual(empty.truncated, 0)

        let complete = try decode("{\"cards\":\(twoCards),\"returned_cards\":2,\"total_cards\":2,\"truncated\":0}")
        assertTwoCards(complete)
        XCTAssertEqual(complete.totalCards, 2)
        XCTAssertEqual(complete.truncated, 0)

        let partial = try decode("{\"cards\":\(twoCards),\"returned_cards\":2,\"total_cards\":9,\"truncated\":7}")
        assertTwoCards(partial)
        XCTAssertEqual(partial.totalCards, 9)
        XCTAssertEqual(partial.truncated, 7)
    }

    func testMetadataDefaultsRemainCompatibleWithReturnedCount() throws {
        for total in ["", #", "total_cards":null"#] {
            let board = try decode("{\"cards\":\(twoCards),\"returned_cards\":2,\"truncated\":7\(total)}")
            assertTwoCards(board)
            XCTAssertNil(board.totalCards)
            XCTAssertEqual(board.truncated, 7)
        }
        for truncated in ["", #", "truncated":null"#] {
            let board = try decode("{\"cards\":\(twoCards),\"returned_cards\":2,\"total_cards\":9\(truncated)}")
            assertTwoCards(board)
            XCTAssertEqual(board.totalCards, 9)
            XCTAssertEqual(board.truncated, 0)
        }
    }

    func testMatchingReturnedCountDoesNotRelaxMetadataValidation() {
        // Invalid total and truncation values are isolated from each other.
        for value in ["-1", #""2""#, "true", "false", "[]", "{}", "1.5", "18446744073709551616"] {
            XCTAssertThrowsError(try decode("{\"cards\":[],\"returned_cards\":0,\"total_cards\":\(value)}"), "accepted total_cards: \(value)")
            XCTAssertThrowsError(try decode("{\"cards\":[],\"returned_cards\":0,\"truncated\":\(value)}"), "accepted truncated: \(value)")
        }
        // Below the returned count, and inconsistent with explicit truncation in both directions.
        for total in [1, 8, 10] {
            XCTAssertThrowsError(try decode("{\"cards\":\(twoCards),\"returned_cards\":2,\"total_cards\":\(total),\"truncated\":7}"), "accepted total_cards: \(total)")
        }
        XCTAssertThrowsError(try decode("{\"cards\":\(twoCards),\"returned_cards\":2,\"total_cards\":1}"))
    }

    func testMetadataIntegerBoundariesWithMatchingReturnedCount() throws {
        let max = Int.max
        let board = try decode("{\"cards\":\(twoCards),\"returned_cards\":2,\"total_cards\":\(max),\"truncated\":\(max - 2)}")
        assertTwoCards(board)
        XCTAssertEqual(board.totalCards, max)
        XCTAssertEqual(board.truncated, max - 2)
        XCTAssertThrowsError(try decode("{\"cards\":\(twoCards),\"returned_cards\":2,\"total_cards\":\(max),\"truncated\":\(max)}"))
        XCTAssertThrowsError(try decode("{\"cards\":[],\"returned_cards\":0,\"total_cards\":\(max)0}"))
        XCTAssertThrowsError(try decode("{\"cards\":[],\"returned_cards\":0,\"truncated\":\(max)0}"))

        let integerValuedTotal = try decode(#"{"cards":[],"returned_cards":0,"total_cards":1.0}"#)
        XCTAssertEqual(integerValuedTotal.totalCards, 1)
        XCTAssertEqual(integerValuedTotal.truncated, 0)
        XCTAssertTrue(integerValuedTotal.cards.isEmpty)
    }
}
