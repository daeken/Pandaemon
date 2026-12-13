import Foundation
import XCTest
@testable import PandaemonMac

final class CardBlockedDescendantsDecodingTests: XCTestCase {
    private func decode(_ json: String) throws -> Card {
        try JSONDecoder().decode(Card.self, from: Data(json.utf8))
    }

    func testNegativeBlockedDescendantsThrowsKeyedCorruption() {
        XCTAssertThrowsError(try decode(#"{"id":1,"title":"Card","blocked_descendants":-1}"#)) { error in
            guard case DecodingError.dataCorrupted(let context) = error else {
                return XCTFail("Expected dataCorrupted, got \(error)")
            }
            XCTAssertEqual(context.codingPath.map(\.stringValue), ["blocked_descendants"])
        }
    }

    func testMissingBlockedDescendantsDefaultsToZero() throws {
        let card = try decode(#"{"id":1,"title":"Card"}"#)
        XCTAssertEqual(card.blockedDescendants, 0)
    }

    func testNullBlockedDescendantsDefaultsToZero() throws {
        let card = try decode(#"{"id":1,"title":"Card","blocked_descendants":null}"#)
        XCTAssertEqual(card.blockedDescendants, 0)
    }

    func testZeroBlockedDescendantsIsPreserved() throws {
        let card = try decode(#"{"id":1,"title":"Card","blocked_descendants":0}"#)
        XCTAssertEqual(card.blockedDescendants, 0)
    }

    func testPositiveBlockedDescendantsIsPreserved() throws {
        let card = try decode(#"{"id":1,"title":"Card","blocked_descendants":2}"#)
        XCTAssertEqual(card.blockedDescendants, 2)
    }

    func testInvalidTypeStillThrows() {
        XCTAssertThrowsError(try decode(#"{"id":1,"title":"Card","blocked_descendants":"2"}"#)) { error in
            guard case DecodingError.typeMismatch(_, let context) = error else {
                return XCTFail("Expected typeMismatch, got \(error)")
            }
            XCTAssertEqual(context.codingPath.map(\.stringValue), ["blocked_descendants"])
        }
    }

    func testNegativeBlockedDescendantsPropagatesThroughBoard() {
        let json = #"{"cards":[{"id":1,"title":"Card","blocked_descendants":-1}]}"#
        XCTAssertThrowsError(try JSONDecoder().decode(Board.self, from: Data(json.utf8))) { error in
            guard case DecodingError.dataCorrupted(let context) = error else {
                return XCTFail("Expected dataCorrupted, got \(error)")
            }
            XCTAssertEqual(context.codingPath.first?.stringValue, "cards")
            XCTAssertEqual(context.codingPath.last?.stringValue, "blocked_descendants")
        }
    }
}
