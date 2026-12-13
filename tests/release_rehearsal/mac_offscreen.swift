import AppKit
import Combine
import SwiftUI
@testable import PandaemonMac

@main
struct SelfBuildRehearsal {
    private struct Expected: Decodable {
        struct Citation: Decodable {
            let card_id: Int
            let product_id: Int
            let revision: Int
        }
        struct Receipt: Decodable {
            let id: String
            let reason: String?
        }
        let feature: Int
        let citations: [Citation]
        let failure: Receipt
        let success: Receipt
        let historical_cases: [HistoricalCase]

        struct HistoricalCase: Decodable {
            struct Contribution: Decodable {
                let completed: Bool
                let committed: Bool
                var text: String { "\(completed ? 1 : 0) completed, \(committed ? 1 : 0) committed" }
            }
            let lineage: [Int]
            let column: String
            let expected: Contribution
            let observed: Contribution

            var labels: [String] {
                let path = lineage.map { "#\($0)" }.joined(separator: " → ")
                return ["Fixture path (parent to subject): \(path)", "Fixture subject column: \(column)",
                        "Expected contribution: \(expected.text)", "Observed contribution: \(observed.text)"]
            }
        }
    }

    static func main() async {
        do {
            try await SelfBuildRehearsal().run()
            print("Mac offscreen proof passed")
        } catch {
            FileHandle.standardError.write(Data("Mac offscreen proof failed: \(error)\n".utf8))
            exit(1)
        }
    }

    @MainActor
    private func run() async throws {
        let path = try require(ProcessInfo.processInfo.environment["PANDA_REHEARSAL_INPUTS"], "No isolated inputs")
        let inputs = URL(fileURLWithPath: path, isDirectory: true)
        let home = try require(ProcessInfo.processInfo.environment["PANDAEMON_HOME"])
        func data(_ name: String) throws -> Data {
            try Data(contentsOf: inputs.appendingPathComponent("\(name).json"))
        }
        func raw(_ name: String) throws -> String { String(decoding: try data(name), as: UTF8.self) }
        let expected = try JSONDecoder().decode(Expected.self, from: data("expected"))
        let reason = try require(expected.failure.reason)
        let failed = "Deployment: \(expected.failure.id) · failed"
        let confirmed = "Deployment: \(expected.success.id) · confirmed"
        let diagnostic = "Reason: \(reason)"
        _ = NSApplication.shared

        for (phase, root, feature, staleRoot) in [("before", 8, "8 of 10", 1), ("rollback", 8, "8 of 10", 1), ("after", 1, "9 of 9", 8)] {
            let board = try JSONDecoder().decode(Board.self, from: data(phase))
            let store = Store(loadBoard: { board }, runMutation: { _ in
                throw CLIError.failed("The offscreen rehearsal must not mutate the board")
            })
            let window = host(MainView(refreshTicks: Empty().eraseToAnyPublisher()).environmentObject(store))
            defer { window.close() }
            try await expect(window, ["0 of \(root) children complete"], missing: ["0 of \(staleRoot) children complete"])
            // Navigate without pointer events or loading live card details.
            store.open(expected.feature)
            try await expect(window, ["\(feature) children complete"])
        }

        let answer = host(AnswerView(raw: try raw("answer")).padding(16), height: 1400)
        defer { answer.close() }
        // Expected addresses come from the independently checked published products,
        // not the view's citation parser or the answer payload being displayed.
        let addresses = expected.citations.map { "Card #\($0.card_id) · product \($0.product_id) · revision \($0.revision)" }
        guard addresses.count == 5, Set(addresses).count == 5 else { throw ProofFailure("Expected five distinct citations") }
        // These labels come from independently captured fixture replies, not
        // the trace or the production presentation model under test.
        guard expected.historical_cases.map(\.column) == ["Ideas", "Done"] else {
            throw ProofFailure("Expected the isolated Ideas and Done cases")
        }
        try await expect(answer, addresses + expected.historical_cases.flatMap(\.labels),
                         containing: ["cannot establish why a particular descendant counted",
                                      "excluded because it was in Ideas",
                                      "included in both counts because it was a direct Done child"])

        for phase in ["rollback-history", "promoted-history"] {
            let history = host(HistoryView(raw: try raw(phase), home: home).padding(16), height: 1800)
            defer { history.close() }
            let promoted = phase == "promoted-history"
            try await expect(history, promoted ? [confirmed, failed, diagnostic] : [failed, diagnostic],
                             missing: promoted ? [] : [confirmed])
        }

        // Host the same production sheet body directly, using the reference parsed
        // from the retained event in post-promotion history and the actual sandbox log.
        let promoted = JSONSnapshot(try raw("promoted-history"))
        let receipt = try require(promoted.array("events").compactMap(ReleaseReceipt.init(event:))
            .first { $0.deployment == expected.failure.id })
        let reference = try require(receipt.log)
        let preview = host(ReleaseLogPreview(deployment: receipt.deployment, reference: reference, home: home))
        defer { preview.close() }
        try await expect(preview, [], containing: [reason])
    }

    @MainActor
    private func host<V: View>(_ root: V, height: CGFloat = 720) -> NSWindow {
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 1100, height: height),
                              styleMask: [.titled, .closable], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.contentView = NSHostingView(rootView: root)
        return window // Deliberately never ordered on screen.
    }

    @MainActor
    private func expect(_ window: NSWindow, _ exact: [String], containing: [String] = [], missing: [String] = [],
                        line: UInt = #line) async throws {
        let host = try require(window.contentView, "No hosted view")
        let deadline = ContinuousClock().now + .seconds(5)
        repeat {
            host.layoutSubtreeIfNeeded()
            let fields = labels(in: host)
            func paints(where matches: (String) -> Bool) -> Bool {
                fields.contains { matches($0.stringValue) && draws($0, in: host) }
            }
            if exact.allSatisfy({ text in paints { $0 == text } }),
               containing.allSatisfy({ text in paints { $0.contains(text) } }),
               missing.allSatisfy({ text in !paints { $0 == text } }) { return }
            try await Task.sleep(for: .milliseconds(20))
        } while ContinuousClock().now < deadline
        throw ProofFailure("Line \(line): expected painted: \(exact), containing: \(containing), missing: \(missing); mounted: \(labels(in: host).map { "\(String($0.stringValue.prefix(400))) bounds=\($0.bounds) visible=\($0.visibleRect)" })")
    }

    private struct ProofFailure: Error, CustomStringConvertible {
        let description: String
        init(_ message: String) { description = message }
    }

    private func require<T>(_ value: T?, _ message: String = "Missing rehearsal evidence") throws -> T {
        guard let value else { throw ProofFailure(message) }
        return value
    }

    private func labels(in view: NSView) -> [BoardDisplayText.Field] {
        if let label = view as? BoardDisplayText.Field { return [label] }
        return view.subviews.flatMap(labels(in:))
    }

    // Require a visible AppKit field to change rendered pixels in its own region.
    // Checking stringValue alone would pass for hidden or clipped content.
    private func draws(_ label: BoardDisplayText.Field, in host: NSView) -> Bool {
        let bounds = label.bounds
        // AppKit scroll clips can inset the text field's outer edge by two
        // points; require the field's interior to be in the hosted viewport.
        guard !bounds.isEmpty, !label.isHiddenOrHasHiddenAncestor,
              label.visibleRect.insetBy(dx: -2, dy: -2).contains(bounds),
              host.bounds.insetBy(dx: -1, dy: -1).contains(label.convert(bounds, to: host)),
              let bitmap = label.bitmapImageRepForCachingDisplay(in: bounds),
              let bytes = bitmap.bitmapData, !bitmap.isPlanar else { return false }
        let rowBytes = (bitmap.pixelsWide * bitmap.bitsPerPixel + 7) / 8
        func pixels() -> Data {
            bytes.initialize(repeating: 0, count: bitmap.bytesPerRow * bitmap.pixelsHigh)
            label.cacheDisplay(in: bounds, to: bitmap)
            var data = Data()
            for row in 0..<bitmap.pixelsHigh {
                data.append(bytes.advanced(by: row * bitmap.bytesPerRow), count: rowBytes)
            }
            return data
        }
        let shown = pixels()
        let text = label.stringValue
        label.stringValue = ""
        defer { label.stringValue = text }
        return shown != pixels()
    }
}
