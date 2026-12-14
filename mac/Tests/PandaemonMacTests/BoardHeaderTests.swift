import AppKit
import Combine
import SwiftUI
import XCTest
@testable import PandaemonMac

// Exercise the actual window view, including its automatic first load, rather
// than testing a second implementation of the header's formatting.
@MainActor
final class BoardHeaderTests: XCTestCase {
    private let warningPrefix = "Some cards are not shown"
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
        try await expect(window, contains: ["Entire board: 9 cards total"], missing: ["Visible child"])

        loader.enqueue(try board(cards: 1, total: "1", truncated: 0))
        store.refresh()
        try await waitUntil { store.totalCards == 1 }
        try await expect(window, contains: ["Entire board: 1 card total"], missing: [warningPrefix, "Entire board: 9 cards total"])

        loader.enqueue(try board(cards: 0, total: "0", truncated: 0))
        store.refresh()
        try await waitUntil { store.boardRead == .unconfirmed }
        try await expect(window, contains: ["Entire board: 1 card total", "Board contents unconfirmed"], missing: [warningPrefix])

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
        try await expect(window, contains: ["Some cards are not shown (4 omitted). Child progress comes from the server.", "Operation failed", "Visible child"], missing: ["Entire board:", warning])

        loader.enqueue(try board(cards: 2, total: "9", truncated: 7))
        store.refresh()
        try await waitUntil { store.totalCards == 9 && store.error == nil }
        try await expect(window, contains: ["Entire board: 9 cards total", warning], missing: ["Operation failed"])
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

    func testDelayedNormalRefreshCannotReplaceNewerRecoveryOrClearMutationError() async throws {
        let loader = BoardLoader()
        let ticks = PassthroughSubject<Date, Never>()
        loader.enqueue(try board(cards: 1, total: "1", truncated: 0))
        let (store, window) = show(loader, refreshTicks: ticks.eraseToAnyPublisher())
        defer { window.close() }
        try await waitUntil { store.totalCards == 1 }

        let release = DispatchSemaphore(value: 0)
        let releasePending = DispatchSemaphore(value: 0)
        defer { release.signal(); releasePending.signal() }
        loader.enqueue(try board(cards: 2, total: "9", truncated: 7), gate: release)
        store.refresh()
        try await waitUntil { loader.started == 2 }
        loader.enqueue(try board(cards: 1, total: "4", truncated: 3))
        store.mutate(["update"])
        try await waitUntil { store.totalCards == 4 && store.truncated == 3 }
        let recoveredLabels = ["Entire board: 4 cards total", "Some cards are not shown (3 omitted). Child progress comes from the server.", "Operation failed"]
        try await expect(window, contains: recoveredLabels)

        loader.enqueue(try board(cards: 1, total: "1", truncated: 0), gate: releasePending)
        ticks.send(Date())
        ticks.send(Date())
        release.signal()
        // The pending refresh starts only after the stale completion is handled.
        try await waitUntil { loader.started == 4 }
        XCTAssertEqual(store.cards.map(\.id), [1])
        XCTAssertEqual(store.totalCards, 4)
        XCTAssertEqual(store.truncated, 3)
        XCTAssertEqual(store.error, "Operation failed")
        try await expect(window, contains: recoveredLabels, missing: [warning, "Visible child"])

        releasePending.signal()
        try await waitUntil { store.totalCards == 1 && store.error == nil }
        await loader.drain()
        XCTAssertEqual(loader.started, 4, "Multiple ticks should coalesce into one refresh")
        try await expect(window, contains: ["Entire board: 1 card total"], missing: [warningPrefix, "Operation failed"])
    }

    func testDelayedRecoveryCannotReplaceNewerNormalRefresh() async throws {
        let loader = BoardLoader()
        loader.enqueue(try board(cards: 1, total: "1", truncated: 0))
        let (store, window) = show(loader)
        defer { window.close() }
        try await waitUntil { store.totalCards == 1 }

        let release = DispatchSemaphore(value: 0)
        defer { release.signal() }
        loader.enqueue(try board(cards: 1, total: "4", truncated: 3), gate: release)
        store.mutate(["update"])
        try await waitUntil { loader.started == 2 && store.error == "Operation failed" }
        loader.enqueue(try board(cards: 2, total: "9", truncated: 7))
        store.refresh()
        try await waitUntil { store.totalCards == 9 && store.error == nil }

        release.signal()
        await loader.drain()
        XCTAssertEqual(store.cards.map(\.id), [1, 2])
        XCTAssertEqual(store.totalCards, 9)
        XCTAssertEqual(store.truncated, 7)
        XCTAssertNil(store.error)
        try await expect(window, contains: ["Entire board: 9 cards total", warning, "Visible child"], missing: ["3 omitted", "Operation failed"])
    }

    func testFeatureProgressAppearsOnTileHeaderAndDetail() async throws {
        let loader = BoardLoader()
        let cards = [
            #"{"id":1,"parent_id":null,"title":"Root"}"#,
            #"{"id":76,"parent_id":1,"title":"Reviewed change","column":"Backlog","kind":"project","key":"feature","feature":{"id":"fixture","release":false},"completed_children":6,"total_children":6}"#,
            #"{"id":82,"parent_id":76,"title":"Verification","column":"Done","kind":"verification","key":"verify","feature":{"id":"fixture","release":false},"verification_outcome":"passed"}"#
        ] + (77...81).map { #"{"id":\#($0),"parent_id":76,"title":"Child","column":"Done"}"# }
        let json = "{\"cards\":[\(cards.joined(separator: ","))],\"truncated\":0}"
        loader.enqueue(try JSONDecoder().decode(Board.self, from: Data(json.utf8)))
        let (store, window) = show(loader)
        defer { window.close() }
        let pass = "Development verification passed"
        try await expect(window, contains: ["Reviewed change", pass]) // Backlog tile
        XCTAssertEqual(store.tree.card(76)?.column, "Backlog")
        store.open(76)
        try await expect(window, contains: ["6 of 6 children complete", pass]) // Feature board header
        // Host the detail on its own, without invoking the installed history CLI.
        store.selectedID = 76
        let detail = NSHostingView(rootView: CardDetail().environmentObject(store))
        window.contentView = detail
        try await waitUntil {
            detail.layoutSubtreeIfNeeded()
            return labels(in: detail).contains { $0.stringValue == pass && !$0.visibleRect.isEmpty }
        }
    }

    private func board(cards: Int, total: String?, truncated: Int) throws -> Board {
        let fixtures = [#"{"id":1,"parent_id":null,"title":"Root"}"#, #"{"id":2,"parent_id":1,"title":"Visible child"}"#]
        let totalField = total.map { ",\"total_cards\":\($0)" } ?? ""
        let json = "{\"cards\":[\(fixtures.prefix(cards).joined(separator: ","))],\"truncated\":\(truncated)\(totalField)}"
        return try JSONDecoder().decode(Board.self, from: Data(json.utf8))
    }

    private func show(_ loader: BoardLoader, refreshTicks: AnyPublisher<Date, Never> = Empty().eraseToAnyPublisher()) -> (Store, NSWindow) {
        _ = NSApplication.shared
        let store = Store(loadBoard: { try loader.load() }, runMutation: { _ in throw CLIError.failed("Operation failed") },
                          boardQueue: loader.queue)
        // Keep the production onAppear load, but drive refresh ticks explicitly.
        let host = NSHostingView(rootView: MainView(refreshTicks: refreshTicks).environmentObject(store))
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 1100, height: 720),
                              styleMask: [.titled, .closable], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.contentView = host
        host.layoutSubtreeIfNeeded()
        return (store, window)
    }

    private struct TimedOut: Error {}
    private func waitUntil(_ condition: () -> Bool) async throws {
        let clock = ContinuousClock()
        let deadline = clock.now + .seconds(3)
        while !condition() {
            guard clock.now < deadline else { throw TimedOut() }
            try await Task.sleep(for: .milliseconds(10))
        }
    }

    private func expect(_ window: NSWindow, contains: [String], missing: [String] = [],
                        file: StaticString = #filePath, line: UInt = #line) async throws {
        let host = try XCTUnwrap(window.contentView, file: file, line: line)
        var displayed: [String] = []
        do {
            try await waitUntil {
                host.layoutSubtreeIfNeeded()
                displayed = labels(in: host).filter { draws($0, in: host) }.map(\.stringValue)
                return contains.allSatisfy(displayed.contains)
                    && missing.allSatisfy { absent in !displayed.contains { $0.contains(absent) } }
            }
        } catch {
            XCTFail("Painted labels: \(displayed); mounted: \(labels(in: host).map(\.stringValue)); expected \(contains), absent \(missing)", file: file, line: line)
            throw error
        }
    }

    private func labels(in view: NSView) -> [BoardDisplayText.Field] {
        if let label = view as? BoardDisplayText.Field { return [label] }
        return view.subviews.flatMap(labels(in:))
    }

    // A mounted label is not necessarily visible. Require the label to paint
    // into the hosted view, measured against the same region with it hidden.
    // No screen capture, focus, OCR, or reference image is needed.
    private func draws(_ label: BoardDisplayText.Field, in host: NSView) -> Bool {
        guard !label.isHiddenOrHasHiddenAncestor, label.visibleRect.contains(label.bounds) else { return false }
        let rect = label.convert(label.bounds, to: host).integral
        guard !rect.isEmpty, host.bounds.contains(rect) else { return false }
        func pixels() -> Data? {
            guard let bitmap = host.bitmapImageRepForCachingDisplay(in: rect),
                  let bytes = bitmap.bitmapData, !bitmap.isPlanar else { return nil }
            let rowBytes = (bitmap.pixelsWide * bitmap.bitsPerPixel + 7) / 8
            // Clear the buffer before drawing; exclude any row padding from comparison.
            bytes.initialize(repeating: 0, count: bitmap.bytesPerRow * bitmap.pixelsHigh)
            host.cacheDisplay(in: rect, to: bitmap)
            var pixels = Data(capacity: rowBytes * bitmap.pixelsHigh)
            for row in 0..<bitmap.pixelsHigh {
                pixels.append(bytes.advanced(by: row * bitmap.bytesPerRow), count: rowBytes)
            }
            return pixels
        }
        guard let shown = pixels() else { return false }
        label.isHidden = true
        defer { label.isHidden = false }
        guard let hidden = pixels() else { return false }
        return shown != hidden
    }
}

// Calls happen on worker queues. Explicit gates make completion order deterministic.
private final class BoardLoader {
    private struct Item {
        let result: Result<Board, Error>
        let gate: DispatchSemaphore?
    }
    let queue = DispatchQueue(label: "BoardHeaderTests.loadBoard", attributes: .concurrent)

    func drain() async {
        // Every previously submitted load enqueues its main-thread completion
        // before leaving the worker queue. The barrier puts this check after them.
        await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
            queue.async(flags: .barrier) {
                DispatchQueue.main.async { continuation.resume() }
            }
        }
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
