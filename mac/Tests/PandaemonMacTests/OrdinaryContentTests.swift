import AppKit
import SwiftUI
import XCTest
@testable import PandaemonMac

// This fixture implements revision-checked server state independently of the
// editor. Every board read is encoded and decoded through the real Board type.
private final class ContentServer {
    private let lock = NSLock()
    private var records: [[String: Any]] = [["id": 1, "title": "Root", "revision": 1]]
    private(set) var calls: [[String]] = []
    var failMutation = false
    var failRead = false
    var gate: DispatchSemaphore?
    private var legacy = false
    private var dropContent = false
    func compatibility(legacy: Bool = false, dropContent: Bool = false) {
        lock.lock(); defer { lock.unlock() }
        self.legacy = legacy; self.dropContent = dropContent
    }


    func board() throws -> Board {
        lock.lock(); defer { lock.unlock() }
        if failRead { throw CLIError.failed("fixture refresh failed") }
        return try JSONDecoder().decode(Board.self, from: JSONSerialization.data(withJSONObject: ["cards": records]))
    }
    func updateExternally(_ id: Int, description: String, checks: [String]) {
        lock.lock(); defer { lock.unlock() }
        let index = records.firstIndex { $0["id"] as? Int == id }!
        records[index]["ordinary_content"] = ["description": description, "acceptance_checks": checks]
        records[index]["revision"] = (records[index]["revision"] as! Int) + 1
    }
    func setFailures(mutation: Bool = false, read: Bool = false) {
        lock.lock(); defer { lock.unlock() }
        failMutation = mutation; failRead = read
    }
    func captured() -> [[String]] { lock.lock(); defer { lock.unlock() }; return calls }
    func setGate(_ value: DispatchSemaphore?) { lock.lock(); defer { lock.unlock() }; gate = value }
    func run(_ args: [String]) throws -> Data {
        lock.lock()
        calls.append(args)
        let wait = gate
        lock.unlock()
        wait?.wait()
        lock.lock(); defer { lock.unlock() }
        if failMutation { throw CLIError.failed("fixture mutation failed") }
        func option(_ name: String) -> String? {
            if let arg = args.first(where: { $0.hasPrefix(name + "=") }) { return String(arg.dropFirst(name.count + 1)) }
            guard let index = args.firstIndex(of: name), index + 1 < args.count else { return nil }
            return args[index + 1]
        }
        let writesContent = args.contains { $0.hasPrefix("--description=") || $0.hasPrefix("--acceptance-check=") || $0.hasPrefix("--clear-") }
        if legacy && writesContent { throw CLIError.failed("unsupported ordinary content operation (old server)") }
        let index: Int
        if args[0] == "add" {
            let id = (records.compactMap { $0["id"] as? Int }.max() ?? 0) + 1
            records.append(["id": id, "parent_id": Int(args[1])!, "title": option("--title")!, "column": option("--column")!, "revision": 1])
            index = records.count - 1
        } else {
            index = records.firstIndex { $0["id"] as? Int == Int(args[1]) }!
            guard Int(option("--revision")!) == records[index]["revision"] as? Int else { throw CLIError.failed("stale revision") }
            records[index]["revision"] = (records[index]["revision"] as! Int) + 1
            if let title = option("--title") { records[index]["title"] = title }
        }
        var content = records[index]["ordinary_content"] as? [String: Any] ?? ["description": "", "acceptance_checks": [String]()]
        if let desc = option("--description") { content["description"] = desc }
        if args.contains("--clear-description") { content["description"] = "" }
        let prefix = "--acceptance-check="
        let checks = args.filter { $0.hasPrefix(prefix) }.map { String($0.dropFirst(prefix.count)) }
        if !checks.isEmpty { content["acceptance_checks"] = checks }
        if args.contains("--clear-acceptance-checks") { content["acceptance_checks"] = [String]() }
        if legacy && args[0] == "add" { return try JSONSerialization.data(withJSONObject: records[index]) }
        if writesContent && !dropContent { records[index]["ordinary_content"] = content }
        return try JSONSerialization.data(withJSONObject: ["id": records[index]["id"]!, "revision": records[index]["revision"]!])
    }
}

@MainActor
final class OrdinaryContentTests: XCTestCase {
    private func wait(_ condition: @escaping () -> Bool, file: StaticString = #filePath, line: UInt = #line) async throws {
        for _ in 0..<300 {
            if condition() { return }
            try await Task.sleep(nanoseconds: 10_000_000)
        }
        XCTFail("Timed out", file: file, line: line)
        throw CLIError.failed("Timed out")
    }
    private func store(_ server: ContentServer) -> Store {
        Store(loadBoard: { try server.board() }, runMutation: { try server.run($0) }, readHistory: { _ in "{}" })
    }
    private func card(_ server: ContentServer, _ id: Int) throws -> Card {
        try XCTUnwrap(server.board().cards.first { $0.id == id })
    }
    private func add(_ store: Store, description: String, checks: [String]) async throws -> Int {
        let draft = AddDraft(parent: 1)
        draft.title = " Title "; draft.column = "ideas"
        draft.description = description; draft.rows = checks.map(CheckRow.init)
        store.addContent(draft)
        try await wait { draft.completed || draft.needsInspection }
        XCTAssertTrue(draft.completed, draft.notice ?? "Add did not complete")
        let id = try XCTUnwrap(draft.receipt).id
        try await wait { store.cards.contains { $0.id == id } }
        return id
    }

    func testAddAndEditRoundTripWithDistinctOrderedRowsAndRefreshReopen() async throws {
        let server = ContentServer()
        let actual = self.store(server)
        let initial = "  first\n\nlast \n"
        let original = [" same ", "", " same ", "-dash\nline"]
        let id = try await add(actual, description: initial, checks: original)
        let args = try XCTUnwrap(server.captured().first)
        XCTAssertEqual(args, ["add", "1", "--title=Title", "--actor", "Sera", "--column", "ideas", "--description=\(initial)"] + original.map { "--acceptance-check=\($0)" })
        actual.select(id)
        XCTAssertEqual(actual.contentDrafts[id]?.description, initial)
        XCTAssertEqual(actual.contentDrafts[id]?.checks, original)
        let changed = "\n  edited\n \n"
        let checks = ["", "duplicate", "duplicate", ""]
        actual.editContent(id) { $0.description = changed; $0.rows = checks.map(CheckRow.init) }
        actual.saveContent(id)
        try await wait { actual.contentDrafts[id]?.notice == "Saved; showing refreshed board content." }
        let update = try XCTUnwrap(server.captured().last)
        XCTAssertEqual(update, ["update", String(id), "--revision", "1", "--actor", "Sera", "--description=\(changed)"] + checks.map { "--acceptance-check=\($0)" })
        actual.selectedID = nil
        actual.refresh()
        try await wait { actual.cards.first(where: { $0.id == id })?.revision == 2 }
        actual.select(id)
        XCTAssertEqual(actual.selected?.title, "Title")
        XCTAssertEqual(actual.selected?.description, changed)
        XCTAssertEqual(actual.selected?.acceptanceChecks, checks)
        XCTAssertEqual(actual.contentDrafts[id]?.checks, checks)
    }

    func testIndependentAndCombinedClearsAndOneEmptyCheck() async throws {
        let server = ContentServer(), store = self.store(server)
        let id = try await add(store, description: "original", checks: ["a", "a", ""])
        store.select(id)
        store.editContent(id) { $0.description = "" }
        store.saveContent(id)
        try await wait { store.contentDrafts[id]?.revision == 2 }
        XCTAssertEqual(server.captured().last, ["update", String(id), "--revision", "1", "--actor", "Sera", "--clear-description"])
        XCTAssertEqual(try card(server, id).acceptanceChecks, ["a", "a", ""])
        store.editContent(id) { $0.description = "again" }
        store.saveContent(id)
        try await wait { store.contentDrafts[id]?.revision == 3 }
        store.editContent(id) { $0.rows = [] }
        store.saveContent(id)
        try await wait { store.contentDrafts[id]?.revision == 4 }
        XCTAssertEqual(server.captured().last, ["update", String(id), "--revision", "3", "--actor", "Sera", "--clear-acceptance-checks"])
        XCTAssertEqual(try card(server, id).description, "again")
        XCTAssertEqual(try card(server, id).acceptanceChecks, [])
        store.editContent(id) { $0.rows = [CheckRow("")] }
        store.saveContent(id)
        try await wait { store.contentDrafts[id]?.revision == 5 }
        XCTAssertEqual(try card(server, id).acceptanceChecks, [""])
        XCTAssertTrue(server.captured().last!.contains("--acceptance-check="))
        store.editContent(id) { $0.description = ""; $0.rows = [] }
        store.saveContent(id)
        try await wait { store.contentDrafts[id]?.revision == 6 }
        let args = try XCTUnwrap(server.captured().last)
        XCTAssertTrue(args.contains("--clear-description")); XCTAssertTrue(args.contains("--clear-acceptance-checks"))
        XCTAssertFalse(args.contains { $0.hasPrefix("--title") })
        XCTAssertEqual(try card(server, id).title, "Title")
        XCTAssertEqual(try card(server, id).description, "")
        XCTAssertEqual(try card(server, id).acceptanceChecks, [])
    }

    func testOlderResponsesAndMetadataNeverBecomeOrdinaryContent() throws {
        for content in ["", ",\"ordinary_content\":null", ",\"ordinary_content\":{}", ",\"ordinary_content\":{\"description\":null,\"acceptance_checks\":null}"] {
            let json = "{\"id\":7,\"title\":\"old\",\"description\":\"job metadata\",\"feature\":{\"id\":\"feature\"}\(content)}"
            let card = try JSONDecoder().decode(Card.self, from: Data(json.utf8))
            XCTAssertEqual(card.description, ""); XCTAssertEqual(card.acceptanceChecks, [])
            var draft = ContentDraft(card)
            draft.description = "edited"
            XCTAssertEqual(draft.updateArguments(), ["update", "7", "--revision", "1", "--actor", "Sera", "--description=edited"])
            draft = ContentDraft(card); draft.rows = [CheckRow("")]
            XCTAssertEqual(draft.updateArguments(), ["update", "7", "--revision", "1", "--actor", "Sera", "--acceptance-check="])
        }
        for content in ["{\"description\":12}", "{\"acceptance_checks\":[1]}"] {
            XCTAssertThrowsError(try JSONDecoder().decode(Card.self, from: Data("{\"id\":1,\"title\":\"bad\",\"ordinary_content\":\(content)}".utf8)))
        }
        let missingOne = #"{"id":7,"title":"old","ordinary_content":{"acceptance_checks":["a"]}}"#
        let card = try JSONDecoder().decode(Card.self, from: Data(missingOne.utf8))
        XCTAssertEqual(card.acceptanceChecks, ["a"])
        var draft = ContentDraft(card)
        draft.description = "new"
        XCTAssertEqual(draft.updateArguments(), ["update", "7", "--revision", "1", "--actor", "Sera", "--description=new"])
        let missingChecks = #"{"id":7,"title":"old","ordinary_content":{"description":"keep"}}"#
        let other = try JSONDecoder().decode(Card.self, from: Data(missingChecks.utf8))
        draft = ContentDraft(other); draft.rows = [CheckRow("x")]
        XCTAssertEqual(draft.updateArguments(), ["update", "7", "--revision", "1", "--actor", "Sera", "--acceptance-check=x"])
    }

    func testStaleFailureRetainsDraftAndRequiresDeliberateReapply() async throws {
        let server = ContentServer(), store = self.store(server)
        let id = try await add(store, description: "base", checks: ["old"])
        store.select(id)
        store.editContent(id) { $0.description = "my draft" }
        server.updateExternally(id, description: "other", checks: ["new"])
        store.saveContent(id)
        try await wait { store.contentDrafts[id]?.currentAvailable == true }
        XCTAssertEqual(server.captured().count, 2)
        XCTAssertEqual(store.contentDrafts[id]?.description, "my draft")
        XCTAssertEqual(store.cards.first { $0.id == id }?.revision, 2)
        XCTAssertTrue(store.error?.contains("stale revision") == true)
        store.saveContent(id)
        XCTAssertEqual(server.captured().count, 2)
        store.refresh()
        try await wait { store.cards.first { $0.id == id }?.revision == 2 && !store.loading }
        XCTAssertTrue(store.error?.contains("stale revision") == true)
        store.reapplyContent(id)
        XCTAssertEqual(store.contentDrafts[id]?.checks, ["new"])
        store.saveContent(id)
        try await wait { store.contentDrafts[id]?.revision == 3 }
        XCTAssertEqual(try card(server, id).description, "my draft")
        XCTAssertEqual(try card(server, id).acceptanceChecks, ["new"])
        XCTAssertEqual(server.captured().last, ["update", String(id), "--revision", "2", "--actor", "Sera", "--description=my draft"])
    }

    func testFailuresSelectionAndDirtyRefreshDoNotDiscardDrafts() async throws {
        let server = ContentServer(), store = self.store(server)
        let a = try await add(store, description: "a", checks: [])
        let b = try await add(store, description: "b", checks: [])
        store.select(a)
        store.editContent(a) { $0.description = "draft a" }
        server.updateExternally(a, description: "current a", checks: ["other"])
        store.refresh()
        try await wait { store.contentDrafts[a]?.needsReview == true }
        XCTAssertEqual(store.contentDrafts[a]?.description, "draft a")
        store.select(b)
        store.editContent(b) { $0.description = "draft b" }
        server.setFailures(mutation: true, read: true)
        store.saveContent(b)
        store.select(a)
        try await wait { store.contentDrafts[b]?.refreshError?.contains("Refresh failed") == true }
        XCTAssertEqual(store.selectedID, a)
        XCTAssertEqual(store.contentDrafts[b]?.description, "draft b")
        XCTAssertEqual(store.contentDrafts[a]?.description, "draft a")
        XCTAssertTrue(store.contentDrafts[b]?.needsReview == true)
        XCTAssertTrue(store.contentDrafts[b]?.currentAvailable == false)
        server.setFailures()
        store.refresh()
        try await wait { store.contentDrafts[b]?.currentAvailable == true }
        XCTAssertTrue(store.error?.contains("fixture mutation failed") == true)
    }

    func testAddFailureDoesNotCallSuccessOrRetryAndSurfacesRefreshFailure() async throws {
        let server = ContentServer(), store = self.store(server)
        server.setFailures(mutation: true, read: true)
        let draft = AddDraft(parent: 1)
        draft.title = "Title"; draft.description = "draft\ntext"; draft.rows = [CheckRow(""), CheckRow("x")]
        store.addContent(draft)
        try await wait { draft.needsInspection && store.error?.contains("Refresh failed") == true }
        XCTAssertFalse(draft.completed)
        XCTAssertNil(draft.receipt)
        XCTAssertEqual(draft.description, "draft\ntext")
        XCTAssertEqual(draft.checks, ["", "x"])
        store.addContent(draft)
        XCTAssertEqual(server.captured().count, 1)
        XCTAssertTrue(store.error?.contains("fixture mutation failed") == true)
    }

    func testConfirmedSaveWithUnavailableRefreshKeepsDraftUntilLaterRead() async throws {
        let server = ContentServer(), store = self.store(server)
        let id = try await add(store, description: "before", checks: [])
        store.select(id)
        store.editContent(id) { $0.description = "after" }
        server.setFailures(read: true)
        store.saveContent(id)
        try await wait { store.contentDrafts[id]?.refreshError?.contains("Refresh failed") == true }
        XCTAssertEqual(store.contentDrafts[id]?.description, "after")
        XCTAssertTrue(store.contentDrafts[id]?.needsReview == true)
        XCTAssertFalse(store.contentDrafts[id]?.currentAvailable ?? true)
        server.setFailures()
        store.refresh()
        try await wait { store.contentDrafts[id]?.revision == 2 }
        XCTAssertEqual(store.contentDrafts[id]?.description, "after")
        XCTAssertEqual(store.contentDrafts[id]?.notice, "Saved; showing refreshed board content.")
    }

    func testDelayedSaveCannotOverwriteAnotherSelectionOrDraft() async throws {
        let server = ContentServer(), store = self.store(server)
        let a = try await add(store, description: "a", checks: [])
        let b = try await add(store, description: "b", checks: [])
        store.select(a)
        store.editContent(a) { $0.description = "saved a" }
        let gate = DispatchSemaphore(value: 0)
        server.setGate(gate)
        defer { gate.signal() }
        store.saveContent(a)
        try await wait { server.captured().count == 3 }
        store.select(b)
        store.editContent(b) { $0.description = "unsaved b" }
        store.editContent(a) { $0.description = "must be disabled during save" }
        XCTAssertEqual(store.contentDrafts[a]?.description, "saved a")
        gate.signal()
        try await wait { store.contentDrafts[a]?.revision == 2 }
        XCTAssertEqual(store.selectedID, b)
        XCTAssertEqual(store.contentDrafts[b]?.description, "unsaved b")
        XCTAssertTrue(store.contentDrafts[b]?.dirty == true)
    }

    func testLegacyAddAndOpenThenUnsupportedContentKeepsBothDrafts() async throws {
        let server = ContentServer(), store = self.store(server)
        server.compatibility(legacy: true)
        let id = try await add(store, description: "", checks: [])
        XCTAssertFalse(server.captured()[0].contains { $0.hasPrefix("--description") || $0.hasPrefix("--acceptance-check") })
        store.select(id)
        XCTAssertEqual(store.contentDrafts[id]?.description, "")
        XCTAssertEqual(store.contentDrafts[id]?.checks, [])
        store.editContent(id) { $0.description = "old-card draft" }
        store.saveContent(id)
        try await wait { store.contentDrafts[id]?.currentAvailable == true }
        XCTAssertEqual(store.contentDrafts[id]?.description, "old-card draft")
        XCTAssertEqual(store.selected?.revision, 1)
        XCTAssertTrue(store.error?.contains("old server") == true)
        let addDraft = AddDraft(parent: 1)
        addDraft.title = "Not lost"; addDraft.rows = [CheckRow("")]
        store.addContent(addDraft)
        try await wait { addDraft.needsInspection }
        XCTAssertFalse(addDraft.completed)
        XCTAssertEqual(addDraft.checks, [""])
        XCTAssertEqual(server.captured().map { $0[0] }, ["add", "update", "add"])
        XCTAssertEqual(try server.board().cards.map(\.id), [1, id])
    }

    func testReceiptWithoutContentEchoDoesNotDismissAddOrAllowRetry() async throws {
        let server = ContentServer(), store = self.store(server)
        server.compatibility(dropContent: true)
        let draft = AddDraft(parent: 1)
        draft.title = "Acknowledged only"; draft.description = "kept\n"
        store.addContent(draft)
        try await wait { draft.notice?.contains("could not be verified") == true }
        XCTAssertFalse(draft.completed)
        XCTAssertFalse(draft.canSubmit)
        XCTAssertEqual(draft.description, "kept\n")
        store.addContent(draft)
        XCTAssertEqual(server.captured().count, 1)
        let id = try XCTUnwrap(draft.receipt).id
        server.updateExternally(id, description: draft.description, checks: [])
        store.refresh()
        try await wait { draft.completed }
    }

    func testTitleSaveIsSeparateAndRefreshConflictsWithDirtyDetail() async throws {
        let server = ContentServer(), store = self.store(server)
        let id = try await add(store, description: "base", checks: ["one", "", "one"])
        store.select(id)
        store.editContent(id) { $0.description = "draft" }
        store.saveTitle(id, title: "  - Renamed  ")
        try await wait { store.selected?.title == "- Renamed" && store.contentDrafts[id]?.needsReview == true }
        XCTAssertEqual(server.captured().last, ["update", String(id), "--revision", "1", "--title=- Renamed", "--actor", "Sera"])
        XCTAssertEqual(store.selected?.description, "base")
        XCTAssertEqual(store.selected?.acceptanceChecks, ["one", "", "one"])
        XCTAssertEqual(store.contentDrafts[id]?.description, "draft")
        store.reapplyContent(id)
        store.saveContent(id)
        try await wait { store.selected?.revision == 3 && store.contentDrafts[id]?.dirty == false }
        XCTAssertEqual(store.selected?.title, "- Renamed")
        XCTAssertEqual(store.selected?.description, "draft")
    }

    func testExactUnicodeAndCheckRowEditingActions() async throws {
        let server = ContentServer(), store = self.store(server)
        let composed = "\u{e9}", decomposed = "e\u{301}"
        let id = try await add(store, description: composed, checks: ["dup", "", "dup"])
        store.select(id)
        store.editContent(id) {
            $0.description = decomposed
            let row = $0.rows[1].id
            $0.rows.moveCheck(row, by: -1)
        }
        store.saveContent(id)
        try await wait { store.selected?.revision == 2 && store.contentDrafts[id]?.dirty == false }
        XCTAssertEqual(Array(try XCTUnwrap(store.selected).description.utf8), Array(decomposed.utf8))
        XCTAssertEqual(store.selected?.acceptanceChecks, ["", "dup", "dup"])
    }

    func testPreMutationSnapshotCannotConfirmOrReplaceSaveAfterSelectionChanges() async throws {
        let server = ContentServer()
        let reader = GatedBoardRead(load: { try server.board() })
        let store = Store(loadBoard: { try reader.board() }, runMutation: { try server.run($0) }, readHistory: { _ in "{}" })
        let a = try await add(store, description: "before", checks: [])
        let b = try await add(store, description: "other", checks: [""])
        store.select(a)
        store.editContent(a) { $0.description = "after" }
        reader.arm(); defer { reader.release() }
        store.refresh()
        try await wait { reader.snapshotTaken }
        store.saveContent(a)
        try await wait { store.contentDrafts[a]?.confirmedRevision == 2 }
        XCTAssertEqual(store.selected?.revision, 1)
        XCTAssertFalse(store.contentDrafts[a]?.currentAvailable ?? true)
        store.select(b)
        store.editContent(b) { $0.rows.append(CheckRow("b draft")) }
        store.refresh()
        reader.release()
        try await wait { store.contentDrafts[a]?.notice == "Saved; showing refreshed board content." }
        XCTAssertEqual(store.cards.first { $0.id == a }?.description, "after")
        XCTAssertEqual(store.selectedID, b)
        XCTAssertEqual(store.contentDrafts[b]?.checks, ["", "b draft"])
        XCTAssertFalse(store.contentDrafts[b]?.needsReview ?? true)
    }

    func testMountedAddAndDetailBindTheMultilineEditorToTheirRealDrafts() async throws {
        _ = NSApplication.shared
        let server = ContentServer(), store = self.store(server)
        let addDraft = AddDraft(parent: 1)
        addDraft.title = "Mounted form"
        addDraft.rows = [CheckRow("dup"), CheckRow(""), CheckRow("dup")]
        let addHost = NSHostingView(rootView: AddCard(draft: addDraft).environmentObject(store))
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 850, height: 700),
                              styleMask: [.titled], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        window.contentView = addHost
        func editor(in view: NSView) -> NSTextView? {
            view as? NSTextView ?? view.subviews.lazy.compactMap(editor(in:)).first
        }
        func getEditor(in view: NSView) async throws -> NSTextView {
            try await wait {
                view.layoutSubtreeIfNeeded()
                return editor(in: view) != nil
            }
            return try XCTUnwrap(editor(in: view))
        }
        func edit(_ view: NSTextView, to text: String) {
            let range = NSRange(location: 0, length: view.string.utf16.count)
            if view.shouldChangeText(in: range, replacementString: text) {
                view.replaceCharacters(in: range, with: text)
                view.didChangeText()
            }
        }
        let initial = "  typed in Add\n\nlast\n"
        edit(try await getEditor(in: addHost), to: initial)
        try await wait { addDraft.description == initial }
        store.addContent(addDraft) // Same action as the sheet's Add button.
        try await wait { addDraft.completed }
        let id = try XCTUnwrap(addDraft.receipt).id
        store.select(id)
        let detailHost = NSHostingView(rootView: CardDetail().environmentObject(store))
        window.contentView = detailHost
        let detailEditor = try await getEditor(in: detailHost)
        XCTAssertEqual(detailEditor.string, initial)
        let updated = "\n  typed in details\n"
        edit(detailEditor, to: updated)
        try await wait { store.contentDrafts[id]?.description == updated }
        store.saveContent(id) // Same action as the detail's Save content button.
        try await wait { store.selected?.description == updated && store.contentDrafts[id]?.dirty == false }
        XCTAssertEqual(store.selected?.title, "Mounted form")
        XCTAssertEqual(store.selected?.acceptanceChecks, ["dup", "", "dup"])
    }

    func testNULIsRejectedAndInvalidReceiptIsAmbiguous() async throws {
        let server = ContentServer(), store = self.store(server)
        let id = try await add(store, description: "base", checks: [])
        store.select(id)
        store.editContent(id) { $0.description = "bad\0value" }
        store.saveContent(id)
        XCTAssertEqual(server.captured().count, 1)
        XCTAssertTrue(store.contentDrafts[id]?.notice?.contains("NUL") == true)
        XCTAssertThrowsError(try MutationReceipt.decode(Data("{}".utf8), expectedID: id, after: 1))
        XCTAssertThrowsError(try MutationReceipt.decode(Data("{\"id\":99,\"revision\":2}".utf8), expectedID: id, after: 1))
        XCTAssertThrowsError(try MutationReceipt.decode(Data("{\"id\":2,\"revision\":2,\"extra\":true}".utf8), expectedID: id, after: 1))
        let legacy = Data("{\"id\":2,\"revision\":1,\"parent_id\":1,\"column\":\"Ideas\",\"title\":\"Title\"}".utf8)
        XCTAssertEqual(try MutationReceipt.decode(legacy, expectedID: nil, after: nil, legacyAdd: (1, "Title", "ideas")).id, 2)
        XCTAssertThrowsError(try MutationReceipt.decode(legacy, expectedID: nil, after: nil))
    }
}

// Capture an immutable pre-write snapshot, then hold its delivery until the
// mutation returns. No timing/sleep is used to impose the interleaving.
private final class GatedBoardRead {
    private let lock = NSLock()
    private let gate = DispatchSemaphore(value: 0)
    private let load: () throws -> Board
    private var armed = false, taken = false
    init(load: @escaping () throws -> Board) { self.load = load }
    func arm() { lock.lock(); defer { lock.unlock() }; armed = true }
    var snapshotTaken: Bool { lock.lock(); defer { lock.unlock() }; return taken }
    func release() { gate.signal() }
    func board() throws -> Board {
        let snapshot = try load()
        lock.lock()
        let shouldWait = armed
        if shouldWait { armed = false; taken = true }
        lock.unlock()
        if shouldWait { gate.wait() }
        return snapshot
    }
}
