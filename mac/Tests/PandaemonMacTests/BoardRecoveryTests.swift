import AppKit
import Combine
import SwiftUI
import XCTest
@testable import PandaemonMac

@MainActor
final class BoardRecoveryTests: XCTestCase {
    private let root = #"{"id":1,"parent_id":null,"title":"Root"}"#
    private let child = #"{"id":2,"parent_id":1,"title":"Visible child"}"#

    private let planning = #"{"id":4,"parent_id":2,"title":"Planning"}"#
    private let idea = #"{"id":5,"parent_id":1,"title":"Idea","column":"Ideas"}"#

    private func button(_ window: NSWindow, _ id: String) -> NSButton? {
        func find(_ view: NSView) -> NSButton? {
            if let button = view as? NSButton, button.accessibilityIdentifier() == id { return button }
            return view.subviews.lazy.compactMap(find).first
        }
        window.contentView?.layoutSubtreeIfNeeded()
        return window.contentView.flatMap(find)
    }

    private func press(_ window: NSWindow, _ id: String) async throws {
        try await wait { self.button(window, id) != nil }
        let action = try XCTUnwrap(button(window, id))
        XCTAssertTrue(action.isEnabled)
        action.performClick(nil)
    }

    private func board(_ cards: [String], _ metadata: String = #", "truncated":0"#) throws -> Board {
        try JSONDecoder().decode(Board.self, from: Data("{\"cards\":[\(cards.joined(separator: ","))]\(metadata)}".utf8))
    }

    private func wait(_ predicate: () -> Bool) async throws {
        let deadline = Date().addingTimeInterval(3)
        while !predicate() {
            guard Date() < deadline else { throw CLIError.failed("Timed out waiting for board") }
            try await Task.sleep(for: .milliseconds(10))
        }
    }

    private func show(_ loader: RecoveryLoader, _ recorder: RecoveryRecorder, ticks: PassthroughSubject<Date, Never>) -> (Store, NSWindow) {
        let store = Store(loadBoard: { try loader.load() }, runMutation: { try recorder.run($0) }, boardQueue: loader.queue)
        return (store, mount(store, ticks: ticks))
    }

    private func mount(_ store: Store, ticks: PassthroughSubject<Date, Never>) -> NSWindow {
        _ = NSApplication.shared
        let host = NSHostingView(rootView: MainView(refreshTicks: ticks.eraseToAnyPublisher()).environmentObject(store))
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 1100, height: 720), styleMask: [.titled, .closable], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.contentView = host
        host.layoutSubtreeIfNeeded()
        return window
    }

    private func labels(_ view: NSView) -> [String] {
        let own = (view as? BoardDisplayText.Field).map { [$0.stringValue] } ?? []
        return own + view.subviews.flatMap(labels)
    }

    private func has(_ window: NSWindow, _ text: String) -> Bool {
        guard let host = window.contentView else { return false }
        host.layoutSubtreeIfNeeded()
        return labels(host).contains { $0.contains(text) }
    }

    func testRealCLIAndServerThroughMountedActions() async throws {
        let env = ProcessInfo.processInfo.environment
        guard let panda = env["PANDAEMON_RECOVERY_TEST_CLI"],
              let server = env["PANDAEMON_RECOVERY_TEST_SERVER"],
              let python = env["PANDAEMON_RECOVERY_TEST_PYTHON"] else {
            throw XCTSkip("Set the real CLI, server and Python fixture executables (see mac/README.md).")
        }
        for exe in [panda, server, python] {
            XCTAssertTrue(exe.hasPrefix("/") && FileManager.default.isExecutableFile(atPath: exe))
        }
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: false, attributes: [.posixPermissions: 0o700])
        defer { try? FileManager.default.removeItem(at: folder) }
        let unused = folder.appendingPathComponent("do-not-use").path
        let cli = CLI(environment: ["PANDAEMON_CLI": panda, "PANDAEMON_HOME": unused,
                                    "PANDA_SOCKET": folder.path, "HOME": folder.path, "TMPDIR": folder.path])
        let ticks = PassthroughSubject<Date, Never>()
        let store = Store(cli: cli)
        let window = mount(store, ticks: ticks)
        defer { window.close() }
        let log = folder.appendingPathComponent("relay-requests")
        let ready = folder.appendingPathComponent("relay-ready")
        let fixture = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
            .appendingPathComponent("Fixtures/board_recovery.py")
        func startServer() async throws -> Process {
            let relay = Process()
            relay.executableURL = URL(fileURLWithPath: python)
            relay.environment = ["HOME": folder.path, "TMPDIR": folder.path]
            relay.currentDirectoryURL = folder
            relay.arguments = [fixture.path, server, folder.path]
            try relay.run()
            do {
                try await wait { !relay.isRunning || FileManager.default.fileExists(atPath: ready.path) }
                XCTAssertTrue(relay.isRunning)
                return relay
            } catch {
                if relay.isRunning { relay.terminate(); relay.waitUntilExit() }
                throw error
            }
        }
        func stop(_ relay: Process) {
            if relay.isRunning { relay.terminate(); relay.waitUntilExit() }
        }

        try await wait { store.boardFailure?.contains("supervisor is offline") == true }
        XCTAssertTrue(FileManager.default.fileExists(atPath: folder.appendingPathComponent("supervisor.lock").path))
        XCTAssertNil(button(window, "board-bootstrap"))
        XCTAssertFalse(FileManager.default.fileExists(atPath: log.path))
        let first = try await startServer()
        defer { stop(first) }
        try await press(window, "board-retry")
        try await wait { store.canBootstrap }
        XCTAssertEqual(store.totalCards, 1)
        XCTAssertEqual(store.cards.first?.title, "Pandaemon")
        XCTAssertEqual(try String(contentsOf: log, encoding: .utf8), "Board\n")
        try await press(window, "board-bootstrap")
        try await wait { store.bootstrapNotice?.contains("development graph is on the board") == true }
        XCTAssertEqual(try String(contentsOf: log, encoding: .utf8), "Board\nBootstrap\nBoard\n")
        XCTAssertTrue(store.cards.contains { $0.title == "Show completed child counts on the board" })
        XCTAssertTrue(store.cards.contains { $0.title == "Plan Pandaemon’s first self-hosted change" })
        XCTAssertTrue(store.cards.contains { $0.column == "Ideas" })
        let observed = store.cards.map(\.id)
        stop(first)
        ticks.send(Date())
        try await wait { store.boardFailure?.contains("supervisor is offline") == true }
        XCTAssertEqual(store.cards.map(\.id), observed)
        XCTAssertFalse(store.canBootstrap)

        let second = try await startServer()
        defer { stop(second) }
        try await press(window, "board-retry")
        try await wait { store.boardRead == .connected }
        XCTAssertEqual(store.cards.map(\.id), observed)
        XCTAssertEqual(try String(contentsOf: log, encoding: .utf8), "Board\nBootstrap\nBoard\nBoard\n")
        XCTAssertFalse(FileManager.default.fileExists(atPath: unused))
    }

    func testOfflineRetryRootBootstrapAndRefreshFailure() async throws {
        let loader = RecoveryLoader(), recorder = RecoveryRecorder(), ticks = PassthroughSubject<Date, Never>()
        let initial = DispatchSemaphore(value: 0)
        defer { initial.signal() }
        loader.enqueue(.failure(CLIError.failed("supervisor is offline")), gate: initial)
        let (store, window) = show(loader, recorder, ticks: ticks)
        defer { window.close() }
        try await wait { loader.started == 1 }
        XCTAssertEqual(store.boardRead, .waiting)
        XCTAssertFalse(store.canBootstrap)
        store.bootstrap()
        XCTAssertTrue(recorder.calls.isEmpty)
        initial.signal()
        try await wait { store.boardRead == .failed("supervisor is offline") }
        try await wait { self.has(window, "Could not connect to or read") && self.has(window, "supervisor is offline") }
        XCTAssertFalse(store.canBootstrap)
        try await wait { self.has(window, "Start or reconnect the existing Pandaemon service for this same home") }
        store.bootstrap()
        XCTAssertNil(button(window, "board-bootstrap"))
        XCTAssertTrue(recorder.calls.isEmpty)

        loader.enqueue(.success(try board([root])))
        try await press(window, "board-retry")
        try await wait { store.canBootstrap }
        XCTAssertEqual(loader.started, 2)
        XCTAssertEqual(store.currentID, 1)
        try await wait { self.has(window, "Connected — only the built-in root") && self.has(window, "does not start the service") }
        loader.enqueue(.success(try board([root, child, planning, idea])))
        try await press(window, "board-bootstrap")
        store.bootstrap()
        try await wait { store.cards.count == 4 && store.bootstrapNotice?.contains("development graph is on the board") == true }
        XCTAssertEqual(recorder.calls, [["bootstrap"]])
        XCTAssertEqual(loader.started, 3)
        XCTAssertFalse(store.canBootstrap)

        loader.enqueue(.failure(CLIError.failed("supervisor is offline")))
        ticks.send(Date())
        try await wait { store.boardFailure == "supervisor is offline" }
        XCTAssertEqual(store.cards.map(\.id), [1, 2, 4, 5])
        try await wait { self.has(window, "last loaded board") && self.has(window, "Visible child") }
        store.dismissError()
        XCTAssertFalse(store.canBootstrap)
        loader.enqueue(.success(try board([root, #"{"id":3,"parent_id":1,"title":"New child"}"#])))
        store.refresh()
        try await wait { store.cards.last?.id == 3 }
        XCTAssertNil(store.boardFailure)
    }

    func testRecoveryToPopulatedAndRevokedSetupPermission() async throws {
        let loader = RecoveryLoader(), recorder = RecoveryRecorder(), ticks = PassthroughSubject<Date, Never>()
        loader.enqueue(.failure(CLIError.failed("supervisor is offline")))
        let (store, window) = show(loader, recorder, ticks: ticks)
        defer { window.close() }
        try await wait { store.boardFailure != nil }
        loader.enqueue(.success(try board([root, child])))
        store.refresh()
        try await wait { store.cards.count == 2 }
        XCTAssertFalse(store.canBootstrap)
        loader.enqueue(.success(try board([root])))
        store.refresh()
        try await wait { store.canBootstrap }
        loader.enqueue(.failure(CLIError.failed("lost connection")))
        store.refresh()
        XCTAssertFalse(store.canBootstrap)
        try await wait { store.boardFailure == "lost connection" }
        store.dismissError()
        store.bootstrap()
        XCTAssertFalse(store.canBootstrap)
        XCTAssertTrue(recorder.calls.isEmpty)
    }

    func testAmbiguousAndMalformedSnapshotsNeverAuthorizeBootstrap() async throws {
        let cases: [([String], String)] = [
            ([], #", "truncated":0"#), ([root], ""), ([root], #", "truncated":null, "total_cards":null"#),
            ([root], #", "truncated":1"#), ([#"{"id":1,"title":"Root"}"#], #", "truncated":0"#),
            ([#"{"id":2,"parent_id":null,"title":"Other"}"#], #", "truncated":0"#),
            ([root], #", "total_cards":2"#), ([root, child], "")
        ]
        for (cards, metadata) in cases {
            let loader = RecoveryLoader(), recorder = RecoveryRecorder(), ticks = PassthroughSubject<Date, Never>()
            loader.enqueue(.success(try board(cards, metadata)))
            let (store, window) = show(loader, recorder, ticks: ticks)
            try await wait { loader.started == 1 && store.boardRead != .waiting }
            XCTAssertFalse(store.canBootstrap, "\(cards) \(metadata)")
            store.bootstrap()
            XCTAssertTrue(recorder.calls.isEmpty)
            window.close()
        }
        for metadata in [#", "truncated":-1"#, #", "total_cards":0"#, #", "truncated":0, "total_cards":2"#, #", "returned_cards":2"#] {
            XCTAssertThrowsError(try board([root], metadata))
        }
        XCTAssertThrowsError(try board([root, root]))
        XCTAssertThrowsError(try JSONDecoder().decode(Board.self, from: Data("not json".utf8)))
    }

    func testQueuedRetryRevokesOldResultAndRunsFreshRead() async throws {
        let loader = RecoveryLoader(), recorder = RecoveryRecorder(), ticks = PassthroughSubject<Date, Never>()
        let gate = DispatchSemaphore(value: 0)
        defer { gate.signal() }
        loader.enqueue(.success(try board([root])), gate: gate)
        loader.enqueue(.failure(CLIError.failed("newer failure")))
        let (store, window) = show(loader, recorder, ticks: ticks)
        defer { window.close() }
        try await wait { loader.started == 1 }
        store.refresh()
        XCTAssertFalse(store.canBootstrap)
        gate.signal()
        try await wait { store.boardFailure == "newer failure" }
        XCTAssertEqual(loader.started, 2)
        XCTAssertFalse(store.canBootstrap)
        store.bootstrap()
        XCTAssertTrue(recorder.calls.isEmpty)
    }

    func testQueuedRetryDiscardsStaleFailureAndPublishesNewerRoot() async throws {
        let loader = RecoveryLoader(), recorder = RecoveryRecorder(), ticks = PassthroughSubject<Date, Never>()
        let gate = DispatchSemaphore(value: 0)
        defer { gate.signal() }
        loader.enqueue(.failure(CLIError.failed("old failure")), gate: gate)
        loader.enqueue(.success(try board([root])))
        let (store, window) = show(loader, recorder, ticks: ticks)
        defer { window.close() }
        try await wait { loader.started == 1 }
        store.refresh()
        gate.signal()
        try await wait { store.canBootstrap }
        XCTAssertEqual(loader.started, 2)
        XCTAssertNil(store.boardFailure)
        XCTAssertEqual(store.boardRead, .uninitialized)
        XCTAssertFalse(has(window, "old failure"))
    }

    func testCLIReadFailuresRemainActionableInProductionPresentation() async throws {
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: folder) }
        let executable = folder.appendingPathComponent("panda")
        for (script, expected) in [
            ("#!/bin/sh\necho 'supervisor is offline' >&2\nexit 1\n", "supervisor is offline"),
            ("#!/bin/sh\necho 'permission denied' >&2\nexit 1\n", "permission denied"),
            ("#!/bin/sh\nprintf 'not-json'\n", "Could not read the board response")
        ] {
            try script.write(to: executable, atomically: true, encoding: .utf8)
            try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: executable.path)
            let cli = CLI(environment: ["PANDAEMON_CLI": executable.path])
            let loader = RecoveryLoader(), recorder = RecoveryRecorder(), ticks = PassthroughSubject<Date, Never>()
            loader.enqueue(Result { try cli.board() })
            let (store, window) = show(loader, recorder, ticks: ticks)
            try await wait { store.boardFailure != nil }
            try await wait { self.has(window, expected) && self.has(window, "Could not connect to or read") }
            XCTAssertFalse(store.canBootstrap)
            store.bootstrap()
            XCTAssertTrue(recorder.calls.isEmpty)
            window.close()
        }
        let missing = CLI(environment: ["PANDAEMON_CLI": folder.appendingPathComponent("missing").path])
        let loader = RecoveryLoader(), recorder = RecoveryRecorder(), ticks = PassthroughSubject<Date, Never>()
        loader.enqueue(Result { try missing.board() })
        let (store, window) = show(loader, recorder, ticks: ticks)
        defer { window.close() }
        try await wait { store.boardFailure != nil }
        try await wait { self.has(window, "CLI is unavailable") }
        XCTAssertFalse(store.canBootstrap)
    }

    func testAmbiguousReadRetainsPopulatedBoard() async throws {
        let loader = RecoveryLoader(), recorder = RecoveryRecorder(), ticks = PassthroughSubject<Date, Never>()
        loader.enqueue(.success(try board([root, child])))
        let (store, window) = show(loader, recorder, ticks: ticks)
        defer { window.close() }
        try await wait { store.cards.count == 2 }
        loader.enqueue(.success(try board([root], #", "truncated":2"#)))
        store.refresh()
        try await wait { if case .unconfirmed = store.boardRead { return true }; return false }
        XCTAssertEqual(store.cards.map(\.id), [1, 2])
        XCTAssertFalse(store.canBootstrap)
        try await wait { self.has(window, "last loaded board") && self.has(window, "Visible child") }
    }

    func testReadDuringBootstrapCannotLeaveOldPermission() async throws {
        let loader = RecoveryLoader(), recorder = RecoveryRecorder(), ticks = PassthroughSubject<Date, Never>()
        let gate = DispatchSemaphore(value: 0)
        recorder.gate = gate
        defer { gate.signal() }
        loader.enqueue(.success(try board([root])))
        let (store, window) = show(loader, recorder, ticks: ticks)
        defer { window.close() }
        try await wait { store.canBootstrap }
        store.bootstrap()
        try await wait { recorder.calls.count == 1 }
        loader.enqueue(.success(try board([root, child])))
        store.refresh()
        try await wait { store.cards.count == 2 }
        XCTAssertFalse(store.canBootstrap)
        loader.enqueue(.success(try board([root, child])))
        gate.signal()
        try await wait { loader.started == 3 && !store.busy }
        XCTAssertEqual(store.cards.map(\.id), [1, 2])
        XCTAssertFalse(store.canBootstrap)
        XCTAssertEqual(recorder.calls, [["bootstrap"]])
    }

    func testMalformedBootstrapReceiptIsNotSuccess() async throws {
        let loader = RecoveryLoader(), ticks = PassthroughSubject<Date, Never>()
        loader.enqueue(.success(try board([root])))
        let store = Store(loadBoard: { try loader.load() }, runMutation: { _ in Data("{}".utf8) }, boardQueue: loader.queue)
        let window = mount(store, ticks: ticks)
        defer { window.close() }
        try await wait { store.canBootstrap }
        loader.enqueue(.success(try board([root, child])))
        try await press(window, "board-bootstrap")
        try await wait { store.boardRead == .connected && self.has(window, "Could not read the Bootstrap receipt") }
        XCTAssertEqual(store.cards.map(\.id), [1, 2])
        XCTAssertFalse(store.canBootstrap)
        XCTAssertFalse(has(window, "Bootstrap completed"))
    }

    func testUncertainBootstrapCannotBeReplayedByDismissal() async throws {
        let loader = RecoveryLoader(), recorder = RecoveryRecorder(), ticks = PassthroughSubject<Date, Never>()
        recorder.failure = CLIError.failed("transport lost")
        loader.enqueue(.success(try board([root])))
        let (store, window) = show(loader, recorder, ticks: ticks)
        defer { window.close() }
        try await wait { store.canBootstrap }
        loader.enqueue(.success(try board([root])))
        store.bootstrap()
        try await wait { store.bootstrapNotice?.contains("outcome is unknown") == true && loader.started == 2 && !store.busy }
        store.dismissError()
        store.bootstrap()
        XCTAssertEqual(recorder.calls, [["bootstrap"]])
        XCTAssertFalse(store.canBootstrap)
        XCTAssertTrue(store.bootstrapNotice?.contains("transport lost") == true)
    }
}

private final class RecoveryLoader {
    private struct Item { let result: Result<Board, Error>; let gate: DispatchSemaphore? }
    let queue = DispatchQueue(label: "BoardRecoveryTests.loader", attributes: .concurrent)
    private let lock = NSLock()
    private var items: [Item] = []
    private var count = 0
    var started: Int { lock.lock(); defer { lock.unlock() }; return count }
    func enqueue(_ result: Result<Board, Error>, gate: DispatchSemaphore? = nil) {
        lock.lock(); defer { lock.unlock() }; items.append(Item(result: result, gate: gate))
    }
    func load() throws -> Board {
        lock.lock(); count += 1; let item = items.isEmpty ? nil : items.removeFirst(); lock.unlock()
        guard let item else { throw CLIError.failed("Unexpected read") }
        if let gate = item.gate, gate.wait(timeout: .now() + 5) == .timedOut { throw CLIError.failed("Read timed out") }
        return try item.result.get()
    }
}

private final class RecoveryRecorder {
    private let lock = NSLock()
    private var recorded: [[String]] = []
    var failure: Error?
    var gate: DispatchSemaphore?
    var calls: [[String]] { lock.lock(); defer { lock.unlock() }; return recorded }
    func run(_ args: [String]) throws -> Data {
        lock.lock()
        recorded.append(args)
        let gate = gate, failure = failure
        lock.unlock()
        if let gate, gate.wait(timeout: .now() + 5) == .timedOut { throw CLIError.failed("Mutation timed out") }
        if let failure { throw failure }
        return Data(#"{"feature":2,"planning":4,"ideas":[5]}"#.utf8)
    }
}
