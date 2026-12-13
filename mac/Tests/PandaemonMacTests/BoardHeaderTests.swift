import AppKit
import SwiftUI
import XCTest
@testable import PandaemonMac

// Exercise the actual window view, including its automatic first load, rather
// than testing a second implementation of the header's formatting.
@MainActor
final class BoardHeaderTests: XCTestCase {
    private let warning = "Some cards are not shown (7 omitted). Child progress comes from the server."

    func testTotalsFollowSuccessfulRefreshesAndMissingResponses() async throws {
        let loader = BoardLoader()
        loader.enqueue(try board(cards: 2, total: "9", truncated: 7))
        let (store, window) = show(loader)
        defer { window.close() }
        try await waitUntil { store.totalCards == 9 }
        try await expect(window, contains: ["Entire board: 9 cards total", warning, "Visible child"])
        XCTAssertEqual(store.cards.count, 2)
        store.open(2) // The entire-board label must not become a subtree count.
        try await expect(window, contains: ["Entire board: 9 cards total"])

        loader.enqueue(try board(cards: 1, total: "1", truncated: 0))
        store.refresh()
        try await waitUntil { store.totalCards == 1 }
        try await expect(window, contains: ["Entire board: 1 card total"], missing: [warning, "Entire board: 9 cards total"])

        loader.enqueue(try board(cards: 0, total: "0", truncated: 0))
        store.refresh()
        try await waitUntil { store.totalCards == 0 }
        try await expect(window, contains: ["Entire board: 0 cards total", "No board available"])

        loader.enqueue(try board(cards: 2, total: nil, truncated: 7))
        store.refresh()
        try await waitUntil { store.totalCards == nil && store.cards.count == 2 && store.truncated == 7 }
        store.open(1)
        try await expect(window, contains: [warning, "Visible child"], missing: ["Entire board:"])

        loader.enqueue(try board(cards: 1, total: "1", truncated: 0))
        store.refresh()
        try await waitUntil { store.totalCards == 1 }
        try await expect(window, contains: ["Entire board: 1 card total"])
        loader.enqueue(try board(cards: 2, total: "null", truncated: 7))
        store.refresh()
        try await waitUntil { store.totalCards == nil && store.truncated == 7 }
        try await expect(window, contains: [warning, "Visible child"], missing: ["Entire board:"])
    }

    func testMutationErrorRecoveryAndFailedRefresh() async throws {
        let loader = BoardLoader()
        loader.enqueue(try board(cards: 1, total: "1", truncated: 0))
        let (store, window) = show(loader)
        defer { window.close() }
        try await waitUntil { store.totalCards == 1 }
        try await expect(window, contains: ["Entire board: 1 card total"])

        loader.enqueue(try board(cards: 2, total: "9", truncated: 7))
        store.mutate(["update"])
        try await waitUntil { store.totalCards == 9 && store.error == "Operation failed" }
        try await expect(window, contains: ["Entire board: 9 cards total", warning, "Operation failed", "Visible child"])

        loader.enqueue(try board(cards: 2, total: nil, truncated: 4))
        store.mutate(["update"])
        try await waitUntil { store.totalCards == nil && store.truncated == 4 && store.error == "Operation failed" }
        try await expect(window, contains: ["4 omitted", "Operation failed", "Visible child"], missing: ["Entire board:", warning])

        loader.enqueue(try board(cards: 2, total: "9", truncated: 7))
        store.refresh()
        try await waitUntil { store.totalCards == 9 && store.error == nil }
        try await expect(window, contains: ["Entire board: 9 cards total", warning])
        loader.enqueueFailure("Refresh failed")
        store.refresh()
        try await waitUntil { store.error == "Refresh failed" }
        XCTAssertEqual(store.cards.count, 2)
        try await expect(window, contains: ["Entire board: 9 cards total", warning, "Refresh failed", "Visible child"])

        loader.enqueueFailure("Recovery failed")
        store.mutate(["update"])
        try await waitUntil { store.error == "Operation failed" && !store.busy && loader.finished == 6 }
        try await expect(window, contains: ["Entire board: 9 cards total", warning, "Operation failed", "Visible child"])
    }

    func testOverlappingLoadsApplyMatchingTotalAndWarning() async throws {
        let loader = BoardLoader()
        loader.enqueue(try board(cards: 1, total: "1", truncated: 0))
        let (store, window) = show(loader)
        defer { window.close() }
        try await waitUntil { store.totalCards == 1 }

        let release = DispatchSemaphore(value: 0)
        defer { release.signal() }
        loader.enqueue(try board(cards: 2, total: "9", truncated: 7), gate: release)
        store.refresh()
        try await waitUntil { loader.started == 2 }
        loader.enqueue(try board(cards: 1, total: "4", truncated: 3))
        store.mutate(["update"])
        try await waitUntil { store.totalCards == 4 && store.truncated == 3 }
        try await expect(window, contains: ["Entire board: 4 cards total", "3 omitted", "Operation failed"])
        release.signal()
        try await waitUntil { store.totalCards == 9 && store.truncated == 7 }
        try await expect(window, contains: ["Entire board: 9 cards total", warning], missing: ["3 omitted"])
    }

    private func board(cards: Int, total: String?, truncated: Int) throws -> Board {
        let fixtures = [#"{"id":1,"title":"Root"}"#, #"{"id":2,"parent_id":1,"title":"Visible child"}"#]
        let totalField = total.map { ",\"total_cards\":\($0)" } ?? ""
        let json = "{\"cards\":[\(fixtures.prefix(cards).joined(separator: ","))],\"truncated\":\(truncated)\(totalField)}"
        return try JSONDecoder().decode(Board.self, from: Data(json.utf8))
    }

    private func show(_ loader: BoardLoader) -> (Store, NSWindow) {
        _ = NSApplication.shared
        let store = Store(loadBoard: { try loader.load() }, runMutation: { _ in throw CLIError.failed("Operation failed") })
        let host = NSHostingView(rootView: MainView().environmentObject(store))
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 1100, height: 720),
                              styleMask: [.titled, .closable], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.contentView = host
        window.makeKeyAndOrderFront(nil)
        return (store, window)
    }

    private struct TimedOut: Error {}
    private func waitUntil(_ condition: () -> Bool) async throws {
        let deadline = Date().addingTimeInterval(3)
        while !condition() {
            guard Date() < deadline else { throw TimedOut() }
            try await Task.sleep(nanoseconds: 10_000_000)
        }
    }

    // Inspect the window's actual accessibility tree after SwiftUI has laid it out.
    // Labels can be combined by SwiftUI, so check substrings rather than tree shape.
    private func expect(_ window: NSWindow, contains: [String], missing: [String] = [],
                        file: StaticString = #filePath, line: UInt = #line) async throws {
        do {
            try await waitUntil {
                let text = accessibilityText(window.contentView)
                return contains.allSatisfy { text.contains($0) } && missing.allSatisfy { !text.contains($0) }
            }
        } catch {
            XCTFail("Accessibility text: \(accessibilityText(window.contentView)); expected \(contains), absent \(missing)", file: file, line: line)
            throw error
        }
    }

    private func accessibilityText(_ root: Any?) -> String {
        var seen = Set<ObjectIdentifier>()
        func visit(_ value: Any?) -> [String] {
            guard let object = value as? NSObject else { return [] }
            guard seen.insert(ObjectIdentifier(object)).inserted else { return [] }
            var result: [String] = []
            for name in ["accessibilityLabel", "accessibilityValue"] {
                let selector = NSSelectorFromString(name)
                if object.responds(to: selector), let text = object.perform(selector)?.takeUnretainedValue() as? String {
                    result.append(text)
                }
            }
            let children = NSSelectorFromString("accessibilityChildren")
            if object.responds(to: children), let values = object.perform(children)?.takeUnretainedValue() as? [Any] {
                for child in values { result.append(contentsOf: visit(child)) }
            }
            return result
        }
        return visit(root).joined(separator: " | ")
    }
}

// Calls happen on worker queues. Explicit gates make completion order deterministic.
private final class BoardLoader {
    private struct Item {
        let result: Result<Board, Error>
        let gate: DispatchSemaphore?
    }
    private let lock = NSLock()
    private var items: [Item] = []
    private var calls = 0
    private var completions = 0
    var started: Int { lock.lock(); defer { lock.unlock() }; return calls }
    var finished: Int { lock.lock(); defer { lock.unlock() }; return completions }

    func enqueue(_ board: Board, gate: DispatchSemaphore? = nil) {
        lock.lock(); defer { lock.unlock() }
        items.append(Item(result: .success(board), gate: gate))
    }
    func enqueueFailure(_ message: String) {
        lock.lock(); defer { lock.unlock() }
        items.append(Item(result: .failure(CLIError.failed(message)), gate: nil))
    }
    func load() throws -> Board {
        lock.lock()
        calls += 1
        let item = items.isEmpty ? nil : items.removeFirst()
        lock.unlock()
        defer { lock.lock(); completions += 1; lock.unlock() }
        guard let item else { throw CLIError.failed("Unexpected board request") }
        if let gate = item.gate, gate.wait(timeout: .now() + 10) == .timedOut {
            throw CLIError.failed("Board gate timed out")
        }
        return try item.result.get()
    }
}
