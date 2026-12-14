import AppKit
import SwiftUI
import XCTest
@testable import PandaemonMac

private final class HistoryRefreshFixture {
    private let lock = NSLock()
    private var count = 0
    let started = DispatchSemaphore(value: 0)
    let release = DispatchSemaphore(value: 0)
    func read() -> String {
        lock.lock(); count += 1; let current = count; lock.unlock()
        if current == 1 { started.signal(); release.wait(); return "stale refresh" }
        return "fresh refresh"
    }
}

final class HistoryEvidenceTests: XCTestCase {
    private func json(_ value: Any) -> String {
        String(decoding: try! JSONSerialization.data(withJSONObject: value, options: [.sortedKeys, .fragmentsAllowed]), as: UTF8.self)
    }
    private func response(_ overrides: [String: Any] = [:]) -> String {
        var object: [String: Any] = ["card": ["column": "Done"], "events": [], "revisions": [], "products": [],
                                      "input_products": [], "attempts": [], "dependencies": [], "truncated": [:]]
        object.merge(overrides) { _, new in new }
        return json(object)
    }
    private func product(_ id: Int, _ payload: Any, kind: String = "review") -> [String: Any] {
        ["id": id, "card_id": id + 100, "revision": id + 1, "kind": kind,
         "name": "result-\(id)", "creator": "worker-\(id)", "payload": payload, "inputs": []]
    }

    func testFullRecordedOutcomesForDoneReviewsAndVerifications() throws {
        let outcomes = ["approved", "changes_requested", "passed", "failed"]
        let products = outcomes.enumerated().map { index, verdict in
            product(index + 1, json(["summary": String(repeating: index % 2 == 0 ? "failure " : "success ", count: 150) + "\nlast line",
                                    "verdict": verdict, "unknown": ["nested": [1, 2, 3]]]),
                    kind: index < 2 ? "review" : "verification")
        }
        let history = HistoryEvidence(raw: response(["products": products]))
        XCTAssertFalse(history.isEmpty)
        XCTAssertEqual(history.outputs.compactMap(\.outcome), outcomes.map { "Recorded outcome: \($0)" })
        for (index, entry) in history.outputs.enumerated() {
            let original = try XCTUnwrap(products[index]["payload"] as? String)
            XCTAssertGreaterThan(try XCTUnwrap(original.range(of: "\"verdict\"")).lowerBound.utf16Offset(in: original), 700)
            XCTAssertEqual(entry.original, original)
            let formatted = try XCTUnwrap(entry.formatted)
            let parsed = try XCTUnwrap(try JSONSerialization.jsonObject(with: Data(formatted.utf8)) as? [String: Any])
            XCTAssertEqual(parsed["verdict"] as? String, outcomes[index])
            XCTAssertEqual(parsed["summary"] as? String, String(repeating: index % 2 == 0 ? "failure " : "success ", count: 150) + "\nlast line")
            let nested = parsed["unknown"] as? [String: Any]
            XCTAssertEqual(nested?["nested"] as? [Int], [1, 2, 3])
        }
        let doneWithoutResult = HistoryEvidence(raw: response(["products": [product(99, "plain success")]]))
        XCTAssertNil(doneWithoutResult.outputs.first?.outcome)
        XCTAssertNil(HistoryEvidence(raw: response()).outputs.first?.outcome)
    }

    func testMultipleInputOutputProvenanceAndInputOnly() throws {
        let records = (1...4).map { product($0, "line \($0)\n" + String(repeating: "x", count: 1000)) }
        let history = HistoryEvidence(raw: response(["input_products": Array(records.prefix(2)), "products": Array(records.suffix(2))]))
        let entries = history.inputs + history.outputs
        XCTAssertEqual(entries.map(\.role), ["Input", "Input", "Output", "Output"])
        for (index, entry) in entries.enumerated() {
            let id = index + 1
            XCTAssertEqual(entry.provenance, "Product: \(id) · Producer card: \(id + 100) · Revision: \(id + 1) · Kind: review · Name: result-\(id) · Creator: worker-\(id)")
            XCTAssertEqual(entry.formatted, records[index]["payload"] as? String)
        }
        let inputOnly = HistoryEvidence(raw: response(["input_products": [records[0]]]))
        XCTAssertFalse(inputOnly.isEmpty)
        XCTAssertEqual(inputOnly.inputs.count, 1)
        XCTAssertTrue(inputOnly.outputs.isEmpty)
        let missing = HistoryProduct(["id": 8, "creator": NSNull(), "payload": "hello"], role: "Input")
        XCTAssertEqual(missing.provenance, "Product: 8")
        XCTAssertFalse(missing.provenance.contains("worker-"))
        let malformedMetadata = HistoryProduct(["id": true, "card_id": NSNull(), "revision": [], "kind": 42, "name": NSNull(), "creator": false, "payload": "raw", "future": "keep"], role: "Output")
        XCTAssertEqual(malformedMetadata.provenance, "Unknown provenance")
        XCTAssertTrue(malformedMetadata.rawRecord?.contains("future") == true)
        XCTAssertEqual(malformedMetadata.formatted, "raw")
    }

    func testUnstructuredAndUnexpectedValuesPreserveContentWithoutFabrication() throws {
        let strings = ["ordinary\ntext", "{bad json", "[1,2]", "{\"nested\":{\"verdict\":\"passed\"}}",
                       "{\"verdict\":null}", "{\"verdict\":5}", "{\"verdict\":\"pass\"}"]
        for text in strings {
            let entry = HistoryProduct(product(1, text), role: "Output")
            XCTAssertNil(entry.outcome, text)
            XCTAssertEqual(entry.original ?? entry.formatted, text)
        }
        let mixed: [Any] = ["bad entry", product(2, ["future": ["value": 42]]), product(3, "{broken"),
                            ["id": NSNull(), "payload": NSNull()], ["payload": ""]]
        let evidence = HistoryEvidence(raw: response(["products": mixed]))
        XCTAssertEqual(evidence.outputs.count, 5)
        XCTAssertEqual(evidence.outputs[0].provenance, "Unknown provenance")
        XCTAssertEqual(evidence.outputs[0].formatted, "\"bad entry\"")
        XCTAssertTrue(evidence.outputs[1].formatted?.contains("42") == true)
        XCTAssertEqual(evidence.outputs[2].formatted, "{broken")
        XCTAssertEqual(evidence.outputs[3].contentState, "Content unavailable.")
        XCTAssertEqual(evidence.outputs[4].contentState, "Empty content.")
        let structured = HistoryProduct(product(4, ["verdict": "failed", "future": "preserved"]), role: "Output")
        XCTAssertEqual(structured.outcome, "Recorded outcome: failed")
        XCTAssertTrue(structured.formatted?.contains("preserved") == true)
        XCTAssertNil(HistoryProduct(["id": 3], role: "Input").formatted)
        XCTAssertEqual(HistoryProduct(["id": 3], role: "Input").contentState, "Content unavailable.")
        XCTAssertTrue(evidence.outputs.allSatisfy { $0.outcome == nil })
    }

    func testAvailabilityEmptyOmissionsAndMissingPins() {
        XCTAssertTrue(HistoryEvidence(raw: response()).isEmpty)
        for raw in ["", "not JSON", "[]", "null"] {
            let history = HistoryEvidence(raw: raw)
            XCTAssertFalse(history.isEmpty)
            XCTAssertTrue(history.notices.joined().contains("unsupported"))
            XCTAssertEqual(history.raw, raw)
        }
        for key in HistoryEvidence.collections {
            let empty = HistoryEvidence(raw: response(["truncated": [key: 2]]))
            XCTAssertFalse(empty.isEmpty)
            XCTAssertTrue(empty.notices.joined().contains("omitted 2 from \(key)"))
            let partial = HistoryEvidence(raw: response(["products": [product(1, "partial")], "truncated": [key: 1]]))
            XCTAssertEqual(partial.outputs.first?.formatted, "partial")
            XCTAssertTrue(partial.notices.joined().contains("omitted 1 from \(key)"))
        }
        for invalid: Any in [NSNull(), "unknown", ["events": "many"], ["events": true], ["events": -1], ["future": NSNull()]] {
            let evidence = HistoryEvidence(raw: response(["truncated": invalid]))
            XCTAssertFalse(evidence.isEmpty)
            XCTAssertTrue(evidence.notices.joined().contains("unknown"))
        }
        let unknownCollection = HistoryEvidence(raw: response(["truncated": ["future": 0]]))
        XCTAssertFalse(unknownCollection.isEmpty)
        XCTAssertTrue(unknownCollection.notices.joined().contains("Unknown history omission collection"))
        let missingSection = HistoryEvidence(raw: response(["products": NSNull()]))
        XCTAssertFalse(missingSection.isEmpty)
        XCTAssertTrue(missingSection.notices.joined().contains("products unavailable"))
        let absent = HistoryEvidence(raw: "{}")
        XCTAssertFalse(absent.isEmpty)
        XCTAssertTrue(absent.notices.joined().contains("unavailable"))
        var pinned = product(10, "content")
        pinned["inputs"] = [["product_id": 77, "revision": 5]]
        let missing = HistoryEvidence(raw: response(["products": [pinned]]))
        XCTAssertTrue(missing.notices.joined().contains("product 77 revision 5"))
        let returned = HistoryEvidence(raw: response(["products": [pinned], "input_products": [["id": 77, "revision": 5, "payload": "source"]]]))
        XCTAssertFalse(returned.notices.joined().contains("not returned"))
    }

    // Host the production controls: the same presentation model drives the
    // disclosure and the selectable AppKit text fields used for full content.
    @MainActor
    func testProductionRowsExposeOutcomesAndSelectableFullContent() throws {
        _ = NSApplication.shared
        let payloads = ["one\n" + String(repeating: "long ", count: 300), "two\n" + String(repeating: "other ", count: 300)]
        let original = "{\"summary\":\"" + String(repeating: "structured ", count: 100) + "\",\"verdict\":\"approved\",\"future\":{\"line\":\"one\\ntwo\"}}"
        let entries = [HistoryProduct(product(1, payloads[0]), role: "Input"),
                       HistoryProduct(product(2, payloads[1]), role: "Output"),
                       HistoryProduct(product(3, original), role: "Output")]
        let host = NSHostingView(rootView: VStack {
            ProductRow(product: entries[0], initiallyExpanded: true)
            ProductRow(product: entries[1], initiallyExpanded: true)
            ProductRow(product: entries[2], initiallyExpanded: true)
        })
        host.frame.size = NSSize(width: 900, height: 1800)
        host.layoutSubtreeIfNeeded()
        let fields = allFields(host).filter { !$0.isHiddenOrHasHiddenAncestor }
        for index in 0...1 {
            let field = try XCTUnwrap(fields.first { $0.stringValue == payloads[index] })
            XCTAssertTrue(field.isSelectable)
            XCTAssertTrue(fields.contains { $0.stringValue == entries[index].provenance && $0.isSelectable })
        }
        for content in [try XCTUnwrap(entries[2].formatted), original] {
            XCTAssertTrue(fields.contains { $0.stringValue == content && $0.isSelectable })
        }
        let result = HistoryProduct(product(4, "{\"summary\":\"ok\",\"verdict\":\"failed\"}"), role: "Output")
        let outcomes = ["approved", "changes_requested", "passed", "failed"]
        for (index, verdict) in outcomes.enumerated() {
            let row = HistoryProduct(product(index + 10, json(["summary": String(repeating: "long ", count: 200), "verdict": verdict]), kind: index < 2 ? "review" : "verification"), role: index == 0 ? "Input" : "Output")
            let collapsed = NSHostingView(rootView: ProductRow(product: row))
            collapsed.frame.size = NSSize(width: 900, height: 500)
            collapsed.layoutSubtreeIfNeeded()
            let collapsedFields = allFields(collapsed).filter { !$0.isHiddenOrHasHiddenAncestor }
            XCTAssertTrue(collapsedFields.contains { $0.stringValue == "Recorded outcome: \(verdict)" })
            XCTAssertTrue(collapsedFields.contains { $0.stringValue == row.heading })
            XCTAssertFalse(collapsedFields.contains { $0.stringValue == row.formatted })
        }
        XCTAssertEqual(result.outcome, "Recorded outcome: failed")
        let separate = NSHostingView(rootView: VStack {
            ProductRow(product: entries[0], initiallyExpanded: true)
            ProductRow(product: entries[1])
        })
        separate.frame.size = NSSize(width: 900, height: 1800)
        separate.layoutSubtreeIfNeeded()
        let visible = allFields(separate).filter { !$0.isHiddenOrHasHiddenAncestor }
        XCTAssertTrue(visible.contains { $0.stringValue == payloads[0] })
        XCTAssertFalse(visible.contains { $0.stringValue == payloads[1] })
    }

    @MainActor
    func testSelectAndCopyExactEvidenceFromProductionFields() throws {
        _ = NSApplication.shared
        let plain = " First line\n  " + String(repeating: "🧪 evidence ", count: 220) + "\nLast line  \n"
        let original = json(["summary": plain, "verdict": "failed", "future": ["reason": "fixture"]])
        let input = HistoryProduct(product(1, plain), role: "Input")
        let output = HistoryProduct(product(2, original, kind: "verification"), role: "Output")
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 1000, height: 1800),
                              styleMask: [.titled], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        let host = NSHostingView(rootView: VStack {
            ProductRow(product: input, initiallyExpanded: true)
            ProductRow(product: output, initiallyExpanded: true)
        })
        window.contentView = host
        host.layoutSubtreeIfNeeded()
        let pasteboard = NSPasteboard.withUniqueName()
        defer { pasteboard.releaseGlobally() }
        for expected in [plain, input.provenance, try XCTUnwrap(output.formatted), original] {
            let field = try XCTUnwrap(allFields(host).first { $0.stringValue == expected && !$0.isHiddenOrHasHiddenAncestor })
            XCTAssertTrue(field.isSelectable)
            XCTAssertFalse(field.isEditable)
            XCTAssertTrue(window.makeFirstResponder(field))
            field.selectText(nil)
            let editor = try XCTUnwrap(field.currentEditor() as? NSTextView)
            editor.selectAll(nil)
            XCTAssertEqual(editor.selectedRange(), NSRange(location: 0, length: expected.utf16.count))
            pasteboard.clearContents()
            // Use AppKit's native copy serialization without touching the user's clipboard.
            let types = editor.writablePasteboardTypes
            XCTAssertTrue(editor.writeSelection(to: pasteboard, types: types), "Writable types: \(types)")
            let copied = try XCTUnwrap(pasteboard.string(forType: .string), "Types on pasteboard: \(pasteboard.types ?? [])")
            XCTAssertEqual(Array(copied.utf8), Array(expected.utf8))
            XCTAssertTrue(window.makeFirstResponder(nil))
        }
    }

    @MainActor
    func testHistoryViewShowsTruthfulAvailabilityAndPartialEvidence() {
        _ = NSApplication.shared
        func labels(_ raw: String) -> [String] {
            let host = NSHostingView(rootView: HistoryView(raw: raw, home: nil, initiallyExpanded: true))
            host.frame.size = NSSize(width: 1000, height: 1200)
            host.layoutSubtreeIfNeeded()
            return allFields(host).filter { !$0.isHiddenOrHasHiddenAncestor }.map(\.stringValue)
        }
        XCTAssertTrue(labels(response()).contains("No recorded history yet."))
        let partial = labels(response(["truncated": ["products": 2], "products": [product(1, "available")]]))
        XCTAssertTrue(partial.contains { $0.contains("server omitted 2 from products") })
        XCTAssertTrue(partial.contains("available"))
        XCTAssertFalse(partial.contains("No recorded history yet."))
        let omitted = labels(response(["truncated": ["events": 1]]))
        XCTAssertTrue(omitted.contains { $0.contains("server omitted 1 from events") })
        XCTAssertFalse(omitted.contains("No recorded history yet."))
        let invalid = labels("{bad")
        XCTAssertTrue(invalid.contains { $0.contains("unsupported") })
        XCTAssertTrue(invalid.contains("{bad"))
        let unknown = labels(response(["truncated": ["future": 0], "products": [product(1, "{\"verdict\":\"pending\"}")]]))
        XCTAssertTrue(unknown.contains("Recorded outcome unrecognized. See content."))
        XCTAssertTrue(unknown.contains { $0.contains("completeness unknown") })
        let unavailable = labels(response(["input_products": [product(1, NSNull())]]))
        XCTAssertTrue(unavailable.contains("Recorded outcome unavailable."))
        XCTAssertFalse(unavailable.contains("No recorded history yet."))
    }

    @MainActor
    func testMixedHistoryKeepsActivityAttemptRevisionAnswerReceiptAndRawAccess() throws {
        _ = NSApplication.shared
        let answer: [String: Any] = ["input": ["kind": "message", "actor": "system", "conversation_id": "fork:1",
                                                    "payload": ["answer": "A complete recorded answer"]]]
        let receipt: [String: Any] = ["input": ["kind": "release_result", "actor": "supervisor",
                                                     "payload": ["deployment": "fixture-release", "evidence": ["outcome": "failed"]]]]
        let activity: [String: Any] = ["input": ["kind": "update", "actor": "fixture-actor", "payload": ["text": "activity"]]]
        let raw = response(["events": [answer, receipt, activity], "attempts": [["worker": "fixture-worker", "generation": 7, "ended": true]],
                            "revisions": [["card": ["revision": 8, "title": "Fixture card"], "attribution": ["actor": "author"]]],
                            "input_products": [product(1, "source")], "products": [product(2, "result")]])
        let model = HistoryEvidence(raw: raw)
        XCTAssertEqual(model.inputs.count, 1)
        XCTAssertEqual(model.outputs.count, 1)
        let host = NSHostingView(rootView: HistoryView(raw: raw, home: nil, initiallyExpanded: true))
        host.frame.size = NSSize(width: 1000, height: 2400)
        host.layoutSubtreeIfNeeded()
        let fields = allFields(host).filter { !$0.isHiddenOrHasHiddenAncestor }
        for text in ["Update · fixture-actor", "Attempt 7 · fixture-worker · ended", "Revision 8 · Fixture card",
                     "A complete recorded answer", "Deployment: fixture-release · failed", "source", "result", raw] {
            XCTAssertTrue(fields.contains { $0.stringValue == text }, "Missing \(text)")
        }
        XCTAssertTrue(fields.contains { $0.stringValue == raw && $0.isSelectable })
        let inputOnlyRaw = response(["events": [answer, receipt, activity], "attempts": [["worker": "fixture-worker", "generation": 7, "ended": true]],
                                     "revisions": [["card": ["revision": 8, "title": "Fixture card"]]], "input_products": [product(1, "source")]])
        let inputOnly = NSHostingView(rootView: HistoryView(raw: inputOnlyRaw, home: nil, initiallyExpanded: true))
        inputOnly.frame.size = NSSize(width: 1000, height: 2400)
        inputOnly.layoutSubtreeIfNeeded()
        let labels = allFields(inputOnly).filter { !$0.isHiddenOrHasHiddenAncestor }.map(\.stringValue)
        for text in ["A complete recorded answer", "Deployment: fixture-release · failed", "Attempt 7 · fixture-worker · ended", "Revision 8 · Fixture card", "source", inputOnlyRaw] {
            XCTAssertTrue(labels.contains(text), "Missing input-only history: \(text)")
        }
    }

    @MainActor
    func testCardDetailDoesNotInferOutcomeFromDoneAndShowsReadFailure() async throws {
        _ = NSApplication.shared
        let board = try JSONDecoder().decode(Board.self, from: Data(#"{"cards":[{"id":1,"title":"Adverse Done","column":"Done"},{"id":2,"title":"Unknown Done","column":"Done"},{"id":3,"title":"Read failure","column":"Done"}],"truncated":0}"#.utf8))
        let raw = response(["products": [product(7, json(["summary": String(repeating: "Adverse detail\n", count: 150), "verdict": "changes_requested"]))]])
        let empty = response()
        let store = Store(readHistory: { id in
            switch id {
            case 1: return raw
            case 2: return empty
            default: throw CLIError.failed("fixture offline")
            }
        })
        store.cards = board.cards
        store.select(1)
        let host = NSHostingView(rootView: CardDetail().environmentObject(store))
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 900, height: 750),
                              styleMask: [.titled], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        window.contentView = host
        func labels() -> [String] {
            host.layoutSubtreeIfNeeded()
            return allFields(host).filter { !$0.isHiddenOrHasHiddenAncestor }.map(\.stringValue)
        }
        XCTAssertEqual(store.selected?.column, "Done")
        try await wait { labels().contains("Recorded outcome: changes_requested") }
        store.select(2)
        XCTAssertEqual(store.selected?.column, "Done")
        try await wait { labels().contains("No recorded history yet.") }
        XCTAssertFalse(labels().contains { $0.hasPrefix("Recorded outcome:") })
        store.select(3)
        try await wait { labels().contains("History unavailable: fixture offline") }
        XCTAssertFalse(labels().contains("No recorded history yet."))
    }

    @MainActor
    func testHistoryLoadingFailuresRecoveryAndStaleResults() async throws {
        let firstStarted = DispatchSemaphore(value: 0)
        let releaseFirst = DispatchSemaphore(value: 0)
        let secondStarted = DispatchSemaphore(value: 0)
        let releaseSecond = DispatchSemaphore(value: 0)
        let refresh = HistoryRefreshFixture()
        let store = Store(readHistory: { id in
            if id == 5 { return refresh.read() }
            if id == 1 { firstStarted.signal(); releaseFirst.wait(); return "old response" }
            if id == 2 { secondStarted.signal(); releaseSecond.wait(); return "new response" }
            if id == 3 { throw CLIError.failed("offline") }
            return "{broken"
        })
        defer { releaseFirst.signal(); releaseSecond.signal(); refresh.release.signal() }
        store.select(1)
        XCTAssertEqual(firstStarted.wait(timeout: .now() + 3), .success)
        store.select(2)
        XCTAssertEqual(secondStarted.wait(timeout: .now() + 3), .success)
        releaseSecond.signal()
        try await wait { !store.detailLoading }
        XCTAssertEqual(store.history, "new response")
        releaseFirst.signal()
        try await Task.sleep(nanoseconds: 100_000_000)
        XCTAssertEqual(store.history, "new response")
        store.select(3)
        try await wait { !store.detailLoading }
        XCTAssertTrue(store.historyError?.contains("offline") == true)
        XCTAssertTrue(store.history.isEmpty)
        store.select(4)
        try await wait { !store.detailLoading }
        XCTAssertNil(store.historyError)
        XCTAssertEqual(store.history, "{broken")
        XCTAssertFalse(HistoryEvidence(raw: store.history).isEmpty)
        store.select(5)
        XCTAssertEqual(refresh.started.wait(timeout: .now() + 3), .success)
        store.loadHistory(5)
        try await wait { !store.detailLoading }
        XCTAssertEqual(store.history, "fresh refresh")
        refresh.release.signal()
        try await Task.sleep(nanoseconds: 100_000_000)
        XCTAssertEqual(store.history, "fresh refresh")
    }

    @MainActor
    private func wait(_ condition: @escaping () -> Bool) async throws {
        for _ in 0..<300 {
            if condition() { return }
            try await Task.sleep(nanoseconds: 10_000_000)
        }
        XCTFail("Timed out waiting for history")
        throw CLIError.failed("Timed out")
    }

    @MainActor
    private func allFields(_ view: NSView) -> [BoardDisplayText.Field] {
        (view as? BoardDisplayText.Field).map { [$0] } ?? view.subviews.flatMap(allFields)
    }
}
