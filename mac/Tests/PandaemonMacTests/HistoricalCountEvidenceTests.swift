import AppKit
import SwiftUI
import XCTest
@testable import PandaemonMac

final class HistoricalCountEvidenceTests: XCTestCase {
    func testIdeasExclusionDoneInclusionAndNestedCounts() throws {
        let items = try XCTUnwrap(decode(fixture(cases: [
            countCase(),
            countCase([201, 202], column: "Done", contribution: ["completed": true, "committed": true]),
            countCase([301, 302, 303], column: "Done"),
            countCase([401, 402, 403], column: "Blocked", rule: blocked, contribution: ["blocked": true])
        ]))).cases
        XCTAssertEqual(items.map(\.fixturePath), [
            "Fixture path (parent to subject): #101 → #102", "Fixture path (parent to subject): #201 → #202",
            "Fixture path (parent to subject): #301 → #302 → #303", "Fixture path (parent to subject): #401 → #402 → #403"
        ])
        XCTAssertEqual(items.map(\.subjectColumn), ["Ideas", "Done", "Done", "Blocked"].map { "Fixture subject column: \($0)" })
        let contributions = ["0 completed, 0 committed", "1 completed, 1 committed", "0 completed, 0 committed", "1 explicitly blocked"]
        XCTAssertEqual(items.map(\.expectedText), contributions.map { "Expected contribution: \($0)" })
        XCTAssertEqual(items.map(\.observedText), contributions.map { "Observed contribution: \($0)" })
        XCTAssertEqual(items.map(\.definition.address), Array(repeating: "Card #7 · product 22 · revision 2", count: 4))
        XCTAssertEqual(items.map(\.review.address), Array(repeating: "Card #8 · product 23 · revision 1", count: 4))
    }

    func testUnknownOrMalformedEnvelopeAndCasesAreOmitted() {
        for (key, invalid): (String, Any) in [
            ("version", 2), ("version", true), ("version", NSNull()), ("provenance", "controller_attested"),
            ("extra", "note"), ("cases", []), ("cases", NSNull()), ("cases", Array(repeating: countCase(), count: 9))
        ] {
            var snapshot = fixture()
            snapshot.envelope[key] = invalid
            XCTAssertNil(decode(snapshot), "Invalid envelope: \(key)=\(invalid)")
        }

        for (key, invalid): (String, Any) in [
            ("column", "ideas"), ("column", "Paused"), ("column", NSNull()),
            ("lineage", [101]), ("lineage", [101, true] as [Any]), ("lineage", [101, 0]),
            ("lineage", [101, 102, 101]), ("lineage", Array(1...9)), ("lineage", ["101", "102"]),
            ("observed", ["completed": 0, "committed": false] as [String: Any]),
            ("observed", ["completed": false, "committed": true]), ("observed", ["blocked": false]),
            ("observed", NSNull()), ("note", "extra producer prose")
        ] {
            var bad = countCase([201, 202])
            bad[key] = invalid
            XCTAssertNil(decode(fixture(cases: [countCase(), bad])), "Invalid case: \(key)=\(invalid)")
        }
        XCTAssertNil(decode(fixture(cases: [countCase(rule: "future_unknown_rule")])))
        XCTAssertNil(decode(fixture(cases: [countCase(contribution: ["completed": true, "committed": true])])))
    }

    func testCasesRequireExactReviewedPairAndMatchingPassingVerification() {
        var snapshot = fixture()
        snapshot.reviewedDefinition["revision"] = 3
        XCTAssertNil(decode(snapshot))
        snapshot = fixture()
        snapshot.reviewedApproval["revision"] = 2
        XCTAssertNil(decode(snapshot))
        snapshot = fixture()
        snapshot.reviewedDefinition["result"] = ["summary": "Only reviewed prose"]
        XCTAssertNil(decode(snapshot))
        snapshot = fixture()
        snapshot.verification["inputs"] = [pin(25, 1), pin(22, 1), pin(23, 1)]
        XCTAssertNil(decode(snapshot))
        snapshot = fixture()
        snapshot.verification["result"] = ["verdict": "passed", "commit": String(repeating: "b", count: 40)]
        XCTAssertNil(decode(snapshot))
        snapshot = fixture()
        snapshot.verification["result"] = ["verdict": "failed", "commit": commit]
        XCTAssertNil(decode(snapshot))
    }

    func testRejectsContradictionsWithinButNotAcrossVerificationSnapshots() throws {
        let first = countCase()
        let done = ["completed": true, "committed": true]
        for bad in [first, countCase([201, 102]), countCase([102, 101]),
                    countCase([101, 102], column: "Done", rule: blocked, contribution: ["blocked": false])] {
            XCTAssertNil(decode(fixture(cases: [first, bad])))
        }
        var other = fixture(cases: [countCase(column: "Done", contribution: done)])
        other.verification["product_id"] = 27
        XCTAssertEqual(try XCTUnwrap(decode(fixture())).cases.first?.subjectColumn, "Fixture subject column: Ideas")
        XCTAssertEqual(try XCTUnwrap(decode(other)).cases.first?.subjectColumn, "Fixture subject column: Done")
    }

    @MainActor
    func testAnswerViewKeepsOrdinaryCitationsWhenHistoricalEvidenceIsAbsentOrInvalid() throws {
        var valid = fixture()
        let legacy = valid.path.filter { $0.key != "historical_count_evidence" }
        valid.envelope["version"] = 2
        for (path, showsFixture) in [(fixture().path, true), (legacy, false), (valid.path, false)] {
            let trace = valid.trace.merging(["verifications": [path]]) { _, new in new }
            let raw = try JSONSerialization.data(withJSONObject: ["answer": ["payload": ["answer": "Recorded answer prose.", "trace": trace]]])
            let labels = renderedLabels(String(decoding: raw, as: UTF8.self))
            XCTAssertTrue(labels.contains("Recorded answer prose."))
            XCTAssertTrue(labels.contains("Card #10 · product 25 · revision 1"))
            XCTAssertTrue(labels.contains("Card #11 · product 26 · revision 3"))
            XCTAssertEqual(labels.contains("Fixture path (parent to subject): #101 → #102"), showsFixture)
            XCTAssertEqual(labels.contains("Fixture subject column: Ideas"), showsFixture)
            XCTAssertEqual(labels.contains("Expected contribution: 0 completed, 0 committed"), showsFixture)
            XCTAssertEqual(labels.contains("Observed contribution: 0 completed, 0 committed"), showsFixture)
            XCTAssertEqual(labels.filter { $0 == "Card #7 · product 22 · revision 2" }.count, showsFixture ? 2 : 1)
            XCTAssertEqual(labels.filter { $0 == "Card #8 · product 23 · revision 1" }.count, showsFixture ? 2 : 1)
            XCTAssertFalse(labels.contains { $0.hasPrefix("Card #101 ·") || $0.hasPrefix("Card #102 ·") })
        }
    }

    @MainActor
    private func renderedLabels(_ raw: String) -> [String] {
        _ = NSApplication.shared
        let host = NSHostingView(rootView: AnswerView(raw: raw))
        host.frame.size = NSSize(width: 750, height: 900)
        host.layoutSubtreeIfNeeded()
        func labels(_ view: NSView) -> [String] {
            if let field = view as? BoardDisplayText.Field, !field.isHiddenOrHasHiddenAncestor { return [field.stringValue] }
            return view.subviews.flatMap(labels)
        }
        return labels(host)
    }

    private let direct = "direct_committed_children"
    private let blocked = "explicitly_blocked_descendants"
    private let commit = String(repeating: "a", count: 40)

    private func countCase(_ lineage: [Int] = [101, 102], column: String = "Ideas", rule: String? = nil,
                           contribution: [String: Bool] = ["completed": false, "committed": false]) -> [String: Any] {
        ["rule": ["id": rule ?? direct, "definition": pin(22, 2), "review": pin(23, 1)],
         "lineage": lineage, "column": column, "expected": contribution, "observed": contribution]
    }

    private func pin(_ product: Int, _ revision: Int) -> [String: Int] { ["product_id": product, "revision": revision] }

    private func fixture(cases: [[String: Any]]? = nil) -> Fixture {
        func citation(_ card: Int, _ product: Int, _ revision: Int, _ kind: String, _ name: String,
                      inputs: [[String: Int]] = [], result: [String: Any] = [:]) -> [String: Any] {
            ["card_id": card, "product_id": product, "revision": revision, "kind": kind, "name": name,
             "inputs": inputs, "result": result]
        }
        // Exact v1 contract example (D=22@2, A=23@1), under the retained citation path.
        return Fixture(
            reviewedDefinition: citation(7, 22, 2, "specification", "specification", result: ["count_rules_v1": [direct, blocked]]),
            reviewedApproval: citation(8, 23, 1, "review", "approved-specification", inputs: [pin(22, 2)], result: ["verdict": "approved"]),
            implementation: citation(9, 24, 1, "implementation", "implementation", inputs: [pin(22, 2), pin(23, 1)]),
            integration: citation(10, 25, 1, "integration", "integrated-revision", inputs: [pin(24, 1)], result: ["commit": commit]),
            verification: citation(11, 26, 3, "verification", "verification-result", inputs: [pin(25, 1), pin(22, 2), pin(23, 1)],
                                   result: ["commit": commit, "verdict": "passed"]),
            envelope: ["version": 1, "provenance": "verifier_attested", "cases": cases ?? [countCase()]]
        )
    }

    private func decode(_ fixture: Fixture) -> HistoricalCountEvidence? {
        // Round-trip through the same Foundation JSON types used by the answer view.
        let data = try! JSONSerialization.data(withJSONObject: fixture.trace)
        let trace = JSONSnapshot(String(decoding: data, as: UTF8.self)).object
        let path = (trace["verifications"] as! [[String: Any]])[0]
        return HistoricalCountEvidence(trace: trace, verificationPath: path)
    }

    private struct Fixture {
        var reviewedDefinition: [String: Any]
        var reviewedApproval: [String: Any]
        var implementation: [String: Any]
        var integration: [String: Any]
        var verification: [String: Any]
        var envelope: [String: Any]
        var path: [String: Any] { ["integration": integration, "verification": verification, "historical_count_evidence": envelope] }
        var trace: [String: Any] {
            ["version": 1, "reviewed_definitions": [["definition": reviewedDefinition, "review": reviewedApproval]],
             "implementation": implementation, "verifications": [path], "truncated": false]
        }
    }
}
